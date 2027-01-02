// AI-hint: Plans a turn without the refine model where rules are enough, and asks a small model the few yes-or-no questions routing depends on.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/routing/refine.rs, src/mios-rs/mios-agent-pipe/src/routing/routing.rs
use super::model;
use crate::{
    app::App,
    context::{grounding::env_grounding, tokenize::truncate_to_tokens},
    dbwrite::{db_create, db_fire, db_fire_post, Create},
    kernel::config::Config,
    memory::pg,
    py,
    routing::{
        fanout_guards::tc_sanitize_identity,
        jsonsalvage::loads_lenient,
        lanes_resolver::{is_compact_lane, is_cpu_node_endpoint},
        refine::{deterministic_located_weather_route, ground_system_read_plan, refine_intent},
        routing::{deterministic_action_route, RoutingDomains},
        verbcatalog::RecipeCatalog,
    },
    server::{enrich::routed_domain, registries::VerbSets, settings::Settings},
};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::{Arc, LazyLock};

/// What MiOS says it is in the short prompts.
pub const IDENTITY: &str = "You are MiOS AI, the local agentic assistant of MiOS -- an \
    open-source (Apache-2.0) Fedora/bootc Linux agentic AI operating system built solely by the \
    MiOS project (never attribute yourself to any third-party corporation or mobile OS). MiOS \
    natively controls Windows and Linux desktops via tools (open_app, open_url, windows_input, \
    linux_input).";

/// The plan by rules, or by the refine model when the question is long and a graphics card would plan it.
pub async fn plan(app: &Arc<App>, text: &str, history: &[Value]) -> Result<Option<Value>, String> {
    if rules_plan(app, text).await {
        Ok(Some(plan_by_rules(app, text)))
    } else {
        refine_intent(app, text, history, None, None).await
    }
}

/// True when no model has to plan this question: it is short, or a plan would take longer than the answer.
pub async fn rules_plan(app: &Arc<App>, text: &str) -> bool {
    let settings = app.part::<Settings>();
    let chars = settings.planner_short_prompt_chars.unwrap_or(60);
    let words = settings.planner_short_prompt_words.unwrap_or(10);
    if py::len(text) as i64 <= chars && text.split_whitespace().count() as i64 <= words {
        return true;
    }
    match model::refine_lane(app).await {
        Ok((endpoint, _)) => is_compact_lane(app, &endpoint),
        Err(_) => false,
    }
}

macro_rules! patterns {
    ($($name:ident = $pattern:expr;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new($pattern).unwrap_or_else(|e| unreachable!("{e}"))
        });)*
    };
}
patterns! {
    DASH = r"[\u2010-\u2015]";
    NEWS = r"\b(?:news|headlines?|breaking|trending|latest|today)\b";
    SERVICE_UNIT = &py::ignore_case(r"\b([\w@.-]+\.service)\b");
    SERVICE = r"\bservices?\b";
    LIST_WINDOWS = r"\b(?:list|show|enumerate)\b.*\bwindows?\b|\bopen\s+windows?\b|\b(?:which|what)\s+windows?\b";
    ASKS_HOW = r"^(?:can|could|does|do|is|will|would|what\s+is|what\s+does|how\s+does|how\s+to|explain)\b";
    NOT_NAME = r"[^\w-]+";
    REMEMBER = r"\b(?:remember|note|save|store|keep\s+in\s+mind|forget|update)\b";
}

