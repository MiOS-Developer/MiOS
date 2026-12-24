// AI-hint: Python value rules the ported modules rely on: truthiness, str(), int(), slicing by character, json.dumps text.
// AI-related: src/mios-rs/mios-runtime/src/support.rs
use mios_runtime::support::Json;
use serde_json::Value;
use std::{borrow::Cow, num::IntErrorKind, sync::LazyLock};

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

/// What `strip` and `split` take for white space: Rust leaves out the control characters 0x1c to 0x1f.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `text.strip()`
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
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
    let text = strip(text);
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

/// `c.isalpha()`
pub fn is_alpha(c: char) -> bool {
    static LETTER: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\p{L}$").expect("a fixed pattern"));
    c.is_ascii_alphabetic() || (!c.is_ascii() && LETTER.is_match(c.encode_utf8(&mut [0; 4])))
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

/// `int(value)`, or None where Python raises; beyond 64 bits it is the nearest number there.
pub fn int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.trunc() as i64)
        }),
        Value::String(s) => match digits(s)?.parse::<i64>() {
            Ok(number) => Some(number),
            Err(e) if *e.kind() == IntErrorKind::PosOverflow => Some(i64::MAX),
            Err(e) if *e.kind() == IntErrorKind::NegOverflow => Some(i64::MIN),
            Err(_) => None,
        },
        _ => None,
    }
}

