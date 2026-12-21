// AI-hint: Decides which remote desktops the Portal may open in the browser: the roles a peer can serve, the connections this host's Guacamole has, and the links to them.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py, src/mios-rs/mios-agent-pipe/src/routing/portal_home.rs
use crate::app::App;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};

/// The held roles this host can serve in the browser; a Windows peer keeps only its native ones.
pub fn guacamole_target_roles(catalogue: &Value, host: &Value, held: &[String]) -> Vec<String> {
    todo!("port")
}

/// (connection id, data source) pairs from the secret-free catalog under `runtime_root` ("/run" on a host).
pub fn guacamole_bindings(
    app: &Arc<App>,
    merged: &Value,
    runtime_root: &str,
) -> HashSet<(String, String)> {
    todo!("port")
}

/// The address of a Linux peer's own Portal for its private desktop, or "" when it does not apply.
pub fn private_browser_host_portal(target: &Value, host: &Value, facts: &Value) -> String {
    todo!("port")
}

/// False for a browser row whose connection is not in `bindings`; true for every other transport.
pub fn guacamole_target_available(target: &Value, bindings: &HashSet<(String, String)>) -> bool {
    todo!("port")
}

/// The Portal's full-screen page for a local browser stream, or "".
pub fn portal_desktop_href(target: &Value) -> String {
    todo!("port")
}
