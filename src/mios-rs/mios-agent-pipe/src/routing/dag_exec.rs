// AI-hint: Runs a graph of agent and tool nodes level by level or saturated, with checkpoints, retries, deepening, deadlines and live events.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_exec.py, src/mios-rs/mios-agent-pipe/src/routing/dag_validate.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_plan.rs, src/mios-rs/mios-agent-pipe/src/routing/swarm.rs
//! A result is `{success, summary, nodes_total, nodes_executed, node_results, run_id}`, plus `timed_out` (and `superseded` when
//! streaming) for a run that was stopped. Running a graph changes its nodes: `prompt` and `args` gain the facts found so
//! far, and `_grounding` the research added while deepening, which the synthesis reads afterwards.
//! Each step of a run is stored under its `run_id` before it is shown.
mod shown;

use self::shown::Shown;
use super::{
    agent_call::{call_agent_complete, KvForkParent},
    agentreg::{agent_lane, role_system, AgentRegistry},
    dag_plan::parse_research_claims,
    dag_validate::{dep_ids, validate_dag},
    jsonsalvage::loads_lenient,
    planner::dag_levels,
    reflect::{judge_answer_satisfied, reflect_on_step_failure},
    run_template::capture_run_template,
    sse::visible_thinking_payload,
    toolsurface::worker_tools_surface_async,
    web_research::web_research_enrich,
};
use crate::{
    access::{
        hitlflow::action_hash,
        policy::{agent_rbac_filter, user_rbac_filter},
    },
    app::{App, Part},
    context::{
        grounding::env_grounding,
        scratchpad::{scratchpad_note, scratchpad_render},
        tokenize::count_messages,
    },
    ctx, db,
    dbwrite::{db_create, db_fire_post, tool_call_sql, Create},
    dispatch::dispatch_mios_verb,
    federation::a2a_client::{a2a_extract_text, a2a_send_message_to_peer},
    kernel::config::{env_set, toml_section, Config},
    observability::{run_history::RunHistory, session_events::sanitize_tool_text},
    py,
    scheduler::sched::lane_tool_cap,
    server::{
        registries::{agent_contract, conv_key},
        settings::Settings,
    },
    streaming::{call_agent_stream, StreamEvent, StreamSink, StreamTag},
};
use futures_util::{
    future::{join_all, BoxFuture},
    stream::{self, FuturesUnordered},
    Stream, StreamExt,
};
use regex::{Captures, Regex};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    pin::{pin, Pin},
    sync::{
        atomic::{AtomicI64, AtomicUsize, Ordering::SeqCst},
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{sleep, sleep_until, timeout, Instant},
};

/// RUN_TEMPLATE_ENABLE: MIOS_RUN_TEMPLATE, then `[run_template].enable`, on by default.
pub fn run_template_enable(app: &App) -> bool {
    let text = env_set(app, "MIOS_RUN_TEMPLATE").unwrap_or_else(|| {
        toml_section(app, "run_template")
            .get("enable")
            .map_or_else(|| "true".to_owned(), py::str)
    });
    matches!(text.trim().to_lowercase().as_str(), "1" | "true" | "yes")
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn seconds(count: f64) -> Duration {
    Duration::try_from_secs_f64(count.max(0.0)).unwrap_or(Duration::MAX)
}

/// The moment that many seconds from now; None for one too far away to happen.
fn after(count: f64) -> Option<Instant> {
    Instant::now().checked_add(seconds(count))
}

/// `str(node.get(key, ""))`
fn text(node: &Value, key: &str) -> String {
    node.get(key).map_or_else(String::new, py::str)
}

/// An agent's registry entry; {} when it has none.
fn agent_cfg(app: &App, name: &str) -> Value {
    app.part::<AgentRegistry>()
        .get(name)
        .unwrap_or_else(|| json!({}))
}

/// The agent a node names; None for a tool node.
fn agent_of(node: &Value) -> Option<String> {
    node.get("agent")
        .filter(|name| py::truthy(name))
        .map(py::str)
}

fn node_id(node: &Value) -> String {
    node.get("id").map_or_else(|| "?".to_owned(), py::str)
}

/// What a result says ran when the node itself could not say.
fn node_tool(node: &Value) -> String {
    let tool = py::str_or_empty(&node["tool"]);
    match agent_of(node) {
        Some(agent) if tool.is_empty() => format!("agent:{agent}"),
        _ => tool,
    }
}

fn failed(node: &Value, why: &str) -> Value {
    let id = node_id(node);
    json!({"success": false, "node_id": id, "tool": node_tool(node), "args": {},
           "output": format!("node {id} {why}")})
}

/// The result of a run that gave none of its own.
fn stopped(dag: &Value, run_id: &str) -> Value {
    json!({"success": false, "summary": summary(dag),
           "nodes_total": dag["nodes"].as_array().map_or(0, Vec::len),
           "nodes_executed": 0, "node_results": [], "run_id": run_id})
}

fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

/// The run a plan says it belongs to.
fn planned_run_id(dag: &Value) -> Option<String> {
    Some(py::str_or_empty(&dag["run_id"])).filter(|id| RunHistory::is_run_id(id))
}

/// What the history keeps of a node's result: how it went, and its output only as a size and a hash.
fn outcome(node: &Value, res: &Value) -> Value {
    let output = sanitize_tool_text(&py::str_or_empty(&res["output"]));
    let or = |own: &Value, other: &dyn Fn() -> String| match py::str_or_empty(own) {
        own if own.is_empty() => other(),
        own => own,
    };
    let attempts = res.get("attempts").unwrap_or(&res["retries"]);
    json!({
        "node_id": or(&res["node_id"], &|| py::str_or_empty(&node["id"])),
        "tool": or(&res["tool"], &|| node_tool(node)),
        "success": py::truthy(&res["success"]),
        "latency_ms": py::int(&res["latency_ms"]).unwrap_or(0),
        "attempts": py::int(attempts).unwrap_or(0),
        "output_chars": py::len(&output),
        "output_sha256": sha256_hex(&output),
    })
}

fn summary(dag: &Value) -> Value {
    dag.get("summary").cloned().unwrap_or_else(|| json!(""))
}

// ---- one run -----------------------------------------------------------------------------------

/// What a run tells the stream that shows it.
enum DagEvent {
    Engage(Value),
    Done(Value, Value),
    Agent(StreamEvent),
}

#[derive(Default)]
struct Found {
    /// The successful results by node id, for `#E` references.
    by_id: HashMap<String, Value>,
    /// The same by `action_hash`: an equal action is not run twice.
    by_action: HashMap<String, Value>,
}

/// What the nodes of one run share.
struct Run<'a> {
    app: &'a Arc<App>,
    set: Arc<Settings>,
    session_id: Option<&'a str>,
    summary: Value,
    events: Option<mpsc::Sender<DagEvent>>,
    history: RunHistory<'a>,
    found: Mutex<Found>,
    /// First answers given, and how many the round waits for. Fast nodes look for more until all are in.
    answered: AtomicUsize,
    expected: AtomicUsize,
}

