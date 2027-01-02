// AI-hint: Finds the comment blocks and docstrings in tracked sources and decides, from mios.toml [docs], which stay, move to the manual or go.
// AI-related: usr/libexec/mios/mios-manual, tools/native/mios-comment-lex/src/main.rs, usr/share/mios/mios.toml
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Read,
    path::Path,
    process::Command,
    sync::LazyLock,
};

use regex::{Regex, RegexBuilder};
use sha2::{Digest, Sha256};

pub type Outcome<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn at<'a>(table: &'a toml::Value, dotted: &str) -> Option<&'a toml::Value> {
    dotted.split('.').try_fold(table, |node, key| node.get(key))
}

/// The extensions the comment census covers.
const SCAN_EXT: &str = ".py .sh .bash .toml .ps1 .psm1 .rs .service .container .timer .socket .target .conf .yml .yaml";
const SKIP_DIRS: &str = ".git target node_modules __pycache__ .venv .rustup .cargo output";

fn is_skipped(dir: &str) -> bool {
    SKIP_DIRS.split(' ').any(|skipped| skipped == dir)
}

// ---- tracked sources ----

fn is_filesystem_root(root: &str) -> bool {
    fs::canonicalize(root).is_ok_and(|path| path.parent().is_none())
}

/// Path to Git mode, from the index of a checkout or a walk of a tree that has no `.git`.
/// The index is used so a link checked out as a plain file still counts as a link.
pub fn tracked_file_modes(root: &str) -> Outcome<BTreeMap<String, String>> {
    modes(root, is_filesystem_root(root))
}

fn modes(root: &str, whole_filesystem: bool) -> Outcome<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    if fs::symlink_metadata(Path::new(root).join(".git")).is_err() {
        if whole_filesystem {
            return Err("filesystem-root source scan requires a Git index".into());
        }
        walk(Path::new(root), "", &mut found)?;
        return Ok(found);
    }
    let mut git = Command::new("git");
    git.current_dir(root).args(["-c", "core.ignorecase=false"]);
    git.args(["-c", "core.fsmonitor=false", "ls-files", "--stage"]);
    git.args(["--full-name", "-z", "--"]);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            git.env_remove(key);
        }
    }
    git.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    let listed = git.output().ok().filter(|done| done.status.success());
    let listed = listed.ok_or("cannot read the tracked source index")?;
    let listed = String::from_utf8(listed.stdout)?;
    for record in listed.split('\0').filter(|record| !record.is_empty()) {
        let (metadata, rel) = record.split_once('\t').ok_or("malformed index record")?;
        let mode = metadata
            .strip_suffix(" 0")
            .ok_or_else(|| format!("unmerged source index entry: {rel}"))?;
        let mode = mode.split(' ').next().unwrap_or_default();
        found.insert(rel.to_owned(), mode.to_owned());
    }
    if whole_filesystem && found.is_empty() {
        return Err("filesystem-root source index is empty".into());
    }
    Ok(found)
}

fn walk(dir: &Path, prefix: &str, found: &mut BTreeMap<String, String>) -> Outcome<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let (path, kind) = (entry.path(), entry.file_type()?);
        let name = entry.file_name().into_string();
        let name = name.map_err(|name| format!("source name is not UTF-8: {name:?}"))?;
        if kind.is_dir() {
            if !is_skipped(&name) && !name.starts_with('.') {
                walk(&path, &format!("{prefix}{name}/"), found)?;
            }
        } else if !path.is_dir() {
            let mode = if kind.is_symlink() {
                "120000"
            } else {
                "100644"
            };
            found.insert(format!("{prefix}{name}"), mode.into());
        }
    }
    Ok(())
}

/// Every regular working file in the index as (relative, full) path, sorted; links and
/// anything below a linked directory are left out.
pub fn iter_tracked_files(root: &str) -> Outcome<Vec<(String, String)>> {
    regular_files(root, tracked_file_modes(root)?)
}

fn regular_files(root: &str, modes: BTreeMap<String, String>) -> Outcome<Vec<(String, String)>> {
    let base = fs::canonicalize(root)?;
    let mut files = Vec::new();
    'entry: for (rel, mode) in modes {
        if rel.contains(['\\', '\0']) || rel.split('/').any(|p| matches!(p, "" | "." | "..")) {
            return Err("invalid tracked source path".into());
        }
        match mode.as_str() {
            "120000" | "160000" => continue,
            "100644" | "100755" => {}
            _ => return Err("invalid tracked source mode".into()),
        }
        let mut full = base.clone();
        let mut parts = rel.split('/').peekable();
        while let Some(part) = parts.next() {
            full.push(part);
            let kind = match fs::symlink_metadata(&full) {
                Ok(data) => data.file_type(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue 'entry,
                Err(e) => return Err(e.into()),
            };
            if kind.is_symlink() {
                continue 'entry;
            }
            if parts.peek().is_some() && !kind.is_dir() {
                return Err("tracked source parent is not a directory".into());
            }
            if parts.peek().is_none() && !kind.is_file() {
                return Err("tracked source is not a regular file".into());
            }
        }
        files.push((rel, full.to_string_lossy().into_owned()));
    }
    Ok(files)
}

/// The files the comment census covers.
pub fn iter_source_files(root: &str) -> Outcome<Vec<(String, String)>> {
    let mut files = iter_tracked_files(root)?;
    files.retain(|(rel, full)| {
        !rel.split('/').any(is_skipped)
            && (SCAN_EXT.split(' ').any(|ext| rel.ends_with(ext)) || is_libexec_verb(rel, full))
    });
    Ok(files)
}

fn is_libexec_verb(rel: &str, full: &str) -> bool {
    let named = format!("/{rel}").contains("/usr/libexec/mios/")
        && !rel.rsplit('/').next().unwrap_or_default().contains('.');
    let mut head = Vec::new();
    named
        && fs::File::open(full).is_ok_and(|f| f.take(1024).read_to_end(&mut head).is_ok())
        && head.starts_with(b"#!")
        && !head.contains(&0)
}

// ---- blocks ----

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub path: String,
    /// 1-based and inclusive, as is `end_line`.
    pub start_line: usize,
    pub end_line: usize,
    /// line, docstring, inline or blockcomment
    pub kind: &'static str,
    pub style: &'static str,
    /// The comment without its markers.
    pub text: String,
    /// `text` in lower case with single spaces; `sha12` is its hash.
    pub norm: String,
    pub sha12: String,
    pub lines: usize,
    pub words: usize,
    /// file-header, pre-code, inline or orphan
    pub attach: &'static str,
    /// The first code line after the block.
    pub anchor_code: String,
    pub in_header_block: bool,
}

/// Python's str.isspace(): Unicode white space and U+001C..U+001F.
fn space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

fn strip(text: &str) -> &str {
    text.trim_matches(space)
}

