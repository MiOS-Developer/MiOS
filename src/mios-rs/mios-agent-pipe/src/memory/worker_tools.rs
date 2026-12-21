// AI-hint: Ranks the tools offered to a worker: priority classes, a BM25 index over the verb texts, and rank fusion with diversification.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/memory/worker_tools.py, src/mios-rs/mios-agent-pipe/src/routing/toolsurface.rs
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::{App, Part};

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

/// 0 core read, 1 read, 2 other verbs, 3 recipes and skills, 4 external tools.
pub fn tool_priority(app: &Arc<App>, tool: &Value) -> usize {
    todo!("port")
}

/// The relevance of a tool that has no embedding, from its priority.
pub fn priority_fallback_score(app: &Arc<App>, tool: &Value) -> f64 {
    todo!("port")
}

pub fn is_core_tool(app: &Arc<App>, tool: &Value) -> bool {
    todo!("port")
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
    Box::pin(async move { todo!("port") })
}

/// The best `n` of `scored` (sorted by relevance, best first); `keyfn` gives a tool's verb catalog key.
pub fn fuse_then_diversify(
    app: &Arc<App>,
    scored: &[ScoredTool],
    qterms: &[String],
    n: usize,
    keyfn: impl Fn(&Value) -> String,
) -> Vec<Value> {
    todo!("port")
}