impl Run<'_> {
    fn session(&self) -> Option<&str> {
        self.session_id.filter(|id| !id.is_empty())
    }

    /// An id as it stands inside a quoted SQL text.
    fn quoted(id: &str) -> String {
        id.replace('\\', "\\\\").replace('\'', "\\'")
    }

    fn all_answered(&self) -> bool {
        self.answered.load(SeqCst) >= self.expected.load(SeqCst)
    }

    fn slow(&self, lane: &str) -> bool {
        self.set.slow_lanes.contains(lane)
    }

    async fn emit(&self, event: impl FnOnce() -> DagEvent) {
        if let Some(events) = &self.events {
            // No receiver: the reader has left, and this run is about to be dropped.
            let _ = events.send(event()).await;
        }
    }

    /// A node is about to start; `id` is how the history names it.
    async fn started(&self, node: &Value, id: &str) {
        let step = json!({"node_id": id, "tool": node_tool(node)});
        let what = format!("DAG node {} started", node_id(node));
        self.history.append("node.started", true, &what, step).await;
    }

    /// Store and show how a node went.
    async fn done(&self, node: &Value, res: &Value) {
        let what = format!("DAG node {} completed", node_id(node));
        self.history
            .append(
                "node.completed",
                py::truthy(&res["success"]),
                &what,
                outcome(node, res),
            )
            .await;
        self.emit(|| DagEvent::Done(node.clone(), res.clone()))
            .await;
    }

    /// One row in the background.
    fn store(&self, table: &str, fields: &Value, stamp: &str) {
        let options = Create {
            now_fields: &[stamp],
            ..Create::default()
        };
        db_fire_post(self.app, db_create(self.app, table, fields, options));
    }

    fn found_results(&self) -> MutexGuard<'_, Found> {
        held(&self.found)
    }

    /// Keep what a node found for the nodes after it.
    fn keep(&self, id: &str, res: &Value) {
        let mut found = self.found_results();
        found.by_id.insert(id.to_owned(), res.clone());
        if let Some(action) = res["_act"].as_str() {
            found.by_action.insert(action.to_owned(), res.clone());
        }
    }

    /// The earlier result of the same action, as this node's own.
    fn repeated(&self, action: &str, id: &str) -> Option<Value> {
        let mut res = self.found_results().by_action.get(action).cloned()?;
        res["repeat_of"] = res["node_id"].take();
        res["node_id"] = json!(id);
        Some(res)
    }

    /// The tool call row that links a node's taint to the session, and the note other agents read.
    fn record(&self, node: &Value, res: &Value) {
        let output = py::str_or_empty(&res["output"]);
        if py::truthy(&res["repeat_of"]) {
            let (tool, id, first) = (&res["tool"], &res["node_id"], &res["repeat_of"]);
            let row = json!({
                "source": "mios-agent-pipe", "kind": "action_repeat_dedup", "severity": "info",
                "summary": format!("node {} == {} ({})", py::str(id), py::str(first), py::str(tool)),
                "payload": {"tool": tool, "node_id": id, "repeat_of": first},
            });
            self.store("event", &row, "ts");
        } else {
            let row = json!({
                "tool": text(res, "tool"),
                "args": res.get("args").filter(|args| args.is_object()).unwrap_or(&json!({})),
                "result_preview": py::head(&sanitize_tool_text(&output), 500),
                "success": py::truthy(&res["success"]),
                "latency_ms": py::int(&res["latency_ms"]).unwrap_or(0),
                "tainted": py::truthy(&res["tainted"]),
                "taint_reason": res.get("taint_reason").filter(|why| py::truthy(why)),
            });
            let sql = tool_call_sql(self.app, &row, self.session_id.unwrap_or(""));
            db_fire_post(self.app, sql);
        }
        let mut who = py::str_or_empty(&res["tool"]);
        if who.is_empty() {
            who = format!("agent:{}", agent_of(node).unwrap_or_else(|| "?".into()));
        }
        scratchpad_note(self.app, &who, &output, "", "dag");
    }

    // ---- one node ------------------------------------------------------------------------------

    /// A node, then its extra passes while others still work. Err is what stopped it without a result.
    async fn node(&self, node: &mut Value, deepen: bool) -> Result<Value, String> {
        let res = self.ledgered(node).await?;
        self.answered.fetch_add(1, SeqCst);
        if deepen && self.deepens(node) && !self.all_answered() {
            return Ok(self.deepen(node, res).await);
        }
        Ok(res)
    }

    fn deepens(&self, node: &Value) -> bool {
        agent_of(node).is_some_and(|name| {
            let lane = agent_lane(self.app, &agent_cfg(self.app, &name));
            self.set.deepen_lanes.contains(&lane)
        })
    }

    /// `core` between its two progress rows, with the session's facts put in before and its claims stored after.
    async fn ledgered(&self, node: &mut Value) -> Result<Value, String> {
        let agent = text(node, "agent");
        let tool = text(node, "tool").trim().to_owned();
        let task = match py::str_or_empty(&node["prompt"]) {
            prompt if prompt.is_empty() => tool.clone(),
            prompt => prompt,
        };
        let label = match agent.as_str() {
            "" => format!("tool:{tool}"),
            agent => format!("agent:{agent}"),
        };
        let progress = |state: &str, stamp: &str| {
            if let Some(session) = self.session() {
                let row =
                    json!({"session_id": session, "agent": label, "task": task, "state": state});
                self.store("progress_ledger", &row, stamp);
            }
        };
        progress("assigned", "assigned_at");

        let research = py::truthy(&node["web"]) || py::truthy(&node["news"]);
        if py::truthy(&node["local_state"]) || !research {
            if let Some(facts) = self.facts().await {
                add_facts(node, &facts);
            }
        }

        let res = self.core(node).await?;

        let success = py::truthy(&res["success"]);
        progress(
            if success { "completed" } else { "stalled" },
            "completed_at",
        );
        if let Some(session) = self.session().filter(|_| research && success) {
            for found in parse_research_claims(&py::str_or_empty(&res["output"])) {
                let source = Some(&found["source"]).filter(|source| py::truthy(source));
                let row = json!({"session_id": session, "claim": found["claim"],
                                 "source": source.unwrap_or(&json!("web_search"))});
                self.store("fact_ledger", &row, "ts");
            }
        }
        Ok(res)
    }

    /// The session's stored facts as a block of text; None when it holds none.
    async fn facts(&self) -> Option<String> {
        let session = self.session()?;
        let select = "SELECT claim, source FROM fact_ledger WHERE session_id = ";
        let answer = db::read(
            self.app,
            &format!("{select}'{}'", Self::quoted(session)),
            Some(&format!("{select}%(session_id)s")),
            &json!({"session_id": session}),
        )
        .await;
        fact_block(&db::rows(answer))
    }

    async fn core(&self, node: &Value) -> Result<Value, String> {
        #[cfg(test)]
        if let Some(tests::Nodes(run)) = ctx::get::<tests::Nodes>() {
            return run(node.clone(), self.events.clone()).await;
        }
        match agent_of(node) {
            Some(agent) => self.agent_node(node, &agent).await,
            None => self.tool_node(node).await,
        }
    }

    async fn agent_node(&self, node: &Value, name: &str) -> Result<Value, String> {
        let (app, set) = (self.app, &self.set);
        let id = node_id(node);
        let cfg = agent_cfg(app, name);
        let tool = format!("agent:{name}");
        let prompt = substitute_text(
            &py::str_or_empty(&node["prompt"]),
            &self.found_results().by_id,
        );
        let action = action_hash(&tool, &json!({"prompt": prompt}));
        if let Some(res) = self.repeated(&action, &id) {
            return Ok(res);
        }
        let started = Instant::now();
        let result = |text: String, retries: i64| {
            json!({
                "success": !text.is_empty(), "output": text,
                "latency_ms": started.elapsed().as_millis() as u64,
                "tool": tool, "args": {}, "node_id": id, "retries": retries, "_act": action,
            })
        };
        let peer = [&node["a2a_peer_id"], &cfg["a2a_peer_id"]]
            .into_iter()
            .find(|peer| py::truthy(peer));
        if let Some(peer) = peer {
            let env = a2a_send_message_to_peer(app, &py::str(peer), &prompt, self.session_id).await;
            return Ok(result(a2a_extract_text(&env), 0));
        }

        let mut messages = Vec::new();
        let mut say = |role: &str, content: String| {
            messages.push(json!({"role": role, "content": content}));
        };
        let contract = agent_contract(app);
        if !contract.is_empty() {
            let place = env_grounding(app).await?;
            say("system", format!("{contract}\n\n{place}"));
        }
        for block in [role_system(app, name), scratchpad_render(app)] {
            if !block.is_empty() {
                say("system", block);
            }
        }
        say("user", prompt.clone());

        let lane = agent_lane(app, &cfg);
        let slow = self.slow(&lane);
        let (max_tokens, window, deadline) = if slow {
            (
                set.dag_node_slow_max_tokens,
                set.worker_tool_ctx_slow,
                set.dag_node_deadline_slow_s,
            )
        } else {
            (
                set.dag_node_max_tokens,
                set.worker_tool_ctx,
                set.dag_node_deadline_s,
            )
        };
        let mut body = json!({"model": model_of(&cfg, name), "messages": messages,
                              "max_tokens": max_tokens});
        if set.kv_fork_enable {
            ctx::set(KvForkParent(conv_key()));
        }
        // A slow lane that already has its research only reasons over it.
        let reason_only =
            py::truthy(&node["_no_tools"]) || (slow && py::truthy(&node["_grounding"]));
        if set.worker_tools_enable && !reason_only {
            let tools = worker_tools_surface_async(app, lane_tool_cap(app, &lane), &prompt).await;
            let tools = user_rbac_filter(app, agent_rbac_filter(app, name, tools));
            if !tools.is_empty() {
                let tools = Value::Array(tools);
                let fitted = self.fit_context(&messages, &tools, &lane, window);
                body["tools"] = tools;
                body["num_ctx"] = json!(fitted);
                body["_allow_write"] = json!(true);
            }
        } else if slow {
            body["num_ctx"] = json!(window);
        }
        if self.events.is_some() {
            body = visible_thinking_payload(body, Some(&cfg), node.get("_chat_template_kwargs"));
        }
        if py::str_or_empty(&node["format"]).to_lowercase() == "json" {
            body["response_format"] = json!({"type": "json_object"});
        }

        let sink = self.events.clone().map(|events| {
            Arc::new(NodeSink {
                events,
                node_id: id.clone(),
                attempt: AtomicI64::new(-1),
            })
        });
        let attempts = self.attempts(name, &cfg, &body, sink);
        let (text, retries) = match timeout(seconds(deadline), attempts).await {
            Ok(answered) => answered?,
            Err(_) => {
                crate::warning!(
                    "DAG node {id} (agent:{name} lane={lane}) exceeded {deadline:.0}s -> abandoned"
                );
                (String::new(), 0)
            }
        };
        Ok(result(text, retries))
    }

    /// The agent's answer and how often it was asked again; an empty answer goes to its CPU copy first.
    async fn attempts(
        &self,
        name: &str,
        cfg: &Value,
        body: &Value,
        sink: Option<Arc<NodeSink>>,
    ) -> Result<(String, i64), String> {
        let headers = [("Content-Type".to_owned(), "application/json".to_owned())];
        let ask = |prefer_cpu: bool| {
            let (sink, headers) = (sink.clone(), &headers);
            async move {
                let (_, text) = match sink {
                    Some(sink) => {
                        call_agent_stream(
                            self.app, name, cfg, body, headers, sink, prefer_cpu, None,
                        )
                        .await
                    }
                    None => {
                        call_agent_complete(self.app, name, cfg, body, headers, prefer_cpu).await?
                    }
                };
                Ok::<String, String>(text.trim().to_owned())
            }
        };
        let mut text = ask(false).await?;
        if text.is_empty() && py::truthy(&cfg["cpu_endpoint"]) && py::truthy(&cfg["cpu_model"]) {
            text = ask(true).await?;
        }
        let mut retries = 0;
        while text.is_empty() && retries < self.set.dag_node_retry {
            retries += 1;
            sleep(Duration::from_millis(400)).await;
            text = ask(false).await?;
        }
        Ok((text, retries))
    }

    /// The context size for a request with tools: enough for it, up to the configured limit.
    fn fit_context(&self, messages: &[Value], tools: &Value, lane: &str, want: i64) -> i64 {
        if !self.set.ctx_fit || self.slow(lane) {
            return want;
        }
        let needed = count_messages(self.app, messages, Some(tools)) + 512;
        want.max(needed.min(self.set.worker_tool_ctx_max))
    }

    async fn tool_node(&self, node: &Value) -> Result<Value, String> {
        let id = node_id(node);
        let mut tool = text(node, "tool").trim().to_owned();
        let mut args = substitute_refs(&node["args"], &self.found_results().by_id)?;
        let action = action_hash(&tool, &args);
        if let Some(res) = self.repeated(&action, &id) {
            return Ok(res);
        }
        let mut res = dispatch_mios_verb(self.app, &tool, &args, self.session_id).await?;
        if !py::truthy(&res["success"]) {
            let step = json!({"id": id, "tool": tool, "args": args});
            let plan = json!({"summary": self.summary});
            let correction =
                reflect_on_step_failure(self.app, &step, &res, &plan, self.session_id).await;
            if let Some(step) = correction.filter(|step| py::truthy(&step["tool"])) {
                tool = py::str(&step["tool"]);
                args = substitute_refs(&step["args"], &self.found_results().by_id)?;
                res = dispatch_mios_verb(self.app, &tool, &args, self.session_id).await?;
            }
        }
        let mut attempts = 0;
        let limit = self.app.part::<Config>().planner_reflexion_cap;
        while !py::truthy(&res["success"]) && attempts < limit {
            attempts += 1;
            sleep(Duration::from_millis(500)).await;
            res = dispatch_mios_verb(self.app, &tool, &args, self.session_id).await?;
        }
        for (key, value) in [
            ("node_id", json!(id)),
            ("tool", json!(tool)),
            ("args", args),
            ("attempts", json!(attempts)),
            ("_act", json!(action)),
        ] {
            res[key] = value;
        }
        Ok(res)
    }

    /// Extra passes that look for what the first answer lacks, until every node has its first answer.
    async fn deepen(&self, node: &mut Value, mut res: Value) -> Value {
        let set = &self.set;
        let name = text(node, "agent");
        let cfg = agent_cfg(self.app, &name);
        let question = ["_base_query", "title", "prompt"]
            .iter()
            .map(|key| &node[*key])
            .find(|value| py::truthy(value))
            .map_or_else(String::new, py::str);
        let question = py::head(&question, 200).to_owned();
        let mut grounding = py::str_or_empty(&node["_grounding"]);
        let refined = node
            .get("_refined")
            .is_some_and(|plan| plan.is_object() && py::truthy(plan));
        let fetch = set.deepen_fetch && refined && !question.is_empty();
        let mut out = py::str_or_empty(&res["output"]).trim().to_owned();
        let (mut passes, mut fetched) = (0, 0);
        let end = after(set.deepen_deadline_s);
        let left = || {
            end.map_or(Duration::MAX, |end| {
                end.saturating_duration_since(Instant::now())
            })
        };
        // At least a second for a call, even at the very end.
        let budget = |most: f64| left().min(seconds(most)).max(Duration::from_secs(1));
        while passes < set.deepen_max_iters && !left().is_zero() && !self.all_answered() {
            if set.deepen_early_exit && !question.is_empty() && !out.is_empty() {
                let judged = judge_answer_satisfied(self.app, &question, &out);
                if let Ok(true) = timeout(budget(set.deepen_judge_timeout_s), judged).await {
                    crate::info!("deepen: {name} satisfied -> early exit after {passes} pass(es)");
                    break;
                }
            }
            passes += 1;
            if left().is_zero() {
                break;
            }
            if fetch && !self.all_answered() {
                let plan = node.get_mut("_refined");
                let research = web_research_enrich(self.app, &question, plan, None, true);
                let new = timeout(budget(set.deepen_web_timeout_s), research)
                    .await
                    .unwrap_or_default();
                if !new.is_empty() && !grounding.contains(py::head(&new, 160)) {
                    let joined = format!("{grounding}\n\n{new}");
                    grounding = py::head(joined.trim(), 24000).to_owned();
                    fetched += 1;
                }
                if left().is_zero() || self.all_answered() {
                    break;
                }
            }
            let body = json!({
                "model": model_of(&cfg, &name),
                "messages": [{"role": "user", "content": coverage_prompt(&question, &out, &grounding)}],
                "max_tokens": set.dag_node_max_tokens,
            });
            let headers = [("Content-Type".to_owned(), "application/json".to_owned())];
            let ask = call_agent_complete(self.app, &name, &cfg, &body, &headers, false);
            if let Ok(Ok((_, more))) = timeout(budget(f64::INFINITY), ask).await {
                let more = more.trim();
                let opening = py::head(more, 120).to_lowercase();
                if !more.is_empty() && !out.to_lowercase().contains(&opening) {
                    out = format!("{out}\n\n{more}").trim().to_owned();
                }
            }
        }
        if passes > 0 {
            crate::info!(
                "deepen: {name} did {passes} coverage pass(es) (+{fetched} detail-fill fetch) until barrier"
            );
            res["success"] = json!(!out.is_empty());
            res["output"] = json!(out);
            res["deepened"] = json!(passes);
            res["fetched"] = json!(fetched);
            node["_grounding"] = json!(grounding);
        }
        res
    }

    // ---- the order of the nodes ----------------------------------------------------------------

    /// Every node starts as soon as those it waits for have succeeded; one behind a failure is skipped.
    async fn saturated(&self, nodes: Vec<&mut Value>, deepen: bool) -> (bool, Vec<Value>) {
        #[derive(Clone, Copy, PartialEq)]
        enum State {
            Pending,
            Running,
            Succeeded,
            Failed,
        }
        use State::*;

        let ids: Vec<String> = nodes.iter().map(|node| node_id(node)).collect();
        let place: HashMap<&str, usize> = ids
            .iter()
            .enumerate()
            .map(|(at, id)| (id.as_str(), at))
            .collect();
        let deps: Vec<Vec<usize>> = nodes
            .iter()
            .map(|node| {
                let deps = dep_ids(node).into_iter();
                deps.filter_map(|dep| place.get(dep.as_str()).copied())
                    .collect()
            })
            .collect();
        self.expected.store(nodes.len(), SeqCst);
        let mut slots: Vec<Option<&mut Value>> = nodes.into_iter().map(Some).collect();
        let mut state = vec![Pending; ids.len()];
        let mut results = Vec::new();
        let mut running = FuturesUnordered::new();
        let mut landed = VecDeque::new();
        let start = |at: usize, node| {
            ctx::scope(async move {
                let node: &mut Value = node;
                let res = self.node(node, deepen).await;
                (at, node, res)
            })
        };
        loop {
            let ready = |at: &usize| {
                state[*at] == Pending && deps[*at].iter().all(|dep| state[*dep] == Succeeded)
            };
            let doomed = |at: &usize| {
                state[*at] == Pending && deps[*at].iter().any(|dep| state[*dep] == Failed)
            };
            let pending = |at: &usize| state[*at] == Pending;
            let mut all = 0..ids.len();
            if let Some(at) = all.clone().find(doomed) {
                state[at] = Failed;
                self.expected.fetch_sub(1, SeqCst);
                if let Some(node) = slots[at].take() {
                    let res = failed(node, "skipped: dependency failed");
                    self.record(node, &res);
                    meanwhile(&mut running, &mut landed, self.done(node, &res)).await;
                    results.push(res);
                }
                continue;
            }
            // Nodes that only wait for each other: one has to go first.
            let stuck = running.is_empty() && landed.is_empty();
            if let Some(at) = all
                .clone()
                .find(ready)
                .or_else(|| all.find(pending).filter(|_| stuck))
            {
                state[at] = Running;
                if let Some(node) = slots[at].take() {
                    let engage = async {
                        self.started(node, &ids[at]).await;
                        self.emit(|| DagEvent::Engage(node.clone())).await;
                    };
                    meanwhile(&mut running, &mut landed, engage).await;
                    running.push(start(at, node));
                }
                continue;
            }
            let next = match landed.pop_front() {
                Some(done) => Some(done),
                None => running.next().await,
            };
            let Some((at, node, res)) = next else { break };
            let res = res.unwrap_or_else(|why| failed(node, &format!("raised: {why}")));
            self.record(node, &res);
            state[at] = if py::truthy(&res["success"]) {
                self.keep(&ids[at], &res);
                Succeeded
            } else {
                Failed
            };
            meanwhile(&mut running, &mut landed, self.done(node, &res)).await;
            results.push(res);
        }
        (!state.contains(&Failed), results)
    }

    /// Rounds of nodes that do not depend on each other; a round with a failure is the last.
    async fn levels(&self, nodes: &mut [Value], deepen: bool) -> (bool, Vec<Value>) {
        let order: Vec<Vec<String>> = dag_levels(nodes)
            .iter()
            .map(|level| level.iter().map(node_id).collect())
            .collect();
        let mut slots: HashMap<String, &mut Value> = nodes
            .iter_mut()
            .filter(|node| node.get("id").is_some())
            .map(|node| (node_id(node), node))
            .collect();
        let mut results = Vec::new();
        let mut all_ok = true;
        for (at, level) in order.iter().enumerate() {
            let mut level: Vec<&mut Value> =
                level.iter().filter_map(|id| slots.remove(id)).collect();
            for node in &level {
                self.started(node, &py::str_or_empty(&node["id"])).await;
            }
            for node in &level {
                self.emit(|| DagEvent::Engage((*node).clone())).await;
            }
            let agents = level.iter().filter(|node| agent_of(node).is_some());
            let deepen = deepen && agents.count() > 1;
            self.answered.store(0, SeqCst);
            self.expected.store(level.len(), SeqCst);
            let answers = join_all(
                level
                    .iter_mut()
                    .map(|node| ctx::scope(self.node(node, deepen))),
            )
            .await;
            let mut round = Vec::new();
            for (node, answer) in level.iter().zip(answers) {
                let raised = answer.as_ref().err().map(|why| json!(why));
                let res = answer.unwrap_or_else(|why| failed(node, &format!("raised: {why}")));
                self.record(node, &res);
                if py::truthy(&res["success"]) {
                    self.keep(&node_id(node), &res);
                } else {
                    all_ok = false;
                }
                self.done(node, &res).await;
                round.push(raised.unwrap_or_else(|| res.clone()));
                results.push(res);
            }
            self.checkpoint(at + 1, round);
            if !all_ok {
                break;
            }
        }
        (all_ok, results)
    }

    /// The results of one round of this run. They are a record: no run resumes from them.
    fn checkpoint(&self, round: usize, results: Vec<Value>) {
        let Some(session) = self.session() else {
            return;
        };
        let key = format!("{session}:{}:superstep_{round}", self.history.run_id());
        let quoted = py::dumps(&json!(key));
        db_fire_post(self.app, format!("DELETE FROM session WHERE id = {quoted}"));
        let row = json!({"id": key, "kind": "checkpoint", "owui_chat_id": session,
                         "meta": {"level_res": results}});
        self.store("session", &row, "ts");
    }
}

