// AI-hint: The four ways a planned turn is answered: conversation, one verb, several tasks, or an agent run.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/routing/router.rs, src/mios-rs/mios-agent-pipe/src/server/enrich.rs
use super::{
    completion, event_stream,
    location::{ask_for_location, missing_location, prompt_response, Missing},
    plain, plan, role_chunk, stop_chunk, Turn,
};
use crate::{
    app::App,
    context::grounding::get_client_env,
    ctx,
    kernel::config::{env_str, Config},
    memory::knowledge::{recall_agent_memory, store_knowledge},
    py,
    routing::{
        agentreg::AgentRegistry,
        fanout::{council_lanes, pick_fanout_agents},
        mesh_answer,
        native_loop::{respond_local_state, respond_native_loop_direct, NativeTurn},
        oscontrol::{get_last_launch_attempt, respond_os_control, OsTurn},
        planner::decompose_intent,
        router::Mode,
        routing::match_launch_followup,
        skills::write_skill_md_fire,
        sse,
        swarm::{agent_dag_from_tasks, plan_swarm, respond_agent_dag, SwarmTurn},
        turn::{live_agent_names, pick_agent},
        verbcatalog::VerbCatalog,
    },
    server::{
        enrich::{kernel_dag_handler, routed_domain, RoutedDomain},
        registries::{conv_key, VerbSets},
        settings::Settings,
    },
};
use axum::response::Response;
use futures_util::{future::BoxFuture, StreamExt};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

/// `_KERNEL.dispatcher.run`
pub(super) fn run_mode(
    app: &Arc<App>,
    mode: Mode,
    mut turn: Turn,
) -> BoxFuture<'_, Result<Response, String>> {
    match mode {
        Mode::Chat => kernel_chat_handler(app, turn),
        Mode::Dispatch => kernel_dispatch_handler(app, turn),
        Mode::MultiTask => kernel_multi_task_handler(app, turn),
        Mode::Agent => kernel_agent_handler(app, turn),
        Mode::Dag => Box::pin(async move {
            let session = Some(turn.session_id.as_str()).filter(|id| !id.is_empty());
            let ran = kernel_dag_handler(app, &mut turn.refined, session).await;
            Ok(plain::json_reply(200, ran))
        }),
    }
}

impl Turn {
    fn session(&self) -> Option<&str> {
        Some(self.session_id.as_str()).filter(|id| !id.is_empty())
    }

    /// The client named who must answer.
    fn directed(&self) -> bool {
        self.force_council || self.force_delegate.is_some()
    }

    fn os_turn(&self) -> OsTurn<'_> {
        OsTurn {
            streaming: self.streaming,
            chat_id: &self.chat_id,
            model: &self.model,
            session_id: self.session(),
            last_user_text: &self.last_user_text,
            persona_system: &self.persona_system,
        }
    }

    fn field(&self, key: &str) -> Option<Value> {
        self.body.get(key).filter(|value| !value.is_null()).cloned()
    }

    fn swarm(&self) -> SwarmTurn {
        SwarmTurn {
            streaming: self.streaming,
            chat_id: self.chat_id.clone(),
            model: self.model.clone(),
            session_id: self.session().map(str::to_owned),
            last_user_text: self.last_user_text.clone(),
            persona_system: self.persona_system.clone(),
            chat_template_kwargs: self.field("chat_template_kwargs"),
        }
    }

    fn native(&self) -> NativeTurn {
        NativeTurn {
            refined: Some(self.refined.clone()),
            streaming: self.streaming,
            chat_id: self.chat_id.clone(),
            model: self.model.clone(),
            session_id: self.session().map(str::to_owned),
            last_user_text: self.last_user_text.clone(),
            persona_system: self.persona_system.clone(),
            persist_response: self.store_response,
            ..NativeTurn::default()
        }
    }
}

