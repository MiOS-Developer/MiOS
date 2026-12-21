// AI-hint: Tracks which models are loaded and in use on each endpoint, checks host load and graphics memory against their limits, and puts idle heavy engines to sleep.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/vram.py, src/mios-rs/mios-agent-pipe/src/vram_scheduler.rs, src/mios-rs/mios-agent-pipe/src/scheduler/blades.rs, src/mios-rs/mios-agent-pipe/src/psi.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// One call in flight on a model, from `model_active`. Dropping it takes back the count and the reserved memory.
#[must_use]
pub struct ActiveModel {
    app: Arc<App>,
    ep: String,
    model: String,
    est_mb: i64,
}

impl Drop for ActiveModel {
    fn drop(&mut self) {
        todo!("port")
    }
}

/// Python's `_model_active(ep, model, 1, est_mb)`; the matching `-1` call is the drop of the result.
/// Wakes a sleeping engine first. An empty `ep` or `model` counts nothing.
pub fn model_active<'a>(
    app: &'a Arc<App>,
    ep: &'a str,
    model: &'a str,
    est_mb: i64,
) -> BoxFuture<'a, ActiveModel> {
    Box::pin(async move { todo!("port") })
}

/// The host's load and memory, at most a second old, with the kernel's pressure readings under `psi`.
pub fn host_stats_cached(app: &Arc<App>) -> Value {
    todo!("port")
}

/// Whether load or memory is over its admission limit, or the kernel reports critical pressure.
pub fn over_global_ceiling(app: &Arc<App>) -> bool {
    todo!("port")
}

/// `over_global_ceiling` with the limit of the endpoint's own machine; false for another machine.
pub fn over_blade_ceiling(app: &Arc<App>, ep: &str) -> bool {
    todo!("port")
}

/// The graphics memory (MB) a model may be loaded into on `ep`.
pub fn blade_vram_budget(app: &Arc<App>, ep: &str) -> i64 {
    todo!("port")
}

/// Whether `model` is loaded on `ep`; true for an empty model.
pub fn is_warm<'a>(app: &'a Arc<App>, ep: &'a str, model: &'a str) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// The models loaded on `ep`, each `{name, size_vram}` in bytes, at most 1.5 seconds old.
pub fn resident_cached<'a>(app: &'a Arc<App>, ep: &'a str) -> BoxFuture<'a, Vec<Value>> {
    Box::pin(async move { todo!("port") })
}

/// Free memory on `ep` from models nobody uses; true when some was freed.
pub fn reclaim_idle_vram<'a>(
    app: &'a Arc<App>,
    ep: &'a str,
    want_model: &'a str,
    need_mb: i64,
) -> BoxFuture<'a, bool> {
    Box::pin(async move { todo!("port") })
}

/// Unload models that need not stay when a turn starts with too little free graphics memory.
pub fn vram_checkpoint<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// A model name with `:latest` when it has no tag.
pub fn norm_model_tag(name: &str) -> String {
    let name = name.trim();
    if name.contains(':') {
        name.to_owned()
    } else {
        format!("{name}:latest")
    }
}

/// The priority of an agent's lane, lower for an agent that only does research.
pub fn dispatch_priority(app: &Arc<App>, cfg: &Value) -> f64 {
    todo!("port")
}

/// Work out again which machine each registered agent is on. Call it after the agent registry changes. Blocking.
pub fn rebuild_blade_topology(app: &Arc<App>) {
    todo!("port")
}