/// Wait for `work` while the running nodes go on. They share the event channel with it, so a node left unpolled could
/// hold the place `work` is waiting for.
async fn meanwhile<S: Stream + Unpin, T>(
    running: &mut S,
    landed: &mut VecDeque<S::Item>,
    work: impl Future<Output = T>,
) -> T {
    let mut work = pin!(work);
    loop {
        tokio::select! {
            biased;
            out = &mut work => return out,
            Some(done) = running.next() => landed.push_back(done),
        }
    }
}

/// `run_id`: the run this is a part of, which may have stored steps already; None for a new one.
async fn run_dag(
    app: &Arc<App>,
    dag: &mut Value,
    session_id: Option<&str>,
    events: Option<mpsc::Sender<DagEvent>>,
    deepen: bool,
    run_id: Option<String>,
) -> Value {
    capture_run_template(app, dag, session_id);
    let verdict = validate_dag(dag);
    let mut repaired = (!verdict.is_valid).then(|| {
        crate::warning!(
            "DAG validation failed (status={}); remediating to linear order",
            verdict.status
        );
        let mut plan = dag.clone();
        plan["nodes"] = verdict.remediation_order.into();
        plan
    });
    let plan = repaired.as_ref().unwrap_or(dag);
    let plan_hash = sha256_hex(&py::json(plan).compact(true, false));
    let mut total = plan["nodes"].as_array().map_or(0, Vec::len);

    let resume = run_id.is_some();
    let run_id = run_id.unwrap_or_else(py::uuid_hex);
    let history = RunHistory::new(app, run_id.clone(), session_id, resume);
    let before = if resume {
        history.load().await
    } else {
        Vec::new()
    };
    let begun = before.iter().find(|event| event.kind == "dag.started");
    if begun.is_some_and(|event| event.payload["plan_hash"] != plan_hash.as_str()) {
        crate::warning!("DAG run {run_id} was resumed with a different plan");
        let mut result = stopped(plan, &run_id);
        result["error"] = json!("run_id_plan_mismatch");
        return result;
    }
    let (kind, what) = if before.is_empty() {
        ("dag.started", "DAG run started")
    } else {
        ("dag.resumed", "DAG run resumed")
    };
    let step = json!({"plan_hash": plan_hash, "nodes_total": total});
    history.append(kind, true, what, step).await;

    let mut run = Run {
        app,
        set: app.part::<Settings>(),
        session_id,
        summary: summary(dag),
        events,
        history,
        found: Mutex::default(),
        answered: AtomicUsize::new(0),
        expected: AtomicUsize::new(0),
    };
    let nodes: &mut [Value] = repaired
        .as_mut()
        .unwrap_or(dag)
        .get_mut("nodes")
        .and_then(Value::as_array_mut)
        .map_or(&mut [], Vec::as_mut_slice);
    let (success, results) = if run.set.swarm_saturate {
        let nodes: Vec<&mut Value> = nodes
            .iter_mut()
            .filter(|node| node.get("id").is_some())
            .collect();
        total = nodes.len();
        let agents = nodes.iter().filter(|node| agent_of(node).is_some());
        let deepen = deepen && agents.count() > 1;
        run.saturated(nodes, deepen).await
    } else {
        run.levels(nodes, deepen).await
    };
    // The reader has everything to show; the turn deadline no longer applies to the last step.
    run.events = None;
    let what = match success {
        true => "DAG run completed",
        false => "DAG run completed with failures",
    };
    let step = json!({"success": success, "nodes_total": total, "nodes_executed": results.len()});
    run.history
        .append("dag.completed", success, what, step)
        .await;
    json!({"success": success, "summary": run.summary, "nodes_total": total,
           "nodes_executed": results.len(), "node_results": results, "run_id": run_id})
}

