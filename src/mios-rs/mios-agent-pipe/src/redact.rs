// AI-hint: Replaces API keys, e-mail addresses, passwords and other secrets in text with [REDACTED...] marks.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/redact.py, src/mios-rs/mios-agent-pipe/src/memory/pg.rs
use crate::py;
use regex::{Captures, Match, Regex};
use serde_json::Value;
use std::sync::LazyLock;

/// Applied in this order, each to what the ones before it left. The groups `name` and `equals` stay in front of the
/// mark, `after` behind it.
static RULES: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let any_case = py::ignore_case;
    [
        (r"\bsk-[a-zA-Z0-9_-]{32,}\b".into(), "[REDACTED_API_KEY]"),
        (r"\bhf_[a-zA-Z0-9]{34,}\b".into(), "[REDACTED_API_KEY]"),
        (r"\bghp_[a-zA-Z0-9]{36,}\b".into(), "[REDACTED_API_KEY]"),
        (
            any_case(r"\bBearer\s+[a-zA-Z0-9\-._~+/]+=*\b"),
            "[REDACTED_API_KEY]",
        ),
        (
            r"\b[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}\b".into(),
            "[REDACTED_EMAIL]",
        ),
        (
            any_case(
                r#"\b(?<name>MIOS_[A-Z0-9_]*(?:PASS|SECRET|KEY|TOKEN|AUTH))\s*=\s*['"]?[^'"\s]+['"]?"#,
            ),
            "=[REDACTED_SECRET]",
        ),
        // the password in a connection address
        (
            r"(?<name>[a-zA-Z0-9+.-]+://[^:\s@]+:)[^@\s]+(?<after>@[^\s]+)".into(),
            "[REDACTED_SECRET]",
        ),
        // `password: x` and the like
        (
            any_case(
                r#"\b(?<name>api[_-]?key|secret|password|passwd|pass|token|passphrase|access[_-]?key)\s*(?<equals>[:=])\s*['"]?(?<value>[^\s'"]+)['"]?"#,
            ),
            "[REDACTED_SECRET]",
        ),
    ]
    .map(|(pattern, mark)| (regex(&pattern), mark))
    .into()
});

/// What Rust reads otherwise than Python: marks, joiners and connectors, which end a word there, and four control
/// characters, which are spaces there.
static OTHERWISE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"[\w--[\p{L}\p{N}_]]|(?<space>[\x1c-\x1f])"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// The cleaned text, and whether anything was replaced.
pub fn redact(text: &str) -> (String, bool) {
    let mut text = text.to_owned();
    let mut found = false;
    for (pattern, mark) in RULES.iter() {
        if let Some(clean) = replaced(&text, pattern, mark) {
            (text, found) = (clean, true);
        }
    }
    (text, found)
}

/// `text` with the pattern's matches marked, found in a copy where words and spaces end as in Python. The copy has every
/// character at the same place, and what is kept comes from the text itself.
fn replaced(text: &str, pattern: &Regex, mark: &str) -> Option<String> {
    let read = OTHERWISE.replace_all(text, |c: &Captures| {
        let other = if c.name("space").is_some() { " " } else { "!" };
        other.repeat(c[0].len())
    });
    let mut out = String::new();
    let (mut kept, mut from) = (0, 0);
    while let Some(found) = pattern.captures_at(&read, from) {
        let whole = found.get_match();
        let marked = |value: Match| {
            let value = value.as_str().to_ascii_uppercase();
            value.starts_with("[REDACTED")
        };
        // A mark may have text after it that holds the next name: go on right behind this name, not behind the value.
        if let (Some(name), true) = (found.name("name"), found.name("value").is_some_and(marked)) {
            from = name.end();
            continue;
        }
        let part = |group| found.name(group).map_or("", |m: Match| &text[m.range()]);
        out.push_str(&text[kept..whole.start()]);
        for piece in [part("name"), part("equals"), mark, part("after")] {
            out.push_str(piece);
        }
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

    #[test]
    fn words_and_spaces_end_where_python_ends_them() {
        let key = "aB3_".repeat(9);
        let (warning, joiner) = ("\u{26a0}\u{fe0f}", "\u{200d}");
        for (text, clean) in [
            (
                format!("{warning}password: hunter2 {warning}\u{200d}pass=\u{301}y"),
                format!("{warning}password:[REDACTED_SECRET] {warning}\u{200d}pass=[REDACTED_SECRET]"),
            ),
            (
                format!("{warning}sk-{key}{warning}"),
                format!("{warning}[REDACTED_API_KEY]{warning}"),
            ),
            (
                format!("{warning}ghp_{0} hf_{0}{joiner}", "a1".repeat(20)),
                format!("{warning}[REDACTED_API_KEY] [REDACTED_API_KEY]{joiner}"),
            ),
            (
                format!("{warning}Bearer abc.def-123\u{301}, Bearer\u{1c}abc.def"),
                format!("{warning}[REDACTED_API_KEY]\u{301}, [REDACTED_API_KEY]"),
            ),
            (
                format!("{warning}bob@example.test{warning}"),
                format!("{warning}[REDACTED_EMAIL]{warning}"),
            ),
            (
                format!("x{joiner}token=a \u{6cc}\u{200c}secret=b e\u{301}passwd=c a\u{203f}pass=d \u{24d0}pass=e"),
                format!("x{joiner}token=[REDACTED_SECRET] \u{6cc}\u{200c}secret=[REDACTED_SECRET] e\u{301}passwd=[REDACTED_SECRET] a\u{203f}pass=[REDACTED_SECRET] \u{24d0}pass=[REDACTED_SECRET]"),
            ),
            (
                format!("db://u\u{301}:p@h{warning}"),
                format!("db://u\u{301}:[REDACTED_SECRET]@h{warning}"),
            ),
            (
                "password\u{1c}=\u{1f}hunter2\u{1d}x".into(),
                "password=[REDACTED_SECRET]\u{1d}x".into(),
            ),
            (
                "m\u{131}os_token=a ap\u{131}_key=b ap\u{130}-key=c".into(),
                "m\u{131}os_token=[REDACTED_SECRET] ap\u{131}_key=[REDACTED_SECRET] ap\u{130}-key=[REDACTED_SECRET]".into(),
            ),
            // Letters and digits of any script still join a word.
            ("\u{e9}password=x \u{663}token=y".into(), "\u{e9}password=x \u{663}token=y".into()),
        ] {
            assert_eq!(redact(&text).0, clean);
        }
    }
}
