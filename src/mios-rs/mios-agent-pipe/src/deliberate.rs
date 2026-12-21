// AI-hint: Tells a high-consequence prompt from an ordinary one and turns a finished deliberation into its Decision Packet.
// AI-related: usr/lib/mios/agent-pipe/mios_deliberate.py, src/mios-rs/mios-agent-pipe/src/routing/dci.rs
use serde_json::{json, Value};

/// What a deliberation decided, what stayed contested, and when to reopen it.
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionPacket {
    pub session_id: String,
    pub chosen_actions: Vec<String>,
    pub residual_objections: Vec<String>,
    pub reopen_conditions: Vec<String>,
    pub round_count: i64,
    /// 0.0 to 1.0
    pub consensus_score: f64,
}

impl DecisionPacket {
    pub fn to_dict(&self) -> Value {
        json!({
            "session_id": self.session_id,
            "chosen_actions": self.chosen_actions,
            "residual_objections": self.residual_objections,
            "reopen_conditions": self.reopen_conditions,
            "round_count": self.round_count,
            "consensus_score": self.consensus_score,
        })
    }
}

/// True when the text names a high-consequence operation. `patterns` replaces the built-in ones; one that does not
/// compile is passed over.
pub fn is_consequential(text: &str, patterns: Option<&[String]>) -> bool {
    todo!("port")
}

/// The packet of a `run_dci_flow` result; without a session id it gets a new one.
pub fn packet_from_flow(result: &Value, session_id: Option<&str>) -> DecisionPacket {
    todo!("port")
}
