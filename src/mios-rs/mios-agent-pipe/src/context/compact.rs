// AI-hint: Decides which messages of an over-long conversation are summarised and which are kept word for word.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/compact.py
use crate::app::App;
use serde_json::Value;
use std::sync::Arc;

pub struct CompactionPlan {
    /// Oldest messages, to be folded into a summary.
    pub to_summarize: Vec<Value>,
    pub to_keep: Vec<Value>,
    /// False when the history already fits or nothing can be evicted.
    pub needed: bool,
}

/// System and developer messages are always kept (`keep_system=True`, the only form callers use).
pub fn plan_compaction(
    app: &Arc<App>,
    messages: &[Value],
    budget: i64,
    keep_recent: usize,
) -> CompactionPlan {
    todo!("port")
}
