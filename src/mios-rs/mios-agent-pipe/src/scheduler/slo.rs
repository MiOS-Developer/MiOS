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
        for (slo, foreground) in [
            ("", INTERACTIVE),
            (
                "default_priority = 5\ninteractive_priority = 7.0",
                BEST_EFFORT,
            ),
            (
                "default_priority = 5\ninteractive_priority = 4",
                INTERACTIVE,
            ),
            // The floor falls back to 7.
            (
                "default_priority = 6\ninteractive_priority = 'x'",
                BEST_EFFORT,
            ),
        ] {
            let app = App::for_test(&format!("[slo]\n{slo}"), &[]);
            assert_eq!(classify(&app, true), foreground, "{slo}");
            assert_eq!(classify(&app, false), BEST_EFFORT, "background: {slo}");
        }
        for (class, over_ceiling, shed) in [
            (BEST_EFFORT, true, true),
            (BEST_EFFORT, false, false),
            (INTERACTIVE, true, false),
            (INTERACTIVE, false, false),
        ] {
            assert_eq!(
                should_shed(class, over_ceiling),
                shed,
                "{class} {over_ceiling}"
            );
        }
    }
}