// ---- entry points ------------------------------------------------------------------------------

/// Without a turn deadline, events or deepening; a node that fails is part of the result.
pub fn execute_dag<'a>(
    app: &'a Arc<App>,
    dag: &'a mut Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    let run_id = planned_run_id(dag);
    Box::pin(run_dag(app, dag, session_id, None, false, run_id))
}

/// `execute_dag` under the turn deadline. Dropping this future stops every node, as cancelling the caller does in Python.
/// A client that leaves meanwhile ends the whole request, unless `request_cancel_enable` is off.
/// Without a `run_id` the plan's own is used, or a new one.
pub fn execute_dag_bounded<'a>(
    app: &'a Arc<App>,
    dag: &'a mut Value,
    session_id: Option<&'a str>,
    deepen_barrier: bool,
    run_id: Option<String>,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let run_id = run_id.or_else(|| planned_run_id(dag));
        let run_id = run_id.unwrap_or_else(py::uuid_hex);
        let settings = app.part::<Settings>();
        let _ends = settings.request_cancel_enable.then(ctx::ends_with_client);
        let limit = settings.turn_deadline_s;
        let id = Some(run_id.clone());
        let run = run_dag(app, dag, session_id, None, deepen_barrier, id);
        if let Ok(result) = timeout(seconds(limit), run).await {
            return result;
        }
        crate::warning!("non-streaming turn deadline {limit:.0}s exceeded -> partial result");
        let mut result = stopped(dag, &run_id);
        result["timed_out"] = json!(true);
        result
    })
}

pub enum DagItem {
    /// One server-sent event, ready to send.
    Event(String),
    /// Always the last item: the result, and the graph as the run left it.
    Result { result: Value, dag: Value },
}

pub type DagStream = Pin<Box<dyn Stream<Item = DagItem> + Send>>;

/// Dropping the stream stops the run. A new run for the same chat, except "" and "default", supersedes the one before it.
/// `run_id` is a new one.
pub fn execute_dag_emitting(
    app: &Arc<App>,
    dag: Value,
    session_id: Option<String>,
    chat_id: String,
    model: String,
    deepen_barrier: bool,
    run_id: String,
) -> DagStream {
    let app = app.clone();
    let (send, receive) = mpsc::channel(1);
    let task = ctx::spawn_owned(async move {
        let session = session_id.as_deref();
        let shown = Shown::new(&app, &chat_id, &model);
        let last = emitting(shown, dag, session, deepen_barrier, run_id, &send).await;
        let _ = send.send(last).await;
    });
    Box::pin(stream::unfold(
        (receive, task),
        |(mut receive, task)| async move {
            if let Some(item) = receive.recv().await {
                return Some((item, (receive, task)));
            }
            // A run that panicked must break the stream, not end it as if complete.
            if let Err(why) = task.await {
                if why.is_panic() {
                    std::panic::resume_unwind(why.into_panic());
                }
            }
            None
        },
    ))
}

/// `_CHAT_CANCEL`: the streamed run of each chat, told true when a newer one takes its place.
#[derive(Default)]
struct ChatRuns(Mutex<HashMap<String, Arc<watch::Sender<bool>>>>);

impl Part for ChatRuns {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// A chat's place in `ChatRuns` while its run lasts.
struct ChatRun {
    runs: Arc<ChatRuns>,
    chat_id: String,
    superseded: Arc<watch::Sender<bool>>,
}

impl ChatRun {
    fn enter(app: &App, chat_id: &str) -> ChatRun {
        let run = ChatRun {
            runs: app.part::<ChatRuns>(),
            chat_id: chat_id.to_owned(),
            superseded: Arc::new(watch::Sender::new(false)),
        };
        if !matches!(chat_id, "" | "default") {
            let old = held(&run.runs.0).insert(chat_id.to_owned(), run.superseded.clone());
            if let Some(old) = old {
                old.send_replace(true);
            }
        }
        run
    }
}

impl Drop for ChatRun {
    fn drop(&mut self) {
        let mut runs = held(&self.runs.0);
        if runs
            .get(&self.chat_id)
            .is_some_and(|now| Arc::ptr_eq(now, &self.superseded))
        {
            runs.remove(&self.chat_id);
        }
    }
}

enum Stop {
    Superseded,
    TimedOut,
}

/// Runs the graph and sends its events as they come. Returns the last item.
async fn emitting(
    mut shown: Shown<'_>,
    mut dag: Value,
    session_id: Option<&str>,
    deepen: bool,
    run_id: String,
    out: &mpsc::Sender<DagItem>,
) -> DagItem {
    let app = shown.app;
    let chat = ChatRun::enter(app, shown.chat_id);
    let limit = app.part::<Settings>().turn_deadline_s;
    let end = after(limit);
    let (tell, mut events) = mpsc::channel(1);
    let result = {
        let id = Some(run_id.clone());
        let mut run = pin!(run_dag(app, &mut dag, session_id, Some(tell), deepen, id));
        let mut show = pin!(async {
            let mut superseded = chat.superseded.subscribe();
            loop {
                let event = tokio::select! {
                    biased;
                    _ = superseded.wait_for(|now| *now) => {
                        crate::info!("turn superseded for chat {} -> cancelling DAG", chat.chat_id);
                        return Some(Stop::Superseded);
                    }
                    () = until(end) => {
                        crate::warning!("turn deadline {limit:.0}s exceeded -> cancelling DAG");
                        return Some(Stop::TimedOut);
                    }
                    event = events.recv() => event?,
                };
                for frame in shown.frames(event) {
                    if out.send(DagItem::Event(frame)).await.is_err() {
                        // The reader is gone, and this task is about to be cancelled.
                        std::future::pending::<()>().await;
                    }
                }
            }
        });
        // Both go on together: the run waits for its events to be taken.
        let mut result = None;
        let stop = loop {
            tokio::select! {
                done = &mut run, if result.is_none() => result = Some(done),
                stop = &mut show => break stop,
            }
        };
        match (result, stop) {
            (Some(result), _) => Ok(result),
            (None, None) => Ok(run.await),
            (None, Some(stop)) => Err(stop),
        }
    };
    let result = result.unwrap_or_else(|stop| {
        let superseded = matches!(stop, Stop::Superseded);
        let mut result = stopped(&dag, &run_id);
        result["timed_out"] = json!(!superseded);
        result["superseded"] = json!(superseded);
        result
    });
    DagItem::Result { result, dag }
}

async fn until(end: Option<Instant>) {
    match end {
        Some(end) => sleep_until(end).await,
        None => std::future::pending().await,
    }
}

/// Where one node's streaming calls report: the run's events, marked with the node and which call it was.
struct NodeSink {
    events: mpsc::Sender<DagEvent>,
    node_id: String,
    /// -1 until the first call starts.
    attempt: AtomicI64,
}

impl NodeSink {
    fn marked(&self, mut event: StreamEvent) -> DagEvent {
        if event.tag == StreamTag::Start {
            self.attempt.fetch_add(1, SeqCst);
        }
        event.data["node_id"] = json!(self.node_id);
        event.data["attempt"] = json!(self.attempt.load(SeqCst).max(0));
        DagEvent::Agent(event)
    }
}

impl StreamSink for NodeSink {
    fn put<'a>(&'a self, event: StreamEvent) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let _ = self.events.send(self.marked(event)).await;
        })
    }

    fn put_nowait(&self, event: StreamEvent) {
        let _ = self.events.try_send(self.marked(event));
    }
}

// ---- texts and references ----------------------------------------------------------------------

/// `acfg.get("model") or aname`
fn model_of(cfg: &Value, name: &str) -> Value {
    Some(&cfg["model"])
        .filter(|model| py::truthy(model))
        .cloned()
        .unwrap_or_else(|| json!(name))
}

fn fact_block(rows: &[Value]) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    let mut block = "\n[Grounded Facts from Research]:\n".to_owned();
    for row in rows {
        let source = Some(&row["source"]).filter(|source| py::truthy(source));
        let source = source.map_or_else(|| "unknown".to_owned(), py::str);
        block += &format!("- Claim: {} (Source: {source})\n", py::str(&row["claim"]));
    }
    Some(block)
}

fn add_facts(node: &mut Value, facts: &str) {
    if py::truthy(&node["prompt"]) {
        node["prompt"] = json!(format!("{}\n{facts}", py::str(&node["prompt"])));
    }
    for key in ["prompt", "text", "query"] {
        if let Some(Value::String(arg)) = node.get_mut("args").and_then(|args| args.get_mut(key)) {
            *arg += &format!("\n{facts}");
        }
    }
}

