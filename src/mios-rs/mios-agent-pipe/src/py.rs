// AI-hint: Python value rules the ported modules rely on: truthiness, str(), int(), slicing by character, json.dumps text.
// AI-related: src/mios-rs/mios-runtime/src/support.rs
use mios_runtime::support::Json;
use regex::Regex;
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

/// `c.isspace()`, which `strip` and `split` go by: Rust leaves out the control characters 0x1c to 0x1f.
pub fn is_space(c: char) -> bool {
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

/// A decimal digit of any script. Each script has its ten in a row, and those that touch are whole tens too.
fn digit(c: char) -> Option<char> {
    static DIGIT: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"^\p{Nd}$").expect("a valid pattern"));
    let is_digit = |code: u32| {
        char::from_u32(code).is_some_and(|c| DIGIT.is_match(c.encode_utf8(&mut [0; 4])))
    };
    let code = c as u32;
    if c.is_ascii() || !is_digit(code) {
        return None;
    }
    let before = (1..).take_while(|n| is_digit(code - n)).count();
    char::from_digit(before as u32 % 10, 10)
}

/// A number's text with plain digits and without the underscores Python allows between two of them; None where one stands
/// elsewhere.
fn digits(text: &str) -> Option<String> {
    let text: String = strip(text).chars().map(|c| digit(c).unwrap_or(c)).collect();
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

/// `json.dumps(value)`: ", " and ": " separators, non-ASCII escaped.
pub fn dumps(value: &Value) -> String {
    json(value).dumps(false, true)
}
/// `json.dumps(value, ensure_ascii=False)`
pub fn dumps_utf8(value: &Value) -> String {
    json(value).dumps(false, false)
}
/// Every other json.dumps form: `py::json(value).compact(sort, ascii)`, `.dumps(sort, ascii)`, `.pretty(indent, sort, ascii)`.
pub fn json(value: &Value) -> Text<'_> {
    Text(value)
}

/// A value to print the way json.dumps does. `Json` prints the leaves; its own integers stop at i64::MAX, a `Value`'s do not.
pub struct Text<'a>(&'a Value);

struct Style {
    sort: bool,
    ascii: bool,
    comma: &'static str,
    colon: &'static str,
    indent: Option<usize>,
}

impl Text<'_> {
    /// `json.dumps(value)`; `sort` is sort_keys, `ascii` is ensure_ascii.
    pub fn dumps(&self, sort: bool, ascii: bool) -> String {
        self.print(sort, ascii, (", ", ": "), None)
    }
    /// `json.dumps(value, separators=(",", ":"))`
    pub fn compact(&self, sort: bool, ascii: bool) -> String {
        self.print(sort, ascii, (",", ":"), None)
    }
    /// `json.dumps(value, indent=width)`
    pub fn pretty(&self, width: usize, sort: bool, ascii: bool) -> String {
        self.print(sort, ascii, (",", ": "), Some(width))
    }
    fn print(
        &self,
        sort: bool,
        ascii: bool,
        (comma, colon): (&'static str, &'static str),
        indent: Option<usize>,
    ) -> String {
        let style = Style {
            sort,
            ascii,
            comma,
            colon,
            indent,
        };
        let mut out = String::new();
        style.write(&mut out, self.0, 0);
        out
    }
}

impl Style {
    fn write(&self, out: &mut String, value: &Value, depth: usize) {
        let leaf = match value {
            Value::Array(rows) if !rows.is_empty() => {
                return self.block(out, ('[', ']'), rows, depth, |out, row| {
                    self.write(out, row, depth + 1)
                });
            }
            Value::Object(rows) if !rows.is_empty() => {
                let mut rows: Vec<_> = rows.iter().collect();
                if self.sort {
                    rows.sort_by_key(|(key, _)| *key);
                }
                return self.block(out, ('{', '}'), rows, depth, |out, (key, row)| {
                    out.push_str(&Json::Str(key.clone()).dumps(false, self.ascii));
                    out.push_str(self.colon);
                    self.write(out, row, depth + 1);
                });
            }
            Value::Array(_) => Json::List(Vec::new()),
            Value::Object(_) => Json::Dict(Vec::new()),
            Value::Null => Json::Null,
            Value::Bool(b) => Json::Bool(*b),
            Value::String(s) => Json::Str(s.clone()),
            Value::Number(n) if !n.is_f64() => return out.push_str(&n.to_string()),
            Value::Number(n) => Json::Float(n.as_f64().unwrap_or(f64::NAN)),
        };
        out.push_str(&leaf.dumps(false, self.ascii));
    }

