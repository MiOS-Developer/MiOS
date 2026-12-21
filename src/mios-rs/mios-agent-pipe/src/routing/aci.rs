// AI-hint: Shortens long tool and terminal output for a model: keeps its start and end and says how much was left out between them.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/aci.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs

/// `text` within `max_lines`, then within `max_chars` characters; a limit of 0 or less is no limit. `head_frac` is the
/// share of what is kept that comes from the start. The marker for what was left out begins with `label` unless it is empty.
pub fn normalize_output(
    text: &str,
    max_chars: i64,
    max_lines: i64,
    head_frac: f64,
    label: &str,
) -> String {
    todo!("port")
}