/// The routing decision of a message that follows up on this conversation's last launch.
pub(super) fn launch_followup(app: &Arc<App>, text: &str) -> Option<Value> {
    let attempt = get_last_launch_attempt(app, Some(&conv_key()));
    match_launch_followup(app, text, attempt.as_ref()).filter(py::truthy)
}

const LAUNCH_CONTEXT: &str = "PRIOR LAUNCH CONTEXT:";
const CHECK_WINDOWS: &str =
    "Check live windows via list_windows/cu_window_list or report this factual \
     status; do NOT short-circuit to unrelated memory recall.";

/// What is known about the launch a message follows up on, for the model.
pub(super) fn launch_context(followup: &Value, advice: &str) -> String {
    let last = &followup["last_attempt"];
    let is = |key: &str| py::repr(&last[key]);
    format!(
        "{LAUNCH_CONTEXT} verb={}, target={}, status={}, exit_code={}, window_match={}. {advice}",
        is("verb"),
        is("target_name"),
        is("status"),
        is("exit_code"),
        is("window_match"),
    )
}

/// A conversation needs no executor; what the plan says about its subject cannot invent one.
fn is_tool_free(refined: &Value, domain: Option<&str>, forced: bool) -> bool {
    const NEEDS: [&str; 9] = [
        "local_state",
        "web",
        "news",
        "browser_action",
        "needs_location",
        "tool",
        "tasks",
        "hint_tools",
        "_needs_compute",
    ];
    refined["intent"] == "chat"
        && domain.is_none()
        && !forced
        && !NEEDS.iter().any(|key| py::truthy(&refined[*key]))
}

/// Whether a chat answer claims a tool has run, which none has. `MIOS_VERITY_ANTIFAB_ENABLE` turns the check off.
fn fabricates(app: &Arc<App>, text: &str) -> bool {
    static CLAIMS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?s)🤝\s+\S+\s+output\s*:"#,
            r#"|"success"\s*:\s*true[^{}]{0,400}?"tool"\s*:\s*"[^"]+""#,
            r#"|"tool"\s*:\s*"[^"]+"[^{}]{0,400}?"success"\s*:\s*true"#,
        ))
        .unwrap_or_else(|e| unreachable!("{e}"))
    });
    let checks = env_str(app, "MIOS_VERITY_ANTIFAB_ENABLE", "true").to_lowercase();
    !["false", "0", "no", "off"].contains(&checks.as_str()) && CLAIMS.is_match(text)
}

/// The facts of a recall block that score 0.6 or more, without their scores and once each.
fn sure_facts(block: &str) -> String {
    static SCORE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\[([0-9](?:\.[0-9]+)?)\]\s*").unwrap_or_else(|e| unreachable!("{e}"))
    });
    let sure = |line: &&str| {
        let score = SCORE.captures(line);
        score.is_some_and(|found| found[1].parse().is_ok_and(|score: f64| score >= 0.6))
    };
    let facts = block.lines().filter(sure).collect::<Vec<_>>().join("\n");
    let facts = SCORE.replace_all(&facts, "");
    let mut seen = HashSet::new();
    let new = |fact: &&str| {
        let key = fact.trim().to_lowercase();
        !key.is_empty() && seen.insert(key.trim_start_matches(['-', ' ']).to_owned())
    };
    let facts = facts.lines().map(str::trim_end).filter(new);
    facts.collect::<Vec<_>>().join("\n")
}