    fn block<T>(
        &self,
        out: &mut String,
        (open, close): (char, char),
        rows: impl IntoIterator<Item = T>,
        depth: usize,
        mut write: impl FnMut(&mut String, T),
    ) {
        let line = |out: &mut String, depth: usize| {
            if let Some(width) = self.indent {
                out.push('\n');
                out.push_str(&" ".repeat(width * depth));
            }
        };
        out.push(open);
        for (at, row) in rows.into_iter().enumerate() {
            if at > 0 {
                out.push_str(self.comma);
            }
            line(out, depth + 1);
            write(out, row);
        }
        line(out, depth);
        out.push(close);
    }
}

/// `bytes.decode()`, with Python's error text.
pub fn utf8(bytes: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(bytes).map_err(|e| {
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
    })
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
            return utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).map(Cow::from);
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

/// The strings and the words of a JSON text.
static TOKEN: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?s)"(?:[^"\\]|\\.)*"|[-+.\w]+"#).ok());

/// `text` with each token that `new` has something else for replaced by that.
fn retokened<'a>(text: &'a str, mut new: impl FnMut(&str) -> Option<String>) -> Cow<'a, str> {
    let mut out = String::new();
    let mut done = 0;
    for token in TOKEN.iter().flat_map(|re| re.find_iter(text)) {
        if let Some(new) = new(token.as_str()) {
            out.push_str(&text[done..token.start()]);
            out.push_str(&new);
            done = token.end();
        }
    }
    if done == 0 {
        return text.into();
    }
    out.push_str(&text[done..]);
    out.into()
}

/// `text` with the words of `words` replaced where they stand outside a string: for what Python's JSON has and serde_json
/// has not.
pub fn reworded<'a>(text: &'a str, words: &[(&str, &str)]) -> Cow<'a, str> {
    if !words.iter().any(|(word, _)| text.contains(word)) {
        return text.into();
    }
    retokened(text, |token| {
        let found = words.iter().find(|(word, _)| *word == token);
        found.map(|(_, new)| (*new).to_owned())
    })
}

/// `json.loads(text)` with a say in what a `Value` cannot hold: `number` gets `str` of such a number ("nan", "-inf", all
/// its digits) and tells what to put there; `lone` takes the place of a lone surrogate.
pub fn loads_with(text: &str, lone: char, number: impl Fn(&str) -> Value) -> Result<Value, String> {
    static ESCAPE: LazyLock<Option<Regex>> = LazyLock::new(|| {
        let (high, low) = (r"\\u[dD][89abAB]\w\w", r"\\u[dD][c-fC-F]\w\w");
        Regex::new(&format!(r"(?s){high}{low}|({high}|{low})|\\.")).ok()
    });
    if !text.contains("NaN") && !text.contains("Infinity") {
        if let Ok(value) = Json::parse_exact(text) {
            return serde_json::to_value(value).map_err(|e| e.to_string());
        }
    }
    // First as written: a number in a place where only text may stand has to stay an error.
    Json::parse(text).map_err(|e| e.to_string())?;
    let lone = format!("\\u{:04x}", u32::from(lone));
    let read = retokened(text, |token| {
        if token.starts_with('"') {
            let replace = |found: &regex::Captures| match found.get(1) {
                Some(_) => lone.clone(),
                None => found[0].to_owned(),
            };
            return (token.contains(r"\u"))
                .then(|| Some(ESCAPE.as_ref()?.replace_all(token, replace).into_owned()))
                .flatten();
        }
        let digits = token.strip_prefix('-').unwrap_or(token);
        let known = match token {
            "-0" => return Some("0".into()),
            "NaN" => "nan",
            "Infinity" => "inf",
            "-Infinity" => "-inf",
            _ if !digits.starts_with(|c: char| c.is_ascii_digit()) => return None,
            _ if digits.bytes().all(|b| b.is_ascii_digit()) => {
                let held = token.parse::<i64>().is_ok() || token.parse::<u64>().is_ok();
                return (!held).then(|| number(token).to_string());
            }
            _ => match token.parse::<f64>() {
                Ok(f64::INFINITY) => "inf",
                Ok(f64::NEG_INFINITY) => "-inf",
                _ => return None,
            },
        };
        Some(number(known).to_string())
    });
    loads(&read)
}

