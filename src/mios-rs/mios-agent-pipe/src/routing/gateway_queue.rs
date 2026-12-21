// AI-hint: The pool of long-lived connections to the configured MCP servers, and the tools those servers offer.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/gateway_queue.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::{Arc, PoisonError, RwLock};

/// `MCPClientPool` and server.py's `_MCP_POOL`. Where Python has no pool, this one is empty.
#[derive(Default)]
pub struct McpClientPool {
    tools: RwLock<Vec<Value>>,
}

impl Part for McpClientPool {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

impl McpClientPool {
    /// Connect the enabled `[tools].mcp_servers` and list their tools; a server that fails is logged
    /// and skipped. Does nothing unless `MIOS_CONVERGE_IMAGE_MCP_POOL_ENABLE` is on.
    pub fn startup<'a>(&'a self, app: &'a Arc<App>) -> BoxFuture<'a, ()> {
        Box::pin(async move { todo!("port") })
    }

    /// Close every connection and forget the tools.
    pub fn shutdown(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move { todo!("port") })
    }

    /// Each tool as `{"name": "mcp.<server>.<tool>", "description", "inputSchema"}`.
    pub fn get_tools(&self) -> Vec<Value> {
        self.tools
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