/// The turn as one generation without tools, with the request's own limits.
async fn converse(app: &Arc<App>, turn: Turn) -> Response {
    let mut request = turn.body;
    let mut messages = turn.messages;
    if messages.is_empty() {
        messages.push(json!({"role": "user", "content": turn.last_user_text}));
    }
    if !messages
        .iter()
        .any(|m| m["role"] == "system" || m["role"] == "developer")
    {
        messages.insert(0, json!({"role": "system", "content": plan::IDENTITY}));
    }
    request["messages"] = messages.into();
    request["stream"] = turn.streaming.into();
    request["tool_choice"] = "none".into();
    if !plain::leaves_model(app, &request["model"]) {
        return plain::complete(app, &request).await;
    }
    if let Some(fields) = request.as_object_mut() {
        for name in [
            "tools",
            "parallel_tool_calls",
            "mios_flags",
            "_allow_write",
            "num_ctx",
            "metadata",
            "store",
        ] {
            fields.shift_remove(name);
        }
    }
    mesh_answer::respond(app, request, &turn.chat_id, &turn.model).await
}

/// Dispatcher mode "chat". Like the next two handlers, it goes on as an agent turn when its own mode does not fit.
/// Err is what Python raises.
fn kernel_chat_handler<'a>(
    app: &'a Arc<App>,
    mut turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move {
        if turn.launch_followup.is_none() && !turn.last_user_text.is_empty() {
            turn.launch_followup = launch_followup(app, &turn.last_user_text);
        }
        if let Some(followup) = &turn.launch_followup {
            let context = launch_context(followup, CHECK_WINDOWS);
            turn.messages
                .push(json!({"role": "system", "content": context}));
            return kernel_agent_handler(app, turn).await;
        }
        let domain = routed_domain();
        let forced = turn.directed() || turn.force_tool;
        let ready = py::str_or_empty(&turn.refined["reply"]).trim().to_owned();
        let mut reply = String::new();
        if is_tool_free(&turn.refined, domain.as_deref(), forced) {
            // Without a usable reply this is one generation without tools, never a reason to run any.
            if ready.is_empty() || fabricates(app, &ready) {
                return Ok(converse(app, turn).await);
            }
            reply = ready;
        } else if !forced {
            let facts = sure_facts(&recall_agent_memory(app, &turn.last_user_text).await);
            if !facts.is_empty() && plan::facts_answer(app, &turn.last_user_text, &facts).await {
                crate::info!("memory recall: answering with the saved facts");
                reply = format!("From what you've told me before:\n{facts}");
            }
            let words = turn.last_user_text.split_whitespace().count() as i64;
            let external = py::truthy(&turn.refined["web"])
                || py::truthy(&turn.refined["news"])
                || ["external", "both"]
                    .contains(&turn.refined["domain_type"].as_str().unwrap_or(""))
                || domain.as_deref() == Some("web");
            let short = words < app.part::<Settings>().swarm_decompose_min_words;
            if reply.is_empty() && short && !external {
                reply = ready;
                if reply.is_empty() && !py::truthy(&turn.refined["_cpu_fast"]) {
                    reply = plan::quick_reply(app, &turn.last_user_text, &turn.messages).await?;
                }
                if fabricates(app, &reply) {
                    crate::warning!("a chat reply claimed a tool result; an agent answers instead");
                    reply.clear();
                }
            }
        }
        if reply.is_empty() {
            return kernel_agent_handler(app, turn).await;
        }
        if turn.store_response {
            store_knowledge(app, &turn.last_user_text, &reply, turn.session(), &[]);
            write_skill_md_fire(app, &turn.last_user_text, &reply, &[], turn.session());
        }
        if !turn.streaming {
            return Ok(completion(&turn.chat_id, &turn.model, &reply));
        }
        let statuses = env_str(app, "MIOS_DEDUP_REFINE_STATUS", "true")
            .trim()
            .to_lowercase();
        let statuses = ["0", "false", "no", "off"].contains(&statuses.as_str());
        let (app, chat_id, model) = (app.clone(), turn.chat_id, turn.model);
        Ok(event_stream(ctx::stream(move |out| async move {
            let phase =
                |name, done| sse::sse_status_phase(&app, &chat_id, &model, name, done, None);
            if statuses {
                out.send(phase("prompt", false)).await;
                out.send(phase("refine", false)).await;
            }
            out.send(role_chunk(&chat_id, &model)).await;
            let mut pieces = sse::stream_answer(&app, reply, chat_id.clone(), model.clone());
            while let Some(piece) = pieces.next().await {
                out.send(piece).await;
            }
            out.send(phase("chat_done", true)).await;
            out.send(stop_chunk(&chat_id, &model)).await;
            out.send(sse::sse_done()).await;
        })))
    })
}

