// AI-hint: Signs a phone or computer in to the Portal without a password, by a number the person enters where they are signed in, and lists their signed-in devices.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/devices.py, src/mios-rs/mios-agent-pipe/src/auth.rs, src/mios-rs/mios-agent-pipe/src/shared_login.rs
use crate::app::App;
use std::sync::Arc;

/// Holds the number and the secret of a device that waits; `auth::own_cookie` gives its full name.
pub const COOKIE: &str = "mios_device";

/// Python's `device_router`: /portal/device and /portal/devices.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
