// AI-hint: json.loads() for support::Json: what Python accepts (NaN, 1e400, lone surrogates, repeated keys) and Python's own error text.
// AI-related: src/mios-rs/mios-runtime/src/support.rs
// AI-functions: parse
use crate::support::Json;

/// Python refuses to read a longer whole number.
const MAX_DIGITS: usize = 4300;
/// Deep enough for any real document, shallow enough for a 2 MB thread stack.
const MAX_DEPTH: usize = 300;

struct Reader<'a> {
    text: &'a str,
    at: usize,
    depth: usize,
    /// A value was changed to fit `Json`.
    lossy: bool,
}

type Parsed<T> = Result<T, String>;

/// `json.loads(text)`. An integer beyond 64 bits becomes a float, and a lone surrogate U+FFFD.
pub fn parse(text: &str) -> Parsed<Json> {
    Ok(read(text)?.0)
}

/// `parse`, refusing a text that `Json` cannot hold unchanged: for a file that is written back.
pub fn parse_exact(text: &str) -> Parsed<Json> {
    match read(text)? {
        (value, false) => Ok(value),
        _ => Err("holds a lone surrogate or a number out of range".into()),
    }
}

fn read(text: &str) -> Parsed<(Json, bool)> {
    let mut reader = Reader {
        text,
        at: 0,
        depth: 0,
        lossy: false,
    };
    if text.starts_with('\u{feff}') {
        return Err(reader.fail("Unexpected UTF-8 BOM (decode using utf-8-sig)", 0));
    }
    reader.space();
    let value = reader.value()?;
    reader.space();
    if reader.at < text.len() {
        return Err(reader.fail("Extra data", reader.at));
    }
    Ok((value, reader.lossy))
}

