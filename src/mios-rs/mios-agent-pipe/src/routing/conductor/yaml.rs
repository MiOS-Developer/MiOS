// AI-hint: Reads the YAML that workflow files use: block and flow collections, every scalar style and one document; anchors, tags and merge keys are refused.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/conductor.rs, usr/share/mios/conductor
use serde_json::{Map, Value};

use crate::py;

type Out<T> = Result<T, String>;

const MAX_DEPTH: usize = 100;

/// The document's value; an empty document is null.
pub fn load(text: &str) -> Out<Value> {
    let odd = |c: char| {
        matches!(c, '\u{fffe}' | '\u{ffff}') || (c.is_control() && !"\t\n\r\u{85}".contains(c))
    };
    if text.contains(odd) {
        return Err("control characters are not allowed".into());
    }
    let mut reader = Reader {
        src: text.replace("\r\n", "\n").chars().collect(),
        at: 0,
        depth: 0,
    };
    reader.gap()?;
    if reader.marker("---") {
        reader.at += 3;
        reader.gap()?;
    }
    let value = reader.value_after(-1, true)?;
    reader.gap()?;
    if reader.marker("...") {
        reader.at += 3;
        reader.gap()?;
    }
    match reader.peek(0) {
        None => Ok(value),
        Some(_) => reader.fail("expected the end of the document"),
    }
}

struct Reader {
    src: Vec<char>,
    at: usize,
    depth: usize,
}

fn blank(c: Option<char>) -> bool {
    matches!(c, None | Some(' ' | '\t' | '\n'))
}

fn insert(rows: &mut Map<String, Value>, key: String, value: Value) -> Out<()> {
    if key == "<<" {
        return Err("merge keys are not supported".into());
    }
    if rows.contains_key(&key) {
        return Err(format!("duplicate key {key:?}"));
    }
    rows.insert(key, value);
    Ok(())
}

