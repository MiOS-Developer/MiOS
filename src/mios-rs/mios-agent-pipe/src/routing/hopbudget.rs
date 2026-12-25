// AI-hint: Bounds how deep agents may call agents: the depth limit, the Via chain that finds loops, and the fan-out width for an effort level.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/hopbudget.py, src/mios-rs/mios-agent-pipe/src/server/enrich.rs, src/mios-rs/mios-agent-pipe/src/routing/agentreg.rs
use std::num::IntErrorKind;

/// True when one more fan-out would pass the limit; a `max_depth` of 0 or less is no limit.
pub fn depth_exhausted(depth: i64, max_depth: i64) -> bool {
    max_depth > 0 && depth >= max_depth
}

/// `via_chain` with `self_id` added at the end.
pub fn append_via(via_chain: &str, self_id: &str) -> String {
    match (via_chain.trim(), self_id.trim()) {
        (chain, "") => chain.to_owned(),
        ("", id) => id.to_owned(),
        (chain, id) => format!("{chain},{id}"),
    }
}

/// True when `self_id` is in the comma-separated chain already, in any case.
pub fn is_loop(via_chain: &str, self_id: &str) -> bool {
    let id = self_id.trim().to_lowercase();
    !id.is_empty()
        && via_chain
            .split(',')
            .any(|hop| hop.trim().to_lowercase() == id)
}

/// Past every limit, and callers can still add to it: a depth that wrapped would pass the limit.
const DEEPEST: i64 = i32::MAX as i64;

/// The depth in an X-MiOS-Hop header, `DEEPEST` at most; 0 when it is negative or not a whole number.
pub fn seed_depth(hop_header: &str) -> i64 {
    match hop_header.trim().replace('_', "").parse::<i64>() {
        Ok(depth) => depth.clamp(0, DEEPEST),
        // Too deep to count is still deep: it must not start again at 0.
        Err(why) if *why.kind() == IntErrorKind::PosOverflow => DEEPEST,
        Err(_) => 0,
    }
}

/// The fan-out width, 1 to `cap`, for low, medium, high, max, xhigh or a 0..1 score; anything else is `base`.
pub fn effort_width(effort: &str, base: i64, cap: i64) -> usize {
    let cap = cap.max(1);
    let base = base.clamp(1, cap);
    let effort = effort.trim().to_lowercase();
    let width = match effort.as_str() {
        "low" => 1,
        "medium" => base,
        "high" => base.max(cap - 1),
        "max" | "xhigh" => cap,
        score => match score.replace('_', "").parse::<f64>() {
            Ok(score) if score.is_finite() => {
                (1.0 + score * (cap - 1) as f64).round_ties_even() as i64
            }
            _ => base,
        },
    };
    usize::try_from(width.clamp(1, cap)).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hops_are_counted_named_and_limited() {
        for (depth, limit, expected) in [
            (2, 4, false),
            (3, 4, false),
            (4, 4, true),
            (5, 4, true),
            (99, 0, false),
        ] {
            assert_eq!(
                depth_exhausted(depth, limit),
                expected,
                "{depth} of {limit}"
            );
        }
        for (header, depth) in [
            ("3", 3),
            (" 4 ", 4),
            ("+5", 5),
            ("-2", 0),
            ("abc", 0),
            ("", 0),
            ("1.5", 0),
        ] {
            assert_eq!(seed_depth(header), depth, "header {header:?}");
        }
        for huge in ["99999999999999999999", "9223372036854775807"] {
            // One more hop, as the server counts it, must stay past the limit.
            let next = seed_depth(huge).wrapping_add(1);
            assert!(depth_exhausted(next, 4), "header {huge}");
        }

        for (chain, id, expected) in [
            ("", "a", "a"),
            ("a,b", "c", "a,b,c"),
            (" a,b ", " c ", "a,b,c"),
            ("a", "", "a"),
            ("a", " ", "a"),
        ] {
            assert_eq!(append_via(chain, id), expected, "{chain:?} + {id:?}");
        }
        for (chain, id, expected) in [
            ("A,b,C", "c", true),
            ("A, b ,C", "c", true),
            ("a, B", " b", true),
            ("a,b", "z", false),
            ("", "a", false),
            ("a,b", "", false),
            ("a,,b", "", false),
            ("node-10", "node-1", false),
        ] {
            assert_eq!(is_loop(chain, id), expected, "{id:?} in {chain:?}");
        }
    }

    #[test]
    fn effort_scales_the_width_within_the_cap() {
        for (effort, base, cap, width) in [
            ("low", 2, 6, 1),
            ("medium", 2, 6, 2),
            ("High ", 2, 6, 5),
            ("max", 2, 6, 6),
            ("xhigh", 2, 6, 6),
            ("weird", 2, 6, 2),
            ("weird", 3, 6, 3),
            ("", 2, 6, 2),
            ("0.0", 2, 6, 1),
            // 2.5 and 3.5: ties go to the even number.
            ("0.3", 2, 6, 2),
            ("0.5", 2, 6, 4),
            ("1.0", 2, 6, 6),
            ("7", 2, 6, 6),
            ("-3", 2, 6, 1),
            ("nan", 2, 6, 2),
            ("low", 1, 1, 1),
            ("high", 9, 0, 1),
        ] {
            let got = effort_width(effort, base, cap);
            assert_eq!(got, width, "{effort:?} from {base} to {cap}");
        }
    }
}
