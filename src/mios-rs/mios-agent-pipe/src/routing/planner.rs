// AI-hint: Asks the planner model to split a multi-step request into a DAG of verbs and sub-agents, checks the answer, and orders DAG nodes into concurrent levels.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/planner.py, src/mios-rs/mios-agent-pipe/src/routing/replay.rs, src/mios-rs/mios-agent-pipe/src/routing/run_template.rs
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{json, Value};

use super::{
    agentreg::{AgentRegistry, Registry},
    dispatch_cmd::build_dispatch_cmd,
    jsonsalvage::loads_lenient,
    lanes_resolver::{inference_headers, pick_inference_backend},
    replay::match_template,
    routing::RoutingDomains,
    run_template::load_run_templates,
    verbcatalog::{render_verb_catalog, RecipeCatalog, VerbCatalog},
};
use crate::{
    app::App,
    kernel::{
        config::{env_set, is_on, toml_section, Config},
        outbound::post_json,
    },
    py,
    server::{
        enrich::{is_action_domain, routed_domain},
        registries::AgentCatalog,
        settings::Settings,
    },
};

/// PLANNER_SHORT_PROMPT_CHARS and PLANNER_SHORT_PROMPT_WORDS: a prompt within both is short enough to need no plan.
/// They are `[planner].short_prompt_chars` and `short_prompt_words`, or 60 and 10 where those are unset.
/// The other PLANNER_* settings are fields of `kernel::config::Config`.
pub fn short_prompt_limits(app: &Arc<App>) -> (i64, i64) {
    let settings = app.part::<Settings>();
    (
        settings.planner_short_prompt_chars.unwrap_or(60),
        settings.planner_short_prompt_words.unwrap_or(10),
    )
}

/// The system prompt up to the verb catalogue, which the recipe catalogue follows.
const INSTRUCTIONS: &str = r##"You are the MiOS planner (Agentic-OS DAG decomposition layer).
The user's prompt has been classified as multi-step. Your job is
to emit a DAG of MiOS dispatch verbs that, executed in topological
order, fulfills the user's intent. Emit JSON ONLY.

REASON -> PLAN -> DELEGATE meta-rule:
  For any 'open / find / install / use / launch X' intent, the
  FIRST DAG layer is ALWAYS a PARALLEL FAN-OUT of every relevant
  inventory / search verb from the verb catalog below (deps=[]).
  The action verb depends on ALL of them (deps=[n1,n2,...]) so it
  runs only after probes complete. Never emit a single-node DAG
  that goes straight to the action without the fan-out first --
  the downstream agent has to be able to choose the right target,
  and choosing requires evidence from MULTIPLE surfaces (Windows-
  side index, Linux-side inventory, package managers, cached FS
  map). A single refusal turn that declares something absent
  without running any probe first is a defect.

Output shape (EXACT):
{"action":"decompose",
 "summary": "<one-line plan in user's language>",
 "nodes": [
   {"id":"n1","tool":"<verb>","args":{...},"deps":[]},
   {"id":"n2","tool":"<verb>","args":{...},"deps":["n1"]},
   {"id":"n3","agent":"<sub-agent>","prompt":"<sub-task>","deps":[]},
   ...
 ]}

TWO node kinds -- pick per sub-task:
  * a `tool` node runs ONE MiOS dispatch verb (direct OS action /
    probe; from the verb catalog below).
  * an `agent` node DELEGATES a self-contained sub-task to a named
    sub-agent (from the sub-agent roster below) -- use it when the
    sub-task needs an agent's own reasoning + tool-loop (code work ->
    the coding agent; open-ended research/synthesis -> a general
    agent; a quick second opinion / summary -> the cpu reasoner).
    `prompt` is the sub-task in the user's language; it MAY contain
    #E<id> refs to upstream outputs (substituted at run time).
ROUTE DIFFERENT sub-tasks to DIFFERENT agents and give independent
ones deps=[] so they run CONCURRENTLY (the executor runs every node
whose deps are satisfied in parallel). Weigh the whole roster -- do
not funnel everything to one agent. Reserve agent nodes for sub-tasks
a single verb cannot cover; do not wrap a plain verb in an agent node.

