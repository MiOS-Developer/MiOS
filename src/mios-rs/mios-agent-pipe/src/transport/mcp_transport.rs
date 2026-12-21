// AI-hint: MCP client connections over a child process, streamable HTTP or legacy SSE, with the sandbox gatekeeper for child processes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_transport.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_gateway.rs, src/mios-rs/mios-agent-pipe/src/routing/gateway_queue.rs, usr/libexec/mios/mcp-server-runner
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

enum Target {
    Http {
        url: String,
        headers: Value,
        sse: bool,
    },
    Stdio {
        command: String,
        args: Value,
        env: Value,
        cwd: Option<String>,
    },
}

/// `_McpHttpClient` and `_McpStdioClient`: one long-lived connection to one MCP server.
/// It connects on first use and can be shared as `Arc<McpClient>`; calls may overlap.
pub struct McpClient {
    target: Target,
}

impl McpClient {
    /// `headers` is the configured object, with its `${NAME}` templates still in it.
    /// `transport` "sse" selects legacy SSE; anything else is streamable HTTP.
    pub fn http(url: &str, headers: &Value, transport: &str) -> McpClient {
        McpClient {
            target: Target::Http {
                url: url.trim_end_matches('/').to_owned(),
                headers: headers.clone(),
                sse: transport == "sse",
            },
        }
    }

    /// `args` (list) and `env` (object, templates unexpanded) are as configured; null means none.
    pub fn stdio(command: &str, args: &Value, env: &Value, cwd: Option<&str>) -> McpClient {
        McpClient {
            target: Target::Stdio {
                command: command.to_owned(),
                args: args.clone(),
                env: env.clone(),
                cwd: cwd.map(str::to_owned),
            },
        }
    }

    /// `{"protocolVersion", "serverInfo"}`, or `{"error": {"code", "message"}}` when not connected.
    /// The `error` key is present exactly when Python's `_inited` would be false.
    pub fn initialize<'a>(&'a self, app: &'a Arc<App>) -> BoxFuture<'a, Value> {
        Box::pin(async move { todo!("port") })
    }

    /// `{"result": ...}` or `{"error": ...}`.
    pub fn list_tools<'a>(
        &'a self,
        app: &'a Arc<App>,
        cursor: Option<&'a str>,
    ) -> BoxFuture<'a, Value> {
        Box::pin(async move { todo!("port") })
    }

    /// `{"result": ...}` or `{"error": ...}`. A failure after sending has code -32001 and
    /// `"outcome": "unknown_effect"`. Python's default for `timeout_s` is 120.
    pub fn call_tool<'a>(
        &'a self,
        app: &'a Arc<App>,
        name: &'a str,
        arguments: &'a Value,
        timeout_s: f64,
    ) -> BoxFuture<'a, Value> {
        Box::pin(async move { todo!("port") })
    }

    /// Ends the connection and its child process; a later call connects again.
    pub fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { todo!("port") })
    }
}

/// Expands `${NAME}` from the environment in each value of an object, for headers and child
/// environments alike. The result holds secrets: never store or log it.
pub fn mcp_render_headers(app: &Arc<App>, values: &Value) -> Vec<(String, String)> {
    todo!("port")
}
