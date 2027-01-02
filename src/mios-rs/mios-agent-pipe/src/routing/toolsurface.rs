// AI-hint: Builds the list of tools offered to worker agents and picks the ones that fit a request.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolsurface.py, src/mios-rs/mios-agent-pipe/src/routing/verbcatalog.rs
use super::{
    routing::RoutingDomains, skills, toolcatalogue, toolsearch, verbcatalog,
    verbcatalog::VerbCatalog,
};
use crate::{
    app::{App, Part},
    kernel::config::{self, Config},
    memory::{pg, worker_tools},
    py,
    server::{enrich, settings::Settings},
    transport::{mcp_gateway, mcp_schema},
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

/// How many tools `tool_pref_block` names.
const PREFERRED_TOOLS: usize = 6;

type Tools = Option<Arc<Vec<Value>>>;

/// The tool lists built so far; None until the first request needs them.
#[derive(Default)]
pub struct WorkerTools {
    full: Mutex<Tools>,
    core: Mutex<Tools>,
}

impl WorkerTools {
    fn full(&self) -> Tools {
        let full = self.full.lock().unwrap_or_else(PoisonError::into_inner);
        full.clone()
    }
}

impl Part for WorkerTools {
    fn build(_app: &App) -> Self {
        WorkerTools::default()
    }
}

/// Whether external tools are offered too.
fn offers_mcp_tools(app: &App) -> bool {
    let dispatch = &app.part::<Config>().dispatch;
    let text = config::env_set(app, "MIOS_WORKER_MCP_TOOLS")
        .or_else(|| dispatch.get("worker_mcp_tools").map(py::str))
        .unwrap_or_default();
    !matches!(text.to_lowercase().as_str(), "false" | "0" | "no")
}

/// `_invalidate_worker_cache`: the next request builds the full list again.
pub fn invalidate_worker_cache(app: &Arc<App>) {
    let tools = app.part::<WorkerTools>();
    *tools.full.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// `_worker_tools_core_cache()`: the core tools, None before the full list was first built.
pub fn worker_tools_core_cache(app: &Arc<App>) -> Option<Arc<Vec<Value>>> {
    let tools = app.part::<WorkerTools>();
    let core = tools.core.lock().unwrap_or_else(PoisonError::into_inner);
    core.clone()
}

fn name(tool: &Value) -> String {
    py::str_or_empty(&tool["function"]["name"])
}

/// The catalog's verbs and recipes. A hidden verb is offered only when the tool catalogue names it.
fn verbs_and_recipes(app: &Arc<App>, read_only: bool) -> Vec<Value> {
    let allowed = |row: &Value| {
        !read_only || py::str_or_empty(&row["permission"]).eq_ignore_ascii_case("read")
    };
    let verbs = &app.part::<VerbCatalog>().verbs;
    let listed: HashSet<String> = toolcatalogue::catalogue_verbs(app, None, Some(verbs))
        .into_iter()
        .collect();
    let mut tools: Vec<Value> = verbs
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(verb, row)| {
            (!py::truthy(&row["hidden"]) || listed.contains(*verb)) && allowed(row)
        })
        .map(|(verb, row)| verbcatalog::verb_to_openai_tool(verb, row))
        .collect();
    if !app.part::<Settings>().code_mode_enable {
        let recipes = &app.part::<verbcatalog::RecipeCatalog>().recipes;
        let recipes = recipes.as_object().into_iter().flatten();
        tools.extend(
            recipes
                .filter(|(_, row)| allowed(row))
                .map(|(recipe, row)| verbcatalog::recipe_to_openai_tool(recipe, row)),
        );
    }
    tools
}

/// Everything a worker can use: the core tools, then the others, each by priority and name.
async fn build(app: &Arc<App>) -> Arc<Vec<Value>> {
    let read_only = app.part::<Settings>().worker_tools_scope == "read";
    let mut tools = verbs_and_recipes(app, read_only);
    if !read_only {
        let promoted = skills::skill_list(app, "promoted", None, 200).await;
        tools.extend(promoted.iter().map(skills::skill_to_openai_tool));
    }
    if offers_mcp_tools(app) {
        let external = mcp_gateway::current_mcp_inventory_items(app);
        tools.extend(
            external
                .iter()
                .map(|(key, info)| mcp_schema::mcp_tool_to_openai_tool(key, info)),
        );
    }
    tools.sort_by_cached_key(|tool| {
        let tail = !worker_tools::is_core_tool(app, tool);
        (tail, worker_tools::tool_priority(app, tool), name(tool))
    });
    let core = tools.partition_point(|tool| worker_tools::is_core_tool(app, tool));
    crate::info!(
        "stable tool core block: {core} core + {} tail",
        tools.len() - core
    );
    let part = app.part::<WorkerTools>();
    let core = Arc::new(tools[..core].to_vec());
    let full = Arc::new(tools);
    *part.core.lock().unwrap_or_else(PoisonError::into_inner) = Some(core);
    *part.full.lock().unwrap_or_else(PoisonError::into_inner) = Some(full.clone());
    full
}

/// Whether a tool may be used in a domain with these verbs. A tool that is not a verb always may.
fn in_domain(app: &Arc<App>, verbs: &Value, allowed: &HashSet<&str>, tool: &Value) -> bool {
    let verb = match py::str_or_empty(&tool["x-mios-verb"]) {
        verb if verb.is_empty() => name(tool),
        verb => verb,
    };
    let verb = verbcatalog::resolve_verb_key(app, &verb);
    verbs.get(&verb).is_none() || allowed.contains(verb.as_str())
}

/// Verbs, recipes, promoted skills and MCP tools, limited to the routed domain.
/// A `cap` above 0 keeps that many, chosen by `intent`.
pub fn worker_tools_surface_async<'a>(
    app: &'a Arc<App>,
    cap: i64,
    intent: &'a str,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        let full = match app.part::<WorkerTools>().full() {
            Some(full) => full,
            None => build(app).await,
        };
        let mut surface = full.to_vec();
        if let Some(domain) = enrich::routed_domain() {
            let domains = app.part::<RoutingDomains>();
            let allowed = domains.domains[&domain]["verbs"].as_array();
            let allowed: HashSet<&str> = allowed
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if !allowed.is_empty() {
                let catalog = app.part::<VerbCatalog>();
                surface.retain(|tool| in_domain(app, &catalog.verbs, &allowed, tool));
            }
        }
        select_child_tools(app, &surface, intent, cap).await
    })
}

