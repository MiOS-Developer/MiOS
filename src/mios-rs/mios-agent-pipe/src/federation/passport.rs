// AI-hint: Builds the Open Agent Passport document from the configuration and signs it when a key is set.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/passport.py, usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

/// Signed when a signing key is configured, otherwise marked unsigned.
pub fn build_agent_passport(app: &Arc<App>) -> Value {
    todo!("port")
}
