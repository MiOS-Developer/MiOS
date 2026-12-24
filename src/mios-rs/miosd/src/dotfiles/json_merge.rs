// AI-hint: Rust json-merge kind of the dotfiles engine: string-aware JSONC strip, order-preserving parse, deep merge with merge-by-key arrays, python-compatible pretty print; refuses an unparseable base (exit 2).
// AI-related: usr/libexec/mios/mios-dotfiles-render, usr/share/mios/theme/fixtures/windows-terminal-settings.base.json, usr/share/mios/theme/fixtures/vscode-settings.base.json, src/mios-rs/miosd/tests/dotfiles_golden.rs
// AI-functions: jsonc_to_json, parse, json_merge, deep_merge, array_merge_by_key, detect_indent, dump
//! The `json-merge` kind: the MiOS-owned JSON subtree spliced onto a foreign
//! JSONC document (VS Code `settings.json`, Windows Terminal `settings.json`).
//!
//! Foreign keys keep their order and their number spelling; the owned subtree
//! wins per key; arrays are replaced wholesale EXCEPT at a pointer listed in
//! [`ARRAY_MERGE_KEYS`], where they merge BY KEY so the operator's other
//! entries (their own Windows Terminal schemes) survive. A base that does not
//! parse is refused with exit 2 and nothing is written. The module owns its
//! ordered JSON value because key order must round-trip and `serde_json`'s map
//! is sorted without the `preserve_order` feature. Pure: no file or env access.

use std::fmt;

/// JSON pointers merged by a key field instead of replaced wholesale.
pub const ARRAY_MERGE_KEYS: &[(&str, &str)] = &[("/schemes", "name")];

/// Exit code for an unparseable foreign base: write NOTHING.
pub const EXIT_BASE_UNPARSEABLE: i32 = 2;
/// Exit code for an unparseable MiOS-owned subtree (a template bug).
pub const EXIT_OWNED_UNPARSEABLE: i32 = 3;

#[derive(Debug)]
pub struct MergeError {
    pub exit: i32,
    pub message: String,
}

impl fmt::Display for MergeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MergeError {}

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    /// The number exactly as spelled in the source.
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

/// Strip `//` and `/* */` comments and trailing commas without touching a
/// string literal, so `https://x` and a comma inside a value survive.
pub fn jsonc_to_json(text: &str) -> String {
    let t: Vec<char> = text.chars().collect();
    let n = t.len();
    let mut out: Vec<char> = Vec::with_capacity(n);
    let (mut i, mut in_string, mut escape) = (0usize, false, false);
    while i < n {
        let c = t[i];
        if in_string {
            out.push(c);
            if escape {
                escape = false;
            } else if c == '\\' {
                escape = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < n && t[i + 1] == '/' {
            i += 2;
            while i < n && t[i] != '\r' && t[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < n && t[i + 1] == '*' {
            i += 2;
            while i + 1 < n && !(t[i] == '*' && t[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if c == '}' || c == ']' {
            let mut j = out.len();
            while j > 0 && matches!(out[j - 1], ' ' | '\t' | '\r' | '\n') {
                j -= 1;
            }
            if j > 0 && out[j - 1] == ',' {
                out.remove(j - 1);
            }
            out.push(c);
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.into_iter().collect()
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at byte {}", self.i))
    }
    fn lit(&mut self, word: &str, v: Json) -> Result<Json, String> {
        if self.s[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(v)
        } else {
            self.err("invalid literal")
        }
    }
    fn value(&mut self, depth: usize) -> Result<Json, String> {
        if depth > 512 {
            return self.err("nesting too deep");
        }
        self.ws();
        match self.s.get(self.i) {
            None => self.err("unexpected end"),
            Some(b'{') => {
                self.i += 1;
                let mut obj: Vec<(String, Json)> = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Json::Obj(obj));
                }
                loop {
                    self.ws();
                    if self.s.get(self.i) != Some(&b'"') {
                        return self.err("expected property name");
                    }
                    let k = self.string()?;
                    self.ws();
                    if self.s.get(self.i) != Some(&b':') {
                        return self.err("expected ':'");
                    }
                    self.i += 1;
                    let v = self.value(depth + 1)?;
                    match obj.iter_mut().find(|(ek, _)| *ek == k) {
                        Some(slot) => slot.1 = v, // duplicate key: last value, first position
                        None => obj.push((k, v)),
                    }
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Json::Obj(obj));
                        }
                        _ => return self.err("expected ',' or '}'"),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut arr = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Json::Arr(arr));
                }
                loop {
                    arr.push(self.value(depth + 1)?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Json::Arr(arr));
                        }
                        _ => return self.err("expected ',' or ']'"),
                    }
                }
            }
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.lit("true", Json::Bool(true)),
            Some(b'f') => self.lit("false", Json::Bool(false)),
            Some(b'n') => self.lit("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => self.err("unexpected character"),
        }
    }
    fn digits(&mut self) -> usize {
        let st = self.i;
        while self.s.get(self.i).is_some_and(u8::is_ascii_digit) {
            self.i += 1;
        }
        self.i - st
    }
    fn number(&mut self) -> Result<Json, String> {
        let st = self.i;
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        if self.s.get(self.i) == Some(&b'0') {
            self.i += 1;
        } else if self.digits() == 0 {
            return self.err("invalid number");
        }
        if self.s.get(self.i) == Some(&b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return self.err("invalid number");
            }
        }
        if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if self.digits() == 0 {
                return self.err("invalid number");
            }
        }
        Ok(Json::Num(
            String::from_utf8_lossy(&self.s[st..self.i]).into_owned(),
        ))
    }
    fn hex4(&mut self) -> Result<u32, String> {
        let h = self
            .s
            .get(self.i..self.i + 4)
            .and_then(|b| std::str::from_utf8(b).ok());
        match h.and_then(|h| u32::from_str_radix(h, 16).ok()) {
            Some(v) => {
                self.i += 4;
                Ok(v)
            }
            None => self.err("invalid \\u escape"),
        }
    }
    fn string(&mut self) -> Result<String, String> {
        self.i += 1; // opening quote
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&b) = self.s.get(self.i) else {
                return self.err("unterminated string");
            };
            self.i += 1;
            match b {
                b'"' => return String::from_utf8(out).map_err(|e| e.to_string()),
                b'\\' => {
                    let Some(&e) = self.s.get(self.i) else {
                        return self.err("unterminated string");
                    };
                    self.i += 1;
                    let ch = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let mut cp = self.hex4()?;
                            if (0xD800..0xDC00).contains(&cp)
                                && self.s[self.i..].starts_with(b"\\u")
                            {
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return self.err("invalid surrogate pair");
                                }
                                cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                            }
                            match char::from_u32(cp) {
                                Some(c) => c,
                                None => return self.err("lone surrogate"),
                            }
                        }
                        _ => return self.err("invalid escape"),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                }
                0..=0x1f => return self.err("control character in string"),
                _ => out.push(b),
            }
        }
    }
}

