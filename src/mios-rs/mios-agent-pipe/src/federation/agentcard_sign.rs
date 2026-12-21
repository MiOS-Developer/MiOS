// AI-hint: Signs the agent card with this service's passport key, over its canonical JSON.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard_sign.py, src/mios-rs/mios-agent-pipe/src/identity/principal.rs
use crate::{app::App, py};
use serde_json::Value;
use std::sync::Arc;

/// Sorted keys, no spaces, non-ASCII text kept: what the card and the agent passport are signed over.
pub fn jcs_canonicalize(value: &Value) -> Vec<u8> {
    py::json(value).compact(true, false).into_bytes()
}

/// `{"protected", "signature"}` for the card's `signatures`, or None without a key.
pub fn agent_card_signature(app: &Arc<App>, card: &Value) -> Option<Value> {
    todo!("port")
}
