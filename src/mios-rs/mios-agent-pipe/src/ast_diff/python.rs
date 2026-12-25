// AI-hint: The syntax tree of Python source with the node kinds, order and named values of Python's own ast module, so two versions can be compared.
// AI-related: src/mios-rs/mios-agent-pipe/src/ast_diff.rs, usr/lib/mios/agent-pipe/mios_ast_diff.py
use std::{cell::Cell, sync::LazyLock};

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use super::{Row, MAX_DEPTH, TOO_DEEP};
use mios_runtime::support::float_repr;

pub enum Fault {
    /// Not valid Python: why, and on which line.
    Syntax(String, usize),
    /// Valid, but beyond a limit.
    Refused(&'static str),
}
type Out<T> = Result<T, Fault>;

pub struct Node {
    kind: &'static str,
    value: Option<String>,
    kids: Vec<Node>,
    height: usize,
}

impl Node {
    pub fn list(&self, depth: usize, rows: &mut Vec<Row>) {
        let value = self.value.as_deref().unwrap_or("None");
        rows.push((depth, format!("{}:{value}", self.kind)));
        for kid in &self.kids {
            kid.list(depth + 1, rows);
        }
    }
}

fn valued(kind: &'static str, value: Option<String>, kids: Vec<Node>) -> Out<Node> {
    let height = 1 + kids.iter().map(|kid| kid.height).max().unwrap_or(0);
    if height > MAX_DEPTH {
        return Err(Fault::Refused(TOO_DEEP));
    }
    Ok(Node {
        kind,
        value,
        kids,
        height,
    })
}

fn node(kind: &'static str, kids: Vec<Node>) -> Out<Node> {
    valued(kind, None, kids)
}

fn leaf(kind: &'static str) -> Node {
    Node {
        kind,
        value: None,
        kids: Vec::new(),
        height: 1,
    }
}

/// A node that ends in its context: Load until `set_context` says otherwise.
fn placed(kind: &'static str, value: Option<String>, mut kids: Vec<Node>) -> Out<Node> {
    kids.push(leaf("Load"));
    valued(kind, value, kids)
}

fn constant(value: String) -> Out<Node> {
    valued("Constant", Some(value), Vec::new())
}

// ---- tokens ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum T {
    Name(String),
    Number(String),
    Text {
        bytes: bool,
        text: String,
    },
    FormatStart {
        template: bool,
    },
    FormatText(String),
    FormatEnd,
    Op(&'static str),
    Newline,
    Indent,
    Dedent,
    End,
    /// A literal that cannot be read, and why; found only where the grammar gets to it.
    Bad(String),
    /// Where the text stops being tokens.
    Broken,
}

#[derive(Clone)]
struct Token {
    what: T,
    at: usize,
    end: usize,
}

/// Longest first, so the first that fits is the token.
const OPERATORS: [&str; 47] = [
    "**=", "//=", ">>=", "<<=", "...", "**", "//", ">>", "<<", "<=", ">=", "==", "!=", "->", "+=",
    "-=", "*=", "/=", "%=", "&=", "|=", "^=", "@=", ":=", "+", "-", "*", "/", "%", "@", "&", "|",
    "^", "~", "<", ">", "(", ")", "[", "]", "{", "}", ",", ":", ".", ";", "=",
];
const MAX_BRACKETS: usize = 200;
const MAX_LITERALS: usize = 149;
const MAX_INDENTS: usize = 100;
const MAX_SPECS: usize = 3;
/// Python neither reads nor prints an integer with more digits.
const MAX_DIGITS: usize = 4300;

static NAME_START: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\p{XID_Start}").ok());
static NAME_REST: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\p{XID_Continue}").ok());

fn is_in(set: &Option<Regex>, c: char) -> bool {
    set.as_ref()
        .is_some_and(|set| set.is_match(c.encode_utf8(&mut [0; 4])))
}
fn starts_name(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || (!c.is_ascii() && is_in(&NAME_START, c))
}
fn in_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || (!c.is_ascii() && is_in(&NAME_REST, c))
}

/// The quotes a literal is closed by, and how its text is read.
#[derive(Clone, Copy)]
struct Quote {
    mark: char,
    triple: bool,
    raw: bool,
    bytes: bool,
}

struct Lexer {
    src: Vec<char>,
    at: usize,
    tokens: Vec<Token>,
    /// The open brackets and where they stand.
    brackets: Vec<(char, usize)>,
    comments: Vec<(usize, usize)>,
    specs: usize,
    /// Where the formatted literal being read began.
    literal: usize,
    /// The quotes of that literal, one or three.
    around: Option<(char, bool)>,
    /// How many formatted literals are open.
    literals: usize,
    /// The brackets that open its fields.
    fields: Vec<usize>,
    /// A number was read that Python cannot print.
    endless: bool,
}

impl Lexer {
    fn fail<X>(&self, why: &str) -> Out<X> {
        Err(syntax(&self.src, self.at, why))
    }
    fn peek(&self, ahead: usize) -> Option<char> {
        self.src.get(self.at + ahead).copied()
    }
    fn sees(&self, text: &str) -> bool {
        text.chars()
            .enumerate()
            .all(|(i, c)| self.peek(i) == Some(c))
    }
    fn push(&mut self, what: T, at: usize) {
        self.tokens.push(Token {
            what,
            at,
            end: self.at,
        });
    }

    fn run(&mut self) -> Out<()> {
        let mut indents = vec![(0, 0)];
        let mut fresh = true;
        loop {
            if fresh {
                fresh = false;
                if self.indentation(&mut indents)? {
                    continue;
                }
            }
            self.space()?;
            match self.peek(0) {
                None => break,
                Some('\n') => {
                    let at = self.at;
                    self.at += 1;
                    self.push(T::Newline, at);
                    fresh = true;
                }
                Some(_) => self.token()?,
            }
        }
        if !self.brackets.is_empty() {
            return Ok(());
        }
        if self.tokens.last().is_some_and(|t| t.what != T::Newline) {
            self.push(T::Newline, self.at);
        }
        for _ in 1..indents.len() {
            self.push(T::Dedent, self.at);
        }
        self.push(T::End, self.at);
        Ok(())
    }

    /// Passes blank lines and turns the next line's indentation into tokens; true at the end of the source.
    /// Tabs are measured at eight columns and at one, and both must agree on what is deeper.
    fn indentation(&mut self, indents: &mut Vec<(usize, usize)>) -> Out<bool> {
        // What stood before the first joining backslash, unless that was nothing, is the indentation.
        let (mut wide, mut narrow, mut joined) = (0, 0, 0);
        loop {
            match self.peek(0) {
                Some(' ') => (wide, narrow) = (wide + 1, narrow + 1),
                Some('\t') => (wide, narrow) = ((wide / 8 + 1) * 8, narrow + 1),
                Some('\x0c') => (wide, narrow) = (0, 0),
                Some('\\') if self.peek(1) == Some('\n') && self.peek(2).is_some() => {
                    if joined == 0 {
                        joined = wide;
                    }
                    self.at += 1;
                }
                Some('\\') => return self.continuation(),
                Some('#') => {
                    self.comment();
                    continue;
                }
                Some('\n') => (wide, narrow, joined) = (0, 0, 0),
                None => return Ok(true),
                Some(_) => break,
            }
            self.at += 1;
        }
        if joined > 0 {
            (wide, narrow) = (joined, joined);
        }
        let uneven = "inconsistent use of tabs and spaces in indentation";
        let top = |indents: &[(usize, usize)]| indents.last().copied().unwrap_or((0, 0));
        if wide > top(indents).0 {
            if narrow <= top(indents).1 {
                return self.fail(uneven);
            }
            if indents.len() >= MAX_INDENTS {
                return self.fail("too many levels of indentation");
            }
            indents.push((wide, narrow));
            self.push(T::Indent, self.at);
            return Ok(false);
        }
        let deeper = indents.iter().filter(|(outer, _)| *outer > wide).count();
        if !indents.iter().any(|(outer, _)| *outer == wide) {
            return self.fail("unindent does not match any outer indentation level");
        }
        for _ in 0..deeper {
            indents.pop();
            self.push(T::Dedent, self.at);
        }
        if narrow != top(indents).1 {
            return self.fail(uneven);
        }
        Ok(false)
    }

    /// A backslash that joins no line to the next.
    fn continuation<X>(&self) -> Out<X> {
        self.fail(match self.peek(1) {
            Some('\n') | None => "unexpected end after a line continuation",
            _ => "unexpected character after a line continuation",
        })
    }

    fn comment(&mut self) {
        let start = self.at;
        while self.peek(0).is_some_and(|c| c != '\n') {
            self.at += 1;
        }
        self.comments.push((start, self.at));
    }

    /// Passes what separates two tokens; inside brackets that includes line ends.
    fn space(&mut self) -> Out<()> {
        while let Some(c) = self.peek(0) {
            match c {
                ' ' | '\t' | '\x0c' => self.at += 1,
                '\n' if !self.brackets.is_empty() => self.at += 1,
                '#' => self.comment(),
                '\\' if self.peek(1) == Some('\n') && self.peek(2).is_some() => self.at += 2,
                '\\' => return self.continuation(),
                _ => break,
            }
        }
        Ok(())
    }

    fn token(&mut self) -> Out<()> {
        let start = self.at;
        let Some(c) = self.peek(0) else {
            return self.fail("unexpected end of the source");
        };
        if starts_name(c) {
            while self.peek(0).is_some_and(in_name) {
                self.at += 1;
            }
            let word: String = self.src[start..self.at].iter().collect();
            if matches!(self.peek(0), Some('"' | '\'')) {
                let mut marks: Vec<char> = word.to_lowercase().chars().collect();
                marks.sort_unstable();
                let marks: String = marks.into_iter().collect();
                if matches!(
                    marks.as_str(),
                    "b" | "f" | "r" | "t" | "u" | "br" | "fr" | "rt"
                ) {
                    return self.string(start, &marks);
                }
            }
            self.push(T::Name(word), start);
            return Ok(());
        }
        if c.is_ascii_digit() || (c == '.' && self.peek(1).is_some_and(|c| c.is_ascii_digit())) {
            return self.number();
        }
        if matches!(c, '"' | '\'') {
            return self.string(start, "");
        }
        // Python cuts these as tokens too, and no rule takes them.
        const STRAY: [&str; 4] = ["$", "?", "`", "!"];
        let Some(op) = OPERATORS.into_iter().chain(STRAY).find(|op| self.sees(op)) else {
            return self.fail(&format!("invalid character {c:?}"));
        };
        match op {
            "(" | "[" | "{" => {
                if self.brackets.len() >= MAX_BRACKETS {
                    return self.fail("too many nested parentheses");
                }
                self.brackets.push((c, start));
            }
            ")" | "]" | "}" => {
                let Some((opened, at)) = self.brackets.pop() else {
                    return self.fail(&format!("unmatched '{c}'"));
                };
                if !matches!((opened, c), ('(', ')') | ('[', ']') | ('{', '}')) {
                    if self.fields.contains(&at) {
                        return self.fail(&format!("unmatched '{c}' in a formatted literal"));
                    }
                    let (opening, line) = (line_of(&self.src, at), line_of(&self.src, start));
                    let place = if opening == line {
                        String::new()
                    } else {
                        format!(" on line {opening}")
                    };
                    return self.fail(&format!("'{c}' does not match '{opened}'{place}"));
                }
            }
            _ => {}
        }
        self.at += op.len();
        self.push(T::Op(op), start);
        Ok(())
    }

    /// Passes digits of `radix`, each optionally after one underscore; false when there is none.
    fn digits(&mut self, radix: u32) -> bool {
        let start = self.at;
        loop {
            let mark = usize::from(self.peek(0) == Some('_'));
            if !self.peek(mark).is_some_and(|c| c.is_digit(radix)) {
                return self.at > start;
            }
            self.at += mark + 1;
        }
    }

    fn number(&mut self) -> Out<()> {
        let start = self.at;
        let radix = match (self.peek(0), self.peek(1)) {
            (Some('0'), Some('x' | 'X')) => 16,
            (Some('0'), Some('o' | 'O')) => 8,
            (Some('0'), Some('b' | 'B')) => 2,
            _ => 10,
        };
        let mut whole = true;
        let mut imaginary = false;
        if radix != 10 {
            self.at += 2;
            let found = self.digits(radix);
            let next = self.peek(usize::from(self.peek(0) == Some('_')));
            if let Some(digit) = next.filter(|c| radix < 10 && c.is_ascii_digit()) {
                return self.fail(&format!("invalid digit '{digit}' in radix {radix}"));
            }
            if !found {
                return self.fail(&format!("invalid number of radix {radix}"));
            }
        } else {
            self.digits(10);
            if self.peek(0) == Some('.') {
                whole = false;
                self.at += 1;
                if self.peek(0) != Some('_') {
                    self.digits(10);
                }
            }
            let sign = usize::from(matches!(self.peek(1), Some('+' | '-')));
            if matches!(self.peek(0), Some('e' | 'E'))
                && self.peek(1 + sign).is_some_and(|c| c.is_ascii_digit())
            {
                whole = false;
                self.at += 1 + sign;
                self.digits(10);
            }
            if matches!(self.peek(0), Some('j' | 'J')) {
                imaginary = true;
                self.at += 1;
            }
        }
        let text: String = self.src[start..self.at]
            .iter()
            .filter(|c| **c != '_')
            .collect();
        let digits = text.trim_start_matches('0');
        if whole && !imaginary && radix == 10 && !digits.is_empty() && digits.len() < text.len() {
            return self.fail("leading zeros in a decimal number");
        }
        if self.peek(0).is_some_and(|c| c.is_ascii() && in_name(c))
            && !["if", "in", "is"].iter().any(|word| self.sees(word))
            && !["and", "else", "for", "or", "not"]
                .iter()
                .any(|word| self.sees(word) && !self.peek(word.len()).is_some_and(in_name))
        {
            let kind = if imaginary { 0 } else { radix };
            return self.fail(&format!("invalid number of radix {kind}"));
        }
        let value = if imaginary || !whole {
            let number: f64 = text.trim_end_matches(['j', 'J']).parse().unwrap_or(0.0);
            format!("{}{}", float_repr(number), if imaginary { "j" } else { "" })
        } else if radix == 10 {
            if digits.len() > MAX_DIGITS {
                let why = format!("the number has too many digits: {}", digits.len());
                self.push(T::Bad(why), start);
                return Ok(());
            }
            if digits.is_empty() { "0" } else { digits }.to_owned()
        } else {
            decimal(&text[2..], radix).unwrap_or_else(|| {
                self.endless = true;
                "0".into()
            })
        };
        self.push(T::Number(value), start);
        Ok(())
    }

