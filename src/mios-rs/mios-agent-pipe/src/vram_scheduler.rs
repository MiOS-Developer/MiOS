// AI-hint: Decides when a model call may start: a limit on calls per lane and per endpoint, and a bounded wait for host load and graphics memory.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/vram_scheduler.py, src/mios-rs/mios-agent-pipe/src/scheduler/vram.rs, src/mios-rs/mios-agent-pipe/src/scheduler/slo.rs
use crate::{
    app::{App, Part},
    kernel::config::{env_set, Config},
    py,
};
use futures_util::future::BoxFuture;
use std::{
    collections::HashMap,
    sync::{atomic::AtomicUsize, Arc},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The `[dispatch]` settings this module reads for itself and others; the environment wins.
pub struct DispatchKnobs {
    pub nodes_research_only: bool,
    pub vram_reclaim_idle: bool,
    /// By lane, with a `_default`.
    pub lane_priority: HashMap<String, f64>,
}

impl Part for DispatchKnobs {
    fn build(app: &App) -> Self {
        let config = app.part::<Config>();
        let read = |env: &str, key: &str, default: &str| {
            env_set(app, env)
                .or_else(|| config.dispatch.get(key).map(py::str))
                .unwrap_or_else(|| default.to_owned())
        };
        let word = |env, key, default| read(env, key, default).trim().to_lowercase();
        DispatchKnobs {
            nodes_research_only: matches!(
                word("MIOS_NODES_RESEARCH_ONLY", "nodes_research_only", "false").as_str(),
                "1" | "true" | "yes"
            ),
            vram_reclaim_idle: !matches!(
                word("MIOS_VRAM_RECLAIM_IDLE", "vram_reclaim_idle", "true").as_str(),
                "0" | "false" | "no" | "off"
            ),
            lane_priority: parse_lane_priority(&read(
                "MIOS_LANE_PRIORITY",
                "lane_priority",
                "gpu:8,cpu:7,accelerator:6,igpu:3,mobile:2,_default:5",
            )),
        }
    }
}

fn parse_lane_priority(text: &str) -> HashMap<String, f64> {
    let mut out = HashMap::from([("_default".to_owned(), 5.0)]);
    for (lane, priority) in text.split(',').filter_map(|part| part.split_once(':')) {
        if let Ok(priority) = priority.trim().parse() {
            out.insert(lane.trim().to_lowercase(), priority);
        }
    }
    out
}

/// A limit on calls at the same time that can also tell how many are waiting.
pub struct Gate {
    permits: Arc<Semaphore>,
    waiting: AtomicUsize,
}

impl Gate {
    /// `async with gate`: the place is given back when the result is dropped.
    pub fn acquire(self: &Arc<Self>) -> BoxFuture<'static, OwnedSemaphorePermit> {
        todo!("port")
    }
    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }
    pub fn queued(&self) -> usize {
        self.waiting.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// The gate of one hardware lane, engine or node; "" means "gpu".
pub fn lane_sem(app: &Arc<App>, key: &str) -> Arc<Gate> {
    todo!("port")
}

/// Every lane gate made so far, sorted by lane (Python's `_LANE_SEMS`).
pub fn lane_sems(app: &Arc<App>) -> Vec<(String, Arc<Gate>)> {
    todo!("port")
}

/// The gate of the inference server at `ep`, shared by all URLs with the same `endpoint_key`.
pub fn endpoint_sem(app: &Arc<App>, ep: &str) -> Arc<Gate> {
    todo!("port")
}

/// The `host:port` of a URL, or the text after the scheme when there is no host.
pub fn endpoint_key(ep: &str) -> String {
    let rest = ep.split_once("://").map_or(ep, |(_, rest)| rest);
    match rest.split_once('/') {
        Some((host, _)) if !host.is_empty() => host.to_owned(),
        _ => rest.to_owned(),
    }
}

/// The call was refused because the host is busy; it holds the service class. The caller drops that node.
#[derive(Clone, Debug, PartialEq)]
pub struct SloShed(pub String);

/// Wait until a call to `model` on `ep` fits the host's load and graphics memory, up to the configured
/// time, then let it go ahead. A foreground call is never refused. `est_mb` 0 means unknown.
pub fn admit<'a>(
    app: &'a Arc<App>,
    ep: &'a str,
    model: &'a str,
    priority: f64,
    est_mb: i64,
    foreground: bool,
) -> BoxFuture<'a, Result<(), SloShed>> {
    Box::pin(async move { todo!("port") })
}