/// Python's str.splitlines().
fn splitlines(text: &str) -> Vec<&str> {
    let ends =
        |c| matches!(c, '\n'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let (mut lines, mut rest) = (Vec::new(), text);
    while !rest.is_empty() {
        let at = rest.find(ends).unwrap_or(rest.len());
        lines.push(&rest[..at]);
        rest = &rest[at..];
        rest = rest.strip_prefix("\r\n").unwrap_or_else(|| {
            let mut after = rest.chars();
            after.next();
            after.as_str()
        });
    }
    lines
}

/// The line without one leading and one trailing comment marker.
fn unmark(line: &str) -> String {
    let text = line.trim_start_matches(space);
    let run = |c: char| Some(text.trim_start_matches(c)).filter(|rest| rest.len() < text.len());
    let body = run('#')
        .or_else(|| text.starts_with("//").then(|| run('/')).flatten())
        .or_else(|| run(';'))
        .or_else(|| {
            let markers = ["--", "<!--", "*", "/*"];
            markers.iter().find_map(|mark| text.strip_prefix(mark))
        });
    let line = body.map_or(line, |body| body.strip_prefix(space).unwrap_or(body));
    let line = line.trim_end_matches(space);
    let ends = ["-->", "--!>", "*/"];
    let cut = ends.iter().find_map(|mark| line.strip_suffix(mark));
    cut.unwrap_or(line).trim_end_matches(space).to_owned()
}

fn count_words(text: &str) -> usize {
    let (mut words, mut inside) = (0, false);
    for c in text.chars() {
        let starts = c.is_ascii_alphanumeric() || c == '_';
        words += usize::from(starts && !inside);
        inside = starts || (inside && matches!(c, '.' | '/' | ':' | '-'));
    }
    words
}

fn block(
    path: &str,
    (start_line, end_line): (usize, usize),
    (kind, style): (&'static str, &'static str),
    body: &[String],
    attach: &'static str,
    anchor: &str,
) -> Block {
    let text = body.join("\n");
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower.split(space).filter(|word| !word.is_empty()).collect();
    let norm = words.join(" ");
    let mut sha12 = format!("{:x}", Sha256::digest(&norm));
    sha12.truncate(12);
    Block {
        path: path.into(),
        start_line,
        end_line,
        kind,
        style,
        words: count_words(&text),
        text,
        norm,
        sha12,
        lines: body.len(),
        attach,
        anchor_code: strip(anchor).into(),
        in_header_block: false,
    }
}

/// Adjoining full-line comments, joined into one block when the run ends.
struct Runs<'a> {
    path: &'a str,
    style: &'static str,
    lines: &'a [&'a str],
    run: Vec<String>,
    start: usize,
    out: Vec<Block>,
}

impl<'a> Runs<'a> {
    fn new(path: &'a str, style: &'static str, lines: &'a [&'a str]) -> Self {
        let (run, start, out) = (Vec::new(), 0, Vec::new());
        Runs {
            path,
            style,
            lines,
            run,
            start,
            out,
        }
    }
    fn add(&mut self, row: usize, comment: &str) {
        if self.run.is_empty() {
            self.start = row;
        } else if row != self.start + self.run.len() {
            self.flush();
            self.start = row;
        }
        self.run.push(unmark(comment));
    }
    fn inline(&mut self, row: usize, comment: &str, anchor: &str) {
        let kind = ("inline", self.style);
        let body = [unmark(comment)];
        let one = block(self.path, (row, row), kind, &body, "inline", anchor);
        self.out.push(one);
    }
    fn flush(&mut self) {
        let run = std::mem::take(&mut self.run);
        if run.is_empty() {
            return;
        }
        let end = self.start + run.len() - 1;
        let is_marker = |line: &str| {
            let line = line.trim_start_matches(space);
            let marks = ["#", "//", ";", "--", "<!--", "*", "/*"];
            line.is_empty() || marks.iter().any(|mark| line.starts_with(mark))
        };
        let anchor = self.lines[end..].iter().find(|line| !is_marker(line));
        let attach = match (self.start, anchor) {
            (..=3, _) => "file-header",
            (_, Some(_)) => "pre-code",
            _ => "orphan",
        };
        let keys = ["AI-hint", "AI-related", "AI-functions"];
        let span = (self.start, end);
        self.out.push(Block {
            in_header_block: self.start <= 6
                && run
                    .iter()
                    .any(|line| keys.iter().any(|key| line.contains(key))),
            ..block(
                self.path,
                span,
                ("line", self.style),
                &run,
                attach,
                anchor.unwrap_or(&""),
            )
        });
    }
}

/// A file's bytes as text: undecodable ones replaced, without a byte-order mark, with plain line ends.
fn decoded(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let source = text.strip_prefix('\u{feff}').unwrap_or(&text);
    source.replace("\r\n", "\n")
}

/// The comment blocks of one file, or of `raw` read as that file. The flag is true when Python
/// source did not tokenize, so its comments were counted by the plain line lexer.
pub fn lex(path: &str, raw: Option<&[u8]>) -> (Vec<Block>, bool) {
    let read = raw.map_or_else(|| fs::read(path).unwrap_or_default(), <[u8]>::to_vec);
    let source = decoded(&read);
    let lines = splitlines(&source);
    let script = source.starts_with("#!") && lines[0].contains("python");
    if path.ends_with(".py") || script {
        return match lex_python(path, &source, &lines) {
            Some(blocks) => (blocks, false),
            None => (lex_lines(path, &lines, "#"), true),
        };
    }
    (lex_lines(path, &lines, comment_style(path)), false)
}

/// The comment blocks of `raw` read as the file `path` line by line, also when it is Python source.
pub fn lex_plain(path: &str, raw: &[u8]) -> Vec<Block> {
    lex_lines(path, &splitlines(&decoded(raw)), comment_style(path))
}

fn comment_style(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or_default();
    let (stem, ext) = name.rsplit_once('.').unwrap_or_default();
    match ext.to_lowercase().as_str() {
        _ if stem.trim_start_matches('.').is_empty() => "#",
        "rs" | "go" | "c" | "h" | "cs" | "ts" | "js" | "tsx" | "mjs" => "//",
        "md" | "html" | "xml" => "<!--",
        _ => "#",
    }
}

/// The word that ends the here-document this line opens.
fn heredoc(line: &str) -> Option<&str> {
    line.match_indices("<<").find_map(|(at, _)| {
        if line[..at].chars().next_back().is_some_and(|c| !space(c)) {
            return None;
        }
        let rest = &line[at + 2..];
        let rest = rest.strip_prefix('-').unwrap_or(rest);
        let rest = rest.trim_start_matches(space);
        let quote = rest.chars().next().filter(|c| matches!(c, '\'' | '"'));
        let rest = &rest[usize::from(quote.is_some())..];
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let named = end > 0 && !rest.starts_with(|c: char| c.is_ascii_digit());
        (named && quote.is_none_or(|q| rest[end..].starts_with(q))).then(|| &rest[..end])
    })
}

fn lex_lines(path: &str, lines: &[&str], style: &'static str) -> Vec<Block> {
    let mut runs = Runs::new(path, style, lines);
    let mut document: Option<&str> = None;
    let mut markup: Option<(usize, Vec<String>)> = None;
    for (index, raw) in lines.iter().enumerate() {
        let (row, line) = (index + 1, strip(raw));
        // A here-document's body is data: its comments belong to another language.
        if let Some(end) = document {
            if line == end || line.strip_suffix('\'') == Some(end) {
                document = None;
            }
            continue;
        }
        let comment = line.starts_with(style);
        document = if comment { None } else { heredoc(raw) };
        if document.is_some() {
            runs.flush();
        } else if style == "<!--" {
            if comment && markup.is_none() {
                markup = Some((row, Vec::new()));
            }
            let Some((_, body)) = &mut markup else {
                continue;
            };
            body.push(unmark(raw));
            if line.contains("-->") || line.contains("--!>") {
                let (start, body) = markup.take().unwrap_or_default();
                let attach = if start <= 3 { "file-header" } else { "orphan" };
                let kind = ("blockcomment", style);
                runs.out.push(Block {
                    in_header_block: body.iter().any(|text| text.contains("AI-hint")),
                    ..block(path, (start, row), kind, &body, attach, "")
                });
            }
        } else if comment {
            runs.add(row, raw);
        } else {
            runs.flush();
            if let Some((code, _)) = raw.split_once(style).filter(|cut| !strip(cut.0).is_empty()) {
                runs.inline(row, &raw[code.len()..], code);
            }
        }
    }
    runs.flush();
    runs.out
}