/// `loads` for a document whose numbers may be ids: a whole number that a `Value` cannot hold becomes the text of its
/// digits, where `loads` would round it and `str` then name another id. Like Python, refuses more than 4300 digits.
pub fn loads_ids(text: &str) -> Result<Value, String> {
    static TOKEN: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#""(?:[^"\\]|\\.)*"|[-+.0-9eE]+"#).expect("a fixed pattern")
    });
    // First as written: a number in a place where only text may stand has to stay an error.
    let plain = loads(text)?;
    // Only serde_json reads up to u64::MAX; what it refuses goes to a reader that rounds there.
    let mut wide = None;
    let mut wide = || *wide.get_or_insert_with(|| serde_json::from_str::<Value>(text).is_ok());
    let (mut quoted, mut done) = (String::new(), 0);
    for token in TOKEN.find_iter(text) {
        let digits = token.as_str().strip_prefix('-').unwrap_or(token.as_str());
        let whole = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        if !whole
            || token.as_str().parse::<i64>().is_ok()
            || (token.as_str().parse::<u64>().is_ok() && wide())
        {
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

/// What a `Value` cannot hold.
enum Held {
    /// The digits of a whole number beyond i64.
    Whole(String),
    /// NaN or an infinity.
    Float(f64),
    /// UTF-16 with a lone surrogate.
    Text(Vec<u16>),
}

/// `json.loads(bytes)` without a change. In `value` a string that holds a random mark stands for each value that a
/// `Value` would change, and the methods put the real one back; nobody else can name the mark.
pub struct Kept {
    pub value: Value,
    mark: String,
    held: Vec<Held>,
    /// A key has a lone surrogate, which `value` shows as U+FFFD.
    pub odd_key: bool,
}

impl Kept {
    /// Numbers only; a lone surrogate becomes U+FFFD.
    pub fn numbers(bytes: &[u8]) -> Result<Kept, String> {
        Kept::read(&json_text(bytes)?, false, false)
    }

    /// Strings too, also those whose surrogates came as raw bytes.
    pub fn whole(bytes: &[u8]) -> Result<Kept, String> {
        match json_text(bytes) {
            Ok(text) => Kept::read(&text, true, false),
            Err(why) => {
                let escaped = escaped_surrogates(bytes).ok_or(why)?;
                Kept::read(&json_text(&escaped)?, true, true)
            }
        }
    }

    /// `raw`: some surrogate escapes were bytes, which Python does not join to one character.
    fn read(text: &str, strings: bool, raw: bool) -> Result<Kept, String> {
        static PIECES: LazyLock<Option<Regex>> = LazyLock::new(|| {
            Regex::new(r#"(?s)"(?:[^"\\]|\\.)*"|-?[0-9][0-9.eE+-]*|NaN|-?Infinity"#).ok()
        });
        let text = whole_zeros(text);
        // Only a text that is JSON as it stands may get the marks.
        loads(&text)?;
        let mark = uuid_hex() + ":";
        let (mut held, mut odd_key) = (Vec::new(), false);
        let (mut marked, mut done) = (String::new(), 0);
        for piece in PIECES.iter().flat_map(|re| re.find_iter(&text)) {
            let word = piece.as_str();
            let kept = if word.starts_with('"') {
                if !strings || !word.contains("\\u") {
                    continue;
                }
                let units = utf16_units(word);
                let odd = |unit: &u16| (0xd800..0xe000).contains(unit);
                if String::from_utf16(&units).is_ok() && !(raw && units.iter().any(odd)) {
                    continue;
                }
                if text[piece.end()..].trim_start().starts_with(':') {
                    odd_key = true;
                    continue;
                }
                Held::Text(units)
            } else if word.contains(['.', 'e', 'E', 'N', 'I']) {
                match word.parse() {
                    Ok(number) if !f64::is_finite(number) => Held::Float(number),
                    _ => continue,
                }
            } else if word.parse::<i64>().is_err() {
                Held::Whole(word.into())
            } else {
                continue;
            };
            marked.push_str(&text[done..piece.start()]);
            marked.push_str(&format!("\"{mark}{}\"", held.len()));
            held.push(kept);
            done = piece.end();
        }
        marked.push_str(&text[done..]);
        Ok(Kept {
            value: loads(&marked)?,
            mark,
            held,
            odd_key,
        })
    }

    fn held(&self, value: &Value) -> Option<&Held> {
        let at = value.as_str()?.strip_prefix(&self.mark)?;
        self.held.get(at.parse::<usize>().ok()?)
    }

    /// `text` with each quoted mark replaced.
    fn fill(&self, text: &str, quote: char, write: fn(&Held) -> String) -> String {
        let open = format!("{quote}{}", self.mark);
        let mut pieces = text.split(&open);
        let mut out = pieces.next().unwrap_or_default().to_owned();
        for piece in pieces {
            let (at, rest) = piece.split_once(quote).unwrap_or((piece, ""));
            let held = at.parse::<usize>().ok().and_then(|at| self.held.get(at));
            out.push_str(&held.map(write).unwrap_or_default());
            out.push_str(rest);
        }
        out
    }

    /// `str(value)` for a part of `value`.
    pub fn str(&self, value: &Value) -> String {
        match self.held(value) {
            Some(Held::Text(units)) => String::from_utf16_lossy(units),
            Some(held) => held.repr(),
            None => self.fill(&str(value), '\'', Held::repr),
        }
    }

    /// Whether this part has a held value of the kind `is` tells.
    fn has(&self, value: &Value, is: fn(&Held) -> bool) -> bool {
        match value {
            Value::Array(rows) => rows.iter().any(|row| self.has(row, is)),
            Value::Object(rows) => rows.values().any(|row| self.has(row, is)),
            value => self.held(value).is_some_and(is),
        }
    }

    /// Whether `read`, which `loads` made of the text of this part, says what the Python reads there.
    pub fn exact(&self, value: &Value, read: &Value) -> bool {
        match (self.held(value), value, read) {
            (Some(Held::Whole(digits)), ..) => {
                read.as_u64().is_some_and(|n| n.to_string() == *digits)
            }
            (Some(_), ..) => false,
            (None, Value::Array(rows), Value::Array(read)) => {
                rows.len() == read.len()
                    && rows
                        .iter()
                        .zip(read)
                        .all(|(row, read)| self.exact(row, read))
            }
            // A lone surrogate in a key left U+FFFD there.
            (None, Value::Object(rows), Value::Object(read)) => {
                rows.len() == read.len()
                    && rows.iter().zip(read).all(|((key, row), (_, read))| {
                        !(self.odd_key && key.contains('\u{fffd}')) && self.exact(row, read)
                    })
            }
            (None, value, read) => value == read,
        }
    }

    /// Whether `str` of this part is that of the Python: a lone surrogate has no text here.
    pub fn has_str(&self, value: &Value) -> bool {
        !self.has(value, |held| matches!(held, Held::Text(_)))
    }

    /// Whether JSON can hold this part, which it cannot with NaN, an infinity or a lone surrogate.
    pub fn has_json(&self, value: &Value) -> bool {
        !self.has(value, |held| !matches!(held, Held::Whole(_)))
    }

    /// `json.dumps` text made from a part of `value`, as Python has it.
    pub fn dumped(&self, text: &str) -> String {
        self.fill(text, '"', Held::dumps)
    }

    /// The same for a reply: NaN and infinities, which JSON has not, become null and a lone surrogate U+FFFD.
    pub fn json(&self, text: &str) -> String {
        self.fill(text, '"', |held| match held {
            Held::Whole(digits) => digits.clone(),
            Held::Float(_) => "null".into(),
            Held::Text(units) => Value::from(String::from_utf16_lossy(units)).to_string(),
        })
    }

    /// A part of `value` as an ordinary value: a whole number beyond 64 bits is the text of its digits, the rest as in `json`.
    pub fn plain(&self, value: Value) -> Value {
        match (self.held(&value), value) {
            (Some(Held::Whole(digits)), _) => match digits.parse::<u64>() {
                Ok(number) => number.into(),
                Err(_) => digits.clone().into(),
            },
            (Some(Held::Float(_)), _) => Value::Null,
            (Some(Held::Text(units)), _) => String::from_utf16_lossy(units).into(),
            (None, Value::Array(rows)) => rows.into_iter().map(|row| self.plain(row)).collect(),
            (None, Value::Object(rows)) => rows
                .into_iter()
                .map(|(key, row)| (key, self.plain(row)))
                .collect(),
            (None, value) => value,
        }
    }

    /// This part for code that only takes its `str` and its truth: its text where a value is held in it.
    pub fn named(&self, value: &Value) -> Value {
        if self.has(value, |_| true) {
            self.str(value).into()
        } else {
            value.clone()
        }
    }
}

impl Held {
    fn repr(&self) -> String {
        match self {
            Held::Whole(digits) => digits.clone(),
            Held::Float(number) if number.is_nan() => "nan".into(),
            Held::Float(number) => number.to_string(),
            Held::Text(units) => repr_str(&String::from_utf16_lossy(units)),
        }
    }

    fn dumps(&self) -> String {
        match self {
            Held::Whole(digits) => digits.clone(),
            Held::Float(number) => Json::Float(*number).dumps(false, true),
            Held::Text(units) => {
                let mut out = String::from("\"");
                for unit in char::decode_utf16(units.iter().copied()) {
                    match unit {
                        Ok(c) => {
                            let text = Json::Str(c.into()).dumps(false, true);
                            out.push_str(&text[1..text.len() - 1]);
                        }
                        Err(lone) => out.push_str(&format!("\\u{:04x}", lone.unpaired_surrogate())),
                    }
                }
                out + "\""
            }
        }
    }
}

/// What a valid JSON string with its quotes says.
fn utf16_units(quoted: &str) -> Vec<u16> {
    let mut units = Vec::new();
    let mut chars = quoted[1..quoted.len() - 1].chars();
    while let Some(c) = chars.next() {
        let c = match c {
            '\\' => match chars.next() {
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    units.extend(u16::from_str_radix(&hex, 16));
                    continue;
                }
                Some('b') => '\u{8}',
                Some('f') => '\u{c}',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                other => other.unwrap_or_default(),
            },
            c => c,
        };
        units.extend(c.encode_utf16(&mut [0; 2]).iter());
    }
    units
}

/// UTF-8 in which surrogates stand as three bytes each, which Python's JSON reads, with an escape for each.
fn escaped_surrogates(bytes: &[u8]) -> Option<Vec<u8>> {
    // A zero byte or a byte order mark tells another encoding.
    if bytes.contains(&0) || bytes.starts_with(b"\xff") || bytes.starts_with(b"\xfe") {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some((&first, after)) = rest.split_first() {
        match rest {
            [0xed, second @ 0xa0..=0xbf, third @ 0x80..=0xbf, tail @ ..] => {
                // After a backslash the escape would mean something else, where Python finds an error.
                if out.iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1 {
                    return None;
                }
                let unit = 0xd000 | u16::from(second & 0x3f) << 6 | u16::from(third & 0x3f);
                out.extend(format!("\\u{unit:04x}").bytes());
                rest = tail;
            }
            _ => {
                out.push(first);
                rest = after;
            }
        }
    }
    Some(out)
}

/// JSON text in which each whole -0 is the 0 that Python reads there; serde_json would make it the float -0.0.
/// A string that never ends counts as one up to the end: looking for its end again at every number would take the square
/// of the time.
pub fn whole_zeros(json: &str) -> Cow<'_, str> {
    static MINUS_ZERO: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?s)"(?:[^"\\]|\\.)*(?:"|\\?\z)|-*[0-9][0-9.eE+-]*"#)
            .expect("a fixed pattern")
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

/// `type(value).__name__`
pub fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// One log line, as the Python service printed it.
pub fn log(level: &str, text: impl std::fmt::Display) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{}", log_line(level, &text.to_string()));
}

