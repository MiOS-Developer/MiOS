// AI-hint: Fits a caller's messages and tools into the tool backend's context window, and finds the media URL in a page's HTML.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py, src/mios-rs/mios-agent-pipe/src/routing/vision.rs, src/mios-rs/mios-agent-pipe/src/context/compact.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// The context size each tool backend reported, by normalized URL.
#[derive(Default)]
pub struct BackendCtxCache(pub Mutex<HashMap<String, i64>>);

impl Part for BackendCtxCache {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// Remember the observed context size of a tool backend; sizes under 2048 are ignored.
pub fn record_backend_ctx(app: &Arc<App>, url: &str, n_ctx: i64) {
    todo!("port")
}

/// (request tokens, context size) from a backend's context-overflow error body.
pub fn parse_ctx_overflow_error(text: &str) -> Option<(i64, i64)> {
    todo!("port")
}

/// The configured context window of the client-tools lane.
pub fn tool_ctx(app: &Arc<App>) -> i64 {
    todo!("port")
}

/// The context size to aim for at `url` ("" for no particular backend).
pub fn effective_tool_ctx(app: &Arc<App>, url: &str) -> i64 {
    todo!("port")
}

/// Ask `{url}/models` once for its context size; a failed probe gives `effective_tool_ctx`.
pub fn probe_backend_ctx<'a>(app: &'a Arc<App>, url: &'a str) -> BoxFuture<'a, i64> {
    Box::pin(async move { todo!("port") })
}

/// The request pruned to fit `max_ctx`, with `max_tokens` clamped. `extra_overhead` is normally 0.
/// Err when the request's `max_tokens` is not a number.
pub fn prune_request_to_context_budget(
    app: &Arc<App>,
    req: Value,
    max_ctx: i64,
    extra_overhead: i64,
) -> Result<Value, String> {
    todo!("port")
}

/// The first media URL in a page's metadata (JSON-LD contentUrl, og:image, og:video, twitter:image).
pub fn resolve_media_url_from_html(html: &str) -> Option<String> {
    todo!("port")
}
