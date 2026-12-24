// AI-hint: Asserts every top-level mios.toml table has an access-shaped consumer or sits in the shrink-only [ssot_tables] register; subscript evidence requires the subscripted value to BE the parsed SSOT.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, tests/drift-gate-negatives.sh

use crate::Report;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

const CHECK: &str = "no-inert-ssot-tables";
const SSOT: &str = "usr/share/mios/mios.toml";
const CODE_EXT: [&str; 7] = [".py", ".sh", ".ps1", ".rs", ".js", ".ts", ".mjs"];
const NON_CONSUMER_DIRS: [&str; 3] = ["docs/", "usr/share/doc/", "usr/share/mios/reference/"];
/// concat! so the contiguous marker never appears here (task_945).
const GENERATED: &str = concat!("# GENERATED IN FULL", " from usr/share/mios/mios.toml");

fn report(ok: bool, summary: String, findings: Vec<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary,
        findings,
    }
}

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// Every `MIOS_<TABLE>_<TOKEN>` token this table's own key names could project.
fn key_tokens(v: &toml::Value, out: &mut BTreeSet<String>) {
    if let Some(t) = v.as_table() {
        for (k, sub) in t {
            for tok in k.to_uppercase().replace('-', "_").split('_') {
                if !tok.is_empty() {
                    out.insert(tok.to_string());
                }
            }
            key_tokens(sub, out);
        }
    }
}

/// End offsets of `needle` in `hay` on identifier boundaries.
fn occurrences(hay: &str, needle: &str) -> Vec<usize> {
    let bytes = hay.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = hay[from..].find(needle) {
        let s = from + i;
        let e = s + needle.len();
        let before_ok = s == 0 || !(bytes[s - 1].is_ascii_alphanumeric() || bytes[s - 1] == b'_');
        let after_ok = e >= bytes.len() || !(bytes[e].is_ascii_alphanumeric() || bytes[e] == b'_');
        if before_ok && after_ok {
            out.push(e);
        }
        from = e;
    }
    out
}

/// `needle` appearing in `hay` on identifier boundaries.
#[cfg(test)]
fn word_in(hay: &str, needle: &str) -> bool {
    !occurrences(hay, needle).is_empty()
}

/// How far a bracket scan may run: one statement, not the file.
const SCAN: usize = 8000;

/// The closer matching the opener at `open`, quote-aware.
fn close_of(b: &[u8], open: usize) -> Option<usize> {
    enclosing_close(b, open + 1)
}

/// The first closer that leaves the bracket level `from` sits in.
fn enclosing_close(b: &[u8], from: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut i = from;
    let end = b.len().min(from + SCAN);
    while i < end {
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
            }
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < end && b[i] != q && b[i] != b'\n' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Top-level comma-separated spans between `open` and its closer `close`.
fn split_args(b: &[u8], open: usize, close: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = open + 1;
    let mut i = start;
    while i < close {
        match b[i] {
            b'(' | b'[' | b'{' => i = close_of(b, i).unwrap_or(close).min(close),
            b',' => {
                out.push((start, i));
                start = i + 1;
            }
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < close && b[i] != q && b[i] != b'\n' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
            }
            _ => {}
        }
        i += 1;
    }
    if start < close {
        out.push((start, close));
    }
    out
}

/// What the postfix chain after a value does first.
#[derive(Debug, PartialEq)]
enum Hop {
    /// Nothing descends: the value is still the whole parse.
    Whole,
    /// It reads this literal key: the result is that sub-table.
    Key(String),
    /// It descends by something that is not a literal key.
    Opaque,
}

/// Walk the postfix chain that starts at `at` (just past a value that IS the
/// parsed SSOT) and report its FIRST descent. `d["a"]["b"]` reads [a]; the
/// second subscript indexes a sub-table and is never looked at (task_945).
/// A value passed as an argument (`f(d)["a"]`) keeps its chain past the call.
fn chain(text: &str, at: usize, re: &Res) -> Hop {
    let b = text.as_bytes();
    let mut i = at;
    let mut seen_method = false;
    let lit = |from: usize| -> Hop {
        match re
            .lit
            .captures(&text[from..text.floor_char_boundary((from + 200).min(b.len()))])
        {
            Some(c) => c
                .get(1)
                .map_or(Hop::Opaque, |m| Hop::Key(m.as_str().to_string())),
            None => Hop::Opaque,
        }
    };
    loop {
        while matches!(b.get(i), Some(b' ') | Some(b'\t')) {
            i += 1;
        }
        // A newline continues the chain only into a leading `.method`.
        if matches!(b.get(i), Some(b'\n') | Some(b'\r')) {
            let mut k = i;
            while b.get(k).is_some_and(u8::is_ascii_whitespace) {
                k += 1;
            }
            if b.get(k) != Some(&b'.') {
                return Hop::Whole;
            }
            i = k;
        }
        match b.get(i) {
            Some(b'?') => i += 1,
            // the closing quote of a path literal the seed matched inside
            Some(b'"') | Some(b'\'') if i == at => i += 1,
            Some(b')') => i += 1,
            Some(b',') => match enclosing_close(b, i) {
                Some(c) if b[c] == b')' => i = c + 1,
                _ => return Hop::Whole,
            },
            Some(b'(') => {
                let Some(close) = close_of(b, i) else {
                    return Hop::Whole;
                };
                // a closure handed to a chained method may descend for it
                if seen_method && re.sub.is_match(&text[i..close]) {
                    return Hop::Opaque;
                }
                i = close + 1;
            }
            Some(b'[') => {
                let mut k = i + 1;
                while matches!(b.get(k), Some(b' ') | Some(b'\t')) {
                    k += 1;
                }
                if b.get(k).is_some_and(u8::is_ascii_digit) {
                    // `load()[0]`: a tuple slot, still the whole parse
                    match close_of(b, i) {
                        Some(c) => i = c + 1,
                        None => return Hop::Whole,
                    }
                } else {
                    return lit(i + 1);
                }
            }
            Some(b':') if b.get(i + 1) == Some(&b':') => {
                i += 2;
                if b.get(i) == Some(&b'<') {
                    let mut depth = 0usize;
                    while i < b.len() {
                        match b[i] {
                            b'<' => depth += 1,
                            b'>' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            b'\n' => return Hop::Whole,
                            _ => {}
                        }
                        i += 1;
                    }
                    i += 1;
                } else {
                    while b
                        .get(i)
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                    {
                        i += 1;
                    }
                }
            }
            Some(b'.') => {
                let mut k = i + 1;
                while matches!(b.get(k), Some(b' ') | Some(b'\t')) {
                    k += 1;
                }
                let s = k;
                while b
                    .get(k)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_')
                {
                    k += 1;
                }
                if k == s {
                    return Hop::Whole;
                }
                let ident = &text[s..k];
                if matches!(ident, "get" | "get_mut" | "pointer" | "pop") && b.get(k) == Some(&b'(')
                {
                    return lit(k + 1);
                }
                seen_method = true;
                i = k;
            }
            _ => return Hop::Whole,
        }
    }
}

