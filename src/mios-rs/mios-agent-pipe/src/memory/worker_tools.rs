// AI-hint: Ranks the tools offered to a worker: priority classes, a BM25 index over the verb texts, and rank fusion with diversification.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/worker_tools.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use futures_util::future::BoxFuture;
use serde_json::{Map, Value};

use crate::{
    app::{App, Part},
    py,
    routing::{
        toolsearch::{cosine, verb_embed_fingerprint, verb_embed_text},
        verbcatalog::{resolve_verb_key, VerbCatalog},
    },
    server::settings::Settings,
};

/// The BM25 index over the verb texts.
struct VerbLexicon {
    /// Documents holding each term.
    tok2df: HashMap<String, usize>,
    /// Term counts of each verb.
    key2tf: HashMap<String, HashMap<String, usize>>,
    /// Terms in each verb's text.
    dl: HashMap<String, usize>,
    avgdl: f64,
    n: usize,
    /// Fingerprint of the catalog it was built from.
    fp: String,
}

impl VerbLexicon {
    /// Rare verbs stay out, so only their relevance and priority count.
    fn of(verbs: &Map<String, Value>, text: impl Fn(&str, &Value) -> String, fp: String) -> Self {
        let mut index = VerbLexicon {
            tok2df: HashMap::new(),
            key2tf: HashMap::new(),
            dl: HashMap::new(),
            avgdl: 1.0,
            n: 1,
            fp,
        };
        for (key, verb) in verbs.iter().filter(|(_, verb)| verb["tier"] != "rare") {
            let terms = tok(&text(key, verb));
            index.dl.insert(key.clone(), terms.len());
            let mut counts = HashMap::new();
            for term in terms {
                *counts.entry(term).or_insert(0) += 1;
            }
            for term in counts.keys() {
                *index.tok2df.entry(term.clone()).or_insert(0) += 1;
            }
            index.key2tf.insert(key.clone(), counts);
        }
        if !index.dl.is_empty() {
            index.n = index.dl.len();
            index.avgdl = index.dl.values().sum::<usize>() as f64 / index.n as f64;
        }
        index
    }

    /// Okapi BM25 of the terms against one verb; 0.0 for a verb that is not indexed.
    fn bm25(&self, settings: &Settings, terms: &[String], key: &str) -> f64 {
        let (Some(counts), Some(&dl)) = (self.key2tf.get(key), self.dl.get(key)) else {
            return 0.0;
        };
        let (n, k1, b) = (self.n as f64, settings.bm25_k1, settings.bm25_b);
        let mut seen = HashSet::new();
        terms
            .iter()
            .filter(|term| seen.insert(term.as_str()))
            .filter_map(|term| Some((*counts.get(term)? as f64, *self.tok2df.get(term)? as f64)))
            .map(|(f, df)| {
                let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                idf * (f * (k1 + 1.0)) / (f + k1 * (1.0 - b + b * dl as f64 / self.avgdl))
            })
            .sum()
    }
}

/// The index in use, None until `ensure_verb_lexicon` has run.
#[derive(Default)]
pub struct LexiconCache {
    lexicon: Mutex<Option<Arc<VerbLexicon>>>,
}

