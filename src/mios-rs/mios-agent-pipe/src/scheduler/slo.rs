// AI-hint: Sorts requests into interactive and best-effort work and decides which may be dropped when the machine is over its limit.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/slo.py, src/mios-rs/mios-agent-pipe/src/vram_scheduler.rs, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs
use crate::app::App;
use std::sync::Arc;

pub const BEST_EFFORT: &str = "best_effort";
pub const INTERACTIVE: &str = "interactive";

/// `BEST_EFFORT` or `INTERACTIVE`, from the `[slo]` priorities.
pub fn classify(app: &Arc<App>, foreground: bool) -> &'static str {
    todo!("port")
}

pub fn should_shed(slo_class: &str, over_ceiling: bool) -> bool {
    slo_class != INTERACTIVE && over_ceiling
}