fn coverage_prompt(question: &str, covered: &str, grounding: &str) -> String {
    let covered = if covered.is_empty() {
        "(none)"
    } else {
        py::head(covered, 5000)
    };
    let mut prompt = format!(
        "Task: {question}\n\nExpand COVERAGE: provide ADDITIONAL, DISTINCT, specific points -- new \
         angles / items / facets -- that are NOT already listed below. Ground them in the research; \
         be concrete; do NOT repeat anything already covered and do NOT punt. If there is genuinely \
         nothing new to add, reply with a single blank line.\n\nAlready covered:\n{covered}"
    );
    if !grounding.is_empty() {
        prompt += &format!("\n\nResearch:\n{}", py::head(grounding, 5000));
    }
    prompt
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// A tool's arguments with every `#E<node>` and `#E<node>.<field>` in their text replaced by what that node found.
fn substitute_refs(args: &Value, results: &HashMap<String, Value>) -> Result<Value, String> {
    if !py::truthy(args) {
        return Ok(json!({}));
    }
    let Some(args) = args.as_object() else {
        return Err("the arguments are not an object".into());
    };
    Ok(args
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Value::String(text) => json!(substitute_text(text, results)),
                other => other.clone(),
            };
            (key.clone(), value)
        })
        .collect())
}

fn substitute_text(text: &str, results: &HashMap<String, Value>) -> String {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| regex(r"#E([A-Za-z0-9_]+)\.([A-Za-z0-9_]+)"));
    static WHOLE: LazyLock<Regex> = LazyLock::new(|| regex(r"#E([A-Za-z0-9_]+)"));
    let output = |found: &Captures| {
        results
            .get(&found[1])
            .map(|res| py::str_or_empty(&res["output"]))
    };
    let text = FIELD.replace_all(text, |found: &Captures| {
        output(found)
            .and_then(|output| loads_lenient(&output))
            .and_then(|fields| Some(py::head(fields.get(&found[2])?.as_str()?, 1024).to_owned()))
            .unwrap_or_else(|| found[0].to_owned())
    });
    WHOLE
        .replace_all(&text, |found: &Captures| {
            output(found).map_or_else(|| found[0].to_owned(), |output| main_value(&output))
        })
        .into_owned()
}