/// Dispatcher mode "dispatch".
fn kernel_dispatch_handler<'a>(
    app: &'a Arc<App>,
    turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move {
        let tool = py::str_or_empty(&turn.refined["tool"]).trim().to_owned();
        if turn.directed() || !app.part::<VerbSets>().fastpath.contains(&tool) {
            return kernel_agent_handler(app, turn).await;
        }
        let args = Some(turn.refined["args"].clone()).filter(Value::is_object);
        let args = args.unwrap_or_else(|| json!({}));
        crate::info!("fast-path dispatch: {tool}");
        Ok(respond_os_control(app, &tool, &args, Some(&turn.refined), turn.os_turn()).await)
    })
}

/// Dispatcher mode "multi_task".
fn kernel_multi_task_handler<'a>(
    app: &'a Arc<App>,
    mut turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move {
        let nodes = |dag: &Value| dag["nodes"].as_array().map_or(0, Vec::len);
        let tasks = turn.refined["tasks"].as_array().cloned();
        let tasks =
            tasks.filter(|tasks| tasks.len() >= 2 && turn.refined["intent"] == "multi_task");
        let queued = tasks.map(|tasks| plan::queue_tasks(app, &tasks, turn.session()));
        if let Some(queued) = queued.filter(|queued| !queued.is_empty()) {
            crate::info!("multi_task: queued {}", queued.len());
            if app.part::<Config>().planner_enabled {
                if let Some(dag) = decompose_intent(app, &turn.last_user_text).await {
                    let verbs = &app.part::<VerbCatalog>().verbs;
                    let writes = |node: &Value| {
                        let permission = &verbs[py::str(&node["tool"])]["permission"];
                        py::str_or_empty(permission).to_lowercase() == "write"
                    };
                    let acts = dag["nodes"]
                        .as_array()
                        .is_some_and(|n| n.iter().any(writes));
                    if acts && nodes(&dag) >= 2 {
                        crate::info!("multi_task: {} verbs as a DAG", nodes(&dag));
                        let refined = Some(turn.refined.clone());
                        return respond_agent_dag(app, dag, refined, turn.swarm()).await;
                    }
                }
                let dag = agent_dag_from_tasks(app, &queued, None, false);
                if nodes(&dag) >= 2 {
                    crate::info!("multi_task: {} agents at once", nodes(&dag));
                    let refined = Some(turn.refined.clone());
                    return respond_agent_dag(app, dag, refined, turn.swarm()).await;
                }
            }
            let active = &queued[0];
            let text = [&active["refined_text"], &active["title"]];
            if let Some(text) = text.into_iter().find(|text| py::truthy(text)) {
                turn.last_user_text = py::str(text);
            }
            for key in [
                "refined_text",
                "intended_outcome",
                "target_agent",
                "hint_tools",
                "hint_skills",
            ] {
                if !active[key].is_null() {
                    turn.refined[key] = active[key].clone();
                }
            }
            turn.refined["intent"] = "agent".into();
            turn.refined["_multi_task_queue"] = queued.into();
            turn.refined["_multi_task_active_idx"] = 0.into();
            return kernel_agent_handler(app, turn).await;
        }
        let parts = plan_swarm(app, &turn.last_user_text, &turn.messages).await?;
        if parts.is_empty() {
            crate::info!("multi_task: nothing to split, so the whole council answers");
            turn.force_council = true;
            return kernel_agent_handler(app, turn).await;
        }
        if parts.len() == 1 && !app.part::<Settings>().swarm_trust_atomic {
            turn.refined["intent"] = "agent".into();
            turn.refined["deep"] = true.into();
            return kernel_agent_handler(app, turn).await;
        }
        let live = live_agent_names(app).await;
        let dag = agent_dag_from_tasks(app, &parts, Some(&live), false);
        let swarm = turn.swarm();
        respond_agent_dag(app, dag, Some(turn.refined), swarm).await
    })
}

