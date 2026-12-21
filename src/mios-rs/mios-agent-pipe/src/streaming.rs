// AI-hint: Runs one agent call that streams its progress, inside the admission, endpoint and lane limits.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/streaming.py, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs, src/mios-rs/mios-agent-pipe/src/routing/dag_exec.rs, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Python's first tuple item: "SS", "SF", "SP" and "SE".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamTag {
    Start,
    Fragment,
    Progress,
    End,
}

/// One `(tag, agent, data)` item of the fragment queue; `data` is an object.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamEvent {
    pub tag: StreamTag,
    pub agent: String,
    pub data: Value,
}

/// The `q` a streaming call reports to.
pub trait StreamSink: Send + Sync {
    /// Waits until there is room.
    fn put<'a>(&'a self, event: StreamEvent) -> BoxFuture<'a, ()>;
    /// For optional progress: an event that does not fit is dropped.
    fn put_nowait(&self, event: StreamEvent);
}

/// `(name, text)`; the text is empty when the call failed or was shed. `priority` None uses the agent's own.
#[allow(clippy::too_many_arguments)]
pub fn call_agent_stream<'a>(
    app: &'a Arc<App>,
    name: &'a str,
    cfg: &'a Value,
    body: &'a Value,
    headers: &'a [(String, String)],
    q: Arc<dyn StreamSink>,
    prefer_cpu: bool,
    priority: Option<f64>,
) -> BoxFuture<'a, (String, String)> {
    Box::pin(async move { todo!("port") })
}