/// Parse strict JSON (run [`jsonc_to_json`] first for JSONC).
pub fn parse(text: &str) -> Result<Json, String> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return p.err("extra data");
    }
    Ok(v)
}

fn array_merge_by_key(base: &[Json], owned: &[Json], key: &str) -> Vec<Json> {
    let keyed = |v: &Json| match v {
        Json::Obj(o) => o.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone()),
        _ => None,
    };
    // Owned order of first appearance; the last owned element wins a duplicate key.
    let mut owned_by_key: Vec<(Json, &Json)> = Vec::new();
    for item in owned {
        let k = keyed(item).expect("checked by keyed_object_list");
        match owned_by_key.iter_mut().find(|(ek, _)| *ek == k) {
            Some(slot) => slot.1 = item,
            None => owned_by_key.push((k, item)),
        }
    }
    let mut matched = vec![false; owned_by_key.len()];
    let mut out = Vec::with_capacity(base.len() + owned_by_key.len());
    for item in base {
        let k = keyed(item).expect("checked by keyed_object_list");
        match owned_by_key.iter().position(|(ek, _)| *ek == k) {
            Some(p) => {
                out.push(deep_merge(item, owned_by_key[p].1, ""));
                matched[p] = true;
            }
            None => out.push(item.clone()),
        }
    }
    for (p, (_, item)) in owned_by_key.iter().enumerate() {
        if !matched[p] {
            out.push((*item).clone());
        }
    }
    out
}

fn keyed_object_list(a: &[Json], b: &[Json], key: &str) -> bool {
    let ok = |v: &Json| matches!(v, Json::Obj(o) if o.iter().any(|(k, _)| k == key));
    a.iter().all(ok) && b.iter().all(ok)
}