/// An expression that may yield the parse: its span, and what its own load
/// calls say on their own (`Some(true)` whole, `Some(false)` descends).
struct Expr {
    start: usize,
    end: usize,
    load: Option<bool>,
}

fn expr(text: &str, start: usize, end: usize, re: &Res) -> Expr {
    let b = text.as_bytes();
    let mut load = None;
    for m in re.load.find_iter(&text[start..end]) {
        // `_toml_section("a")` returns [a], never the root.
        if m.as_str().starts_with("_toml_section") {
            load = Some(false);
            break;
        }
        let mut at = start + m.end();
        if m.as_str().ends_with('(') {
            match close_of(b, at - 1) {
                Some(c) => at = c + 1,
                None => {
                    load.get_or_insert(true);
                    continue;
                }
            }
        }
        if chain(text, at, re) != Hop::Whole {
            load = Some(false);
            break;
        }
        load.get_or_insert(true);
    }
    Expr { start, end, load }
}

/// Does `e` evaluate to the WHOLE parse? Any reference that descends
/// (`data["logging"]`, `load().get("x")`) makes it a sub-table instead, so the
/// name bound from it is not an SSOT holder (task_945).
fn is_root(
    text: &str,
    e: &Expr,
    names: &BTreeSet<String>,
    loaders: &BTreeSet<String>,
    re: &Res,
) -> bool {
    if e.load == Some(false) {
        return false;
    }
    let src = &text[e.start..e.end];
    let b = text.as_bytes();
    let mut any = e.load == Some(true);
    for l in loaders {
        for o in occurrences(src, l) {
            let mut k = e.start + o;
            while matches!(b.get(k), Some(b' ') | Some(b'\t')) {
                k += 1;
            }
            if b.get(k) == Some(&b'(') {
                if chain(text, e.start + o, re) != Hop::Whole {
                    return false;
                }
                any = true;
            }
        }
    }
    for n in names {
        for o in occurrences(src, n) {
            if chain(text, e.start + o, re) != Hop::Whole {
                return false;
            }
            any = true;
        }
    }
    any
}

/// A Python function: its parameters, the expressions it returns.
struct Def {
    name: String,
    params: Vec<String>,
    returns: Vec<Expr>,
}

fn defs(text: &str, re: &Res) -> Vec<Def> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    for c in re.def.captures_iter(text) {
        let (Some(whole), Some(name)) = (c.get(0), c.get(1)) else {
            continue;
        };
        let open = whole.end() - 1;
        let Some(close) = close_of(b, open) else {
            continue;
        };
        let params = split_args(b, open, close)
            .into_iter()
            .map(|(s, e)| {
                text[s..e]
                    .trim()
                    .trim_start_matches('*')
                    .chars()
                    .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
                    .collect::<String>()
            })
            .collect();
        // The body: every following line indented deeper than the `def`.
        let line_start = text[..whole.start()].rfind('\n').map_or(0, |n| n + 1);
        let indent =
            whole.as_str().len() - whole.as_str().trim_start().len() + (whole.start() - line_start);
        let mut body_end = text[close..]
            .find('\n')
            .map_or(text.len(), |n| close + n + 1);
        let body_start = body_end;
        for line in text[body_start..].split_inclusive('\n') {
            let lead = line.len() - line.trim_start().len();
            if !line.trim().is_empty() && lead <= indent {
                break;
            }
            body_end += line.len();
        }
        let returns = re
            .ret
            .captures_iter(&text[body_start..body_end])
            .filter_map(|r| r.get(1))
            .map(|m| expr(text, body_start + m.start(), body_start + m.end(), re))
            .collect();
        out.push(Def {
            name: name.as_str().to_string(),
            params,
            returns,
        });
    }
    out
}

/// Names holding the WHOLE parsed SSOT, and the helpers returning it, closed
/// transitively: through bindings, through `return`, and through a parameter
/// a caller in this file fills with the parse (task_945).
fn ssot_names(text: &str, re: &Res) -> (BTreeSet<String>, BTreeSet<String>) {
    let b = text.as_bytes();
    // Scan bindings ONCE: the fixpoint must not re-scan (quadratic).
    let mut binds: Vec<(String, Expr)> = Vec::new();
    for re_bind in [&re.bind, &re.bindkw, &re.iflet, &re.forin] {
        for c in re_bind.captures_iter(text) {
            if let (Some(n), Some(e)) = (c.get(1), c.get(2)) {
                binds.push((n.as_str().to_string(), expr(text, e.start(), e.end(), re)));
            }
        }
    }
    let defs = defs(text, re);
    // Arguments at each plain call of a function defined here, by parameter.
    let mut args: Vec<(String, Expr)> = Vec::new();
    if defs.iter().any(|d| !d.params.is_empty()) {
        let by_name: BTreeMap<&str, &Def> = defs.iter().map(|d| (d.name.as_str(), d)).collect();
        for c in re.call.captures_iter(text) {
            let (Some(whole), Some(name)) = (c.get(0), c.get(1)) else {
                continue;
            };
            let Some(def) = by_name.get(name.as_str()) else {
                continue;
            };
            let s = name.start();
            if s > 0 && b[s - 1] == b'.' || text[..s].trim_end().ends_with("def") {
                continue;
            }
            let open = whole.end() - 1;
            let Some(close) = close_of(b, open) else {
                continue;
            };
            for (i, (s, e)) in split_args(b, open, close).into_iter().enumerate() {
                if let Some(p) = def.params.get(i).filter(|p| !p.is_empty()) {
                    args.push((p.clone(), expr(text, s, e, re)));
                }
            }
        }
    }

    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut loaders: BTreeSet<String> = BTreeSet::new();
    loop {
        let before = (names.len(), loaders.len());
        for (n, e) in binds.iter().chain(args.iter()) {
            if !names.contains(n) && is_root(text, e, &names, &loaders, re) {
                names.insert(n.clone());
            }
        }
        for d in &defs {
            if !loaders.contains(&d.name)
                && d.returns
                    .iter()
                    .any(|e| is_root(text, e, &names, &loaders, re))
            {
                loaders.insert(d.name.clone());
            }
        }
        if before == (names.len(), loaders.len()) {
            break;
        }
    }
    (names, loaders)
}