/// The one value a later step most likely means: a naming field of JSON output, else its first text, else the first line.
fn main_value(output: &str) -> String {
    let naming = |fields: &Value| {
        ["name", "launch", "title", "id", "path"]
            .iter()
            .find_map(|key| spoken(&fields[*key]))
    };
    let clean = sanitize_tool_text(output.trim());
    if let Some(fields) = loads_lenient(&clean) {
        let first = || fields.as_object()?.values().find_map(spoken);
        if let Some(value) = naming(&fields).or_else(first) {
            return value;
        }
    }
    let line_ends = |c: char| {
        matches!(
            c,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    let line = clean.split(line_ends).next().unwrap_or("").trim();
    Some(line)
        .filter(|line| line.starts_with('{') && line.ends_with('}'))
        .and_then(loads_lenient)
        .and_then(|fields| naming(&fields))
        .unwrap_or_else(|| py::head(line, 1024).to_owned())
}

/// A text that is not blank, trimmed and cut to 1024 characters.
fn spoken(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| py::head(text, 1024).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing::replay::intent_key;
    use axum::{body::Body, response::IntoResponse, routing::post, Router};
    use std::collections::BTreeSet;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    type Answer = BoxFuture<'static, Result<Value, String>>;

    /// Stands in for `Run::core`: gets the node and the run's events.
    #[derive(Clone)]
    pub(super) struct Nodes(
        pub Arc<dyn Fn(Value, Option<mpsc::Sender<DagEvent>>) -> Answer + Send + Sync>,
    );

    /// Nodes named fail* fail, raise* give no result, hang* never end; the others answer.
    fn nodes() -> Nodes {
        Nodes(Arc::new(|node, events| {
            Box::pin(async move {
                let id = node_id(&node);
                if id.starts_with("hang") {
                    std::future::pending::<()>().await;
                }
                if id.starts_with("raise") {
                    return Err("boom".into());
                }
                if let Some(events) = events {
                    for _ in 0..3 {
                        let data = json!({"kind": "content", "text": "x"});
                        let event = StreamEvent {
                            tag: StreamTag::Progress,
                            agent: id.clone(),
                            data,
                        };
                        let _ = events.send(DagEvent::Agent(event)).await;
                    }
                }
                Ok(
                    json!({"success": !id.starts_with("fail"), "output": "ok", "node_id": id,
                          "tool": node["tool"], "args": {}}),
                )
            })
        }))
    }

    /// `more` are lines of `[dispatch]`, and any tables after it.
    fn app_with(more: &str, env: &[(&str, &str)]) -> Arc<App> {
        App::for_test(
            &format!(
                "[ports]\nagent_pipe = 1\nllm_light = 1\npgvector = 1\nllm_heavy = 1\nhermes = 1\n\
                 open_webui = 1\nsearxng = 1\nopencode_gateway = 1\nprefilter = 1\n\
                 [run_template]\nenable = false\n[dispatch]\n{more}\n"
            ),
            env,
        )
    }

    fn app(dispatch: &str) -> Arc<App> {
        app_with(dispatch, &[])
    }

    /// One node of two has answered.
    fn half_done(app: &Arc<App>) -> Run<'_> {
        Run {
            app,
            set: app.part(),
            session_id: None,
            summary: json!("s"),
            events: None,
            history: RunHistory::new(app, "r".into(), None, false),
            found: Mutex::default(),
            answered: AtomicUsize::new(1),
            expected: AtomicUsize::new(2),
        }
    }

    /// The graph's result once the stream ends.
    async fn last(mut stream: DagStream) -> (Value, Value) {
        let mut last = None;
        while let Some(item) = stream.next().await {
            assert!(last.is_none(), "an item after the result");
            if let DagItem::Result { result, dag } = item {
                last = Some((result, dag));
            }
        }
        last.expect("no result")
    }

    fn streamed(app: &Arc<App>, dag: Value, chat_id: &str) -> DagStream {
        execute_dag_emitting(
            app,
            dag,
            None,
            chat_id.into(),
            "mios-ai".into(),
            false,
            "r1".into(),
        )
    }

    async fn eventually(label: &str, done: impl Fn() -> bool) {
        let wait = async {
            while !done() {
                sleep(Duration::from_millis(5)).await;
            }
        };
        let done = timeout(Duration::from_secs(5), wait).await;
        assert!(done.is_ok(), "{label}: it never happened");
    }

    #[test]
    fn a_node_gets_references_facts_a_context_size_and_extra_passes() {
        let results: HashMap<String, Value> = [
            ("n1", r#"{"launch": "exec-tok9", "n": 4}"#),
            ("n2", "plain-tok-42\nsecond-tok"),
            ("n3", r#"{"id": "zqxw0", "name": "vlkn7"}"#),
            ("n4", "{\"name\": \"alfa9\"}\n{\"name\": \"bra8\"}"),
        ]
        .map(|(id, output)| (id.to_owned(), json!({ "output": output })))
        .into();
        for (label, text, filled) in [
            ("a named field", "#En1.launch", "exec-tok9"),
            ("inside a text", "run #En1 now", "run exec-tok9 now"),
            ("a whole output", "#En1", "exec-tok9"),
            ("the first line", "#En2", "plain-tok-42"),
            ("the name before the id", "#En3", "vlkn7"),
            ("the first of several objects", "#En4", "alfa9"),
            ("unknown nodes", "#En9 #En9.x", "#En9 #En9.x"),
            ("a field that is no text", "#En1.n", "exec-tok9.n"),
            ("no reference", "no-ref-tok", "no-ref-tok"),
        ] {
            let args = json!({"k": text, "e": 5});
            let got = substitute_refs(&args, &results);
            assert_eq!(got, Ok(json!({"k": filled, "e": 5})), "{label}");
        }
        // Longer outputs, and arguments of other kinds.
        let lines = concat!(
            r#"{"category":"linux-flatpak","name":"devel","description":"Files (org.gnome.Nautilus.Devel)","launch":"mios-gui devel"}"#,
            "\n",
            r#"{"category":"linux-rpm-gui","name":"org.gnome.Nautilus.Devel_flatpak","description":"Files","launch":"mios-gui org.gnome.Nautilus.Devel_flatpak"}"#,
            "\n"
        );
        let found: HashMap<String, Value> = [
            ("lines", lines.to_owned()),
            (
                "object",
                r#"{"name":"chrome","launch":"mios-gui chrome","desc":"Chromium"}"#.into(),
            ),
            ("n1", "Kingdom Come: Deliverance II".into()),
            ("n2", "Steam".into()),
            ("long", "a".repeat(2000)),
            (
                "words",
                "long output that exceeds the per-ref cap ".repeat(50),
            ),
        ]
        .map(|(id, output)| (id.to_owned(), json!({"output": output, "success": true})))
        .into();
        let cap = "long output that exceeds the per-ref cap ".repeat(50);
        for (case, args, want) in [
            (
                "lines: the first one's name",
                json!({"name": "#Elines"}),
                json!({"name": "devel"}),
            ),
            (
                "lines: a field",
                json!({"name": "#Elines.launch"}),
                json!({"name": "mios-gui devel"}),
            ),
            (
                "lines: another field",
                json!({"label": "#Elines.description"}),
                json!({"label": "Files (org.gnome.Nautilus.Devel)"}),
            ),
            (
                "one object",
                json!({"name": "#Eobject"}),
                json!({"name": "chrome"}),
            ),
            (
                "plain text",
                json!({"name": "#En1"}),
                json!({"name": "Kingdom Come: Deliverance II"}),
            ),
            (
                "two in one text",
                json!({"query": "launch #En1 via #En2"}),
                json!({"query": "launch Kingdom Come: Deliverance II via Steam"}),
            ),
            (
                "cut to 1024 characters",
                json!({"name": "#Elong"}),
                json!({"name": "a".repeat(1024)}),
            ),
            (
                "cut to 1024 characters, words",
                json!({"x": "#Ewords"}),
                json!({"x": cap[..1024]}),
            ),
            (
                "an unknown node",
                json!({"name": "#Enmissing"}),
                json!({"name": "#Enmissing"}),
            ),
            (
                "no text",
                json!({"count": 5, "alive": true, "tags": ["a", "b"]}),
                json!({"count": 5, "alive": true, "tags": ["a", "b"]}),
            ),
            ("no arguments", json!({}), json!({})),
        ] {
            assert_eq!(substitute_refs(&args, &found).unwrap(), want, "{case}");
        }
        assert_eq!(substitute_refs(&Value::Null, &results), Ok(json!({})));
        assert!(substitute_refs(&json!(["x"]), &results).is_err());

        let facts = fact_block(&[
            json!({"claim": "GPU is at 72C", "source": "smi"}),
            json!({"claim": "b"}),
        ])
        .unwrap();
        let mut node = json!({"prompt": "Tune", "args": {"query": "q", "n": 1}});
        add_facts(&mut node, &facts);
        let block = "\n[Grounded Facts from Research]:\n- Claim: GPU is at 72C (Source: smi)\n- Claim: b (Source: unknown)\n";
        assert_eq!(
            node,
            json!({"prompt": format!("Tune\n{block}"), "args": {"query": format!("q\n{block}"), "n": 1}})
        );
        assert_eq!(fact_block(&[]), None);

        let messages = [json!({"role": "user", "content": "x"})];
        for (label, fit, lane, want, size) in [
            ("switched off", false, "gpu", 4096, 4096),
            ("switched off, too small", false, "gpu", 1, 1),
            ("a slow lane", true, "cpu", 4096, 4096),
            ("a slow lane, too small", true, "cpu", 1, 1),
            ("room enough", true, "gpu", 4096, 4096),
            ("raised to the limit", true, "gpu", 1, 100),
        ] {
            let app = app(&format!("ctx_fit = {fit}\nworker_tool_ctx_max = 100"));
            let got = half_done(&app).fit_context(&messages, &json!([]), lane, want);
            assert_eq!(got, size, "{label}");
        }

        #[rustfmt::skip]
        let outcomes = [
            (json!({"id": "a", "agent": "x"}),
             json!({"output": "é\0\u{1b}[31mred\r\n", "success": 1, "retries": 2, "latency_ms": 3.9}),
             ("a", "agent:x", true, 3, 2, 6, "598569d9a28123760cc4913ac48977685489c74714d80b46448ffb98697f5eba")),
            (json!({"id": 0, "tool": "t"}),
             json!({"node_id": "", "tool": "", "output": null, "attempts": null, "retries": 5, "latency_ms": "7"}),
             ("", "t", false, 7, 0, 0, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")),
            (json!({"id": "b", "tool": "t"}),
             json!({"node_id": "z", "tool": "u", "output": "<tool_call>x</tool_call> key", "attempts": 1, "success": ""}),
             ("z", "u", false, 0, 1, 28, "9615f304a764c289f99b8dfca8c394dddd528c9bb3d84b9a1decf24ac576ea3c")),
        ];
        for (node, res, (id, tool, success, ms, attempts, chars, hash)) in outcomes {
            let kept = json!({"node_id": id, "tool": tool, "success": success, "latency_ms": ms,
                "attempts": attempts, "output_chars": chars, "output_sha256": hash});
            assert_eq!(outcome(&node, &res), kept, "{res}");
        }

        let app = app("deepen_lanes = \"gpu\"");
        for lane in ["gpu", "cpu"] {
            app.part::<AgentRegistry>()
                .insert(lane, json!({ "lane": lane }));
        }
        for (node, deepens) in [
            (json!({"agent": "gpu"}), true),
            (json!({"agent": "cpu"}), false),
            (json!({"tool": "gpu"}), false),
        ] {
            assert_eq!(half_done(&app).deepens(&node), deepens, "{node}");
        }
    }

    #[tokio::test]
    async fn a_graph_runs_in_order_until_something_stops_it() {
        ctx::scope(order_and_failures()).await;
        ctx::scope(stops()).await;
        ctx::scope(streams()).await;
    }

    async fn order_and_failures() {
        ctx::set(nodes());
        let graph = json!([
            {"id": "a", "tool": "t"},
            {"id": "fail", "tool": "t", "deps": ["a"]},
            {"id": "behind", "tool": "t", "deps": ["fail"]},
            {"id": "raise", "agent": "x"},
            {"id": "after", "agent": "x", "deps": ["raise", "a"]},
            {"id": "free", "tool": "t", "deps": ["a"]},
        ]);
        let chain = json!([{"id": "C", "tool": "t3", "deps": ["B"]}, {"id": "A", "tool": "t1"},
                           {"id": "B", "tool": "t2", "deps": ["A"]}]);
        let in_order = [("A", "ok"), ("B", "ok"), ("C", "ok")];
        for (label, saturate, nodes, success, expected) in [
            (
                "a failure stops only what waits for it",
                true,
                &graph,
                false,
                &[
                    ("a", "ok"),
                    ("after", "node after skipped: dependency failed"),
                    ("behind", "node behind skipped: dependency failed"),
                    ("fail", "ok"),
                    ("free", "ok"),
                    ("raise", "node raise raised: boom"),
                ][..],
            ),
            (
                "by level: the first round has a failure, so there is no second",
                false,
                &graph,
                false,
                &[("a", "ok"), ("raise", "node raise raised: boom")],
            ),
            ("a chain, saturated", true, &chain, true, &in_order),
            ("a chain, by level", false, &chain, true, &in_order),
        ] {
            let app = app(&format!("swarm_saturate = {saturate}"));
            let mut dag = json!({"summary": "s", "nodes": nodes});
            let result = execute_dag(&app, &mut dag, None).await;
            assert_eq!(
                (
                    &result["success"],
                    &result["nodes_total"],
                    &result["nodes_executed"]
                ),
                (
                    &json!(success),
                    &json!(nodes.as_array().unwrap().len()),
                    &json!(expected.len())
                ),
                "{label}"
            );
            let rows = result["node_results"].as_array().unwrap().iter();
            let mut got: Vec<_> = rows
                .map(|row| (text(row, "node_id"), text(row, "output")))
                .collect();
            if !success {
                got.sort(); // A chain is compared in the order it ran.
            }
            let expected: Vec<_> = expected
                .iter()
                .map(|(id, out)| ((*id).to_owned(), (*out).to_owned()))
                .collect();
            assert_eq!(got, expected, "{label}");
        }
        for (given, kept) in [
            (json!("own"), true),
            (json!(7), true),
            (json!("a b"), false),
            (json!(null), false),
        ] {
            let mut dag = json!({"run_id": given, "nodes": []});
            let id =
                execute_dag(&app("swarm_saturate = true"), &mut dag, None).await["run_id"].take();
            let fresh = id.as_str().is_some_and(|id| id.len() == 32);
            assert_eq!(
                (id == py::str(&given), fresh),
                (kept, !kept),
                "run id {given}: {id}"
            );
        }
        // An entry that is no node must not take the place of one whose id is "?".
        let mut odd = json!({"nodes": [{"id": "?", "tool": "t"}, "junk"]});
        let result = execute_dag(&app("swarm_saturate = false"), &mut odd, None).await;
        assert_eq!(result["node_results"][0]["tool"], "t");
    }

    /// Every step is stored, in the order it happened, with the hashes Python gives the same plan and output.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_run_leaves_its_history() {
        ctx::scope(histories()).await;
    }

    async fn histories() {
        let database = crate::memory::pg::testing::Database::with_schema("dag_history").await;
        let columns = "ALTER TABLE event ADD COLUMN IF NOT EXISTS run_id text, \
                       ADD COLUMN IF NOT EXISTS run_seq bigint";
        database.client.batch_execute(columns).await.unwrap();
        ctx::set(nodes());
        let chain = json!({"summary": "s", "nodes": [{"id": "C", "tool": "t3", "deps": ["B"]},
            {"id": "A", "tool": "t1"}, {"id": "B", "tool": "t2", "deps": ["A"]}]});
        let bad = json!({"summary": "é", "nodes": [{"id": "a", "tool": "t"},
            {"id": "raise", "agent": "x", "deps": ["a"]}, {"id": "after", "agent": "y", "deps": ["raise"]}]});
        let cyclic = json!({"nodes": [{"id": "1", "tool": "t", "deps": ["2"]}, {"id": "2", "tool": "t", "deps": ["1"]}]});
        let junk = json!({"nodes": [{"id": 5, "tool": "t"}, "junk", {"tool": "noid"}]});
        let zero = json!({"nodes": [{"id": 0, "tool": "t"}]});
        let own = json!({"summary": "one", "run_id": "own", "nodes": [{"id": "a", "tool": "t", "x": 1.0}]});
        let other = json!({"summary": "one", "run_id": "own", "nodes": [{"id": "b"}]});
        let chain_steps = "2dc32507 3, A t1, A+, B t2, B+, C t3, C+, true 3/3";
        let bad_steps = "06b9fd79 3, a t, a+, raise agent:x, raise-,";
        let own_steps = "e5e5452c 1, a t, a+, true 1/1";
        let twice = format!("{own_steps}, again {own_steps}");
        for (label, dag, saturate, steps) in [
            ("a chain", &chain, true, chain_steps.to_owned()),
            ("a chain, by level", &chain, false, chain_steps.to_owned()),
            (
                "a failure",
                &bad,
                true,
                format!("{bad_steps} after-, false 3/3"),
            ),
            (
                "a failure, by level",
                &bad,
                false,
                format!("{bad_steps} false 2/3"),
            ),
            (
                "a cycle",
                &cyclic,
                true,
                "d83c8204 2, 1 t, 1+, 2 t, 2+, true 2/2".into(),
            ),
            (
                "a cycle, by level",
                &cyclic,
                false,
                "d83c8204 2, 1 t, 1+, 2 t, 2+, true 2/2".into(),
            ),
            (
                "nothing",
                &json!({"nodes": []}),
                true,
                "acf2fa57 0, true 0/0".into(),
            ),
            (
                "no nodes",
                &junk,
                true,
                "254e6614 3, 5 t, 5+, true 1/1".into(),
            ),
            (
                "no nodes, by level",
                &junk,
                false,
                "254e6614 3, 5 t, 5+, true 1/3".into(),
            ),
            (
                "a zero as id",
                &zero,
                true,
                "a469dc23 1, 0 t, 0+, true 1/1".into(),
            ),
            (
                "a zero as id, by level",
                &zero,
                false,
                "a469dc23 1,  t, 0+, true 1/1".into(),
            ),
            ("a named run", &own, true, own_steps.into()),
            ("resumed", &own, true, twice.clone()),
            ("another plan under its name", &other, true, twice),
        ] {
            let more = format!(
                "[dispatch]\nswarm_saturate = {saturate}\n[run_template]\nenable = false\n"
            );
            let app = database.app(&more, &[]);
            let result = execute_dag(&app, &mut dag.clone(), Some("s1")).await;
            let id = text(&result, "run_id");
            let refused = label == "another plan under its name";
            let error = refused.then_some("run_id_plan_mismatch");
            assert_eq!(result["error"].as_str(), error, "{label}");
            if dag["run_id"] == "own" {
                assert_eq!(id, "own", "{label}");
            }
            let sql =
                "SELECT run_seq, severity, summary, session_id, payload FROM event WHERE run_id = ";
            let rows = database
                .rows(&format!("{sql}'{id}' ORDER BY run_seq"))
                .await;
            let told = rows.iter().enumerate().map(|(at, row)| {
                let step = &row["payload"];
                let node = text(step, "node_id");
                assert_eq!(
                    (&row["run_seq"], &step["run_seq"], &row["session_id"]),
                    (&json!(at + 1), &json!(at + 1), &json!("s1")),
                    "{label}"
                );
                let good = step.get("success") != Some(&json!(false));
                assert_eq!(
                    row["severity"],
                    if good { "info" } else { "warning" },
                    "{label}"
                );
                let (what, shown) = match step["event"].as_str().unwrap() {
                    "node.started" => (
                        format!("node {} started", if node.is_empty() { "0" } else { &node }),
                        format!("{node} {}", text(step, "tool")),
                    ),
                    "node.completed" => {
                        if good {
                            let hash =
                                "2689367b205c16ce32ed4200942b8b8b1e262dfc70d9bc9fbc77c49699a4f1df";
                            assert_eq!(
                                (
                                    &step["output_chars"],
                                    &step["output_sha256"],
                                    &step["attempts"],
                                    &step["latency_ms"]
                                ),
                                (&json!(2), &json!(hash), &json!(0), &json!(0)),
                                "{label}"
                            );
                        }
                        let sign = if good { "+" } else { "-" };
                        (format!("node {node} completed"), format!("{node}{sign}"))
                    }
                    "dag.completed" => (
                        format!("run completed{}", if good { "" } else { " with failures" }),
                        format!("{good} {}/{}", step["nodes_executed"], step["nodes_total"]),
                    ),
                    begun => {
                        let again = if begun == "dag.resumed" { "again " } else { "" };
                        let hash = text(step, "plan_hash");
                        let what = format!("run {}", begun.trim_start_matches("dag."));
                        (
                            what,
                            format!("{again}{} {}", &hash[..8], step["nodes_total"]),
                        )
                    }
                };
                assert_eq!(row["summary"], format!("DAG {what}"), "{label}");
                shown
            });
            assert_eq!(told.collect::<Vec<_>>().join(", "), steps, "{label}");
        }
    }

    /// Nodes that never end are gone when the run is.
    async fn stops() {
        let held_by_nodes = Arc::new(());
        // One for this function and one for `Nodes`.
        let running = || Arc::strong_count(&held_by_nodes) - 2;
        let copy = held_by_nodes.clone();
        ctx::set(Nodes(Arc::new(move |_, _| {
            let copy = copy.clone();
            Box::pin(async move {
                let _copy = copy;
                std::future::pending().await
            })
        })));
        let mut dag = json!({"summary": "s", "nodes": [{"id": "1"}, {"id": "2"}]});
        let timed_out = json!({"success": false, "summary": "s", "nodes_total": 2,
            "nodes_executed": 0, "node_results": [], "timed_out": true, "run_id": "r1"});
        let limited = app("turn_deadline_s = 0.05");
        let result = execute_dag_bounded(&limited, &mut dag, None, false, Some("r1".into())).await;
        assert_eq!((result, running()), (timed_out.clone(), 0), "deadline");

        let run = last(streamed(&limited, dag.clone(), "cleanup"));
        let (result, _) = timeout(Duration::from_secs(1), run).await.expect("stuck");
        let mut expected = timed_out;
        expected["superseded"] = json!(false);
        assert_eq!((result, running()), (expected, 0), "streamed deadline");
        let chats = super::held(&limited.part::<ChatRuns>().0).len();
        assert_eq!(chats, 0, "streamed deadline");

        // A caller that goes takes its nodes with it; only the switch lets a client that leaves end the request.
        for (saturate, cancel) in [(true, false), (true, true), (false, false), (false, true)] {
            let label = format!("saturate {saturate}, cancel {cancel}");
            let app = app(&format!(
                "swarm_saturate = {saturate}\nrequest_cancel_enable = {cancel}"
            ));
            let abandon = ctx::Abandon::new();
            ctx::set(abandon.clone());
            let mut run = execute_dag_bounded(&app, &mut dag, None, false, None);
            tokio::select! {
                _ = &mut run => panic!("{label}: the nodes never end"),
                () = eventually(&label, || running() == 2) => {}
            }
            let ends = timeout(Duration::from_millis(50), abandon.wanted()).await;
            assert_eq!(ends.is_ok(), cancel, "{label}");
            assert_eq!(running(), 2, "{label}");
            drop(run);
            assert_eq!(running(), 0, "{label}");
        }
    }

    async fn streams() {
        ctx::set(nodes());
        let app = app("swarm_saturate = true");
        // Many nodes share a channel with room for one event.
        let many: Vec<Value> = (0..20).map(|id| json!({"id": id, "tool": "t"})).collect();
        let dag = json!({ "nodes": many });
        let run = last(streamed(&app, dag.clone(), "c"));
        let (result, after) = timeout(Duration::from_secs(20), run).await.expect("stuck");
        assert_eq!(
            (&result["success"], &result["nodes_executed"]),
            (&json!(true), &json!(20))
        );
        assert_eq!(after, dag);

        // A node that did not stream shows its result once; the progress its tools report is not shown.
        let pair = json!({"nodes": [{"id": "a", "tool": "t"}, {"id": "fail", "tool": "t", "deps": ["a"]}]});
        let shown = streamed(&app, pair, "c").filter_map(|item| async {
            let DagItem::Event(frame) = item else {
                return None;
            };
            let event: Value = serde_json::from_str(frame.trim().strip_prefix("data: ")?).ok()?;
            let part = event["mios_participant"].as_object()?;
            let [id, kind, error, buffered] =
                ["node_id", "kind", "error", "buffered"].map(|key| part.get(key).cloned());
            let text = event["choices"][0]["delta"].get("reasoning_content");
            Some([id, kind, text.cloned(), error, buffered])
        });
        let row = |id: &str, kind: &str, text: Option<&str>, error: Option<&str>| {
            let [id, kind] = [id, kind].map(|text| Some(json!(text)));
            let [text, error] = [text, error].map(|text| text.map(|text| json!(text)));
            [id, kind, text, error, Some(json!(true))]
        };
        assert_eq!(
            shown.collect::<Vec<_>>().await,
            [
                row("a", "content", Some("ok"), None),
                row("a", "done", None, None),
                row("fail", "content", Some("ok"), None),
                row("fail", "error", None, Some("node_unavailable")),
            ],
            "results shown at the end"
        );

        // A newer run of the same chat takes over; chats without an id do not disturb each other.
        let hang = json!({"nodes": [{"id": "hang", "tool": "t"}]});
        let old = ctx::spawn(last(streamed(&app, hang.clone(), "c")));
        let other = ctx::spawn(last(streamed(&app, hang.clone(), "default")));
        sleep(Duration::from_millis(50)).await;
        for chat in ["c", "default"] {
            last(streamed(&app, dag.clone(), chat)).await;
        }
        let (result, _) = old.await.unwrap();
        assert_eq!(
            result,
            json!({"success": false, "summary": "", "nodes_total": 1, "nodes_executed": 0,
                                  "node_results": [], "timed_out": false, "superseded": true, "run_id": "r1"})
        );
        assert!(!other.is_finished(), "a chat without an id was superseded");
        other.abort();
        assert!(super::held(&app.part::<ChatRuns>().0).is_empty());
    }

    // ---- nodes against a loopback model server and a broker --------------------------------------

    #[derive(Default)]
    struct Models {
        asked: Mutex<Vec<Value>>,
        written: Mutex<Vec<String>>,
        /// What the model "judge" says.
        verdict: &'static str,
        /// The model whose stream breaks off.
        breaks: &'static str,
        /// Streams wait here after their first piece.
        go: Option<tokio::sync::Semaphore>,
        /// Models whose stream was let go of.
        closed: Mutex<BTreeSet<String>>,
    }

    impl Models {
        async fn serve(self) -> (Arc<Models>, String) {
            let models = Arc::new(self);
            let (log, shared) = (models.clone(), models.clone());
            let router = Router::new()
                .route(
                    "/v1/chat/completions",
                    post(move |axum::Json(body): axum::Json<Value>| {
                        std::future::ready(shared.clone().answer(body))
                    }),
                )
                .route(
                    "/sql",
                    post(move |sql: String| async move {
                        super::held(&log.written).push(sql);
                        "null"
                    }),
                );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let at = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, router).await });
            (models, at)
        }

        fn asked(&self, model: &str) -> usize {
            let asked = super::held(&self.asked);
            asked.iter().filter(|body| body["model"] == model).count()
        }

        fn answer(self: Arc<Self>, body: Value) -> axum::response::Response {
            struct Open(Arc<Models>, String);
            impl Drop for Open {
                fn drop(&mut self) {
                    super::held(&self.0.closed).insert(self.1.clone());
                }
            }
            let model = text(&body, "model");
            let streaming = body["stream"] == true;
            super::held(&self.asked).push(body);
            if !streaming {
                let content = match model.as_str() {
                    "judge" => self.verdict.to_owned(),
                    "facet" => format!("distinct coverage point {}", self.asked("facet")),
                    _ => "AGENT-ANSWER".to_owned(),
                };
                let choice = json!({"message": {"content": content}, "finish_reason": "stop"});
                return axum::Json(json!({ "choices": [choice] })).into_response();
            }
            let delta = json!({"reasoning_content": format!("{model} genuine reasoning"),
                               "content": format!("{model} finding")});
            let first = json!({"model": model, "choices": [{"index": 0, "delta": delta}]});
            let open = Open(self, model);
            let rest = async move {
                let Open(models, model) = &open;
                let go = models.go.as_ref().unwrap();
                go.acquire().await.unwrap().forget();
                if model == models.breaks {
                    return Err(std::io::Error::other("private diagnostic"));
                }
                Ok("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_owned())
            };
            let first = std::future::ready(Ok(format!("data: {first}\n\n")));
            let pieces = stream::once(first).chain(stream::once(rest));
            Body::from_stream(pieces).into_response()
        }
    }

    #[tokio::test]
    async fn nodes_reach_the_broker_and_the_models() {
        ctx::scope(tool_and_agent()).await;
        ctx::scope(deepening()).await;
        for saturate in [false, true] {
            for mode in ["normal", "partial-error", "disconnect"] {
                ctx::scope(participants(saturate, mode)).await;
            }
        }
    }

    /// A tool node goes to the broker and an agent node to its model, each to nothing else.
    async fn tool_and_agent() {
        let (models, at) = Models::default().serve().await;
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("launcher.sock");
        let broker = tokio::net::UnixListener::bind(&socket).unwrap();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let _broker = ctx::spawn_owned(async move {
            while let Ok((stream, _)) = broker.accept().await {
                let (mut stream, mut line) = (BufReader::new(stream), String::new());
                stream.read_line(&mut line).await.unwrap();
                super::held(&log).push(line.trim_end().to_owned());
                let reply = json!({"stdout": "broker-ran", "stderr": "", "exit_code": 0});
                let reply = reply.to_string();
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let app = app_with(
            "[verbs.web_search]\nsection = \"Web\"\npermission = \"read\"\ncmd = \"mios-search {q!}\"\n",
            &[
                ("MIOS_LAUNCHER_SOCK", socket.to_str().unwrap()),
                ("MIOS_DB_URL", &at),
                ("MIOS_PGVECTOR_ENABLE", "false"),
                ("MIOS_WORKER_TOOLS", "false"),
                ("MIOS_RUN_TEMPLATE", "true"),
            ],
        );
        let researcher = json!({"endpoint": format!("{at}/v1"), "model": "m", "lane": "gpu"});
        app.part::<AgentRegistry>().insert("researcher", researcher);

        let mut nothing = json!({"summary": "s", "nodes": []});
        execute_dag(&app, &mut nothing, Some("sess-1")).await;
        ctx::set(crate::routing::chat::RecordActive(true));
        let args = json!({"q": "hello"});
        let mut dag = json!({"intent": "search the web for linux kernel CVEs",
                             "nodes": [{"id": "v1", "tool": "web_search", "args": args}]});
        let result = execute_dag(&app, &mut dag, Some("sess-1")).await;
        let row = &result["node_results"][0];
        for (key, value) in [
            ("tool", json!("web_search")),
            ("success", json!(true)),
            ("output", json!("broker-ran")),
            ("node_id", json!("v1")),
            ("args", args.clone()),
            ("_act", json!(action_hash("web_search", &args))),
        ] {
            assert_eq!(row[key], value, "tool node: {key}");
        }
        let sent = ["CAPTURE_JSON: mios-search hello"];
        assert_eq!(*super::held(&commands), sent);
        assert_eq!(super::held(&models.asked).len(), 0);
        eventually("the call is stored under its session", || {
            let written = super::held(&models.written);
            let mut calls = written.iter().filter(|sql| sql.contains("tool_call"));
            calls.any(|sql| sql.contains("web_search") && sql.contains("sess-1"))
        })
        .await;
        eventually("the broker's call has the session too", || {
            let written = super::held(&models.written);
            let mut calls = written.iter().filter(|sql| sql.contains("session:tool:"));
            calls.any(|sql| sql.contains("web_search") && sql.contains("sess-1"))
        })
        .await;
        // The plan is kept for replay under the key its own request has; a plan without nodes is not kept.
        let key = intent_key("search the web for linux kernel CVEs");
        let kept = || {
            let written = super::held(&models.written);
            let plans = written.iter().filter(|sql| sql.contains("run_template"));
            plans.cloned().collect::<Vec<_>>()
        };
        eventually("the plan is stored", || !kept().is_empty()).await;
        let plans = kept();
        assert!(plans.len() == 1 && plans[0].contains(&key), "{plans:?}");

        let mut dag =
            json!({"nodes": [{"id": "a1", "agent": "researcher", "prompt": "investigate X"}]});
        let result = execute_dag(&app, &mut dag, None).await;
        let row = &result["node_results"][0];
        for (key, value) in [
            ("tool", json!("agent:researcher")),
            ("success", json!(true)),
            ("output", json!("AGENT-ANSWER")),
            ("node_id", json!("a1")),
        ] {
            assert_eq!(row[key], value, "agent node: {key}");
        }
        let asked = super::held(&models.asked);
        let messages = asked[0]["messages"].as_array().unwrap();
        assert!(
            messages.contains(&json!({"role": "user", "content": "investigate X"})),
            "{messages:?}"
        );
        assert_eq!((asked.len(), super::held(&commands).len()), (1, 1));
    }

    /// Only a judge that is asked and satisfied ends the extra passes early.
    async fn deepening() {
        let points = "a concrete primary answer\n\ndistinct coverage point 1\n\ndistinct coverage point 2\n\n\
                      distinct coverage point 3\n\ndistinct coverage point 4";
        for (label, early_exit, verdict, usable, passes, judged) in [
            ("switched off", false, "yes", true, 4, 0),
            ("satisfied", true, "yes", true, 0, 1),
            ("not satisfied", true, "no", true, 4, 4),
            ("a judge that fails", true, "yes", false, 4, 0),
        ] {
            let models = Models {
                verdict,
                ..Models::default()
            };
            let (models, at) = models.serve().await;
            let at = format!("{at}/v1");
            // The judge's model belongs to a shared pool that has no lease.
            let broken = "[llamacpp.sharing]\nenabled = true\n[llamacpp.distributed]\nmodel_name = \"judge\"\n";
            let app = app_with(
                &format!(
                    "deepen_fetch = false\ndeepen_iters = 4\ndeepen_deadline_s = 30\n\
                     deepen_judge_timeout_s = 5\ndeepen_early_exit = {early_exit}\n{}",
                    if usable { "" } else { broken }
                ),
                &[
                    ("MIOS_REFINE_ENDPOINT", &at),
                    ("MIOS_REFINE_MODEL", "judge"),
                ],
            );
            let facet = json!({"endpoint": at, "model": "facet", "lane": "gpu"});
            app.part::<AgentRegistry>().insert("facet", facet);
            let mut node =
                json!({"agent": "facet", "_base_query": "what is the status of X", "title": "X"});
            let first = json!({"output": "a concrete primary answer", "success": true});
            let result = half_done(&app).deepen(&mut node, first.clone()).await;
            let expected = if passes == 0 {
                first
            } else {
                json!({"output": points, "success": true, "deepened": passes, "fetched": 0})
            };
            assert_eq!(result, expected, "{label}");
            let asked = (models.asked("facet"), models.asked("judge"));
            assert_eq!(asked, (passes, judged), "{label}");
        }
    }

    /// Two agents are shown while both still write, each under its own name, and end with the run.
    async fn participants(saturate: bool, mode: &str) {
        let label = format!("saturate {saturate}, {mode}");
        let names = ["node-a", "node-b"].map(str::to_owned);
        let models = Models {
            breaks: if mode == "partial-error" {
                "node-b"
            } else {
                ""
            },
            go: Some(tokio::sync::Semaphore::new(0)),
            ..Models::default()
        };
        let (models, at) = models.serve().await;
        let app = app_with(
            &format!("swarm_saturate = {saturate}\ndag_node_retry = 0\nturn_deadline_s = 5\n"),
            &[("MIOS_WORKER_TOOLS", "false")],
        );
        for name in &names {
            let cfg = json!({"endpoint": format!("{at}/v1"), "model": name, "lane": "cpu"});
            app.part::<AgentRegistry>().insert(name, cfg);
        }
        let nodes = names.clone().map(|name| {
            json!({"id": format!("id-{name}"), "agent": name, "prompt": format!("analyze {name}"),
                   "deps": []})
        });
        let dag = json!({"summary": "two perspectives", "nodes": nodes});
        let mut stream = streamed(&app, dag, &label);
        let (mut wire, mut events, mut visible) = (String::new(), Vec::new(), BTreeSet::new());
        let mut result = None;
        let end = Instant::now() + Duration::from_secs(5);
        while let Some(item) = tokio::time::timeout_at(end, stream.next())
            .await
            .unwrap_or_else(|_| panic!("{label}: stuck after {wire}"))
        {
            let frame = match item {
                DagItem::Event(frame) => frame,
                DagItem::Result { result: last, .. } => {
                    assert!(result.replace(last).is_none(), "{label}: two results");
                    continue;
                }
            };
            wire += &frame;
            let event: Value =
                serde_json::from_str(frame.strip_prefix("data: ").unwrap().trim_end()).unwrap();
            let shown = event["mios_participant"].clone();
            events.push(event);
            if shown["kind"] == "content" && visible.insert(text(&shown, "agent")) {
                if visible.len() < names.len() {
                    continue;
                }
                assert!(super::held(&models.closed).is_empty(), "{label}");
                if mode == "disconnect" {
                    break;
                }
                models.go.as_ref().unwrap().add_permits(names.len());
            }
        }
        drop(stream);
        let both = BTreeSet::from(names);
        assert_eq!(visible, both, "{label}");
        eventually(&label, || {
            *super::held(&models.closed) == both
                && super::held(&app.part::<ChatRuns>().0).is_empty()
        })
        .await;
        for body in super::held(&models.asked).iter() {
            assert_eq!(body["stream"], true, "{label}");
            let thinking = &body["chat_template_kwargs"]["enable_thinking"];
            assert_eq!(thinking, true, "{label}");
        }
        if mode == "disconnect" {
            assert_eq!(result, None, "{label}");
            return;
        }

        let broken = mode == "partial-error";
        let result = result.unwrap();
        assert_eq!(result["success"], !broken, "{label}");
        let outputs: HashMap<String, String> = result["node_results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| (text(row, "node_id"), text(row, "output")))
            .collect();
        let second = if broken { "" } else { "node-b finding" };
        let expected = [("id-node-a", "node-a finding"), ("id-node-b", second)];
        let expected = expected.map(|(id, output)| (id.to_owned(), output.to_owned()));
        assert_eq!(outputs, HashMap::from(expected), "{label}");

        assert!(!wire.contains("[DONE]"), "{label}");
        assert!(!wire.contains("private diagnostic"), "{label}");
        let mut shown: HashMap<String, Vec<Value>> = HashMap::new();
        for event in events {
            assert_eq!(event["model"], "mios-ai", "{label}");
            for choice in event["choices"].as_array().unwrap() {
                assert!(!py::truthy(&choice["finish_reason"]), "{label}: {event}");
            }
            let part = event["mios_participant"].clone();
            if part.is_object() {
                shown.entry(text(&part, "id")).or_default().push(part);
            }
        }
        assert_eq!(shown.len(), 2, "{label}");
        let ids: BTreeSet<_> = shown
            .values()
            .map(|rows| text(&rows[0], "node_id"))
            .collect();
        assert_eq!(
            ids,
            BTreeSet::from(["id-node-a", "id-node-b"].map(str::to_owned)),
            "{label}"
        );
        for rows in shown.values() {
            let kinds: Vec<_> = rows.iter().map(|row| text(row, "kind")).collect();
            let failed = broken && rows[0]["agent"] == "node-b";
            let last = if failed { "error" } else { "done" };
            assert_eq!(kinds, ["start", "reasoning", "content", last], "{label}");
            for (at, row) in rows.iter().enumerate() {
                assert_eq!(row["sequence"], at, "{label}");
            }
        }
    }
}