/// `int(value)` as a JSON number: beyond the integers JSON values hold here it is the nearest float, never a capped number.
pub fn integer(value: &Value) -> Option<Value> {
    // 2 to the power 64
    const PAST_U64: f64 = 18446744073709551616.0;
    let whole = |f: f64| {
        if (0.0..PAST_U64).contains(&f) {
            Value::from(f as u64)
        } else if f == (f as i64) as f64 {
            Value::from(f as i64)
        } else {
            Value::from(f)
        }
    };
    match value {
        Value::Bool(b) => Some(i64::from(*b).into()),
        Value::Number(n) if !n.is_f64() => Some(value.clone()),
        Value::Number(n) => n
            .as_f64()
            .filter(|f| f.is_finite())
            .map(|f| whole(f.trunc())),
        Value::String(text) => {
            let text = digits(text)?;
            let number = text.strip_prefix(['+', '-']).unwrap_or(&text);
            if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let small = text.parse::<i64>().map(Value::from);
            small
                .or_else(|_| text.parse::<u64>().map(Value::from))
                .ok()
                .or_else(|| {
                    text.parse()
                        .ok()
                        .filter(|f: &f64| f.is_finite())
                        .map(Value::from)
                })
        }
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

/// `pattern` as `re.IGNORECASE` reads it: beyond Rust's `(?i)`, an i is also the Turkish `İ` and `ı`, in a range too.
pub fn ignore_case(pattern: &str) -> String {
    let mut out = String::from("(?i)");
    let (mut escaped, mut class) = (false, false);
    let mut before = ['\0'; 2];
    for c in pattern.chars() {
        let letter = !escaped && matches!(c, 'i' | 'I');
        if letter && before != ['(', '?'] {
            out.push_str(if class { "iİı" } else { "[iİı]" });
        } else {
            out.push(c);
        }
        if class && matches!((before, c), (['a', '-'], 'z') | (['A', '-'], 'Z')) {
            out.push_str("İı");
        }
        match c {
            _ if escaped => {}
            '[' => class = true,
            ']' => class = false,
            _ => {}
        }
        escaped = !escaped && c == '\\';
        before = [before[1], c];
    }
    out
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
    text.split(is_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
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

/// The text of `json.loads(bytes)`, decoded the way the first bytes tell: UTF-8, UTF-16 or UTF-32.
pub fn json_text(bytes: &[u8]) -> Result<Cow<'_, str>, String> {
    let wide = |rest: &[u8], code: fn([u8; 4]) -> u32| -> Option<String> {
        let words = rest.chunks(4).map(|four| four.try_into().ok());
        words.map(|four| char::from_u32(code(four?))).collect()
    };
    let halves = |rest: &[u8], code: fn([u8; 2]) -> u16| -> Option<String> {
        let words = rest.chunks(2).map(|two| Some(code(two.try_into().ok()?)));
        String::from_utf16(&words.collect::<Option<Vec<_>>>()?).ok()
    };
    let (name, text) = match bytes {
        [0xff, 0xfe, 0, 0, rest @ ..] => ("utf-32-le", wide(rest, u32::from_le_bytes)),
        [0, 0, 0xfe, 0xff, rest @ ..] => ("utf-32-be", wide(rest, u32::from_be_bytes)),
        [0xff, 0xfe, rest @ ..] => ("utf-16-le", halves(rest, u16::from_le_bytes)),
        [0xfe, 0xff, rest @ ..] => ("utf-16-be", halves(rest, u16::from_be_bytes)),
        [0, 0, _, _, ..] => ("utf-32-be", wide(bytes, u32::from_be_bytes)),
        [_, 0, 0, 0, ..] => ("utf-32-le", wide(bytes, u32::from_le_bytes)),
        [0, _] | [0, _, _, _, ..] => ("utf-16-be", halves(bytes, u16::from_be_bytes)),
        [_, 0] | [_, 0, _, _, ..] => ("utf-16-le", halves(bytes, u16::from_le_bytes)),
        _ => {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
            return std::str::from_utf8(bytes).map(Cow::from).map_err(|e| {
                let at = e.valid_up_to();
                let last = e.error_len().map_or(bytes.len(), |n| at + n) - 1;
                let first = bytes[at];
                let place = if last == at {
                    format!("byte {first:#04x} in position {at}")
                } else {
                    format!("bytes in position {at}-{last}")
                };
                let why = match (e.error_len(), first) {
                    (None, _) => "unexpected end of data",
                    (_, 0xc2..=0xf4) => "invalid continuation byte",
                    _ => "invalid start byte",
                };
                format!("'utf-8' codec can't decode {place}: {why}")
            });
        }
    };
    text.map(Cow::from)
        .ok_or_else(|| format!("'{name}' codec can't decode the text"))
}

/// `json.loads(text)`, with Python's error text. What a `Value` cannot hold changes: NaN and infinities become null, a
/// lone surrogate U+FFFD.
pub fn loads(text: &str) -> Result<Value, String> {
    let value = match Json::parse_exact(text) {
        Ok(value) => value,
        Err(_) => match serde_json::from_str(text) {
            // `Json` has no whole number above i64::MAX.
            Ok(value) => return Ok(value),
            Err(_) => Json::parse(text).map_err(|e| e.to_string())?,
        },
    };
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// `json.loads(bytes)`, as `loads`.
pub fn loads_bytes(bytes: &[u8]) -> Result<Value, String> {
    loads(&json_text(bytes)?)
}

/// `loads` for a document whose numbers may be ids: a whole number beyond i64 becomes the text of its digits, where
/// `loads` would round it and `str` then name another id. Like Python, refuses more than 4300 digits.
pub fn loads_ids(text: &str) -> Result<Value, String> {
    static TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#""(?:[^"\\]|\\.)*"|[-+.0-9eE]+"#).expect("a fixed pattern")
    });
    // First as written: a number in a place where only text may stand has to stay an error.
    let plain = loads(text)?;
    let (mut quoted, mut done) = (String::new(), 0);
    for token in TOKEN.find_iter(text) {
        let digits = token.as_str().strip_prefix('-').unwrap_or(token.as_str());
        let whole = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        if !whole || token.as_str().parse::<i64>().is_ok() {
            continue;
        }
        if digits.len() > 4300 {
            return Err("Exceeds the limit (4300 digits) for integer string conversion".into());
        }
        quoted.push_str(&text[done..token.start()]);
        quoted.push_str(&format!("\"{}\"", token.as_str()));
        done = token.end();
    }
    if done == 0 {
        return Ok(plain);
    }
    loads(&(quoted + &text[done..]))
}

/// JSON text in which each whole -0 is the 0 that Python reads there; serde_json would make it the float -0.0.
pub fn whole_zeros(json: &str) -> Cow<'_, str> {
    static MINUS_ZERO: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?s)"(?:[^"\\]|\\.)*"|-?[0-9][0-9.eE+-]*"#).expect("a fixed pattern")
    });
    if !json.contains("-0") {
        return json.into();
    }
    MINUS_ZERO.replace_all(json, |found: &regex::Captures| {
        // A space instead of the sign, so that what follows keeps its place in an error.
        if &found[0] == "-0" { "0 " } else { &found[0] }.to_owned()
    })
}

