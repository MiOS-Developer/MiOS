// AI-hint: Picks the endpoint and model that answer a request: a graphics card with a proven engine, else the light lane or the processor.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/lanes_resolver.py, src/mios-rs/mios-agent-pipe/src/routing/lanes.rs
use super::lanes::LaneResolver;
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Instant,
};

/// Which models the light proxy only passes on to the processor lane.
struct CpuProxy {
    at: Instant,
    endpoint: String,
    peer_models: HashSet<String>,
    local_models: HashSet<String>,
    cpu_up: Option<bool>,
}

#[derive(Default)]
pub struct LaneState {
    resolver: Mutex<Option<Arc<LaneResolver>>>,
    gpu_state: Mutex<Option<(Instant, String)>>,
    heavy_probe: Mutex<Option<(Instant, bool)>>,
    /// The last logged verdict on the heavy lane's engine.
    primary_status: Mutex<Option<String>>,
    /// Lane address -> the context its engine was started with.
    contexts: Mutex<HashMap<String, Option<i64>>>,
    cpu_proxy: Mutex<Option<CpuProxy>>,
}

impl Part for LaneState {
    fn build(_: &App) -> Self {
        LaneState::default()
    }
}

/// Request headers for this destination only, with its own credential; never reuse them for another endpoint.
pub fn inference_headers(app: &Arc<App>, endpoint: &str) -> Vec<(String, String)> {
    todo!("port")
}

/// A processor, or a card whose whole context the full set of tools would nearly fill.
pub fn is_compact_lane(app: &Arc<App>, endpoint: &str) -> bool {
    todo!("port")
}

/// The processor lane's /v1 base, or "" when it has no port.
pub fn cpu_node_base(app: &Arc<App>) -> String {
    todo!("port")
}

pub fn is_cpu_node_endpoint(app: &Arc<App>, endpoint: &str) -> bool {
    todo!("port")
}

/// True when `endpoint` is the light proxy and only the running processor lane behind it serves `model`.
pub fn should_bypass_light_cpu_proxy<'a>(
    app: &'a Arc<App>,
    endpoint: &'a str,
    model: &'a str,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// (url, model) for the tool loop. Err only when the shared native pool is the primary and has no current lease
/// (Python's NativePoolUnavailable).
pub fn pick_tool_backend<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move { todo!("port") })
}

/// The graphics card that would write the next answer, or None when a processor would.
pub fn leading_card<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Option<(String, String)>> {
    Box::pin(async move { todo!("port") })
}

/// One ready lane that is not among `attempted`, after an inference request failed.
pub fn pick_tool_backend_alternative<'a>(
    app: &'a Arc<App>,
    attempted: &'a [(String, String)],
) -> BoxFuture<'a, Option<(String, String)>> {
    Box::pin(async move { todo!("port") })
}

/// (endpoint, model) for one stage. The pair stays as given when `explicit_model` is set, when any of the named
/// environment variables is set, or when it is not the default lane and model. Err as in `pick_tool_backend`.
pub fn pick_inference_backend<'a>(
    app: &'a Arc<App>,
    endpoint: &'a str,
    model: &'a str,
    endpoint_env: &'a [&'a str],
    model_env: &'a [&'a str],
    explicit_model: bool,
) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move { todo!("port") })
}

/// (endpoint, model) for the request's own `model` value (Null when absent); the public alias means the default model.
pub fn pick_client_inference_backend<'a>(
    app: &'a Arc<App>,
    requested_model: &'a Value,
) -> BoxFuture<'a, Result<(String, String), String>> {
    Box::pin(async move { todo!("port") })
}

/// The resolver in use, or None until the first pick.
pub fn lane_resolver_current(app: &Arc<App>) -> Option<Arc<LaneResolver>> {
    app.part::<LaneState>()
        .resolver
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}
