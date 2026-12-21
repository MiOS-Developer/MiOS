// AI-hint: What an inference endpoint can do (forced and parallel tool calls, saved slots), from its configuration or its host:port.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/endpoints.py, usr/share/mios/mios.toml
use crate::app::{App, Part};
use serde_json::Value;
use std::sync::Arc;

/// Substrings of an endpoint's host:port, each list from its environment variable, `[dispatch]` or `[ports]`.
pub struct EndpointHints {
    pub no_tool_choice: Vec<String>,
    pub parallel_tools: Vec<String>,
    pub kv_paging: Vec<String>,
    pub cpu_lane: Vec<String>,
    pub batch_native: Vec<String>,
}

impl Part for EndpointHints {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// False when the endpoint rejects `tool_choice: "required"`. `cfg` is the agent's configuration.
pub fn endpoint_supports_tool_choice(
    app: &Arc<App>,
    ep: &str,
    cfg: &Value,
    engine: Option<&str>,
) -> bool {
    todo!("port")
}

pub fn endpoint_supports_parallel_tools(app: &Arc<App>, ep: &str) -> bool {
    app.part::<EndpointHints>()
        .parallel_tools
        .iter()
        .any(|hint| ep.contains(hint.as_str()))
}

/// True when the endpoint is a llama.cpp server that can save and restore its slots.
pub fn endpoint_is_llamacpp(app: &Arc<App>, ep: &str, cfg: &Value, engine: Option<&str>) -> bool {
    todo!("port")
}
