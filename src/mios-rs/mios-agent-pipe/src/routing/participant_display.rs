// AI-hint: Headings for models that think at the same time: one speaks live, the others follow in whole blocks. sse::disconnect_aware_response puts it around every chat stream.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/participant_display.py, src/mios-rs/mios-agent-pipe/src/routing/sse.rs, src/mios-rs/mios-agent-pipe/src/scheduler/blades.rs
use crate::app::App;
use axum::body::Body;
use serde_json::{Map, Value};
use std::sync::Arc;

/// The processor and the machine behind a model's address, as far as mios.toml knows them.
/// Keys, each only when known: processor, arch, type, machine.
pub fn hardware(app: &Arc<App>, endpoint: &str, lane: &str) -> Map<String, Value> {
    todo!("port")
}

/// The heading of one participant event (or serialized `sse::ParticipantStream`): its kind of processor,
/// or everything in debug mode.
pub fn label(app: &Arc<App>, who: &Value) -> String {
    todo!("port")
}

/// One complete chat frame. `frame` guarantees exactly one choice with an object as its delta.
pub struct Frame {
    pub payload: Value,
}

impl Frame {
    pub fn choice(&self) -> &Value {
        &self.payload["choices"][0]
    }
    pub fn delta(&self) -> &Value {
        &self.payload["choices"][0]["delta"]
    }
}

/// The parsed chat frame, or None for anything else (a heartbeat, `[DONE]`, usage, an oversized frame).
pub fn frame(chunk: &str) -> Option<Frame> {
    todo!("port")
}

/// The chat stream with a heading wherever another model speaks (`ParticipantDisplay`). Every piece is sent,
/// the pieces of one model keep their order, and the answer itself never waits. An error of `source` is passed on.
pub fn participant_display(app: &Arc<App>, source: Body) -> Body {
    todo!("port")
}
