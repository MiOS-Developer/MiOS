// AI-hint: The Portal's web research applet: a page whose search results arrive as escaped HTML fragments over SSE.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/applet_webresearch.py, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs
use crate::app::App;
use std::sync::Arc;

/// GET /portal/app/webresearch, and its /render and /stream.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