/// The agent a client named, None when it named MiOS itself, or the refusal.
async fn named_agent(app: &Arc<App>, name: &Value) -> Result<Option<String>, Response> {
    let wrong = |message| refusal(400, "invalid_request_error", "invalid_agent", message);
    let Some(name) = name.as_str() else {
        return Err(wrong("force_delegate must name a registered agent"));
    };
    if name == "MiOS" {
        return Ok(None);
    }
    let agent = app.part::<AgentRegistry>().get(name);
    let Some(agent) = agent.filter(Value::is_object) else {
        return Err(wrong("force_delegate names an unknown agent"));
    };
    if agent["enabled"] == false
        || py::str_or_empty(&agent["endpoint"]).trim().is_empty()
        || !live_agent_names(app).await.contains(name)
    {
        return Err(unavailable("The requested agent is unavailable"));
    }
    Ok(Some(name.to_owned()))
}

fn refusal(status: u16, kind: &str, code: &str, message: &str) -> Response {
    let error = json!({"error": {"type": kind, "code": code, "message": message}});
    plain::json_reply(status, error)
}

fn unavailable(message: &str) -> Response {
    refusal(503, "server_error", "agent_unavailable", message)
}

/// Every live agent the council takes, or the refusal when there is none.
async fn council(app: &Arc<App>) -> Result<Vec<String>, Response> {
    let live = live_agent_names(app).await;
    if live.is_empty() {
        return Err(unavailable(
            "No agents are available for the requested council",
        ));
    }
    let (mut primary, _) = pick_agent(app, "");
    if !live.contains(&primary) {
        let agents = app.part::<AgentRegistry>().all();
        let first = agents.keys().find(|name| live.contains(*name));
        primary = first.cloned().unwrap_or_default();
    }
    if primary.is_empty() {
        return Ok(Vec::new());
    }
    let names = pick_fanout_agents(app, &primary, &live).into_iter();
    Ok(names
        .map(|(name, _)| name)
        .filter(|name| live.contains(name))
        .collect())
}

