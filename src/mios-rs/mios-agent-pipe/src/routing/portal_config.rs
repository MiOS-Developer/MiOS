// AI-hint: The Portal's settings routes: read, check and save the configuration, and report its state.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_config.py, src/mios-rs/mios-agent-pipe/src/routing/portal_settings.rs
use std::sync::Arc;

use crate::app::App;

/// `/portal/config` and `/portal/config/status`; `portal::router` includes it.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
