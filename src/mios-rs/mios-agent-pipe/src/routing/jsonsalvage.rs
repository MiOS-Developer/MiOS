// AI-hint: Reads the JSON object out of a small model's answer, repairing the usual mistakes (comments, trailing commas, missing brackets).
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/jsonsalvage.py
use crate::py;
use regex::{Captures, Regex};
use serde_json::{map::Entry, Map, Value};
use std::{borrow::Cow, sync::LazyLock};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// JSON text with each half of a surrogate pair as U+FFFD. A client that cuts a text inside an emoji sends such a half; no
/// Rust string holds it, and refusing the whole document for it would lose the rest.
pub fn whole_characters(json: &str) -> Cow<'_, str> {
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"\\\\|\\u[dD][89abAB][[:xdigit:]]{2}\\u[dD][c-fC-F][[:xdigit:]]{2}|(\\u[dD][89a-fA-F][[:xdigit:]]{2})",
        )
    });
    ESCAPE.replace_all(json, |found: &Captures| {
        let half = found.get(1).is_some();
        if half { r"\ufffd" } else { &found[0] }.to_owned()
    })
}

/// Whether JSON text holds half a surrogate pair. Python keeps such a half and then cannot send it to any command.
pub fn has_half_character(json: &str) -> bool {
    whole_characters(json) != json
}

/// The object found in `content`, always a `Value::Object`; None when nothing can be saved.
pub fn loads_lenient(content: &str) -> Option<Value> {
    if content.is_empty() {
        return None;
    }
    let content = whole_characters(content);
    let content = content.as_ref();
    let base = match (content.find('{'), content.rfind('}')) {
        (Some(open), Some(close)) if open < close => &content[open..=close],
        _ => content,
    };
    let known = fields(base);
    let Some(mut object) = object(base).or_else(|| repaired(base)) else {
        return (!known.is_empty()).then_some(Value::Object(known));
    };
    for (key, value) in known {
        if let Entry::Vacant(missing) = object.entry(key) {
            missing.insert(value);
        }
    }
    Some(Value::Object(object))
}

fn object(text: &str) -> Option<Map<String, Value>> {
    parsed(text)?.as_object_mut().map(std::mem::take)
}

/// A whole number too large for a `Value` becomes the text of its digits: rounded, it would name another window or file.
fn parsed(text: &str) -> Option<Value> {
    static LONG: LazyLock<Regex> = LazyLock::new(|| regex("[0-9]{19}"));
    let zeros = &py::whole_zeros(text);
    if LONG.is_match(zeros) {
        return py::loads_ids(zeros).ok();
    }
    serde_json::from_str(zeros)
        .ok()
        .or_else(|| py::loads(text).ok())
}

/// `text` with its brackets closed: the lists first, then the objects.
fn closed(text: &str) -> String {
    let open = |up: char, down: char| {
        text.matches(up)
            .count()
            .saturating_sub(text.matches(down).count())
    };
    text.to_owned() + &"]".repeat(open('[', ']')) + &"}".repeat(open('{', '}'))
}

fn repaired(base: &str) -> Option<Map<String, Value>> {
    static REPAIRS: LazyLock<[(Regex, &str); 7]> = LazyLock::new(|| {
        [
            (r"(?s)/\*.*?\*/", ""),
            (r"(?m)//.*$", ""),
            (r"\bTrue\b", "true"),
            (r"\bFalse\b", "false"),
            (r"\b(?:None|NaN|Undefined|undefined)\b", "null"),
            (r":\s*([,}\]])", ": null$1"),
            (r",\s*([}\]])", "$1"),
        ]
        .map(|(pattern, with)| (regex(pattern), with))
    });
    let mut text = base.to_owned();
    for (pattern, with) in REPAIRS.iter() {
        text = pattern.replace_all(&text, *with).into_owned();
    }
    object(&text)
        .or_else(|| object(&closed(&text)))
        .or_else(|| object(&closed(before_error(&text)?)))
}

