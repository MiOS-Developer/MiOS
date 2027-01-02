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

    const CATALOG: &str = r#"
[verbs.web_search]
section = "S"
tier = "core"
permission = "read"
desc = "search the web internet query online lookup find"
[verbs.open_app]
section = "S"
permission = "interactive"
desc = "open launch application window program"
[verbs.read_file]
section = "S"
permission = "READ"
desc = "read open file contents disk text"
[verbs.delete_thing]
section = "S"
tier = "core"
permission = "write"
desc = "delete remove erase destroy purge"
[verbs.old_thing]
section = "S"
tier = "rare"
permission = "read"
desc = "legacy deprecated unused obsolete"
"#;

    fn tool(name: &str) -> Value {
        json!({"type": "function", "function": {"name": name}})
    }

    /// The index over the descriptions alone.
    fn index(app: &Arc<App>) -> VerbLexicon {
        let verbs = &app.part::<VerbCatalog>().verbs;
        let text = |_: &str, verb: &Value| py::str(&verb["desc"]);
        VerbLexicon::of(verbs.as_object().unwrap(), text, "fp".into())
    }

    #[tokio::test]
    async fn tools_have_a_class_and_a_lexical_score() {
        for (text, terms) in [
            (
                "web_search the Internet!",
                vec!["web", "search", "the", "internet"],
            ),
            ("", vec![]),
        ] {
            assert_eq!(tok(text), terms, "{text}");
        }

        let app = App::for_test(CATALOG, &[]);
        let unordered = App::for_test(CATALOG, &[("MIOS_TOOL_PRIORITY_CORE_FIRST", "false")]);
        let bare = App::for_test("", &[]);
        let malformed = json!({"type": "function", "function": "not a table"});
        for (tool, class, without_core_first, without_catalog, core) in [
            (tool("web_search"), 0, 1, 2, true),
            (tool("x__web_search"), 0, 1, 2, true),
            (tool("read_file"), 1, 1, 2, false),
            (tool("old_thing"), 1, 1, 2, false),
            (tool("open_app"), 2, 2, 2, false),
            (tool("delete_thing"), 2, 2, 2, true),
            (tool("status_thing"), 2, 2, 2, false),
            (malformed.clone(), 2, 2, 2, false),
            (tool("mios_recipe__reboot"), 3, 3, 3, false),
            (tool("mios_skill__web_search"), 3, 3, 3, false),
            (tool("a2a_send"), 4, 4, 4, false),
            (tool("mcp.x.y"), 4, 4, 4, false),
            // Another host's tool is not core, even with the name of a core verb.
            (tool("mcp.x__web_search"), 4, 4, 4, false),
        ] {
            let found = [&app, &unordered, &bare].map(|app| tool_priority(app, &tool));
            assert_eq!(
                found,
                [class, without_core_first, without_catalog],
                "{tool}"
            );
            let found = [&app, &bare].map(|app| is_core_tool(app, &tool));
            assert_eq!(found, [core, false], "{tool}");
        }
        assert_eq!(name(&malformed), "");
        for (scores, expected) in [
            ("", [0.55, 0.30, 0.15]),
            (
                "priority_fallback_scores = [0.9, 0.8, 0.7, 0.6, 0.5]",
                [0.9, 0.7, 0.5],
            ),
            ("priority_fallback_scores = [0.42]", [0.42; 3]),
            ("priority_fallback_scores = []", [0.55, 0.30, 0.15]),
            // No number among them.
            ("priority_fallback_scores = ['x']", [0.0; 3]),
        ] {
            let app = App::for_test(&format!("{CATALOG}[worker_tools]\n{scores}\n"), &[]);
            let found = ["web_search", "open_app", "mcp.x.y"]
                .map(|name| priority_fallback_score(&app, &tool(name)));
            assert_eq!(found, expected, "{scores}");
        }

        let index = index(&app);
        for (case, file, env, terms, verb, expected) in [
            (
                "a term counts once",
                "",
                None,
                "search the web online search",
                "web_search",
                4.237984271227296,
            ),
            (
                "a shared term counts less",
                "",
                None,
                "open a file",
                "read_file",
                1.8971199848858813,
            ),
            ("no term in common", "", None, "search", "delete_thing", 0.0),
            ("a rare verb", "", None, "legacy", "old_thing", 0.0),
            ("an unknown verb", "", None, "search", "no_such", 0.0),
            (
                "saturation",
                "",
                Some(("MIOS_BM25_K1", "2")),
                "search the web online",
                "web_search",
                4.127906757688924,
            ),
            (
                "no length norm",
                "bm25_b = 0",
                None,
                "search the web online",
                "web_search",
                4.8158912173037445,
            ),
            (
                "the variable wins over the file",
                "bm25_b = 0.5",
                Some(("MIOS_BM25_B", "0")),
                "search the web online",
                "web_search",
                4.8158912173037445,
            ),
        ] {
            let app = App::for_test(&format!("[worker_tools]\n{file}\n"), env.as_slice());
            let found = index.bm25(&app.part::<Settings>(), &tok(terms), verb);
            assert!((found - expected).abs() < 1e-12, "{case}: {found}");
        }

        // The index of the running server holds every verb but the rare one, and is built once per catalog.
        let held = |app: &Arc<App>| app.part::<LexiconCache>().lexicon.lock().unwrap().clone();
        assert!(held(&app).is_none());
        ensure_verb_lexicon(&app).await;
        let built = held(&app).unwrap();
        assert_eq!(built.fp, verb_embed_fingerprint(&app));
        let verbs = ["delete_thing", "open_app", "read_file", "web_search"].map(String::from);
        assert_eq!(
            built.key2tf.keys().cloned().collect::<HashSet<_>>(),
            verbs.into()
        );
        let score = |verb| built.bm25(&app.part::<Settings>(), &tok("search the web online"), verb);
        assert!(score("web_search") > 0.0 && score("delete_thing") == 0.0);
        ensure_verb_lexicon(&app).await;
        assert!(Arc::ptr_eq(&built, &held(&app).unwrap()));
        *app.part::<LexiconCache>().lexicon.lock().unwrap() = Some(Arc::new(index));
        ensure_verb_lexicon(&app).await;
        assert_eq!(held(&app).unwrap().fp, built.fp, "another fingerprint");
        ensure_verb_lexicon(&bare).await;
        assert!(held(&bare).unwrap().key2tf.is_empty());
    }

    #[test]
    fn a_choice_fuses_both_ranks_and_prefers_different_tools() {
        let tools: Vec<ScoredTool> = ["c", "b", "a"].map(|n| (0.0, tool(n), None)).into();
        assert_eq!(rank_positions(&[0.0, 0.9, -0.0], &tools), [3, 1, 2]);

        let plain = |b, c| vec![("a", 0.9, None), ("b", b, None), ("c", c, None)];
        let (x, y) = (Some(vec![1.0, 0.0, 0.0]), Some(vec![0.0, 1.0, 0.0]));
        let even =
            ["open_app", "read_file", "web_search", "delete_thing"].map(|name| (name, 0.5, None));
        let off = "[dispatch]\ntool_rerank = false\n";
        let twins = |different| {
            vec![
                ("hi1", 0.90, x.clone()),
                ("hi2", 0.88, x.clone()),
                ("div", different, y.clone()),
            ]
        };
        for (case, toml, scored, terms, n, expected) in [
            (
                "as many as there are",
                "",
                plain(0.8, 0.79),
                "x",
                3,
                &["a", "b", "c"][..],
            ),
            (
                "a clear cut",
                "",
                plain(0.85, 0.1),
                "search",
                2,
                &["a", "b"],
            ),
            (
                "a clear cut keeps a near duplicate",
                "",
                twins(0.78),
                "",
                2,
                &["hi1", "hi2"],
            ),
            ("none wanted", "", plain(0.8, 0.79), "x", 0, &[]),
            (
                "a near duplicate gives way",
                "",
                twins(0.82),
                "",
                2,
                &["hi1", "div"],
            ),
            ("switched off", off, twins(0.82), "", 2, &["hi1", "hi2"]),
            // A ranking constant that divides by zero.
            (
                "broken constant",
                "[dispatch]\nrerank_rrf_k = -1\n",
                twins(0.82),
                "",
                2,
                &["hi1", "hi2"],
            ),
            (
                "a window smaller than n is filled up",
                "[dispatch]\nrerank_fanout = 0\nrerank_min_k = 1\n",
                plain(0.88, 0.87),
                "x",
                2,
                &["a", "b"],
            ),
            (
                "equal gains go to the later name",
                CATALOG,
                even.into(),
                "search the web",
                2,
                &["web_search", "read_file"],
            ),
        ] {
            let app = App::for_test(toml, &[]);
            let scored: Vec<ScoredTool> = scored
                .into_iter()
                .map(|(name, score, vector)| (score, tool(name), vector))
                .collect();
            // Before the first index is built, words count for nothing.
            for indexed in [false, true] {
                if indexed {
                    let index = Some(Arc::new(index(&app)));
                    *app.part::<LexiconCache>().lexicon.lock().unwrap() = index;
                } else if toml == CATALOG {
                    continue;
                }
                let picked =
                    fuse_then_diversify(&app, &scored, &tok(terms), n, |t| name(t).to_string());
                let picked: Vec<_> = picked.iter().map(name).collect();
                assert_eq!(picked, expected, "{case}, indexed: {indexed}");
            }
        }
    }
}
