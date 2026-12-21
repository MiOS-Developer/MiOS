// AI-hint: Serves the public health routes: per-agent endpoint probes with failover chains, live scheduler state, and the capability rollup.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/clusterhealth.py, usr/lib/mios/agent-pipe/server.py
use crate::app::App;
use std::sync::Arc;

/// GET /v1/cluster/health, /v1/scheduler and /health. The first and last include the `psi` block
/// that server.py adds by wrapping this module's functions.
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