/// The core tools to offer first, the tools the rest may come from, and how many of those there is room for.
/// `full` is the length of the unfiltered surface, when that is known.
fn split_prefix(
    core: &[Value],
    surface: &[Value],
    full: Option<usize>,
    cap: usize,
    most: usize,
) -> (Vec<Value>, Vec<Value>, usize) {
    let of_domain = full.is_some_and(|full| surface.len() < full);
    let mut core = core.to_vec();
    if of_domain {
        let names: HashSet<String> = surface.iter().map(name).collect();
        core.retain(|tool| names.contains(&name(tool)));
    }
    if cap <= core.len() {
        core.truncate(cap);
        return (core, Vec::new(), 0);
    }
    let names: HashSet<String> = core.iter().map(name).collect();
    let rest = surface.iter().filter(|tool| !names.contains(&name(tool)));
    let room = cap - core.len();
    let room = if of_domain { room } else { room.min(most) };
    (core, rest.cloned().collect(), room)
}

/// At most `cap` tools of `surface` that fit the text; all of them when `cap` is 0 or less.
pub fn select_child_tools<'a>(
    app: &'a Arc<App>,
    surface: &'a [Value],
    intent_text: &'a str,
    cap: i64,
) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move {
        let Some(cap) = usize::try_from(cap).ok().filter(|cap| *cap > 0) else {
            return surface.to_vec();
        };
        let settings = app.part::<Settings>();
        let ranked = settings.child_tool_select && !intent_text.trim().is_empty();
        let core = worker_tools_core_cache(app).filter(|_| settings.stable_prefix);
        if let Some(core) = core {
            let full = app.part::<WorkerTools>().full().map(|full| full.len());
            let tail = usize::try_from(settings.stable_prefix_tail).unwrap_or(0);
            let (mut chosen, rest, room) = split_prefix(&core, surface, full, cap, tail);
            if room > 0 && ranked {
                match embed(app, intent_text, "select_child_tools").await {
                    Some(intent) => {
                        chosen.extend(best(app, &intent, &rest, intent_text, room).await)
                    }
                    None => chosen.extend(rest.into_iter().take(room)),
                }
            }
            return chosen;
        }
        let first = || surface.iter().take(cap).cloned().collect();
        if !ranked {
            return first();
        }
        let Some(intent) = embed(app, intent_text, "select_child_tools").await else {
            return first();
        };
        let floor = usize::try_from(settings.child_tool_floor).unwrap_or(0);
        let (mut chosen, mut names) = (Vec::new(), HashSet::new());
        for tool in surface {
            if chosen.len() >= floor.min(cap) {
                break;
            }
            if worker_tools::tool_priority(app, tool) <= 1 && names.insert(name(tool)) {
                chosen.push(tool.clone());
            }
        }
        let rest = surface.iter().filter(|tool| !names.contains(&name(tool)));
        let rest: Vec<Value> = rest.cloned().collect();
        let room = cap - chosen.len();
        chosen.extend(best(app, &intent, &rest, intent_text, room).await);
        chosen
    })
}