impl Part for LexiconCache {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// A tool with its relevance and, when it has one, its embedding.
pub type ScoredTool = (f64, Value, Option<Vec<f64>>);

fn name(tool: &Value) -> &str {
    tool["function"]["name"].as_str().unwrap_or("")
}

/// The catalog row of the verb a tool stands for, Null when there is none.
fn verb(app: &Arc<App>, name: &str) -> Value {
    let base = name.split_once("__").map_or(name, |(_, rest)| rest);
    let key = resolve_verb_key(app, base);
    app.part::<VerbCatalog>().verbs[key.as_str()].clone()
}

fn is_generated(name: &str) -> bool {
    name.starts_with("mios_recipe__") || name.starts_with("mios_skill__")
}

fn is_external(name: &str) -> bool {
    name.starts_with("mcp.") || name.starts_with("a2a")
}

fn verb_priority(verb: &Value, core_first: bool) -> usize {
    let lower = |key: &str| py::str(&verb[key]).to_lowercase();
    match lower("permission") == "read" {
        true if core_first && lower("tier") == "core" => 0,
        true => 1,
        false => 2,
    }
}

/// 0 core read, 1 read, 2 other verbs, 3 recipes and skills, 4 external tools.
pub fn tool_priority(app: &Arc<App>, tool: &Value) -> usize {
    match name(tool) {
        name if is_generated(name) => 3,
        name if is_external(name) => 4,
        name => verb_priority(
            &verb(app, name),
            app.part::<Settings>().tool_priority_core_first,
        ),
    }
}

/// The relevance of a tool that has no embedding, from its priority.
pub fn priority_fallback_score(app: &Arc<App>, tool: &Value) -> f64 {
    let settings = app.part::<Settings>();
    let scores = &settings.priority_fallback_scores;
    let rank = tool_priority(app, tool);
    scores.get(rank).or(scores.last()).copied().unwrap_or(0.0)
}

pub fn is_core_tool(app: &Arc<App>, tool: &Value) -> bool {
    let name = name(tool);
    !is_generated(name)
        && !is_external(name)
        && py::str(&verb(app, name)["tier"]).to_lowercase() == "core"
}

/// Lower-case ASCII alphanumeric terms.
pub fn tok(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|term| !term.is_empty())
        .map(str::to_string)
        .collect()
}

/// Build the BM25 index, or rebuild it when the verb catalog has changed.
pub fn ensure_verb_lexicon<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let fp = verb_embed_fingerprint(app);
        let cache = app.part::<LexiconCache>();
        // Held while building, so concurrent first turns build it once.
        let mut held = cache.lexicon.lock().unwrap_or_else(PoisonError::into_inner);
        if held.as_ref().is_some_and(|index| index.fp == fp) {
            return;
        }
        let catalog = app.part::<VerbCatalog>();
        let none = Map::new();
        let verbs = catalog.verbs.as_object().unwrap_or(&none);
        *held = Some(Arc::new(VerbLexicon::of(verbs, verb_embed_text, fp)));
    })
}

/// Indexes by score, highest first; equal scores by tool name, which keeps the order stable from turn to turn.
fn order(scores: &[f64], tools: &[ScoredTool]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..scores.len()).collect();
    // Adding 0.0 makes -0.0 equal to 0.0.
    order.sort_by(|&a, &b| {
        (scores[b] + 0.0)
            .total_cmp(&(scores[a] + 0.0))
            .then_with(|| name(&tools[a].1).cmp(name(&tools[b].1)))
    });
    order
}

/// The 1-based rank of each score.
fn rank_positions(scores: &[f64], tools: &[ScoredTool]) -> Vec<i64> {
    let mut ranks = vec![0; scores.len()];
    for (rank, at) in (1..).zip(order(scores, tools)) {
        ranks[at] = rank;
    }
    ranks
}