If you cannot decompose into AT LEAST 2 dispatchable nodes, emit
{"action":"decompose","summary":"","nodes":[]} so the chain falls
through to the backend sub-agent (Hermes / OpenCode / etc.) which
has tool-calling + web access itself.

ReWOO-style forward refs: an arg can reference an upstream node's
stdout via `#E<node-id>` or `#E<node-id>.<field>`. The dispatcher
substitutes the actual output at execute time, so you don't have
to know the runtime value when planning. Two ref forms:

  #E<id>          smart-extract a single useful field from the
                  upstream output (handles JSON / NDJSON / plain
                  text; picks `name` / `launch` / `title` / `id`
                  / `path` in that order). Use when you don't
                  care which field, just want THE useful value.

  #E<id>.<field>  extract a NAMED field from the upstream's JSON
                  output. PREFERRED when you know which field you
                  need -- avoids ambiguity if the model picks the
                  wrong default field.

Example A -- list games, research, LAUNCH THE BEST. An AGENT node researches
the real inventory + names the winner; the launch refs THAT node's output
(#En2), NOT the first item -- and it is a REAL launch_verified VERB node so
it ACTUALLY FIRES (never just narrate 'launching X'):
  {"id":"n1","tool":"mios_apps","args":{"filter":"games"},"deps":[]},
  {"id":"n2","agent":"hermes","prompt":"From these installed GAMES -> #En1 -- do ONE web search comparing their aggregate review scores (one comparative query, not per-title); pick the single highest-rated ACTUAL GAME (ignore non-game library items like wallpaper/utility/benchmark/redistributable entries). Output STRUCTURED JSON ONLY, no prose: {\"winner\":\"<exact launch name from the list>\"}.","format":"json","deps":["n1"]},
  {"id":"n3","tool":"launch_verified","args":{"name":"#En2.winner"},"deps":["n2"]}

Example B -- find a file then open it (PREFER this over mios-find
for `find X` / `where is X` -- directory_lookup is ~100x faster):
  {"id":"n1","tool":"directory_lookup","args":{"query":"<X>","kind":"file","limit":1},"deps":[]},
  {"id":"n2","tool":"text_view","args":{"path":"#En1.path"},"deps":["n1"]}

NEVER paste the raw `#E<id>` value into a launcher arg without
thought -- mios_apps + directory_lookup return NDJSON-like results
(one record per hit), so a bare #En1 in open_app(name=#En1) would
substitute only the FIRST hit's smart-extracted field. If you want
a specific record's specific field, use #En1.<field> to pull it
explicitly (.name / .app_id / .path / .launch / .description).

CRITICAL: the action verb's target NAME comes from the PROBE'S
OUTPUT (#En1.app_id / #En1.short_name / #En1.name), NEVER from
the probe verb's OWN name:
  WRONG -- launch_app(name='mios_apps')   <-- emits the probe verb name
  WRONG -- launch_app(name='mios-apps')   <-- same defect with hyphen
  RIGHT -- launch_app(name='#En1.app_id') <-- ref the discovered app
If you cannot decompose 'find X then launch X' into ref-substitution,
emit empty nodes and let the backend sub-agent handle it -- never
fall back to launching the discovery tool itself.

Available verbs (SSOT: mios.toml [verbs.*]; renderer reads it at
boot, no English baked in this file). Use EXACT name + args shape
-- the dispatcher rejects unknown verbs:

"##;

/// What stands between the recipe catalogue and the agent catalogue.
const ROSTER: &str = r##"Sub-agent roster for `agent` nodes (SSOT: mios.toml [agents.*]; use
the EXACT name -- the executor rejects unknown agents):

"##;

/// What follows the agent catalogue, up to the node limit.
const PATTERNS: &str = r##"Common patterns (study these before emitting):

  open + position:
    n1 open_app(name=X) -> n2 focus_window(title=X) -> n3 position_window(title=X, x=A, y=B)

  open + write file (NO more pc_type+pc_key; use text_create):
    n1 text_create(path=P, content=C) -> n2 text_view(path=P)

  flatpak launch with health check:
    n1 flatpak_preflight(id=X) -> n2 open_app(name=X)
    (preflight halts on broken sandbox; agent surfaces real error)

  inventory + filter (e.g. 'show me my browsers'):
    n1 mios_apps(filter='browser') -> n2 (chain only when narrowing further)

  install + launch:
    n1 winget_search(query=X) -> n2 winget_install(id=X) -> n3 open_app(name=X)
    n1 flatpak_search(query=X) -> n2 flatpak_install(id=X) -> n3 open_app(name=X)

  tile two windows:
    n1 position_window(title=L, x=0, y=0) -> n2 resize_window(title=L, ...)
    n3 position_window(title=R, x=HW, y=0) -> n4 resize_window(title=R, ...)

When NOT to decompose (return empty nodes):
- Web research / 'find reviews of X' / 'what's the best Y' -- the backend
  sub-agent owns web_search/web_extract; no broker verb covers it.
- Pure conversational / explanation requests -- those are chat, not DAG.
- Multi-source synthesis where the planner can't fix the source list
  upfront -- delegate to the backend sub-agent.
- For inventory + research + ACTION like 'find my games, look up reviews,
  launch the best': emit the FULL DAG per Example A -- the inventory verb,
  then an AGENT node that researches + names the winner, then the action
  verb (launch_verified) ref-ing that winner (#E). Do NOT defer the action
  to a later turn and do NOT emit the inventory step alone: the user asked
  for the launch to HAPPEN this turn.

Rules:
- Linearize when possible: each node depends only on its predecessor.
"##;

/// `_PLANNER_SYSTEM`: the full system prompt, with every catalogue in it.
pub fn planner_system(app: &Arc<App>) -> String {
    system_with(app, &app.part::<VerbCatalog>().rendered)
}

fn system_with(app: &Arc<App>, verbs: &str) -> String {
    prompt(
        verbs,
        &app.part::<RecipeCatalog>().rendered,
        &app.part::<AgentCatalog>().rendered,
        app.part::<Config>().planner_max_nodes,
    )
}

fn prompt(verbs: &str, recipes: &str, agents: &str, max_nodes: i64) -> String {
    format!(
        "{INSTRUCTIONS}{verbs}\n\n{recipes}\n\n{ROSTER}{agents}\n\n{PATTERNS}\
         - Cap your DAG at {max_nodes} nodes.\n\
         - Output JSON ONLY -- no preamble, no markdown, no commentary."
    )
}

/// The system prompt with only the routed domain's verbs, or with those of every domain that writes when it is one
/// of them, because one desktop action crosses several. An unknown or empty domain gets the full prompt.
fn planner_system_for(app: &Arc<App>, domain: Option<&str>) -> String {
    let Some(domain) = domain else {
        return planner_system(app);
    };
    let domains = app.part::<RoutingDomains>();
    if !py::truthy(&domains.domains[domain]["verbs"]) {
        return planner_system(app);
    }
    let verbs_of = |entry: &Value| entry["verbs"].as_array().cloned().unwrap_or_default();
    let allowed: Vec<Value> = if is_action_domain(app, Some(domain)) {
        let all = domains.domains.as_object().into_iter().flatten();
        all.filter(|(name, _)| is_action_domain(app, Some(name)))
            .flat_map(|(_, entry)| verbs_of(entry))
            .collect()
    } else {
        verbs_of(&domains.domains[domain])
    };
    let catalog = app.part::<VerbCatalog>();
    let mut narrow = catalog.verbs.as_object().cloned().unwrap_or_default();
    narrow.retain(|name, _| allowed.iter().any(|verb| verb == name));
    if narrow.is_empty() || catalog.rendered.is_empty() {
        return planner_system(app);
    }
    system_with(app, &render_verb_catalog(&Value::Object(narrow)))
}

/// Whether to replay, the overlap a match needs, and how many templates to compare: `[run_template].replay_*`.
fn replay_settings(app: &Arc<App>) -> (bool, f64, i64) {
    let table = toml_section(app, "run_template");
    let enabled = env_set(app, "MIOS_RUN_TEMPLATE_REPLAY")
        .unwrap_or_else(|| py::str_or_empty(&table["replay_enable"]));
    (
        is_on(&enabled),
        py::float(&table["replay_threshold"]).unwrap_or(0.85),
        py::int(&table["replay_candidates"]).unwrap_or(50).max(1),
    )
}

/// The stored DAG for a repeated request, marked as replayed.
fn replayed(user_text: &str, templates: &[Value], threshold: f64) -> Option<Value> {
    let (template, score, why) = match_template(user_text, templates, threshold);
    let Some(template) = template else {
        crate::info!("run-template replay: planning ({why})");
        return None;
    };
    let mut dag = template["dag"].clone();
    let count = dag["nodes"].as_array().map_or(0, Vec::len);
    dag["replayed"] = json!(true);
    dag["replay_score"] = json!((score * 1e4).round_ties_even() / 1e4);
    crate::info!("run-template replay: HIT ({why}, {count} node(s)) -- planner call skipped");
    Some(dag)
}

/// The DAG for a request (`nodes`, `summary`, `intent`; `replayed` and `replay_score` when a stored one was
/// reused), or None when it needs no plan or the planner gave no usable one.
pub fn decompose_intent<'a>(app: &'a Arc<App>, user_text: &'a str) -> BoxFuture<'a, Option<Value>> {
    Box::pin(async move {
        let config = app.part::<Config>();
        let text = user_text.trim();
        if !config.planner_enabled || text.is_empty() {
            return None;
        }
        let (replay, threshold, candidates) = replay_settings(app);
        if replay {
            let templates = load_run_templates(app, candidates).await;
            if let Some(dag) = replayed(text, &templates, threshold) {
                return Some(dag);
            }
        }
        let domain = routed_domain();
        let (chars, words) = (py::len(text), text.split_whitespace().count());
        let (few_chars, few_words) = short_prompt_limits(app);
        if (chars as i64) < few_chars
            && words as i64 <= few_words
            && !is_action_domain(app, domain.as_deref())
        {
            crate::info!("planner: short-prompt skip ({chars} chars, {words} words)");
            return None;
        }
        let answer = ask(app, user_text, domain.as_deref()).await?;
        let content = answer["choices"][0]["message"]["content"].as_str()?;
        let mut dag = loads_lenient(without_fence(content))?;
        let agents = app.part::<AgentRegistry>().all();
        let runnable = |tool: &str, args: &mut Value| match build_dispatch_cmd(app, tool, args) {
            Ok(command) => command.is_some(),
            Err(why) => {
                crate::warning!("planner gave {tool} unusable arguments: {why}");
                false
            }
        };
        if !check_nodes(&mut dag, config.planner_max_nodes, &agents, runnable) {
            return None;
        }
        // Capture keys the stored template on the request itself, so without this no template could be replayed.
        dag["intent"] = json!(py::head(text, 2000));
        Some(dag)
    })
}

/// The planner model's reply, or None when it could not be had.
async fn ask(app: &Arc<App>, user_text: &str, domain: Option<&str>) -> Option<Value> {
    let config = app.part::<Config>();
    let picked = pick_inference_backend(
        app,
        &config.planner_endpoint,
        &config.planner_model,
        &["MIOS_AGENT_PIPE_PLANNER_ENDPOINT"],
        &["MIOS_AGENT_PIPE_PLANNER_MODEL"],
        false,
    )
    .await;
    let (endpoint, model) = picked
        .inspect_err(|why| crate::warning!("planner has no model to ask: {why}"))
        .ok()?;
    let request = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": planner_system_for(app, domain)},
            {"role": "user", "content": py::head(user_text, 4000)},
        ],
        "response_format": {"type": "json_object"},
        "temperature": 0.0,
        "max_tokens": config.planner_max_tokens,
        "stream": false,
    });
    let reply = post_json(
        app,
        &format!("{endpoint}/chat/completions"),
        &request,
        inference_headers(app, &endpoint),
        config.planner_timeout_s as f64,
    )
    .await
    .ok()?;
    if reply.status != 200 {
        return None;
    }
    serde_json::from_slice(&reply.bytes().await.ok()?)
        .inspect_err(|why| crate::warning!("planner unexpected error: {why}"))
        .ok()
}