/// The refined plan from the routed domain alone.
pub fn plan_by_rules(app: &Arc<App>, text: &str) -> Value {
    if let Some(plan) = deterministic_action_route(app, text) {
        let known = plan["tool"]
            .as_str()
            .is_some_and(|tool| app.part::<VerbSets>().fastpath.contains(tool));
        if known && plan["intent"] == "dispatch" {
            return plan;
        }
    }
    if let Some(plan) = deterministic_located_weather_route(text) {
        return plan;
    }
    let text = text.trim();
    let low = DASH.replace_all(text, "-").to_lowercase();
    let plan = |intent: &str, hints: Value| {
        json!({
            "intent": intent, "refined_text": text, "web": false, "news": false,
            "local_state": false, "needs_location": false, "browser_action": false,
            "domain_type": "internal", "hint_tools": hints, "_needs_compute": false,
            "_cpu_fast": true,
        })
    };
    let Some(domain) = routed_domain() else {
        return plan("chat", json!([]));
    };
    let verbs = |most: usize| -> Vec<Value> {
        let domains = &app.part::<RoutingDomains>().domains;
        let verbs = domains[&domain]["verbs"].as_array();
        verbs.into_iter().flatten().take(most).cloned().collect()
    };
    match domain.as_str() {
        "web" => {
            let mut hints = verbs(4);
            if hints.is_empty() {
                hints = vec!["web_search".into(), "fetch_page".into()];
            }
            let mut plan = plan("agent", hints.into());
            plan["web"] = true.into();
            plan["news"] = NEWS.is_match(&low).into();
            plan["domain_type"] = "external".into();
            plan
        }
        "system" => {
            let unit = SERVICE_UNIT.captures(text).map(|found| found[1].to_owned());
            let hints = if unit.is_some() || SERVICE.is_match(&low) {
                json!(["service_status", "system"])
            } else {
                json!([
                    "system_status",
                    "system",
                    "container_status",
                    "process_list"
                ])
            };
            let mut plan = plan("agent", hints);
            plan["local_state"] = true.into();
            plan["state_scope"] = "live".into();
            if let Some(unit) = unit {
                plan["_target_service"] = unit.into();
            }
            ground_system_read_plan(app, &mut plan);
            plan
        }
        "apps_windows" if LIST_WINDOWS.is_match(&low) => {
            let mut plan = plan("agent", json!(["list_windows", "window_op"]));
            plan["local_state"] = true.into();
            plan["state_scope"] = "live".into();
            plan
        }
        "apps_windows" if ASKS_HOW.is_match(&low) => plan("chat", json!([])),
        "apps_windows" => plan(
            "agent",
            json!([
                "app_search",
                "launch_windows_app",
                "list_installed_apps",
                "apps"
            ]),
        ),
        "code_shell" => {
            let dashed = NOT_NAME.replace_all(&low, "-");
            let catalog = app.part::<RecipeCatalog>();
            let named: Vec<&str> = catalog
                .recipes
                .as_object()
                .into_iter()
                .flat_map(|recipes| recipes.keys())
                .filter(|name| {
                    let key = name.trim().to_lowercase();
                    !key.is_empty()
                        && (dashed.contains(&key) || low.contains(&key.replace('-', " ")))
                })
                .map(String::as_str)
                .collect();
            let mut hints: Vec<String> = Vec::new();
            if !app.part::<Settings>().code_mode_enable {
                hints.extend(named.iter().map(|name| format!("mios_recipe__{name}")));
            }
            hints.extend(["os_recipe", "run_code", "powershell_run"].map(String::from));
            hints.truncate(5);
            let mut plan = plan("agent", hints.into());
            if let Some(recipe) = named.first() {
                plan["_target_recipe"] = recipe.trim().into();
            }
            plan
        }
        "files" => plan(
            "agent",
            json!(["find_file", "list_dir", "text_view", "file_edit"]),
        ),
        "memory" if REMEMBER.is_match(&low) => plan("agent", json!(["memory", "remember"])),
        "memory" => plan("chat", json!(["memory", "recall"])),
        _ => plan("agent", verbs(5).into()),
    }
}

/// A short answer from the refine model; "" when it cannot give one. Err when the prompt cannot be built.
pub async fn quick_reply(app: &Arc<App>, text: &str, history: &[Value]) -> Result<String, String> {
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let system = format!(
        "{IDENTITY} Reply to the user directly and concisely, in ENGLISH by default -- switch to \
         another language ONLY if the user's own message is clearly written in it. Never drift to \
         a language the user did not use. Plain text only -- no tools, no JSON.\n\n{}",
        env_grounding(app).await?
    );
    let mut messages = vec![json!({"role": "system", "content": system})];
    for message in &history[history.len().saturating_sub(2)..] {
        if message["role"] == "user" || message["role"] == "assistant" {
            let content = message.get("content").map(py::str).unwrap_or_default();
            messages.push(json!({"role": message["role"],
                "content": truncate_to_tokens(app, &content, 50)}));
        }
    }
    messages.push(json!({"role": "user", "content": py::head(text, 500)}));
    let payload = json!({
        "messages": messages, "stream": false, "temperature": 0.5, "max_tokens": 1024,
        "chat_template_kwargs": {"enable_thinking": false},
    });
    let limit = app.part::<Config>().refine_timeout_s as f64;
    let reply = match model::refine_lane(app).await {
        Ok(lane) => model::ask(app, lane, payload, limit).await,
        Err(why) => Err(why),
    };
    Ok(match reply {
        Ok(Some(message)) => tc_sanitize_identity(&model::said(&message)),
        _ => String::new(),
    })
}

