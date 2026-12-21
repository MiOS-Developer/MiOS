// AI-hint: Checks on a finished answer: whether it says nothing, and whether it claims tool output or names that no source shows.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop_step.py, src/mios-rs/mios-agent-pipe/src/routing/native_loop.rs, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use crate::{app::App, kernel::config::cfg_num};
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};

/// True for an empty answer and for one that only says it has no information.
pub fn is_punt(out: &str) -> bool {
    todo!("port")
}

/// A section with fewer names than this is not judged.
pub fn antifab_min_entities(app: &Arc<App>) -> i64 {
    cfg_num(app, &Value::Null, "MIOS_VERITY_ANTIFAB_MIN_ENTITIES", "", 3)
}

/// The share of a section's names that the sources must contain.
pub fn antifab_ground_min(app: &Arc<App>) -> f64 {
    cfg_num(
        app,
        &Value::Null,
        "MIOS_VERITY_ANTIFAB_GROUND_MIN",
        "",
        0.34,
    )
}

/// The answer without tool evidence the model made up. With `surfaced_raw_evidence`, blocks that match a
/// role "tool" message of `messages` (Python's `m2`, a JSON array) stay. Unchanged when `enable` is false.
pub fn guard_fabricated_execution(
    ans: &str,
    surfaced_raw_evidence: bool,
    messages: &Value,
    enable: bool,
) -> String {
    todo!("port")
}

/// Case-folded, with every run of non-word characters as one space.
pub fn norm(s: &str) -> String {
    todo!("port")
}

/// Hosts, tokens with a digit, and capitalised words.
pub fn entity_tokens(text: &str) -> HashSet<String> {
    todo!("port")
}