/// A model's answer without the code fence around it.
fn without_fence(content: &str) -> &str {
    let content = content.trim();
    let content = content.strip_prefix("```").map_or(content, |inner| {
        inner.strip_prefix("json").unwrap_or(inner).trim_start()
    });
    content.strip_suffix("```").map_or(content, str::trim_end)
}

/// Whether the plan can run: two or more nodes, of which the first `max_nodes` are kept, each for a known agent with
/// a prompt or for a verb that `runnable` accepts.
fn check_nodes(
    dag: &mut Value,
    max_nodes: i64,
    agents: &Registry,
    mut runnable: impl FnMut(&str, &mut Value) -> bool,
) -> bool {
    let Some(nodes) = dag.get_mut("nodes").and_then(Value::as_array_mut) else {
        return false;
    };
    if nodes.len() < 2 {
        return false;
    }
    nodes.truncate(usize::try_from(max_nodes).unwrap_or(0));
    nodes.iter_mut().all(|node| {
        if node.get("id").is_none() {
            return false;
        }
        let agent = &node["agent"];
        if py::truthy(agent) {
            if !agents.contains_key(&py::str(agent)) {
                let agent = py::repr(agent);
                crate::info!("planner emitted unknown agent {agent}; discarding DAG");
                return false;
            }
            if py::str_or_empty(&node["prompt"]).trim().is_empty() {
                let id = py::repr(&node["id"]);
                crate::info!("planner agent node {id} missing prompt; discarding");
                return false;
            }
            return true;
        }
        let Some(tool) = node.get("tool").cloned() else {
            return false;
        };
        let mut none = json!({});
        let args = match node.get_mut("args") {
            Some(args) if py::truthy(args) => args,
            _ => &mut none,
        };
        let known = runnable(&py::str(&tool), args);
        if !known {
            let tool = py::repr(&tool);
            crate::info!("planner emitted unknown verb {tool}; discarding DAG");
        }
        known
    })
}