// ---- Python source ----

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Comment,
    Newline,
    Word,
    /// A string literal that can be a docstring: neither bytes nor formatted.
    Text,
    Mark(u8),
    Other,
}

struct Token<'a> {
    kind: Kind,
    text: &'a str,
    start: usize,
    row: usize,
    end_row: usize,
}

struct Scanner<'a> {
    source: &'a str,
    at: usize,
    row: usize,
    open: Vec<u8>,
    /// Formatted-string fields being read, one inside another.
    fields: usize,
    tokens: Vec<Token<'a>>,
}

static IDENTIFIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[_\p{XID_Start}]\p{XID_Continue}*$").expect("a valid pattern"));

/// Python's own limits on nesting; the second also bounds the recursion here.
const MAX_BRACKETS: usize = 200;
const MAX_FIELDS: usize = 150;

impl Scanner<'_> {
    fn peek(&self, ahead: usize) -> Option<u8> {
        self.source.as_bytes().get(self.at + ahead).copied()
    }
    /// Step over one byte, counting lines.
    fn step(&mut self) -> Option<u8> {
        let byte = self.peek(0)?;
        self.at += 1;
        self.row += usize::from(byte == b'\n');
        Some(byte)
    }

    /// Tokenize to the end of the source, or in a `field` of a formatted string to the brace that
    /// closes it, keeping only the field's comments. None: Python would refuse the source.
    fn scan(&mut self, field: bool) -> Option<()> {
        let outer = self.open.len();
        // Each indent is measured with tabs to 8 columns and to 1: both must agree.
        let mut indents = vec![(0, 0)];
        let (mut fresh, mut code) = (!field, false);
        // The last statement line ended with a colon: an indented block must follow, and only then.
        let mut opens_block = false;
        loop {
            if std::mem::take(&mut fresh) {
                let mut width = (0, 0);
                while let Some(byte @ (b' ' | b'\t' | b'\x0c')) = self.peek(0) {
                    width = match byte {
                        b' ' => (width.0 + 1, width.1 + 1),
                        b'\t' => ((width.0 / 8 + 1) * 8, width.1 + 1),
                        _ => (0, 0),
                    };
                    self.at += 1;
                }
                if !matches!(self.peek(0), None | Some(b'\n' | b'#')) {
                    let last = *indents.last()?;
                    let deeper = width.0 > last.0 && width.1 > last.1;
                    if deeper != std::mem::take(&mut opens_block) {
                        return None;
                    }
                    if deeper {
                        indents.push(width);
                    } else {
                        indents.retain(|indent| indent.0 <= width.0);
                        if indents.last() != Some(&width) {
                            return None;
                        }
                    }
                }
            }
            let (start, row) = (self.at, self.row);
            let Some(byte) = self.step() else {
                if field || opens_block || !self.open.is_empty() {
                    return None;
                }
                self.push(Kind::Newline, start, row);
                return Some(());
            };
            let kind = match byte {
                b' ' | b'\t' | b'\x0c' | b'\r' => continue,
                b'\n' => {
                    if field || !self.open.is_empty() {
                        continue;
                    }
                    fresh = true;
                    if !std::mem::take(&mut code) {
                        continue;
                    }
                    Kind::Newline
                }
                b'\\' => {
                    self.step().filter(|next| *next == b'\n')?;
                    self.peek(0)?;
                    continue;
                }
                b'#' => {
                    while self.peek(0).is_some_and(|next| next != b'\n') {
                        self.at += 1;
                    }
                    self.push(Kind::Comment, start, row);
                    continue;
                }
                b'}' if field && self.open.len() == outer => return Some(()),
                b':' if field && self.open.len() == outer => return self.format_spec(),
                b'(' | b'[' | b'{' => {
                    if self.open.len() >= MAX_BRACKETS {
                        return None;
                    }
                    self.open.push(byte);
                    Kind::Mark(byte)
                }
                b')' | b']' | b'}' => {
                    let opened = self.open.pop().filter(|_| self.open.len() >= outer)?;
                    if !matches!((opened, byte), (b'(', b')') | (b'[', b']') | (b'{', b'}')) {
                        return None;
                    }
                    Kind::Mark(byte)
                }
                b'\'' | b'"' => {
                    self.string(byte, "")?;
                    Kind::Text
                }
                b'!' if !field && self.peek(0) != Some(b'=') => return None,
                b'$' | b'?' | b'`' | 0..=0x1f | 0x7f => return None,
                b'_' | 0x80.. | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => {
                    let inside = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
                    while self.peek(0).is_some_and(inside) {
                        self.at += 1;
                    }
                    let word = &self.source[start..self.at];
                    if !word.is_ascii() && !IDENTIFIER.is_match(word) {
                        return None;
                    }
                    let prefix = word.to_ascii_lowercase();
                    let prefixes = "r u b br rb f fr rf t tr rt";
                    match self.peek(0) {
                        Some(quote @ (b'\'' | b'"'))
                            if prefixes.split(' ').any(|p| p == prefix) =>
                        {
                            self.step();
                            self.string(quote, &prefix)?;
                            if prefix.contains(['b', 'f', 't']) {
                                Kind::Other
                            } else {
                                Kind::Text
                            }
                        }
                        _ => Kind::Word,
                    }
                }
                _ => Kind::Mark(byte),
            };
            code |= kind != Kind::Newline;
            if kind != Kind::Newline {
                opens_block = kind == Kind::Mark(b':') && self.open.is_empty();
            }
            if !field {
                self.push(kind, start, row);
            }
        }
    }

    fn push(&mut self, kind: Kind, start: usize, row: usize) {
        self.tokens.push(Token {
            kind,
            text: &self.source[start..self.at],
            start,
            row,
            end_row: self.row,
        });
    }

    /// The rest of a string literal after its first quote.
    fn string(&mut self, quote: u8, prefix: &str) -> Option<()> {
        let formatted = prefix.contains(['f', 't']);
        let triple = self.peek(0) == Some(quote) && self.peek(1) == Some(quote);
        self.at += if triple { 2 } else { 0 };
        loop {
            match self.step()? {
                byte if byte == quote => {
                    if !triple {
                        return Some(());
                    }
                    if self.peek(0) == Some(quote) && self.peek(1) == Some(quote) {
                        self.at += 2;
                        return Some(());
                    }
                }
                b'\n' if !triple => return None,
                b'\\' if formatted && matches!(self.peek(0), Some(b'{' | b'}')) => {}
                b'\\' => {
                    let named = self.step()? == b'N' && self.peek(0) == Some(b'{');
                    if formatted && named && !prefix.contains('r') {
                        while self.step()? != b'}' {}
                    }
                }
                b'{' if formatted => {
                    if self.peek(0) == Some(b'{') {
                        self.at += 1;
                    } else {
                        self.field()?;
                    }
                }
                b'}' if formatted => {
                    self.step().filter(|next| *next == b'}')?;
                }
                _ => {}
            }
        }
    }

    fn field(&mut self) -> Option<()> {
        self.fields += 1;
        if self.fields > MAX_FIELDS {
            return None;
        }
        self.scan(true)?;
        self.fields -= 1;
        Some(())
    }

    fn format_spec(&mut self) -> Option<()> {
        loop {
            match self.step()? {
                b'}' => return Some(()),
                b'{' => self.field()?,
                _ => {}
            }
        }
    }
}