    fn string(&mut self, start: usize, marks: &str) -> Out<()> {
        let mark = self.peek(0).unwrap_or('"');
        let triple = self.peek(1) == Some(mark) && self.peek(2) == Some(mark);
        let quote = Quote {
            mark,
            triple,
            raw: marks.contains('r'),
            bytes: marks.contains('b'),
        };
        self.at += if triple { 3 } else { 1 };
        if marks.contains(['f', 't']) {
            let template = marks.contains('t');
            if self.literals >= MAX_LITERALS {
                return self.fail("too many formatted literals in each other");
            }
            self.literals += 1;
            self.push(T::FormatStart { template }, start);
            let outer = (std::mem::take(&mut self.specs), self.literal, self.around);
            (self.literal, self.around) = (start, Some((mark, triple)));
            self.format_text(quote, false)?;
            (self.specs, self.literal, self.around) = outer;
            self.literals -= 1;
            if self.peek(0).is_none() {
                // A field is still open.
                return Ok(());
            }
            let at = self.at;
            self.at += if triple { 3 } else { 1 };
            self.push(T::FormatEnd, at);
            return Ok(());
        }
        let body = self.at;
        let mut escaped = false;
        while !self.closes(quote) {
            match self.peek(0) {
                None => return self.unterminated(start, triple, escaped, ""),
                Some('\n') if !triple => return self.unterminated(start, triple, escaped, ""),
                Some('\\') => {
                    escaped |= self.peek(1) == Some(mark);
                    self.at += 2;
                }
                Some(_) => self.at += 1,
            }
        }
        let read = decode(&self.src[body..self.at], quote);
        self.at += if triple { 3 } else { 1 };
        let bytes = quote.bytes;
        self.push(
            read.map_or_else(T::Bad, |text| T::Text { bytes, text }),
            start,
        );
        Ok(())
    }

    fn unterminated<X>(&self, start: usize, triple: bool, escaped: bool, what: &str) -> Out<X> {
        let mark = self.src[start..].iter().find(|c| matches!(c, '"' | '\''));
        // Inside a field the quote was rather meant to end the literal around it.
        if what.is_empty() && self.around.is_some() && self.around == mark.map(|m| (*m, triple)) {
            return Err(syntax(&self.src, start, "expecting '}'"));
        }
        let end = line_of(&self.src, self.at);
        let kind = if triple { "triple-quoted " } else { "" };
        let hint = if escaped && !triple {
            "; its end quote is escaped"
        } else {
            ""
        };
        let why = format!("unterminated {what}{kind}string literal up to line {end}{hint}");
        Err(syntax(&self.src, start, &why))
    }

    fn closes(&self, quote: Quote) -> bool {
        (0..if quote.triple { 3 } else { 1 }).all(|i| self.peek(i) == Some(quote.mark))
    }

    /// The text and fields of a formatted literal up to its closing quote, or of a format
    /// specification up to its closing brace; neither end is passed. True when the closing quote cut off a field.
    fn format_text(&mut self, quote: Quote, spec: bool) -> Out<bool> {
        let mut held: Vec<char> = Vec::new();
        loop {
            let start = self.at;
            let closed = self.closes(quote);
            let c = self.peek(0);
            match c {
                None | Some('\n') if spec && !quote.triple => {
                    return self.fail("a line end in a format specification")
                }
                None => return self.unterminated(self.literal, quote.triple, false, "formatted "),
                Some('}') if !spec && self.peek(1) == Some('}') => {
                    held.push('}');
                    self.at += 2;
                }
                Some('}') if !spec => return self.fail("single '}' is not allowed"),
                Some('{') if !spec && self.peek(1) == Some('{') => {
                    held.push('{');
                    self.at += 2;
                }
                Some('\n') if !quote.triple => {
                    return self.unterminated(self.literal, false, false, "formatted ");
                }
                Some('\\') if !quote.raw && matches!(self.peek(1), Some('{' | '}')) => {
                    held.extend(['\\', '\\']);
                    self.at += 1;
                }
                Some('\\') if !quote.raw && self.peek(1) == Some('N') => {
                    while self.peek(0).is_some_and(|c| c != '}' && c != quote.mark) {
                        held.push(self.src[self.at]);
                        self.at += 1;
                    }
                    if self.peek(0) != Some('}') {
                        return self.fail("malformed character name");
                    }
                    held.push('}');
                    self.at += 1;
                }
                Some('\\') if !matches!(self.peek(1), Some('{' | '}')) => {
                    held.push('\\');
                    held.extend(self.peek(1));
                    self.at += 2;
                }
                Some(c) if !closed && !matches!(c, '{' | '}') => {
                    held.push(c);
                    self.at += 1;
                }
                // A field, or the end.
                Some(c) => {
                    if !held.is_empty() {
                        let read = decode(&held, quote);
                        held.clear();
                        self.push(read.map_or_else(T::Bad, T::FormatText), start);
                    }
                    if c != '{' || closed {
                        return Ok(spec && closed);
                    }
                    if self.field(quote)? {
                        return Ok(true);
                    }
                }
            }
        }
    }

    fn field(&mut self, quote: Quote) -> Out<bool> {
        if self.specs >= MAX_SPECS {
            return self.fail("expressions nested too deeply");
        }
        self.fields.push(self.at);
        self.token()?;
        let base = self.brackets.len();
        loop {
            self.space()?;
            let at = self.at;
            match self.peek(0) {
                None => return Ok(true),
                Some('}') if self.brackets.len() == base => {
                    self.token()?;
                    return Ok(false);
                }
                Some(':') if self.brackets.len() == base => {
                    self.at += 1;
                    self.push(T::Op(":"), at);
                    self.specs += 1;
                    if self.format_text(quote, true)? {
                        return Ok(true);
                    }
                    self.specs -= 1;
                }
                Some('!') if self.brackets.len() == base && self.peek(1) != Some('=') => {
                    self.at += 1;
                    self.push(T::Op("!"), at);
                }
                Some(_) => self.token()?,
            }
        }
    }
}