/// Table names this file reads OUT OF the SSOT: a subscript counts only when what
/// it indexes IS the whole parse, or a name bound to it (task_945).
fn ssot_keys(text: &str, re: &Res) -> BTreeSet<String> {
    let (names, loaders) = ssot_names(text, re);
    let b = text.as_bytes();
    let mut keys = BTreeSet::new();
    for c in re.sub.captures_iter(text) {
        let holder = c.get(1).map(|m| m.as_str()).unwrap_or("");
        if names.contains(holder) {
            if let Some(k) = c.get(2).or_else(|| c.get(3)) {
                keys.insert(k.as_str().to_string());
            }
        }
    }
    for c in re.value.captures_iter(text) {
        if names.contains(c.get(1).map(|m| m.as_str()).unwrap_or("")) {
            if let Some(key) = c.get(2) {
                keys.insert(key.as_str().to_string());
            }
        }
    }
    // Load-and-read in one expression: only the FIRST descent after the load
    // indexes the SSOT itself, so `load(..)["a"].get("b")` credits [a], never
    // top-level [b] (task_945).
    for m in re.load.find_iter(text) {
        if m.as_str().starts_with("_toml_section") {
            continue;
        }
        let mut at = m.end();
        if m.as_str().ends_with('(') {
            match close_of(b, at - 1) {
                Some(c) => at = c + 1,
                None => continue,
            }
        }
        if let Hop::Key(k) = chain(text, at, re) {
            keys.insert(k);
        }
    }
    if !loaders.is_empty() {
        for c in re.call.captures_iter(text) {
            if let Some(name) = c.get(1).filter(|n| loaders.contains(n.as_str())) {
                if let Hop::Key(k) = chain(text, name.end(), re) {
                    keys.insert(k);
                }
            }
        }
    }
    keys
}

/// Blank comments (`#`, `//`, `/* */`) and Python docstrings, keeping string
/// literals, offsets and newlines, so a comment naming an access shape credits
/// nothing (task_945). Slash comments reuse `rust_trivia`.
fn strip_trivia(text: &str, rel: &str) -> String {
    let b = text.as_bytes();
    let py = rel.ends_with(".py");
    let slash = [".rs", ".js", ".ts", ".mjs"]
        .iter()
        .any(|e| rel.ends_with(e));
    let rs = rel.ends_with(".rs");
    let sh = !py && !slash;
    let mut out = b.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for x in &mut out[from..to.min(b.len())] {
            if *x != b'\n' {
                *x = b' ';
            }
        }
    };
    let ident = |i: usize| i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_');
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if slash && c == b'/' && matches!(b.get(i + 1), Some(b'/') | Some(b'*')) {
            let j = rust_trivia(b, i);
            blank(&mut out, i, j);
            i = j.max(i + 1);
        } else if c == b'#' && !(rs || slash) {
            // shell: a comment only at a word start, so `$#` and `${#x}` survive
            if !sh || i == 0 || b[i - 1].is_ascii_whitespace() || b[i - 1] == b';' {
                let j = text[i..].find('\n').map_or(b.len(), |n| i + n);
                blank(&mut out, i, j);
                i = j;
            } else {
                i += 1;
            }
        } else if py && (text[i..].starts_with("\"\"\"") || text[i..].starts_with("'''")) {
            let q = &text[i..i + 3];
            let end = text[i + 3..].find(q).map_or(b.len(), |n| i + 3 + n + 3);
            let line_start = text[..i].rsplit('\n').next().unwrap_or("");
            if line_start.trim().is_empty() {
                blank(&mut out, i, end);
            }
            i = end;
        } else if rs && (c == b'"' || (c == b'r' && !(i > 0 && ident(i - 1)))) {
            match rust_string(text, i) {
                Some((end, _)) => i = end.max(i + 1),
                None => i += 1,
            }
        } else if rs && c == b'\'' {
            // char literal vs lifetime: only `'x'` / `'\x'` forms are literals
            i += if b.get(i + 1) == Some(&b'\\') {
                4
            } else if b.get(i + 2) == Some(&b'\'') {
                3
            } else {
                1
            };
        } else if c == b'"' || c == b'\'' || (c == b'`' && !py) {
            let multi = sh || c == b'`' || slash;
            let mut j = i + 1;
            while j < b.len() && b[j] != c && (multi || b[j] != b'\n') {
                j += if b[j] == b'\\' && !(sh && c == b'\'') {
                    2
                } else {
                    1
                };
            }
            i = (j + 1).min(b.len());
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// Skip Rust whitespace/comments without allowing a commented call to count.
fn rust_trivia(bytes: &[u8], mut at: usize) -> usize {
    loop {
        while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
            at += 1;
        }
        if bytes.get(at..at + 2) == Some(b"//") {
            while bytes.get(at).is_some_and(|b| *b != b'\n') {
                at += 1;
            }
        } else if bytes.get(at..at + 2) == Some(b"/*") {
            at += 2;
            let mut depth = 1;
            while at < bytes.len() && depth > 0 {
                match bytes.get(at..at + 2) {
                    Some(b"/*") => {
                        depth += 1;
                        at += 2;
                    }
                    Some(b"*/") => {
                        depth -= 1;
                        at += 2;
                    }
                    _ => at += 1,
                }
            }
        } else {
            return at;
        }
    }
}

/// Locate a whole Rust string, including raw strings. Ordinary pointer literals
/// must use JSON-compatible escapes; unsupported Rust escapes fail closed. Even
/// an undecodable literal is skipped whole, so quoted code cannot credit a table.
fn rust_string(text: &str, at: usize) -> Option<(usize, Option<String>)> {
    let bytes = text.as_bytes();
    if bytes.get(at) == Some(&b'r') {
        let mut quote = at + 1;
        while bytes.get(quote) == Some(&b'#') {
            quote += 1;
        }
        if bytes.get(quote) != Some(&b'"') {
            return None;
        }
        let suffix = format!("\"{}", "#".repeat(quote - at - 1));
        return Some(match text[quote + 1..].find(&suffix) {
            Some(end) => {
                let end = quote + 1 + end;
                (end + suffix.len(), Some(text[quote + 1..end].to_string()))
            }
            None => (bytes.len(), None),
        });
    }
    if bytes.get(at) != Some(&b'"') {
        return None;
    }
    let mut end = at + 1;
    let mut compatible = true;
    while end < bytes.len() {
        match bytes[end] {
            b'\\' => {
                compatible &= bytes
                    .get(end + 1)
                    .is_some_and(|b| matches!(b, b'"' | b'\\' | b'n' | b'r' | b't'));
                end += 2;
            }
            b'"' => {
                let value = if compatible {
                    serde_json::from_str(&text[at..=end]).ok()
                } else {
                    None
                };
                return Some((end + 1, value));
            }
            _ => end += 1,
        }
    }
    Some((bytes.len(), None))
}

