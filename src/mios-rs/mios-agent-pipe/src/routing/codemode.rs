// AI-hint: The two checks in front of code mode: whether the deployment turned it on, and whether the sandbox that must run the code is available.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/codemode.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs, usr/libexec/mios/mios-coderun-codemode
use crate::{app::App, kernel::config::is_on, py};
use serde_json::Value;
use std::sync::Arc;

/// `[code_mode].enable`, off by default.
pub fn is_enabled(code_mode: &Value) -> bool {
    match code_mode.get("enable") {
        None => false,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(value) => is_on(&py::str(value)),
    }
}

/// Err says why model code must not run: no podman on this App's PATH. `migration` is the `[migration]` table;
/// only a false-like `codemode_require_sandbox` in it turns the check off.
pub fn sandbox_gate(app: &Arc<App>, migration: &Value) -> Result<(), String> {
    todo!("port")
}