/// The text a literal stands for, written so that two literals are equal exactly when their values are.
fn decode(body: &[char], quote: Quote) -> Result<String, String> {
    let mut out = String::new();
    if quote.bytes && !body.iter().all(char::is_ascii) {
        return Err("bytes can only contain ASCII literal characters".into());
    }
    // Where Python says a wrong escape stands: it reads a character beyond ASCII as an escape of ten.
    let place = |end: usize| -> usize {
        body[..end]
            .iter()
            .map(|c| if c.is_ascii() { 1 } else { 10 })
            .sum()
    };
    let mut at = 0;
    while let Some(&c) = body.get(at) {
        let from = at;
        at += 1;
        if c != '\\' || quote.raw {
            plain(&mut out, c);
            continue;
        }
        let Some(&mark) = body.get(at) else {
            return Err("unterminated string literal".into());
        };
        at += 1;
        let wrong =
            |end: usize, why: &str| Err(format!("{why} at {} to {}", place(from), place(end)));
        let hex = |at: usize, n: usize| {
            let digits: String = body.get(at..at + n)?.iter().collect();
            let clean = digits.chars().all(|c| c.is_ascii_hexdigit());
            clean.then(|| u32::from_str_radix(&digits, 16).ok())?
        };
        let code = match mark {
            '\n' => continue,
            '\\' | '\'' | '"' => mark as u32,
            'a' => 7,
            'b' => 8,
            't' => 9,
            'n' => 10,
            'v' => 11,
            'f' => 12,
            'r' => 13,
            '0'..='7' => {
                let more = body[at..].iter().take(2);
                let more = more.take_while(|c| c.is_digit(8)).count();
                let code = body[at - 1..at + more]
                    .iter()
                    .fold(0, |sum, c| sum * 8 + c.to_digit(8).unwrap_or(0));
                at += more;
                if quote.bytes {
                    code & 0xff
                } else {
                    code
                }
            }
            'x' | 'u' | 'U' if mark == 'x' || !quote.bytes => {
                let n = match mark {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let Some(code) = hex(at, n).filter(|code| *code <= 0x10_ffff) else {
                    let digits = body[at..]
                        .iter()
                        .take(n)
                        .take_while(|c| c.is_ascii_hexdigit());
                    let digits = digits.count();
                    if quote.bytes {
                        return wrong(from, "malformed byte escape");
                    }
                    let why = if digits == n {
                        "no such character"
                    } else {
                        "truncated escape"
                    };
                    return wrong(at + digits, &format!("{why} \\{mark}"));
                };
                at += n;
                code
            }
            'N' if !quote.bytes => {
                let end = body[at..].iter().position(|c| *c == '}');
                let (Some('{'), Some(end)) = (body.get(at), end.filter(|end| *end > 1)) else {
                    let named = body.get(at) == Some(&'{');
                    let end = if named {
                        at + end.unwrap_or(body.len() - at)
                    } else {
                        at
                    };
                    return wrong(end, "malformed character name");
                };
                let name: String = body[at + 1..at + end].iter().collect();
                out.push_str(&format!("\\N{{{}}}", name.to_uppercase()));
                at += end + 1;
                continue;
            }
            _ => {
                plain(&mut out, '\\');
                plain(&mut out, mark);
                continue;
            }
        };
        match char::from_u32(code) {
            Some(c) => plain(&mut out, c),
            None => out.push_str(&format!("\\u{code:x}")),
        }
    }
    Ok(out)
}

fn plain(out: &mut String, c: char) {
    if matches!(c, '\\' | '\'') {
        out.push('\\');
    }
    out.push(c);
}

fn line_of(src: &[char], at: usize) -> usize {
    // The end belongs to the last line, also when that ends in a line break.
    let before = &src[..at.min(src.len().saturating_sub(1))];
    1 + before.iter().filter(|c| **c == '\n').count()
}

fn syntax(src: &[char], at: usize, why: &str) -> Fault {
    Fault::Syntax(why.to_owned(), line_of(src, at))
}

/// Digits of a power-of-two radix as decimal text; None when Python would not print that many.
fn decimal(digits: &str, radix: u32) -> Option<String> {
    const LIMB: u64 = 1_000_000_000;
    let digits = digits.trim_start_matches('0');
    if digits.len() > MAX_DIGITS * 4 {
        return None;
    }
    let mut limbs: Vec<u64> = vec![0];
    for digit in digits.chars().filter_map(|c| c.to_digit(radix)) {
        let mut carry = u64::from(digit);
        for limb in &mut limbs {
            carry += *limb * u64::from(radix);
            *limb = carry % LIMB;
            carry /= LIMB;
        }
        if carry > 0 {
            limbs.push(carry);
        }
    }
    let mut text = limbs.pop().unwrap_or(0).to_string();
    for limb in limbs.iter().rev() {
        text.push_str(&format!("{limb:09}"));
    }
    if text.len() > MAX_DIGITS {
        return None;
    }
    Some(text)
}

// ---- grammar --------------------------------------------------------------------------

const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

pub fn parse(code: &str) -> Out<Node> {
    if code.contains('\0') {
        return Err(Fault::Syntax("null characters".into(), 0));
    }
    let mut lexer = Lexer {
        src: code
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .collect(),
        at: 0,
        tokens: Vec::new(),
        brackets: Vec::new(),
        comments: Vec::new(),
        specs: 0,
        literal: 0,
        around: None,
        literals: 0,
        fields: Vec::new(),
        endless: false,
    };
    let broken = match lexer.run() {
        Err(Fault::Syntax(why, line)) => Some((why, line)),
        Err(refused) => return Err(refused),
        Ok(()) => None,
    };
    let unclosed = lexer.brackets.last().map(|(mark, at)| {
        (
            format!("'{mark}' was never closed"),
            line_of(&lexer.src, *at),
        )
    });
    if broken.is_some() || unclosed.is_some() {
        lexer.push(T::Broken, lexer.at);
    }
    let mut parser = Parser {
        src: lexer.src,
        comments: lexer.comments,
        tokens: lexer.tokens,
        at: 0,
        depth: 0,
        furthest: Cell::new(0),
        ended: (0, 0),
        whole: (0, 0),
        element: 0,
        first: usize::MAX,
        compared: usize::MAX,
        matched: false,
        field: None,
        blamed: None,
        asks: 0,
        formatted: lexer.around.is_some(),
    };
    match parser.module() {
        Ok(_) if lexer.endless => Err(Fault::Refused("the number has too many digits")),
        Err(Fault::Syntax(why, line)) => Err(parser.explained(why, line, broken, unclosed)),
        done => done,
    }
}

const GENERIC: &str = "invalid syntax";
/// How often to look for a better report in one source: each look can lead to more of them.
const MAX_ASKS: usize = 200;
const UNPACKED_LOOP: &str = "unpacking cannot be used in comprehension";
const NO_ELSE: &str = "expected 'else' after 'if' expression";
const UNWRAPPED_LOOP: &str = "Generator expression must be parenthesized";
const UNWRAPPED_ITEM: &str = "the items of a comprehension need parentheses";

struct Parser {
    src: Vec<char>,
    comments: Vec<(usize, usize)>,
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
    /// The last token looked at so far.
    furthest: Cell<usize>,
    /// Where the last operand of an expression that may end here began, and where it ended.
    ended: (usize, usize),
    /// The same for a whole expression.
    whole: (usize, usize),
    /// Where the last of the items read last began.
    element: usize,
    /// Where the last statement began that is no more than an expression so far.
    first: usize,
    /// Where the last expression began that could have been `name := value`.
    compared: usize,
    /// A line that starts with `match` and an expression ended without a colon.
    matched: bool,
    /// What Python says when it finds nothing better about a wrong field of a formatted literal.
    field: Option<(&'static str, usize)>,
    /// The token Python reports when nothing better was found while looking past it.
    blamed: Option<usize>,
    /// How often a better report was looked for.
    asks: usize,
    /// The text stopped being tokens within a formatted literal.
    formatted: bool,
}

impl Parser {
    fn module(&mut self) -> Out<Node> {
        let mut body = Vec::new();
        while self.now() != &T::End {
            self.statement(&mut body)?;
        }
        node("Module", body)
    }

    fn line(&self, token: usize) -> usize {
        line_of(&self.src, self.tokens[token.min(self.tokens.len() - 1)].at)
    }

    /// Which of several faults Python reports: broken text before broken grammar, and a bracket left open
    /// before a fault on a later line. Two versions compare equal when both fail with the same report.
    fn explained(
        &mut self,
        why: String,
        line: usize,
        broken: Option<(String, usize)>,
        unclosed: Option<(String, usize)>,
    ) -> Fault {
        let last = self.furthest.get();
        let mut reached = self.tokens[last].what.clone();
        let (mut why, mut line) = (why, line);
        if why == GENERIC {
            line = self.line(last);
            match reached {
                T::Indent => return Fault::Syntax("unexpected indent".into(), line),
                T::Dedent => return Fault::Syntax("unexpected unindent".into(), line),
                T::Broken => {}
                _ => {
                    let field = self.field.take();
                    let field = field.map(|(why, line)| (why.to_owned(), line));
                    let several = self.several(last);
                    let mut better = self.subject(last);
                    if better.is_none() {
                        better = self.specific(last, 0);
                    }
                    if better.is_none() && several {
                        better = self.unparted(last);
                    }
                    if let Some(better) = better.or(field) {
                        (why, line) = better;
                    } else if let Some(blamed) = self.blamed {
                        line = self.line(blamed);
                    }
                    // Looking for a better report can run into the broken text itself.
                    reached = self.tokens[self.furthest.get()].what.clone();
                }
            }
        }
        if self.matched {
            // Python looks for a better report from the start, and there takes a valid call of `match` for this.
            (why, line) = ("expected ':'".into(), self.line(last));
        }
        // These Python reports only where the grammar gets to them.
        let near = ["line continuation", "indentation"];
        let near = |why: &str| self.formatted || near.iter().any(|text| why.contains(text));
        let broken = broken.filter(|(why, _)| reached == T::Broken || !near(why));
        let open = unclosed
            .filter(|(_, at)| (reached == T::Broken) || self.line(self.furthest.get()) > *at);
        match broken.or(open) {
            Some((why, line)) => Fault::Syntax(why, line),
            None => Fault::Syntax(why, line),
        }
    }

    /// What Python says where an expression that began at `floor` or later ended before `last` and that token cannot
    /// follow it.
    fn specific(&mut self, last: usize, floor: usize) -> Option<(String, usize)> {
        self.asks += 1;
        if self.asks > MAX_ASKS {
            return None;
        }
        let named = |p: &Self, start| p.compared == start || p.first == start;
        let less = last.saturating_sub(1);
        let pair = [&self.tokens[less], &self.tokens[last]];
        if pair[0].end == pair[1].at && pair.map(|t| &t.what) == [&T::Op("<"), &T::Op(">")] {
            return Some(("`<>` where `!=` may be meant".into(), self.line(less)));
        }
        if self.tokens[last].what == T::Op(":=") && self.whole.1 == last && self.whole.0 >= floor {
            let start = self.whole.0;
            let expected = named(self, start);
            self.at = start;
            let target = self.expression().ok()?;
            self.at = last + 1;
            let follows = match self.leads(Self::expression) {
                Err(Fault::Syntax(why, line)) if expected => return Some((why, line)),
                follows => follows.ok()?,
            };
            let fits = expected && follows && !(last == start + 1 && target.kind == "Name");
            let why = format!("`:=` cannot name {}", title(&target));
            return fits.then(|| (why, self.line(start)));
        }
        // An empty index is a list that follows its operand.
        let operand = match self.tokens[less.saturating_sub(1)].what {
            T::Name(ref word) => !KEYWORDS.contains(&word.as_str()),
            ref other => matches!(
                other,
                T::Op(")" | "]" | "}") | T::Number(_) | T::Text { .. }
            ),
        };
        let empty = self.tokens[last].what == T::Op("]") && self.tokens[less].what == T::Op("[");
        let empty = empty && less > 0 && operand;
        let (start, end) = if empty { (less - 1, last) } else { self.ended };
        if end != last || start == end || start < floor {
            return None;
        }
        let line = self.line(start);
        let single = empty || end == start + 1;
        if self.tokens[last].what == T::Op("=") {
            let expected = named(self, start);
            if let Some(better) = self.legacy(start) {
                return Some(better);
            }
            return match expected.then(|| self.mistaken(start, last))? {
                Err(Fault::Syntax(why, line)) => Some((why, line)),
                Ok(why) => why.map(|why| (why, line)),
                Err(_) => None,
            };
        }
        // A name before a text may be a wrong prefix; Python goes on at the text.
        let text = matches!(
            self.tokens[start + 1].what,
            T::Text { .. } | T::FormatStart { .. } | T::Bad(_)
        );
        // After a bare name it tries the next one the same way, which can run into broken text.
        let mut from = start;
        let mut parted = false;
        while let T::Name(word) = self.tokens[from].what.clone() {
            let legacy = matches!(word.as_str(), "print" | "exec");
            if legacy && (single || from > start) {
                if let Some(better) = self.legacy(from) {
                    return Some(better);
                }
            }
            if from == start && (text || matches!(word.as_str(), "match" | "case" | "type" | "_")) {
                self.at = start + 1;
                if text {
                    let _ = self.expression();
                    return self.specific(self.furthest.get(), start + 1);
                }
                return None;
            }
            if !(legacy && single) && !parted {
                parted = true;
                if let Some(better) = self.unjoined(start, last, empty) {
                    return Some(better);
                }
                if let Some(better) = self.legacy(from) {
                    return Some(better);
                }
            }
            self.at = from + 1;
            match self.items(false) {
                Ok(_) if self.at == from + 2 => from += 1,
                Ok(_) => {
                    let _ = self.expression();
                    break;
                }
                Err(Fault::Syntax(why, line)) if why != GENERIC => return Some((why, line)),
                Err(_) => break,
            }
        }
        if parted {
            return None;
        }
        self.unjoined(start, last, empty)
    }

    /// What Python says of an expression at `last` that follows the one at `start` without anything between.
    fn unjoined(&mut self, start: usize, last: usize, empty: bool) -> Option<(String, usize)> {
        if self.tokens[last].what == T::Op("{") {
            self.at = last + 1;
            let set = self.expression().is_err() || !self.is(":");
            self.at = last;
            let Err(Fault::Syntax(why, line)) = self.atom() else {
                return self.apart(start, last);
            };
            if why != GENERIC {
                return Some((why, line));
            }
            return set.then(|| self.specific(self.furthest.get(), last + 1))?;
        }
        self.apart(start, if empty { last - 1 } else { last })
    }

    fn apart(&mut self, start: usize, next: usize) -> Option<(String, usize)> {
        self.at = next;
        self.expression().ok()?;
        let inside = self.open_brackets(0, self.at) > 0;
        inside.then(|| ("a comma may be missing".into(), self.line(start)))
    }

    /// How many brackets are open after the tokens `from..to`.
    fn open_brackets(&self, from: usize, to: usize) -> i32 {
        self.tokens[from..to]
            .iter()
            .fold(0, |depth, token| match token.what {
                T::Op("(" | "[" | "{") => depth + 1,
                T::Op(")" | "]" | "}") => depth - 1,
                _ => depth,
            })
    }

    /// What Python says of what follows `match` when `last` in the same line does not fit.
    fn subject(&mut self, last: usize) -> Option<(String, usize)> {
        let start = self.first;
        if start >= last
            || self.tokens[start].what != T::Name("match".into())
            || self.tokens[start..last]
                .iter()
                .any(|t| t.what == T::Newline)
        {
            return None;
        }
        self.at = start + 1;
        match self.leads(|p| p.items(true)) {
            Err(Fault::Syntax(why, line)) => Some((why, line)),
            Ok(true) if self.is("=") => self.specific(self.at, start + 1),
            _ => None,
        }
    }

    /// Whether a statement of several items, read as such so far, has ended before `last`.
    fn several(&self, last: usize) -> bool {
        let first = self.first;
        let ends = |t: &Token| matches!(t.what, T::Newline | T::Op(";" | "="));
        first < last
            && self.ended.1 == last
            && self.tokens[first].what != T::Name("yield".into())
            && !self.tokens[first..last].iter().any(ends)
            && self.open_brackets(first, last) == 0
            && (first + 1..last)
                .any(|at| self.tokens[at].what == T::Op(",") && self.open_brackets(first, at) == 0)
    }

    /// What Python says when `last` cannot follow several items: it reads on for more without a comma between.
    fn unparted(&mut self, last: usize) -> Option<(String, usize)> {
        self.at = last;
        loop {
            let from = self.at;
            match self.leads(|p| p.items(true)) {
                Err(Fault::Syntax(why, line)) => return Some((why, line)),
                Ok(true) if self.at > from => {}
                _ => break,
            }
            if self.is("=") {
                return self.specific(self.at, from);
            }
        }
        let annotated = self.eat(":") && self.leads(Self::expression).is_ok_and(|leads| leads);
        annotated.then(|| ("annotated: Tuple".into(), self.line(self.first)))
    }

    /// What Python says of `start = value` where a comparison would fit; None where it says nothing about it.
    fn mistaken(&mut self, start: usize, equals: usize) -> Out<Option<String>> {
        self.at = start;
        if matches!(self.tokens[start].what, T::Op("(" | "[")) {
            let listed = self.atom();
            if listed.is_ok_and(|n| matches!(n.kind, "List" | "Tuple" | "GeneratorExp")) {
                return Ok(None);
            }
            self.at = start;
        }
        let Ok(target) = self.operators(5) else {
            return Ok(None);
        };
        let word = match &self.tokens[start].what {
            T::Name(word) if equals == start + 1 => word.as_str(),
            _ => "",
        };
        if self.at != equals || matches!(word, "True" | "False" | "None") {
            return Ok(None);
        }
        let named = !word.is_empty();
        self.skip(1);
        if !self.leads(|p| p.operators(5))? || self.is("=") || self.is(":=") {
            return Ok(None);
        }
        Ok(Some(if named {
            "'=' where '==' or ':=' may be meant".into()
        } else {
            format!("'=' where '==' may be meant: {}", title(&target))
        }))
    }

    /// Whether `rule` or at least a first operand can be read here, which is all that Python asks of what follows
    /// a mistake.
    fn leads(&mut self, rule: impl FnOnce(&mut Self) -> Out<Node>) -> Out<bool> {
        let start = self.at;
        self.asks += 1;
        if self.asks > MAX_ASKS {
            return Ok(false);
        }
        match rule(self) {
            Ok(_) => return Ok(true),
            Err(Fault::Syntax(why, _)) if why == GENERIC => {
                if let Some((why, line)) = self.specific(self.furthest.get(), start) {
                    return Err(Fault::Syntax(why, line));
                }
                self.at = start;
            }
            Err(fault) => return Err(fault),
        }
        Ok(self.operand())
    }

    fn operand(&mut self) -> bool {
        while self.is("-") || self.is("+") || self.is("~") || self.is_word("not") {
            self.skip(1);
        }
        self.eat_word("await");
        self.atom().is_ok()
    }

    /// What Python says of `print` or `exec` at `from` as a statement of its version 2.
    fn legacy(&mut self, from: usize) -> Option<(String, usize)> {
        let word = match &self.tokens[from].what {
            T::Name(word) if word == "print" || word == "exec" => word.clone(),
            _ => return None,
        };
        self.at = from + 1;
        if self.is("(") {
            return None;
        }
        match self.leads(|p| p.items(false)) {
            Err(Fault::Syntax(why, line)) => Some((why, line)),
            Ok(true) => {
                let better = self.specific(self.at, from + 1);
                let why = format!("missing parentheses in call to '{word}'");
                better.or(Some((why, self.line(from))))
            }
            _ => None,
        }
    }

    /// What Python says of arguments that go on after a plain one behind a named one.
    fn too_late<X>(&mut self, unpacked: bool) -> Out<X> {
        while self.eat(",") {
            let _ = self.eat("*") || self.eat("**");
            if self.name_at(0).is_some() && self.op_at(1, "=") {
                self.skip(2);
            }
            let start = self.at;
            if self.is(")") || !self.leads(Self::expression)? {
                break;
            }
            if self.is(",") || self.is(")") {
                continue;
            }
            if let Some((why, line)) = self.specific(self.at, start) {
                return Err(Fault::Syntax(why, line));
            }
        }
        let after = if unpacked { " unpacking" } else { "" };
        let why = format!("positional argument follows keyword argument{after}");
        self.fail_at(self.furthest.get(), why)
    }

    fn fail_at<X>(&self, token: usize, why: impl Into<String>) -> Out<X> {
        Err(Fault::Syntax(why.into(), self.line(token)))
    }
    fn fail<X>(&self, why: &str) -> Out<X> {
        Err(syntax(&self.src, self.token(0).at, why))
    }
    /// The last token is End, which nothing passes.
    fn token(&self, ahead: usize) -> &Token {
        let at = (self.at + ahead).min(self.tokens.len() - 1);
        self.furthest.set(self.furthest.get().max(at));
        &self.tokens[at]
    }
    fn now(&self) -> &T {
        &self.token(0).what
    }
    fn skip(&mut self, n: usize) {
        self.at = (self.at + n).min(self.tokens.len() - 1);
    }
    fn op_at(&self, ahead: usize, op: &str) -> bool {
        matches!(&self.token(ahead).what, T::Op(o) if *o == op)
    }
    fn word_at(&self, ahead: usize, word: &str) -> bool {
        matches!(&self.token(ahead).what, T::Name(w) if w == word)
    }
    fn name_at(&self, ahead: usize) -> Option<&str> {
        match &self.token(ahead).what {
            T::Name(w) if !KEYWORDS.contains(&w.as_str()) => Some(w),
            _ => None,
        }
    }
    fn is(&self, op: &str) -> bool {
        self.op_at(0, op)
    }
    fn is_word(&self, word: &str) -> bool {
        self.word_at(0, word)
    }
    fn eat(&mut self, op: &str) -> bool {
        let found = self.is(op);
        self.skip(usize::from(found));
        found
    }
    fn eat_word(&mut self, word: &str) -> bool {
        let found = self.is_word(word);
        self.skip(usize::from(found));
        found
    }
    fn want(&mut self, op: &str) -> Out<()> {
        if self.eat(op) {
            Ok(())
        } else {
            self.fail(GENERIC)
        }
    }
    fn want_word(&mut self, word: &str) -> Out<()> {
        if self.eat_word(word) {
            Ok(())
        } else {
            self.fail(GENERIC)
        }
    }
    fn name(&mut self) -> Out<String> {
        let Some(name) = self.name_at(0).map(str::to_owned) else {
            return self.fail(GENERIC);
        };
        self.skip(1);
        // Python folds a name, but only after it has looked for keywords.
        Ok(name.nfkc().collect())
    }
    fn newline(&mut self) -> Out<()> {
        if self.now() != &T::Newline {
            return self.fail(GENERIC);
        }
        self.skip(1);
        Ok(())
    }
    /// Every rule that can call itself without a bracket or an indent between passes through here.
    fn deeper<X>(&mut self, rule: impl FnOnce(&mut Self) -> Out<X>) -> Out<X> {
        if self.depth >= MAX_DEPTH {
            return Err(Fault::Refused(TOO_DEEP));
        }
        self.depth += 1;
        let result = rule(self);
        self.depth -= 1;
        result
    }

    // statements

    /// The colon and body of a statement whose first word is token `head`.
    fn block(&mut self, head: usize) -> Out<Vec<Node>> {
        let word = match &self.tokens[head].what {
            T::Name(word) if word == "except" && self.tokens[head + 1].what == T::Op("*") => {
                "except*".into()
            }
            T::Name(word) => word.clone(),
            _ => String::new(),
        };
        let forced = matches!(word.as_str(), "def" | "else" | "try" | "finally");
        if !self.is(":") && (forced || self.now() == &T::Newline) {
            return self.fail("expected ':'");
        }
        self.want(":")?;
        let mut body = Vec::new();
        if self.now() != &T::Newline {
            self.simple_line(&mut body)?;
            return Ok(body);
        }
        self.skip(1);
        if self.now() != &T::Indent {
            let line = self.line(head);
            return self.fail(&format!("no indented block after '{word}' on line {line}"));
        }
        self.skip(1);
        while self.now() != &T::Dedent {
            self.statement(&mut body)?;
        }
        self.skip(1);
        Ok(body)
    }

    fn otherwise(&mut self) -> Out<Vec<Node>> {
        if self.eat_word("else") {
            self.block(self.at - 1)
        } else {
            Ok(Vec::new())
        }
    }

    fn statement(&mut self, out: &mut Vec<Node>) -> Out<()> {
        let word = match self.now() {
            T::Name(word) => word.clone(),
            T::Op("@") => "@".into(),
            _ => String::new(),
        };
        let made = match word.as_str() {
            "if" => {
                self.skip(1);
                self.if_rest()?
            }
            "while" => {
                self.skip(1);
                let head = self.at - 1;
                let mut kids = vec![self.named()?];
                kids.extend(self.block(head)?);
                kids.extend(self.otherwise()?);
                node("While", kids)?
            }
            "for" => self.for_loop("For")?,
            "with" => self.with("With")?,
            "try" => self.try_block()?,
            "def" | "class" | "@" => self.definition()?,
            "async" => match &self.token(1).what {
                T::Name(w) if w == "def" => self.definition()?,
                T::Name(w) if w == "for" => {
                    self.skip(1);
                    self.for_loop("AsyncFor")?
                }
                T::Name(w) if w == "with" => {
                    self.skip(1);
                    self.with("AsyncWith")?
                }
                _ => return self.fail(GENERIC),
            },
            "match" => match self.match_block()? {
                Some(made) => made,
                None => return self.simple_line(out),
            },
            _ => return self.simple_line(out),
        };
        out.push(made);
        Ok(())
    }

    fn simple_line(&mut self, out: &mut Vec<Node>) -> Out<()> {
        loop {
            out.push(self.simple()?);
            if !self.eat(";") || self.now() == &T::Newline {
                return self.newline();
            }
        }
    }

    fn if_rest(&mut self) -> Out<Node> {
        let head = self.at - 1;
        let mut kids = vec![self.named()?];
        kids.extend(self.block(head)?);
        if self.eat_word("elif") {
            kids.push(self.deeper(Self::if_rest)?);
        } else {
            kids.extend(self.otherwise()?);
        }
        node("If", kids)
    }

    fn for_loop(&mut self, kind: &'static str) -> Out<Node> {
        self.skip(1);
        let head = self.at - 1;
        let mut kids = vec![self.targets(false)?];
        if !self.eat_word("in") {
            self.blamed = Some(self.at);
            self.at = head + 1;
            self.leads(|p| p.items(false))?;
            return self.fail(GENERIC);
        }
        kids.push(self.items(false)?);
        kids.extend(self.block(head)?);
        kids.extend(self.otherwise()?);
        node(kind, kids)
    }

    fn with(&mut self, kind: &'static str) -> Out<Node> {
        self.skip(1);
        let start = self.at;
        let mut kids = match self.with_items(true) {
            Ok(items) if self.is(":") || self.now() == &T::Newline => items,
            wrapped => {
                self.at = start;
                match (self.with_items(false), wrapped) {
                    (Err(_), Err(Fault::Syntax(why, line))) if why != GENERIC => {
                        return Err(Fault::Syntax(why, line))
                    }
                    (items, _) => items?,
                }
            }
        };
        kids.extend(self.block(start - 1)?);
        node(kind, kids)
    }

    fn with_items(&mut self, wrapped: bool) -> Out<Vec<Node>> {
        if wrapped {
            self.want("(")?;
        }
        let mut items = Vec::new();
        loop {
            let mut kids = vec![self.expression()?];
            if self.eat_word("as") {
                let start = self.at;
                let ends = |p: &Self| p.is(",") || p.is(")") || p.is(":");
                let mut target = self.starred_or(5)?;
                if !ends(self) {
                    // Python refuses any other expression here by its name.
                    self.at = start;
                    target = self.expression()?;
                    if !ends(self) {
                        return self.fail(GENERIC);
                    }
                }
                self.set_context(&mut target, "Store")?;
                kids.push(target);
            }
            items.push(node("withitem", kids)?);
            if !self.eat(",") || (wrapped && self.is(")")) {
                break;
            }
        }
        if wrapped {
            self.want(")")?;
        }
        Ok(items)
    }

    fn try_block(&mut self) -> Out<Node> {
        self.skip(1);
        let mut kids = self.block(self.at - 1)?;
        let (mut handlers, mut groups) = (0, 0);
        while self.eat_word("except") {
            let head = self.at - 1;
            handlers += 1;
            let grouped = self.eat("*");
            groups += usize::from(grouped);
            if grouped && (self.is(":") || self.now() == &T::Newline) {
                return self.fail("expected one or more exception types");
            }
            if !grouped && self.now() == &T::Newline {
                return self.fail("expected ':'");
            }
            let first = self.at;
            let mut handler = Vec::new();
            if grouped || !self.is(":") {
                let mut kinds = vec![self.expression()?];
                while self.eat(",") {
                    kinds.push(self.expression()?);
                }
                if kinds.len() > 1 {
                    if self.is_word("as") {
                        return self.fail_at(first, "several exception types and a name");
                    }
                    handler.push(placed("Tuple", None, kinds)?);
                } else {
                    handler.append(&mut kinds);
                    if self.eat_word("as") {
                        self.name()?;
                    }
                }
            }
            handler.extend(self.block(head)?);
            kids.push(node("ExceptHandler", handler)?);
        }
        if handlers > 0 {
            kids.extend(self.otherwise()?);
        }
        if self.eat_word("finally") {
            kids.extend(self.block(self.at - 1)?);
        } else if handlers == 0 {
            return self.fail("expected 'except' or 'finally' block");
        }
        if groups != 0 && groups != handlers {
            return self.fail("cannot have both 'except' and 'except*'");
        }
        node(if groups > 0 { "TryStar" } else { "Try" }, kids)
    }

    /// Whether the text stops being tokens where the parser is.
    fn is_broken(&self) -> bool {
        self.tokens[self.furthest.get()].what == T::Broken
    }

    fn definition(&mut self) -> Out<Node> {
        let mut decorators = Vec::new();
        while self.eat("@") {
            decorators.push(self.named()?);
            self.newline()?;
        }
        let head = self.at;
        if self.eat_word("class") {
            let name = self.name()?;
            let types = self.type_params()?;
            let mut kids = if self.eat("(") {
                self.arguments(false)?
            } else {
                Vec::new()
            };
            kids.extend(self.block(head)?);
            kids.extend(decorators);
            kids.extend(types);
            return valued("ClassDef", Some(name), kids);
        }
        let waits = self.eat_word("async");
        let head = self.at;
        self.want_word("def")?;
        let name = self.name()?;
        let open = self.at;
        let types = match self.type_params() {
            Err(Fault::Syntax(why, _)) if why == GENERIC && !self.is_broken() => {
                self.at = open;
                Vec::new()
            }
            types => types?,
        };
        if !self.is("(") {
            return self.fail("expected '('");
        }
        self.skip(1);
        let mut kids = vec![self.params(true)?];
        self.want(")")?;
        let arrow = self.at;
        let returns = if self.eat("->") {
            match self.expression() {
                Err(Fault::Syntax(why, _)) if why == GENERIC && !self.is_broken() => {
                    let last = self.furthest.get();
                    if let Some((why, line)) = self.specific(last, arrow + 1) {
                        return Err(Fault::Syntax(why, line));
                    }
                    self.at = arrow;
                    return self.fail("expected ':'");
                }
                read => Some(read?),
            }
        } else {
            None
        };
        if returns.is_some() && !self.is(":") {
            let end = self.at;
            if let Some((why, line)) = self.specific(end, arrow + 1) {
                return Err(Fault::Syntax(why, line));
            }
            self.at = end;
        }
        kids.extend(self.block(head)?);
        kids.extend(decorators);
        kids.extend(returns);
        kids.extend(types);
        if waits {
            node("AsyncFunctionDef", kids)
        } else {
            valued("FunctionDef", Some(name), kids)
        }
    }

    fn type_params(&mut self) -> Out<Vec<Node>> {
        let mut params = Vec::new();
        if !self.eat("[") {
            return Ok(params);
        }
        if self.is("]") {
            return self.fail("no type parameters");
        }
        loop {
            let kind = if self.eat("*") {
                "TypeVarTuple"
            } else if self.eat("**") {
                "ParamSpec"
            } else {
                "TypeVar"
            };
            self.name()?;
            let mut kids = Vec::new();
            if kind == "TypeVar" && self.eat(":") {
                kids.push(self.expression()?);
            } else if self.eat(":") {
                let bound = self.expression()?;
                let several = if bound.kind == "Tuple" {
                    "constraints"
                } else {
                    "bound"
                };
                return self.fail(&format!("{several} with {kind}"));
            }
            if self.eat("=") {
                kids.push(if kind == "TypeVarTuple" {
                    self.item(false)?
                } else {
                    self.expression()?
                });
            }
            params.push(node(kind, kids)?);
            if !self.eat(",") || self.is("]") {
                break;
            }
        }
        self.want("]")?;
        Ok(params)
    }

    /// Parameters up to the bracket or colon that ends them; `typed` allows annotations.
    fn params(&mut self, typed: bool) -> Out<Node> {
        let (mut first, mut plain, mut many, mut named) = (vec![], vec![], vec![], vec![]);
        let (mut named_defaults, mut rest, mut defaults) = (vec![], vec![], vec![]);
        let (mut starred, mut bare) = (false, false);
        while !self.is(")") && !self.is(":") {
            if self.is("(") && !starred && first.is_empty() && defaults.is_empty() {
                let open = self.at;
                self.skip(1);
                loop {
                    self.param(typed, false)?;
                    if !self.eat(",") || self.is(")") {
                        break;
                    }
                }
                self.want(")")?;
                let what = if typed { "function" } else { "lambda" };
                return self.fail_at(open, format!("parameters of a {what} in parentheses"));
            }
            if self.eat("/") {
                if starred {
                    return self.fail("/ must be ahead of *");
                } else if !first.is_empty() {
                    return self.fail("/ may appear only once");
                } else if plain.is_empty() {
                    return self.fail(if self.is(",") {
                        "at least one argument must precede /"
                    } else {
                        GENERIC
                    });
                }
                first = std::mem::take(&mut plain);
            } else if self.eat("*") {
                if starred {
                    return self.fail("* argument may appear only once");
                }
                starred = true;
                bare = self.is(",") || self.is(if typed { ")" } else { ":" });
                if !bare {
                    many.push(self.param(typed, true)?);
                    if self.is("=") {
                        return self.fail("the positional rest cannot have a default");
                    }
                }
            } else if self.eat("**") {
                rest.push(self.param(typed, false)?);
                if self.is("=") {
                    return self.fail("the named rest cannot have a default");
                }
                let more = self.eat(",");
                if more
                    && (self.name_at(0).is_some() || self.is("*") || self.is("**") || self.is("/"))
                {
                    return self.fail("arguments cannot follow the named rest");
                }
                break;
            } else {
                let param = self.param(typed, false)?;
                let default = if self.eat("=") {
                    if self.is(")") || self.is(",") {
                        return self.fail("expected default value expression");
                    }
                    Some(self.expression()?)
                } else {
                    None
                };
                if starred {
                    named.push(param);
                    named_defaults.extend(default);
                } else {
                    if default.is_none() && !defaults.is_empty() {
                        return self.fail("parameter without a default follows one with");
                    }
                    plain.push(param);
                    defaults.extend(default);
                }
            }
            if !self.eat(",") {
                break;
            }
        }
        if bare && named.is_empty() {
            return self.fail("named arguments must follow bare *");
        }
        let mut kids = first;
        for part in [plain, many, named, named_defaults, rest, defaults] {
            kids.extend(part);
        }
        node("arguments", kids)
    }

    fn param(&mut self, typed: bool, many: bool) -> Out<Node> {
        let name = self.name()?;
        let mut kids = Vec::new();
        if typed && self.eat(":") {
            kids.push(if many {
                self.item(false)?
            } else {
                self.expression()?
            });
        }
        valued("arg", Some(name), kids)
    }

    fn simple(&mut self) -> Out<Node> {
        let T::Name(word) = self.now().clone() else {
            return self.expression_statement();
        };
        match word.as_str() {
            "pass" | "break" | "continue" => {
                self.skip(1);
                Ok(leaf(match word.as_str() {
                    "pass" => "Pass",
                    "break" => "Break",
                    _ => "Continue",
                }))
            }
            "return" => {
                self.skip(1);
                let mut kids = Vec::new();
                if self.starts_expression() {
                    kids.push(self.items(false)?);
                }
                node("Return", kids)
            }
            "raise" => {
                self.skip(1);
                let mut kids = Vec::new();
                if self.starts_expression() {
                    kids.push(self.expression()?);
                    if self.eat_word("from") {
                        kids.push(self.expression()?);
                    }
                }
                node("Raise", kids)
            }
            "global" | "nonlocal" => {
                self.skip(1);
                self.name()?;
                while self.eat(",") {
                    self.name()?;
                }
                Ok(leaf(if word == "global" {
                    "Global"
                } else {
                    "Nonlocal"
                }))
            }
            "assert" => {
                self.skip(1);
                let mut kids = vec![self.expression()?];
                if self.eat(",") {
                    kids.push(self.expression()?);
                }
                node("Assert", kids)
            }
            "del" => {
                self.skip(1);
                let start = self.at;
                let mut kids = Vec::new();
                loop {
                    if self.is("*") {
                        let mut target = self.items(false)?;
                        self.set_context(&mut target, "Del")?;
                    }
                    let mut target = self.operators(5)?;
                    self.set_context(&mut target, "Del")?;
                    kids.push(target);
                    if !self.eat(",") || !self.starts_expression() {
                        break;
                    }
                }
                if !self.is(";") && self.now() != &T::Newline {
                    // Python refuses any other expression here by its name.
                    let end = self.at;
                    self.at = start;
                    if let Ok(mut whole) = self.items(false) {
                        self.set_context(&mut whole, "Del")?;
                    }
                    self.at = end;
                }
                node("Delete", kids)
            }
            "import" => {
                self.skip(1);
                if self.now() == &T::Newline {
                    return self.fail("expected names after 'import'");
                }
                let mut names = Vec::new();
                let mut renamed = false;
                loop {
                    self.dotted()?;
                    renamed |= self.is_word("as");
                    names.push(self.alias()?);
                    if !self.eat(",") {
                        break;
                    }
                }
                if self.is_word("from") && !renamed {
                    self.skip(1);
                    self.dotted()?;
                    return self.fail("'from' after 'import'");
                }
                node("Import", names)
            }
            "from" => self.import_from(),
            "type" if self.name_at(1).is_some() => {
                self.skip(1);
                let mut name = placed("Name", Some(self.name()?), Vec::new())?;
                self.set_context(&mut name, "Store")?;
                let mut kids = vec![name];
                kids.extend(self.type_params()?);
                self.want("=")?;
                kids.push(self.expression()?);
                node("TypeAlias", kids)
            }
            _ => self.expression_statement(),
        }
    }

    fn dotted(&mut self) -> Out<()> {
        self.name()?;
        while self.eat(".") {
            self.name()?;
        }
        Ok(())
    }

    fn alias(&mut self) -> Out<Node> {
        if self.eat_word("as") {
            self.name()?;
        }
        Ok(leaf("alias"))
    }

    fn import_from(&mut self) -> Out<Node> {
        self.skip(1);
        let mut relative = false;
        while self.eat(".") || self.eat("...") {
            relative = true;
        }
        if !relative || !self.is_word("import") {
            self.dotted()?;
        }
        self.want_word("import")?;
        if self.eat("*") {
            return node("ImportFrom", vec![leaf("alias")]);
        }
        if self.now() == &T::Newline {
            return self.fail("expected names after 'import'");
        }
        let wrapped = self.eat("(");
        let mut names = Vec::new();
        loop {
            if !wrapped && !names.is_empty() && self.now() == &T::Newline {
                return self.fail("trailing comma without parentheses");
            }
            self.name()?;
            names.push(self.alias()?);
            if !self.eat(",") || (wrapped && self.is(")")) {
                break;
            }
        }
        if wrapped {
            self.want(")")?;
        }
        node("ImportFrom", names)
    }

    fn expression_statement(&mut self) -> Out<Node> {
        let start = self.at;
        self.first = start;
        self.element = start;
        let mut first = self.value()?;
        let last = self.element;
        let single = matches!(first.kind, "Name" | "Attribute" | "Subscript");
        if self.eat(":") {
            if !single {
                if first.kind == "Starred" || first.kind.starts_with("Yield") {
                    self.at -= 1;
                    return self.fail(GENERIC);
                }
                let colon = self.at - 1;
                if !self.leads(Self::expression)? {
                    self.blamed = Some(colon);
                    return self.fail(GENERIC);
                }
                let why = match first.kind {
                    "Tuple" | "List" => first.kind,
                    _ => "illegal target",
                };
                return Err(Fault::Syntax(format!("annotated: {why}"), self.line(start)));
            }
            self.set_context(&mut first, "Store")?;
            let mut kids = vec![first, self.expression()?];
            if self.eat("=") {
                kids.push(self.value()?);
            }
            return node("AnnAssign", kids);
        }
        let changed = match self.now() {
            T::Op(op) if op.len() > 1 => match op.strip_suffix('=') {
                Some(op) => operator(op).filter(|(level, _)| *level > 4),
                _ => None,
            },
            _ => None,
        };
        if let Some((_, kind)) = changed {
            let sign = self.at;
            self.skip(1);
            if !single {
                if !self.leads(Self::value)? {
                    self.blamed = Some(sign);
                    return self.fail(GENERIC);
                }
                let why = format!("{} cannot be changed in place", title(&first));
                return self.fail_at(start, why);
            }
            self.set_context(&mut first, "Store")?;
            return node("AugAssign", vec![first, leaf(kind), self.value()?]);
        }
        let mut kids = vec![first];
        let mut first_equals = None;
        while self.is("=") {
            let equals = self.at;
            self.skip(1);
            let target = kids.last_mut().map(|t| self.set_context(t, "Store"));
            let first = *first_equals.get_or_insert(equals);
            if let Some(Err(refused)) = target {
                if let Some((why, line)) = self.legacy(last) {
                    return Err(Fault::Syntax(why, line));
                }
                let yields = kids.last().is_some_and(|t| t.kind.starts_with("Yield"));
                let wrapped = self.tokens[equals - 1].what == T::Op(")");
                if yields && !wrapped {
                    return self.fail_at(start, "assignment to a yield");
                }
                if let Some(why) = self.mistaken(last, first)? {
                    return self.fail_at(last, why);
                }
                return Err(refused);
            }
            kids.push(self.value()?);
        }
        node(if kids.len() > 1 { "Assign" } else { "Expr" }, kids)
    }

    // match

    /// A match statement, or None when `match` is an ordinary name here.
    fn match_block(&mut self) -> Out<Option<Node>> {
        let start = self.at;
        self.skip(1);
        let subject = self.items(true);
        let starred = |subject: &Node| subject.kind == "Starred";
        let subject = subject.ok().filter(|subject| !starred(subject));
        self.matched |= subject.is_some() && self.now() == &T::Newline;
        let heads = subject.is_some() && self.is(":") && self.token(1).what == T::Newline;
        if heads && self.token(2).what != T::Indent {
            let line = self.line(start);
            let why = format!("no indented block after 'match' on line {line}");
            return self.fail_at(self.at + 2, why);
        }
        let (Some(subject), true) = (subject, heads && self.word_at(3, "case")) else {
            self.at = start;
            return Ok(None);
        };
        self.skip(3);
        let mut kids = vec![subject];
        while self.eat_word("case") {
            let head = self.at - 1;
            let mut case = vec![self.open_pattern()?];
            if self.eat_word("if") {
                case.push(self.named()?);
            }
            case.extend(self.block(head)?);
            kids.push(node("match_case", case)?);
        }
        if self.now() != &T::Dedent {
            return self.fail(GENERIC);
        }
        self.skip(1);
        node("Match", kids).map(Some)
    }

    fn open_pattern(&mut self) -> Out<Node> {
        let first = self.starred_pattern()?;
        if !self.is(",") {
            if first.kind == "MatchStar" {
                return self.fail(GENERIC);
            }
            return Ok(first);
        }
        let mut kids = vec![first];
        while self.eat(",") && !self.is(":") && !self.is_word("if") {
            kids.push(self.starred_pattern()?);
        }
        node("MatchSequence", kids)
    }

    fn starred_pattern(&mut self) -> Out<Node> {
        if self.eat("*") {
            self.name()?;
            return Ok(leaf("MatchStar"));
        }
        self.pattern()
    }

    fn pattern(&mut self) -> Out<Node> {
        let mut choices = vec![self.closed_pattern()?];
        while self.eat("|") {
            choices.push(self.closed_pattern()?);
        }
        let made = match choices.pop() {
            Some(only) if choices.is_empty() => only,
            last => {
                choices.extend(last);
                node("MatchOr", choices)?
            }
        };
        if !self.eat_word("as") {
            return Ok(made);
        }
        if self.name_at(0).is_none() && self.leads(Self::expression)? {
            return self.fail("invalid pattern target");
        }
        if self.name()? == "_" {
            return self.fail("cannot use '_' as a target");
        }
        node("MatchAs", vec![made])
    }

    fn closed_pattern(&mut self) -> Out<Node> {
        match self.now().clone() {
            T::Number(_) | T::Op("-") => node("MatchValue", vec![self.literal_number()?]),
            T::Text { .. } | T::FormatStart { .. } | T::Bad(_) => {
                node("MatchValue", vec![self.strings()?])
            }
            T::Name(word) if matches!(word.as_str(), "None" | "True" | "False") => {
                self.skip(1);
                Ok(leaf("MatchSingleton"))
            }
            T::Name(_) => {
                let name = self.pattern_name()?;
                if self.eat("(") {
                    return self.class_pattern(name);
                }
                if name.kind == "Name" {
                    return Ok(leaf("MatchAs"));
                }
                node("MatchValue", vec![name])
            }
            T::Op("(") => {
                self.skip(1);
                let (mut kids, comma) = self.patterns(")")?;
                if kids.len() == 1 && !comma && kids[0].kind != "MatchStar" {
                    return Ok(kids.remove(0));
                }
                if kids.len() == 1 && !comma {
                    return self.fail(GENERIC);
                }
                node("MatchSequence", kids)
            }
            T::Op("[") => {
                self.skip(1);
                let (kids, _) = self.patterns("]")?;
                node("MatchSequence", kids)
            }
            T::Op("{") => self.mapping_pattern(),
            _ => self.fail(GENERIC),
        }
    }

    /// The patterns up to `close`, which is passed, and whether a comma followed the last one.
    fn patterns(&mut self, close: &str) -> Out<(Vec<Node>, bool)> {
        let mut kids = Vec::new();
        let mut comma = false;
        while !self.is(close) {
            kids.push(self.starred_pattern()?);
            comma = self.eat(",");
            if !comma {
                break;
            }
        }
        self.want(close)?;
        Ok((kids, comma))
    }

    fn pattern_name(&mut self) -> Out<Node> {
        let mut made = placed("Name", Some(self.name()?), Vec::new())?;
        while self.eat(".") {
            self.name()?;
            made = placed("Attribute", None, vec![made])?;
        }
        Ok(made)
    }

    fn class_pattern(&mut self, class: Node) -> Out<Node> {
        let mut kids = vec![class];
        let mut keyed = false;
        while !self.is(")") {
            if self.op_at(1, "=") {
                self.name()?;
                self.skip(1);
                keyed = true;
            } else if keyed {
                return self.fail("positional patterns follow keyword patterns");
            }
            kids.push(self.pattern()?);
            if !self.eat(",") {
                break;
            }
        }
        self.want(")")?;
        node("MatchClass", kids)
    }

    fn mapping_pattern(&mut self) -> Out<Node> {
        self.skip(1);
        let (mut keys, mut kids) = (Vec::new(), Vec::new());
        while !self.is("}") {
            if self.eat("**") {
                if self.is_word("_") {
                    return self.fail(GENERIC);
                }
                self.name()?;
                self.eat(",");
                break;
            }
            keys.push(match self.now().clone() {
                T::Number(_) | T::Op("-") => self.literal_number()?,
                T::Text { .. } | T::FormatStart { .. } | T::Bad(_) => self.strings()?,
                T::Name(word) if matches!(word.as_str(), "None" | "True" | "False") => {
                    self.skip(1);
                    constant(word)?
                }
                _ => {
                    let key = self.pattern_name()?;
                    if key.kind == "Name" {
                        return self.fail(GENERIC);
                    }
                    key
                }
            });
            self.want(":")?;
            kids.push(self.pattern()?);
            if !self.eat(",") {
                break;
            }
        }
        self.want("}")?;
        keys.append(&mut kids);
        node("MatchMapping", keys)
    }

    fn literal_number(&mut self) -> Out<Node> {
        let negative = self.eat("-");
        let T::Number(real) = self.now().clone() else {
            return self.fail(GENERIC);
        };
        self.skip(1);
        let complex = real.ends_with('j');
        let mut made = constant(real)?;
        if negative {
            made = node("UnaryOp", vec![leaf("USub"), made])?;
        }
        let sign = match self.now() {
            T::Op("+") => "Add",
            T::Op("-") => "Sub",
            _ => return Ok(made),
        };
        if complex {
            return self.fail("real number required in complex literal");
        }
        self.skip(1);
        match self.now().clone() {
            T::Number(imaginary) if imaginary.ends_with('j') => {
                self.skip(1);
                node("BinOp", vec![made, leaf(sign), constant(imaginary)?])
            }
            _ => self.fail("imaginary number required in complex literal"),
        }
    }

    // expressions

    fn starts_expression(&self) -> bool {
        match self.now() {
            T::Name(word) => {
                !KEYWORDS.contains(&word.as_str())
                    || ["not", "lambda", "await", "None", "True", "False"].contains(&word.as_str())
            }
            T::Number(_) | T::Text { .. } | T::FormatStart { .. } | T::Bad(_) => true,
            T::Op(op) => ["(", "[", "{", "-", "+", "~", "*", "..."].contains(op),
            _ => false,
        }
    }

    /// What an assignment takes: a yield, or expressions that may be starred.
    fn value(&mut self) -> Out<Node> {
        if !self.eat_word("yield") {
            return self.items(false);
        }
        if self.eat_word("from") {
            return node("YieldFrom", vec![self.expression()?]);
        }
        let mut kids = Vec::new();
        if self.starts_expression() {
            kids.push(self.items(false)?);
        }
        node("Yield", kids)
    }

    /// One item, or a tuple of them where a comma follows; `named` allows `name := value`.
    fn items(&mut self, named: bool) -> Out<Node> {
        let start = self.at;
        let first = self.item(named)?;
        self.element = start;
        if !self.is(",") {
            return Ok(first);
        }
        placed("Tuple", None, self.more_items(first, named)?)
    }

    fn more_items(&mut self, first: Node, named: bool) -> Out<Vec<Node>> {
        let mut kids = vec![first];
        while self.eat(",") && self.starts_expression() {
            let start = self.at;
            kids.push(self.item(named)?);
            self.element = start;
        }
        Ok(kids)
    }

    fn item(&mut self, named: bool) -> Out<Node> {
        if self.is("*") {
            self.starred_or(5)
        } else if named {
            self.named()
        } else {
            self.expression()
        }
    }

    fn starred_or(&mut self, level: u8) -> Out<Node> {
        if self.eat("*") {
            placed("Starred", None, vec![self.operators(level)?])
        } else {
            self.operators(level)
        }
    }

    /// The targets of a loop, up to its `in`; `loops` for one of a comprehension.
    fn targets(&mut self, loops: bool) -> Out<Node> {
        let mut made = self.starred_or(5)?;
        if self.is(",") {
            let mut kids = vec![made];
            while self.eat(",") && !self.is_word("in") {
                kids.push(self.starred_or(5)?);
            }
            made = placed("Tuple", None, kids)?;
        }
        if loops && !self.is_word("in") {
            return self.fail("'in' expected after for-loop variables");
        }
        self.set_context(&mut made, "Store")?;
        Ok(made)
    }

    fn set_context(&self, target: &mut Node, context: &'static str) -> Out<()> {
        let refuse = |target: &Node| {
            let verb = if context == "Del" {
                "delete"
            } else {
                "assign to"
            };
            self.fail(&format!("cannot {verb} {}", title(target)))
        };
        match target.kind {
            "Name" | "Attribute" | "Subscript" => {}
            "Starred" if context == "Del" => return refuse(target),
            "List" | "Tuple" | "Starred" => {
                let named = target.kids.len().saturating_sub(1);
                for kid in &mut target.kids[..named] {
                    self.set_context(kid, context)?;
                }
            }
            _ => return refuse(target),
        }
        if let Some(last) = target.kids.last_mut() {
            last.kind = context;
        }
        Ok(())
    }

    fn named(&mut self) -> Out<Node> {
        if self.name_at(0).is_none() || !self.op_at(1, ":=") {
            let start = self.at;
            let made = self.expression()?;
            self.compared = start;
            return Ok(made);
        }
        let mut target = placed("Name", Some(self.name()?), Vec::new())?;
        self.set_context(&mut target, "Store")?;
        self.skip(1);
        node("NamedExpr", vec![target, self.expression()?])
    }

    fn expression(&mut self) -> Out<Node> {
        let start = self.at;
        if self.eat_word("lambda") {
            let params = self.params(false)?;
            self.want(":")?;
            if matches!(self.now(), T::FormatText(_)) {
                return self.fail("a lambda in a formatted literal needs parentheses");
            }
            let body = self.deeper(Self::expression)?;
            self.whole = (start, self.at);
            return node("Lambda", vec![params, body]);
        }
        let body = self.operators(1)?;
        self.ended = (start, self.at);
        self.whole = self.ended;
        if !self.eat_word("if") {
            return Ok(body);
        }
        let from = self.at;
        let test = match self.operators(1) {
            Err(Fault::Syntax(why, _)) if why == GENERIC => {
                self.at = from;
                if !self.leads(|p| p.operators(1))? {
                    return self.fail(GENERIC);
                }
                return self.fail_at(start, NO_ELSE);
            }
            test => test?,
        };
        if !self.is_word("else") && !self.is(":") {
            return self.fail_at(start, NO_ELSE);
        }
        self.want_word("else")?;
        let otherwise = self.deeper(Self::expression)?;
        self.whole = (start, self.at);
        node("IfExp", vec![test, body, otherwise])
    }

    /// The infix operator here: how tightly it binds, its node, and how many tokens it takes.
    fn infix(&self) -> Option<(u8, &'static str, usize)> {
        match self.now() {
            T::Op(op) => operator(op).map(|(level, kind)| (level, kind, 1)),
            T::Name(word) => match word.as_str() {
                "or" => Some((1, "Or", 1)),
                "and" => Some((2, "And", 1)),
                "in" => Some((4, "In", 1)),
                "not" if self.word_at(1, "in") => Some((4, "NotIn", 2)),
                "is" if self.word_at(1, "not") => Some((4, "IsNot", 2)),
                "is" => Some((4, "Is", 1)),
                _ => None,
            },
            _ => None,
        }
    }

    /// An expression of operators that bind at least as tightly as `level`.
    fn operators(&mut self, level: u8) -> Out<Node> {
        let mut left = if level <= 3 && self.eat_word("not") {
            let operand = self.deeper(|p| p.operators(3))?;
            node("UnaryOp", vec![leaf("Not"), operand])?
        } else {
            self.unary()?
        };
        while let Some((binds, kind, tokens)) = self.infix().filter(|op| op.0 >= level) {
            self.skip(tokens);
            let right = self.operators(binds + 1)?;
            left = match binds {
                1 | 2 => {
                    let mut kids = vec![leaf(kind), left, right];
                    while self.infix().is_some_and(|op| op.0 == binds) {
                        self.skip(1);
                        kids.push(self.operators(binds + 1)?);
                    }
                    node("BoolOp", kids)?
                }
                4 => {
                    let (mut kids, mut others) = (vec![left, leaf(kind)], vec![right]);
                    while let Some((4, kind, tokens)) = self.infix() {
                        self.skip(tokens);
                        kids.push(leaf(kind));
                        others.push(self.operators(5)?);
                    }
                    kids.append(&mut others);
                    node("Compare", kids)?
                }
                _ => node("BinOp", vec![left, leaf(kind), right])?,
            };
        }
        Ok(left)
    }

    fn unary(&mut self) -> Out<Node> {
        let sign = match self.now() {
            T::Op("-") => "USub",
            T::Op("+") => "UAdd",
            T::Op("~") => "Invert",
            _ => {
                let base = if self.eat_word("await") {
                    node("Await", vec![self.primary()?])?
                } else {
                    self.primary()?
                };
                if !self.eat("**") {
                    return Ok(base);
                }
                let power = self.deeper(Self::unary)?;
                return node("BinOp", vec![base, leaf("Pow"), power]);
            }
        };
        self.skip(1);
        let operand = self.deeper(Self::unary)?;
        node("UnaryOp", vec![leaf(sign), operand])
    }

    fn primary(&mut self) -> Out<Node> {
        let mut made = self.atom()?;
        loop {
            if self.eat(".") {
                self.name()?;
                made = placed("Attribute", None, vec![made])?;
            } else if self.eat("(") {
                let mut kids = vec![made];
                kids.extend(self.arguments(true)?);
                made = node("Call", kids)?;
            } else if self.eat("[") {
                let index = self.index()?;
                made = placed("Subscript", None, vec![made, index])?;
            } else {
                return Ok(made);
            }
        }
    }

    /// Whether whole loops follow, as in a comprehension. They are passed.
    fn loops(&mut self) -> Out<bool> {
        if !self.starts_loop() {
            return Ok(false);
        }
        match self.comprehension("ListComp", Vec::new()) {
            Err(Fault::Syntax(why, _)) if why == GENERIC => self.fail(GENERIC),
            loops => loops.map(|_| true),
        }
    }

    /// The arguments of a call or class, and its closing bracket.
    fn arguments(&mut self, call: bool) -> Out<Vec<Node>> {
        let (mut kids, mut keywords) = (Vec::new(), Vec::new());
        let mut unpacked = false;
        while !self.is(")") {
            if self.eat("**") {
                unpacked = true;
                keywords.push(node("keyword", vec![self.expression()?])?);
                if self.eat("=") && self.leads(Self::expression)? {
                    return self.fail("cannot assign to keyword argument unpacking");
                }
            } else if self.name_at(0).is_some() && self.op_at(1, "=") {
                self.skip(2);
                if self.is(")") || self.is(",") {
                    return self.fail("expected argument value expression");
                }
                keywords.push(node("keyword", vec![self.expression()?])?);
                let after = self.at;
                if self.loops()? {
                    return self.fail("'=' where '==' or ':=' may be meant");
                }
                self.at = after;
            } else if self.eat("*") {
                if self.is(")") || self.is(",") {
                    return self.fail("invalid star expression");
                }
                let start = self.at;
                let value = match self.expression() {
                    Err(Fault::Syntax(why, line)) => {
                        self.at = start;
                        if self.operand() {
                            return Err(Fault::Syntax(why, line));
                        }
                        return self.fail_at(self.furthest.get(), "invalid star expression");
                    }
                    value => value?,
                };
                self.starred_only()?;
                if self.starts_loop() {
                    return self.fail(UNPACKED_LOOP);
                }
                if unpacked {
                    return self.fail("iterable unpacking follows keyword unpacking");
                }
                kids.push(placed("Starred", None, vec![value])?);
            } else {
                let start = self.at;
                let value = match self.named() {
                    Err(Fault::Syntax(why, _)) if why == GENERIC && !keywords.is_empty() => {
                        self.at = start;
                        let leads = self.leads(Self::expression)?;
                        return match leads {
                            true => self.too_late(unpacked),
                            false => self.fail(GENERIC),
                        };
                    }
                    value => value?,
                };
                // Python looks for `:=` only after a name here.
                self.compared = usize::MAX;
                if self.is("=") && (value.kind != "NamedExpr" || !self.bare(start)) {
                    let why = match value.value.as_deref() {
                        Some(word @ ("True" | "False" | "None")) if value.kind == "Constant" => {
                            format!("cannot assign to {word}")
                        }
                        _ => "an argument cannot contain an assignment".to_owned(),
                    };
                    return self.fail_at(start, why);
                }
                if self.starts_loop() && !(call && keywords.is_empty()) {
                    self.loops()?;
                    return self.fail(if call { UNWRAPPED_LOOP } else { GENERIC });
                }
                if !keywords.is_empty() {
                    if !self.is(",") && !self.is(")") {
                        if let Some((why, line)) = self.specific(self.at, start) {
                            return Err(Fault::Syntax(why, line));
                        }
                    }
                    return self.too_late(unpacked);
                }
                if self.starts_loop() {
                    let made = self.comprehension("GeneratorExp", vec![value])?;
                    if !kids.is_empty() || !self.is(")") {
                        return self.fail(UNWRAPPED_LOOP);
                    }
                    kids.push(made);
                } else {
                    kids.push(value);
                }
            }
            if !self.eat(",") {
                break;
            }
        }
        self.want(")")?;
        kids.append(&mut keywords);
        Ok(kids)
    }

    /// Refuses `*value = other`.
    fn starred_only(&mut self) -> Out<()> {
        if self.eat("=") && self.leads(Self::expression)? {
            return self.fail("cannot assign to iterable argument unpacking");
        }
        Ok(())
    }

    /// Whether what began at this token is not in parentheses.
    fn bare(&self, start: usize) -> bool {
        self.tokens[start].what != T::Op("(")
    }

    fn index(&mut self) -> Out<Node> {
        let first = self.slice()?;
        if !self.is(",") && first.kind != "Starred" {
            // Python takes this for a list that follows its operand.
            if self.loops()? && self.eat("]") && self.open_brackets(0, self.at) > 0 {
                return self.fail("a comma may be missing");
            }
            self.want("]")?;
            return Ok(first);
        }
        let mut kids = vec![first];
        while self.eat(",") && !self.is("]") {
            kids.push(self.slice()?);
        }
        if self.loops()? {
            return self.fail(UNWRAPPED_ITEM);
        }
        self.want("]")?;
        placed("Tuple", None, kids)
    }

    fn slice(&mut self) -> Out<Node> {
        let mut kids = Vec::new();
        if !self.is(":") {
            let start = self.at;
            let first = self.item(true)?;
            if first.kind == "Starred" {
                self.starred_only()?;
            }
            if !self.is(":") {
                return Ok(first);
            }
            if matches!(first.kind, "Starred" | "NamedExpr") && self.bare(start) {
                return self.fail(GENERIC);
            }
            kids.push(first);
        }
        self.skip(1);
        if !self.is(":") && self.starts_expression() {
            kids.push(self.expression()?);
        }
        if self.eat(":") && self.starts_expression() {
            kids.push(self.expression()?);
        }
        node("Slice", kids)
    }

    fn starts_loop(&self) -> bool {
        self.is_word("for") || (self.is_word("async") && self.word_at(1, "for"))
    }

    /// `kids` followed by the loops that produce them.
    fn comprehension(&mut self, kind: &'static str, mut kids: Vec<Node>) -> Out<Node> {
        if kids.iter().any(|kid| kid.kind == "Starred") {
            return self.fail(UNPACKED_LOOP);
        }
        while self.starts_loop() {
            self.eat_word("async");
            self.skip(1);
            let mut parts = vec![self.targets(true)?];
            self.skip(1);
            parts.push(self.operators(1)?);
            while self.eat_word("if") {
                parts.push(self.operators(1)?);
            }
            kids.push(node("comprehension", parts)?);
        }
        node(kind, kids)
    }

    fn atom(&mut self) -> Out<Node> {
        match self.now().clone() {
            T::Name(word) if matches!(word.as_str(), "None" | "True" | "False") => {
                self.skip(1);
                constant(word)
            }
            T::Name(_) => placed("Name", Some(self.name()?), Vec::new()),
            T::Number(value) => {
                self.skip(1);
                constant(value)
            }
            T::Op("...") => {
                self.skip(1);
                constant("Ellipsis".into())
            }
            T::Text { .. } | T::FormatStart { .. } | T::Bad(_) => self.strings(),
            T::Op("(") => self.group(),
            T::Op("[") => {
                self.skip(1);
                let mut kids = Vec::new();
                if !self.is("]") {
                    let first = self.item(true)?;
                    if self.starts_loop() {
                        let made = self.comprehension("ListComp", vec![first])?;
                        self.want("]")?;
                        return Ok(made);
                    }
                    let start = self.at;
                    kids = self.more_items(first, true)?;
                    if self.at > start && self.loops()? {
                        return self.fail_at(start - 1, UNWRAPPED_ITEM);
                    }
                }
                self.want("]")?;
                placed("List", None, kids)
            }
            T::Op("{") => self.braces(),
            _ => self.fail(GENERIC),
        }
    }

    fn group(&mut self) -> Out<Node> {
        self.skip(1);
        if self.eat(")") {
            return placed("Tuple", None, Vec::new());
        }
        if self.eat("**") {
            self.expression()?;
            self.want(")")?;
            return self.fail("cannot use double starred expression here");
        }
        let made = if self.is_word("yield") {
            self.value()?
        } else {
            let first = self.item(true)?;
            if self.starts_loop() {
                self.comprehension("GeneratorExp", vec![first])?
            } else if self.is(",") {
                placed("Tuple", None, self.more_items(first, true)?)?
            } else if first.kind == "Starred" {
                self.starred_only()?;
                return self.fail("cannot use starred expression here");
            } else {
                first
            }
        };
        self.want(")")?;
        Ok(made)
    }

    fn braces(&mut self) -> Out<Node> {
        self.skip(1);
        if self.eat("}") {
            return node("Dict", Vec::new());
        }
        let (mut keys, mut values) = (Vec::new(), Vec::new());
        let made = loop {
            if self.eat("**") {
                values.push(self.operators(5)?);
                if values.len() == 1 && self.loops()? {
                    return self.fail("dict unpacking cannot be used in dict comprehension");
                }
            } else {
                let start = self.at;
                let first = self.item(true)?;
                if values.is_empty() && !self.is(":") {
                    break if self.starts_loop() {
                        self.comprehension("SetComp", vec![first])?
                    } else {
                        let start = self.at;
                        let kids = self.more_items(first, true)?;
                        if self.at > start && self.loops()? {
                            return self.fail_at(start - 1, UNWRAPPED_ITEM);
                        }
                        node("Set", kids)?
                    };
                }
                if matches!(first.kind, "Starred" | "NamedExpr") && self.bare(start) {
                    return self.fail(GENERIC);
                }
                if !self.eat(":") {
                    return self.fail_at(start, "':' expected after dictionary key");
                }
                if self.is("}") || self.is(",") {
                    return self.fail("expression expected after dictionary key and ':'");
                }
                if self.eat("*") {
                    self.operators(5)?;
                    return self.fail("cannot use a starred expression in a dictionary value");
                }
                let value = self.expression()?;
                if values.is_empty() && self.starts_loop() {
                    break self.comprehension("DictComp", vec![first, value])?;
                }
                keys.push(first);
                values.push(value);
            }
            if !self.eat(",") || self.is("}") {
                keys.append(&mut values);
                break node("Dict", keys)?;
            }
        };
        self.want("}")?;
        Ok(made)
    }

    /// Adjacent literals, which are one value; any formatted one makes them all formatted.
    fn strings(&mut self) -> Out<Node> {
        let (mut parts, mut text) = (Vec::new(), String::new());
        let (mut plain, mut bytes, mut formatted, mut template) = (false, false, false, false);
        loop {
            match self.now().clone() {
                T::Bad(why) => return self.fail(&why),
                T::Text { bytes: b, text: t } => {
                    if b {
                        bytes = true;
                    } else {
                        plain = true;
                    }
                    text.push_str(&t);
                    self.skip(1);
                }
                T::FormatStart { template: t } => {
                    if t {
                        template = true;
                    } else {
                        formatted = true;
                    }
                    self.skip(1);
                    self.format_parts(&mut parts, &mut text, t)?;
                    self.skip(1);
                }
                _ => break,
            }
        }
        if u8::from(bytes) + u8::from(template) + u8::from(plain || formatted) > 1 {
            return self.fail("cannot mix these kinds of literals");
        }
        if !formatted && !template {
            return constant(format!("{}'{text}'", if bytes { "b" } else { "" }));
        }
        flush(&mut parts, &mut text)?;
        node(if template { "TemplateStr" } else { "JoinedStr" }, parts)
    }

    /// The text and fields up to the token that ends the literal or specification.
    fn format_parts(
        &mut self,
        parts: &mut Vec<Node>,
        text: &mut String,
        template: bool,
    ) -> Out<()> {
        loop {
            match self.now().clone() {
                T::FormatText(more) => {
                    text.push_str(&more);
                    self.skip(1);
                }
                T::Bad(why) => return self.fail(&why),
                T::Op("{") => self.format_field(parts, text, template)?,
                _ => return Ok(()),
            }
        }
    }

    fn format_field(
        &mut self,
        parts: &mut Vec<Node>,
        text: &mut String,
        template: bool,
    ) -> Out<()> {
        let start = self.token(0).end;
        self.skip(1);
        let open = self.at;
        if let T::Op(op @ ("=" | "!" | ":" | "}")) = self.now() {
            let why = format!("valid expression required before '{op}'");
            return self.fail(&why);
        }
        let ends = |p: &Self| ["!", ":", "}"].iter().any(|op| p.is(op));
        let value = self.value();
        let unfit = value.is_ok() && !ends(self) && !self.is("=");
        if unfit || matches!(&value, Err(Fault::Syntax(why, _)) if why == GENERIC) {
            let reached = self.furthest.get();
            let end = std::mem::replace(&mut self.at, open);
            let why = if self.leads(Self::value)? {
                "expecting '=', or '!', or ':', or '}'"
            } else {
                "expecting a valid expression after '{'"
            };
            self.field.get_or_insert((why, self.line(open)));
            (self.at, _) = (end, self.furthest.replace(reached));
        }
        if unfit {
            return self.fail(GENERIC);
        }
        let mut kids = vec![value?];
        if self.eat("=") {
            // `{x=}` shows the source of the field, without its comments.
            for at in start..self.token(0).at {
                let near = self.comments.partition_point(|(_, end)| *end <= at);
                if !self.comments.get(near).is_some_and(|(from, _)| *from <= at) {
                    plain(text, self.src[at]);
                }
            }
            if !ends(self) {
                return self.fail("expecting '!', or ':', or '}'");
            }
        }
        if self.is("!") {
            let end = self.token(0).end;
            self.skip(1);
            let why = match self.now() {
                T::Op(":" | "}") => "missing conversion character".to_owned(),
                T::Name(_) if self.token(0).at != end => {
                    "conversion character after a space".into()
                }
                T::Name(word) if matches!(word.as_str(), "s" | "r" | "a") => String::new(),
                T::Name(word) => format!("invalid conversion character {word}"),
                _ => "invalid conversion character".into(),
            };
            if !why.is_empty() {
                return self.fail(&why);
            }
            self.skip(1);
            if !self.is(":") && !self.is("}") {
                return self.fail("expecting ':' or '}'");
            }
        }
        if self.eat(":") {
            let (mut inner, mut more) = (Vec::new(), String::new());
            self.format_parts(&mut inner, &mut more, template)?;
            flush(&mut inner, &mut more)?;
            kids.push(node("JoinedStr", inner)?);
            if !self.is("}") {
                return self.fail("expecting '}', or format specs");
            }
        }
        self.want("}")?;
        flush(parts, text)?;
        parts.push(node(
            if template {
                "Interpolation"
            } else {
                "FormattedValue"
            },
            kids,
        )?);
        Ok(())
    }
}

fn flush(parts: &mut Vec<Node>, text: &mut String) -> Out<()> {
    if !text.is_empty() {
        parts.push(constant(format!("'{}'", std::mem::take(text)))?);
    }
    Ok(())
}

/// What Python calls an expression that cannot be assigned to.
fn title(node: &Node) -> &str {
    match node.kind {
        "BoolOp" | "BinOp" | "UnaryOp" => "expression",
        "Yield" | "YieldFrom" => "yield",
        "Constant" => match node.value.as_deref() {
            Some(word @ ("None" | "True" | "False" | "Ellipsis")) => word,
            _ => "literal",
        },
        kind => kind,
    }
}

/// How tightly a symbol binds, from comparison (4) up, and its node.
fn operator(op: &str) -> Option<(u8, &'static str)> {
    Some(match op {
        "==" => (4, "Eq"),
        "!=" => (4, "NotEq"),
        "<" => (4, "Lt"),
        "<=" => (4, "LtE"),
        ">" => (4, "Gt"),
        ">=" => (4, "GtE"),
        "|" => (5, "BitOr"),
        "^" => (6, "BitXor"),
        "&" => (7, "BitAnd"),
        "<<" => (8, "LShift"),
        ">>" => (8, "RShift"),
        "+" => (9, "Add"),
        "-" => (9, "Sub"),
        "*" => (10, "Mult"),
        "/" => (10, "Div"),
        "//" => (10, "FloorDiv"),
        "%" => (10, "Mod"),
        "@" => (10, "MatMult"),
        // Only `**=` asks for this one: `unary` takes `**` itself.
        "**" => (11, "Pow"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_source_gives_the_tree_of_the_python_ast_module() {
        for (code, want) in [
            (
                "e\u{301}t\u{e9} = \u{aa}\n\u{ff49}\u{ff46} = 1\ndef \u{ff4d}(\u{aa}): pass\n",
                "1Module 2Assign 3Name:\u{e9}t\u{e9} 4Store 3Name:a 4Load 2Assign 3Name:if 4Store 3Constant:1 2FunctionDef:m 3arguments 4arg:a 3Pass",
            ),
            (
                "@d[0]\nasync def f(a, /, b: int = 1, *c: *d, e=2, **g) -> h:\n    async with x as (y, *z): await q ** -1\n    return *a, b\n",
                "1Module 2AsyncFunctionDef 3arguments 4arg:a 4arg:b 5Name:int 6Load 4arg:c 5Starred 6Name:d 7Load 6Load 4arg:e 4Constant:2 4arg:g 4Constant:1 3AsyncWith 4withitem 5Name:x 6Load 5Tuple 6Name:y 7Store 6Starred 7Name:z 8Store 7Store 6Store 4Expr 5BinOp 6Await 7Name:q 8Load 6Pow 6UnaryOp 7USub 7Constant:1 3Return 4Tuple 5Starred 6Name:a 7Load 6Load 5Name:b 6Load 5Load 3Subscript 4Name:d 5Load 4Constant:0 4Load 3Name:h 4Load",
            ),
            (
                "class A[T: int = str, *U](B, *c, k=1, **d):\n\t'''d'''\n\tx: int = yield\n\ta, b[1:, ::2] = c.d = e\n\ta //= not b or c is not d < e not in f\n",
                "1Module 2ClassDef:A 3Name:B 4Load 3Starred 4Name:c 5Load 4Load 3keyword 4Constant:1 3keyword 4Name:d 5Load 3Expr 4Constant:'d' 3AnnAssign 4Name:x 5Store 4Name:int 5Load 4Yield 3Assign 4Tuple 5Name:a 6Store 5Subscript 6Name:b 7Load 6Tuple 7Slice 8Constant:1 7Slice 8Constant:2 7Load 6Store 5Store 4Attribute 5Name:c 6Load 5Store 4Name:e 5Load 3AugAssign 4Name:a 5Store 4FloorDiv 4BoolOp 5Or 5UnaryOp 6Not 6Name:b 7Load 5Compare 6Name:c 7Load 6IsNot 6Lt 6NotIn 6Name:d 7Load 6Name:e 7Load 6Name:f 7Load 3TypeVar 4Name:int 5Load 4Name:str 5Load 3TypeVarTuple",
            ),
            (
                "match x, *y:\n case -1+2j | {'a': b, **c} | C(d, e=f) if g: pass\n case [None, *_] as h: pass\n case a.b, _: pass\nmatch(x)\nmatch[x]: int\n",
                "1Module 2Match 3Tuple 4Name:x 5Load 4Starred 5Name:y 6Load 5Load 4Load 3match_case 4MatchOr 5MatchValue 6BinOp 7UnaryOp 8USub 8Constant:1 7Add 7Constant:2.0j 5MatchMapping 6Constant:'a' 6MatchAs 5MatchClass 6Name:C 7Load 6MatchAs 6MatchAs 4Name:g 5Load 4Pass 3match_case 4MatchAs 5MatchSequence 6MatchSingleton 6MatchStar 4Pass 3match_case 4MatchSequence 5MatchValue 6Attribute 7Name:a 8Load 7Load 5MatchAs 4Pass 2Expr 3Call 4Name:match 5Load 4Name:x 5Load 2AnnAssign 3Subscript 4Name:match 5Load 4Name:x 5Load 4Store 3Name:int 4Load",
            ),
            (
                "with (a as b, c): pass\nwith (a, b) as c: pass\ntry: raise a from b\nexcept (A, B) as e: del a, (b.c, d)\nelse: global g\nfinally: assert a, b\ntype X[**P] = int\n",
                "1Module 2With 3withitem 4Name:a 5Load 4Name:b 5Store 3withitem 4Name:c 5Load 3Pass 2With 3withitem 4Tuple 5Name:a 6Load 5Name:b 6Load 5Load 4Name:c 5Store 3Pass 2Try 3Raise 4Name:a 5Load 4Name:b 5Load 3ExceptHandler 4Tuple 5Name:A 6Load 5Name:B 6Load 5Load 4Delete 5Name:a 6Del 5Tuple 6Attribute 7Name:b 8Load 7Del 6Name:d 7Del 6Del 3Global 3Assert 4Name:a 5Load 4Name:b 5Load 2TypeAlias 3Name:X 4Store 3ParamSpec 3Name:int 4Load",
            ),
            (
                "f'a{{{x!r:>{w}}' 'b\\x41' rf'\\{y = }' f'{z[\"k\"]:%H:%M}'\nb'\\xff' b'\\'q'\n0x_FF; 1_0.5e1j; 1if x else 2\n",
                "1Module 2Expr 3JoinedStr 4Constant:'a{' 4FormattedValue 5Name:x 6Load 5JoinedStr 6Constant:'>' 6FormattedValue 7Name:w 8Load 4Constant:'bA\\\\y = ' 4FormattedValue 5Name:y 6Load 4FormattedValue 5Subscript 6Name:z 7Load 6Constant:'k' 6Load 5JoinedStr 6Constant:'%H:%M' 2Expr 3Constant:b'ÿ\\'q' 2Expr 3Constant:255 2Expr 3Constant:105.0j 2Expr 3IfExp 4Name:x 5Load 4Constant:1 4Constant:2",
            ),
            (
                "[a for b, in c if d if e async for f in g]; {a: b for c in d}; {**a, 'b': c}; {*a, b}; f(x for x in y)(z := 1)\nlambda *, a=1, **k: (yield)\nfor x in a, b:\n  while y: break\n  else: continue\n",
                "1Module 2Expr 3ListComp 4Name:a 5Load 4comprehension 5Tuple 6Name:b 7Store 6Store 5Name:c 6Load 5Name:d 6Load 5Name:e 6Load 4comprehension 5Name:f 6Store 5Name:g 6Load 2Expr 3DictComp 4Name:a 5Load 4Name:b 5Load 4comprehension 5Name:c 6Store 5Name:d 6Load 2Expr 3Dict 4Constant:'b' 4Name:a 5Load 4Name:c 5Load 2Expr 3Set 4Starred 5Name:a 6Load 5Load 4Name:b 5Load 2Expr 3Call 4Call 5Name:f 6Load 5GeneratorExp 6Name:x 7Load 6comprehension 7Name:x 8Store 7Name:y 8Load 4NamedExpr 5Name:z 6Store 5Constant:1 2Expr 3Lambda 4arguments 5arg:a 5Constant:1 5arg:k 4Yield 2For 3Name:x 4Store 3Tuple 4Name:a 5Load 4Name:b 5Load 4Load 3While 4Name:y 5Load 4Break 4Continue",
            ),
            (
                "a\u{b7}b = 1",
                "1Module 2Assign 3Name:a\u{b7}b 4Store 3Constant:1",
            ),
            (
                "if a:\n\\\n    b\nc",
                "1Module 2If 3Name:a 4Load 3Expr 4Name:b 5Load 2Expr 3Name:c 4Load",
            ),
            (
                "if a:\n  \\\n      b\n  c",
                "1Module 2If 3Name:a 4Load 3Expr 4Name:b 5Load 3Expr 4Name:c 5Load",
            ),
            (
                "{(a := b): c}",
                "1Module 2Expr 3Dict 4NamedExpr 5Name:a 6Store 5Name:b 6Load 4Name:c 5Load",
            ),
            (
                "a[(b := 1):2]",
                "1Module 2Expr 3Subscript 4Name:a 5Load 4Slice 5NamedExpr 6Name:b 7Store 6Constant:1 5Constant:2 4Load",
            ),
        ] {
            let mut rows = Vec::new();
            match parse(code) {
                Ok(tree) => tree.list(1, &mut rows),
                Err(Fault::Syntax(why, _)) => panic!("{why}: {code}"),
                Err(Fault::Refused(why)) => panic!("{why}: {code}"),
            }
            let got: Vec<String> = rows.into_iter().map(|(depth, row)| format!("{depth}{row}")).collect();
            assert_eq!(got.join(" ").replace(":None", ""), want, "{code}");
        }
    }

    #[test]
    fn invalid_source_is_a_fault_told_apart_as_python_tells_it() {
        // The parser runs on a thread of its own for the room this takes.
        for (open, close, most) in [("(", ")", 200), ("f'{", "}'", 149)] {
            let rows = |n| {
                let nested = format!("{}1{}", open.repeat(n), close.repeat(n));
                crate::ast_diff::python_rows(&nested).unwrap().len()
            };
            assert_eq!((rows(most) > 1, rows(most + 1)), (true, 1), "{open}");
        }
        for code in [
            "\u{301}a = 1",
            "[a, b for c]",
            "{a, b for c}",
            "{**a for b}",
            "1orb",
            "x = (",
            "a)",
            "(a]",
            "f() = 1",
            "None = 1",
            "a == not b",
            "f(a=1, b)",
            "f(x for x in y, 1)",
            "def f(a=1, b): pass",
            "lambda *: a",
            "del *a",
            "x := 1",
            "if a:\nb",
            "if a:\n\tb\n        c",
            "if x:\n  a\n b",
            "  x",
            "0777",
            "1__0",
            "1.real",
            "'a' b'b'",
            "'\\x4'",
            "b'é'",
            "'abc",
            "f'{a'",
            "f'}'",
            "f'{}'",
            "f'{a!x}'",
            "f'{lambda x:1}'",
            "[*a for a in b]",
            "a <> b",
            "x\0",
            "print x",
            "class A(x for x in y): pass",
            "match *a:\n case b: pass",
            "match a:\n case {**_}: pass",
            "'\\N{}'",
            "'\0'",
            "else = 1",
            "\\\n",
        ] {
            assert!(matches!(parse(code), Err(Fault::Syntax(..))), "{code}");
        }

        // The outcome at each limit and just past it: a tree, a syntax fault or a refusal.
        let indents = |n: usize| {
            let ifs: String = (0..n)
                .map(|i| format!("{}if a:\n", " ".repeat(i)))
                .collect();
            format!("{ifs}{}b", " ".repeat(n))
        };
        let specs = |n: usize| format!("f'{}{}'", "{a:".repeat(n), "}".repeat(n));
        for (label, code, want) in [
            ("99 indents", indents(99), "tree"),
            ("100 indents", indents(100), "syntax"),
            ("3 specs", specs(3), "tree"),
            ("4 specs", specs(4), "syntax"),
            ("4300 digits", "1".repeat(4300), "tree"),
            ("4301 digits", "1".repeat(4301), "syntax"),
            (
                "4300 digits from hex",
                format!("0x{}", "f".repeat(3571)),
                "tree",
            ),
            (
                "4301 digits from hex",
                format!("0x1{}", "f".repeat(3571)),
                "refused",
            ),
        ] {
            let got = match parse(&code) {
                Ok(_) => "tree",
                Err(Fault::Syntax(..)) => "syntax",
                Err(Fault::Refused(_)) => "refused",
            };
            assert_eq!(got, want, "{label}");
        }

        // Two broken versions compare equal when Python gives both the same report, so what the reports tell
        // apart must match, not their words.
        let fault = |code: &str| match parse(code) {
            Err(Fault::Syntax(why, line)) => (why, line),
            _ => panic!("{code} is valid"),
        };
        assert_eq!(fault("a\nb\nc = = d").1, 3);
        for (one, other) in [
            ("x y", "print = = 2"),
            ("a $ b", "a ? b"),
            ("  x", "    y = 1"),
            ("if a:\n    b\n  c d", "if a:\n  b\n e"),
            ("'''a", "'''a\n"),
            ("'k': 1,", "2: 3"),
            ("a, b: int", "(c, d): int"),
            ("f(a b)", "[1 2, 3]"),
            ("if x\n  y", "while z\n"),
            ("a = [", "a*b = ["),
            ("def f(\n a: b,", "x f(\n a: b,"),
            ("'r': x,", "'r': x*,"),
            ("'a': 1,\n'b': 'c',", "'a': 1,\n'b': '\\u04*',"),
            ("a\0", "\n\nb c\0"),
            ("for 1 in b: c", "with a as 1: c"),
            ("with (a as b)", "try a"),
            ("(a[])", "(a b)"),
            ("print for", "x y"),
            ("print[]", "print x"),
            ("a{b c d}", "(a b)"),
            ("a.b{c = 1", "a{"),
            ("a, b c = 1", "f((x = 1))"),
            ("match a = b", "f((x = 1))"),
            ("yield a = b", "yield a, b = c"),
            ("x if a b", "x if a"),
            ("f(a=1, print b)", "print -1 = 2"),
            ("f(a=1, b,\n c)", "f(a=1,\nb)"),
            ("f(*(a b))", "f(*)"),
            ("def f() -> a[b c]: d", "(a b)"),
            ("'a': {\n1: 2==}", "x y"),
            ("[a, b for c]", "{**a for b}"),
            ("a[b for c]", "[a for b]"),
            ("a b() { c\\d }", "a = 1 \\ 2"),
        ] {
            assert_eq!(fault(one), fault(other), "{one} / {other}");
        }
        for part in [
            "print ",
            "f(*a=",
            "(*a=(",
            "x[] = ",
            "a := ",
            "f'{a b",
            "f(**a=(b c)(",
        ] {
            let rows = crate::ast_diff::python_rows(&part.repeat(20_000));
            assert!(rows.is_ok_and(|rows| rows.len() == 1), "{part}");
        }
        for (one, other) in [
            ("x y", "\nx y"),
            ("x y", "print y"),
            ("x y", "(x y)"),
            ("a b", "a b c \\ d"),
            ("a)", "a]"),
            ("f(a, (", "g(["),
            ("if a:\nb", "while a:\nb"),
            ("'''a", "'''a\n\n"),
            ("if a = 1: b", "if a.b = 1: b"),
            ("0x", "0b"),
            ("a*b = [1]", "a = ["),
            ("\u{20ac}", "\u{a3}"),
            ("r: X = [", "r: U=c = ["),
            ("del f()", "del 1"),
            ("f(**a, b)", "f(a=1, b)"),
            ("a() += 1", "1 += 1"),
            ("0b2", "0b"),
            ("f'{a!}'", "f'{a!x}'"),
            ("'\\x4'", "'a\\x4'"),
            ("a <> b", "a < > b"),
        ] {
            assert_ne!(fault(one), fault(other), "{one} / {other}");
        }
    }
}
