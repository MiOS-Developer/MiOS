// AI-hint: The mesh council: chooses the lanes that think along with an answer, streams their thoughts, and wraps client-tool turns with them.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/fanout.py, src/mios-rs/mios-agent-pipe/src/routing/fanout_guards.rs, src/mios-rs/mios-agent-pipe/src/routing/mesh_answer.rs
use crate::app::App;
use axum::response::Response;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::watch;

/// (endpoint, model)
pub type Lane = (String, String);

/// Receives one participant event; the council waits for it, so a slow reader slows the council.
pub type EventSink = Arc<dyn Fn(Value) -> BoxFuture<'static, ()> + Send + Sync>;

/// Where the council's thoughts go.
#[derive(Clone)]
pub enum Emit {
    /// Structured participant events (Python's `emit_event`).
    Events(EventSink),
    /// Readable text with one heading per lane (Python's `emit`).
    Text(Arc<dyn Fn(String) + Send + Sync>),
}

/// The keyword arguments of `tools_council`.
pub struct CouncilTurn {
    pub emit: Emit,
    /// Empty makes a new id.
    pub turn_id: String,
    /// The request's `chat_template_kwargs`.
    pub caller_template: Option<Value>,
    pub followup: bool,
    /// Turns true when the answer is complete.
    pub answered: Option<watch::Receiver<bool>>,
    /// The lane that writes the answer, which must not also think along.
    pub writer: Option<Lane>,
}

/// Every live agent but the primary, those on other lanes first, for a turn that asked for the council; none when
/// the dispatch depth is used up. (`_pick_fanout_agents(..., force_council=True)`)
pub fn pick_fanout_agents(
    app: &Arc<App>,
    primary_name: &str,
    live_agents: &HashSet<String>,
) -> Vec<(String, Value)> {
    todo!("port")
}

/// The endpoint and model a lane is called with.
pub fn tc_binding(app: &Arc<App>, cfg: &Value) -> Lane {
    todo!("port")
}

/// (name, configuration) of every live lane except `writer`, or except the tool backend when there is none.
pub fn council_lanes<'a>(
    app: &'a Arc<App>,
    writer: Option<&'a Lane>,
) -> BoxFuture<'a, Vec<(String, Value)>> {
    Box::pin(async move { todo!("port") })
}

/// Run the council within its time budget. Everything it finds goes to `turn.emit`; dropping the future stops every lane.
pub fn tools_council<'a>(
    app: &'a Arc<App>,
    messages: &'a Value,
    turn: CouncilTurn,
) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// A chat completion with client tools, with the council thinking along. Chat calls this one, not vision's
/// `client_tools_complete`, which it wraps.
pub fn tools_council_complete<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
) -> BoxFuture<'a, Response> {
    Box::pin(async move { todo!("port") })
}