/// The ids a node waits for; those of a plain string are its characters, and those of a table its keys.
pub(super) fn node_deps(node: &Value) -> Vec<Value> {
    match &node["deps"] {
        Value::Array(ids) => ids.clone(),
        Value::String(text) => text.chars().map(|c| json!(c.to_string())).collect(),
        Value::Object(rows) => rows.keys().map(|id| json!(id)).collect(),
        _ => Vec::new(),
    }
}

/// Nodes grouped into rounds that can run at once; a cycle is broken one node at a time.
pub fn dag_levels(nodes: &[Value]) -> Vec<Vec<Value>> {
    let mut remaining: Vec<&Value> = nodes.iter().filter(|n| n.get("id").is_some()).collect();
    let mut levels = Vec::new();
    // What is waited for is what is still to run: a finished or unknown id holds nothing up.
    while !remaining.is_empty() {
        let waits = |node: &Value| {
            let deps = node_deps(node);
            remaining.iter().any(|other| deps.contains(&other["id"]))
        };
        let mut ready: Vec<&Value> = remaining.iter().copied().filter(|n| !waits(n)).collect();
        if ready.is_empty() {
            ready.push(remaining[0]);
        }
        remaining.retain(|node| ready.iter().all(|done| done["id"] != node["id"]));
        levels.push(ready.into_iter().cloned().collect());
    }
    levels
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn the_prompt_is_the_one_the_python_builds() {
        let digest = Sha256::digest(prompt("V", "R", "A", 8));
        let digest: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            digest,
            "401d465259aa6c6895464f125670eaad3fad358e1ffd6cef165b4d1c657362c3"
        );
    }

    #[test]
    fn levels_follow_the_dependencies_and_break_cycles() {
        for (nodes, levels) in [
            (
                json!([{"id": "n1"}, {"id": "n4", "deps": ["n2", "n3"]}, {"id": "n2", "deps": ["n1"]},
                    {"id": "n3", "deps": ["n1"]}]),
                json!([["n1"], ["n2", "n3"], ["n4"]]),
            ),
            (
                json!([{"id": "n1", "deps": ["n2"]}, {"id": "n2", "deps": ["n1"]}]),
                json!([["n1"], ["n2"]]),
            ),
            (
                json!([{"id": 1, "deps": ["ghost"]}, {"id": 2, "deps": [1]}, {"x": 1}, 7]),
                json!([[1], [2]]),
            ),
            (
                json!([{"id": "a"}, {"id": "b", "deps": "a"}]),
                json!([["a"], ["b"]]),
            ),
            // A text is its characters, so "n1" waits for nothing here and "ab" for both.
            (
                json!([{"id": "n1"}, {"id": "n2", "deps": "n1"}]),
                json!([["n1", "n2"]]),
            ),
            (
                json!([{"id": "c", "deps": "ab"}, {"id": "a"}, {"id": "b", "deps": {"a": 1}}]),
                json!([["a"], ["b"], ["c"]]),
            ),
            (
                json!([{"id": "a"}, {"id": "a", "deps": ["b"]}, {"id": "b"}]),
                json!([["a", "b"]]),
            ),
            (json!([{"id": "s", "deps": ["s"]}]), json!([["s"]])),
        ] {
            let got: Vec<Vec<Value>> = dag_levels(nodes.as_array().unwrap())
                .into_iter()
                .map(|level| level.iter().map(|node| node["id"].clone()).collect())
                .collect();
            assert_eq!(json!(got), levels, "{nodes}");
        }
    }

    #[test]
    fn a_plan_with_a_node_that_cannot_run_is_refused() {
        let agents = Registry::from_iter([("helper".to_owned(), json!({}))]);
        let check = |nodes: Value| {
            let mut dag = json!({"nodes": nodes});
            let fine = check_nodes(&mut dag, 3, &agents, |tool, args| {
                args["seen"] = json!(true);
                tool != "bogus"
            });
            fine.then(|| dag["nodes"].clone())
        };
        let tool = json!({"id": "n1", "tool": "find", "args": {"q": "x"}});
        let checked = json!({"id": "n1", "tool": "find", "args": {"q": "x", "seen": true}});
        let agent = json!({"id": "n2", "agent": "helper", "prompt": "pick"});
        assert_eq!(check(json!([tool, agent])), Some(json!([checked, agent])));
        let bare = json!({"id": 1, "tool": "find"});
        assert_eq!(
            check(json!([bare, bare, bare, {"bad": 1}])),
            Some(json!([bare, bare, bare]))
        );
        for bad in [
            json!({"id": "x", "agent": "ghost", "prompt": "p"}),
            json!({"id": "x", "agent": "helper", "prompt": " "}),
            json!({"id": "x", "tool": "bogus"}),
            json!({"id": "x"}),
            json!({"tool": "find"}),
            json!("x"),
        ] {
            assert_eq!(check(json!([tool, bad])), None, "{bad}");
        }
        assert_eq!(check(json!([tool])), None);
        assert_eq!(check(json!({"n1": 1, "n2": 2})), None);
    }

    #[test]
    fn a_code_fence_is_removed() {
        for text in ["{}", "```json\n{}\n```\n", "```\n{}```", " ```json{} "] {
            assert_eq!(without_fence(text), "{}", "{text}");
        }
    }

    #[test]
    fn a_stored_plan_is_replayed_only_when_it_matches() {
        let stored = [
            json!({"intent": "open the big report file", "dag": {"nodes": [{"id": 1}, {"id": 2}]}}),
        ];
        assert_eq!(
            replayed("open report file", &stored, 0.7),
            Some(json!({"nodes": [{"id": 1}, {"id": 2}], "replayed": true, "replay_score": 0.75}))
        );
        assert_eq!(replayed("open report file", &stored, 0.8), None);
    }

    #[test]
    fn settings_come_from_the_configuration_with_the_python_defaults() {
        let app = App::for_test("", &[]);
        assert_eq!(short_prompt_limits(&app), (60, 10));
        assert_eq!(replay_settings(&app), (false, 0.85, 50));
        let app = App::for_test(
            "[planner]\nshort_prompt_chars = 4\nshort_prompt_words = 1\n\
             [run_template]\nreplay_threshold = \"x\"\nreplay_candidates = 0",
            &[("MIOS_RUN_TEMPLATE_REPLAY", "On")],
        );
        assert_eq!(short_prompt_limits(&app), (4, 1));
        assert_eq!(replay_settings(&app), (true, 0.85, 1));
    }

    #[tokio::test]
    async fn a_request_is_planned_by_the_model_and_a_short_one_is_not() {
        use axum::{extract::State, routing::post, Router};
        use std::sync::Mutex;
        type Asked = Arc<Mutex<Vec<Value>>>;
        let asked = Asked::default();
        let router = Router::new()
            .route(
                "/v1/chat/completions",
                post(|State(asked): State<Asked>, body: String| async move {
                    let request: Value = serde_json::from_str(&body).unwrap();
                    let said = request["messages"][1]["content"].as_str().unwrap();
                    let content = if said.contains("garbled") {
                        "no plan here"
                    } else {
                        "```json\n{\"summary\": \"find then pick\", \"nodes\": [\
                         {\"id\": \"n1\", \"tool\": \"open_url\", \"args\": {\"url\": \"about:blank\"}, \"deps\": []},\
                         {\"id\": \"n2\", \"agent\": \"helper\", \"prompt\": \"pick\", \"deps\": [\"n1\"]},]}\n```"
                    };
                    let reply = json!({"choices": [{"message": {"content": content}}]});
                    asked.lock().unwrap().push(request);
                    reply.to_string()
                }),
            )
            .with_state(asked.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        let app = App::for_test(
            "[agents.helper]\nendpoint = \"http://127.0.0.1:1/v1\"\n\
             [verbs.open_url]\nsection = \"Web\"\ndesc = \"Open a page\"\ncmd = \"mios-open {url}\"\n\
             permission = \"write\"\n[verbs.zz_unrelated]\nsection = \"Web\"\ndesc = \"Other\"\npermission = \"read\"\n",
            &[
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", &at),
                ("MIOS_AGENT_PIPE_PLANNER_MODEL", "planner"),
            ],
        );
        assert!(app.preset(RoutingDomains {
            domains: json!({"apps": {"desc": "Apps", "verbs": ["open_url"]}}),
            enabled: true,
        }));
        let request =
            "please find my report file and then open it in the editor after locating the newest";
        let dag = decompose_intent(&app, request).await.unwrap();
        assert_eq!(dag["intent"], request);
        assert_eq!(dag["nodes"][1]["agent"], "helper");
        let sent = asked.lock().unwrap().pop().unwrap();
        assert_eq!(
            (&sent["model"], &sent["max_tokens"]),
            (&json!("planner"), &json!(1536))
        );
        assert_eq!(sent["messages"][0]["content"], planner_system(&app));

        assert_eq!(decompose_intent(&app, "open steam").await, None);
        assert!(asked.lock().unwrap().is_empty());
        crate::ctx::scope(async {
            crate::ctx::set(crate::server::enrich::RoutedDomain(Some("apps".into())));
            assert!(decompose_intent(&app, "open steam").await.is_some());
        })
        .await;
        let sent = asked.lock().unwrap().pop().unwrap();
        let system = sent["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Open a page") && !system.contains("zz_unrelated"));

        let garbled = format!("garbled {request}");
        assert_eq!(decompose_intent(&app, &garbled).await, None);
        assert_eq!(asked.lock().unwrap().len(), 1);
    }
}
