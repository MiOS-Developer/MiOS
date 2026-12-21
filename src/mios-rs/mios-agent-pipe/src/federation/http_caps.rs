// AI-hint: Read-only routes that describe the server (verbs, tools, resources, capabilities, peers, models, cost, traces, prompts), plus the skill, deliberation, graph lookup and embeddings endpoints.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/http_caps.py, src/mios-rs/mios-agent-pipe/src/lifecycle/capreg.rs, src/mios-rs/mios-agent-pipe/src/routing/skills.rs
use crate::app::App;
use std::sync::Arc;

pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