impl Reader {
    fn fail<X>(&self, why: &str) -> Out<X> {
        let before = &self.src[..self.at.min(self.src.len())];
        let line = 1 + before.iter().filter(|c| **c == '\n').count();
        Err(format!("{why} (line {line}, column {})", self.column() + 1))
    }
    fn peek(&self, ahead: usize) -> Option<char> {
        self.src.get(self.at + ahead).copied()
    }
    fn line_start(&self) -> usize {
        let before = &self.src[..self.at.min(self.src.len())];
        before.iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1)
    }
    fn column(&self) -> usize {
        self.at.min(self.src.len()) - self.line_start()
    }
    /// Nothing but spaces stands before this place on its line.
    fn fresh(&self) -> bool {
        self.src[self.line_start()..self.at]
            .iter()
            .all(|c| *c == ' ')
    }
    fn marker(&self, text: &str) -> bool {
        self.column() == 0
            && text
                .chars()
                .enumerate()
                .all(|(i, c)| self.peek(i) == Some(c))
            && blank(self.peek(text.len()))
    }
    fn ended(&self) -> bool {
        self.peek(0).is_none() || self.marker("---") || self.marker("...")
    }
    fn indicator(&self, c: char) -> bool {
        self.peek(0) == Some(c) && blank(self.peek(1))
    }

    /// Passes spaces, comments and line ends.
    fn gap(&mut self) -> Out<()> {
        let mut spaced = self.at == 0 || blank(self.src.get(self.at - 1).copied());
        loop {
            match self.peek(0) {
                Some(' ' | '\t' | '\n') => self.at += 1,
                Some('#') if spaced => self.line_end(),
                _ => break,
            }
            spaced = true;
        }
        let lead = &self.src[self.line_start()..self.at];
        if lead.contains(&'\t') && lead.iter().all(|c| blank(Some(*c))) && !self.ended() {
            return self.fail("tabs cannot indent");
        }
        Ok(())
    }

    fn line_end(&mut self) {
        while self.peek(0).is_some_and(|c| c != '\n') {
            self.at += 1;
        }
    }

    fn next_line(&mut self) {
        self.line_end();
        self.at = (self.at + 1).min(self.src.len());
    }

    /// The value after a dash or a key at column `parent`; only a dash may be followed by another collection on its line.
    fn value_after(&mut self, parent: isize, compact: bool) -> Out<Value> {
        self.gap()?;
        if self.ended() {
            return Ok(Value::Null);
        }
        let column = self.column() as isize;
        if self.fresh() {
            if column <= parent && !(column == parent && !compact && self.indicator('-')) {
                return Ok(Value::Null);
            }
        } else if !compact {
            let value = self.scalar(parent)?;
            return self.closed(value);
        }
        if self.depth >= MAX_DEPTH {
            return self.fail("nested too deeply");
        }
        self.depth += 1;
        let value = if self.indicator('-') {
            self.sequence(column)?
        } else if let Some(key) = self.key()? {
            self.mapping(column, key)?
        } else {
            let value = self.scalar(parent)?;
            self.closed(value)?
        };
        self.depth -= 1;
        Ok(value)
    }

    /// Nothing may follow a value on its line.
    fn closed(&mut self, value: Value) -> Out<Value> {
        self.gap()?;
        if self.peek(0).is_some() && !self.fresh() {
            return self.fail("unexpected text after a value");
        }
        Ok(value)
    }

    fn sequence(&mut self, column: isize) -> Out<Value> {
        let mut rows = Vec::new();
        loop {
            self.at += 1;
            rows.push(self.value_after(column, true)?);
            let next = self.column() as isize;
            if self.ended() || next < column || (next == column && !self.indicator('-')) {
                return Ok(Value::Array(rows));
            }
            if next > column {
                return self.fail("wrong indentation");
            }
        }
    }

    fn mapping(&mut self, column: isize, first: String) -> Out<Value> {
        let mut rows = Map::new();
        let mut key = first;
        loop {
            let value = self.value_after(column, false)?;
            insert(&mut rows, key, value)?;
            let next = self.column() as isize;
            if self.ended() || next < column {
                return Ok(Value::Object(rows));
            }
            key = match self.key()? {
                Some(key) if next == column => key,
                _ => return self.fail("expected a key at this indentation"),
            };
        }
    }

    /// A key and its colon, or None (and nothing passed) when this line starts with something else.
    fn key(&mut self) -> Out<Option<String>> {
        let start = self.at;
        if self.indicator('?') {
            return self.fail("explicit keys are not supported");
        }
        let text = match self.peek(0) {
            Some(mark @ ('"' | '\'')) => self.quoted(mark)?,
            Some(c) if self.plain_start(c, false) => {
                while !(self.peek(0) == Some(':') && blank(self.peek(1))) {
                    let comment = blank(self.peek(0)) && self.peek(1) == Some('#');
                    if comment || matches!(self.peek(0), None | Some('\n')) {
                        self.at = start;
                        return Ok(None);
                    }
                    self.at += 1;
                }
                let text: String = self.src[start..self.at].iter().collect();
                py::str(&resolve(text.trim_end()))
            }
            _ => return Ok(None),
        };
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.at += 1;
        }
        if !self.indicator(':') || self.src[start..self.at].contains(&'\n') {
            self.at = start;
            return Ok(None);
        }
        self.at += 1;
        Ok(Some(text))
    }

    fn plain_start(&self, c: char, flow: bool) -> bool {
        match c {
            '-' | '?' | ':' => {
                !blank(self.peek(1)) && !(flow && self.peek(1).is_some_and(|c| ",[]{}".contains(c)))
            }
            _ => !",[]{}#&*!|>'\"%@`".contains(c),
        }
    }

    fn scalar(&mut self, parent: isize) -> Out<Value> {
        match self.peek(0) {
            Some('[' | '{') => self.flow(),
            Some(mark @ ('"' | '\'')) => self.quoted(mark).map(Value::String),
            Some('|' | '>') => self.block_text(parent).map(Value::String),
            Some('&' | '*' | '!') => self.fail("anchors and tags are not supported"),
            Some(c) if self.plain_start(c, false) => self.plain(parent),
            _ => self.fail("no value can start here"),
        }
    }

    /// An unquoted value, over as many deeper lines as it runs.
    fn plain(&mut self, parent: isize) -> Out<Value> {
        let mut out = String::new();
        loop {
            let start = self.at;
            let mut comment = false;
            while let Some(c) = self.peek(0).filter(|c| *c != '\n') {
                if c == ':' && blank(self.peek(1)) {
                    return self.fail("a mapping cannot start here");
                }
                comment = blank(Some(c)) && self.peek(1) == Some('#');
                if comment {
                    break;
                }
                self.at += 1;
            }
            let line: String = self.src[start..self.at].iter().collect();
            out.push_str(line.trim_end());
            let end = self.at;
            let mut lines = 0;
            while let Some(c @ (' ' | '\t' | '\n')) = self.peek(0) {
                lines += usize::from(c == '\n');
                self.at += 1;
            }
            if comment
                || lines == 0
                || self.ended()
                || self.peek(0) == Some('#')
                || self.column() as isize <= parent
            {
                self.at = end;
                return Ok(resolve(&out));
            }
            out.push_str(&fold(lines));
        }
    }

    fn quoted(&mut self, mark: char) -> Out<String> {
        let mut out = String::new();
        // What an escape wrote is not trimmed at a line end.
        let mut kept = 0;
        self.at += 1;
        loop {
            let Some(c) = self.peek(0) else {
                return self.fail("a quoted value is not closed");
            };
            self.at += 1;
            match c {
                '\'' if mark == c && self.peek(0) == Some(c) => {
                    self.at += 1;
                    out.push(c);
                }
                _ if c == mark => return Ok(out),
                '\n' => {
                    let mut lines = 1;
                    while let Some(c @ (' ' | '\t' | '\n')) = self.peek(0) {
                        lines += usize::from(c == '\n');
                        self.at += 1;
                    }
                    let end = out[kept..].trim_end_matches([' ', '\t']).len();
                    out.truncate(kept + end);
                    out.push_str(&fold(lines));
                    kept = out.len();
                }
                '\\' if mark == '"' => {
                    self.escape(&mut out)?;
                    kept = out.len();
                }
                c => out.push(c),
            }
        }
    }

    fn escape(&mut self, out: &mut String) -> Out<()> {
        let c = self.peek(0);
        self.at += 1;
        let digits = match c {
            Some('\n') => {
                while matches!(self.peek(0), Some(' ' | '\t')) {
                    self.at += 1;
                }
                return Ok(());
            }
            Some('x') => 2,
            Some('u') => 4,
            Some('U') => 8,
            _ => 0,
        };
        let made = match c {
            _ if digits > 0 => {
                let text: String = self.src.iter().skip(self.at).take(digits).collect();
                self.at += digits;
                let clean = text.len() == digits && text.chars().all(|c| c.is_ascii_hexdigit());
                clean
                    .then(|| u32::from_str_radix(&text, 16).ok())
                    .flatten()
                    .and_then(char::from_u32)
            }
            Some(c @ (' ' | '"' | '/' | '\\' | '\t')) => Some(c),
            Some('0') => Some('\0'),
            Some('a') => Some('\x07'),
            Some('b') => Some('\x08'),
            Some('t') => Some('\t'),
            Some('n') => Some('\n'),
            Some('v') => Some('\x0b'),
            Some('f') => Some('\x0c'),
            Some('r') => Some('\r'),
            Some('e') => Some('\x1b'),
            Some('N') => Some('\u{85}'),
            Some('_') => Some('\u{a0}'),
            Some('L') => Some('\u{2028}'),
            Some('P') => Some('\u{2029}'),
            _ => None,
        };
        match made {
            Some(c) => out.push(c),
            None => return self.fail("unknown escape"),
        }
        Ok(())
    }

    /// A `|` or `>` text and its lines.
    fn block_text(&mut self, parent: isize) -> Out<String> {
        let folded = self.peek(0) == Some('>');
        let (mut chomp, mut given) = (None, None);
        self.at += 1;
        while let Some(c) = self.peek(0) {
            match c {
                '+' | '-' if chomp.is_none() => chomp = Some(c),
                '1'..='9' if given.is_none() => given = c.to_digit(10),
                _ => break,
            }
            self.at += 1;
        }
        if !blank(self.peek(0)) {
            return self.fail("unknown block text header");
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.at += 1;
        }
        if !matches!(self.peek(0), None | Some('\n' | '#')) {
            return self.fail("unknown block text header");
        }
        self.next_line();
        let least = (parent + 1).max(1) as usize;
        let mut indent = given.map(|n| least + n as usize - 1);
        let mut out = String::new();
        let mut blanks = 0;
        // Whether the last line with text was indented further than the block.
        let mut last = None;
        while self.peek(0).is_some() {
            let start = self.at;
            self.line_end();
            let line: String = self.src[start..self.at].iter().collect();
            let spaces = line.len() - line.trim_start_matches(' ').len();
            let empty = spaces == line.len();
            if !empty && spaces < indent.unwrap_or(least) {
                self.at = start;
                break;
            }
            let ended = self.peek(0).is_none();
            self.next_line();
            if empty && line.len() <= indent.unwrap_or(line.len()) {
                blanks += usize::from(!ended);
                continue;
            }
            let text = &line[*indent.get_or_insert(spaces)..];
            let deeper = text.starts_with([' ', '\t']);
            out.push_str(&match last {
                None => "\n".repeat(blanks),
                Some(false) if folded && !deeper => fold(blanks + 1),
                Some(_) => "\n".repeat(blanks + 1),
            });
            out.push_str(text);
            last = Some(deeper);
            blanks = 0;
            if ended {
                return Ok(out);
            }
        }
        let lines = usize::from(last.is_some());
        out.push_str(&"\n".repeat(match chomp {
            Some('-') => 0,
            Some(_) => lines + blanks,
            None => lines,
        }));
        Ok(out)
    }

    fn flow(&mut self) -> Out<Value> {
        if self.depth >= MAX_DEPTH {
            return self.fail("nested too deeply");
        }
        self.depth += 1;
        let list = self.peek(0) == Some('[');
        let close = if list { ']' } else { '}' };
        let (mut items, mut rows) = (Vec::new(), Map::new());
        self.at += 1;
        loop {
            self.gap()?;
            if self.peek(0) == Some(close) {
                self.at += 1;
                self.depth -= 1;
                return Ok(if list {
                    Value::Array(items)
                } else {
                    Value::Object(rows)
                });
            }
            let first = self.flow_item()?;
            self.gap()?;
            let mut value = None;
            if self.peek(0) == Some(':') {
                self.at += 1;
                self.gap()?;
                value = Some(match self.peek(0) {
                    Some(',' | ']' | '}') => Value::Null,
                    _ => self.flow_item()?,
                });
                self.gap()?;
            }
            if !list {
                insert(&mut rows, py::str(&first), value.unwrap_or(Value::Null))?;
            } else if let Some(value) = value {
                items.push(Value::Object(Map::from_iter([(py::str(&first), value)])));
            } else {
                items.push(first);
            }
            if self.peek(0) == Some(',') {
                self.at += 1;
            } else if self.peek(0) != Some(close) {
                return self.fail("expected ',' or the closing bracket");
            }
        }
    }

    fn flow_item(&mut self) -> Out<Value> {
        let start = self.at;
        match self.peek(0) {
            Some(c) if self.plain_start(c, true) => {}
            Some('|' | '>') | None => return self.fail("no value can start here"),
            _ => return self.scalar(-1),
        }
        while let Some(c) = self.peek(0) {
            let next = self.peek(1);
            if ",[]{}".contains(c)
                || (c == ':' && blank(next))
                || (blank(Some(c)) && next == Some('#'))
            {
                break;
            }
            self.at += 1;
        }
        let text: String = self.src[start..self.at].iter().collect();
        let lines: Vec<&str> = text.split('\n').map(str::trim).collect();
        Ok(resolve(lines.join(" ").trim()))
    }
}