impl Reader<'_> {
    fn fail(&self, why: &str, at: usize) -> String {
        let before = &self.text[..at];
        let line = before.matches('\n').count() + 1;
        let start = before.rfind('\n').map_or(0, |index| index + 1);
        let column = before[start..].chars().count() + 1;
        format!(
            "{why}: line {line} column {column} (char {})",
            before.chars().count()
        )
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn value(&mut self) -> Parsed<Json> {
        for (word, value) in [
            ("null", Json::Null),
            ("true", Json::Bool(true)),
            ("false", Json::Bool(false)),
            ("NaN", Json::Float(f64::NAN)),
            ("Infinity", Json::Float(f64::INFINITY)),
            ("-Infinity", Json::Float(f64::NEG_INFINITY)),
        ] {
            if self.text[self.at..].starts_with(word) {
                self.at += word.len();
                return Ok(value);
            }
        }
        match self.peek() {
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(open @ (b'{' | b'[')) => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err("maximum recursion depth exceeded".into());
                }
                let value = if open == b'{' {
                    self.dict()
                } else {
                    self.list()
                };
                self.depth -= 1;
                value
            }
            _ => self.number(),
        }
    }

    fn number(&mut self) -> Parsed<Json> {
        let start = self.at;
        let digits = |reader: &mut Self| {
            let from = reader.at;
            while matches!(reader.peek(), Some(b'0'..=b'9')) {
                reader.at += 1;
            }
            reader.at > from
        };
        if self.peek() == Some(b'-') {
            self.at += 1;
        }
        let whole = if self.peek() == Some(b'0') {
            self.at += 1;
            true
        } else {
            digits(self)
        };
        if !whole {
            self.at = start;
            return Err(self.fail("Expecting value", start));
        }
        let mut float = false;
        // A fraction or exponent counts only when it is complete; otherwise the number ends before it.
        let mut end = self.at;
        if self.peek() == Some(b'.') {
            self.at += 1;
            if digits(self) {
                float = true;
                end = self.at;
            }
            self.at = end;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if digits(self) {
                float = true;
                end = self.at;
            }
            self.at = end;
        }
        let text = &self.text[start..end];
        if !float {
            if let Ok(value) = text.parse() {
                return Ok(Json::Int(value));
            }
            let digits = text.trim_start_matches('-').len();
            if digits > MAX_DIGITS {
                return Err(format!(
                    "Exceeds the limit ({MAX_DIGITS} digits) for integer string conversion: value has {digits} digits"
                ));
            }
            self.lossy = true;
        }
        let value: f64 = text
            .parse()
            .map_err(|_| self.fail("Expecting value", start))?;
        self.lossy |= value.is_infinite();
        Ok(Json::Float(value))
    }

    fn list(&mut self) -> Parsed<Json> {
        let mut rows = Vec::new();
        self.at += 1;
        self.space();
        if self.peek() == Some(b']') {
            self.at += 1;
            return Ok(Json::List(rows));
        }
        loop {
            rows.push(self.value()?);
            self.space();
            match self.peek() {
                Some(b']') => {
                    self.at += 1;
                    return Ok(Json::List(rows));
                }
                Some(b',') => {
                    let comma = self.at;
                    self.at += 1;
                    self.space();
                    if self.peek() == Some(b']') {
                        return Err(self.fail("Illegal trailing comma before end of array", comma));
                    }
                }
                _ => return Err(self.fail("Expecting ',' delimiter", self.at)),
            }
        }
    }

    fn dict(&mut self) -> Parsed<Json> {
        const NAME: &str = "Expecting property name enclosed in double quotes";
        let mut rows: Vec<(String, Json)> = Vec::new();
        let mut places = std::collections::HashMap::new();
        self.at += 1;
        self.space();
        if self.peek() == Some(b'}') {
            self.at += 1;
            return Ok(Json::Dict(rows));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err(self.fail(NAME, self.at));
            }
            let key = self.string()?;
            self.space();
            if self.peek() != Some(b':') {
                return Err(self.fail("Expecting ':' delimiter", self.at));
            }
            self.at += 1;
            self.space();
            let value = self.value()?;
            // A repeated key keeps its first place and its last value, as in a Python dict.
            match places.get(&key) {
                Some(&place) => {
                    let row: &mut (String, Json) = &mut rows[place];
                    row.1 = value;
                }
                None => {
                    places.insert(key.clone(), rows.len());
                    rows.push((key, value));
                }
            }
            self.space();
            match self.peek() {
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Json::Dict(rows));
                }
                Some(b',') => {
                    let comma = self.at;
                    self.at += 1;
                    self.space();
                    if self.peek() == Some(b'}') {
                        return Err(self.fail("Illegal trailing comma before end of object", comma));
                    }
                }
                _ => return Err(self.fail("Expecting ',' delimiter", self.at)),
            }
        }
    }

    fn string(&mut self) -> Parsed<String> {
        let open = self.at;
        self.at += 1;
        let mut out = String::new();
        loop {
            let rest = &self.text[self.at..];
            let Some(stop) = rest.find(|c: char| c == '"' || c == '\\' || c < ' ') else {
                return Err(self.fail("Unterminated string starting at", open));
            };
            out.push_str(&rest[..stop]);
            self.at += stop;
            match self.peek() {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(out);
                }
                Some(b'\\') => out.push(self.escape(open)?),
                _ => return Err(self.fail("Invalid control character at", self.at)),
            }
        }
    }

    fn escape(&mut self, open: usize) -> Parsed<char> {
        let slash = self.at;
        self.at += 1;
        let Some(kind) = self.text[self.at..].chars().next() else {
            return Err(self.fail("Unterminated string starting at", open));
        };
        self.at += kind.len_utf8();
        Ok(match kind {
            '"' | '\\' | '/' => kind,
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let high = self.hex(slash)?;
                if (0xd800..0xdc00).contains(&high) && self.text[self.at..].starts_with("\\u") {
                    let back = self.at;
                    self.at += 2;
                    let low = self.hex(back)?;
                    if (0xdc00..0xe000).contains(&low) {
                        let code = 0x10000 + ((high - 0xd800) << 10) + (low - 0xdc00);
                        return Ok(char::from_u32(code).unwrap_or('\u{fffd}'));
                    }
                    self.at = back;
                }
                char::from_u32(high).unwrap_or_else(|| {
                    self.lossy = true;
                    '\u{fffd}'
                })
            }
            _ => return Err(self.fail("Invalid \\escape", slash)),
        })
    }

    fn hex(&mut self, slash: usize) -> Parsed<u32> {
        let digits = self.text.get(self.at..self.at + 4);
        let digits = digits.filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(code) = digits.and_then(|d| u32::from_str_radix(d, 16).ok()) else {
            return Err(self.fail("Invalid \\uXXXX escape", slash + 1));
        };
        self.at += 4;
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exact_reading_refuses_what_would_change() {
        for text in [r#"["\ud800"]"#, "1e999", "9223372036854775808"] {
            assert!(parse(text).is_ok() && parse_exact(text).is_err(), "{text}");
        }
        assert!(parse_exact(r#"{"a": ["\ud83d\ude00", 1.5, -7]}"#).is_ok());
    }

    #[test]
    fn a_whole_number_is_as_long_as_python_reads() {
        assert!(parse(&format!("-{}", "9".repeat(4300))).is_ok());
        assert!(parse(&"9".repeat(4301)).is_err());
        assert!(parse(&format!("{}.5", "9".repeat(5000))).is_ok());
    }

    #[test]
    fn accepts_what_python_accepts() {
        let deep = format!("{}{}", "[".repeat(300), "]".repeat(300));
        assert!(parse(&deep).is_ok());
        for (text, dumped) in [
            ("[NaN, -Infinity, 1e400]", "[NaN, -Infinity, Infinity]"),
            ("[-0, -0.0, 0.1, 5e-324]", "[0, -0.0, 0.1, 5e-324]"),
            ("7.450580596923828e-09", "7.450580596923828e-09"),
            (r#"{"a":1,"b":2,"a":3}"#, r#"{"a": 3, "b": 2}"#),
            (r#""\ud83d\ude00\/""#, r#""\ud83d\ude00/""#),
            (r#""\ud83dx""#, r#""\ufffdx""#),
            (" \n\t[ ] ", "[]"),
        ] {
            assert_eq!(parse(text).unwrap().dumps(false, true), dumped, "{text}");
        }
    }

    /// Expected text: `json.loads()` in CPython 3.13.
    #[test]
    fn errors_read_like_python() {
        for (text, error) in [
            ("", "Expecting value: line 1 column 1 (char 0)"),
            (
                "[1,]",
                "Illegal trailing comma before end of array: line 1 column 3 (char 2)",
            ),
            (
                "{\"é\":1,\n}",
                "Illegal trailing comma before end of object: line 1 column 7 (char 6)",
            ),
            (
                "{a:1}",
                "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)",
            ),
            (
                "{\"a\" 1}",
                "Expecting ':' delimiter: line 1 column 6 (char 5)",
            ),
            (
                "[1\n 2]",
                "Expecting ',' delimiter: line 2 column 2 (char 4)",
            ),
            (
                "\"ab",
                "Unterminated string starting at: line 1 column 1 (char 0)",
            ),
            (
                "\"a\nb\"",
                "Invalid control character at: line 1 column 3 (char 2)",
            ),
            ("\"\\x\"", "Invalid \\escape: line 1 column 2 (char 1)"),
            (
                "\"\\u12g4\"",
                "Invalid \\uXXXX escape: line 1 column 3 (char 2)",
            ),
            ("1 2", "Extra data: line 1 column 3 (char 2)"),
            ("1.", "Extra data: line 1 column 2 (char 1)"),
            ("01", "Extra data: line 1 column 2 (char 1)"),
        ] {
            assert_eq!(parse(text).unwrap_err(), error, "{text}");
        }
    }
}