/// The best `n` of `scored` (sorted by relevance, best first); `keyfn` gives a tool's verb catalog key.
pub fn fuse_then_diversify(
    app: &Arc<App>,
    scored: &[ScoredTool],
    qterms: &[String],
    n: usize,
    keyfn: impl Fn(&Value) -> String,
) -> Vec<Value> {
    let settings = app.part::<Settings>();
    let plain = || scored.iter().take(n).map(|(_, tool, _)| tool.clone());
    if n == 0 || !settings.tool_rerank || scored.len() <= n {
        return plain().collect();
    }
    let window = settings
        .rerank_fanout
        .saturating_mul(i64::try_from(n).unwrap_or(i64::MAX))
        .max(settings.rerank_min_k);
    let window = &scored[..scored.len().min(usize::try_from(window).unwrap_or(0))];
    if window.len() > n && window[n - 1].0 - window[n].0 > settings.rerank_skip_margin {
        return plain().collect();
    }
    let lexicon = {
        let cache = app.part::<LexiconCache>();
        let held = cache.lexicon.lock().unwrap_or_else(PoisonError::into_inner);
        held.clone()
    };
    let relevance: Vec<f64> = window.iter().map(|(score, _, _)| *score).collect();
    let lexical: Vec<f64> = window
        .iter()
        .map(|(_, tool, _)| {
            lexicon
                .as_ref()
                .map_or(0.0, |index| index.bm25(&settings, qterms, &keyfn(tool)))
        })
        .collect();
    let fused: Vec<f64> = rank_positions(&relevance, window)
        .into_iter()
        .zip(rank_positions(&lexical, window))
        .map(|(by_meaning, by_words)| {
            1.0 / (settings.rerank_rrf_k + by_meaning) as f64
                + 1.0 / (settings.rerank_rrf_k + by_words) as f64
        })
        .collect();
    // Settings that divide by zero fall back to the plain order.
    if lexical.iter().chain(&fused).any(|score| !score.is_finite()) {
        return plain().collect();
    }

    let mut pool = order(&fused, window);
    let mut picked: Vec<Value> = Vec::with_capacity(n);
    // The highest similarity of each candidate to any tool already picked.
    let mut closest = vec![0.0f64; window.len()];
    while picked.len() < n {
        let gain = |at: usize| {
            settings.rerank_mmr_lambda * relevance[at]
                - (1.0 - settings.rerank_mmr_lambda) * closest[at]
        };
        let mut best: Option<usize> = None;
        for (slot, &at) in pool.iter().enumerate() {
            let wins = best.is_none_or(|held| {
                let held = pool[held];
                gain(at) > gain(held)
                    || gain(at) == gain(held)
                        && (relevance[at], name(&window[at].1))
                            > (relevance[held], name(&window[held].1))
            });
            if wins {
                best = Some(slot);
            }
        }
        let Some(slot) = best else { break };
        let (_, tool, vector) = &window[pool.remove(slot)];
        picked.push(tool.clone());
        let Some(vector) = vector.as_ref().filter(|v| !v.is_empty()) else {
            continue;
        };
        for &at in &pool {
            if let Some(other) = window[at].2.as_ref().filter(|v| !v.is_empty()) {
                closest[at] = closest[at].max(cosine(other, vector));
            }
        }
    }
    // A window smaller than `n` is topped up from the plain order.
    for tool in plain() {
        if picked.len() >= n {
            break;
        }
        if !picked.contains(&tool) {
            picked.push(tool);
        }
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> Value {
        json!({"type": "function", "function": {"name": name}})
    }

    fn index() -> VerbLexicon {
        let verbs = json!({
            "web_search": {"tier": "core", "text": "search the web internet query online lookup find"},
            "open_app": {"tier": "common", "text": "open launch application window program"},
            "read_file": {"tier": "common", "text": "read open file contents disk text"},
            "delete_thing": {"tier": "common", "text": "delete remove erase destroy purge"},
            "old_thing": {"tier": "rare", "text": "legacy deprecated unused obsolete"},
        });
        VerbLexicon::of(
            verbs.as_object().unwrap(),
            |_, verb| py::str(&verb["text"]),
            "fp".into(),
        )
    }

    fn picked(app: &Arc<App>, scored: &[ScoredTool], terms: &str, n: usize) -> Vec<String> {
        fuse_then_diversify(app, scored, &tok(terms), n, |t| name(t).to_string())
            .iter()
            .map(|t| name(t).to_string())
            .collect()
    }

    #[test]
    fn bm25_gives_the_scores_the_python_gives() {
        let (index, app) = (index(), App::for_test("", &[]));
        let near = |found: f64, expected: f64| assert!((found - expected).abs() < 1e-12, "{found}");
        let settings = app.part::<Settings>();
        near(
            index.bm25(
                &settings,
                &tok("search the web online search"),
                "web_search",
            ),
            4.237984271227296,
        );
        near(
            index.bm25(&settings, &tok("open a file"), "read_file"),
            1.8971199848858813,
        );
        assert_eq!(index.bm25(&settings, &tok("search"), "delete_thing"), 0.0);
        assert_eq!(index.bm25(&settings, &tok("legacy"), "old_thing"), 0.0);
        let app = App::for_test("[worker_tools]\nbm25_b = 0.5\n", &[("MIOS_BM25_B", "0")]);
        near(
            index.bm25(
                &app.part::<Settings>(),
                &tok("search the web online"),
                "web_search",
            ),
            4.8158912173037445,
        );
    }

    #[test]
    fn verbs_and_other_tools_have_their_class() {
        let class = |verb: Value| verb_priority(&verb, true);
        assert_eq!(class(json!({"tier": "core", "permission": "read"})), 0);
        assert_eq!(class(json!({"tier": "rare", "permission": "READ"})), 1);
        assert_eq!(class(json!({"tier": "core", "permission": "write"})), 2);
        assert_eq!(class(Value::Null), 2);
        let core = json!({"tier": "core", "permission": "read"});
        assert_eq!(verb_priority(&core, false), 1);

        let app = App::for_test("", &[]);
        assert_eq!(tool_priority(&app, &tool("mios_recipe__reboot")), 3);
        assert_eq!(tool_priority(&app, &tool("a2a_send")), 4);
        assert_eq!(priority_fallback_score(&app, &tool("mcp.x.y")), 0.15);
        assert!(!is_core_tool(&app, &tool("mios_skill__x")));
        let short = App::for_test("[worker_tools]\npriority_fallback_scores = [0.42]\n", &[]);
        assert_eq!(priority_fallback_score(&short, &tool("mcp.x.y")), 0.42);
        assert_eq!(name(&json!({"function": "not a table"})), "");
    }

    #[test]
    fn equal_scores_rank_by_name() {
        let tools: Vec<ScoredTool> = ["c", "b", "a"].map(|n| (0.0, tool(n), None)).into();
        assert_eq!(rank_positions(&[0.0, 0.9, -0.0], &tools), [3, 1, 2]);
    }

    #[test]
    fn a_clear_or_small_choice_keeps_the_relevance_order() {
        let app = App::for_test("", &[]);
        let scored = |b: f64, c: f64| -> Vec<ScoredTool> {
            vec![
                (0.9, tool("a"), None),
                (b, tool("b"), None),
                (c, tool("c"), None),
            ]
        };
        assert_eq!(picked(&app, &scored(0.8, 0.79), "x", 3), ["a", "b", "c"]);
        assert_eq!(picked(&app, &scored(0.85, 0.1), "search", 2), ["a", "b"]);
        assert!(picked(&app, &scored(0.8, 0.79), "x", 0).is_empty());
        let off = App::for_test("[dispatch]\ntool_rerank = false\n", &[]);
        assert_eq!(picked(&off, &scored(0.8, 0.79), "x", 2), ["a", "b"]);
        // A ranking constant that divides by zero.
        let broken = App::for_test("[dispatch]\nrerank_rrf_k = -1\n", &[]);
        assert_eq!(picked(&broken, &scored(0.88, 0.87), "x", 2), ["a", "b"]);
        // A window smaller than n is filled up again.
        let narrow = App::for_test("[dispatch]\nrerank_fanout = 0\nrerank_min_k = 1\n", &[]);
        assert_eq!(picked(&narrow, &scored(0.88, 0.87), "x", 2), ["a", "b"]);
    }

    #[test]
    fn a_near_duplicate_gives_way_to_a_different_tool() {
        let app = App::for_test("", &[]);
        let scored = vec![
            (0.90, tool("hi1"), Some(vec![1.0, 0.0, 0.0])),
            (0.88, tool("hi2"), Some(vec![1.0, 0.0, 0.0])),
            (0.82, tool("div"), Some(vec![0.0, 1.0, 0.0])),
        ];
        assert_eq!(picked(&app, &scored, "", 2), ["hi1", "div"]);
    }

    #[test]
    fn equal_gains_go_to_the_later_name() {
        let app = App::for_test("", &[]);
        *app.part::<LexiconCache>().lexicon.lock().unwrap() = Some(Arc::new(index()));
        let scored: Vec<ScoredTool> = ["open_app", "read_file", "web_search", "delete_thing"]
            .map(|name| (0.5, tool(name), None))
            .into();
        assert_eq!(
            picked(&app, &scored, "search the web", 2),
            ["web_search", "read_file"]
        );
    }
}
