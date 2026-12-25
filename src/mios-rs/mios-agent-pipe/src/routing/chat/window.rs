// AI-hint: Keeps a conversation within the model's context: warns when it fills up, then summarises the oldest turns and stores the summary.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/context/compact.rs, src/mios-rs/mios-agent-pipe/src/routing/chat_history.rs
use crate::{
    app::App,
    context::{
        compact::plan_compaction,
        scratchpad::{scratchpad_prepend, Note},
        tokenize::count_messages,
    },
    dbwrite::{db_write, Create},
    kernel::config::{env_set, toml_section},
    memory::memory::LettaMemoryClient,
    py,
    routing::chat_history::{
        cap_tool_outputs, drop_stale_tool_results, safe_keep_recent, summarize_evicted_messages,
        TOOL_OUTPUT_MAX_CHARS,
    },
    server::{
        enrich::{embed_one, turn_tenant, SEARCH_QUERY},
        settings::Settings,
    },
};
use serde_json::{json, Value};
use std::sync::Arc;

const STAMPED: Create = Create {
    now_fields: &["ts"],
    extra: "",
    passport_sign: true,
    mirror: true,
};

/// The external memory server keeps its own context: tell it to shorten that when this conversation is long.
pub async fn trim_external(
    app: &Arc<App>,
    letta: &LettaMemoryClient,
    messages: &[Value],
    tools: Option<&Value>,
    session: &str,
) {
    let fill = count_messages(app, messages, tools) as f64 / 8000.0;
    if fill >= 1.0 {
        letta.sync_to_pg(app, session).await;
        letta.flush_oldest(session).await;
    } else if fill >= 0.7 {
        letta.trigger_compaction(session).await;
    }
}

/// The variable, else `[memory].<key>`, else `default`; Err when what is set is no number.
fn setting(app: &App, table: &Value, env: &str, key: &str, default: i64) -> Result<Value, String> {
    let value = env_set(app, env).map(Value::from);
    let value = value.or_else(|| table.get(key).cloned());
    let value = value.unwrap_or_else(|| default.into());
    match py::float(&value) {
        Some(_) => Ok(value),
        None => Err(format!("[memory].{key} is not a number")),
    }
}

/// Shorten long and old tool results, and the conversation itself when it nears the model's context.
/// On Err the messages stay as they are then.
pub async fn trim(
    app: &Arc<App>,
    messages: &mut Vec<Value>,
    tools: Option<&Value>,
    session: &str,
) -> Result<(), String> {
    *messages = cap_tool_outputs(std::mem::take(messages), TOOL_OUTPUT_MAX_CHARS);
    let table = toml_section(app, "memory");
    let whole = |env: &str, key: &str, default: i64| {
        py::int(&setting(app, &table, env, key, default)?)
            .ok_or_else(|| format!("[memory].{key} is not a whole number"))
    };
    let least = if tools.is_some_and(py::truthy) {
        24576
    } else {
        8000
    };
    let window = whole("MIOS_MEMORY_N_CTX", "n_ctx", 24576)?.max(least);
    let interval = whole("MIOS_MEMORY_COMPACTION_INTERVAL", "compaction_interval", 20)?;
    let ttl = whole(
        "MIOS_MEMORY_TOOL_RESULT_TTL_TURNS",
        "tool_result_ttl_turns",
        5,
    )?;
    let limit = setting(
        app,
        &table,
        "MIOS_MEMORY_COMPACTION_THRESHOLD_PCT",
        "compaction_threshold_pct",
        80,
    )?;
    let limit = py::float(&limit).unwrap_or(80.0) / 100.0;
    let turns = |role: &str| messages.iter().filter(|m| m["role"] == role).count();
    let (answers, questions) = (turns("assistant"), turns("user"));
    if answers as i64 >= interval {
        *messages = drop_stale_tool_results(std::mem::take(messages), ttl);
    }
    let used = count_messages(app, messages, tools);
    let fill = used as f64 / window as f64;
    if questions >= 2 && fill >= limit {
        crate::info!("context is {used}/{window} tokens: summarising the oldest turns");
        compact(app, messages, tools, session, window, used).await;
    } else if questions >= 2 && fill >= 0.7 {
        crate::info!("context is {used}/{window} tokens: warning the agent");
        let event = json!({
            "source": "agent-pipe", "kind": "context_warning", "severity": "medium",
            "summary": format!("Context fill warning: {used} tokens is >= 70% of budget {window}"),
            "payload": {"tokens": used, "budget": window, "session_id": session},
        });
        db_write(app, "event", &event, STAMPED);
        messages.push(json!({"role": "system", "content": format!(
            "WARNING: Conversation context is at {}% capacity ({used}/{window} tokens). Please use \
             memory_append or memory_replace to save important information before it is evicted.",
            (fill * 100.0) as i64)}));
    }
    Ok(())
}

async fn compact(
    app: &Arc<App>,
    messages: &mut Vec<Value>,
    tools: Option<&Value>,
    session: &str,
    window: i64,
    before: i64,
) {
    let plan = plan_compaction(app, messages, window / 2, safe_keep_recent(messages, 4));
    if !plan.needed || plan.to_summarize.is_empty() {
        return;
    }
    let summary = summarize_evicted_messages(app, &plan.to_summarize).await;
    let note = format!("Recursive summary of evicted conversation history: {summary}");
    if app.part::<Settings>().scratchpad_persist {
        let row = json!({"chat_id": session, "agent": "system-summary", "lane": "", "phase": "",
            "note": note});
        db_write(app, "scratch", &row, STAMPED);
    }
    scratchpad_prepend(
        app,
        session,
        Note {
            ts: py::now(),
            agent: "system-summary".into(),
            lane: String::new(),
            phase: String::new(),
            note,
        },
    );
    let fact = format!("Summary of evicted conversation history: {summary}");
    let vector = embed_one(
        app,
        &fact,
        Some(SEARCH_QUERY),
        "chat_completions_logic",
        false,
    )
    .await;
    let mut row = json!({
        "fact": fact, "scope": format!("conversation:{session}"),
        "mem_key": format!("archived-{}", py::now()), "source": "system",
        "owner_user": turn_tenant(),
    });
    if let Some(vector) = vector.filter(|vector| !vector.is_empty()) {
        let settings = app.part::<Settings>();
        row["emb"] = vector.into();
        row["emb_model"] = settings.emb_model.as_str().into();
        row["emb_version"] = settings.emb_version.as_str().into();
    }
    db_write(app, "agent_memory", &row, Create::default());

    let (mut kept, rest): (Vec<Value>, Vec<Value>) = plan
        .to_keep
        .into_iter()
        .partition(|m| m["role"] == "system" || m["role"] == "developer");
    kept.push(json!({"role": "system", "content": format!(
        "System checkpoint -- recursive summary of evicted conversation history:\n{summary}")}));
    kept.extend(rest);
    *messages = kept;
    let after = count_messages(app, messages, tools);
    let event = json!({
        "source": "agent-pipe", "kind": "context_compaction", "severity": "info",
        "summary": format!("Context compacted: {before} -> {after} tokens"),
        "payload": {"tokens_before": before, "tokens_after": after, "session_id": session},
    });
    db_write(app, "event", &event, STAMPED);
}
