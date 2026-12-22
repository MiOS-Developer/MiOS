// AI-hint: Comment census shared by the documentation checks: lists the tracked sources, extracts their comment and docstring blocks, and classifies each block under the [docs] policy.
// AI-related: usr/lib/mios/mios_comments.py, tools/native/mios-comment-lex/src/main.rs, src/mios-rs/mios-gate/src/doc_refs.rs, usr/share/mios/mios.toml
#![allow(dead_code)] // Each check that shares this census uses the part it needs.
use super::support;
use regex::{Regex, RegexBuilder};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

pub const CHECKS: &[super::Named] = &[];
pub const TOOLS: &[super::Tool] = &[];

const SCAN_EXT: [&str; 15] = [
    ".py",
    ".sh",
    ".bash",
    ".toml",
    ".ps1",
    ".psm1",
    ".rs",
    ".service",
    ".container",
    ".timer",
    ".socket",
    ".target",
    ".conf",
    ".yml",
    ".yaml",
];
const SKIP_DIRS: [&str; 8] = [
    ".git",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    ".rustup",
    ".cargo",
    "output",
];
const VERB_DIR: &str = "usr/libexec/mios/";

/// Every regular file below a root that has no git index, in the shape of an index listing.
fn untracked_modes(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let real = root
        .canonicalize()
        .map_err(|e| format!("{}: {e}", root.display()))?;
    if real.parent().is_none() {
        return Err("filesystem-root source scan requires a Git index".into());
    }
    let mut modes = BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let failed = |e| format!("{}: {e}", dir.display());
        for entry in std::fs::read_dir(&dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let kind = entry.file_type().map_err(failed)?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() {
                if !SKIP_DIRS.contains(&&*name) && !name.starts_with('.') {
                    dirs.push(entry.path());
                }
            } else if !kind.is_symlink() {
                let path = entry.path();
                // A name altered to fit a String would no longer lead to its file.
                let rel = path.strip_prefix(root).unwrap_or(&path).to_str();
                let rel = rel.ok_or("invalid tracked source path")?;
                modes.insert(rel.to_owned(), "100644".into());
            }
        }
    }
    Ok(modes)
}

/// `(relative, full)` of every tracked regular file on disk. Links, anything below a linked
/// directory, submodules and files missing from the worktree are left out.
pub fn tracked_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let modes = if root.join(".git").symlink_metadata().is_ok() {
        support::tracked_modes(root)?
    } else {
        untracked_modes(root)?
    };
    let mut files = Vec::new();
    'paths: for (rel, mode) in modes {
        if rel.contains(['\\', '\0']) || rel.split('/').any(|p| matches!(p, "" | "." | "..")) {
            return Err("invalid tracked source path".into());
        }
        if mode == "120000" || mode == "160000" {
            continue;
        }
        let mut full = root.to_path_buf();
        let mut parts = rel.split('/').peekable();
        while let Some(part) = parts.next() {
            full.push(part);
            let kind = match full.symlink_metadata() {
                Ok(meta) => meta.file_type(),
                Err(e) if e.kind() == ErrorKind::NotFound => continue 'paths,
                Err(e) => return Err(format!("{}: {e}", full.display())),
            };
            if kind.is_symlink() {
                continue 'paths;
            }
            if parts.peek().is_some() && !kind.is_dir() {
                return Err("tracked source parent is not a directory".into());
            }
            if parts.peek().is_none() && !kind.is_file() {
                return Err("tracked source is not a regular file".into());
            }
        }
        files.push((rel, full));
    }
    Ok(files)
}

/// An extensionless script in the verb directory: a shebang and no NUL in its first KiB.
fn is_verb(rel: &str, full: &Path) -> Result<bool, String> {
    let in_dir = rel.starts_with(VERB_DIR) || rel.contains(&format!("/{VERB_DIR}"));
    if !in_dir || rel.rsplit('/').next().is_some_and(|n| n.contains('.')) {
        return Ok(false);
    }
    let mut head = Vec::new();
    std::fs::File::open(full)
        .and_then(|f| f.take(1024).read_to_end(&mut head))
        .map_err(|e| format!("{}: {e}", full.display()))?;
    Ok(head.starts_with(b"#!") && !head.contains(&0))
}

/// The comment corpus: `tracked_files` with a scanned extension, plus the verbs. An empty list is
/// for the caller to refuse.
pub fn source_files(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut files = Vec::new();
    for (rel, full) in tracked_files(root)? {
        if rel.split('/').any(|p| SKIP_DIRS.contains(&p)) {
            continue;
        }
        if SCAN_EXT.iter().any(|e| rel.ends_with(e)) || is_verb(&rel, &full)? {
            files.push((rel, full));
        }
    }
    Ok(files)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub path: String,
    /// 1-indexed, as is `end_line`; both inclusive.
    pub start_line: usize,
    pub end_line: usize,
    /// line | docstring | inline | blockcomment
    pub kind: &'static str,
    pub style: &'static str,
    /// Markers stripped, newlines kept.
    pub text: String,
    /// Lowercased with whitespace collapsed: what `sha12` hashes.
    pub norm: String,
    pub sha12: String,
    pub lines: usize,
    pub words: usize,
    /// file-header | pre-code | inline | orphan
    pub attach: &'static str,
    pub anchor_code: String,
    pub in_header_block: bool,
}

