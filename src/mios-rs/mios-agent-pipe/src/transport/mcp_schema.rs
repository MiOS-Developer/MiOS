// AI-hint: Turns MCP tools into strict OpenAI function tools, checks MCP call arguments, and maps a caller's own namespace and custom tools to flat functions and back.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_schema.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_gateway.rs, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use crate::{app::App, http};
use futures_util::Stream;
use serde_json::Value;
use std::{fmt, pin::Pin, sync::Arc};

/// The arguments to send, checked against the tool's own `inputSchema` (null when it has none, which is an error).
/// `from_model` drops top-level nulls that only the strict projection asked for.
/// Err is `McpWireContractError`; its text never quotes the schema or the arguments.
pub fn canonical_mcp_arguments(
    schema: &Value,
    arguments: &Value,
    from_model: bool,
) -> Result<Value, String> {
    todo!("port")
}

/// A strict OpenAI function tool from an MCP tool's `name`, `description` and `inputSchema`.
/// An empty `server_id` means none.
pub fn convert_mcp_to_openai_schema(mcp_tool: &Value, server_id: &str) -> Value {
    todo!("port")
}

/// The OpenAI tool for a registry entry; uses its `_mios_openai_projection` (`[key, JSON text]`) when that is for `key`.
pub fn mcp_tool_to_openai_tool(key: &str, info: &Value) -> Value {
    todo!("port")
}

/// A caller-owned tool cannot be represented without changing its contract.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientToolSchemaError {
    pub message: String,
    /// The request field at fault, "tools" unless a more exact one is known.
    pub param: String,
}

impl fmt::Display for ClientToolSchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ClientToolSchemaError {}

/// The engine's reply does not fit the tools the caller declared.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientToolResponseError(pub String);

impl fmt::Display for ClientToolResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ClientToolResponseError {}

/// Why a restored stream broke off.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientToolStreamError {
    Response(ClientToolResponseError),
    /// The connection failed or the engine sent something that is not JSON.
    Upstream(String),
}

/// SSE frames, each ending in a blank line. Nothing follows an Err.
pub type ClientToolStream =
    Pin<Box<dyn Stream<Item = Result<String, ClientToolStreamError>> + Send>>;

/// One request's tools under flat engine names, and the way back to the caller's names.
pub struct ClientToolProjection {
    /// The request to send to the engine: a copy with tools, tool_choice and history renamed.
    pub body: Value,
}

impl ClientToolProjection {
    /// Compiles custom grammars, so call it in `spawn_blocking`.
    pub fn new(app: &Arc<App>, body: &Value) -> Result<Self, ClientToolSchemaError> {
        todo!("port")
    }

    /// A whole chat completion with the caller's tool names. Runs grammars, so call it in `spawn_blocking`.
    pub fn restore_completion(&self, response: &Value) -> Result<Value, ClientToolResponseError> {
        todo!("port")
    }

    /// The engine's SSE `lines` (`http::Response::lines`) with the caller's tool names and `model`.
    /// Does its own blocking work off the async threads; dropping the stream closes the connection.
    pub fn restore_sse(
        self,
        lines: Pin<Box<dyn Stream<Item = Result<String, http::Error>> + Send>>,
        model: String,
    ) -> ClientToolStream {
        todo!("port")
    }
}
