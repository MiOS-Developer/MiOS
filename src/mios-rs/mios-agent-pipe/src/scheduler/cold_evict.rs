// AI-hint: Writes evicted knowledge rows to a compressed file before deleting them from the database.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/cold_evict.py, src/mios-rs/mios-agent-pipe/src/scheduler/evict.rs, src/mios-rs/mios-agent-pipe/src/memory/knowledge.rs
use crate::app::App;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::sync::Arc;

/// Carries out a plan from `evict::plan_sweep`. Returns `{"exported": count, "dest": path}`, 0 and "" when nothing
/// was removed; on an error no row has been deleted unless the delete itself failed.
pub fn cold_sweep<'a>(
    app: &'a Arc<App>,
    plan: &'a Value,
    table: &'a str,
    dest_dir: &'a str,
    zstd_level: i64,
) -> BoxFuture<'a, Result<Value, String>> {
    Box::pin(async move { todo!("port") })
}