/// The text up to the last field that ended before the parser gave up.
fn before_error(text: &str) -> Option<&str> {
    let why = serde_json::from_str::<Value>(text).err()?;
    let line_start: usize = text
        .split_inclusive('\n')
        .take(why.line().saturating_sub(1))
        .map(str::len)
        .sum();
    let read = line_start + why.column();
    let head = if why.is_eof() {
        &text[..open_string(text).unwrap_or(text.len())]
    } else {
        // The position is just past the byte that was refused, or past the four after a bad \u, which can end inside a
        // character.
        let end = (0..read).rev().find(|at| text.is_char_boundary(*at))?;
        let head = &text[..end];
        let escape = head.rfind("\\u").filter(|at| head.len() - at < 6);
        &head[..escape.unwrap_or(head.len())]
    };
    let cut = head.rfind([',', '{']).filter(|at| *at > 0)?;
    Some(head[..cut].trim_end().trim_end_matches(','))
}

/// Where the string starts that `text` ends inside of.
fn open_string(text: &str) -> Option<usize> {
    let (mut start, mut escaped) = (None, false);
    for (at, byte) in text.bytes().enumerate() {
        match (byte, start) {
            _ if escaped => escaped = false,
            (b'\\', Some(_)) => escaped = true,
            (b'"', Some(_)) => start = None,
            (b'"', None) => start = Some(at),
            _ => {}
        }
    }
    start
}