/// A TOML value as JSON; dates become their text, and so do inf and nan, which JSON has not and `float` reads again.
pub fn from_toml(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(i) => Value::from(*i),
        toml::Value::Float(f) if f.is_nan() => "nan".into(),
        toml::Value::Float(f) if f.is_infinite() => f.to_string().into(),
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
    fn a_body_is_read_as_python_reads_it() {
        for (body, value) in [
            (&b"\xef\xbb\xbf{\"a\": -0}"[..], json!({"a": 0})),
            (b"12345678901234567890", json!(12345678901234567890u64)),
            (b"\xff\xfe[\x001\0]\0", json!([1])),
            (b"\0[\x001\0]", json!([1])),
            (b"[\0\0\0]\0\0\0", json!([])),
            (
                b"[NaN, 1e999, \"\\ud800\"]",
                json!([null, null, "\u{fffd}"]),
            ),
        ] {
            assert_eq!(loads_bytes(body), Ok(value));
        }
        for (body, why) in [
            (&b""[..], "Expecting value: line 1 column 1 (char 0)"),
            (
                b"{\"a\": 1,}",
                "Illegal trailing comma before end of object: line 1 column 8 (char 7)",
            ),
            (
                b"\"\xff",
                "'utf-8' codec can't decode byte 0xff in position 1: invalid start byte",
            ),
            (
                b"\"\xc3x",
                "'utf-8' codec can't decode byte 0xc3 in position 1: invalid continuation byte",
            ),
            (
                b"\"\xe2\x82",
                "'utf-8' codec can't decode bytes in position 1-2: unexpected end of data",
            ),
        ] {
            assert_eq!(loads_bytes(body), Err(why.into()));
        }
    }

    #[test]
    fn a_number_that_is_an_id_keeps_its_digits() {
        let long = "9".repeat(4300);
        for (text, value) in [
            (
                r#"{"id": 123456789012345678901234567890, "x": "\\\" 18446744073709551616", "y": 1e30}"#,
                json!({"id": "123456789012345678901234567890", "x": "\\\" 18446744073709551616", "y": 1e30}),
            ),
            (
                "[-9223372036854775809,-9223372036854775808, 9223372036854775807]",
                json!(["-9223372036854775809", i64::MIN, i64::MAX]),
            ),
            // `loads` rounds this one because of its neighbour.
            (
                "[12345678901234567890, NaN, -Infinity, true]",
                json!(["12345678901234567890", null, null, true]),
            ),
            (&long, json!(long)),
        ] {
            assert_eq!(loads_ids(text), Ok(value));
        }
        for text in [
            "{123456789012345678901234567890: 1}",
            "0123456789012345678901234567890",
            &"9".repeat(4301),
        ] {
            assert!(loads_ids(text).is_err(), "{text}");
        }
        assert_eq!(strip("\u{1f}\u{85} a\u{1c}b\u{a0}\u{1c}"), "a\u{1c}b");
        assert_eq!(strip("\u{200b}"), "\u{200b}");
        assert_eq!(squeeze("\u{1c} a\u{1c}b \u{1f} c"), "a b c");
    }

    #[test]
    fn a_pattern_without_case_reads_the_turkish_i() {
        for (pattern, text, matches) in [
            (r"^in\b", "\u{131}n Oslo", true),
            (r"^in\b", "\u{130}N Oslo", true),
            (r"^[a-z]+$", "\u{130}\u{131}", true),
            (r"^[^i]$", "\u{131}", false),
            (r"^\[i$", "[\u{130}", true),
            (r"^(?i:an)$", "AN", true),
            (r"^on\b", "\u{131}n", false),
        ] {
            let read = regex::Regex::new(&ignore_case(pattern)).unwrap();
            assert_eq!(read.is_match(text), matches, "{pattern} {text}");
        }
    }

    #[test]
    fn only_a_whole_minus_zero_loses_its_sign() {
        for (sent, read) in [
            ("[-0,-0]", "[0 ,0 ]"),
            ("-0", "0 "),
            (
                r#"{"-0\\\"": -0.0, "b": [-0e1, 1e-05, -0.5, "x\\", -0]}"#,
                r#"{"-0\\\"": -0.0, "b": [-0e1, 1e-05, -0.5, "x\\", 0 ]}"#,
            ),
        ] {
            assert_eq!(whole_zeros(sent), read);
        }
        let table = toml::from_str("a = inf\nb = -inf\nc = nan").unwrap();
        let table = from_toml(&table);
        assert_eq!(table, json!({"a": "inf", "b": "-inf", "c": "nan"}));
        assert_eq!(float(&table["b"]), Some(f64::NEG_INFINITY));
    }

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
        for (given, number) in [
            (json!(1e19), json!(10000000000000000000u64)),
            (json!(-1e19), json!(-1e19)),
            (json!(1e25), json!(1e25)),
            (json!(-2.9), json!(-2)),
            (json!(-0.5), json!(0)),
            (json!(u64::MAX), json!(u64::MAX)),
            (json!("18446744073709551615"), json!(u64::MAX)),
            (json!("+18446744073709551615"), json!(u64::MAX)),
            (json!("-9223372036854775808"), json!(i64::MIN)),
            (
                json!("123456789012345678901234567890"),
                json!(123456789012345678901234567890f64),
            ),
            (json!(" \u{1c}1_000\u{1f}"), json!(1000)),
        ] {
            assert_eq!(integer(&given), Some(number), "{given}");
        }
        for given in [
            json!("1.5"),
            json!("1e3"),
            json!("-"),
            json!(""),
            json!(null),
            json!([]),
        ] {
            assert_eq!(integer(&given), None, "{given}");
        }
        assert_eq!(strip("\u{1c} \u{85}a\u{1d}b\u{a0}\u{1f}"), "a\u{1d}b");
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
