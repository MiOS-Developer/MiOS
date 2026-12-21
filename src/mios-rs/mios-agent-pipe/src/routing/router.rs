// AI-hint: Decides from a refined plan which kind of handler runs the turn: chat, one verb, several tasks, a DAG or the agent loop.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/router.py, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs
use std::sync::Arc;

use serde_json::{json, Value};

use crate::app::App;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Agent,
    Chat,
    Dag,
    Dispatch,
    MultiTask,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Agent => "agent",
            Mode::Chat => "chat",
            Mode::Dag => "dag",
            Mode::Dispatch => "dispatch",
            Mode::MultiTask => "multi_task",
        }
    }
}

/// How a turn will run. A handler that hands the turn on changes `mode` and dispatches again.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteDecision {
    pub mode: Mode,
    pub intent: String,
    pub tool: String,
    pub broad: bool,
    pub deterministic: bool,
    pub reason: String,
}

impl RouteDecision {
    pub fn to_dict(&self) -> Value {
        let fanout = matches!(self.mode, Mode::MultiTask | Mode::Dag)
            || (self.mode == Mode::Agent && self.broad);
        json!({
            "mode": self.mode.as_str(), "intent": self.intent, "tool": self.tool,
            "broad": self.broad, "deterministic": self.deterministic,
            "fanout": fanout, "reason": self.reason,
        })
    }
}

/// `_KERNEL.router.route`: anything but an object routes as an empty plan. Reads the conversational bypass mode.
pub fn route(app: &Arc<App>, refined: Option<&Value>) -> RouteDecision {
    todo!("port")
}