/// Python's str.isspace().
fn space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's str.splitlines().
fn splitlines(s: &str) -> Vec<&str> {
    let breaks = |c: char| matches!(c, '\n'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let mut out = Vec::new();
    let mut rest = s;
    while !rest.is_empty() {
        let end = rest.find(breaks).unwrap_or(rest.len());
        out.push(&rest[..end]);
        let tail = &rest[end..];
        let width = if tail.starts_with("\r\n") {
            2
        } else {
            tail.chars().next().map_or(0, char::len_utf8)
        };
        rest = &tail[width..];
    }
    out
}

/// The comment marker a file's extension implies.
pub fn style_for(path: &str) -> &'static str {
    let base = path.rsplit('/').next().unwrap_or(path);
    let ext = match base.trim_start_matches('.').rsplit_once('.') {
        Some((_, ext)) => ext.to_lowercase(),
        None => String::new(),
    };
    match ext.as_str() {
        "rs" | "go" | "c" | "h" | "cs" | "ts" | "js" | "tsx" | "mjs" => "//",
        "md" | "html" | "xml" => "<!--",
        _ => "#",
    }
}

/// What follows a leading comment marker and at most one space; None on any other line.
fn after_marker(line: &str) -> Option<&str> {
    let s = line.trim_start_matches(space);
    let rest = if s.starts_with('#') {
        s.trim_start_matches('#')
    } else if s.starts_with("//") {
        s.trim_start_matches('/')
    } else if s.starts_with(';') {
        s.trim_start_matches(';')
    } else {
        ["--", "<!--", "*", "/*"]
            .iter()
            .find_map(|m| s.strip_prefix(m))?
    };
    Some(rest.strip_prefix(space).unwrap_or(rest))
}

fn strip_markers(line: &str) -> String {
    let s = after_marker(line).unwrap_or(line).trim_end_matches(space);
    let ends = ["-->", "--!>", "*/"];
    let body = ends.iter().find_map(|m| s.strip_suffix(m)).unwrap_or(s);
    body.trim_end_matches(space).to_owned()
}

/// Matches of `[A-Za-z0-9_][A-Za-z0-9_./:-]*`.
fn word_count(text: &str) -> usize {
    let mut inside = false;
    let mut count = 0;
    for c in text.chars() {
        let starts = c.is_ascii_alphanumeric() || c == '_';
        count += usize::from(starts && !inside);
        inside = starts || (inside && "./:-".contains(c));
    }
    count
}

/// Where a block sits and what it is; `build` adds what follows from its lines.
struct At<'a> {
    path: &'a str,
    lines: (usize, usize),
    kind: &'static str,
    style: &'static str,
    attach: &'static str,
}

impl At<'_> {
    fn build(self, body: &[impl AsRef<str>], anchor: &str, in_header_block: bool) -> Block {
        let body: Vec<&str> = body.iter().map(AsRef::as_ref).collect();
        let text = body.join("\n");
        let lowered = text.to_lowercase();
        let norm = lowered
            .split(space)
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let mut sha12 = format!("{:x}", Sha256::digest(&norm));
        sha12.truncate(12);
        Block {
            path: self.path.to_owned(),
            start_line: self.lines.0,
            end_line: self.lines.1,
            kind: self.kind,
            style: self.style,
            norm,
            sha12,
            lines: body.len(),
            words: word_count(&text),
            text,
            attach: self.attach,
            anchor_code: anchor.to_owned(),
            in_header_block,
        }
    }
}

/// A run of full-line comments ending at line `end`, anchored to the first code line after it.
fn line_run(path: &str, run: &[String], end: usize, style: &'static str, lines: &[&str]) -> Block {
    let start = end + 1 - run.len();
    let anchor = lines
        .iter()
        .skip(end)
        .find(|l| !l.trim_matches(space).is_empty() && after_marker(l).is_none())
        .map_or("", |l| l.trim_matches(space));
    let attach = match start {
        ..=3 => "file-header",
        _ if anchor.is_empty() => "orphan",
        _ => "pre-code",
    };
    let headed = |l: &String| {
        ["AI-hint", "AI-related", "AI-functions"]
            .iter()
            .any(|k| l.contains(k))
    };
    let at = At {
        path,
        lines: (start, end),
        kind: "line",
        style,
        attach,
    };
    at.build(run, anchor, start <= 6 && run.iter().any(headed))
}

fn inline(path: &str, row: usize, style: &'static str, comment: &str, anchor: &str) -> Block {
    let at = At {
        path,
        lines: (row, row),
        kind: "inline",
        style,
        attach: "inline",
    };
    at.build(&[strip_markers(comment)], anchor.trim_matches(space), false)
}

/// The terminator of the here-document a line opens: `<<TAG`, `<<-'TAG'` or `<<"TAG"` at the line
/// start or after whitespace.
fn heredoc_tag(raw: &str) -> Option<&str> {
    raw.match_indices("<<").find_map(|(at, _)| {
        if raw[..at].ends_with(|c| !space(c)) {
            return None;
        }
        let rest = &raw[at + 2..];
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let rest = rest.trim_start_matches(space);
        let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'));
        let body = &rest[quote.map_or(0, char::len_utf8)..];
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let end = body.find(|c| !word(c)).unwrap_or(body.len());
        let named = end > 0 && !body.starts_with(|c: char| c.is_ascii_digit());
        let closed = quote.is_none_or(|q| body[end..].starts_with(q));
        (named && closed).then(|| &body[..end])
    })
}