fn lex_python(path: &str, source: &str, lines: &[&str]) -> Option<Vec<Block>> {
    let mut scanner = Scanner {
        source,
        at: 0,
        row: 1,
        open: Vec::new(),
        fields: 0,
        tokens: Vec::new(),
    };
    if source.contains('\0') {
        return None;
    }
    scanner.scan(false)?;
    let mut runs = Runs::new(path, "#", lines);
    let (comments, tokens): (Vec<_>, Vec<_>) = scanner
        .tokens
        .into_iter()
        .partition(|token| token.kind == Kind::Comment);
    for token in &comments {
        let line_start = source[..token.start].rfind('\n').map_or(0, |at| at + 1);
        let before = source[line_start..token.start].chars().count();
        // A form feed also ends a line in `lines`, so this can be another line than the token's.
        let line = lines.get(token.row - 1).copied().unwrap_or_default();
        if line.chars().take(before).all(space) {
            runs.add(token.row, token.text);
        } else {
            runs.inline(token.row, token.text, line);
        }
    }
    runs.flush();
    let mut out = runs.out;
    let mut line = 0;
    out.extend(docstring(path, &tokens, "file-header"));
    while line < tokens.len() {
        let head = line + usize::from(tokens[line].text == "async");
        if matches!(tokens.get(head)?.text, "def" | "class") {
            let mut depth = 0;
            let colon = tokens[head..].iter().position(|token| {
                match token.kind {
                    Kind::Mark(b'(' | b'[' | b'{') => depth += 1,
                    Kind::Mark(b')' | b']' | b'}') => depth -= 1,
                    _ => {}
                }
                depth == 0 && token.kind == Kind::Mark(b':')
            })?;
            let mut body = head + colon + 1;
            body += usize::from(tokens.get(body)?.kind == Kind::Newline);
            out.extend(docstring(path, &tokens[body..], "pre-code"));
        }
        let rest = tokens[line..].iter();
        line += 1 + rest.take_while(|token| token.kind != Kind::Newline).count();
    }
    out.sort_by_key(|block| (block.start_line, block.end_line));
    Some(out)
}

/// The docstring `tokens` start with: a statement of nothing but plain string literals.
fn docstring(path: &str, tokens: &[Token], attach: &'static str) -> Option<Block> {
    let end = |token: &Token| matches!(token.kind, Kind::Newline | Kind::Mark(b';'));
    let statement = &tokens[..tokens.iter().position(end)?];
    let mut literals = statement;
    while let [first, inside @ .., last] = literals {
        if (first.kind, last.kind) != (Kind::Mark(b'('), Kind::Mark(b')')) {
            break;
        }
        literals = inside;
    }
    if literals.iter().any(|token| token.kind != Kind::Text) {
        return None;
    }
    let text: String = literals.iter().map(|token| literal(token.text)).collect();
    if text.is_empty() {
        return None;
    }
    let span = (statement.first()?.row, statement.last()?.end_row);
    let body: Vec<String> = splitlines(&text).into_iter().map(str::to_owned).collect();
    let kind = ("docstring", "\"\"\"");
    Some(block(path, span, kind, &body, attach, ""))
}

/// The value of a string literal. `\N{...}` stays as written.
fn literal(token: &str) -> String {
    let open = token.find(['\'', '"']).unwrap_or(0);
    let raw = token[..open].contains(['r', 'R']);
    let quoted = &token[open..];
    let width = if quoted.len() >= 6 && quoted.as_bytes()[1] == quoted.as_bytes()[0] {
        3
    } else {
        1
    };
    let mut rest = &quoted[width..quoted.len() - width];
    let mut out = String::new();
    while let Some((before, after)) = rest.split_once('\\').filter(|_| !raw) {
        out.push_str(before);
        let mut chars = after.chars();
        let escaped = chars.next().unwrap_or('\\');
        let (from, most, radix) = match escaped {
            '0'..='7' => (0, 3, 8),
            'x' => (1, 2, 16),
            'u' => (1, 4, 16),
            'U' => (1, 8, 16),
            _ => (0, 0, 10),
        };
        let digits = after[from..].chars().take(most);
        let digits = digits.take_while(|c| c.is_digit(radix)).count();
        if digits > 0 {
            let code = u32::from_str_radix(&after[from..from + digits], radix).ok();
            out.push(code.and_then(char::from_u32).unwrap_or('\u{fffd}'));
            rest = &after[from + digits..];
            continue;
        }
        match escaped {
            '\n' => {}
            '\\' | '\'' | '"' => out.push(escaped),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            _ => out.extend(['\\', escaped]),
        }
        rest = chars.as_str();
    }
    out + rest
}

// ---- references ----

/// The paths each file's AI header names that do not exist, as `mios-gate doc-refs-headers` found.
#[derive(Default)]
pub struct RefIndex(HashMap<String, Vec<String>>);

impl RefIndex {
    pub fn build(root: &str) -> Outcome<RefIndex> {
        let named = |key| std::env::var(key).ok().filter(|value| !value.is_empty());
        let native = named("MIOS_NATIVE_BIN_DIR");
        let built = |profile| format!("{root}/src/mios-rs/target/{profile}/mios-gate");
        let places = [
            named("MIOS_GATE_BIN"),
            native.as_ref().map(|dir| format!("{dir}/mios-gate")),
            Some(built("release")),
            Some(built("debug")),
            Some("/usr/libexec/mios/mios-gate".into()),
        ];
        let gate = places
            .into_iter()
            .flatten()
            .find(|p| Path::new(p).is_file());
        // A named native directory is the only source of tools: PATH is not consulted then.
        let gate = gate.or_else(|| native.is_none().then(|| "mios-gate".into()));
        let missing = "mios-gate is not built, so no reference was resolved";
        let gate: String = gate.ok_or(missing)?;
        let args = ["doc-refs-headers", "--root", root, "--format", "json"];
        let done = match Command::new(&gate).args(args).output() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing.into()),
            done => done.map_err(|e| format!("{gate}: {e}"))?,
        };
        let report = std::str::from_utf8(&done.stdout).ok();
        let report = report.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        let Some(report) = report.filter(serde_json::Value::is_object) else {
            let said = String::from_utf8_lossy(&done.stderr);
            let said: String = strip(&said).chars().take(300).collect();
            let status = done.status;
            return Err(
                format!("{gate} doc-refs-headers returned no report ({status}): {said}").into(),
            );
        };
        let text = |key| report.get(key).and_then(|v| v.as_str()).unwrap_or_default();
        if text("status") == "could_not_run" {
            return Err(format!("doc-refs-headers could not run: {}", text("summary")).into());
        }
        let findings = match report.get("findings") {
            None => &[],
            Some(serde_json::Value::Array(findings)) => findings.as_slice(),
            Some(_) => return Err("doc-refs-headers findings are not a list".into()),
        };
        let rows: Option<Vec<&str>> = findings.iter().map(|row| row.as_str()).collect();
        let rows = rows.ok_or("a doc-refs-headers finding is not text")?;
        Ok(RefIndex::from_findings(rows))
    }

    /// From the rows of `mios-gate doc-refs-headers`: a file, a tab and the path it names.
    pub fn from_findings<'a>(rows: impl IntoIterator<Item = &'a str>) -> RefIndex {
        let mut index = RefIndex::default();
        for (rel, target) in rows.into_iter().filter_map(|row| row.split_once('\t')) {
            let targets = index.0.entry(rel.into()).or_default();
            targets.push(target.into());
        }
        index
    }

    fn names_missing(&self, block: &Block) -> bool {
        let mut targets = self.0.get(&block.path).into_iter().flatten();
        targets.any(|target| block.text.contains(target))
    }
}

