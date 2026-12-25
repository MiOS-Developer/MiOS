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
    py::loads_bytes(&reply.bytes().await.ok()?)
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
    use crate::{ctx, routing::replay::intent_key, server::enrich::RoutedDomain};
    use axum::{extract::State, routing::post, Router};
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;

    /// A request whose plan is stored.
    const STORED: &str =
        "search the web for the latest linux kernel CVEs and summarise the top three";
    const PARTLY: &str = "search the web for linux kernel CVEs";

    fn stored_plan() -> Value {
        json!({"intent": STORED, "intent_key": intent_key(STORED),
               "dag": {"nodes": [{"id": 1, "tool": "web_search"}, {"id": 2, "tool": "web_search"}]}})
    }

    #[test]
    fn plans_are_asked_for_ordered_checked_and_replayed() {
        let digest = Sha256::digest(prompt("V", "R", "A", 8));
        let digest: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            digest, "401d465259aa6c6895464f125670eaad3fad358e1ffd6cef165b4d1c657362c3",
            "the prompt is the one the Python builds"
        );
        for text in ["{}", "```json\n{}\n```\n", "```\n{}```", " ```json{} "] {
            assert_eq!(without_fence(text), "{}", "{text}");
        }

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
            (
                json!([{"id": "n3", "deps": ["n2"]}, {"id": "n1", "deps": []}, {"id": "n2", "deps": ["n1"]}]),
                json!([["n1"], ["n2"], ["n3"]]),
            ),
            (
                json!([{"id": "a", "deps": []}, {"id": "b", "deps": []}, {"id": "c", "deps": ["a"]}]),
                json!([["a", "b"], ["c"]]),
            ),
            (
                json!([{"id": "X"}, {"id": "Y"}, {"id": "Z", "deps": ["X", "Y"]}]),
                json!([["X", "Y"], ["Z"]]),
            ),
            (json!([{"id": "n1", "deps": ["ghost"]}]), json!([["n1"]])),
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
        let found = check(json!([tool, agent]));
        assert_eq!(found, Some(json!([checked, agent])), "a tool, an agent");
        let bare = json!({"id": 1, "tool": "find"});
        assert_eq!(
            check(json!([bare, bare, bare, {"bad": 1}])),
            Some(json!([bare, bare, bare])),
            "only the first three count"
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
        assert_eq!(check(json!([tool])), None, "one node");
        assert_eq!(check(json!({"n1": 1, "n2": 2})), None, "no list");

        let template =
            |intent: &str| json!({"intent": intent, "dag": {"nodes": [{"id": 1}, {"id": 2}]}});
        let (report, whole) = (template("open the big report file"), stored_plan());
        for (text, stored, threshold, score) in [
            ("open report file", &report, 0.7, Some(0.75)),
            ("open report file", &report, 0.8, None),
            // Neither order, case, marks nor small words make another request of it.
            (
                "summarise the top three latest linux kernel CVEs and search the web",
                &whole,
                0.85,
                Some(1.0),
            ),
            (
                "SEARCH the WEB for the LATEST, linux kernel CVEs -- and summarise the top three!",
                &whole,
                0.85,
                Some(1.0),
            ),
            (
                "beta alpha beta",
                &template("alpha the beta"),
                1.0,
                Some(1.0),
            ),
            // Shared words over all words, not over those of the shorter text.
            ("alpha beta", &template("beta gamma"), 0.3, Some(0.3333)),
            ("alpha beta", &template("beta gamma"), 0.34, None),
            ("alpha", &template("beta"), 0.0, None),
            ("alpha", &template(""), 0.0, None),
            ("", &template(""), 0.0, None),
            ("what is the weather in Paris tomorrow", &whole, 0.85, None),
        ] {
            let expected = score.map(|score| {
                let mut dag = stored["dag"].clone();
                dag["replayed"] = json!(true);
                dag["replay_score"] = json!(score);
                dag
            });
            let got = replayed(text, std::slice::from_ref(stored), threshold);
            assert_eq!(got, expected, "{text:?} at {threshold}");
        }
        assert_eq!(intent_key(""), "");
        // How close a miss was is told too.
        let whole = [whole];
        for (text, expected) in [
            ("what is the price of a bicycle in Amsterdam", 0.0),
            (PARTLY, 5.0 / 9.0),
        ] {
            let (found, score, _) = match_template(text, &whole, 0.85);
            assert_eq!((found, score), (None, expected), "{text}");
        }

        let app = App::for_test("", &[]);
        assert_eq!(short_prompt_limits(&app), (60, 10), "defaults");
        assert_eq!(replay_settings(&app), (false, 0.85, 50), "defaults");
        let app = App::for_test(
            "[planner]\nshort_prompt_chars = 4\nshort_prompt_words = 1\n\
             [run_template]\nreplay_threshold = \"x\"\nreplay_candidates = 0",
            &[("MIOS_RUN_TEMPLATE_REPLAY", "On")],
        );
        assert_eq!(short_prompt_limits(&app), (4, 1), "configured");
        assert_eq!(replay_settings(&app), (true, 0.85, 1), "configured");
    }

    /// A planner model that always gives the same answer, and a store with one plan.
    #[derive(Default)]
    struct Host {
        says: Mutex<String>,
        asked: Mutex<Vec<Value>>,
    }

    async fn serve() -> (Arc<Host>, String) {
        let host = Arc::new(Host::default());
        let model = |State(host): State<Arc<Host>>, body: String| async move {
            let content = host.says.lock().unwrap().clone();
            let request = serde_json::from_str(&body).unwrap();
            host.asked.lock().unwrap().push(request);
            json!({"choices": [{"message": {"content": content}}]}).to_string()
        };
        let store = || async { json!([{ "result": [stored_plan()] }]).to_string() };
        let router = Router::new()
            .route("/v1/chat/completions", post(model))
            .route("/sql", post(store))
            .with_state(host.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (host, at)
    }

    const TOML: &str = r#"
        [agents.helper]
        endpoint = "http://127.0.0.1:1/v1"
        [verbs]
        write_a = {section = "Web", desc = "Open a page", cmd = "mios-open {url}", permission = "write"}
        probe_a = {section = "Web", desc = "Look", cmd = "mios-look", permission = "read"}
        read_b = {section = "Web", desc = "Read", cmd = "mios-read", permission = "read"}
        write_c = {section = "Web", desc = "Store", cmd = "mios-store", permission = "write"}
    "#;

    fn app(toml: &str, at: &str, replay: &str) -> Arc<App> {
        let app = App::for_test(
            &format!("{TOML}{toml}"),
            &[
                ("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", &format!("{at}/v1")),
                ("MIOS_AGENT_PIPE_PLANNER_MODEL", "planner"),
                ("MIOS_DB_URL", at),
                ("MIOS_PGVECTOR_ENABLE", "false"),
                ("MIOS_RUN_TEMPLATE_REPLAY", replay),
            ],
        );
        assert!(app.preset(RoutingDomains {
            domains: json!({
                "a": {"desc": "A", "verbs": ["write_a", "probe_a"]},
                "b": {"desc": "B", "verbs": ["read_b"]},
                "c": {"desc": "C", "verbs": ["write_c"]},
                "none": {"desc": "None", "verbs": []},
            }),
            enabled: true,
        }));
        app
    }

    #[tokio::test]
    async fn a_request_is_planned_by_the_model_unless_it_is_short_or_its_plan_is_stored() {
        let (host, at) = serve().await;
        let long = "please find my report file and then open it in the editor after locating the \
                    most recent revision on disk";
        let price = "what is the current price of a second-hand bicycle in Amsterdam right now";
        let rephrased =
            "SEARCH the WEB for the LATEST, linux kernel CVEs -- summarise the top three!";
        let good = "```json\n{\"action\": \"decompose\", \"summary\": \"find then pick\", \"nodes\": [\
                    {\"id\": \"n1\", \"tool\": \"write_a\", \"args\": {\"url\": \"about:blank\"}, \"deps\": []},\
                    {\"id\": \"n2\", \"agent\": \"helper\", \"prompt\": \"pick\", \"deps\": [\"n1\"]},]}\n```";
        let first = json!({"id": "n1", "tool": "probe_a", "args": {}, "deps": []});
        let plan = |nodes: &[Value]| {
            json!({"action": "decompose", "summary": "", "nodes": nodes}).to_string()
        };
        let ghost = json!({"id": "n2", "agent": "ghost_agent", "prompt": "x", "deps": ["n1"]});
        let bogus = json!({"id": "n2", "tool": "bogus_verb", "args": {}, "deps": ["n1"]});
        let many: Vec<Value> = (0..11)
            .map(|id| json!({"id": format!("m{id}"), "tool": "probe_a", "args": {}, "deps": []}))
            .collect();
        let (ghost, bogus) = (plan(&[first.clone(), ghost]), plan(&[first.clone(), bogus]));
        let (single, many) = (plan(&[first]), plan(&many));
        let chars = "[planner]\nshort_prompt_chars = 4\n";
        let words = "[planner]\nshort_prompt_words = 1\n";
        let any = "[planner]\nshort_prompt_chars = 0\nshort_prompt_words = 0\n";
        let planned = Some(json!(["n1", "n2"]));
        let capped = Some(json!(["m0", "m1", "m2", "m3", "m4", "m5", "m6", "m7"]));
        let kept = Some(json!([1, 2]));
        for (label, toml, replay, domain, request, says, ids, calls) in [
            ("a plan in a fence", "", "", None, long, good, &planned, 1),
            ("no plan", "", "", None, long, "no plan here", &None, 1),
            ("an unknown agent", "", "", None, long, &ghost, &None, 1),
            ("an unknown verb", "", "", None, long, &bogus, &None, 1),
            ("one node", "", "", None, long, &single, &None, 1),
            ("too many nodes", "", "", None, long, &many, &capped, 1),
            ("short", "", "", None, "open steam", good, &None, 0),
            (
                "short, to act",
                "",
                "",
                Some("a"),
                "open steam",
                good,
                &planned,
                1,
            ),
            (
                "short, to read",
                "",
                "",
                Some("b"),
                "open steam",
                good,
                &None,
                0,
            ),
            (
                "more characters than the limit",
                chars,
                "",
                None,
                "open steam",
                good,
                &planned,
                1,
            ),
            (
                "more words than the limit",
                words,
                "",
                None,
                "open steam",
                good,
                &planned,
                1,
            ),
            (
                "its plan is stored",
                any,
                "true",
                None,
                STORED,
                good,
                &kept,
                0,
            ),
            (
                "the same in other words",
                any,
                "true",
                None,
                rephrased,
                good,
                &kept,
                0,
            ),
            (
                "another request",
                any,
                "true",
                None,
                price,
                good,
                &planned,
                1,
            ),
            (
                "only partly the same",
                any,
                "true",
                None,
                PARTLY,
                good,
                &planned,
                1,
            ),
            (
                "replay switched off",
                any,
                "false",
                None,
                STORED,
                good,
                &planned,
                1,
            ),
            (
                "replay not asked for",
                any,
                "",
                None,
                STORED,
                good,
                &planned,
                1,
            ),
        ] {
            let app = app(toml, &at, replay);
            *host.says.lock().unwrap() = says.to_owned();
            let dag = ctx::scope(async {
                ctx::set(RoutedDomain(domain.map(str::to_owned)));
                decompose_intent(&app, request).await
            })
            .await;
            let asked = std::mem::take(&mut *host.asked.lock().unwrap());
            assert_eq!(asked.len(), calls, "{label}");
            let got = dag.as_ref().map(|dag| {
                let nodes = dag["nodes"].as_array().unwrap().iter();
                json!(nodes.map(|node| node["id"].clone()).collect::<Vec<_>>())
            });
            assert_eq!(got, *ids, "{label}");
            let Some(dag) = dag else { continue };
            if calls == 0 {
                assert_eq!(dag["replayed"], true, "{label}");
                continue;
            }
            assert_eq!(dag.get("replayed"), None, "{label}");
            // Without the request in it, a stored plan could never be found again.
            assert_eq!(dag["intent"], request, "{label}");
            assert_ne!(intent_key(request), "", "{label}");
            assert_eq!(dag["action"], "decompose", "{label}");
            if says == good {
                assert_eq!(dag["nodes"][1]["agent"], "helper", "{label}");
            }
            let sent = &asked[0];
            assert_eq!(
                (&sent["model"], &sent["max_tokens"]),
                (&json!("planner"), &json!(1536)),
                "{label}"
            );
            let system = planner_system_for(&app, domain);
            let messages = json!([{"role": "system", "content": system}, {"role": "user", "content": request}]);
            assert_eq!(sent["messages"], messages, "{label}");
        }

        // An action crosses domains, so it gets the verbs of all that write.
        let app = app("", &at, "");
        let every = ["write_a", "probe_a", "read_b", "write_c"];
        for (domain, verbs) in [
            (Some("a"), &["write_a", "probe_a", "write_c"][..]),
            (Some("b"), &["read_b"]),
            (Some("none"), &every),
            (Some("ghost_domain"), &every),
            (None, &every),
        ] {
            let system = planner_system_for(&app, domain);
            let told = every.map(|verb| system.contains(&format!("  {verb}(")));
            assert_eq!(told, every.map(|verb| verbs.contains(&verb)), "{domain:?}");
            let whole = system == planner_system(&app);
            assert_eq!(whole, verbs.len() == every.len(), "{domain:?}");
            let described = system.contains("Open a page");
            assert_eq!(described, verbs.contains(&"write_a"), "{domain:?}");
        }
    }
}
