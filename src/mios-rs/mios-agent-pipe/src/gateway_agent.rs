// AI-hint: The gateway agent, a service of its own: an OpenAI /v1 API that keeps each chat's history in the database and answers through a tool-calling loop over MCP tools, skills and web search, or passes the request on to agent-pipe.
// AI-related: usr/lib/mios/gateway-agent/server.py, usr/libexec/mios/mios-mcp-server, usr/share/mios/mios.toml [gateway], usr/share/mios/postgres/schema-init.sql
use crate::app::App;
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// `/health` (also `/v1/cluster/health`), `/v1/models` and `/v1/chat/completions`. Not part of agent-pipe's own router.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}

/// Connect the MCP client, load the skill catalog and serve on MIOS_PORTS_HERMES (else `[gateway].port`) until the
/// process ends, then close both; an error when the port is not usable or cannot be bound.
pub fn main<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move { todo!("port") })
}
