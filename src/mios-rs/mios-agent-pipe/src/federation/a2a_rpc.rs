// AI-hint: Answers one agent-to-agent JSON-RPC call: sending a message, reading, listing and cancelling tasks, and push notification settings.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_rpc.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_msg.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// The JSON-RPC response object; failures are `error` members in it. `msg` must be an object.
pub fn jsonrpc_dispatch<'a>(app: &'a Arc<App>, msg: &'a Value) -> BoxFuture<'a, Value> {
    Box::pin(async move { todo!("port") })
}
