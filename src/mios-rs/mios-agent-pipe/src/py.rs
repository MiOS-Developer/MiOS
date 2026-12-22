// AI-hint: Python value rules the ported modules rely on: truthiness, str(), int(), slicing by character, json.dumps text.
// AI-related: src/mios-rs/mios-runtime/src/support.rs
use mios_runtime::support::Json;
use serde_json::Value;
use std::sync::LazyLock;

/// `bool(value)`
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Object(rows) => !rows.is_empty(),
    }
}

/// `str(value)`; lists and dicts give Python's repr.
pub fn str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => repr(other),
    }
}

/// `str(value or "")`
pub fn str_or_empty(value: &Value) -> String {
    if truthy(value) {
        str(value)
    } else {
        String::new()
    }
}

/// `text.strip()`, which also takes the control characters 0x1c to 0x1f.
pub fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// `repr(value)`
pub fn repr(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (_, Some(u), _) => u.to_string(),
            (_, _, Some(f)) => mios_runtime::support::float_repr(f),
            _ => n.to_string(),
        },
        Value::String(s) => repr_str(s),
        Value::Array(rows) => {
            format!("[{}]", rows.iter().map(repr).collect::<Vec<_>>().join(", "))
        }
        Value::Object(rows) => format!(
            "{{{}}}",
            rows.iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// `c.isprintable()`, the space aside.
fn printable(c: char) -> bool {
    static HIDDEN: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^[\p{C}\p{Z}]$").expect("a fixed pattern"));
    c.is_ascii_graphic() || !HIDDEN.is_match(c.encode_utf8(&mut [0; 4]))
}

/// A number's text without the underscores Python allows between two digits; None where one stands elsewhere.
fn digits(text: &str) -> Option<String> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let digit = |at: Option<usize>| {
        at.and_then(|at| bytes.get(at))
            .is_some_and(u8::is_ascii_digit)
    };
    bytes
        .iter()
        .enumerate()
        .all(|(at, b)| *b != b'_' || digit(at.checked_sub(1)) && digit(Some(at + 1)))
        .then(|| text.replace('_', ""))
}

/// `repr(text)`
pub fn repr_str(text: &str) -> String {
    let mark = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(mark);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == mark => {
                out.push('\\');
                out.push(c);
            }
            c if c == ' ' || printable(c) => out.push(c),
            c => out.push_str(&match c as u32 {
                n @ ..=0xff => format!("\\x{n:02x}"),
                n @ ..=0xffff => format!("\\u{n:04x}"),
                n => format!("\\U{n:08x}"),
            }),
        }
    }
    out.push(mark);
    out
}

/// `int(value)`, or None where Python raises.
pub fn int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        Value::String(s) => digits(s)?.parse().ok(),
        _ => None,
    }
}

/// `float(value)`, or None where Python raises.
pub fn float(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => digits(s)?.parse().ok(),
        _ => None,
    }
}

/// `text[:n]`, counted in characters.
pub fn head(text: &str, n: usize) -> &str {
    text.char_indices()
        .nth(n)
        .map_or(text, |(at, _)| &text[..at])
}

/// `text[-n:]`, counted in characters (n > 0).
pub fn tail(text: &str, n: usize) -> &str {
    let len = text.chars().count();
    text.char_indices()
        .nth(len.saturating_sub(n))
        .map_or(if len == 0 { "" } else { text }, |(at, _)| &text[at..])
}

/// `len(text)`
pub fn len(text: &str) -> usize {
    text.chars().count()
}

/// `" ".join(text.split())`
pub fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn ordered(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(b) => Json::Bool(*b),
        Value::Number(n) => n
            .as_i64()
            .map_or_else(|| Json::Float(n.as_f64().unwrap_or(f64::NAN)), Json::Int),
        Value::String(s) => Json::Str(s.clone()),
        Value::Array(rows) => Json::List(rows.iter().map(ordered).collect()),
        Value::Object(rows) => {
            Json::Dict(rows.iter().map(|(k, v)| (k.clone(), ordered(v))).collect())
        }
    }
}