/// What `lines` line ends inside a folded value stand for.
fn fold(lines: usize) -> String {
    match lines {
        1 => " ".into(),
        more => "\n".repeat(more - 1),
    }
}

/// An unquoted scalar's value.
fn resolve(text: &str) -> Value {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Value::Null,
        "true" | "True" | "TRUE" => return Value::Bool(true),
        "false" | "False" | "FALSE" => return Value::Bool(false),
        _ => {}
    }
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let clean = digits.replace('_', "");
    let sign = if text.starts_with('-') { "-" } else { "" };
    let radix = match digits.get(..2) {
        Some("0x") => 16,
        Some("0o") => 8,
        Some("0b") => 2,
        _ => 10,
    };
    let number = if radix != 10 {
        i64::from_str_radix(&format!("{sign}{}", &clean[2..]), radix)
            .ok()
            .filter(|_| !clean[2..].starts_with(['+', '-']))
            .map(Value::from)
    } else if digits.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && clean.contains(|c: char| c.is_ascii_digit())
        && clean
            .chars()
            .all(|c| c.is_ascii_digit() || "+-.eE".contains(c))
    {
        let whole = format!("{sign}{clean}");
        whole
            .parse::<i64>()
            .map(Value::from)
            .ok()
            .or_else(|| whole.parse::<f64>().map(Value::from).ok())
            .filter(|value| !value.is_null())
    } else {
        None
    };
    number.unwrap_or_else(|| Value::String(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn documents_read_as_the_python_loader_reads_them() {
        for (text, want) in [
            (
                "a: yes\nb: True\nd: ~\nf:\ng: 'x' # c\nh: \"\\x41\\t\"",
                json!({"a": "yes", "b": true, "d": null, "f": null, "g": "x", "h": "A\t"}),
            ),
            (
                "a: 012\nb: 0o12\nc: -0x1F\nd: 1__0\ne: 1e3\nf: 0o9\ng: 12:30\nh: -.5\ni: 1-2",
                json!({"a": 12, "b": 10, "c": -31, "d": 10, "e": 1000.0, "f": "0o9", "g": "12:30", "h": -0.5, "i": "1-2"}),
            ),
            (
                "- a\n- - b\n  - c\n- d: 1\n  e: 2\n-\n  f: 3\n-\n- g",
                json!(["a", ["b", "c"], {"d": 1, "e": 2}, {"f": 3}, null, "g"]),
            ),
            (
                "a:\n- 1\n- 2\nb: [1,\n  'x', # c\n {c: d, e}, f: g]",
                json!({"a": [1, 2], "b": [1, "x", {"c": "d", "e": null}, {"f": "g"}]}),
            ),
            (
                "a: |\n  x\n   y\n\nb: >-\n  p\n  q\n\n  r\nc: |+\n  z\n\nd: b\n\n  c",
                json!({"a": "x\n y\n", "b": "p q\nr", "c": "z\n\n", "d": "b\nc"}),
            ),
            ("---\na: http://x/y\n...\n", json!({"a": "http://x/y"})),
            ("# c\n", json!(null)),
            ("[a:, http://b:]", json!(["a:", "http://b:"])),
        ] {
            assert_eq!(load(text), Ok(want), "{text}");
        }
        let deep = "[".repeat(5000);
        for text in [
            "a: b: c",
            "a: 1\na: 2",
            "a: 1\n---\nb: 2",
            "a:\n\t- 1",
            "a: \"x\" y",
            "- a\nb: 1",
            "a:\n    b: 1\n  c: 2",
            "a: [1",
            "a: [,]",
            "a: \"\\q\"",
            "a: 'x",
            "a: - b",
            "a: @x",
            "a: 'x\u{1b}y'",
            "a: &x 1",
            "a: !!str 1",
            "<<: {a: 1}",
            &deep,
        ] {
            assert!(load(text).is_err(), "{text}");
        }
    }
}
