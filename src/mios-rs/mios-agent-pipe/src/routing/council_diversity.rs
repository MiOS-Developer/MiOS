// AI-hint: Compares the embeddings of a council's answers before they are merged: near-duplicates are dropped, and when all agree one answer is shipped without the aggregator model.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/council_diversity.py, src/mios-rs/mios-agent-pipe/src/routing/swarm.rs, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs
use crate::app::{App, Part};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

/// How many aggregations came up and how many of them were bypassed.
#[derive(Default)]
pub struct CouncilStats {
    total: AtomicU64,
    bypassed: AtomicU64,
}

impl Part for CouncilStats {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// Record one aggregation opportunity.
pub fn note_aggregator(app: &Arc<App>, bypassed: bool) {
    let stats = app.part::<CouncilStats>();
    stats.total.fetch_add(1, Ordering::Relaxed);
    if bypassed {
        stats.bypassed.fetch_add(1, Ordering::Relaxed);
    }
}

/// The percentage of aggregations bypassed so far, to two decimals.
pub fn bypassed_pct(app: &Arc<App>) -> f64 {
    todo!("port")
}

/// The council agreed, so `node`, its most central answer, stands for all of it.
#[derive(Clone, Debug)]
pub struct Bypass {
    pub node: Value,
    pub mean_similarity: f64,
    pub council_size: usize,
}

/// The nodes to merge, by their `output`, and the bypass if the council agreed (then the nodes are unchanged).
/// The configuration says which gates are on; with none on, or when embedding fails, the nodes come back as given.
/// The caller records the `aggregator_bypass` event.
pub fn apply_council_gates<'a>(
    app: &'a Arc<App>,
    nodes: Vec<Value>,
) -> BoxFuture<'a, (Vec<Value>, Option<Bypass>)> {
    Box::pin(async move { todo!("port") })
}