/// `json.dumps(value)`: ", " and ": " separators, non-ASCII escaped.
pub fn dumps(value: &Value) -> String {
    text_of(value, true)
}
/// `json.dumps(value, ensure_ascii=False)`
pub fn dumps_utf8(value: &Value) -> String {
    text_of(value, false)
}
/// Kept apart from `Json`, whose integers stop at i64::MAX.
fn text_of(value: &Value, ascii: bool) -> String {
    match value {
        Value::Number(n) if n.as_i64().is_none() && n.is_u64() => n.to_string(),
        Value::Array(rows) => {
            let rows: Vec<_> = rows.iter().map(|row| text_of(row, ascii)).collect();
            format!("[{}]", rows.join(", "))
        }
        Value::Object(rows) => {
            let pair = |(key, row): (&String, &Value)| {
                let key = Json::Str(key.clone()).dumps(false, ascii);
                format!("{key}: {}", text_of(row, ascii))
            };
            format!(
                "{{{}}}",
                rows.iter().map(pair).collect::<Vec<_>>().join(", ")
            )
        }
        leaf => ordered(leaf).dumps(false, ascii),
    }
}
/// Every other json.dumps form: `py::json(value).compact(sort, ascii)`, `.dumps(sort, ascii)`, `.pretty(indent, sort, ascii)`.
pub fn json(value: &Value) -> Json {
    ordered(value)
}

/// A TOML value as JSON; dates become their text.
pub fn from_toml(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(i) => Value::from(*i),
        toml::Value::Float(f) => Value::from(*f),
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(rows) => rows.iter().map(from_toml).collect(),
        toml::Value::Table(rows) => Value::Object(
            rows.iter()
                .map(|(k, v)| (k.clone(), from_toml(v)))
                .collect(),
        ),
    }
}

/// `time.time()`
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// `uuid.uuid4().hex`
pub fn uuid_hex() -> String {
    let mut id: [u8; 16] = rand::random();
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    id.iter().map(|b| format!("{b:02x}")).collect()
}

/// One log line, as the Python service printed it.
pub fn log(level: &str, text: impl std::fmt::Display) {
    use std::io::Write;
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    let _ = writeln!(
        std::io::stdout(),
        "[mios-agent-pipe] {stamp} {level} {text}"
    );
}

#[macro_export]
macro_rules! info { ($($t:tt)*) => { $crate::py::log("INFO", format_args!($($t)*)) } }
#[macro_export]
macro_rules! warning { ($($t:tt)*) => { $crate::py::log("WARNING", format_args!($($t)*)) } }
#[macro_export]
macro_rules! error { ($($t:tt)*) => { $crate::py::log("ERROR", format_args!($($t)*)) } }

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strip_takes_what_python_calls_space() {
        assert_eq!(strip("\u{1c}\u{a0} a\u{0} b\t\u{85}\u{1f}"), "a\u{0} b");
        assert_eq!(strip("\u{200b}a\u{7f}"), "\u{200b}a\u{7f}");
    }

    #[test]
    fn values_print_as_python_prints_them() {
        let v = json!({"b": [1, 2.0, null, true], "a": "it's\n", "q": "é"});
        assert_eq!(
            str(&v),
            "{'b': [1, 2.0, None, True], 'a': \"it's\\n\", 'q': 'é'}"
        );
        assert_eq!(
            dumps(&v),
            r#"{"b": [1, 2.0, null, true], "a": "it's\n", "q": "\u00e9"}"#
        );
        assert_eq!(
            dumps(&json!([12345678901234567890u64, {}, [], {"é": -1}])),
            r#"[12345678901234567890, {}, [], {"\u00e9": -1}]"#
        );
        assert_eq!(
            (head("éab", 2), tail("éab", 2), tail("a", 5)),
            ("éa", "ab", "a")
        );
        assert_eq!(
            (int(&json!(" 7 ")), int(&json!(2.9)), int(&json!("2.9"))),
            (Some(7), Some(2), None)
        );
        assert_eq!(
            repr_str("a\u{a0}\u{200b}\u{e000}\u{e0001} é\u{7f}"),
            r"'a\xa0\u200b\ue000\U000e0001 é\x7f'"
        );
        assert_eq!(
            ["_1", "1_", "1__0", "1_0"].map(|s| float(&json!(s))),
            [None, None, None, Some(10.0)]
        );
        assert!(!truthy(&json!(0.0)) && truthy(&json!("0")));
    }
}
