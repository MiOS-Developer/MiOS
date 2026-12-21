// AI-hint: The honesty pass on answers: polishes a draft against its evidence, drops ungrounded figures, recovers unfinished answers, and answers news from dated sources.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/lifecycle/verity.py, src/mios-rs/mios-agent-pipe/src/routing/web_research.rs
use crate::app::App;
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Receives each synthesis event (`kind`: start, content, reasoning, error or done). The polish waits
/// for it, within its own time limit.
pub type OnDelta = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// Receives each progress step (an object) as it happens.
pub type Emit<'a> = &'a (dyn Fn(Value) + Send + Sync);

/// The keyword arguments of `polish_response`.
#[derive(Clone, Default)]
pub struct PolishOptions<'a> {
    pub session_id: Option<&'a str>,
    pub original_user_text: &'a str,
    pub persona_system: &'a str,
    /// The tools that really ran. None leaves them out of the prompt; an empty list says "(none)".
    pub agent_tools: Option<&'a [String]>,
    /// None or 0 uses the configured limit.
    pub max_tokens: Option<i64>,
    /// Some streams the synthesis.
    pub on_delta: Option<OnDelta>,
    /// The caller's `chat_template_kwargs`; used only when streaming.
    pub chat_template_kwargs: Option<&'a Value>,
}

/// What `fetch` found on a page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fetched {
    pub text: String,
    /// The reader that gave the text.
    pub engine: String,
    /// The page's links, as web research collects them.
    pub links: Vec<Value>,
}

/// The retrieval tools web research lends to `news_research_evidence` (Python's `search`, `fetch`,
/// `documents` and `rank_links` arguments).
pub trait NewsRetrieval: Send + Sync {
    /// Result objects with at least `url`. `time_range` may be "".
    fn search<'a>(
        &'a self,
        query: &'a str,
        news: bool,
        time_range: &'a str,
    ) -> BoxFuture<'a, Vec<Value>>;
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Fetched>;
    /// The structured document an earlier `fetch` of `url` read, if any.
    fn document(&self, url: &str) -> Option<Value>;
    /// The article URLs worth following from `page_url`, best first, with no topic anchor.
    fn rank_links(&self, links: &[Value], text: &str, page_url: &str) -> Vec<String>;
}

/// The limits and dates of one `news_research_evidence` run.
#[derive(Clone, Debug)]
pub struct NewsSearch<'a> {
    /// ISO date of the request.
    pub today: &'a str,
    /// day, week, month, year or "": used when the request names no interval.
    pub time_range: &'a str,
    /// IANA name, or "" for the local one.
    pub timezone: &'a str,
    pub news_category: bool,
    pub fetch_n: usize,
    pub passes: usize,
    /// How many links found on rejected pages may be followed.
    pub crawl_max: usize,
    pub min_chars: usize,
    pub block_chars: usize,
}

/// `answer` without the sentences whose money or percent figures are all missing from `haystack`;
/// unchanged when `haystack` has no numbers or most such sentences would go.
pub fn strip_ungrounded_figures(app: &Arc<App>, answer: &str, haystack: &str) -> String {
    todo!("port")
}

/// One synthesis without tools on the same backend, after a completion that ended in a tool request;
/// "" when it fails. `endpoint` includes `/v1`; `headers` are the ones the backend is called with.
pub fn recover_final_answer<'a>(
    app: &'a Arc<App>,
    endpoint: &'a str,
    model: &'a str,
    headers: &'a [(String, String)],
    messages: &'a Value,
    invalid_text: &'a str,
    max_tokens: Option<i64>,
) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// The polished answer, or None when polishing is off, not worth it, or failed: keep the raw text then.
/// Adds `_verity_steps` to `refined`.
pub fn polish_response<'a>(
    app: &'a Arc<App>,
    raw_text: &'a str,
    refined: Option<&'a mut Value>,
    options: PolishOptions<'a>,
) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move { todo!("port") })
}

/// Grounding text made only of dated article excerpts. Records the accepted sources for the turn and adds
/// `_news_*`, `_web_stats` and `_web_sources` to `refined`.
pub fn news_research_evidence<'a>(
    app: &'a Arc<App>,
    query: &'a str,
    refined: &'a mut Value,
    tools: &'a dyn NewsRetrieval,
    search: NewsSearch<'a>,
    emit: Option<Emit<'a>>,
) -> BoxFuture<'a, String> {
    Box::pin(async move { todo!("port") })
}

/// The chat response to a news question: source excerpts, or a statement that there is no evidence.
pub fn respond_news_evidence<'a>(
    app: &'a Arc<App>,
    refined: &'a mut Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
    query: &'a str,
    time_range: Option<&'a str>,
    emit: Option<Emit<'a>>,
) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}