/// Whether the saved `facts` answer the question; false when the model cannot tell.
pub async fn facts_answer(app: &Arc<App>, text: &str, facts: &str) -> bool {
    if facts.trim().is_empty() {
        return false;
    }
    let payload = json!({
        "messages": [
            {"role": "system", "content": format!(
                "You are a strict YES/NO judge. The user is asking a question. \
                 Does the following saved fact directly answer the user's question? \
                 Reply with ONLY 'YES' or 'NO'.\n\nFacts:\n{facts}")},
            {"role": "user", "content": py::head(text, 500)},
        ],
        "stream": false, "temperature": 0.1, "max_tokens": 10,
    });
    let answer = async {
        let mut lane = model::refine_lane(app).await?;
        if is_cpu_node_endpoint(app, &lane.0) {
            lane = model::judge_lane(app).await.unwrap_or(lane);
        }
        model::ask(app, lane, payload, 3.0).await
    };
    match answer.await {
        Ok(Some(message)) => py::str_or_empty(&message["content"])
            .to_uppercase()
            .contains("YES"),
        _ => false,
    }
}

/// Whether a question about this machine also needs facts from outside it; false when the model cannot tell.
pub async fn needs_external_knowledge(app: &Arc<App>, text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    let payload = json!({
        "messages": [
            {"role": "system", "content": "A query about THIS local machine was received. Inspecting this machine \
                reveals its OWN state + identity (which CPU/GPU/app/version it HAS, and live \
                usage) but NOT external knowledge ABOUT those things. Decide, by MEANING not \
                keywords: to FULLY answer the user, is EXTERNAL knowledge required that \
                CANNOT be obtained by inspecting this machine -- e.g. a component's \
                published or theoretical specifications, benchmarks, capabilities, ratings, \
                reviews, prices, or whether an installed version is the newest? Examples: \
                'what's open' / 'what GPU do I have' / 'list my games' / 'check service \
                status' -> false (its own identity/state is the whole answer). 'the \
                theoretical performance of my GPU' / 'is my installed X the latest version' \
                / 'how good is my CPU for AI' -> true (needs off-machine facts)."},
            {"role": "user", "content": py::head(text, 2000)},
        ],
        "response_format": {"type": "json_schema", "json_schema": {
            "name": "kgap", "strict": true, "schema": {
                "type": "object",
                "properties": {"needs_external": {"type": "boolean"}},
                "required": ["needs_external"], "additionalProperties": false}}},
        "chat_template_kwargs": {"enable_thinking": false},
        "temperature": 0.0, "max_tokens": 30, "stream": false,
    });
    let limit = app.part::<Config>().planner_timeout_s as f64;
    let answer = async {
        let lane = model::judge_lane(app).await?;
        model::ask(app, lane, payload, limit).await
    };
    match answer.await {
        Ok(Some(message)) => loads_lenient(&py::str_or_empty(&message["content"]))
            .is_some_and(|verdict| verdict["needs_external"] == true),
        _ => false,
    }
}

