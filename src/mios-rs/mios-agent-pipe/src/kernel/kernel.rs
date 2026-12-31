// AI-hint: Which manager parts the kernel has, as the scheduler status endpoint reports them.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/kernel.py, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs, src/mios-rs/mios-agent-pipe/src/routing/dispatcher.rs
//! Python's `_KERNEL.router` and `_KERNEL.dispatcher` are the modules `routing::router` and `routing::dispatcher`; call those.
use serde_json::{json, Value};

/// Every manager is part of the program, so all of them are always present.
pub fn managers() -> Value {
    json!({"scheduler": true, "memory": true, "context": true, "tools": true, "access": true})
}