/// The embedding of a request. The tools get theirs from the warm-up or a tool search: a turn never waits for that.
async fn embed(app: &Arc<App>, text: &str, caller: &str) -> Option<Vec<f64>> {
    enrich::embed_one(app, text, Some(enrich::SEARCH_QUERY), caller, false).await
}

/// The `n` of these tools that fit the request best: by the database's vectors, else the ones held here, else by
/// priority.
async fn best(app: &Arc<App>, intent: &[f64], tools: &[Value], text: &str, n: usize) -> Vec<Value> {
    if n == 0 {
        return Vec::new();
    }
    let key = |tool: &Value| {
        let name = name(tool);
        let base = name
            .split_once("__")
            .map_or(name.as_str(), |(_, base)| base);
        verbcatalog::resolve_verb_key(app, base)
    };
    let stored = stored_scores(app, intent).await;
    let mut scored: Vec<worker_tools::ScoredTool> = tools
        .iter()
        .map(|tool| {
            let key = key(tool);
            let vector = toolsearch::tool_embedding(app, &key).filter(|vector| !vector.is_empty());
            let score = match (stored.get(&key), &vector) {
                (Some(score), _) => *score,
                (None, Some(vector)) => toolsearch::cosine(intent, vector),
                (None, None) => worker_tools::priority_fallback_score(app, tool),
            };
            (score, tool.clone(), vector)
        })
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    worker_tools::ensure_verb_lexicon(app).await;
    worker_tools::fuse_then_diversify(app, &scored, &worker_tools::tok(text), n, key)
}

/// Similarity of the database's visible verbs to a request, by verb; empty when the database cannot tell.
async fn stored_scores(app: &Arc<App>, intent: &[f64]) -> HashMap<String, f64> {
    let sql = "SELECT name, 1 - (emb <=> %(qvec)s::text::vector) AS score FROM verb \
               WHERE hidden = false AND emb IS NOT NULL";
    let vector: Vec<String> = intent.iter().map(f64::to_string).collect();
    let params = json!({ "qvec": format!("[{}]", vector.join(",")) });
    let rows = pg::execute(app, sql, &params).await.unwrap_or_default();
    rows.iter()
        .filter_map(|row| Some((row["name"].as_str()?.to_owned(), row["score"].as_f64()?)))
        .collect()
}

