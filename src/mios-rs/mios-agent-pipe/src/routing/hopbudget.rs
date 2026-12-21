// AI-hint: Bounds how deep agents may call agents: the depth limit, the Via chain that finds loops, and the fan-out width for an effort level.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/hopbudget.py, src/mios-rs/mios-agent-pipe/src/server/enrich.rs, src/mios-rs/mios-agent-pipe/src/routing/agentreg.rs

/// True when one more fan-out would pass the limit; a `max_depth` of 0 or less is no limit.
pub fn depth_exhausted(depth: i64, max_depth: i64) -> bool {
    max_depth > 0 && depth >= max_depth
}

/// `via_chain` with `self_id` added at the end.
pub fn append_via(via_chain: &str, self_id: &str) -> String {
    todo!("port")
}

/// True when `self_id` is in the comma-separated chain already, in any case.
pub fn is_loop(via_chain: &str, self_id: &str) -> bool {
    todo!("port")
}

/// The depth in an X-MiOS-Hop header; 0 when it is negative or not a whole number.
pub fn seed_depth(hop_header: &str) -> i64 {
    todo!("port")
}

/// The fan-out width, 1 to `cap`, for low, medium, high, max, xhigh or a 0..1 score; anything else is `base`.
pub fn effort_width(effort: &str, base: i64, cap: i64) -> usize {
    todo!("port")
}