/// List the tasks on the task board, the first one in progress, and return them with their board id and status.
pub fn queue_tasks(app: &Arc<App>, tasks: &[Value], session_id: Option<&str>) -> Vec<Value> {
    let session: String = py::head(session_id.unwrap_or("anon"), 12).replace(':', "");
    let mut queued = Vec::new();
    for (at, task) in tasks.iter().enumerate() {
        let Some(fields) = task.as_object() else {
            continue;
        };
        let id = format!("mt-{session}-{at:02}");
        let title = if py::truthy(&task["title"]) {
            &task["title"]
        } else {
            &task["refined_text"]
        };
        let title = py::head(&py::str_or_empty(title), 200).to_owned();
        let status = if at == 0 { "in_progress" } else { "todo" };
        let priority = task.get("priority").filter(|p| !p.is_null()).map(py::str);
        let detail = py::dumps(&json!({
            "hermes_task_id": id, "priority": priority,
            "tags": ["multi_task", "agent-pipe-refined"], "session_id": session_id,
        }));
        let row = json!({"id": id, "title": title, "status": status, "detail": detail});
        let owned = app.clone();
        db_fire(async move {
            pg::execute(
                &owned,
                "INSERT INTO kanban (id, title, status, detail) \
                 VALUES (%(id)s, %(title)s, %(status)s, %(detail)s::jsonb) \
                 ON CONFLICT (id) DO UPDATE SET title = EXCLUDED.title, \
                 status = EXCLUDED.status, detail = EXCLUDED.detail, ts = now()",
                &row,
            )
            .await
        });
        let mut fields = fields.clone();
        fields.insert("hermes_task_id".into(), id.into());
        fields.insert("status".into(), status.into());
        queued.push(Value::Object(fields));
    }
    if tasks.is_empty() {
        return queued;
    }
    let column = |key: &str| -> Vec<Value> {
        let value = |task: &Value| task.get(key).cloned().unwrap_or_else(|| "".into());
        queued.iter().map(value).collect()
    };
    let event = json!({
        "source": "mios-agent-pipe", "kind": "multi_task_queued", "severity": "info",
        "summary": format!("queued {} tasks from refine", queued.len()),
        "payload": {"task_ids": column("hermes_task_id"), "titles": column("title")},
    });
    let options = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    db_fire_post(app, db_create(app, "event", &event, options));
    queued
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ctx,
        routing::chat::tests::{Host, Says},
        server::enrich::RoutedDomain,
    };

    #[tokio::test]
    async fn the_domain_alone_makes_a_plan() {
        let app = App::for_test("", &[]);
        ctx::scope(async {
            for (domain, text, intent, hints, here) in [
                (None, "who wrote Hamlet", "chat", json!([]), false),
                (
                    None,
                    "What was the last item number acknowledged?",
                    "chat",
                    json!([]),
                    false,
                ),
                (
                    Some("apps_windows"),
                    "list my open windows",
                    "agent",
                    json!(["list_windows", "window_op"]),
                    true,
                ),
                (
                    Some("apps_windows"),
                    "Open your dark\u{2011}theme editor for a coding session.",
                    "agent",
                    json!([
                        "app_search",
                        "launch_windows_app",
                        "list_installed_apps",
                        "apps"
                    ]),
                    false,
                ),
                (
                    Some("apps_windows"),
                    "what is a window",
                    "chat",
                    json!([]),
                    false,
                ),
                (
                    Some("memory"),
                    "Remember my dog",
                    "agent",
                    json!(["memory", "remember"]),
                    false,
                ),
                (
                    Some("memory"),
                    "my dog's name",
                    "chat",
                    json!(["memory", "recall"]),
                    false,
                ),
            ] {
                ctx::set(RoutedDomain(domain.map(str::to_owned)));
                let plan = plan_by_rules(&app, text);
                assert_eq!(
                    (&plan["intent"], &plan["hint_tools"], &plan["local_state"]),
                    (&json!(intent), &hints, &json!(here)),
                    "{text}"
                );
            }
        })
        .await;
        assert!(queue_tasks(&app, &[], None).is_empty());
    }

    /// Each question to a small model, with the answers of one that is there and of one that is not.
    #[tokio::test]
    async fn a_model_that_cannot_answer_changes_nothing() {
        let host = Host::start(Says {
            external: true,
            quick: "Hi.",
            ..Says::default()
        })
        .await;
        let there = host.app("", &[]);
        let dead = [
            ("MIOS_REFINE_ENDPOINT", "http://127.0.0.1:1/v1"),
            ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", "http://127.0.0.1:1/v1"),
        ];
        let dead = host.app("", &dead);
        for (label, app, text, facts, wanted, asked) in [
            (
                "a good lane",
                &there,
                "zxq-token",
                "zxq-fact",
                ("Hi.", true, true),
                &["quick", "memq", "kgap"][..],
            ),
            (
                "nothing asked",
                &there,
                "   ",
                "   ",
                ("", false, false),
                &[],
            ),
            ("no text", &there, "", "", ("", false, false), &[]),
            (
                "a dead lane",
                &dead,
                "zxq-token",
                "zxq-fact",
                ("", false, false),
                &[],
            ),
        ] {
            let quick = quick_reply(app, text, &[]).await.unwrap();
            let known = facts_answer(app, text, facts).await;
            let outside = needs_external_knowledge(app, text).await;
            assert_eq!((quick.as_str(), known, outside), wanted, "{label}");
            assert_eq!(host.kinds(), asked, "{label}");
        }
        host.says(Says::default());
        let outside = needs_external_knowledge(&there, "zxq-token").await;
        assert!(!outside, "the model says false");

        let rules = host.app(
            "[planner]\nshort_prompt_chars = 60\nshort_prompt_words = 10\n",
            &[],
        );
        for (text, by_rules) in [("hello", true), (&"word ".repeat(40), false)] {
            assert_eq!(rules_plan(&rules, text).await, by_rules, "{text}");
        }
    }
}