/// Dispatcher mode "agent", also the default for an unknown mode.
fn kernel_agent_handler<'a>(
    app: &'a Arc<App>,
    mut turn: Turn,
) -> BoxFuture<'a, Result<Response, String>> {
    Box::pin(async move {
        let explicit =
            turn.directed() || turn.force_tool || py::truthy(&turn.refined["target_agent"]);
        if turn.launch_followup.is_none() && !turn.last_user_text.is_empty() && !turn.incoming_turn
        {
            turn.launch_followup = launch_followup(app, &turn.last_user_text);
        }
        if let Some(followup) = &turn.launch_followup {
            let told = turn.messages.iter().any(|m| {
                m["role"] == "system" && py::str_or_empty(&m["content"]).contains(LAUNCH_CONTEXT)
            });
            if !told {
                let context = launch_context(followup, CHECK_WINDOWS);
                turn.messages
                    .push(json!({"role": "system", "content": context}));
            }
        } else if !turn.directed() && !turn.incoming_turn {
            let env = get_client_env();
            match missing_location(app, &turn.last_user_text, Some(&turn.refined), &env) {
                Missing::No => {}
                Missing::Mixed => turn.refined["_missing_location"] = true.into(),
                Missing::Pure => {
                    let reply = ask_for_location(app, &turn.last_user_text).await;
                    return Ok(prompt_response(
                        app,
                        reply,
                        turn.streaming,
                        &turn.chat_id,
                        &turn.model,
                    ));
                }
            }
        }
        let domain = routed_domain();
        let local = turn.refined.get("domain").map(py::str);
        let local = local.is_some_and(|domain| domain.contains("local_state")) && !turn.directed();
        let online = |refined: &Value| py::truthy(&refined["web"]) || py::truthy(&refined["news"]);
        if local
            && !online(&turn.refined)
            && domain.as_deref() != Some("web")
            && plan::needs_external_knowledge(app, &turn.last_user_text).await
        {
            crate::info!("a question about this machine needs facts from outside: web on");
            turn.refined["web"] = true.into();
            turn.refined["domain_type"] = "both".into();
            ctx::set(RoutedDomain(Some("both".into())));
        }
        if local && !online(&turn.refined) && app.part::<Settings>().local_state_fastpath {
            crate::info!("local state: answering from the local read tools");
            let answer = respond_local_state(app, turn.native()).await;
            return Ok(answer.unwrap_or_else(|| plain::json_reply(200, Value::Null)));
        }

        let mut delegate: Option<String> = None;
        let mut targets = Vec::new();
        if turn.force_council {
            targets = match council(app).await {
                Ok(names) => names,
                Err(refusal) => return Ok(refusal),
            };
            crate::info!("council fan-out: {}", targets.join(", "));
            // With several, a name the client gave as well still leads.
            delegate = match targets.as_slice() {
                [only] => Some(only.clone()),
                _ => turn
                    .force_delegate
                    .as_ref()
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            };
        } else {
            if let Some(name) = &turn.force_delegate {
                delegate = match named_agent(app, name).await {
                    Ok(name) => name,
                    Err(refusal) => return Ok(refusal),
                };
            }
            match &delegate {
                Some(name) => targets.push(name.clone()),
                None => {
                    let lanes = council_lanes(app, None).await;
                    targets.extend(lanes.into_iter().map(|(name, _)| name));
                }
            }
        }
        let native = NativeTurn {
            messages: turn.messages.clone().into(),
            tool_choice: turn.field("tool_choice"),
            force_delegate: delegate,
            target_agents: targets,
            explicit_route: Some(explicit),
            max_tokens: turn.field("max_tokens"),
            requested_model: Some(py::str_or_empty(&turn.body["model"])),
            chat_template_kwargs: turn.field("chat_template_kwargs"),
            ..turn.native()
        };
        Ok(respond_native_loop_direct(app, native).await)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::turn::NodeLive;

    async fn refused(reply: Response) -> (u16, String) {
        let status = reply.status().as_u16();
        let body = axum::body::to_bytes(reply.into_body(), 1 << 16).await;
        (status, String::from_utf8(body.unwrap().to_vec()).unwrap())
    }

    #[test]
    fn plans_and_answers_are_read_as_the_python_reads_them() {
        let chat = json!({"intent": "chat", "domain_type": "external", "web": false, "tasks": []});
        let with = |key: &str| {
            let mut plan = chat.clone();
            plan[key] = json!([1]);
            plan
        };
        for (label, plan, domain, forced, free) in [
            ("a conversation", chat.clone(), None, false, true),
            ("a domain", chat.clone(), Some("web"), false, false),
            ("a forced tool", chat.clone(), None, true, false),
            ("web", with("web"), None, false, false),
            ("a place", with("needs_location"), None, false, false),
            ("hints", with("hint_tools"), None, false, false),
            ("a calculation", with("_needs_compute"), None, false, false),
            ("an agent", json!({"intent": "agent"}), None, false, false),
        ] {
            assert_eq!(is_tool_free(&plan, domain, forced), free, "{label}");
        }

        let claim = r#"Done: {"success": true, "n": 1, "tool": "open_app"}"#;
        for (setting, text, found) in [
            (None, claim, true),
            (None, "🤝 worker output: ok", true),
            (None, r#"{"success": true} and {"tool": "x"}"#, false),
            (Some("Off"), claim, false),
        ] {
            let env = setting.map(|value| ("MIOS_VERITY_ANTIFAB_ENABLE", value));
            let app = App::for_test("", env.as_slice());
            assert_eq!(fabricates(&app, text), found, "{setting:?}: {text}");
        }

        let block =
            "Saved:\n- [0.82] Dog is Rex\n[0.59] Cat is Tom\n[1] dog is rex \n[0.6] Lives in é";
        assert_eq!(sure_facts(block), "- Dog is Rex\nLives in é");
        assert_eq!(sure_facts("no scores"), "");
        let followup = json!({"last_attempt": {"verb": "open", "target_name": "it's", "exit_code": 0,
            "window_match": true}});
        assert_eq!(
            launch_context(&followup, "Go."),
            "PRIOR LAUNCH CONTEXT: verb='open', target=\"it's\", status=None, exit_code=0, \
             window_match=True. Go."
        );
    }

    #[tokio::test]
    async fn only_agents_that_are_there_are_called() {
        let app = App::for_test("[agents.away]\nenabled = false\n", &[]);
        let (agents, live) = (app.part::<AgentRegistry>(), app.part::<NodeLive>());
        let worker = |at: &str| json!({"role": "research", "endpoint": at, "health_gate": true});
        for (name, agent, reachable) in [
            (
                "mobile",
                json!({"role": "mobile", "endpoint": "", "health_gate": true}),
                None,
            ),
            (
                "primary",
                json!({"role": "general", "endpoint": "http://primary/v1", "default": true}),
                Some(true),
            ),
            ("online", worker("http://online/v1"), Some(true)),
            ("offline", worker("http://offline/v1"), Some(false)),
            // Registered while the server runs.
            ("added", worker("http://added/v1"), Some(true)),
        ] {
            agents.insert(name, agent);
            if let Some(reachable) = reachable {
                live.mark(name, reachable);
            }
        }
        let nameless = r#"{"error":{"type":"invalid_request_error","code":"invalid_agent","message":"force_delegate must name a registered agent"}}"#;
        let unknown = r#"{"error":{"type":"invalid_request_error","code":"invalid_agent","message":"force_delegate names an unknown agent"}}"#;
        let absent = r#"{"error":{"type":"server_error","code":"agent_unavailable","message":"The requested agent is unavailable"}}"#;
        for (name, wanted) in [
            (json!("MiOS"), Ok(None)),
            (json!("online"), Ok(Some("online"))),
            (json!("added"), Ok(Some("added"))),
            (json!(true), Err((400, nameless))),
            (json!(["primary"]), Err((400, nameless))),
            (
                json!(["primary", {"role": "general"}]),
                Err((400, nameless)),
            ),
            (json!("nobody"), Err((400, unknown))),
            (json!("mobile"), Err((503, absent))),
            (json!("away"), Err((503, absent))),
            (json!("offline"), Err((503, absent))),
        ] {
            let got = match named_agent(&app, &name).await {
                Ok(found) => Ok(found),
                Err(reply) => Err(refused(reply).await),
            };
            let wanted = wanted
                .map(|found| found.map(str::to_owned))
                .map_err(|(status, body)| (status, body.to_owned()));
            assert_eq!(got, wanted, "{name}");
        }

        let mut members = council(&app).await.unwrap();
        members.sort();
        assert_eq!(members, ["added", "online"]);
        agents.replace(Default::default());
        let none = refused(council(&app).await.unwrap_err()).await;
        let wanted = r#"{"error":{"type":"server_error","code":"agent_unavailable","message":"No agents are available for the requested council"}}"#;
        assert_eq!(none, (503, wanted.to_owned()));
        let gone = refused(unavailable("Gone")).await.1.replace(' ', "");
        let wanted =
            r#"{"error":{"type":"server_error","code":"agent_unavailable","message":"Gone"}}"#;
        assert_eq!(gone, wanted);
    }
}