/// Blocks of a file read line by line: every format but Python.
pub fn lex_lines(path: &str, src: &str, style: &'static str) -> Vec<Block> {
    let lines = splitlines(src);
    let mut out = Vec::new();
    let mut run: Vec<String> = Vec::new();
    let mut markup: Vec<String> = Vec::new();
    let mut markup_start = 0;
    let mut heredoc: Option<&str> = None;
    let flush = |out: &mut Vec<Block>, run: &mut Vec<String>, end: usize| {
        if !run.is_empty() {
            out.push(line_run(path, run, end, style, &lines));
            run.clear();
        }
    };
    for (before, &raw) in lines.iter().enumerate() {
        let row = before + 1;
        let s = raw.trim_matches(space);
        // A here-document body is data, not this file's comments.
        if let Some(end) = heredoc {
            if s.strip_suffix('\'').unwrap_or(s) == end {
                heredoc = None;
            }
            continue;
        }
        let commented = s.starts_with(style);
        if !commented {
            heredoc = heredoc_tag(raw);
            if heredoc.is_some() {
                flush(&mut out, &mut run, before);
                continue;
            }
        }
        if style == "<!--" {
            if markup.is_empty() {
                markup_start = row;
            }
            if commented || !markup.is_empty() {
                markup.push(strip_markers(raw));
                if s.contains("-->") || s.contains("--!>") {
                    let at = At {
                        path,
                        lines: (markup_start, row),
                        kind: "blockcomment",
                        style,
                        attach: if markup_start <= 3 {
                            "file-header"
                        } else {
                            "orphan"
                        },
                    };
                    let headed = markup.iter().any(|l| l.contains("AI-hint"));
                    out.push(at.build(&markup, "", headed));
                    markup.clear();
                }
            }
            continue;
        }
        if commented {
            run.push(strip_markers(raw));
            continue;
        }
        flush(&mut out, &mut run, before);
        if let Some(at) = raw.find(style) {
            out.push(inline(path, row, style, &raw[at..], &raw[..at]));
        }
    }
    flush(&mut out, &mut run, lines.len());
    out
}

