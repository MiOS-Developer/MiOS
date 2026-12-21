// AI-hint: What the Portal's Settings page reads: the settings in use without secrets, their mark, and the shipped defaults.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py, src/mios-rs/mios-agent-pipe/src/routing/portal_config.rs
use std::sync::Arc;

use axum::{http::HeaderMap, response::Response};

use crate::app::App;

pub const CHANGED_MEANWHILE: &str =
    "The settings changed while this was being saved; nothing was written.";

/// The settings in use as TOML without their secrets, and their mark (the quoted ETag).
/// Reads files: not for the async threads.
pub fn in_use(app: &Arc<App>) -> Result<(String, String), String> {
    todo!("port")
}

/// The answer to `GET /portal/config?about=1`. Reads files: not for the async threads.
pub fn about_response(app: &Arc<App>, headers: &HeaderMap) -> Response {
    todo!("port")
}
