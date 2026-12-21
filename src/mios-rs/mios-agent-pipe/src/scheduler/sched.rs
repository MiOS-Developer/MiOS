// AI-hint: The priority-ordered concurrency gate, turn priority scoring, and the lane choices made from an agent's configuration.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/sched.py, src/mios-rs/mios-agent-pipe/src/scheduler/admission.rs, src/mios-rs/mios-agent-pipe/src/routing/agent_call.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// A bounded gate that serves the highest priority first, then the oldest. `app.part::<PriorityGate>()` is the
/// process-wide one (server.py's `_GLOBAL_PRIORITY_GATE`).
pub struct PriorityGate {
    cap: usize,
    starvation_s: f64,
    tenant_cap: usize,
}

impl Part for PriorityGate {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

/// One permit of a `PriorityGate`. Dropping it is Python's `release()`: the next waiter gets it.
pub struct Permit {
    gate: Arc<PriorityGate>,
    tenant: Option<String>,
}

impl Drop for Permit {
    fn drop(&mut self) {
        todo!("port")
    }
}

impl PriorityGate {
    /// A waiter older than `starvation_s` goes first (0 turns that off); `tenant_cap` 0 means no limit per tenant.
    pub fn new(permits: i64, starvation_s: f64, tenant_cap: i64) -> PriorityGate {
        todo!("port")
    }

    /// Dropping the future gives up the place in the queue. `tenant` None is never limited.
    pub fn acquire(
        self: &Arc<Self>,
        priority: f64,
        tenant: Option<String>,
    ) -> BoxFuture<'static, Permit> {
        let gate = self.clone();
        Box::pin(async move { todo!("port") })
    }

    /// The priority of the waiter that would be served next.
    pub fn head_priority(&self) -> Option<f64> {
        todo!("port")
    }

    /// `{"cap", "available", "in_flight", "queued", "head_priority"}`.
    pub fn stats(&self) -> Value {
        todo!("port")
    }
}

/// The most tools a worker on this lane is given; 0 is all of them.
pub fn lane_tool_cap(app: &Arc<App>, lane: &str) -> i64 {
    todo!("port")
}

/// Computes `Settings`' autonomous priority, so it must not read `Settings` itself.
pub fn resolve_autonomous_priority(app: &App) -> f64 {
    todo!("port")
}

/// The light engine this agent may run on instead of its own endpoint; None keeps its own.
pub fn agent_offload_engine(app: &Arc<App>, cfg: &Value) -> Option<String> {
    todo!("port")
}

/// The turn's priority: the `score` of Python's result, the only part its callers read.
pub fn sched_priority(app: &Arc<App>, refined: Option<&Value>) -> f64 {
    todo!("port")
}

/// Which lane semaphore an agent's calls share.
pub fn lane_sem_key(app: &Arc<App>, cfg: &Value) -> String {
    todo!("port")
}
