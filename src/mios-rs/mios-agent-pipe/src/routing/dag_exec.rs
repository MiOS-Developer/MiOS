// AI-hint: Runs a graph of agent and tool nodes level by level or saturated, with checkpoints, retries, deepening, deadlines and live events.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dag_exec.py, src/mios-rs/mios-agent-pipe/src/routing/dag_validate.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_plan.rs, src/mios-rs/mios-agent-pipe/src/routing/swarm.rs
//! A result is `{success, summary, nodes_total, nodes_executed, node_results}`, plus `timed_out` (and `superseded` when
//! streaming) for a run that was stopped. Running a graph changes its nodes: `prompt` and `args` gain the facts found so
//! far, and `_grounding` the research added while deepening, which the synthesis reads afterwards.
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
    observability::session_events::sanitize_tool_text,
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

/// The result of a run stopped before it finished.
fn stopped(dag: &Value) -> Value {
    json!({"success": false, "summary": summary(dag),
           "nodes_total": dag["nodes"].as_array().map_or(0, Vec::len),
           "nodes_executed": 0, "node_results": []})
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

    /// The session's stored facts as a block of text; None when the store has no answer.
    async fn facts(&self) -> Option<String> {
        let session = self.session()?;
        let select = "SELECT claim, source FROM fact_ledger WHERE session_id = ";
        let answer = db::read(
            self.app,
            &format!("{select}'{}'", Self::quoted(session)),
            Some(&format!("{select}%(session_id)s")),
            &json!({"session_id": session}),
        )
        .await?;
        fact_block(&answer)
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
                    let done = self.emit(|| DagEvent::Done(node.clone(), res.clone()));
                    meanwhile(&mut running, &mut landed, done).await;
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
                    let engage = self.emit(|| DagEvent::Engage(node.clone()));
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
            let done = self.emit(|| DagEvent::Done(node.clone(), res.clone()));
            meanwhile(&mut running, &mut landed, done).await;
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
                self.emit(|| DagEvent::Done((*node).clone(), res.clone()))
                    .await;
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

    /// The results of one round, in place of an earlier run's. They are a record: no run resumes from them.
    fn checkpoint(&self, round: usize, results: Vec<Value>) {
        let Some(session) = self.session() else {
            return;
        };
        let key = format!("{session}:superstep_{round}");
        let quoted = Self::quoted(&key);
        db_fire_post(
            self.app,
            format!("DELETE FROM session WHERE id = '{quoted}'"),
        );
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

async fn run_dag(
    app: &Arc<App>,
    dag: &mut Value,
    session_id: Option<&str>,
    events: Option<mpsc::Sender<DagEvent>>,
    deepen: bool,
) -> Value {
    capture_run_template(app, dag, session_id);
    let run = Run {
        app,
        set: app.part::<Settings>(),
        session_id,
        summary: summary(dag),
        events,
        found: Mutex::default(),
        answered: AtomicUsize::new(0),
        expected: AtomicUsize::new(0),
    };
    let verdict = validate_dag(dag);
    let mut repaired = verdict.remediation_order;
    let nodes: &mut [Value] = if verdict.is_valid {
        dag.get_mut("nodes")
            .and_then(Value::as_array_mut)
            .map_or(&mut [], Vec::as_mut_slice)
    } else {
        crate::warning!(
            "DAG validation failed (status={}); remediating to linear order",
            verdict.status
        );
        &mut repaired
    };
    let mut total = nodes.len();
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
    json!({"success": success, "summary": run.summary, "nodes_total": total,
           "nodes_executed": results.len(), "node_results": results})
}

// ---- entry points ------------------------------------------------------------------------------

/// Without a turn deadline, events or deepening; a node that fails is part of the result.
pub fn execute_dag<'a>(
    app: &'a Arc<App>,
    dag: &'a mut Value,
    session_id: Option<&'a str>,
) -> BoxFuture<'a, Value> {
    Box::pin(run_dag(app, dag, session_id, None, false))
}

/// `execute_dag` under the turn deadline. Dropping this future stops every node, as cancelling the caller does in Python.
/// A client that leaves meanwhile ends the whole request, unless `request_cancel_enable` is off.
pub fn execute_dag_bounded<'a>(
    app: &'a Arc<App>,
    dag: &'a mut Value,
    session_id: Option<&'a str>,
    deepen_barrier: bool,
) -> BoxFuture<'a, Value> {
    Box::pin(async move {
        let settings = app.part::<Settings>();
        let _ends = settings.request_cancel_enable.then(ctx::ends_with_client);
        let limit = settings.turn_deadline_s;
        let run = run_dag(app, dag, session_id, None, deepen_barrier);
        if let Ok(result) = timeout(seconds(limit), run).await {
            return result;
        }
        crate::warning!("non-streaming turn deadline {limit:.0}s exceeded -> partial result");
        let mut result = stopped(dag);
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
pub fn execute_dag_emitting(
    app: &Arc<App>,
    dag: Value,
    session_id: Option<String>,
    chat_id: String,
    model: String,
    deepen_barrier: bool,
) -> DagStream {
    let app = app.clone();
    let (send, receive) = mpsc::channel(1);
    let task = ctx::spawn_owned(async move {
        let session = session_id.as_deref();
        let shown = Shown::new(&app, &chat_id, &model);
        let last = emitting(shown, dag, session, deepen_barrier, &send).await;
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
    out: &mpsc::Sender<DagItem>,
) -> DagItem {
    let app = shown.app;
    let chat = ChatRun::enter(app, shown.chat_id);
    let limit = app.part::<Settings>().turn_deadline_s;
    let end = after(limit);
    let (tell, mut events) = mpsc::channel(1);
    let result = {
        let mut run = pin!(run_dag(app, &mut dag, session_id, Some(tell), deepen));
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
        let mut result = stopped(&dag);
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

/// Reads claim and source off each element of the answer as `db::read` gives it, as the Python does.
fn fact_block(answer: &Value) -> Option<String> {
    let rows = answer.as_array().filter(|rows| !rows.is_empty())?;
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

    fn app(dispatch: &str) -> Arc<App> {
        App::for_test(
            &format!("[ports]\nagent_pipe = 1\npgvector = 1\n[run_template]\nenable = false\n[dispatch]\n{dispatch}\n"),
            &[],
        )
    }

    fn graph() -> Value {
        json!({"summary": "s", "nodes": [
            {"id": "a", "tool": "t"},
            {"id": "fail", "tool": "t", "deps": ["a"]},
            {"id": "behind", "tool": "t", "deps": ["fail"]},
            {"id": "raise", "agent": "x"},
            {"id": "after", "agent": "x", "deps": ["raise", "a"]},
            {"id": "free", "tool": "t", "deps": ["a"]},
        ]})
    }

    fn outputs(result: &Value) -> Vec<(String, String)> {
        let rows = result["node_results"].as_array().unwrap().iter();
        let mut rows: Vec<_> = rows
            .map(|row| (text(row, "node_id"), text(row, "output")))
            .collect();
        rows.sort();
        rows
    }

    #[tokio::test]
    async fn failures_skip_what_waits_for_them() {
        ctx::scope(async {
            ctx::set(nodes());
            let result = execute_dag(&app("swarm_saturate = true"), &mut graph(), None).await;
            assert_eq!(
                (
                    &result["success"],
                    &result["nodes_total"],
                    &result["nodes_executed"]
                ),
                (&json!(false), &json!(6), &json!(6))
            );
            let expected = [
                ("a", "ok"),
                ("after", "node after skipped: dependency failed"),
                ("behind", "node behind skipped: dependency failed"),
                ("fail", "ok"),
                ("free", "ok"),
                ("raise", "node raise raised: boom"),
            ];
            assert_eq!(
                outputs(&result),
                expected.map(|(id, out)| (id.into(), out.into()))
            );

            // By level: the first round has a failure, so there is no second.
            let result = execute_dag(&app("swarm_saturate = false"), &mut graph(), None).await;
            let expected = [("a", "ok"), ("raise", "node raise raised: boom")];
            assert_eq!(
                outputs(&result),
                expected.map(|(id, out)| (id.into(), out.into()))
            );
            assert_eq!(result["nodes_total"], 6);

            // An entry that is no node must not take the place of one whose id is "?".
            let mut odd = json!({"nodes": [{"id": "?", "tool": "t"}, "junk"]});
            let result = execute_dag(&app("swarm_saturate = false"), &mut odd, None).await;
            assert_eq!(result["node_results"][0]["tool"], "t");
        })
        .await;
    }

    #[tokio::test]
    async fn deadline_and_a_reader_that_leaves_stop_the_nodes() {
        ctx::scope(async {
            let held = Arc::new(());
            let copy = held.clone();
            ctx::set(Nodes(Arc::new(move |_, _| {
                let copy = copy.clone();
                Box::pin(async move {
                    let _copy = copy;
                    std::future::pending().await
                })
            })));
            let mut dag = json!({"summary": "s", "nodes": [{"id": "1"}, {"id": "2"}]});
            let limited = app("turn_deadline_s = 0.05");
            let result = execute_dag_bounded(&limited, &mut dag, None, false).await;
            assert_eq!(
                result,
                json!({"success": false, "summary": "s", "nodes_total": 2,
                    "nodes_executed": 0, "node_results": [], "timed_out": true})
            );
            // One for `held`, one for `Nodes`.
            assert_eq!(Arc::strong_count(&held), 2);

            // A caller that goes takes its nodes with it; only the switch lets a client that leaves end the request.
            for cancel in [0, 1] {
                let app = app(&format!("request_cancel_enable = {cancel}"));
                let abandon = ctx::Abandon::new();
                ctx::set(abandon.clone());
                let run = execute_dag_bounded(&app, &mut dag, None, false);
                tokio::select! {
                    _ = run => panic!("the nodes never end"),
                    () = abandon.wanted() => assert_eq!(cancel, 1),
                    () = tokio::time::sleep(Duration::from_millis(50)) => assert_eq!(cancel, 0),
                }
                assert_eq!(Arc::strong_count(&held), 2);
            }
        })
        .await;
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
        execute_dag_emitting(app, dag, None, chat_id.into(), "m".into(), false)
    }

    #[tokio::test]
    async fn a_stream_ends_with_the_result_and_the_graph() {
        ctx::scope(async {
            ctx::set(nodes());
            let app = app("swarm_saturate = true");
            // Many nodes share a channel with room for one event.
            let many: Vec<Value> = (0..20).map(|id| json!({"id": id, "tool": "t"})).collect();
            let dag = json!({"nodes": many});
            let run = last(streamed(&app, dag.clone(), "c"));
            let (result, after) = timeout(Duration::from_secs(20), run).await.expect("stuck");
            assert_eq!(
                (&result["success"], &result["nodes_executed"]),
                (&json!(true), &json!(20))
            );
            assert_eq!(after, dag);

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
                                      "node_results": [], "timed_out": false, "superseded": true})
            );
            assert!(!other.is_finished());
            other.abort();
            assert!(held(&app.part::<ChatRuns>().0).is_empty());
        })
        .await;
    }

    #[test]
    fn references_take_the_naming_field_the_named_field_or_the_text() {
        let lines = concat!(
            r#"{"category":"linux-flatpak","name":"devel","description":"Files (org.gnome.Nautilus.Devel)","launch":"mios-gui devel"}"#,
            "\n",
            r#"{"category":"linux-rpm-gui","name":"org.gnome.Nautilus.Devel_flatpak","description":"Files","launch":"mios-gui org.gnome.Nautilus.Devel_flatpak"}"#,
            "\n"
        );
        let results: HashMap<String, Value> = [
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
            assert_eq!(substitute_refs(&args, &results).unwrap(), want, "{case}");
        }
    }

    #[test]
    fn references_and_facts_reach_the_arguments() {
        let results = HashMap::from([
            (
                "n1".to_owned(),
                json!({"output": r#"{"launch": "exec-tok9", "n": 4}"#}),
            ),
            ("n2".to_owned(), json!({"output": "plain-tok-42\nsecond"})),
        ]);
        let args = json!({"a": "#En1.launch", "b": "run #En1 now", "c": "#En2", "d": "#En9 #En9.x", "e": 5,
                          "f": "#En1.n"});
        assert_eq!(
            substitute_refs(&args, &results).unwrap(),
            json!({"a": "exec-tok9", "b": "run exec-tok9 now", "c": "plain-tok-42", "d": "#En9 #En9.x", "e": 5,
                   "f": "exec-tok9.n"})
        );
        assert_eq!(substitute_refs(&Value::Null, &results).unwrap(), json!({}));
        assert!(substitute_refs(&json!(["x"]), &results).is_err());

        let facts =
            fact_block(&json!([{"claim": "GPU is at 72C", "source": "smi"}, {"claim": "b"}]))
                .unwrap();
        let mut node = json!({"prompt": "Tune", "args": {"query": "q", "n": 1}});
        add_facts(&mut node, &facts);
        let block = "\n[Grounded Facts from Research]:\n- Claim: GPU is at 72C (Source: smi)\n- Claim: b (Source: unknown)\n";
        assert_eq!(
            node,
            json!({"prompt": format!("Tune\n{block}"), "args": {"query": format!("q\n{block}"), "n": 1}})
        );
        assert_eq!(fact_block(&json!([])), None);
    }
}
