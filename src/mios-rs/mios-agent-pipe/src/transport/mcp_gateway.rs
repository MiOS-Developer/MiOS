// AI-hint: Connects to the configured external MCP servers, keeps the registry of their tools, calls those tools, and serves /v1/mcp/*.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_gateway.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs, src/mios-rs/mios-agent-pipe/src/transport/mcp_schema.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};

/// One registered tool: its key `mcp.<server>.<tool>` and its metadata object (`server_id`, `tool`,
/// `description`, `inputSchema`, `transport`, `namespace`, `tier`, `taint`, `examples`, ...).
/// `_mios_openai_projection`, when present, is the array `[key, OpenAI tool as JSON text]`.
pub type McpItem = (String, Arc<Value>);

/// Every MCP server and tool this process knows. Other modules read it through the functions below.
#[derive(Default)]
pub struct McpClients {
    /// In registration order.
    tools: Mutex<Vec<McpItem>>,
}

impl Part for McpClients {
    fn build(_: &App) -> Self {
        McpClients::default()
    }
}

/// `_MCP_CLIENT_TOOLS.get(key)`.
pub fn mcp_client_tool(app: &Arc<App>, key: &str) -> Option<Arc<Value>> {
    mcp_client_tools(app)
        .into_iter()
        .find_map(|(name, info)| (name == key).then_some(info))
}

/// `_MCP_CLIENT_TOOLS.items()`: every registered tool, also those `current_mcp_inventory_items` hides.
pub fn mcp_client_tools(app: &Arc<App>) -> Vec<McpItem> {
    app.part::<McpClients>()
        .tools
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The registered tools whose server connection still matches its configuration and credentials.
pub fn current_mcp_inventory_items(app: &Arc<App>) -> Vec<McpItem> {
    todo!("port")
}

/// Call the tool registered as `key`. Failures come back as an object with `error`, not as a panic or Err.
/// `from_model` says the arguments follow the strict schema a model was shown.
pub fn mcp_call_tool<'a>(
    app: &'a Arc<App>,
    key: &'a str,
    args: &'a Value,
    from_model: bool,
) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}

/// Connect to every configured server and register its tools; run it as a background task at start.
pub fn mcp_client_startup(app: &Arc<App>) -> BoxFuture<'_, ()> {
    Box::pin(async move { todo!("port") })
}

/// Close the stdio servers' processes; the server's shutdown calls it.
pub fn mcp_client_shutdown(app: &Arc<App>) -> BoxFuture<'_, ()> {
    Box::pin(async move { todo!("port") })
}

/// GET /v1/mcp/clients, GET /v1/mcp/tools, POST /v1/mcp/dispatch.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}

/// Register a tool without a server, for the tests of modules that read the registry.
#[cfg(test)]
pub fn put_test_tool(app: &Arc<App>, key: &str, info: Value) {
    app.part::<McpClients>()
        .tools
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((key.to_string(), Arc::new(info)));
}
