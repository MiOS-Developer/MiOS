// AI-hint: Replaces API keys, e-mail addresses, passwords and other secrets in text with [REDACTED...] marks.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/redact.py, src/mios-rs/mios-agent-pipe/src/memory/pg.rs
use crate::py;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

/// Applied in this order, each to what the ones before it left.
static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (r"\b(sk-[a-zA-Z0-9_-]{32,})\b", "[REDACTED_API_KEY]"),
        (r"\b(hf_[a-zA-Z0-9]{34,})\b", "[REDACTED_API_KEY]"),
        (r"\b(ghp_[a-zA-Z0-9]{36,})\b", "[REDACTED_API_KEY]"),
        (
            r"(?i)\b(Bearer\s+[a-zA-Z0-9\-._~+/]+=*)\b",
            "[REDACTED_API_KEY]",
        ),
        (
            r"\b([a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,})\b",
            "[REDACTED_EMAIL]",
        ),
        (
            r#"(?i)\b(MIOS_[A-Z0-9_]*(?:PASS|SECRET|KEY|TOKEN|AUTH))\s*=\s*['"]?([^'"\s]+)['"]?"#,
            "${1}=[REDACTED_SECRET]",
        ),
        // the password in a connection address
        (
            r"([a-zA-Z0-9+.-]+://[^:\s@]+:)([^@\s]+)(@[^\s]+)",
            "${1}[REDACTED_SECRET]${3}",
        ),
    ]
    .map(|(pattern, mark)| (regex(pattern), mark))
    .into()
});

static NAMED: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?i)\b(api[_-]?key|secret|password|passwd|pass|token|passphrase|access[_-]?key)\s*([:=])\s*['"]?([^\s'"]+)['"]?"#,
    )
});

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// The cleaned text, and whether anything was replaced.
pub fn redact(text: &str) -> (String, bool) {
    let mut text = text.to_owned();
    let mut found = false;
    for (pattern, mark) in RULES.iter() {
        if pattern.is_match(&text) {
            text = pattern.replace_all(&text, *mark).into_owned();
            found = true;
        }
    }
    match named_values(&text) {
        Some(clean) => (clean, true),
        None => (text, found),
    }
}

/// `password: x` and the like, except where the value is already a mark. A mark may have text after it that holds
/// the next name, so the search goes on right behind the name and not behind the value.
fn named_values(text: &str) -> Option<String> {
    let mut out = String::new();
    let (mut kept, mut from) = (0, 0);
    while let Some(found) = NAMED.captures_at(text, from) {
        let (whole, name) = (found.get_match(), &found[1]);
        if found[3].to_ascii_uppercase().starts_with("[REDACTED") {
            from = whole.start() + name.len();
            continue;
        }
        out.push_str(&text[kept..whole.start()]);
        out.push_str(name);
        out.push_str(&found[2]);
        out.push_str("[REDACTED_SECRET]");
        (kept, from) = (whole.end(), whole.end());
    }
    (kept > 0).then(|| out + &text[kept..])
}

/// Clean every text inside a JSON value, but not the names in it, and tell whether that changed anything. A text that
/// holds a JSON object or array is cleaned inside: a mark in place of a value and the quote behind it would leave text
/// that the database refuses as JSON.
pub fn redact_value(value: &mut Value) -> bool {
    match value {
        Value::String(text) => {
            let clean = clean_text(text);
            let changed = clean != *text;
            *text = clean;
            changed
        }
        Value::Array(rows) => rows
            .iter_mut()
            .fold(false, |changed, row| redact_value(row) | changed),
        Value::Object(fields) => fields
            .values_mut()
            .fold(false, |changed, field| redact_value(field) | changed),
        _ => false,
    }
}

fn clean_text(text: &str) -> String {
    if text.trim_start().starts_with(['{', '[']) {
        if let Ok(mut value) = py::loads_ids(text) {
            return match redact_value(&mut value) {
                true => py::dumps(&value),
                false => text.to_owned(),
            };
        }
    }
    redact(text).0
}

#[cfg(test)]
mod tests {
    use super::{redact, redact_value};
    use serde_json::json;

    #[test]
    fn json_stays_json_and_clean_text_stays_as_it_is() {
        for same in [
            json!(r#"{"b": 1,  "a": [2]}"#),
            json!("[0.1,0.25]"),
            json!("{not json"),
            json!(""),
            json!({"password=x": [1, null, true, "plain"]}),
            json!(r#"{"password": "x", "é": "token=[REDACTED_SECRET]"}"#),
        ] {
            let mut value = same.clone();
            assert!(!redact_value(&mut value));
            assert_eq!(value, same);
        }
        for (mut value, clean) in [
            (
                json!(r#" {"é pass=y": ["é pass=x", 1e-7, "{\"k\": \"token=z\"}"]}"#),
                json!(
                    r#"{"\u00e9 pass=y": ["\u00e9 pass=[REDACTED_SECRET]", 1e-07, "{\"k\": \"token=[REDACTED_SECRET]\"}"]}"#
                ),
            ),
            (
                json!({"n": [1, "a@example.com", {"x": "say \"token: hunter2\""}]}),
                json!({"n": [1, "[REDACTED_EMAIL]", {"x": "say \"token:[REDACTED_SECRET]"}]}),
            ),
            // A huge number keeps its digits.
            (
                json!(r#"["pass=x", 123456789012345678901234]"#),
                json!(r#"["pass=[REDACTED_SECRET]", "123456789012345678901234"]"#),
            ),
            (
                json!("[note] password=x"),
                json!("[note] password=[REDACTED_SECRET]"),
            ),
        ] {
            assert!(redact_value(&mut value));
            assert_eq!(value, clean);
        }
    }

    #[test]
    fn secrets_become_the_marks_python_writes() {
        let key = "a".repeat(40);
        for (text, clean) in [
            (
                format!("key sk-ant-{key} end"),
                "key [REDACTED_API_KEY] end",
            ),
            (
                format!("ghp_{key}, hf_{key}"),
                "[REDACTED_API_KEY], [REDACTED_API_KEY]",
            ),
            (
                "authorization: bearer ab.c-d/e==".into(),
                "authorization: [REDACTED_API_KEY]==",
            ),
            (
                "mail jo.e+x@example.org now".into(),
                "mail [REDACTED_EMAIL] now",
            ),
            (
                "export mios_db_pass = 'p w'".into(),
                "export mios_db_pass=[REDACTED_SECRET] w'",
            ),
            (
                "postgresql://u:p:q@h:1/d".into(),
                "postgresql://u:[REDACTED_SECRET]@h:1/d",
            ),
            (
                r#"Password : "x" and pass=y"#.into(),
                "Password:[REDACTED_SECRET] and pass=[REDACTED_SECRET]",
            ),
            (
                "token=[REDACTED_X],secret=z é".into(),
                "token=[REDACTED_X],secret=[REDACTED_SECRET] é",
            ),
            (
                "token = \"[REDACTED_X]\"".into(),
                "token = \"[REDACTED_X]\"",
            ),
        ] {
            assert_eq!(redact(&text).0, clean);
        }
        assert!(!redact("token = [REDACTED_X]").1 && redact("pass:1").1);
        assert_eq!(
            redact("sk-short, compass=n"),
            ("sk-short, compass=n".into(), false)
        );
    }
}