/// Deep-merge `owned` onto `base`; `pointer` is the JSON pointer of this node.
pub fn deep_merge(base: &Json, owned: &Json, pointer: &str) -> Json {
    let (Json::Obj(b), Json::Obj(o)) = (base, owned) else {
        return owned.clone();
    };
    let mut merged = b.clone();
    for (k, v) in o {
        let child = format!("{pointer}/{k}");
        let slot = merged.iter().position(|(mk, _)| mk == k);
        let new = match slot.map(|p| &merged[p].1) {
            Some(cur @ Json::Obj(_)) if matches!(v, Json::Obj(_)) => deep_merge(cur, v, &child),
            Some(Json::Arr(cur)) => match (ARRAY_MERGE_KEYS.iter().find(|(p, _)| *p == child), v) {
                (Some((_, key)), Json::Arr(ov)) if keyed_object_list(cur, ov, key) => {
                    Json::Arr(array_merge_by_key(cur, ov, key))
                }
                _ => v.clone(),
            },
            _ => v.clone(),
        };
        match slot {
            Some(p) => merged[p].1 = new,
            None => merged.push((k.clone(), new)),
        }
    }
    Json::Obj(merged)
}

/// Indent unit of the base document: a leading tab, else its space count; 2 by default.
pub fn detect_indent(text: &str) -> String {
    let is_break = |c: char| {
        matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        )
    };
    for raw in text.split(is_break) {
        if raw.trim().is_empty() {
            continue;
        }
        let lead = &raw[..raw.len() - raw.trim_start().len()];
        if lead.is_empty() {
            continue;
        }
        return if lead.starts_with('\t') {
            "\t".to_string()
        } else {
            " ".repeat(lead.chars().count())
        };
    }
    "  ".to_string()
}

fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn dump(v: &Json, indent: &str, level: usize, out: &mut String) {
    let pad = |n: usize, out: &mut String| {
        out.push('\n');
        for _ in 0..n {
            out.push_str(indent);
        }
    };
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Num(n) => out.push_str(n),
        Json::Str(s) => dump_str(s, out),
        Json::Arr(a) if a.is_empty() => out.push_str("[]"),
        Json::Obj(o) if o.is_empty() => out.push_str("{}"),
        Json::Arr(a) => {
            out.push('[');
            for (i, e) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(level + 1, out);
                dump(e, indent, level + 1, out);
            }
            pad(level, out);
            out.push(']');
        }
        Json::Obj(o) => {
            out.push('{');
            for (i, (k, e)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(level + 1, out);
                dump_str(k, out);
                out.push_str(": ");
                dump(e, indent, level + 1, out);
            }
            pad(level, out);
            out.push('}');
        }
    }
}

/// Splice the MiOS-owned subtree onto a foreign JSONC base and return pretty
/// JSON (base indent, trailing newline). An unparseable base is exit 2 and the
/// caller writes nothing; an unparseable owned subtree is exit 3.
pub fn json_merge(owned_text: &str, base_text: &str) -> Result<String, MergeError> {
    let owned = parse(&jsonc_to_json(owned_text)).map_err(|e| MergeError {
        exit: EXIT_OWNED_UNPARSEABLE,
        message: format!(
            "FATAL: MiOS-owned json-merge subtree did not parse as JSON (template bug): {e}"
        ),
    })?;
    let base = parse(&jsonc_to_json(base_text)).map_err(|e| MergeError {
        exit: EXIT_BASE_UNPARSEABLE,
        message: format!(
            "REFUSED: json-merge base did not parse as JSON(C) ({e}) -- writing NOTHING (never corrupt an unreadable file)"
        ),
    })?;
    let merged = deep_merge(&base, &owned, "");
    let mut out = String::new();
    dump(&merged, &detect_indent(base_text), 0, &mut out);
    out.push('\n');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_merge_keeps_urls_and_foreign_schemes_and_refuses_bad_json() {
        let jsonc = "{\"u\": \"https://x/*y*/,}\", // c\n \"a\": [1,],}";
        assert_eq!(
            parse(&jsonc_to_json(jsonc)).unwrap(),
            parse("{\"u\":\"https://x/*y*/,}\",\"a\":[1]}").unwrap(),
            "url in a string survives the comment strip"
        );
        for (label, owned, base, want) in [
            (
                "schemes merge by name",
                r#"{"schemes":[{"name":"MiOS","x":2},{"name":"New"}]}"#,
                r#"{"k":1,"schemes":[{"name":"Campbell","x":1},{"name":"MiOS","x":0,"z":9}]}"#,
                Ok(
                    r#"{"k":1,"schemes":[{"name":"Campbell","x":1},{"name":"MiOS","x":2,"z":9},{"name":"New"}]}"#,
                ),
            ),
            ("unparseable base", "{}", "{\"a\": ", Err(2)),
            ("unparseable owned", "{", "{}", Err(3)),
        ] {
            let got = json_merge(owned, base).map(|out| parse(&out).unwrap());
            let want = want.map(|text| parse(text).unwrap());
            assert_eq!(got.map_err(|e| e.exit), want, "{label}");
        }
    }
}
