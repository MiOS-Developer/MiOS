// AI-hint: The opencode gateway, a service of its own: an OpenAI /v1 API that answers each chat completion by running the opencode CLI on the configured local model.
// AI-related: usr/lib/mios/agents/opencode-gateway/server.py, usr/lib/systemd/system/mios-opencode-gateway.service, tools/native/mios-agent-relay/src/main.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use std::sync::Arc;

/// `/healthz` (also `/health`), `/readyz`, `/v1/models` and `/v1/chat/completions`. Not part of agent-pipe's own router.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}

/// Serve on MIOS_OPENCODE_HOST and MIOS_PORTS_OPENCODE_GATEWAY until the process ends; an error when a setting is
/// not usable or the address cannot be bound.
pub fn main<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move { todo!("port") })
}
