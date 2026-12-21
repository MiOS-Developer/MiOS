// AI-hint: The dock's pinned apps, one ordered list per person in the login database the machines share; a write names the version it changes.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py, src/mios-rs/mios-agent-pipe/src/shared_login.rs, usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/mios.toml [shared_login].additions
use crate::app::App;
use std::sync::Arc;

pub const PATH: &str = "/portal/dock-pins";

pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
