// AI-hint: Sorts requests into interactive and best-effort work and decides which may be dropped when the machine is over its limit.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/scheduler/slo.py, src/mios-rs/mios-agent-pipe/src/vram_scheduler.rs, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs
use crate::{
    app::{App, Part},
    kernel::config::toml_section,
    py,
};
use std::sync::Arc;

pub const BEST_EFFORT: &str = "best_effort";
pub const INTERACTIVE: &str = "interactive";

/// Whether the `[slo]` priority a turn is given by default reaches the one interactive work needs.
struct Slo {
    default_is_interactive: bool,
}

impl Part for Slo {
    fn build(app: &App) -> Self {
        let slo = toml_section(app, "slo");
        let priority = |key: &str| {
            let set = slo.get(key).map_or(Some(7.0), py::float);
            set.unwrap_or_else(|| {
                crate::warning!("[slo].{key} is not a number; using 7");
                7.0
            })
        };
        Slo {
            default_is_interactive: priority("default_priority")
                >= priority("interactive_priority"),
        }
    }
}

/// `BEST_EFFORT` or `INTERACTIVE`, from the `[slo]` priorities.
pub fn classify(app: &Arc<App>, foreground: bool) -> &'static str {
    if foreground && app.part::<Slo>().default_is_interactive {
        INTERACTIVE
    } else {
        BEST_EFFORT
    }
}

pub fn should_shed(slo_class: &str, over_ceiling: bool) -> bool {
    slo_class != INTERACTIVE && over_ceiling
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_background_work_is_shed_unless_the_floor_is_raised() {
        let app = App::for_test("", &[]);
        assert_eq!(classify(&app, true), INTERACTIVE);
        assert_eq!(classify(&app, false), BEST_EFFORT);
        let raised = App::for_test(
            "[slo]\ndefault_priority = 5\ninteractive_priority = 7.0",
            &[],
        );
        assert_eq!(classify(&raised, true), BEST_EFFORT);
        let lowered = App::for_test("[slo]\ndefault_priority = 5\ninteractive_priority = 4", &[]);
        assert_eq!(classify(&lowered, true), INTERACTIVE);
        assert!(should_shed(BEST_EFFORT, true) && !should_shed(BEST_EFFORT, false));
        assert!(!should_shed(INTERACTIVE, true));
    }
}
