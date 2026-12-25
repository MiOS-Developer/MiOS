// AI-hint: Shortens long tool and terminal output for a model: keeps its start and end and says how much was left out between them.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/aci.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs
use crate::py;

fn omitted(kind: &str, count: i64, label: &str) -> String {
    let colon = if label.is_empty() { "" } else { ": " };
    format!(
        "\n…⟪{label}{colon}{count} {kind} OMITTED from the middle — NOT shown. Report ONLY the content shown above and \
         below and say it continues. Do NOT infer, complete, or invent the omitted {kind}, items, PIDs, names, \
         counts, or values.⟫\n"
    )
}

/// `text.splitlines()`: a progress bar's lone carriage return and the other separators end a line too.
fn lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(
            |c| matches!(c, '\n'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'),
        );
        let Some(at) = end else {
            out.push(rest);
            break;
        };
        out.push(&rest[..at]);
        let after = &rest[at..];
        rest = after
            .strip_prefix("\r\n")
            .unwrap_or(&after[after.chars().next().map_or(0, char::len_utf8)..]);
    }
    out
}

/// How many of `limit` come from the start and from the end, and how many of `total` that leaves out.
fn split(total: usize, limit: i64, head_frac: f64) -> Option<(usize, usize, i64)> {
    let total = i64::try_from(total).ok()?;
    if limit <= 0 || total <= limit {
        return None;
    }
    let head = ((limit as f64 * head_frac) as i64).max(1);
    let tail = (limit - head).max(1);
    let left_out = total - head - tail;
    (left_out > 0).then_some((head as usize, tail as usize, left_out))
}

/// `text` within `max_lines`, then within `max_chars` characters; a limit of 0 or less is no limit. `head_frac` is the
/// share of what is kept that comes from the start. The marker for what was left out begins with `label` unless it is empty.
pub fn normalize_output(
    text: &str,
    max_chars: i64,
    max_lines: i64,
    head_frac: f64,
    label: &str,
) -> String {
    let head_frac = head_frac.clamp(0.05, 0.95);
    let mut text = text.to_owned();
    if max_lines > 0 {
        let rows = lines(&text);
        if let Some((head, tail, count)) = split(rows.len(), max_lines, head_frac) {
            text = rows[..head].join("\n")
                + &omitted("lines", count, label)
                + &rows[rows.len() - tail..].join("\n");
        }
    }
    if let Some((head, tail, count)) = split(py::len(&text), max_chars, head_frac) {
        text = py::head(&text, head).trim_end().to_owned()
            + &omitted("characters", count, label)
            + py::tail(&text, tail).trim_start();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_keeps_both_ends() {
        let cut = |what: &str, kind: &str| {
            format!("\n…⟪{what} {kind} OMITTED from the middle — NOT shown. Report ONLY the content shown above and below and say it continues. Do NOT infer, complete, or invent the omitted {kind}, items, PIDs, names, counts, or values.⟫\n")
        };
        let rows = "a\rb\r\nc\u{85}d\ne\n";
        let words = "één twee drie vier";
        let body = format!("HEAD_START{}TAIL_END_ERROR", "x".repeat(5000));
        let halves = "A".repeat(1000) + &"B".repeat(1000);
        let log = |range: std::ops::Range<i32>| {
            let lines: Vec<_> = range.map(|i| format!("line{i}")).collect();
            lines.join("\n")
        };
        for (case, text, max_chars, max_lines, head_frac, label, expected) in [
            (
                "short text",
                "short output",
                1000,
                0,
                0.6,
                "",
                "short output".into(),
            ),
            ("few lines", "a\nb\nc", 1000, 10, 0.6, "", "a\nb\nc".into()),
            ("no limit", "abc", 0, 0, 0.6, "", "abc".into()),
            ("every line fits", rows, 0, 5, 0.6, "cmd", rows.into()),
            (
                "each separator ends a line",
                rows,
                0,
                3,
                0.6,
                "cmd",
                format!("a{}d\ne", cut("cmd: 2", "lines")),
            ),
            (
                "limits count characters",
                words,
                18,
                0,
                0.6,
                "",
                words.into(),
            ),
            (
                "blanks at the cut go",
                words,
                8,
                0,
                0.6,
                "",
                format!("één{}vier", cut("10", "characters")),
            ),
            (
                "a blank that starts the kept end goes",
                "ab cd e",
                4,
                0,
                0.5,
                "",
                format!("ab{}e", cut("3", "characters")),
            ),
            (
                "one character each way at least",
                "abc",
                1,
                0,
                9.0,
                "",
                format!("a{}c", cut("1", "characters")),
            ),
            (
                "an even share",
                "abc",
                2,
                0,
                0.5,
                "",
                format!("a{}c", cut("1", "characters")),
            ),
            (
                "the result at the end stays",
                &body,
                400,
                0,
                0.6,
                "cmd",
                format!(
                    "HEAD_START{}{}{}TAIL_END_ERROR",
                    "x".repeat(230),
                    cut("cmd: 4624", "characters"),
                    "x".repeat(146)
                ),
            ),
            (
                "first and last lines",
                &log(0..200),
                100_000,
                20,
                0.6,
                "",
                log(0..12) + &cut("180", "lines") + &log(192..200),
            ),
            (
                "mostly the start",
                &halves,
                200,
                0,
                0.9,
                "",
                "A".repeat(180) + &cut("1800", "characters") + &"B".repeat(20),
            ),
        ] {
            let got = normalize_output(text, max_chars, max_lines, head_frac, label);
            assert_eq!(got, expected, "{case}");
        }
    }
}
