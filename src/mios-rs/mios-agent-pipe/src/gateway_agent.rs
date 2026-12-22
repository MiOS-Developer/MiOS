// AI-hint: The retired gateway-agent service: no unit starts it and agent-pipe serves the /v1 API, so its name only answers with that.
// AI-related: usr/lib/mios/gateway-agent/server.py, usr/lib/mios/agent-pipe/mios_pipe/routing/chat_history.py, usr/share/mios/mios.toml [gateway]
use crate::app::App;
use futures_util::future::BoxFuture;
use std::sync::Arc;

pub fn main<'a>(_app: &'a Arc<App>) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async {
        Err("the gateway-agent service is retired: agent-pipe serves the /v1 API".into())
    })
}