/// Every line of the service is made here, without the keys, passwords and e-mail addresses in it.
fn log_line(level: &str, text: &str) -> String {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    let text = crate::redact::redact(text).0;
    format!("[mios-agent-pipe] {stamp} {level} {text}")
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
    fn a_log_line_holds_no_key() {
        let key = format!("sk-{}", "a".repeat(40));
        let line = log_line("INFO", &format!("token={key} for dock"));
        assert!(line.starts_with("[mios-agent-pipe] 2"), "{line}");
        assert!(
            line.ends_with(" INFO token=[REDACTED_API_KEY] for dock"),
            "{line}"
        );
        let line = log_line("ERROR", &format!("call with {key}\nmail a@b.org"));
        assert!(
            line.ends_with("call with [REDACTED_API_KEY]\nmail [REDACTED_EMAIL]"),
            "{line}"
        );
    }

    #[test]
    #[rustfmt::skip]
    fn json_is_read_as_python_reads_it() {
        // Bytes in any encoding, or Python's error text.
        for (body, read) in [
            (&b"\xef\xbb\xbf{\"a\": -0}"[..], Ok(json!({"a": 0}))),
            (b"12345678901234567890", Ok(json!(12345678901234567890u64))),
            (b"\xff\xfe[\x001\0]\0", Ok(json!([1]))),
            (b"\0[\x001\0]", Ok(json!([1]))),
            (b"[\0\0\0]\0\0\0", Ok(json!([]))),
            (b"[NaN, 1e999, \"\\ud800\"]", Ok(json!([null, null, "\u{fffd}"]))),
            (b"", Err("Expecting value: line 1 column 1 (char 0)")),
            (b"{\"a\": 1,}", Err("Illegal trailing comma before end of object: line 1 column 8 (char 7)")),
            (b"\"\xff", Err("'utf-8' codec can't decode byte 0xff in position 1: invalid start byte")),
            (b"\"\xc3x", Err("'utf-8' codec can't decode byte 0xc3 in position 1: invalid continuation byte")),
            (b"\"\xe2\x82", Err("'utf-8' codec can't decode bytes in position 1-2: unexpected end of data")),
        ] {
            assert_eq!(loads_bytes(body), read.map_err(str::to_owned), "{body:x?}");
        }

        // What a `Value` cannot hold is replaced as told; None is refused.
        for (text, value) in [
            (r#"{"a": [-0, -0.0, -1e-0], "b": "-0 \" NaN", "c": 18446744073709551615}"#,
                Some(json!({"a": [0, -0.0, -1.0], "b": "-0 \" NaN", "c": u64::MAX}))),
            ("[NaN, Infinity,-Infinity, 1e999, -1E+999, 1.5]", Some(json!([["nan"], ["inf"], ["-inf"], ["inf"], ["-inf"], 1.5]))),
            ("[18446744073709551616, -9223372036854775808, -9223372036854775809]",
                Some(json!([["18446744073709551616"], i64::MIN, ["-9223372036854775809"]]))),
            ("123456789012345678901.5", Some(json!(123456789012345678901.5))),
            ("[-0, -0.0, 1e16]", Some(json!([0, -0.0, 1e16]))),
            (r#"{"\ud83d\ude00": "\ud800", "x\udc00\n": "\\ud800 \u00e9 \ufffd"}"#,
                Some(json!({"😀": "\0", "x\0\n": "\\ud800 é \u{fffd}"}))),
            ("[--0]", None),
            ("[1-0]", None),
            ("[-NaN]", None),
            ("{NaN: 1}", None),
            ("[-01e-0]", None),
            ("[01e999]", None),
            ("[1.e999]", None),
            ("nan", None),
            ("", None),
            ("{123456789012345678901234567890: 1}", None),
            (r#"["\u12"]"#, None),
        ] {
            assert_eq!(loads_with(text, '\0', |word| json!([word])).ok(), value, "{text}");
        }

        // A number that is an id keeps its digits.
        let (long, longer) = ("9".repeat(4300), "9".repeat(4301));
        for (text, value) in [
            (r#"{"id": 123456789012345678901234567890, "x": "\\\" 18446744073709551616", "y": 1e30}"#,
                Some(json!({"id": "123456789012345678901234567890", "x": "\\\" 18446744073709551616", "y": 1e30}))),
            ("[-9223372036854775809,-9223372036854775808, 9223372036854775807]",
                Some(json!(["-9223372036854775809", i64::MIN, i64::MAX]))),
            ("[18446744073709551615, 18446744073709551616]", Some(json!([u64::MAX, "18446744073709551616"]))),
            // `loads` rounds this one because of its neighbour.
            ("[12345678901234567890, NaN, -Infinity, true]", Some(json!(["12345678901234567890", null, null, true]))),
            (&long, Some(json!(long))),
            ("{123456789012345678901234567890: 1}", None),
            ("0123456789012345678901234567890", None),
            (&longer, None),
        ] {
            assert_eq!(loads_ids(text).ok(), value, "{}", head(text, 90));
        }

        // Only a whole minus zero loses its sign, also after a string that never ends, and quickly.
        let started = std::time::Instant::now();
        let open = ["", "\\"].map(|end| format!("[-0, \"-0{}{end}", "1\\\"".repeat(20_000)));
        let read = open.each_ref().map(|open| open.replacen("-0", "0 ", 1));
        for (sent, read) in [
            ("[-0,-0]", "[0 ,0 ]"),
            ("-0", "0 "),
            ("[--0]", "[--0]"),
            (r#"{"-0\\\"": -0.0, "b": [-0e1, 1e-05, -0.5, "x\\", -0]}"#, r#"{"-0\\\"": -0.0, "b": [-0e1, 1e-05, -0.5, "x\\", 0 ]}"#),
            (&open[0], &read[0]),
            (&open[1], &read[1]),
        ] {
            assert!(whole_zeros(sent) == read, "{}", head(sent, 90));
        }
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        let table = from_toml(&toml::from_str("a = inf\nb = -inf\nc = nan").unwrap());
        assert_eq!(table, json!({"a": "inf", "b": "-inf", "c": "nan"}));
        assert_eq!(float(&table["b"]), Some(f64::NEG_INFINITY));

        // Kept values come back as Python has them.
        let sent = br#"{"a":[18446744073709551616,NaN,-1e400,"it's"],"b":-0,"c":123456789012345678901234567890}"#;
        let kept = Kept::numbers(sent).unwrap();
        assert_eq!(kept.str(&kept.value["a"]), r#"[18446744073709551616, nan, -inf, "it's"]"#);
        assert_eq!(kept.str(&kept.value["c"]), "123456789012345678901234567890");
        assert_eq!(kept.json(&kept.value.to_string()),
            r#"{"a":[18446744073709551616,null,null,"it's"],"b":0,"c":123456789012345678901234567890}"#);
        assert_eq!(kept.plain(kept.value["a"].clone()), json!(["18446744073709551616", null, null, "it's"]));
        assert!(Kept::whole(br#"{"\ud800":1}"#).unwrap().odd_key);
        // A mark never makes JSON of what is none.
        for bad in [&b"{NaN: 1}"[..], b"[1 NaN]", b"\"\\\xed\xa0\xbd\"", b"\xed\xa0\xbd", b"[\"\xff\"]"] {
            assert!(Kept::whole(bad).is_err(), "{bad:x?}");
        }

        // A part is exact when nothing in it changed; a long text beside many odd values is looked through once.
        let long = format!(r#"{{"odd":[{}0],"\ud800":0,"a":{{"\ufffd":1}},"text":"{}"}}"#, "NaN,".repeat(100_000), "a".repeat(1_000_000));
        for (sent, part, exact) in [
            (r#"[-0, 0.1, null, "\ufffd\ud83d\ude00", {"a": 1}]"#, "", true),
            ("[18446744073709551615]", "", true),
            ("[18446744073709551616]", "", false),
            ("[-9223372036854775809]", "", false),
            ("[[NaN]]", "", false),
            ("[1e999]", "", false),
            (r#"{"a": "\ud800"}"#, "", false),
            (r#"{"a": {"\ud800": 1}}"#, "", false),
            (&long, "/text", true),
            (&long, "/a", false),
            (&long, "/odd", false),
        ] {
            let (kept, read) = (Kept::whole(sent.as_bytes()).unwrap(), loads(sent).unwrap());
            let started = std::time::Instant::now();
            let part_of = |value: &Value| value.pointer(part).unwrap().clone();
            let (value, read) = (part_of(&kept.value), part_of(&read));
            assert_eq!(kept.exact(&value, &read), exact, "{} {part}", head(sent, 60));
            assert!(part != "/text" || kept.has_str(&value), "{part}");
            assert!(started.elapsed().as_secs() < 20, "{part}: {:?}", started.elapsed());
        }
    }

    #[test]
    #[rustfmt::skip]
    fn values_convert_and_print_as_in_python() {
        // int, float, and int as a JSON number.
        for (given, whole, real) in [
            (json!("１２"), Some(12), Some(12.0)),
            (json!("१२.5"), None, Some(12.5)),
            (json!(" -１_٣\u{a0}"), Some(-13), Some(-13.0)),
            (json!("𝟗𝟘𝟿"), Some(909), Some(909.0)),
            (json!("²"), None, None),
            (json!("１__２"), None, None),
            (json!(" 7 "), Some(7), Some(7.0)),
            (json!(2.9), Some(2), Some(2.9)),
            (json!("2.9"), None, Some(2.9)),
            (json!("_1"), None, None),
            (json!("1_"), None, None),
            (json!("1__0"), None, None),
            (json!("1_0"), Some(10), Some(10.0)),
        ] {
            assert_eq!((int(&given), float(&given)), (whole, real), "{given}");
            assert_eq!(integer(&given), whole.map(Value::from), "{given}");
        }
        for (given, number) in [
            (json!(1e19), Some(json!(10000000000000000000u64))),
            (json!(-1e19), Some(json!(-1e19))),
            (json!(1e25), Some(json!(1e25))),
            (json!(-2.9), Some(json!(-2))),
            (json!(-0.5), Some(json!(0))),
            (json!(u64::MAX), Some(json!(u64::MAX))),
            (json!("18446744073709551615"), Some(json!(u64::MAX))),
            (json!("+18446744073709551615"), Some(json!(u64::MAX))),
            (json!("-9223372036854775808"), Some(json!(i64::MIN))),
            (json!("123456789012345678901234567890"), Some(json!(123456789012345678901234567890f64))),
            (json!(" \u{1c}1_000\u{1f}"), Some(json!(1000))),
            (json!("1.5"), None),
            (json!("1e3"), None),
            (json!("-"), None),
            (json!(""), None),
            (json!(null), None),
            (json!([]), None),
        ] {
            assert_eq!(integer(&given), number, "{given}");
        }
        let all = (0..=u32::from(char::MAX)).filter_map(char::from_u32);
        assert!(all.filter_map(digit).count() >= 670);
        assert!(!truthy(&json!(0.0)) && truthy(&json!("0")));

        // What Python calls space, and slices by character.
        for (text, stripped) in [
            ("\u{1f}\u{85} a\u{1c}b\u{a0}\u{1c}", "a\u{1c}b"),
            ("\u{200b}", "\u{200b}"),
            ("\u{1c}\u{a0} a\u{0} b\t\u{85}\u{1f}", "a\u{0} b"),
            ("\u{200b}a\u{7f}", "\u{200b}a\u{7f}"),
            ("\u{1c} \u{85}a\u{1d}b\u{a0}\u{1f}", "a\u{1d}b"),
        ] {
            assert_eq!(strip(text), stripped, "{text:?}");
        }
        assert_eq!(squeeze("\u{1c} a\u{1c}b \u{1f} c"), "a b c");
        assert_eq!((head("éab", 2), tail("éab", 2), tail("a", 5)), ("éa", "ab", "a"));

        // A pattern without case reads the Turkish i.
        for (pattern, text, matches) in [
            (r"^in\b", "\u{131}n Oslo", true),
            (r"^in\b", "\u{130}N Oslo", true),
            (r"^[a-z]+$", "\u{130}\u{131}", true),
            (r"^[^i]$", "\u{131}", false),
            (r"^\[i$", "[\u{130}", true),
            (r"^(?i:an)$", "AN", true),
            (r"^on\b", "\u{131}n", false),
        ] {
            let read = Regex::new(&ignore_case(pattern)).unwrap();
            assert_eq!(read.is_match(text), matches, "{pattern} {text}");
        }

        // str and every form of json.dumps.
        let v = json!({"b": [1, 2.0, null, true], "a": "it's\n", "q": "é"});
        let w = json!({"b": [u64::MAX, 1e22, []], "a": {"é": i64::MIN}, "c": {}});
        for (form, printed, expected) in [
            ("str", str(&v), "{'b': [1, 2.0, None, True], 'a': \"it's\\n\", 'q': 'é'}"),
            ("repr of odd characters", repr_str("a\u{a0}\u{200b}\u{e000}\u{e0001} é\u{7f}"), r"'a\xa0\u200b\ue000\U000e0001 é\x7f'"),
            ("dumps", dumps(&v), r#"{"b": [1, 2.0, null, true], "a": "it's\n", "q": "\u00e9"}"#),
            ("dumps of wide and empty", dumps(&json!([12345678901234567890u64, {}, [], {"é": -1}])), r#"[12345678901234567890, {}, [], {"\u00e9": -1}]"#),
            ("compact and sorted", json(&w).compact(true, true), r#"{"a":{"\u00e9":-9223372036854775808},"b":[18446744073709551615,1e+22,[]],"c":{}}"#),
            ("pretty", json(&w).pretty(2, false, false),
                "{\n  \"b\": [\n    18446744073709551615,\n    1e+22,\n    []\n  ],\n  \"a\": {\n    \"é\": -9223372036854775808\n  },\n  \"c\": {}\n}"),
        ] {
            assert_eq!(printed, expected, "{form}");
        }
    }
}
