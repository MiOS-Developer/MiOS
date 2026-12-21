// AI-hint: Builds the unsigned agent card that tells other agents what this node offers.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/agentcard_sign.rs, usr/share/mios/ai/v1/agent-card.schema.json
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

pub struct AgentCardInput<'a> {
    pub base: &'a str,
    pub protocol_version: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    pub version: &'a str,
    pub provider_url: &'a str,
    /// The agent registry: name to agent configuration.
    pub registry: &'a Value,
    pub verb_catalog_size: usize,
    /// Scheme name to scheme object.
    pub security_schemes: &'a Value,
    pub require_auth: bool,
    pub reasoning_profile: Option<&'a Value>,
    pub semantic_frame: bool,
}

/// The card in its served key order, which its signature covers. For the signed card use `a2a::build_agent_card`.
pub fn build_agent_card(app: &Arc<App>, input: &AgentCardInput) -> Value {
    todo!("port")
}
