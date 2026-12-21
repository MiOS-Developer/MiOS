// AI-hint: Live web research for a turn: searches, reads and ranks pages into grounding text, and collects the sources each turn cites.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use futures_util::future::BoxFuture;
use serde_json::{json, Value};

use crate::{app::App, py};

/// One source as (title, url).
pub type SourceRef = (String, String);

/// `_sources_var`: the sources this request has collected. Tasks it starts share the same list;
/// a request opens a fresh one with `ctx::set(Sources::default())`.
#[derive(Clone, Default)]
pub struct Sources(pub Arc<Mutex<Vec<SourceRef>>>);

/// `_src_turn_var`: the turn whose bucket sources go to, also sent to sub-requests.
#[derive(Clone, Debug, PartialEq)]
pub struct SrcTurn(pub String);

/// Receives each progress step (an object) as it happens.
pub type Emit<'a> = &'a (dyn Fn(Value) + Send + Sync);

/// Content words of `text`, lowercased, in the configured language, for topic overlap.
pub fn anchor_tokens(app: &Arc<App>, text: &str) -> HashSet<String> {
    todo!("port")
}

/// True when `text` shares a content word with `anchor`, or `anchor` is empty.
pub fn shares_anchor(app: &Arc<App>, text: &str, anchor: &HashSet<String>) -> bool {
    anchor.is_empty() || !anchor_tokens(app, text).is_disjoint(anchor)
}

/// Grounding text for `query`, or "" when research does not apply or finds nothing.
/// Adds `_web_stats`, `_web_steps`, `_web_sources` (and the `_news_*` keys) to `refined`.
pub fn web_research_enrich<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    refined: Option<&'a mut Value>,
    emit: Option<Emit<'a>>,
    quick: bool,
) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// The turn id if one is set, else the conversation key.
pub fn src_turn_key() -> String {
    todo!("port")
}

/// Open an empty bucket for this turn; call once per turn, after the conversation key is set.
pub fn src_turn_init(app: &Arc<App>) {
    todo!("port")
}

/// Record a list of result objects (`url` or `link`, `title` or `name`) for this turn.
pub fn src_record(app: &Arc<App>, items: &Value) {
    todo!("port")
}

/// This turn's sources, including those of its sub-agents: one per URL, capped at `max_sources`.
pub fn src_collected(app: &Arc<App>) -> Vec<SourceRef> {
    todo!("port")
}

/// Record the sources an answer lists, or its bare URLs when it has no numbered list.
pub fn src_record_from_text(app: &Arc<App>, text: &str) {
    todo!("port")
}

/// Record a sub-agent's sources from its response body, else from its answer text.
pub fn harvest_sub_sources(app: &Arc<App>, rj: &Value, content: &str) {
    todo!("port")
}

/// Keep the sources that match the question, or the answer when there is no question.
pub fn filter_relevant_sources(
    app: &Arc<App>,
    refs: Vec<SourceRef>,
    answer: &str,
    question: &str,
) -> Vec<SourceRef> {
    todo!("port")
}

pub fn sources_markdown(refs: &[SourceRef]) -> String {
    if refs.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = (1..)
        .zip(refs)
        .map(|(n, (title, url))| {
            let label = if title.is_empty() { url } else { title };
            format!("{n}. {} — {url}", py::head(label, 90))
        })
        .collect();
    format!("\n\n**Sources:**\n{}", lines.join("\n"))
}

/// The `mios_sources` array of a response.
pub fn sources_metadata(refs: &[SourceRef]) -> Value {
    (1..)
        .zip(refs)
        .map(|(n, (title, url))| json!({"n": n, "title": title, "url": url}))
        .collect()
}

/// The `url_citation` annotations of a message; the indexes count characters.
pub fn sources_annotations(refs: &[SourceRef], text: &str) -> Value {
    todo!("port")
}
