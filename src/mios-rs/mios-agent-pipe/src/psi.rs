// AI-hint: Samples the kernel's pressure stall information (CPU, memory, I/O), decides with hysteresis when requests must be shed, and announces throttling to event subscribers.
// AI-related: usr/lib/mios/agent-pipe/mios_psi.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs, src/mios-rs/mios-agent-pipe/src/events.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// The worst resource of one sample; None when nothing is stalled.
#[derive(Clone, Debug, PartialEq)]
pub struct PsiSample {
    pub highest_resource: Option<&'static str>,
    pub highest_avg10: f64,
}

/// `get_psi_monitor()` is `app.part::<PsiSampler>()`.
/// With an unset or invalid `[psi]` it never reports pressure, and `start` returns the error.
pub struct PsiSampler {}

impl Part for PsiSampler {
    fn build(app: &App) -> Self {
        todo!("port")
    }
}

impl PsiSampler {
    /// Sampling is enabled and this host has pressure files.
    pub fn available(&self) -> bool {
        todo!("port")
    }

    /// "NORMAL", "WARNING" or "CRITICAL".
    pub fn current_level(&self) -> &'static str {
        todo!("port")
    }

    /// The last sample; takes one when there is none yet.
    pub fn latest_metrics(&self) -> PsiSample {
        todo!("port")
    }

    pub fn is_critical(&self) -> bool {
        todo!("port")
    }

    /// Why requests are shed now; None below critical pressure.
    pub fn get_shed_reason(&self) -> Option<String> {
        todo!("port")
    }

    /// The JSON body of `/v1/system/psi`.
    pub fn get_metrics_dict(&self) -> Value {
        todo!("port")
    }
}

/// `[psi].throttle_status` as configured. Read it once at start, where an error must stop the
/// server; the caller replaces anything but 429 and 503 with 429.
pub fn throttle_status(app: &Arc<App>) -> Result<i64, String> {
    todo!("port")
}

/// Take a first sample and start the sampling task, once. Throttling changes, and every sample
/// while throttled, go to the event hub (server.py's `_signal_inference_throttling`).
/// An error means `[psi]` is unset or invalid and must stop the server.
pub fn start<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move { todo!("port") })
}

/// Cancel the sampling task and wait for it to end.
pub fn stop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}
