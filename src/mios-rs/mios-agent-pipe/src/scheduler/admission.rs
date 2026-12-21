// AI-hint: The process-wide dispatch gate a model call holds while it runs, and the parser for per-lane tool limits.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/admission.py, src/mios-rs/mios-agent-pipe/src/scheduler/sched.rs
use crate::{access::authn::DispatchPrio, app::App, scheduler::sched::Permit};
use futures_util::future::BoxFuture;
use std::{collections::HashMap, sync::Arc};

/// `lane:cap,lane:cap` with lower-case lane names; entries that do not parse are skipped.
pub fn parse_lane_caps(spec: &str) -> HashMap<String, i64> {
    todo!("port")
}

/// Held for the length of a dispatch (the body of `async with _priority_gate(...)`). Dropping it returns the
/// permit and restores the dispatch priority variable, so drop it in the task that took it.
pub struct GateGuard {
    /// None when the priority queue is switched off.
    permit: Option<Permit>,
    /// What `ctx::set(DispatchPrio(..))` returned, for `ctx::reset`.
    previous: Option<DispatchPrio>,
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        todo!("port")
    }
}

/// Waits for a permit in priority order, and sets the dispatch priority variable that outgoing requests carry.
pub fn priority_gate<'a>(app: &'a Arc<App>, priority: f64) -> BoxFuture<'a, GateGuard> {
    Box::pin(async move { todo!("port") })
}