/// One sentence naming the likely tools for a request, or empty.
pub fn tool_pref_block<'a>(app: &'a Arc<App>, intent_text: &'a str) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let settings = app.part::<Settings>();
        if !settings.stable_prefix || !settings.child_tool_select || intent_text.trim().is_empty() {
            return String::new();
        }
        let Some(intent) = embed(app, intent_text, "tool_pref_block").await else {
            return String::new();
        };
        let embeddings = toolsearch::verb_embeddings(app);
        let mut scored: Vec<(f64, &str)> = embeddings
            .iter()
            .filter(|(_, vector)| !vector.is_empty())
            .map(|(verb, vector)| (toolsearch::cosine(&intent, vector), verb.as_str()))
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
        let likely = scored.iter().take(PREFERRED_TOOLS);
        let names: Vec<&str> = likely
            .filter(|(score, _)| *score > 0.0)
            .map(|(_, verb)| *verb)
            .collect();
        if names.is_empty() {
            return String::new();
        }
        format!(
            "Likely-relevant tools for this request (a hint from semantic match -- \
             use the best fit, or any other tool, or none): {}.",
            names.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(names: &[&str]) -> Vec<Value> {
        let tool = |name: &&str| json!({"type": "function", "function": {"name": name}});
        names.iter().map(tool).collect()
    }

    fn split(surface: &[&str], full: usize, cap: usize) -> (Vec<String>, Vec<String>, usize) {
        let core = tools(&["apps", "recipe"]);
        let (core, rest, room) = split_prefix(&core, &tools(surface), Some(full), cap, 1);
        let names = |tools: Vec<Value>| tools.iter().map(name).collect();
        (names(core), names(rest), room)
    }

    #[test]
    fn core_tools_come_first_and_external_ones_can_be_switched_off() {
        let all = ["apps", "recipe", "launch", "read"];
        let own = |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
        let core = own(&["apps", "recipe"]);
        assert_eq!(
            split(&all, 4, 9),
            (core.clone(), own(&["launch", "read"]), 1)
        );
        assert_eq!(split(&all, 4, 2), (core, vec![], 0));
        assert_eq!(split(&all, 4, 1), (own(&["apps"]), vec![], 0));
        // A domain's own tools may use all the room, and core tools outside it are left out.
        assert_eq!(
            split(&["apps", "launch"], 4, 5),
            (own(&["apps"]), own(&["launch"]), 4)
        );
        let set = "MIOS_WORKER_MCP_TOOLS";
        let off = "[dispatch]\nworker_mcp_tools = false";
        for (toml, env, offered) in [
            ("", vec![], true),
            (off, vec![], false),
            (off, vec![(set, "on")], true),
            ("", vec![(set, "No")], false),
        ] {
            let offers = offers_mcp_tools(&App::for_test(toml, &env));
            assert_eq!(offers, offered, "{toml:?} {env:?}");
        }
    }

    #[tokio::test]
    async fn an_unranked_list_is_cut_and_no_cap_keeps_it_whole() {
        let app = App::for_test("[dispatch]\nchild_tool_select = false", &[]);
        let surface = tools(&["a", "b", "c"]);
        for (cap, kept) in [(2, 2), (0, 3), (-1, 3), (9, 3)] {
            let chosen = select_child_tools(&app, &surface, "read a file", cap).await;
            assert_eq!(chosen, surface[..kept], "cap {cap}");
        }
        assert_eq!(tool_pref_block(&app, "read a file").await, "");
    }

    #[tokio::test]
    async fn a_worker_is_offered_the_verbs_its_scope_allows() {
        let toml = r#"
            [verbs]
            _defaults.section = "Test"
            read_file = {description = "Read a file", cmd = "x", permission = "read"}
            run_cmd = {description = "Run a command", cmd = "x", permission = "exec"}
            "#;
        for (scope, offered) in [
            ("all", &["read_file", "run_cmd"][..]),
            ("read", &["read_file"]),
        ] {
            let env = [
                ("MIOS_WORKER_TOOLS_SCOPE", scope),
                ("MIOS_PGVECTOR_ENABLE", "false"),
                ("MIOS_DB_URL", "http://127.0.0.1:1"),
            ];
            let app = App::for_test(toml, &env);
            let tools = worker_tools_surface_async(&app, 0, "").await;
            let names: Vec<_> = tools.iter().map(name).collect();
            assert_eq!(names, offered, "scope {scope}");
        }
    }
}