#[derive(Debug, PartialEq)]
enum Token<'a> {
    Name(&'a str),
    Op(u8),
    /// The source between the quotes and whether it is raw; None for bytes and f-strings, which
    /// are never docstrings.
    Str(Option<(&'a str, bool)>),
    Newline,
}

struct Comment<'a> {
    row: usize,
    column: usize,
    text: &'a str,
}

/// CPython's own limit on f-strings inside f-strings.
const MAX_FIELDS: usize = 150;

/// Python source cut into the tokens that decide where comments and docstrings are.
struct Scan<'a> {
    src: &'a str,
    pos: usize,
    row: usize,
    line_start: usize,
    /// Open f-string fields.
    fields: usize,
    /// Each token with its first and last row.
    tokens: Vec<(Token<'a>, usize, usize)>,
    comments: Vec<Comment<'a>>,
}

impl<'a> Scan<'a> {
    /// None where a string, bracket or line continuation is malformed: Python's tokenizer gives up
    /// there as well.
    fn run(src: &'a str) -> Option<Scan<'a>> {
        let mut scan = Scan {
            src,
            pos: 0,
            row: 1,
            line_start: 0,
            fields: 0,
            tokens: Vec::new(),
            comments: Vec::new(),
        };
        scan.code(false)?;
        Some(scan)
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    fn at(&self, text: &str) -> bool {
        let rest = self.src.as_bytes().get(self.pos..);
        rest.is_some_and(|r| r.starts_with(text.as_bytes()))
    }

    /// Steps over one byte, counting rows.
    fn step(&mut self) {
        if self.peek() == Some(b'\n') {
            self.row += 1;
            self.line_start = self.pos + 1;
        }
        self.pos += 1;
    }

    /// The source from here to the first byte `stop` accepts, or the end.
    fn take_until(&mut self, stop: impl Fn(u8) -> bool) -> &'a str {
        let start = self.pos;
        while self.peek().is_some_and(|c| !stop(c)) {
            self.pos += 1;
        }
        &self.src[start..self.pos]
    }

    fn push(&mut self, token: Token<'a>, first_row: usize) {
        self.tokens.push((token, first_row, self.row));
    }

    /// Code up to the end of the file or, in an f-string field, up to the `}`, `:` or `!` ending
    /// its expression.
    fn code(&mut self, field: bool) -> Option<()> {
        let mut depth = 0_usize;
        while let Some(c) = self.peek() {
            if field && depth == 0 && (matches!(c, b'}' | b':') || c == b'!' && !self.at("!=")) {
                return Some(());
            }
            match c {
                b'\n' => {
                    let blank = matches!(self.tokens.last(), None | Some((Token::Newline, ..)));
                    if !field && depth == 0 && !blank {
                        self.push(Token::Newline, self.row);
                    }
                    self.step();
                }
                b'#' => {
                    let column = self.src[self.line_start..self.pos].chars().count();
                    let text = self.take_until(|c| c == b'\n');
                    self.comments.push(Comment {
                        row: self.row,
                        column,
                        text,
                    });
                }
                b'\\' => {
                    self.pos += 1;
                    if !self.at("\n") {
                        return None;
                    }
                    self.step();
                }
                b'"' | b'\'' => self.string("")?,
                b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_' | 0x80.. => {
                    let word =
                        self.take_until(|c| !(c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80));
                    let prefix = matches!(
                        word.to_ascii_lowercase().as_str(),
                        "r" | "u" | "b" | "f" | "br" | "rb" | "fr" | "rf"
                    );
                    if prefix && matches!(self.peek(), Some(b'"' | b'\'')) {
                        self.string(word)?;
                    } else {
                        self.push(Token::Name(word), self.row);
                    }
                }
                c if c.is_ascii_whitespace() => self.pos += 1,
                _ => {
                    match c {
                        b'(' | b'[' | b'{' => depth += 1,
                        b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    self.push(Token::Op(c), self.row);
                    self.pos += 1;
                }
            }
        }
        (!field && depth == 0).then_some(())
    }

    /// A string literal from its opening quote.
    fn string(&mut self, prefix: &str) -> Option<()> {
        let has = |letter: char| prefix.chars().any(|c| c.eq_ignore_ascii_case(&letter));
        let (formatted, raw) = (has('f'), has('r'));
        let first_row = self.row;
        let single = &self.src[self.pos..=self.pos];
        let triple = single.repeat(3);
        let quote = if self.at(&triple) { &triple } else { single };
        self.pos += quote.len();
        let start = self.pos;
        while !self.at(quote) {
            match self.peek()? {
                b'\n' if quote.len() == 1 => return None,
                b'\\' if formatted && !raw && self.at("\\N{") => {
                    self.take_until(|c| c == b'}');
                    self.pos += 1;
                }
                b'\\' => {
                    self.pos += 1;
                    if !(formatted && (self.at("{") || self.at("}"))) {
                        self.step();
                    }
                }
                b'{' if formatted && self.at("{{") => self.pos += 2,
                b'{' if formatted => self.field()?,
                b'}' if formatted && self.at("}}") => self.pos += 2,
                b'}' if formatted => return None,
                _ => self.step(),
            }
        }
        let body = &self.src[start..self.pos];
        self.pos += quote.len();
        let text = (!formatted && !has('b')).then_some((body, raw));
        self.push(Token::Str(text), first_row);
        Some(())
    }

    /// An f-string replacement field, whose format spec may hold further fields.
    fn field(&mut self) -> Option<()> {
        self.fields += 1;
        if self.fields > MAX_FIELDS {
            return None;
        }
        self.pos += 1;
        self.code(true)?;
        self.take_until(|c| matches!(c, b':' | b'}'));
        loop {
            match self.peek()? {
                b'{' => self.field()?,
                b'}' => {
                    self.pos += 1;
                    self.fields -= 1;
                    return Some(());
                }
                _ => self.step(),
            }
        }
    }

    /// The docstring opening the block whose first token is `first`, with its rows.
    fn docstring(&self, first: usize) -> Option<(String, usize, usize)> {
        let rest = self.tokens.get(first..)?;
        let end = rest
            .iter()
            .position(|t| matches!(t.0, Token::Newline | Token::Op(b';')))
            .unwrap_or(rest.len());
        let statement = &rest[..end];
        let mut strings = statement;
        while let [(Token::Op(b'('), ..), inner @ .., (Token::Op(b')'), ..)] = strings {
            strings = inner;
        }
        let mut text = String::new();
        for (token, ..) in strings {
            let Token::Str(Some((body, raw))) = token else {
                return None;
            };
            if *raw {
                text.push_str(body);
            } else {
                unescape(body, &mut text);
            }
        }
        // An empty docstring is no docstring.
        (!text.is_empty()).then_some((text, statement.first()?.1, statement.last()?.2))
    }

    /// The index of the first token in the body of every class and function.
    fn bodies(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut depth = None;
        for (i, (token, ..)) in self.tokens.iter().enumerate() {
            depth = match (token, depth) {
                (Token::Name("def" | "class"), _) => Some(0),
                (Token::Op(b'(' | b'[' | b'{'), Some(d)) => Some(d + 1),
                (Token::Op(b')' | b']' | b'}'), Some(d)) => usize::checked_sub(d, 1),
                (Token::Op(b':'), Some(0)) => {
                    let indented = matches!(self.tokens.get(i + 1), Some((Token::Newline, ..)));
                    out.push(i + 1 + usize::from(indented));
                    None
                }
                _ => depth,
            };
        }
        out
    }
}

/// Appends the value of a non-raw string literal's source. `\N{NAME}` stays as written.
fn unescape(body: &str, out: &mut String) {
    let mut rest = body;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let Some(c) = rest.chars().next() else {
            break;
        };
        let (skip, radix, longest) = match c {
            'x' => (1, 16, 2),
            'u' => (1, 16, 4),
            'U' => (1, 16, 8),
            '0'..='7' => (0, 8, 3),
            _ => (0, 0, 0),
        };
        if longest > 0 {
            let digits = &rest[skip..];
            let count = digits
                .chars()
                .take(longest)
                .take_while(|d| d.is_digit(radix))
                .count();
            if let Ok(code) = u32::from_str_radix(&digits[..count], radix) {
                out.push(char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER));
                rest = &digits[count..];
                continue;
            }
        }
        match c {
            '\n' => {}
            '\\' | '\'' | '"' => out.push(c),
            'a' => out.push('\u{07}'),
            'b' => out.push('\u{08}'),
            'f' => out.push('\u{0c}'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\u{0b}'),
            _ => out.extend(['\\', c]),
        }
        rest = &rest[c.len_utf8()..];
    }
    out.push_str(rest);
}

fn lex_python(path: &str, src: &str) -> Vec<Block> {
    let Some(scan) = Scan::run(src) else {
        return lex_lines(path, src, "#");
    };
    let lines = splitlines(src);
    let mut out = Vec::new();
    let mut run: Vec<String> = Vec::new();
    let mut last = 0;
    for comment in &scan.comments {
        let line = lines.get(comment.row - 1).copied().unwrap_or_default();
        if !line.chars().take(comment.column).all(space) {
            out.push(inline(path, comment.row, "#", comment.text, line));
            continue;
        }
        if !run.is_empty() && comment.row != last + 1 {
            out.push(line_run(path, &run, last, "#", &lines));
            run.clear();
        }
        run.push(strip_markers(comment.text));
        last = comment.row;
    }
    if !run.is_empty() {
        out.push(line_run(path, &run, last, "#", &lines));
    }
    let bodies = scan.bodies().into_iter().map(|first| (first, "pre-code"));
    for (first, attach) in std::iter::once((0, "file-header")).chain(bodies) {
        if let Some((text, start, end)) = scan.docstring(first) {
            let at = At {
                path,
                lines: (start, end),
                kind: "docstring",
                style: "\"\"\"",
                attach,
            };
            out.push(at.build(&splitlines(&text), "", false));
        }
    }
    out.sort_by_key(|b| (b.start_line, b.end_line));
    out
}

/// A file as the lexers read it: lossy UTF-8 without a byte-order mark, CRLF as LF.
pub fn source_text(full: &Path) -> Result<String, String> {
    let text = support::text_lossy(full).map_err(|e| format!("{}: {e}", full.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    Ok(text.replace("\r\n", "\n"))
}

/// The comment blocks of one file, each naming it as `rel`.
pub fn lex(rel: &str, full: &Path) -> Result<Vec<Block>, String> {
    let src = source_text(full)?;
    let interpreter = splitlines(&src).first().copied().unwrap_or_default();
    let python = interpreter.starts_with("#!") && interpreter.contains("python");
    Ok(if rel.ends_with(".py") || python {
        lex_python(rel, &src)
    } else {
        lex_lines(rel, &src, style_for(rel))
    })
}

/// The unresolved AI-header references of each file.
pub struct RefIndex(HashMap<String, Vec<String>>);

impl RefIndex {
    pub fn build(root: &Path) -> Result<RefIndex, String> {
        let report = crate::doc_refs::headers(root);
        if let Some(why) = report.could_not_run {
            return Err(format!("doc-refs-headers could not run: {why}"));
        }
        let mut stale: HashMap<String, Vec<String>> = HashMap::new();
        for finding in &report.findings {
            if let Some((rel, target)) = finding.split_once('\t') {
                stale
                    .entry(rel.to_owned())
                    .or_default()
                    .push(target.to_owned());
            }
        }
        Ok(RefIndex(stale))
    }

    fn is_stale(&self, block: &Block) -> bool {
        let targets = self.0.get(&block.path);
        targets.is_some_and(|t| t.iter().any(|t| block.text.contains(t.as_str())))
    }
}

/// Thresholds and patterns from [docs] and [ai_tag] of mios.toml.
pub struct Policy {
    stay_max_lines: usize,
    stay_max_words: usize,
    migrate_min_lines: usize,
    migrate_min_words: usize,
    hint_max_chars: usize,
    /// Share of a block's words its documentation passage must keep to count as landed.
    pub landing_min_word_ratio: f64,
    generated: Vec<Glob>,
    llm_payload: Vec<Glob>,
    why: Option<Regex>,
    narrative: Option<Regex>,
    fact: Option<Regex>,
    code: Option<Regex>,
}

impl Policy {
    /// A key that is absent takes the default given here; one of the wrong type is an error.
    pub fn from_toml(ssot: &toml::Value) -> Result<Policy, String> {
        for key in ["docs", "docs.signals", "ai_tag"] {
            if support::at(ssot, key).is_some_and(|v| !v.is_table()) {
                return Err(format!("mios.toml {key} must be a table"));
            }
        }
        let count = |key: &str, default: usize| match support::at(ssot, key) {
            None => Ok(default),
            Some(v) => v
                .as_integer()
                .and_then(|n| usize::try_from(n).ok())
                .ok_or_else(|| format!("mios.toml {key} must be a nonnegative integer")),
        };
        let list = |key: &str| {
            let given = match support::at(ssot, key) {
                None => Some(Vec::new()),
                Some(toml::Value::String(one)) => Some(vec![one.clone()]),
                Some(v) => v.as_array().and_then(|a| {
                    let strings = a.iter().map(|v| v.as_str().map(str::to_owned));
                    strings.collect()
                }),
            };
            given.ok_or_else(|| format!("mios.toml {key} must be a string or a list of strings"))
        };
        let globs = |key: &str| {
            let globs = list(key)?;
            globs
                .iter()
                .filter(|g| !g.is_empty())
                .map(|g| Glob::new(g).map_err(|e| format!("mios.toml {key}: {e}")))
                .collect::<Result<Vec<_>, _>>()
        };
        let signal = |key: &str| {
            let patterns = list(key)?;
            let patterns: Vec<_> = patterns.into_iter().filter(|p| !p.is_empty()).collect();
            if patterns.is_empty() {
                return Ok(None);
            }
            RegexBuilder::new(&patterns.join("|"))
                .case_insensitive(true)
                .build()
                .map(Some)
                .map_err(|e| format!("mios.toml {key}: {e}"))
        };
        let ratio = match support::at(ssot, "docs.landing_min_word_ratio") {
            None => 0.90,
            Some(toml::Value::Float(f)) => *f,
            Some(toml::Value::Integer(i)) => *i as f64,
            Some(_) => return Err("mios.toml docs.landing_min_word_ratio must be a number".into()),
        };
        Ok(Policy {
            stay_max_lines: count("docs.stay_max_lines", 2)?,
            stay_max_words: count("docs.stay_max_words", 25)?,
            migrate_min_lines: count("docs.migrate_min_lines", 6)?,
            migrate_min_words: count("docs.migrate_min_words", 60)?,
            hint_max_chars: count("ai_tag.hint_max_chars", 400)?,
            landing_min_word_ratio: ratio,
            generated: globs("docs.blocklist_globs")?,
            llm_payload: globs("docs.llm_payload_globs")?,
            why: signal("docs.signals.why")?,
            narrative: signal("docs.signals.narrative")?,
            fact: signal("docs.signals.fact")?,
            code: signal("docs.signals.code")?,
        })
    }
}

/// A shell-style pattern whose `*` crosses `/`; one whose text without the outer stars occurs
/// anywhere in the path matches too.
struct Glob {
    whole: Regex,
    part: String,
}

impl Glob {
    fn new(glob: &str) -> Result<Glob, regex::Error> {
        let mut pattern = String::from("(?s)^");
        let mut rest = glob;
        while let Some(c) = rest.chars().next() {
            rest = &rest[c.len_utf8()..];
            // A `]` right after the opening bracket belongs to the set.
            let lead = usize::from(rest.starts_with('!'));
            let from = lead + usize::from(rest[lead..].starts_with(']'));
            let close = rest[from..].find(']').map(|end| from + end);
            match (c, close) {
                ('*', _) => pattern.push_str(".*"),
                ('?', _) => pattern.push('.'),
                ('[', Some(end)) => {
                    let set = &rest[lead..end];
                    let negate = if lead == 1 { "^" } else { "" };
                    let set = regex::escape(set).replace("\\-", "-");
                    pattern.push_str(&format!("[{negate}{set}]"));
                    rest = &rest[end + 1..];
                }
                _ => pattern.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
            }
        }
        pattern.push('$');
        Ok(Glob {
            whole: Regex::new(&pattern)?,
            part: glob.trim_matches('*').to_owned(),
        })
    }

    fn matches(&self, path: &str) -> bool {
        self.whole.is_match(path) || path.contains(&self.part)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Class {
    Stay,
    Migrate,
    MigrateHeader,
    Drop,
    ReadOnly,
}

#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub class: Class,
    /// The one rule that fired.
    pub reason: &'static str,
    /// The block names an AI-header path that does not resolve, whatever its class.
    pub stale: bool,
}

/// Characters of an AI-hint, counting the prose lines that continue it.
fn hint_length(text: &str) -> usize {
    let mut total = 0;
    let mut in_hint = false;
    for line in splitlines(text) {
        let s = line.trim_start_matches(space);
        let s = s.strip_prefix('#').unwrap_or(s).trim_start_matches(space);
        let key = s.strip_prefix("AI-").and_then(|s| s.split_once(':'));
        let key = key.map(|(k, _)| k).filter(|k| {
            // `[a-z]+` between the dash and the colon.
            !k.is_empty() && k.bytes().all(|b| b.is_ascii_lowercase())
        });
        if let Some(key) = key {
            in_hint = key == "hint";
        } else if in_hint {
            // A divider or a line of one or two tokens (a path banner) ends the hint.
            let body = line.trim_start_matches(space).trim_start_matches('#');
            let body = body.trim_matches(space);
            in_hint = !["---", "===", "***"].iter().any(|d| body.starts_with(d))
                && !body.chars().all(|c| "-=*_ ".contains(c))
                && body.split(space).filter(|w| !w.is_empty()).count() >= 3;
        }
        if in_hint {
            total += line.chars().count() + 1;
        }
    }
    total
}

/// A short unpunctuated phrase in capitals, title case or ending in a colon.
fn looks_like_label(flat: &str) -> bool {
    let upper = flat.contains(char::is_uppercase) && !flat.contains(char::is_lowercase);
    let mut initials = flat.split(space).filter_map(|w| w.chars().next());
    let titled =
        // Python's isalpha() leaves out letter-like numerals.
        initials.all(|c| !c.is_alphabetic() || c.is_numeric() || c.is_uppercase());
    !flat.is_empty() && (upper || flat.ends_with(':') || titled)
}

fn ends_a_sentence(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '.' | '!' | '?') && chars.peek().is_none_or(|n| space(*n)) {
            return true;
        }
    }
    false
}

/// Exactly one verdict, from the first rule that fires.
pub fn classify(block: &Block, policy: &Policy, refs: &RefIndex) -> Verdict {
    let (class, reason) = rule(block, policy);
    Verdict {
        class,
        reason,
        stale: refs.is_stale(block),
    }
}

fn rule(block: &Block, policy: &Policy) -> (Class, &'static str) {
    let has =
        |signal: &Option<Regex>, text: &str| signal.as_ref().is_some_and(|r| r.is_match(text));
    let text = block.text.as_str();
    let (lines, words) = (block.lines, block.words);
    if policy.generated.iter().any(|g| g.matches(&block.path)) {
        return (Class::Drop, "generated-artifact");
    }
    // A string sent to a model is not documentation.
    if block.kind == "docstring" && policy.llm_payload.iter().any(|g| g.matches(&block.path)) {
        return (Class::ReadOnly, "llm-payload");
    }
    if block.in_header_block {
        let length = match hint_length(text) {
            0 => text.chars().count(),
            hint => hint,
        };
        return if length > policy.hint_max_chars {
            (Class::MigrateHeader, "overlong-hint")
        } else {
            (Class::Stay, "ai-header")
        };
    }

    let mut filled = splitlines(text);
    filled.retain(|l| !l.trim_matches(space).is_empty());
    if !filled.is_empty() {
        let code = filled.iter().filter(|l| has(&policy.code, l)).count();
        if code * 2 >= filled.len() && words < 4 * lines.max(1) {
            return (Class::Drop, "commented-out-code");
        }
        let ruled = |l: &&str| l.chars().all(|c| space(c) || "-=*_~+.#".contains(c));
        let flat = filled.join(" ");
        if filled.iter().all(ruled)
            || (words <= 8
                && !ends_a_sentence(text)
                && !has(&policy.why, text)
                && looks_like_label(flat.trim_matches(space)))
        {
            return if has(&policy.fact, text) {
                (Class::Migrate, "banner-fact")
            } else {
                (Class::Drop, "banner")
            };
        }
    }

    let narrative = has(&policy.narrative, text);
    let wordy = words > policy.stay_max_words;
    if block.kind == "inline" && !(wordy && narrative) {
        return (Class::Stay, "inline-scoped");
    }
    if lines <= policy.stay_max_lines && !wordy {
        return (Class::Stay, "local-scoped");
    }
    if lines <= policy.stay_max_lines && narrative {
        return (Class::Migrate, "fat-inline-narrative");
    }
    if lines >= policy.migrate_min_lines || words >= policy.migrate_min_words {
        return if narrative {
            (Class::Migrate, "narrative-history")
        } else {
            (Class::Migrate, "narrative-rationale")
        };
    }
    if narrative {
        return (Class::Migrate, "midsize-narrative");
    }
    (Class::Stay, "midsize-why")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        let ssot = r#"
            [ai_tag]
            hint_max_chars = 60
            [docs]
            blocklist_globs = ["gen/**", "**/*.out.[a-c]s"]
            llm_payload_globs = ["prompts/**"]
            [docs.signals]
            why = '\b(because)\b'
            narrative = ['\b(no longer)\b', '\b(used to)\b']
            fact = '\b(requires)\b'
            code = '^\s*(return)\b|[;{]\s*$'
        "#;
        let ssot = toml::Value::Table(ssot.parse().unwrap());
        Policy::from_toml(&ssot).unwrap()
    }

    /// `start-end kind attach text` of each block.
    fn shown(blocks: &[Block]) -> Vec<String> {
        let row = |b: &Block| {
            format!(
                "{}-{} {} {} {}",
                b.start_line, b.end_line, b.kind, b.attach, b.text
            )
        };
        blocks.iter().map(row).collect()
    }

    fn git(root: &Path, args: &[&str]) {
        let mut git = std::process::Command::new("git");
        let done = git.arg("-C").arg(root).args(args).output().unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    #[test]
    fn a_shell_file_yields_runs_and_inline_comments_but_no_heredoc_body() {
        let src = "#!/bin/sh\n# AI-hint: x\n\n\nls # tail\ncat <<'EOF'\n# data\nEOF\n## why\n# more\nls\n# end\n";
        let blocks = lex_lines("a.sh", src, "#");
        assert_eq!(
            shown(&blocks),
            [
                "1-2 line file-header !/bin/sh\nAI-hint: x",
                "5-5 inline inline tail",
                "9-10 line pre-code why\nmore",
                "12-12 line orphan end",
            ]
        );
        assert!(blocks[0].in_header_block);
        assert_eq!((blocks[2].anchor_code.as_str(), blocks[2].words), ("ls", 2));
        assert_eq!(
            (blocks[2].norm.as_str(), blocks[2].sha12.as_str()),
            ("why more", "161aa8e81285")
        );
    }

    #[test]
    fn a_markup_comment_ends_at_either_html_ending() {
        let src = "<!-- one --!>\ntext\n\n<!-- two\nmore -->\n<!-- open\n";
        assert_eq!(
            shown(&lex_lines("a.md", src, "<!--")),
            [
                "1-1 blockcomment file-header one",
                "4-5 blockcomment orphan two\nmore",
            ]
        );
    }

    #[test]
    fn python_strings_are_not_comments_and_only_leading_strings_are_docstrings() {
        let src = r##"#!/usr/bin/env python3
"""Mod\x41 é \
joined"""
x = "# no"  # yes
class A(dict[str, "x: y"]):
    # note
    r"""raw\n"""
    y = f"{x:#>{len('#')}} # {x!r} {{ {'}'} \N{DASH} }}"
    z = rf"\{{#{x}\}}"
    async def f(self, a: int = {1: 2}[1]) -> "T": ("one"  # mid
        " two")
    def g(self):
        f"""no {x}"""
    def h(self): ""
"stray"
"##;
        assert_eq!(
            shown(&lex_python("a.py", src)),
            [
                "1-1 line file-header !/usr/bin/env python3",
                "2-3 docstring file-header ModA é joined",
                "4-4 inline inline yes",
                "6-6 line pre-code note",
                "7-7 docstring pre-code raw\\n",
                "10-10 inline inline mid",
                "10-11 docstring pre-code one two",
            ]
        );
        // What Python cannot tokenize is read line by line.
        assert_eq!(
            shown(&lex_python("a.py", "x = (\n# a\n'''\n# b\n")),
            ["2-2 line file-header a", "4-4 line orphan b"]
        );
        assert!(Scan::run(&"f'{".repeat(20_000)).is_none());
    }

    #[test]
    fn each_rule_gives_its_verdict() {
        let policy = policy();
        let long = "word ".repeat(30);
        let verdict = |path: &str, src: &str| {
            let blocks = match path.ends_with(".py") {
                true => lex_python(path, src),
                false => lex_lines(path, src, "#"),
            };
            rule(blocks.last().unwrap(), &policy).1
        };
        let cases = [
            ("gen/a.sh", "# x".to_owned(), "generated-artifact"),
            ("d/x.out.bs", "# x".to_owned(), "generated-artifact"),
            ("prompts/a.py", "'''x'''".to_owned(), "llm-payload"),
            (
                "a.sh",
                "# AI-hint: short\n# /a/path/banner/that/ends/the/hint/and/is/not/counted"
                    .to_owned(),
                "ai-header",
            ),
            ("a.sh", format!("# AI-hint: {long}"), "overlong-hint"),
            (
                "a.sh",
                format!("# AI-hint: short\n# AI-related: {long}"),
                "ai-header",
            ),
            ("a.sh", "# return x".to_owned(), "commented-out-code"),
            ("a.sh", "# return it once done.".to_owned(), "local-scoped"),
            ("a.sh", "# ---- ====".to_owned(), "banner"),
            ("a.sh", "# requires root:".to_owned(), "banner-fact"),
            ("a.sh", "ls # keep it".to_owned(), "inline-scoped"),
            ("a.sh", "# keep it here.".to_owned(), "local-scoped"),
            (
                "a.sh",
                format!("# no longer {long}"),
                "fat-inline-narrative",
            ),
            (
                "a.sh",
                "# it used to\n# be x.\n# y".to_owned(),
                "midsize-narrative",
            ),
            ("a.sh", "# it is\n# one x.\n# y".to_owned(), "midsize-why"),
            ("a.sh", "# it is x.\n".repeat(6), "narrative-rationale"),
            ("a.sh", "# it used to.\n".repeat(6), "narrative-history"),
        ];
        for (path, src, want) in cases {
            assert_eq!(verdict(path, &src), want, "{src}");
        }
    }

    #[test]
    fn a_policy_of_the_wrong_type_is_an_error() {
        for bad in [
            "docs = 'x'",
            "docs.signals = 'x'",
            "docs.signals.why = 7",
            "docs.blocklist_globs = [5]",
            "docs.stay_max_lines = 'x'",
            "docs.signals.code = '('",
        ] {
            let ssot = toml::Value::Table(bad.parse().unwrap());
            assert!(Policy::from_toml(&ssot).is_err(), "{bad}");
        }
        assert!(Policy::from_toml(&toml::Value::Table(toml::Table::new())).is_ok());
    }

    #[test]
    fn a_file_whose_name_cannot_be_followed_is_not_passed_over() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("a\\b.sh"), "# x").unwrap();
        assert!(source_files(tmp.path()).is_err());
    }

    #[test]
    fn the_corpus_is_the_tracked_sources_and_verbs_without_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (rel, body) in [
            ("a.sh", "# AI-related: gone.sh\n"),
            ("b.md", ""),
            ("output/c.sh", ""),
            ("usr/libexec/mios/verb", "#!/bin/sh\n"),
            ("usr/libexec/mios/data", "text\n"),
            (
                "usr/share/mios/mios.toml",
                "[docs]\nmax_stale_refs = 0\nref_allowlist = []\n",
            ),
        ] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        std::os::unix::fs::symlink("a.sh", root.join("link.sh")).unwrap();
        let names = || -> Vec<String> {
            let files = source_files(root).unwrap();
            files.into_iter().map(|(rel, _)| rel).collect()
        };
        let want = ["a.sh", "usr/libexec/mios/verb", "usr/share/mios/mios.toml"];
        assert_eq!(names(), want, "without an index");
        git(root, &["init", "-q"]);
        git(root, &["add", "-A"]);
        std::fs::write(root.join("untracked.sh"), "").unwrap();
        assert_eq!(names(), want);
        std::fs::create_dir(root.join("d")).unwrap();
        std::fs::write(root.join("d/x.sh"), "").unwrap();
        git(root, &["add", "d"]);
        std::fs::remove_dir_all(root.join("d")).unwrap();
        std::os::unix::fs::symlink("usr", root.join("d")).unwrap();
        assert_eq!(names(), want, "below a linked directory");
        git(root, &["rm", "-q", "--cached", "d/x.sh"]);

        let refs = RefIndex::build(root).unwrap();
        let blocks = lex("a.sh", &root.join("a.sh")).unwrap();
        assert!(classify(&blocks[0], &policy(), &refs).stale);
        assert!(lex("gone.sh", &root.join("gone.sh")).is_err());
        std::fs::write(root.join(".git/index"), "damaged").unwrap();
        assert!(source_files(root).is_err() && RefIndex::build(root).is_err());
    }
}
