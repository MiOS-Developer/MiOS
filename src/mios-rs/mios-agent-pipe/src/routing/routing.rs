// AI-hint: Loads the routing domains and phrase lists, and recognises app launches, typed text and launch follow-ups without asking a model.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/routing.py, src/mios-rs/mios-agent-pipe/src/routing/classify.rs, src/mios-rs/mios-agent-pipe/src/server/registries.rs
use std::sync::Arc;

use serde_json::Value;

use crate::app::{App, Part};

/// The capability domains the server started with. Building it reads the config database and may wait for
/// PostgreSQL, so ask for it once before serving, off the async threads.
pub struct RoutingDomains {
    /// `_ROUTING_DOMAINS`: domain to `{"desc": text, "verbs": [names]}`.
    pub domains: Value,
    /// `_ROUTING_ENABLE`
    pub enabled: bool,
}

impl Part for RoutingDomains {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// The `[routing]` phrase list `key`: lowercased, without duplicates, longest first; empty when it cannot be read.
/// Takes a plain App so that a `Part::build` can call it.
pub fn load_routing_phrases(app: &App, key: &str) -> Vec<String> {
    todo!("port")
}

/// The refined plan (`intent`, `tool`, `args`, `_deterministic`) of an exact launch or type command, else None.
pub fn deterministic_action_route(app: &Arc<App>, user_text: &str) -> Option<Value> {
    todo!("port")
}

/// The refined plan for "try again" or "did it open?" after `last_attempt`
/// (`oscontrol::get_last_launch_attempt`), with `followup_kind`, `matched_phrase` and `last_attempt`.
pub fn match_launch_followup(
    app: &Arc<App>,
    user_text: &str,
    last_attempt: Option<&Value>,
) -> Option<Value> {
    todo!("port")
}