// ---- classification ----

/// Thresholds and signal patterns from mios.toml [docs] and [ai_tag].
pub struct Policy {
    pub stay_max_lines: i64,
    pub stay_max_words: i64,
    pub migrate_min_lines: i64,
    pub migrate_min_words: i64,
    pub hint_max_chars: i64,
    /// Share of a block's words a manual passage must keep before the block may be deleted.
    pub landing_min_word_ratio: f64,
    blocklist: Vec<Glob>,
    llm_payload: Vec<Glob>,
    why: Option<Regex>,
    narrative: Option<Regex>,
    fact: Option<Regex>,
    code: Option<Regex>,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            stay_max_lines: 2,
            stay_max_words: 25,
            migrate_min_lines: 6,
            migrate_min_words: 60,
            hint_max_chars: 400,
            landing_min_word_ratio: 0.90,
            blocklist: Vec::new(),
            llm_payload: Vec::new(),
            why: None,
            narrative: None,
            fact: None,
            code: None,
        }
    }
}

impl Policy {
    pub fn from_toml(merged: &toml::Value) -> Outcome<Policy> {
        for key in ["docs", "docs.signals", "ai_tag"] {
            if at(merged, key).is_some_and(|value| !value.is_table()) {
                return Err(format!("mios.toml [{key}] is not a table").into());
            }
        }
        let number = |key: &str, default: f64| {
            let Some(value) = at(merged, key) else {
                return Ok(default);
            };
            let number = value.as_float().or(value.as_integer().map(|n| n as f64));
            let number = number.or_else(|| value.as_str()?.trim().parse().ok());
            number.ok_or_else(|| format!("mios.toml {key} is not a number"))
        };
        let whole = |key: &str, default: i64| number(key, default as f64).map(|n| n as i64);
        let texts = |key: &str| -> Result<Vec<String>, String> {
            let rows = match at(merged, key) {
                None => &[],
                Some(toml::Value::Array(rows)) => rows.as_slice(),
                Some(one) => std::slice::from_ref(one),
            };
            let text = |row: &toml::Value| row.as_str().map(str::to_owned);
            let texts: Option<Vec<String>> = rows.iter().map(text).collect();
            let mut texts =
                texts.ok_or_else(|| format!("mios.toml {key} is not a list of text"))?;
            texts.retain(|text| !text.is_empty());
            Ok(texts)
        };
        let globs = |key: &str| -> Outcome<Vec<Glob>> {
            let globs: Result<_, _> = texts(key)?.iter().map(|glob| Glob::new(glob)).collect();
            Ok(globs?)
        };
        let signal = |name: &str| -> Outcome<Option<Regex>> {
            let patterns = texts(&format!("docs.signals.{name}"))?.join("|");
            let compile = |p| RegexBuilder::new(p).case_insensitive(true).build();
            let pattern = Some(patterns.as_str()).filter(|p| !p.is_empty());
            Ok(pattern.map(compile).transpose()?)
        };
        let base = Policy::default();
        let ratio = number("docs.landing_min_word_ratio", base.landing_min_word_ratio)?;
        Ok(Policy {
            stay_max_lines: whole("docs.stay_max_lines", base.stay_max_lines)?,
            stay_max_words: whole("docs.stay_max_words", base.stay_max_words)?,
            migrate_min_lines: whole("docs.migrate_min_lines", base.migrate_min_lines)?,
            migrate_min_words: whole("docs.migrate_min_words", base.migrate_min_words)?,
            hint_max_chars: whole("ai_tag.hint_max_chars", base.hint_max_chars)?,
            landing_min_word_ratio: ratio,
            blocklist: globs("docs.blocklist_globs")?,
            llm_payload: globs("docs.llm_payload_globs")?,
            why: signal("why")?,
            narrative: signal("narrative")?,
            fact: signal("fact")?,
            code: signal("code")?,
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

fn listed(path: &str, globs: &[Glob]) -> bool {
    globs.iter().any(|glob| glob.matches(path))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    /// STAY, MIGRATE, DROP, READONLY or MIGRATE_HEADER
    pub cls: &'static str,
    /// The one rule that decided.
    pub reason: &'static str,
    /// The block names a path that does not exist.
    pub stale: bool,
    /// note, heading-fact, adr-candidate or nothing
    pub as_: &'static str,
}

/// The length of the AI-hint, with the prose lines that continue it.
fn hint_prose_len(text: &str) -> usize {
    let (mut total, mut in_hint) = (0, false);
    for line in splitlines(text) {
        let key = line.trim_start_matches(space);
        let key = key.strip_prefix('#').unwrap_or(key);
        let key = key.trim_start_matches(space).strip_prefix("AI-");
        let key = key.and_then(|key| key.split_once(':')).map(|cut| cut.0);
        let key = key.filter(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_lowercase()));
        // A bare path or a divider ends the hint: only prose continues it.
        let body = line.trim_start_matches(space).trim_start_matches('#');
        let body = strip(body);
        in_hint = match key {
            Some(key) => key == "hint",
            None => {
                in_hint
                    && !["---", "===", "***"]
                        .iter()
                        .any(|bar| body.starts_with(bar))
                    && !body.chars().all(|c| "-=*_ ".contains(c))
                    && body.split(space).filter(|word| !word.is_empty()).count() >= 3
            }
        };
        if in_hint {
            total += line.chars().count() + 1;
        }
    }
    total
}

static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{L}").expect("a valid pattern"));

/// A short line that only names what follows: capitals, a trailing colon or title case.
fn is_label(flat: &str) -> bool {
    let capitals = flat.chars().any(char::is_uppercase) && !flat.chars().any(char::is_lowercase);
    let mut initials = flat.split(space).filter_map(|word| word.chars().next());
    !flat.is_empty()
        && (capitals
            || flat.ends_with(':')
            || initials.all(|c| c.is_uppercase() || !LETTER.is_match(c.encode_utf8(&mut [0; 4]))))
}

/// The verdict of the first rule that applies.
pub fn classify(block: &Block, policy: &Policy, refs: Option<&RefIndex>) -> Verdict {
    let stale = refs.is_some_and(|refs| refs.names_missing(block));
    let (cls, reason, as_) = rule(block, policy);
    Verdict {
        cls,
        reason,
        stale,
        as_,
    }
}

fn rule(block: &Block, policy: &Policy) -> (&'static str, &'static str, &'static str) {
    let text = block.text.as_str();
    let hit =
        |signal: &Option<Regex>, text: &str| signal.as_ref().is_some_and(|s| s.is_match(text));
    let (lines, words) = (block.lines as i64, block.words as i64);

    // Extracting from a generated file would count its source twice.
    if listed(&block.path, &policy.blocklist) {
        return ("DROP", "generated-artifact", "");
    }
    // This string is sent to a model.
    if block.kind == "docstring" && listed(&block.path, &policy.llm_payload) {
        return ("READONLY", "llm-payload", "");
    }
    if block.in_header_block {
        let hint = hint_prose_len(text);
        let size = if hint > 0 { hint } else { text.chars().count() };
        return if size as i64 > policy.hint_max_chars {
            ("MIGRATE_HEADER", "overlong-hint", "")
        } else {
            ("STAY", "ai-header", "")
        };
    }
    let mut full = splitlines(text);
    full.retain(|line| !strip(line).is_empty());
    let code = full.iter().filter(|line| hit(&policy.code, line)).count();
    if !full.is_empty() && code * 2 >= full.len() && words < 4 * lines.max(1) {
        return ("DROP", "commented-out-code", "");
    }
    let mut stops = text.match_indices(['.', '!', '?']);
    let ends_sentence = stops.any(|(at, _)| text[at + 1..].chars().next().is_none_or(space));
    let ruled = |line: &&str| line.chars().all(|c| space(c) || "-=*_~+.#".contains(c));
    let labelled =
        words <= 8 && !ends_sentence && !hit(&policy.why, text) && is_label(strip(&full.join(" ")));
    if !full.is_empty() && (full.iter().all(ruled) || labelled) {
        return if hit(&policy.fact, text) {
            ("MIGRATE", "banner-fact", "heading-fact")
        } else {
            ("DROP", "banner", "")
        };
    }
    let narrative = hit(&policy.narrative, text);
    let (few_lines, few_words) = (
        lines <= policy.stay_max_lines,
        words <= policy.stay_max_words,
    );
    if block.kind == "inline" && (few_words || !narrative) {
        return ("STAY", "inline-scoped", "");
    }
    if few_lines && few_words {
        return ("STAY", "local-scoped", "");
    }
    if few_lines && narrative {
        return ("MIGRATE", "fat-inline-narrative", "note");
    }
    if lines >= policy.migrate_min_lines || words >= policy.migrate_min_words {
        return match narrative {
            true if words >= 250 => ("MIGRATE", "narrative-history", "adr-candidate"),
            true => ("MIGRATE", "narrative-history", ""),
            false => ("MIGRATE", "narrative-rationale", ""),
        };
    }
    if narrative {
        ("MIGRATE", "midsize-narrative", "")
    } else {
        ("STAY", "midsize-why", "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lexed(path: &str, source: &str) -> (Vec<String>, bool) {
        let (blocks, degraded) = lex(path, Some(source.as_bytes()));
        let row = |b: Block| {
            let (from, to, header) = (b.start_line, b.end_line, b.in_header_block);
            let (kind, attach, text) = (b.kind, b.attach, b.text.replace('\n', "/"));
            let (anchor, sha) = (b.anchor_code, b.sha12);
            format!(
                "{from}-{to}|{kind}|{attach}|{header}|{text}|{anchor} {sha} {}",
                b.words
            )
        };
        (blocks.into_iter().map(row).collect(), degraded)
    }

    #[test]
    fn python_comments_and_docstrings() {
        let source = r##"#!/usr/bin/env python3
# AI-hint: header
r"""Raw \d doc."""
x = f"""{
    a # inside
}#no""" # after
class A(B, m=lambda: 0): "one" 'line\x21'
async def f(a="# no"):

    # note
    # more
    ("""Say \\
  \"hi\".""")
    return b"# no" # yes
def g():
    f"not a doc"
"##;
        let expected = [
            r#"1-2|line|file-header|True|!/usr/bin/env python3/AI-hint: header|r"""Raw \d doc.""" c7e3fbf6e7a7 4"#,
            r#"3-3|docstring|file-header|False|Raw \d doc.| 375f40647d6f 3"#,
            r#"5-5|inline|inline|False|inside|a # inside 106b086224a4 1"#,
            r##"6-6|inline|inline|False|after|}#no""" # after f39592393ef0 1"##,
            r#"7-7|docstring|pre-code|False|oneline!| 5654b6f50b38 1"#,
            r#"10-11|line|pre-code|False|note/more|("""Say \\ 6666865afe95 2"#,
            r#"12-13|docstring|pre-code|False|Say \/  "hi".| 46275746926a 2"#,
            r##"14-14|inline|inline|False|yes|return b"# no" # yes 8a798890fe93 1"##,
        ]
        .map(|row| row.replace("True", "true").replace("False", "false"));
        assert_eq!(lexed("usr/bin/tool", source), (expected.to_vec(), false));
    }

    #[test]
    fn python_that_does_not_tokenize_is_reported() {
        let expected = [
            "1-1|line|file-header|false|a|x = \"open ca978112ca1b 1",
            "3-3|line|file-header|false|b| 3e23e8160039 1",
        ];
        let (rows, degraded) = lexed("a.py", "# a\nx = \"open\n# b\n");
        assert_eq!(
            (rows, degraded),
            (expected.map(String::from).to_vec(), true)
        );
        for source in [
            "x = (1]\n",
            "x = (1\n",
            "x = $y\n",
            "if x:\n    y\n  z\n",
            "x = 1 \\",
            "x = 1 # \0\n",
            "x\u{a0}= 1\n",
            "x = \u{b2}\n",
            "f'}'\n",
            "def f():\n'doc'\n",
            "x = 1\n  y = 2\n",
            "if x:\n    # note\n",
        ] {
            assert!(lexed("a.py", source).1, "{source}");
        }
        for (open, close, most) in [("(", ")", MAX_BRACKETS), ("f'{", "}'", MAX_FIELDS)] {
            let nested = |deep| format!("x = {}1{}\n", open.repeat(deep), close.repeat(deep));
            assert!(!lexed("a.py", &nested(most)).1, "{open}");
            assert!(lexed("a.py", &nested(20_000)).1, "{open}");
        }
        for source in [
            "x = {1: 2,\n3: 4}\n",
            "é1 = f'{{}}'\n",
            "if x: y\nz = a[1:]\n",
        ] {
            assert!(!lexed("a.py", source).1, "{source}");
        }
    }

    #[test]
    fn here_documents_inline_comments_and_markup() {
        let shell = "# AI-hint: x\n\n\n# usage: x <<EOF\ncat <<-'EOF' >y\n# inner\nEOF\nrun a # why\n;# odd\n# last\n";
        let expected = [
            "1-1|line|file-header|true|AI-hint: x|cat <<-'EOF' >y 41a4aded204d 2",
            "4-4|line|pre-code|false|usage: x <<EOF|cat <<-'EOF' >y 526d8410e291 3",
            "8-8|inline|inline|false|why|run a 2be23c585f15 1",
            "9-9|inline|inline|false|odd|; 990cb8ebd0af 1",
            "10-10|line|orphan|false|last| 3547cb112ac4 1",
        ];
        assert_eq!(lexed("t.sh", shell).0, expected);
        let markup = "\u{feff}<!-- AI-hint: one --!>\r\ntext\r\n<!-- two\r\nthree --> \r\n";
        let expected = [
            "1-1|blockcomment|file-header|true|AI-hint: one| e9d557190c40 2",
            "3-4|blockcomment|file-header|false|two/three| 1ab23de9e663 2",
        ];
        assert_eq!(lexed("t.md", markup).0, expected);
        // `--!` alone does not end a comment.
        let (rows, _) = lexed("t.md", "<!-- first --!\nsecond --!>\ntext\n");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].starts_with("1-2|blockcomment|file-header|false|first --!/second|"));
        // Case and spacing do not change the hash, and Python read line by line has no docstring.
        let plain = |source: &str| lex_plain("a.py", source.as_bytes());
        let (one, two) = (plain("# Same  Text\n# here\n"), plain("# same text here\n"));
        assert_eq!(one[0].sha12, two[0].sha12);
        assert!(plain("'''doc'''\n").is_empty());
    }

    #[test]
    fn verdicts() {
        let config = r#"
            [docs]
            blocklist_globs = ["gen/**", "**/*.generated.*"]
            llm_payload_globs = "ai/**"
            [docs.signals]
            why = '\bbecause\b'
            narrative = ['\boperator\b', '\bpreviously\b']
            fact = '\bdeprecated\b'
            code = '^\s*(if|return|fi)\b'
            [ai_tag]
            hint_max_chars = 40"#;
        let policy = Policy::from_toml(&toml::from_str(config).unwrap()).unwrap();
        let stale = RefIndex(HashMap::from([(
            "a/x.sh".into(),
            vec!["tools/gone.py".into()],
        )]));
        let verdict = |text: &str, kind, path: &str| {
            let body: Vec<String> = text.lines().map(str::to_owned).collect();
            let block = Block {
                in_header_block: text.starts_with("AI-hint"),
                ..super::block(path, (1, 1), (kind, "#"), &body, "pre-code", "")
            };
            let found = classify(&block, &policy, Some(&stale));
            format!(
                "{} {} {} {}",
                found.cls, found.reason, found.as_, found.stale
            )
        };
        let related = format!(
            "AI-hint: short\n/usr/share/x\nAI-related: {}",
            "y, ".repeat(30)
        );
        let many = |text: &str, times| text.repeat(times);
        for (text, expected) in [
            (related.as_str(), "STAY ai-header  false"),
            (
                "AI-hint: short\nbut three more words follow it on this line",
                "MIGRATE_HEADER overlong-hint  false",
            ),
            ("if x; then\nreturn 1\nfi", "DROP commented-out-code  false"),
            ("if x\nplain words", "DROP commented-out-code  false"),
            ("AI-hint: thirty characters long", "STAY ai-header  false"),
            ("Ports. Names", "STAY local-scoped  false"),
            (
                &many(&(many("word ", 20) + "\n"), 3),
                "MIGRATE narrative-rationale  false",
            ),
            ("-----", "DROP banner  false"),
            ("DEPRECATED", "MIGRATE banner-fact heading-fact false"),
            ("SECTION: PORTS", "DROP banner  false"),
            ("bump the retry count", "STAY local-scoped  false"),
            ("see tools/gone.py for it", "STAY local-scoped  true"),
            ("see tools/ok.py for it", "STAY local-scoped  false"),
            (
                &many("operator ", 30),
                "MIGRATE fat-inline-narrative note false",
            ),
            (&many("word one\n", 6), "MIGRATE narrative-rationale  false"),
            (
                &many("The operator\n", 6),
                "MIGRATE narrative-history  false",
            ),
            (
                &many("operator word\n", 125),
                "MIGRATE narrative-history adr-candidate false",
            ),
            (
                "a previously b\nc d\ne f",
                "MIGRATE midsize-narrative  false",
            ),
            (
                "step one here\nstep two here\nstep three here",
                "STAY midsize-why  false",
            ),
        ] {
            assert_eq!(verdict(text, "line", "a/x.sh"), expected, "{text}");
        }
        let generated = "DROP generated-artifact  false";
        assert_eq!(verdict("x", "line", "gen/a.sh"), generated);
        assert_eq!(verdict("x", "line", "b/a.generated.sh"), generated);
        assert_eq!(
            verdict("Say hi.", "docstring", "ai/p.py"),
            "READONLY llm-payload  false"
        );
        // A missing path counts only in the file whose header names it.
        assert_eq!(
            verdict("see tools/gone.py for it", "line", "a/y.sh"),
            "STAY local-scoped  false"
        );
        let long = many("word ", 30);
        assert_eq!(verdict(&long, "inline", "b"), "STAY inline-scoped  false");
        for broken in [
            "docs.signals.why = '('",
            "docs.signals.why = 5",
            "docs.blocklist_globs = [1]",
            "docs.stay_max_lines = 'x'",
            "docs = 'x'",
            "ai_tag = 3",
        ] {
            let merged = toml::from_str(broken).unwrap();
            assert!(Policy::from_toml(&merged).is_err(), "{broken}");
        }
    }

    #[test]
    fn verdicts_under_the_shipped_settings() {
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let settings = std::fs::read_to_string(shipped).unwrap().parse().unwrap();
        let policy = Policy::from_toml(&settings).unwrap();
        assert_eq!(policy.landing_min_word_ratio, 0.90);
        assert_eq!(Policy::default().landing_min_word_ratio, 0.90);
        let two_lines = "Exposes the local port to the tailnet through the funnel, for a guest.\n\
                         Requires an active and signed in daemon on this host and on the other one.";
        let history = "The operator hit a regression here previously.\n\
                       The root cause was a race between the firstboot unit and the pod.\n\
                       This was reverted once, then reinstated with a different invariant.\n\
                       See ADR-0004 and Law 8 for why the projection must not be bypassed.\n\
                       Previously the alternative was rejected because it degraded the lane.\n\
                       The rationale is recorded here so the next reader does not repeat it.\n\
                       An incident followed; the operator asked for the guard to stay.\n"
            .repeat(6);
        let plain = "This routine converts the payload into the wire format.\n".repeat(8);
        let assistant = "You are a helpful assistant. ".repeat(12);
        let long_hint = format!("AI-hint: {}", "x".repeat(4000));
        let more = "more prose here ".repeat(20);
        let wrapped = format!("# AI-hint: {}\n# {more}", "word ".repeat(40));
        // A path under the hint and the keys after it are not part of it.
        let bannered = format!("# AI-hint: short one\n# /usr/{}", "x".repeat(400));
        let related = format!("# AI-hint: short\n# AI-related: {}", "a, ".repeat(200));
        let code = "if [ -f x ]; then\nreturn 1\nfi\ndone";
        let told = "Reverted previously.\nThe operator asked for it.\nSee the incident.";
        let steps = "step one here\nstep two here\nstep three here";
        for (path, kind, text, expected) in [
            (
                "automation/lib/globals.sh",
                "line",
                "Generated constants file",
                "DROP generated-artifact ",
            ),
            (
                "usr/share/mios/prompts/system.md",
                "docstring",
                "System prompt text",
                "READONLY llm-payload ",
            ),
            (
                "usr/share/mios/ai/system.py",
                "docstring",
                assistant.as_str(),
                "READONLY llm-payload ",
            ),
            ("a.ps1", "line", two_lines, "STAY midsize-why "),
            (
                "a.py",
                "inline",
                "Set fallback timeout to 5s",
                "STAY inline-scoped ",
            ),
            (
                "a.sh",
                "inline",
                "guard against zero",
                "STAY inline-scoped ",
            ),
            (
                "a.sh",
                "line",
                "AI-hint: short purpose line",
                "STAY ai-header ",
            ),
            ("a.sh", "line", &long_hint, "MIGRATE_HEADER overlong-hint "),
            ("a.sh", "line", &wrapped, "MIGRATE_HEADER overlong-hint "),
            ("a.sh", "line", &bannered, "STAY ai-header "),
            ("a.sh", "line", &related, "STAY ai-header "),
            ("a.sh", "line", code, "DROP commented-out-code "),
            ("a.sh", "line", "----------", "DROP banner "),
            ("a.sh", "line", "SECTION: PORTS", "DROP banner "),
            (
                "a.sh",
                "line",
                "DEPRECATED",
                "MIGRATE banner-fact heading-fact",
            ),
            ("a.sh", "line", "bump the retry count", "STAY local-scoped "),
            (
                "a.sh",
                "line",
                &history,
                "MIGRATE narrative-history adr-candidate",
            ),
            ("a.sh", "line", &plain, "MIGRATE narrative-rationale "),
            ("a.sh", "line", told, "MIGRATE midsize-narrative "),
            ("a.sh", "line", steps, "STAY midsize-why "),
        ] {
            let body: Vec<String> = text.lines().map(str::to_owned).collect();
            let span = (1, body.len());
            let block = Block {
                in_header_block: text.contains("AI-hint"),
                ..super::block(path, span, (kind, "#"), &body, "pre-code", "x = 1")
            };
            let found = classify(&block, &policy, None);
            let found = format!("{} {} {}", found.cls, found.reason, found.as_);
            assert_eq!(found, expected, "{path}: {text}");
        }
    }

    fn git(root: &str, args: &[&str], input: &str) {
        let line = "cd \"$0\" && printf %s \"$1\" | { shift; git \"$@\"; }";
        let done = Command::new("sh")
            .args(["-c", line, root, input])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    #[test]
    fn the_index_decides_which_files_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let put = |rel: &str, text: &str| {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        assert!(
            modes(root, true).is_err(),
            "a root without an index is never walked"
        );
        put("good.sh", "echo\n");
        put(".venv/skipped.sh", "echo\n");
        std::os::unix::fs::symlink("good.sh", dir.path().join("link.sh")).unwrap();
        let walked = tracked_file_modes(root).unwrap();
        let rows: Vec<_> = walked
            .iter()
            .map(|row| format!("{} {}", row.0, row.1))
            .collect();
        assert_eq!(rows, ["good.sh 100644", "link.sh 120000"]);
        let odd = dir
            .path()
            .join(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"\xff.sh"));
        fs::write(&odd, "echo\n").unwrap();
        assert!(
            tracked_file_modes(root).is_err(),
            "a file is never left out unsaid"
        );
        fs::remove_file(odd).unwrap();

        git(root, &["init", "-q"], "");
        assert!(modes(root, true).is_err(), "an empty root index is refused");
        for rel in [
            "linked/a.sh",
            "gone.sh",
            "target/b.sh",
            "usr/libexec/mios/verb",
            "note.txt",
        ] {
            put(rel, "#!/bin/sh\n");
        }
        git(root, &["add", "."], "");
        put("usr/libexec/mios/blob", "#!x\0");
        git(root, &["add", "."], "");
        put("untracked.sh", "echo\n");
        fs::remove_file(dir.path().join("gone.sh")).unwrap();
        fs::rename(dir.path().join("linked"), dir.path().join("moved")).unwrap();
        std::os::unix::fs::symlink("moved", dir.path().join("linked")).unwrap();
        let index = || fs::read(dir.path().join(".git/index")).unwrap();
        let before = index();
        let names = |files: Vec<(String, String)>| -> Vec<String> {
            files.into_iter().map(|file| file.0).collect()
        };
        let tracked = names(iter_tracked_files(root).unwrap());
        assert_eq!(
            tracked,
            [
                ".venv/skipped.sh",
                "good.sh",
                "note.txt",
                "target/b.sh",
                "usr/libexec/mios/blob",
                "usr/libexec/mios/verb"
            ]
        );
        let census = names(iter_source_files(root).unwrap());
        assert_eq!(census, ["good.sh", "usr/libexec/mios/verb"]);
        assert_eq!(index(), before, "reading leaves the index as it was");
        // A checkout without links holds a small file in place of each one.
        fs::remove_file(dir.path().join("link.sh")).unwrap();
        put("link.sh", "good.sh");
        assert_eq!(names(iter_source_files(root).unwrap()), census);

        fs::remove_file(dir.path().join("note.txt")).unwrap();
        fs::create_dir(dir.path().join("note.txt")).unwrap();
        assert!(
            iter_tracked_files(root).is_err(),
            "only regular files are sources"
        );
        let entry = format!("100644 {} 2\tgood.sh\n", "1".repeat(40));
        git(root, &["update-index", "--index-info"], &entry);
        let refused = tracked_file_modes(root).unwrap_err().to_string();
        assert_eq!(refused, "unmerged source index entry: good.sh");
        put(".git/index", "invalid");
        assert!(tracked_file_modes(root).is_err());
        for rel in ["../up.sh", "/abs.sh", "a//b.sh", "a/./b.sh", "a\\b.sh", ""] {
            let one = BTreeMap::from([(rel.to_owned(), "100644".to_owned())]);
            assert!(regular_files(root, one).is_err(), "{rel}");
        }
    }

    #[test]
    fn missing_references_come_from_the_gate() {
        use std::os::unix::fs::PermissionsExt;
        // A gate these name would answer for the one of this test.
        for name in ["MIOS_GATE_BIN", "MIOS_NATIVE_BIN_DIR"] {
            std::env::remove_var(name);
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let gate = dir.path().join("src/mios-rs/target/release/mios-gate");
        fs::create_dir_all(gate.parent().unwrap()).unwrap();
        fs::create_dir_all(dir.path().join("usr/share/mios")).unwrap();
        fs::write(dir.path().join("usr/share/mios/mios.toml"), "").unwrap();
        let answer = |script: &str| {
            // Written by a child: a test thread that forks now would hold it open for writing.
            let args = ["-c", "printf '#!/bin/sh\\n%s\\n' \"$1\" >\"$0\""];
            let mut write = Command::new("sh");
            write.args(args).arg(&gate).arg(script);
            assert!(write.status().unwrap().success());
            fs::set_permissions(&gate, fs::Permissions::from_mode(0o755)).unwrap();
            RefIndex::build(root)
                .map(|index| index.0)
                .map_err(|e| e.to_string())
        };
        let found =
            answer(r#"printf '{"status":"fail","findings":["a.sh\\tb.py","no tab"]}'; exit 1"#);
        assert_eq!(
            found.unwrap(),
            HashMap::from([("a.sh".into(), vec!["b.py".into()])])
        );
        let refused = answer(r#"echo '{"status":"could_not_run","summary":"no tree"}'"#);
        assert_eq!(
            refused.unwrap_err(),
            "doc-refs-headers could not run: no tree"
        );
        for unread in [r#"{"findings":null}"#, r#"{"findings":[1]}"#, "[]"] {
            assert!(answer(&format!("echo '{unread}'")).is_err(), "{unread}");
        }
        let refused = answer("echo broken >&2; exit 2").unwrap_err();
        assert!(
            refused.ends_with("returned no report (exit status: 2): broken"),
            "{refused}"
        );
    }
}