/// Decode one RFC6901 segment exactly once (not a prefix or recursive replace).
fn pointer_segment(segment: &str) -> Option<String> {
    let mut decoded = String::new();
    let mut chars = segment.chars();
    while let Some(c) = chars.next() {
        decoded.push(if c == '~' {
            match chars.next()? {
                '0' => '~',
                '1' => '/',
                _ => return None,
            }
        } else {
            c
        });
    }
    Some(decoded)
}

/// Like a quoted REAL dotted key, a literal `.pointer("/table/key")` is
/// access-shaped evidence, not whole-program proof of the receiver's origin.
/// Require an actual Rust call outside comments/strings and two complete real
/// key segments. Existing parsed-binding rules still govern ordinary subscripts.
fn json_pointer_tables(text: &str, top: &toml::map::Map<String, toml::Value>) -> BTreeSet<String> {
    let bytes = text.as_bytes();
    let mut tables = BTreeSet::new();
    let mut at = 0;
    while at < bytes.len() {
        at = rust_trivia(bytes, at);
        if at >= bytes.len() {
            break;
        }
        if let Some((end, _)) = rust_string(text, at) {
            at = end;
            continue;
        }
        // Skip ordinary character literals, but not lifetimes such as 'a.
        if bytes[at] == b'\'' {
            let end = if bytes.get(at + 1) == Some(&b'\\') {
                at + 3
            } else {
                at + 1 + text[at + 1..].chars().next().map_or(0, char::len_utf8)
            };
            if bytes.get(end) == Some(&b'\'') {
                at = end + 1;
                continue;
            }
        }
        if bytes[at] == b'.' {
            let method = rust_trivia(bytes, at + 1);
            let open = rust_trivia(bytes, method + "pointer".len());
            if bytes.get(method..method + "pointer".len()) == Some(b"pointer")
                && bytes.get(open) == Some(&b'(')
            {
                let arg = rust_trivia(bytes, open + 1);
                if let Some((end, Some(path))) = rust_string(text, arg) {
                    let close = rust_trivia(bytes, end);
                    if bytes.get(close) == Some(&b')') {
                        if let Some(path) = path.strip_prefix('/') {
                            let segments: Option<Vec<String>> =
                                path.split('/').map(pointer_segment).collect();
                            if let Some(segments) = segments {
                                if let [table, key, ..] = segments.as_slice() {
                                    if top
                                        .get(table)
                                        .and_then(toml::Value::as_table)
                                        .is_some_and(|value| value.contains_key(key))
                                    {
                                        tables.insert(table.clone());
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        at += 1;
    }
    tables
}

/// Table -> (context-free evidence patterns, optional MIOS_<TABLE>_* projection rule).
type Pending = BTreeMap<String, (Vec<Regex>, Option<(Regex, BTreeSet<String>)>)>;

struct Res {
    load: Regex,
    bind: Regex,
    bindkw: Regex,
    iflet: Regex,
    forin: Regex,
    def: Regex,
    ret: Regex,
    call: Regex,
    lit: Regex,
    sub: Regex,
    value: Regex,
    ctx: Regex,
    test_path: Regex,
}

fn build_res() -> Option<Res> {
    // .ok()? not expect(): CI runs clippy -D warnings.
    Some(Res {
        // Seeds for "yields the SSOT"; full path only (task_945). resolve_merged is
        // the native resolver's twin of load_merged; operator_view / base_view are what
        // root code reads (vendor + host, plus only the operator tier's credential values
        // and enable toggles).
        load: Regex::new(
            r"(?:tomllib|toml|rtoml|tomlkit)\.loads?\(|toml::from_str|parse::<toml::(?:Table|Value)>|(?:load|resolve)_merged|_toml_section|mios_toml\.(?:load|resolve|operator_view|base_view)|load_mios_toml|MIOS_TOML|usr/share/mios/mios\.toml|\b_?ssot(?:_root)?\s*\(|\bload_ssot\s*\(",
        )
        .ok()?,
        bind: Regex::new(r"(?m)^[^\S\n]*([A-Za-z_]\w*)[^\S\n]*(?::[^=\n]+)?=[^\S\n]*(.*)$").ok()?,
        // Rust/TS binding forms; the bare form above cannot see them.
        bindkw: Regex::new(
            r"(?m)^[^\S\n]*(?:let|const|static|var)[^\S\n]+(?:mut[^\S\n]+)?([A-Za-z_]\w*)[^\S\n]*(?::[^=\n]+)?=[^\S\n]*(.*)$",
        )
        .ok()?,
        // `if let Ok(doc) = text.parse::<toml::Table>()`: Rust's fallible binding.
        iflet: Regex::new(
            r"(?m)^[^\S\n]*(?:\}[^\S\n]*else[^\S\n]+)?(?:if|while)[^\S\n]+let[^\S\n]+(?:Ok|Some)\([^\S\n]*(?:mut[^\S\n]+)?([A-Za-z_]\w*)[^\S\n]*\)[^\S\n]*=[^\S\n]*(.*)$",
        )
        .ok()?,
        forin: Regex::new(r"(?m)^[^\S\n]*for[^\S\n]+([A-Za-z_]\w*)[^\S\n]+in[^\S\n]+(.*)$").ok()?,
        def: Regex::new(r"(?m)^[^\S\n]*def[^\S\n]+([A-Za-z_]\w*)[^\S\n]*\(").ok()?,
        ret: Regex::new(r"(?m)^[^\S\n]*return[^\S\n]+(.*)$").ok()?,
        call: Regex::new(r"\b([A-Za-z_]\w*)[^\S\n]*\(").ok()?,
        lit: Regex::new(r#"^\s*["']([\w-]+)["']"#).ok()?,
        sub: Regex::new(r#"([A-Za-z_]\w*)?\s*(?:\[\s*["']([\w-]+)["']\s*\]|\.get\(\s*["']([\w-]+)["'])"#)
            .ok()?,
        value: Regex::new(r#"\bconfig_value\(\s*&?([A-Za-z_]\w*)\s*,\s*"root"\s*,\s*"(\w+)"\s*\)"#)
            .ok()?,
        ctx: Regex::new(r"mios\.toml|mios_toml|_toml_section|(?:load|resolve)_merged|MIOS_TOML")
            .ok()?,
        test_path: Regex::new(r"(^|/)tests?/|(^|/)test[-_]").ok()?,
    })
}

/// The non-subscript evidence shapes, which do not need SSOT context because each
/// names the table in a position only an SSOT read produces.
fn anywhere_patterns(table: &str, keys: &[String]) -> Vec<Regex> {
    let t = regex::escape(table);
    let mut out = Vec::new();
    if !keys.is_empty() {
        let alts: Vec<String> = keys.iter().map(|k| regex::escape(k)).collect();
        // a quoted dotted path is evidence only when it names a REAL key of the
        // table, so "git.exe" can never stand in for [git]
        if let Ok(r) = Regex::new(&format!(r#"["']{t}\.(?:{})\b"#, alts.join("|"))) {
            out.push(r);
        }
    }
    for p in [
        format!(r#"_toml_section\(\s*["']{t}["']"#),
        format!(r#"toml[-_]get\s+["']?{t}[.\s"']"#),
        format!(r#"toml[-_]value\S*\s+["']?{t}["'.\s]"#),
        format!(r#"-Section\s+["']{t}(?:\.[a-z0-9_]+)?["']"#),
        format!(r#"startswith\(\s*["']{t}\."#),
        format!(r"\\\[{t}\\\]"),
        // a hand parser comparing a line against this table's header
        format!(r#"==\s*["']\[{t}\]["']|["']\[{t}\]["']\s*=="#),
    ] {
        if let Ok(r) = Regex::new(&p) {
            out.push(r);
        }
    }
    out
}

pub fn check(root: &Path) -> Report {
    let ssot = root.join(SSOT);
    let raw = match std::fs::read_to_string(&ssot) {
        Ok(s) => s,
        Err(e) => return cannot_run(format!("{SSOT} unreadable: {e}")),
    };
    let data: toml::Value = match raw.parse() {
        Ok(v) => v,
        Err(e) => return cannot_run(format!("{SSOT} does not parse: {e}")),
    };
    let top = match data.as_table() {
        Some(t) => t,
        None => return cannot_run(format!("{SSOT} is not a table")),
    };

    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files"])
        .output();
    let listing = match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => return cannot_run("git ls-files failed -- the consumer corpus is unknown"),
    };

    let Some(re) = build_res() else {
        return cannot_run("a built-in pattern failed to compile");
    };
    let tables: BTreeSet<String> = top
        .iter()
        .filter(|(_, v)| v.is_table())
        .map(|(k, _)| k.clone())
        .collect();

    let mut pending: Pending = BTreeMap::new();
    for name in &tables {
        let val = &top[name];
        let keys: Vec<String> = val
            .as_table()
            .map(|t| t.keys().cloned().collect())
            .unwrap_or_default();
        let mut toks = BTreeSet::new();
        key_tokens(val, &mut toks);
        let var = if toks.is_empty() {
            None
        } else {
            Regex::new(&format!(
                r"MIOS_{}_([A-Z0-9_]+)",
                name.to_uppercase().replace('-', "_")
            ))
            .ok()
            .map(|r| (r, toks))
        };
        pending.insert(name.clone(), (anywhere_patterns(name, &keys), var));
    }

    let mut consumed: BTreeSet<String> = BTreeSet::new();
    // [dotfiles.registry.*].section is the SSOT's own consumer manifest: the
    // dotfiles renderer resolves each registered template from that table.
    if let Some(reg) = data
        .get("dotfiles")
        .and_then(|d| d.get("registry"))
        .and_then(|r| r.as_table())
    {
        for entry in reg.values() {
            if let Some(sec) = entry.get("section").and_then(|s| s.as_str()) {
                if tables.contains(sec) {
                    consumed.insert(sec.to_string());
                    pending.remove(sec);
                }
            }
        }
    }

    for rel in listing.lines() {
        if pending.is_empty() {
            break;
        }
        if rel == SSOT || re.test_path.is_match(rel) {
            continue;
        }
        if NON_CONSUMER_DIRS.iter().any(|d| rel.starts_with(d)) || rel.contains("/docs/") {
            continue;
        }
        let path = root.join(rel);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let is_code = CODE_EXT.iter().any(|e| rel.ends_with(e)) || bytes.starts_with(b"#!");
        if !is_code {
            continue;
        }
        let head_len = bytes.len().min(4096);
        let full = String::from_utf8_lossy(&bytes);
        if full[..full.floor_char_boundary(head_len)].contains(GENERATED) {
            continue;
        }
        // Comments and docstrings credit nothing (task_945).
        let text = strip_trivia(&full, rel);
        // Whether the file deals with the SSOT at all is asked of the RAW text: a
        // header naming mios.toml credits no table, it only admits the file's
        // real reads off a parse to be looked at.
        let ssot_file = re.ctx.is_match(&full);
        let keys = if ssot_file {
            ssot_keys(&text, &re)
        } else {
            BTreeSet::new()
        };

        let pointer_tables = if rel.ends_with(".rs") {
            json_pointer_tables(&text, top)
        } else {
            BTreeSet::new()
        };

        let hits: Vec<String> = pending
            .iter()
            .filter(|(name, (anywhere, var))| {
                anywhere.iter().any(|p| p.is_match(&text))
                    || keys.contains(name.as_str())
                    || pointer_tables.contains(name.as_str())
                    || var
                        .as_ref()
                        .map(|(r, toks)| {
                            r.captures_iter(&text).any(|c| {
                                c.get(1)
                                    .map(|m| m.as_str().split('_').any(|t| toks.contains(t)))
                                    .unwrap_or(false)
                            })
                        })
                        .unwrap_or(false)
            })
            .map(|(n, _)| n.clone())
            .collect();
        for h in hits {
            consumed.insert(h.clone());
            pending.remove(&h);
        }
    }

    let mut viol: Vec<String> = Vec::new();
    let reg_tbl = data.get("ssot_tables").and_then(|v| v.as_table());
    let (register, ceiling) = match reg_tbl {
        None => {
            viol.push(
                "[ssot_tables] is absent -- nothing bounds how many SSOT tables may sit dead \
                 with no consumer"
                    .into(),
            );
            (Vec::new(), None)
        }
        Some(t) => {
            let reg: Option<Vec<String>> =
                t.get("unconsumed").and_then(|v| v.as_array()).map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(|s| s.to_string()))
                        .collect()
                });
            let ceiling = t.get("max_unconsumed").and_then(|v| v.as_integer());
            if reg.is_none() {
                viol.push(
                    "[ssot_tables] declares no `unconsumed` key -- an implied empty register is \
                     indistinguishable from a forgotten one"
                        .into(),
                );
            }
            if ceiling.is_none() {
                viol.push(
                    "[ssot_tables].max_unconsumed is unset -- without a ceiling the register \
                     absorbs new breakage as fast as it appears"
                        .into(),
                );
            }
            (reg.unwrap_or_default(), ceiling)
        }
    };

    let uniq: BTreeSet<&String> = register.iter().collect();
    if uniq.len() != register.len() {
        let mut dupes: Vec<&String> = register
            .iter()
            .filter(|r| register.iter().filter(|x| x == r).count() > 1)
            .collect();
        dupes.sort();
        dupes.dedup();
        viol.push(format!(
            "[ssot_tables].unconsumed lists a table twice: {}",
            dupes
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut sorted = register.clone();
    sorted.sort();
    if sorted != register {
        viol.push(
            "[ssot_tables].unconsumed is not sorted -- an unsorted register hides an addition \
             inside a reordering"
                .into(),
        );
    }
    for name in &register {
        if !tables.contains(name) {
            viol.push(format!(
                "[ssot_tables].unconsumed entry `{name}` names a table the SSOT no longer \
                 declares -- drop the entry"
            ));
        } else if consumed.contains(name) {
            viol.push(format!(
                "[ssot_tables].unconsumed entry `{name}` has a consumer now -- drop it from the \
                 register; the register only shrinks"
            ));
        }
    }
    if let Some(c) = ceiling {
        let n = register.len() as i64;
        if n > c {
            viol.push(format!(
                "[ssot_tables].unconsumed holds {n} entries, over the ratchet ceiling \
                 max_unconsumed = {c}. The ceiling only comes DOWN"
            ));
        } else if n < c {
            viol.push(format!(
                "[ssot_tables].max_unconsumed = {c} exceeds the {n} registered entries -- lower \
                 it to {n} so the ground gained is held"
            ));
        }
    }

    let registered: BTreeSet<&String> = register.iter().collect();
    for name in &tables {
        if !consumed.contains(name) && !registered.contains(name) {
            viol.push(format!(
                "SSOT table [{name}] has no access-shaped consumer -- wire it, drop it, or \
                 record it in [ssot_tables].unconsumed with a reason"
            ));
        }
    }
    if consumed.is_empty() {
        viol.push(
            "no consumption evidence found for ANY table -- the gate would pass vacuously over \
             an empty set"
                .into(),
        );
    }

    let summary = format!(
        "tables={} consumed={} registered-unconsumed={} (ceiling {})",
        tables.len(),
        consumed.len(),
        register.len(),
        ceiling
            .map(|c| c.to_string())
            .unwrap_or_else(|| "unset".into())
    );
    report(viol.is_empty(), summary, viol)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(src: &str) -> BTreeSet<String> {
        ssot_keys(src, &build_res().unwrap_or_else(|| unreachable!()))
    }

    /// THE DEFECT (task_945): a local dict must not credit a table.
    #[test]
    fn local_dict_subscript_is_not_ssot_evidence() {
        let src = "# reads usr/share/mios/mios.toml elsewhere\np = _offline_posture()\nif p[\"offline\"]:\n    pass\n";
        assert!(
            !keys(src).contains("offline"),
            "a subscript of an unrelated dict must not credit a table"
        );
    }

    /// The other side: a real read must still credit.
    #[test]
    fn a_subscript_on_the_parse_itself_is_evidence() {
        let src = "ceiling = tomllib.load(fh)[\"tests\"][\"max_checks_without_negative\"]\n";
        assert!(
            keys(src).contains("tests"),
            "a read off the parse must credit"
        );
    }

    #[test]
    fn a_name_bound_from_the_parse_is_evidence() {
        let src = "with open(p, \"rb\") as f:\n    data = tomllib.load(f)\ncfg = data.get(\"cockpit\", {})\n";
        assert!(
            keys(src).contains("cockpit"),
            "a name bound from the parse must credit"
        );
    }

    #[test]
    fn native_root_accessor_on_parsed_ssot_is_evidence() {
        let src = "let doc: toml::Value = toml::from_str(ssot)?;\nlet config = config_value(&doc, \"root\", \"cockpit\")?;\n";
        assert!(keys(src).contains("cockpit"));
    }

    #[test]
    fn native_accessor_on_unrelated_or_nested_value_is_not_root_evidence() {
        let unrelated = "let doc = unrelated_config();\nlet config = config_value(&doc, \"root\", \"cockpit\")?;\n";
        let nested = "let doc: toml::Value = toml::from_str(ssot)?;\nlet config = config_value(&doc, \"identity\", \"cockpit\")?;\n";
        assert!(!keys(unrelated).contains("cockpit"));
        assert!(!keys(nested).contains("cockpit"));
    }

    /// The native layered resolver yields the SSOT exactly as load_merged does;
    /// generators ported to Rust read their tables off it.
    #[test]
    fn native_resolve_merged_binding_is_evidence() {
        let src = "let doc = mios_resolver::resolve_merged(Some(root), false)?;\nlet networks = doc\n    .get(\"networks\")\n    .and_then(|v| v.as_table());\n";
        let re = build_res().unwrap_or_else(|| unreachable!());
        assert!(
            re.ctx.is_match(src),
            "the file must be scanned as an SSOT reader"
        );
        assert!(keys(src).contains("networks"));
        let unrelated =
            "let doc = other::resolve(Some(root))?;\nlet networks = doc\n    .get(\"networks\");\n";
        assert!(!re.ctx.is_match(unrelated));
        assert!(!keys(unrelated).contains("networks"));
    }

    /// Root code reads the operator view (vendor + host, plus only the operator tier's
    /// credential values and toggles) through a helper: that binding credits too.
    #[test]
    fn the_operator_view_through_a_helper_is_evidence() {
        let src = "def _load_data() -> dict:\n    return mios_toml.operator_view()[0]\n\n\ndef _load_config(data=None):\n    data = _load_data() if data is None else data\n    ts = data.get(\"tailscale\", {})\n";
        assert!(
            keys(src).contains("tailscale"),
            "the operator view must credit"
        );
        let base = "base = mios_toml.derive_ports(mios_toml.base_view())\nts = base.get(\"tailscale\", {})\n";
        assert!(
            keys(base).contains("tailscale"),
            "the base view must credit"
        );
        let other = "def _load_data() -> dict:\n    return mios_toml.other_view()[0]\n\n\ndef _load_config(data=None):\n    data = _load_data() if data is None else data\n    ts = data.get(\"tailscale\", {})\n";
        assert!(
            !keys(other).contains("tailscale"),
            "an unrelated view must not credit"
        );
    }

    /// One indirection through a loader helper must still credit.
    #[test]
    fn a_helper_that_parses_makes_its_callers_binding_evidence() {
        let src = "def _ssot_root():\n    return tomllib.load(open(P, 'rb'))\n_SSOT = _ssot_root()\n_DB = _SSOT.get(\"database\") or {}\n";
        assert!(
            keys(src).contains("database"),
            "one indirection must still credit"
        );
    }

    /// THE SUB-TABLE HOLE (task_945): a name bound from `[x]` is not the SSOT,
    /// so reading `[x].y` off it must not credit top-level `[y]`.
    #[test]
    fn a_name_bound_from_a_sub_table_is_not_a_holder() {
        for src in [
            "data = tomllib.load(f)\nlg = data[\"logging\"]\np = lg.get(\"pipeline\")\n",
            "data = tomllib.load(f)\nlg = data.get(\"logging\", {})\np = lg[\"pipeline\"]\n",
            "lg = tomllib.load(f)[\"logging\"]\np = lg.get(\"pipeline\")\n",
            "lg = _toml_section(\"logging\")\np = lg.get(\"pipeline\")\n",
            "def _lg():\n    return tomllib.load(f)[\"logging\"]\nlg = _lg()\np = lg.get(\"pipeline\")\n",
            "p = tomllib.load(f)[\"logging\"].get(\"pipeline\")\n",
            "let doc: toml::Value = toml::from_str(ssot)?;\nlet lg = doc\n    .get(\"logging\");\nlet p = lg.get(\"pipeline\");\n",
        ] {
            let k = keys(src);
            assert!(!k.contains("pipeline"), "[logging].pipeline credited [pipeline]: {src}");
        }
        // the other side: the table actually read off the parse still credits
        let k = keys("data = tomllib.load(f)\nlg = data[\"logging\"]\np = lg.get(\"pipeline\")\n");
        assert!(k.contains("logging"), "{k:?}");
        let k = keys("p = tomllib.load(f)[\"logging\"].get(\"pipeline\")\n");
        assert!(k.contains("logging"), "{k:?}");
    }

    /// A whole parse handed on stays a holder: through a call, a tuple slot,
    /// a parameter a caller fills, and Rust's fallible binding.
    #[test]
    fn the_whole_parse_stays_a_holder_through_indirection() {
        let param = "def check(data, mt):\n    return set(data.get(\"namespace_bijection\", {}))\n\ndef main():\n    errs = check(tomllib.load(fh), mt)\n";
        assert!(keys(param).contains("namespace_bijection"));
        let unfilled = "def check(data, mt):\n    return set(data.get(\"namespace_bijection\", {}))\n\ndef main():\n    errs = check(other(), mt)\n";
        assert!(!keys(unfilled).contains("namespace_bijection"));
        let iflet = "if let Ok(doc) = text.parse::<toml::Table>() {\n    if let Some(t) = doc.get(\"tune\").and_then(|v| v.as_table()) {\n";
        assert!(keys(iflet).contains("tune"));
        let hyphen = "d = tomllib.load(f)\nmf = d.get(\"mios-find\", {}).get(\"aliases\", {})\n";
        let k = keys(hyphen);
        assert!(k.contains("mios-find") && !k.contains("aliases"), "{k:?}");
        let wrapped = "base = derive(tomllib.load(f))\nts = base.get(\"tailscale\")\n";
        assert!(keys(wrapped).contains("tailscale"));
    }

    /// A hand parser comparing a line with the header reads that table; the
    /// header inside a message does not.
    #[test]
    fn a_header_comparison_is_evidence_and_a_message_is_not() {
        let pats = anywhere_patterns("namespace_census", &[]);
        let hit = |s: &str| pats.iter().any(|p| p.is_match(s));
        assert!(hit("in_sec = t == \"[namespace_census]\";"));
        assert!(!hit(
            "eprintln!(\"list it in [namespace_census].allow_orphans\");"
        ));
    }

    /// REGRESSION: the binder must not cross newlines (task_945).
    #[test]
    fn the_binder_does_not_cross_newlines() {
        let src = "try:\n    with open(p, 'rb') as f:\n        data = tomllib.load(f)\n    x = data[\"kargs\"]\n";
        let (names, _) = ssot_names(src, &build_res().unwrap_or_else(|| unreachable!()));
        assert!(
            names.contains("data"),
            "the real binding must survive: {names:?}"
        );
        assert!(!names.contains("try"), "`try` is not a binding: {names:?}");
    }

    /// REGRESSION: the 2000-byte loader window ended inside a multi-byte char
    /// in mios.toml-reading code and panicked the whole gate.
    #[test]
    fn the_loader_window_never_splits_a_multibyte_char() {
        let head = "def f():\n    return tomllib.load(fh)\n";
        let pad = "#".repeat(2005 - head.len());
        let src = format!("{head}{pad}\u{270e}\n_S = f()\nv = _S[\"tbl\"]\n");
        assert!(
            !src.is_char_boundary("def f(".len() + 2000),
            "the fixture must put the window edge inside the char"
        );
        assert!(keys(&src).contains("tbl"), "the loader must still credit");
    }

    type FixtureResult<T> = Result<T, Box<dyn std::error::Error>>;

    fn pointer_hits(src: &str) -> FixtureResult<BTreeSet<String>> {
        let data: toml::Value = r#"
[mios_pointer_fixture]
rows = ["one"]
"slash\\key" = 1
"quoted\"key" = 2
["mios/pointer~fixture"]
"rows/~" = 1
"rows~1" = 2
"#
        .parse()?;
        let top = data.as_table().ok_or("pointer fixture is not a table")?;
        Ok(json_pointer_tables(src, top))
    }

    #[test]
    fn json_pointer_literal_calls_credit_real_keys() -> FixtureResult<()> {
        for src in [
            r#"let rows = value.pointer("/mios_pointer_fixture/rows");"#,
            "let rows = value\n .pointer(\n \"/mios_pointer_fixture/rows\"\n);",
            r##"let rows = value.pointer(r#"/mios_pointer_fixture/rows"#);"##,
            r#"let rows = value. /* method */ pointer(/* path */ "/mios_pointer_fixture/rows");"#,
            r#"let quote = '"'; let rows = value.pointer("/mios_pointer_fixture/rows/0");"#,
            r#"let rows = value.pointer("/mios_pointer_fixture/slash\\key");"#,
            r#"let rows = value.pointer("/mios_pointer_fixture/quoted\"key");"#,
        ] {
            assert!(pointer_hits(src)?.contains("mios_pointer_fixture"), "{src}");
        }
        Ok(())
    }

    #[test]
    fn json_pointer_segments_require_real_keys_and_valid_escapes() -> FixtureResult<()> {
        let escaped = r#"v.pointer("/mios~1pointer~0fixture/rows~1~0")"#;
        assert!(pointer_hits(escaped)?.contains("mios/pointer~fixture"));
        let once = r#"v.pointer("/mios~1pointer~0fixture/rows~01")"#;
        assert!(pointer_hits(once)?.contains("mios/pointer~fixture"));
        for path in [
            "/mios_pointer_fixture_extra/rows",
            "/mios_pointer_fixture/rows_extra",
            "/mios_pointer_fixture/missing",
            "/unknown/rows",
            "/mios_pointer_fixture",
            "mios_pointer_fixture/rows",
            "/mios_pointer_fixture/rows/~2",
            "/mios_pointer_fixture/rows/~",
            "/mios~2pointer~0fixture/rows~1~0",
        ] {
            let src = format!("v.pointer({path:?})");
            assert!(pointer_hits(&src)?.is_empty(), "{src}");
        }
        Ok(())
    }

    #[test]
    fn json_pointer_text_comments_and_quoted_code_do_not_credit() -> FixtureResult<()> {
        for src in [
            r#"let path = "/mios_pointer_fixture/rows";"#,
            r#"let message = "read /mios_pointer_fixture/rows here";"#,
            r#"// v.pointer("/mios_pointer_fixture/rows");"#,
            r#"/* outer /* nested */ v.pointer("/mios_pointer_fixture/rows"); */"#,
            r#"let code = "v.pointer(\"/mios_pointer_fixture/rows\")";"#,
            r###"let code = r##"v.pointer("/mios_pointer_fixture/rows")"##;"###,
            r#"let code = b"v.pointer(\"/mios_pointer_fixture/rows\")";"#,
            r###"let code = br##"v.pointer("/mios_pointer_fixture/rows")"##;"###,
        ] {
            assert!(pointer_hits(src)?.is_empty(), "{src}");
        }
        Ok(())
    }

    #[test]
    fn json_pointer_requires_a_single_literal_method_argument() -> FixtureResult<()> {
        for src in [
            r#"v.pointer(path)"#,
            r#"pointer("/mios_pointer_fixture/rows")"#,
            r#"v.pointer_mut("/mios_pointer_fixture/rows")"#,
            r#"v.my_pointer("/mios_pointer_fixture/rows")"#,
            r#"v.pointer_extra("/mios_pointer_fixture/rows")"#,
            r#"v.pointer("/mios_pointer_fixture/rows", other)"#,
            r#"v.pointer(concat!("/mios_pointer_fixture", "/rows"))"#,
            r#"v.pointer("/mios_pointer_fixture/rows\q")"#,
            r#"v.pointer("\u002fmios_pointer_fixture/rows")"#,
            r#"v.pointer("\u{2f}mios_pointer_fixture/rows")"#,
        ] {
            assert!(pointer_hits(src)?.is_empty(), "{src}");
        }
        Ok(())
    }

    fn pointer_gate(sources: &[(&str, &str)]) -> FixtureResult<Report> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let ssot = root.join(SSOT);
        std::fs::create_dir_all(ssot.parent().ok_or("fixture SSOT has no parent")?)?;
        std::fs::write(
            ssot,
            "[mios_pointer_fixture]\nrows = ['one']\n[ssot_tables]\nunconsumed = []\nmax_unconsumed = 0\n",
        )?;
        let register_reader = "import tomllib\nwith open('usr/share/mios/mios.toml', 'rb') as fh:\n    data = tomllib.load(fh)\nlimit = data['ssot_tables']['max_unconsumed']\n";
        for (path, text) in
            std::iter::once(("register.py", register_reader)).chain(sources.iter().copied())
        {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().ok_or("fixture source has no parent")?)?;
            std::fs::write(path, text)?;
        }
        for args in [["init", "-q"], ["add", "--all"]] {
            let status = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status()?;
            if !status.success() {
                return Err(format!("fixture Git {args:?} failed: {status}").into());
            }
        }
        Ok(check(root))
    }

    #[test]
    fn json_pointer_call_is_seen_without_a_local_loader_binding() -> FixtureResult<()> {
        let result = pointer_gate(&[(
            "src/project.rs",
            r#"pub fn project(doc: &serde_json::Value) {
    let _rows = doc.pointer("/mios_pointer_fixture/rows");
}"#,
        )])?;
        assert!(result.ok, "{:?}", result.findings);
        Ok(())
    }

    #[test]
    fn json_pointer_corpus_exclusions_remain_non_consumers() -> FixtureResult<()> {
        let call = r#"let rows = doc.pointer("/mios_pointer_fixture/rows");"#;
        let generated = format!("// {GENERATED}\n{call}");
        let result = pointer_gate(&[
            ("tests/project.rs", call),
            ("docs/project.rs", call),
            ("usr/share/doc/project.rs", call),
            ("nested/docs/project.rs", call),
            ("usr/share/mios/reference/project.rs", call),
            ("src/decoy.js", call),
            ("src/generated.rs", &generated),
            (
                "src/message.rs",
                r#"let message = "doc.pointer(\"/mios_pointer_fixture/rows\")";"#,
            ),
        ])?;
        assert!(!result.ok);
        assert_eq!(result.findings.len(), 1, "{:?}", result.findings);
        assert!(result.findings[0].contains("[mios_pointer_fixture]"));
        Ok(())
    }

    #[test]
    fn word_boundaries_are_respected() {
        assert!(word_in("a = cfg.get('x')", "cfg"));
        assert!(!word_in("a = cfgx.get('x')", "cfg"));
        assert!(!word_in("a = mycfg", "cfg"));
    }
}