/// Every `"name": value` at any depth whose value is a flat list or a scalar.
fn fields(base: &str) -> Map<String, Value> {
    static LISTS: LazyLock<Regex> =
        LazyLock::new(|| regex(r#""([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*(\[[^\[\]]*\])"#));
    static SCALARS: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r#""([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*("(?:[^"\\]|\\.)*"|true|false|null|-?\d+(?:\.\d+)?)"#,
        )
    });
    let mut found = Map::new();
    for (_, [key, list]) in LISTS.captures_iter(base).map(|c| c.extract()) {
        if let Some(list) = parsed(list) {
            found.insert(key.to_owned(), list);
        }
    }
    for (_, [key, scalar]) in SCALARS.captures_iter(base).map(|c| c.extract()) {
        if !found.contains_key(key) {
            if let Some(scalar) = parsed(scalar) {
                found.insert(key.to_owned(), scalar);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each answer with what the Python gives for it, as JSON.
    const CASES: [(&str, &str); 34] = [
        (r#"{"a": {"x": -0}}"#, r#"{"a": {"x": 0}, "x": 0}"#),
        (
            r#"{"args": {"q": {"k": -0}, "l": [-0]}, "why" oops "z": -0}"#,
            r#"{"args": {"q": {"k": 0}, "l": [0]}, "l": [0], "k": 0, "z": 0}"#,
        ),
        (
            "{\"a\": [[1]], \"b\": [\"x\", \"\\u00\u{2028}e9\"]}",
            r#"{"a": [[1]], "b": ["x"]}"#,
        ),
        (
            r#"{"args": {"q": {"k": 1}}, "path": "C:\us, {x}"}"#,
            r#"{"args": {"q": {"k": 1}}, "k": 1}"#,
        ),
        (
            r#"{"a": 1, "b": "two", "c": true, "d": null}"#,
            r#"{"a": 1, "b": "two", "c": true, "d": null}"#,
        ),
        (r#"{}"#, r#"{}"#),
        (
            r#"{"a": "/x\ud800b", "b": "\ud83d\ude00 \uDE00", "c": "\\ud800"}"#,
            r#"{"a": "/x\ufffdb", "b": "\ud83d\ude00 \ufffd", "c": "\\ud800"}"#,
        ),
        (r#"{"a": {"b": 9}, "b": 1}"#, r#"{"a": {"b": 9}, "b": 1}"#),
        (r#"{"a": {"x": 1}}"#, r#"{"a": {"x": 1}, "x": 1}"#),
        (r#"{"a": 1, "a": 2}"#, r#"{"a": 2}"#),
        (r#""#, r#"null"#),
        ("   \n\t ", r#"null"#),
        (r#"just some words"#, r#"null"#),
        (r#"{ this is : not json at all }"#, r#"null"#),
        (r#"[1, 2, 3]"#, r#"null"#),
        (r#"{'a': 1}"#, r#"null"#),
        (r#"{"a": "hello"#, r#"null"#),
        (r#"[{"a": 1}, {"b": 2}]"#, r#"{"a": 1, "b": 2}"#),
        (
            "```json\n{\"intent\": \"agent\", \"news\": true}\n```",
            r#"{"intent": "agent", "news": true}"#,
        ),
        (r#"text {"a": 1} more {"b": 2} end"#, r#"{"a": 1, "b": 2}"#),
        (
            r#"{"a": [1, 2, 3,], "b": 2,}"#,
            r#"{"a": [1, 2, 3], "b": 2}"#,
        ),
        (
            r#"{"a": True, "b": None, "c": undefined}"#,
            r#"{"a": true, "b": null, "c": null}"#,
        ),
        (
            "{\"a\": 1, // why\n\"b\": 2 /* mid */}",
            r#"{"a": 1, "b": 2}"#,
        ),
        (r#"{"a": , "b": }"#, r#"{"a": null, "b": null}"#),
        (r#"{"a": [1, 2, 3"#, r#"{"a": [1, 2, 3]}"#),
        (r#"{"a": 1, "b": 2, "bad": "#, r#"{"a": 1, "b": 2}"#),
        (r#"{"#, r#"{}"#),
        (
            r#"{"intent": "agent", "news": true, this is broken garbage"#,
            r#"{"intent": "agent", "news": true}"#,
        ),
        (
            r#"{"hint_tools": ["web_search"], then junk"#,
            r#"{"hint_tools": ["web_search"]}"#,
        ),
        (
            r#"{"args": {"q": {"k": 1}}, "why": "so, it"#,
            r#"{"args": {"q": {"k": 1}}, "k": 1}"#,
        ),
        (
            r#"{"args": {"q": {"k": 1}}, "é": 1 {"#,
            r#"{"args": {"q": {"k": 1}}, "k": 1}"#,
        ),
        (
            "{\"args\": {\"q\": [{\"k\": 1}]},\n \"why\": \"x\", oops {\"z\": 3}",
            r#"{"args": {"q": [{"k": 1}]}, "why": "x", "q": [{"k": 1}], "k": 1, "z": 3}"#,
        ),
        (r#"{"a": "he said \"hi\""}"#, r#"{"a": "he said \"hi\""}"#),
        (r#"{"u": "http://x/y", "b": [1,}"#, r#"{"u": "http://x/y"}"#),
    ];

    #[test]
    fn half_a_pair_does_not_cost_the_rest() {
        let cut = r#"{"messages": [{"role": "user", "content": "\ud83e\uddea a \ud83d b \\ud83d c \udE00"}], "n": 1}"#;
        let body = loads_lenient(cut).unwrap();
        assert_eq!(
            body["messages"][0]["content"],
            "\u{1f9ea} a \u{fffd} b \\ud83d c \u{fffd}"
        );
        assert_eq!(body["n"], 1);
    }

    #[test]
    fn answers_are_saved_as_the_python_saved_them() {
        for (content, saved) in CASES {
            let got = loads_lenient(content).unwrap_or_default();
            assert_eq!(
                got,
                serde_json::from_str::<Value>(saved).unwrap(),
                "{content}"
            );
        }
    }

    #[test]
    fn a_number_beyond_64_bits_keeps_its_digits() {
        // A seed is any number of 64 bits, and a model server takes no text for it.
        assert_eq!(
            loads_lenient(r#"{"seed": 18446744073709551615, "low": -9223372036854775809}"#),
            Some(serde_json::json!({"seed": u64::MAX, "low": "-9223372036854775809"}))
        );
        let plan = r#"{"args": {"title": 12345678901234567890123}, "ids": [98765432109876543210], "n": 7,}"#;
        assert_eq!(
            loads_lenient(plan),
            Some(
                serde_json::json!({"args": {"title": "12345678901234567890123"}, "ids": ["98765432109876543210"],
                                   "n": 7, "title": "12345678901234567890123"})
            )
        );
    }

    #[test]
    fn a_value_json_cannot_hold_becomes_null() {
        assert_eq!(
            loads_lenient(r#"{"a": NaN, "b": 1}"#),
            Some(serde_json::json!({"a": null, "b": 1}))
        );
        // The words inside a text are not repaired when the document reads as it is.
        let reply = r#"{"stdout": "NaN None True // x", "x": NaN, "y": -Infinity}"#;
        assert_eq!(
            loads_lenient(reply),
            Some(serde_json::json!({"stdout": "NaN None True // x", "x": null, "y": null}))
        );
        // What follows it stays, and no word inside a text changes.
        assert_eq!(
            loads_lenient(r#"{"a": -Infinity, "b": {"c": "NaN True"}, "d": NaN}"#),
            Some(
                serde_json::json!({"a": null, "b": {"c": "NaN True"}, "d": null, "c": "NaN True"})
            )
        );
    }
}
