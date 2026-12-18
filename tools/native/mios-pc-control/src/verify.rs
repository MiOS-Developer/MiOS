// AI-hint: The strict `type` read-back verdict (anti-"LIAR" logic): success only when the EXACT sent text is observed.
use crate::json::{s, J};

pub const UIA_VALUE: &str = "uia_value_contains_text";
pub const TITLE: &str = "title_contains_text";
pub const NO_TARGET: &str = "no_verifiable_target";
pub const MISMATCH: &str = "text_mismatch_partial_or_dropped";
/// Kept for the envelope contract: the pre-verdict default of the old script.
pub const NOT_DELIVERED: &str = "text_not_delivered";

pub struct Verdict {
    pub verified: bool,
    pub reason: &'static str,
    pub json: String,
}

fn utf16_len(v: &str) -> usize {
    v.encode_utf16().count()
}

/// First 160 UTF-16 units, as `Substring(0, Min(160, Length))` did.
fn clip160(v: &str) -> String {
    let u: Vec<u16> = v.encode_utf16().take(160).collect();
    String::from_utf16_lossy(&u)
}

/// `val_after` is None when the focused control exposed neither a value nor a text pattern.
pub fn judge(
    text: &str,
    title_before: &str,
    title_after: &str,
    val_after: Option<&str>,
) -> Verdict {
    // `NOT_DELIVERED` is the script's initial reason; every branch below replaces it.
    let (verified, reason) = if val_after.is_some_and(|v| v.contains(text)) {
        (true, UIA_VALUE)
    } else if title_after != title_before && title_after.contains(text) {
        (true, TITLE)
    } else if val_after.is_none() && title_after == title_before {
        (false, NO_TARGET)
    } else {
        (false, MISMATCH)
    };
    let json = J::Obj(vec![
        ("ok", J::Bool(verified)),
        ("verified", J::Bool(verified)),
        ("reason", s(reason)),
        ("chars_sent", J::Int(utf16_len(text) as i64)),
        ("title_before", s(title_before)),
        ("title_after", s(title_after)),
        (
            "focused_text_after",
            s(val_after.map(clip160).unwrap_or_default()),
        ),
    ])
    .render();
    Verdict {
        verified,
        reason,
        json,
    }
}
