// AI-hint: The Portal's full-screen browser desktop: its page, desktop picker and refusals, the glass on-screen keyboard script, and the owner-only sign-in to this machine's Guacamole.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py, src/mios-rs/mios-agent-pipe/src/routing/portal_guacamole.rs
use crate::app::App;
use std::sync::Arc;

/// GET /portal/desktop and GET /portal/osk.js.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
