// AI-hint: The machines of the fleet as [blades.<name>] describes them: this one's name and role, each one's graphics memory and load limit, and which machine an endpoint is on.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/blades.py, src/mios-rs/mios-agent-pipe/src/scheduler/vram.rs, src/mios-rs/mios-agent-pipe/src/routing/participant_display.rs
use crate::app::App;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

/// What `machines` found, for the headings of MiOS AI.
#[derive(Clone, Debug, PartialEq)]
pub struct Machines {
    /// `{arch, type, machine}`; `type` is null when no role has a label.
    pub this: Value,
    /// The same for every `[blades.<name>]` table, by name.
    pub others: Value,
    /// The id of this machine's `[[remote.sessions.roles]]` row, or "".
    pub role: String,
}

/// What one machine can hold.
#[derive(Clone, Debug, PartialEq)]
pub struct Capacity {
    pub vram_budget_mb: i64,
    /// None means the global load limit.
    pub load_ceil: Option<f64>,
}

/// MIOS_IDENTITY_HOSTNAME, else `[identity].hostname`, else the system's host name; "" when none can be read.
pub fn local_blade_name(app: &Arc<App>) -> String {
    todo!("port")
}

/// The first call runs a command that can take seconds, so call it off the async threads.
pub fn machines(app: &Arc<App>) -> Machines {
    todo!("port")
}

/// This machine with the given limits, then every `[blades.<name>]` table over it.
pub fn load_blade_pool(
    app: &Arc<App>,
    local_blade: &str,
    local_vram_budget_mb: i64,
    local_load_ceil: Option<f64>,
) -> HashMap<String, Capacity> {
    todo!("port")
}

/// The machine of each registry entry's endpoint, by `vram_scheduler::endpoint_key`.
pub fn endpoint_blade_map(registry: &Value, local_blade: &str) -> HashMap<String, String> {
    todo!("port")
}

/// An unknown endpoint is on this machine.
pub fn blade_for_endpoint(
    ep_blade_map: &HashMap<String, String>,
    ep: &str,
    local_blade: &str,
) -> String {
    todo!("port")
}

/// An unknown machine, or one with a budget of 0, gets the local budget.
pub fn blade_vram_budget(
    blade_pool: &HashMap<String, Capacity>,
    blade_name: &str,
    local_vram_budget_mb: i64,
) -> i64 {
    blade_pool
        .get(blade_name)
        .map(|blade| blade.vram_budget_mb)
        .filter(|mb| *mb != 0)
        .unwrap_or(local_vram_budget_mb)
}
