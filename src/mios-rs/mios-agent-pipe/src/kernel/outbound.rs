// AI-hint: One JSON POST to a model with the caller's own time limit.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/outbound.py, src/mios-rs/mios-agent-pipe/src/kernel/httpclient.rs, src/mios-rs/mios-agent-pipe/src/routing/planner.rs
use crate::{app::App, http};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

pub fn post_json<'a>(
    app: &'a Arc<App>,
    url: &'a str,
    json: &'a Value,
    headers: Vec<(String, String)>,
    timeout_s: f64,
) -> BoxFuture<'a, Result<http::Response, http::Error>> {
    Box::pin(async move { todo!("port") })
}
