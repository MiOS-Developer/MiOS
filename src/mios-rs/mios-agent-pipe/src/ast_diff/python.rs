// AI-hint: The syntax tree of Python source with the node kinds, order and named values of Python's own ast module, so two versions can be compared.
// AI-related: src/mios-rs/mios-agent-pipe/src/ast_diff.rs, usr/lib/mios/agent-pipe/mios_ast_diff.py
use std::{cell::Cell, sync::LazyLock};

use regex::Regex;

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
            Some('\n') => "unexpected end after a line continuation",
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
                let Some((opened, _)) = self.brackets.pop() else {
                    return self.fail(&format!("unmatched '{c}'"));
                };
                if !matches!((opened, c), ('(', ')') | ('[', ']') | ('{', '}')) {
                    return self.fail(&format!("'{c}' does not match '{opened}'"));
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
            if !self.digits(radix) {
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
            && !["and", "else", "for", "if", "in", "is", "or", "not"]
                .iter()
                .any(|word| self.sees(word))
        {
            let kind = if imaginary { 0 } else { radix };
            return self.fail(&format!("invalid number of radix {kind}"));
        }
        let value = if imaginary || !whole {
            let number: f64 = text.trim_end_matches(['j', 'J']).parse().unwrap_or(0.0);
            format!("{}{}", float_repr(number), if imaginary { "j" } else { "" })
        } else if radix == 10 {
            if digits.len() > MAX_DIGITS {
                return self.fail("the number has too many digits");
            }
            if digits.is_empty() { "0" } else { digits }.to_owned()
        } else {
            decimal(&text[2..], radix)?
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
            self.push(T::FormatStart { template }, start);
            let outer = (std::mem::take(&mut self.specs), self.literal);
            self.literal = start;
            self.format_text(quote, false)?;
            (self.specs, self.literal) = outer;
            let at = self.at;
            self.at += if triple { 3 } else { 1 };
            self.push(T::FormatEnd, at);
            return Ok(());
        }
        let body = self.at;
        while !self.closes(quote) {
            match self.peek(0) {
                None if triple => return self.unterminated(start),
                None => return self.fail("unterminated string literal"),
                Some('\n') if !triple => return self.fail("unterminated string literal"),
                Some('\\') => self.at += 2,
                Some(_) => self.at += 1,
            }
        }
        let text = self.decode(&self.src[body..self.at], quote)?;
        self.at += if triple { 3 } else { 1 };
        let bytes = quote.bytes;
        self.push(T::Text { bytes, text }, start);
        Ok(())
    }

    fn unterminated<X>(&self, start: usize) -> Out<X> {
        let end = line_of(&self.src, self.src.len().saturating_sub(1));
        let why = format!("unterminated triple-quoted string literal up to line {end}");
        Err(syntax(&self.src, start, &why))
    }

    fn closes(&self, quote: Quote) -> bool {
        (0..if quote.triple { 3 } else { 1 }).all(|i| self.peek(i) == Some(quote.mark))
    }

    /// The text and fields of a formatted literal up to its closing quote, or of a format
    /// specification up to its closing brace; neither end is passed.
    fn format_text(&mut self, quote: Quote, spec: bool) -> Out<()> {
        let mut held: Vec<char> = Vec::new();
        loop {
            let start = self.at;
            let closed = self.closes(quote);
            let c = self.peek(0);
            match c {
                None if quote.triple => return self.unterminated(self.literal),
                None => return self.fail("unterminated string literal"),
                Some(_) if closed && spec => return self.fail("expecting '}'"),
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
                    return self.fail("unterminated string literal");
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
                        let text = self.decode(&held, quote)?;
                        held.clear();
                        self.push(T::FormatText(text), start);
                    }
                    if c != '{' || closed {
                        return Ok(());
                    }
                    self.field(quote)?;
                }
            }
        }
    }

    fn field(&mut self, quote: Quote) -> Out<()> {
        if self.specs >= MAX_SPECS {
            return self.fail("expressions nested too deeply");
        }
        self.token()?;
        let base = self.brackets.len();
        loop {
            self.space()?;
            let at = self.at;
            match self.peek(0) {
                None => return self.fail("'{' was never closed"),
                Some('}') if self.brackets.len() == base => return self.token(),
                Some(':') if self.brackets.len() == base => {
                    self.at += 1;
                    self.push(T::Op(":"), at);
                    self.specs += 1;
                    self.format_text(quote, true)?;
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

    /// The text a literal stands for, written so that two literals are equal exactly when their values are.
    fn decode(&self, body: &[char], quote: Quote) -> Out<String> {
        let mut out = String::new();
        if quote.bytes && !body.iter().all(char::is_ascii) {
            return self.fail("bytes can only contain ASCII literal characters");
        }
        let mut at = 0;
        while let Some(&c) = body.get(at) {
            at += 1;
            if c != '\\' || quote.raw {
                plain(&mut out, c);
                continue;
            }
            let Some(&mark) = body.get(at) else {
                return self.fail("unterminated string literal");
            };
            at += 1;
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
                        return self.fail("malformed character escape");
                    };
                    at += n;
                    code
                }
                'N' if !quote.bytes => {
                    let end = body[at..].iter().position(|c| *c == '}');
                    let (Some('{'), Some(end)) = (body.get(at), end) else {
                        return self.fail("malformed character name");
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
}

fn plain(out: &mut String, c: char) {
    if matches!(c, '\\' | '\'') {
        out.push('\\');
    }
    out.push(c);
}

fn line_of(src: &[char], at: usize) -> usize {
    let before = &src[..at.min(src.len())];
    1 + before.iter().filter(|c| **c == '\n').count()
}

fn syntax(src: &[char], at: usize, why: &str) -> Fault {
    Fault::Syntax(why.to_owned(), line_of(src, at))
}

/// Digits of a power-of-two radix as decimal text.
fn decimal(digits: &str, radix: u32) -> Out<String> {
    const LIMB: u64 = 1_000_000_000;
    let long = Fault::Refused("the number has too many digits");
    let digits = digits.trim_start_matches('0');
    if digits.len() > MAX_DIGITS * 4 {
        return Err(long);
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
        return Err(long);
    }
    Ok(text)
}

// ---- grammar --------------------------------------------------------------------------

const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

pub fn parse(code: &str) -> Out<Node> {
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
        compared: usize::MAX,
    };
    match parser.module() {
        Err(Fault::Syntax(why, line)) => Err(parser.explained(why, line, broken, unclosed)),
        done => done,
    }
}

const GENERIC: &str = "invalid syntax";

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
    /// Where the last expression began that could have been `name := value`.
    compared: usize,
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
                    if let Some(better) = self.specific(last) {
                        (why, line) = better;
                    }
                    // Looking for a better report can run into the broken text itself.
                    reached = self.tokens[self.furthest.get()].what.clone();
                }
            }
        }
        // These Python reports only where the grammar gets to them.
        let near = ["line continuation", "indentation"];
        let broken = broken
            .filter(|(why, _)| reached == T::Broken || !near.iter().any(|text| why.contains(text)));
        let open =
            unclosed.filter(|(_, at)| reached == T::Broken || self.line(self.furthest.get()) > *at);
        match broken.or(open) {
            Some((why, line)) => Fault::Syntax(why, line),
            None => Fault::Syntax(why, line),
        }
    }

    /// What Python says where an expression ended before `last` and that token cannot follow it.
    fn specific(&mut self, last: usize) -> Option<(String, usize)> {
        let (start, end) = self.ended;
        if end != last || start == end {
            return None;
        }
        let line = self.line(start);
        let single = end == start + 1;
        let read = |parser: &mut Self, from: usize, rule: fn(&mut Self) -> Out<Node>| {
            parser.at = from;
            rule(parser).is_ok().then_some(parser.at)
        };
        if self.tokens[last].what == T::Op("=") {
            self.at = start;
            let target = self.operators(5).ok()?;
            let word = target.value.as_deref().unwrap_or_default();
            let fits = self.at == last
                && self.compared == start
                && !matches!(target.kind, "List" | "Tuple" | "GeneratorExp")
                && !(target.kind == "Constant" && matches!(word, "True" | "False" | "None"));
            let next = read(self, last + 1, |p| p.operators(5))?;
            let more = matches!(self.tokens[next].what, T::Op("=" | ":="));
            let kind = target.kind;
            return (fits && !more).then(|| (format!("'=' where '==' may be meant: {kind}"), line));
        }
        if let (true, T::Name(word)) = (single, &self.tokens[start].what) {
            if matches!(word.as_str(), "print" | "exec") {
                let why = format!("missing parentheses in call to '{word}'");
                if read(self, last, |p| p.items(false)).is_some() {
                    return Some((why, line));
                }
            }
        }
        if let T::Name(word) = &self.tokens[start].what {
            let soft = matches!(word.as_str(), "match" | "case" | "type" | "_");
            if soft
                || matches!(
                    self.tokens[start + 1].what,
                    T::Text { .. } | T::FormatStart { .. }
                )
            {
                return None;
            }
        }
        // After a bare name Python tries the next one the same way, which can run into broken text.
        let mut from = start;
        while matches!(self.tokens[from].what, T::Name(_)) && from + 1 < self.tokens.len() {
            match read(self, from + 1, |p| p.items(false)) {
                Some(next) if next == from + 2 => from += 1,
                _ => break,
            }
        }
        let after = read(self, last, Self::expression)?;
        let depth = self.tokens[..after]
            .iter()
            .fold(0, |depth, token| match token.what {
                T::Op("(" | "[" | "{") => depth + 1,
                T::Op(")" | "]" | "}") => depth - 1,
                _ => depth,
            });
        (depth > 0).then(|| ("a comma may be missing".into(), line))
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
        Ok(name)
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
        let mut kids = vec![self.targets()?];
        self.want_word("in")?;
        kids.push(self.items(false)?);
        kids.extend(self.block(head)?);
        kids.extend(self.otherwise()?);
        node(kind, kids)
    }

    fn with(&mut self, kind: &'static str) -> Out<Node> {
        self.skip(1);
        let start = self.at;
        let mut kids = match self.with_items(true) {
            Ok(items) if self.is(":") => items,
            _ => {
                self.at = start;
                self.with_items(false)?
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
                let mut target = self.starred_or(5)?;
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
            let mut handler = Vec::new();
            if grouped || !self.is(":") {
                let mut kinds = vec![self.expression()?];
                while self.eat(",") {
                    kinds.push(self.expression()?);
                }
                if kinds.len() > 1 {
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
                self.arguments()?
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
        let types = self.type_params()?;
        if !self.is("(") {
            return self.fail("expected '('");
        }
        self.skip(1);
        let mut kids = vec![self.params(true)?];
        self.want(")")?;
        let arrow = self.at;
        let returns = if self.eat("->") {
            match self.expression() {
                Err(Fault::Syntax(..)) if self.tokens[self.furthest.get()].what != T::Broken => {
                    self.at = arrow;
                    return self.fail("expected ':'");
                }
                read => Some(read?),
            }
        } else {
            None
        };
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
            if self.eat("/") {
                if starred || !first.is_empty() || plain.is_empty() {
                    return self.fail(GENERIC);
                }
                first = std::mem::take(&mut plain);
            } else if self.eat("*") {
                if starred {
                    return self.fail("* argument may appear only once");
                }
                starred = true;
                bare = self.is(",");
                if !bare {
                    many.push(self.param(typed, true)?);
                }
            } else if self.eat("**") {
                rest.push(self.param(typed, false)?);
                self.eat(",");
                break;
            } else {
                let param = self.param(typed, false)?;
                let default = if self.eat("=") {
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
                let mut kids = Vec::new();
                loop {
                    let mut target = self.operators(5)?;
                    self.set_context(&mut target, "Del")?;
                    kids.push(target);
                    if !self.eat(",") || !self.starts_expression() {
                        break;
                    }
                }
                node("Delete", kids)
            }
            "import" => {
                self.skip(1);
                let mut names = Vec::new();
                loop {
                    self.dotted()?;
                    names.push(self.alias()?);
                    if !self.eat(",") {
                        break;
                    }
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
        let wrapped = self.eat("(");
        let mut names = Vec::new();
        loop {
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
        let mut first = self.value()?;
        let single = matches!(first.kind, "Name" | "Attribute" | "Subscript");
        if self.eat(":") {
            if !single {
                if first.kind == "Starred" || first.kind.starts_with("Yield") {
                    self.at -= 1;
                    return self.fail(GENERIC);
                }
                self.expression()?;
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
            if !single {
                return self.fail("illegal expression for augmented assignment");
            }
            self.skip(1);
            self.set_context(&mut first, "Store")?;
            return node("AugAssign", vec![first, leaf(kind), self.value()?]);
        }
        let mut kids = vec![first];
        while self.eat("=") {
            // Python reads the value before it refuses the target, and may find a bracket left open there.
            let target = kids.last_mut().map(|t| self.set_context(t, "Store"));
            let value = self.value();
            target.transpose()?;
            kids.push(value?);
        }
        node(if kids.len() > 1 { "Assign" } else { "Expr" }, kids)
    }

    // match

    /// A match statement, or None when `match` is an ordinary name here.
    fn match_block(&mut self) -> Out<Option<Node>> {
        let start = self.at;
        self.skip(1);
        let subject = self.items(true);
        let heads = self.is(":")
            && self.token(1).what == T::Newline
            && self.token(2).what == T::Indent
            && self.word_at(3, "case");
        let (Ok(subject), true) = (subject, heads) else {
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
        if self.name()? == "_" {
            return self.fail("cannot use '_' as a target");
        }
        node("MatchAs", vec![made])
    }

    fn closed_pattern(&mut self) -> Out<Node> {
        match self.now().clone() {
            T::Number(_) | T::Op("-") => node("MatchValue", vec![self.literal_number()?]),
            T::Text { .. } | T::FormatStart { .. } => node("MatchValue", vec![self.strings()?]),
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
                self.name()?;
                self.eat(",");
                break;
            }
            keys.push(match self.now().clone() {
                T::Number(_) | T::Op("-") => self.literal_number()?,
                T::Text { .. } | T::FormatStart { .. } => self.strings()?,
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
        self.skip(1);
        match self.now().clone() {
            T::Number(imaginary) if imaginary.ends_with('j') && !complex => {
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
            T::Number(_) | T::Text { .. } | T::FormatStart { .. } => true,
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
        let first = self.item(named)?;
        if !self.is(",") {
            return Ok(first);
        }
        placed("Tuple", None, self.more_items(first, named)?)
    }

    fn more_items(&mut self, first: Node, named: bool) -> Out<Vec<Node>> {
        let mut kids = vec![first];
        while self.eat(",") && self.starts_expression() {
            kids.push(self.item(named)?);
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

    /// The targets of a loop, up to its `in`.
    fn targets(&mut self) -> Out<Node> {
        let mut made = self.starred_or(5)?;
        if self.is(",") {
            let mut kids = vec![made];
            while self.eat(",") && !self.is_word("in") {
                kids.push(self.starred_or(5)?);
            }
            made = placed("Tuple", None, kids)?;
        }
        self.set_context(&mut made, "Store")?;
        Ok(made)
    }

    fn set_context(&self, target: &mut Node, context: &'static str) -> Out<()> {
        let Some((last, kids)) = target.kids.split_last_mut() else {
            return self.fail("cannot assign to this expression");
        };
        match target.kind {
            "Name" | "Attribute" | "Subscript" => {}
            "List" | "Tuple" => {
                for kid in kids {
                    self.set_context(kid, context)?;
                }
            }
            "Starred" if context == "Store" => {
                for kid in kids {
                    self.set_context(kid, context)?;
                }
            }
            _ => return self.fail("cannot assign to this expression"),
        }
        last.kind = context;
        Ok(())
    }

    fn named(&mut self) -> Out<Node> {
        if self.name_at(0).is_none() || !self.op_at(1, ":=") {
            self.compared = self.at;
            return self.expression();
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
            let body = self.deeper(Self::expression)?;
            return node("Lambda", vec![params, body]);
        }
        let body = self.operators(1)?;
        self.ended = (start, self.at);
        if !self.eat_word("if") {
            return Ok(body);
        }
        let test = self.operators(1)?;
        if !self.is_word("else") && !self.is(":") {
            let why = "expected 'else' after 'if' expression".to_owned();
            return Err(Fault::Syntax(why, self.line(start)));
        }
        self.want_word("else")?;
        let otherwise = self.deeper(Self::expression)?;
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
                kids.extend(self.arguments()?);
                made = node("Call", kids)?;
            } else if self.eat("[") {
                let index = self.index()?;
                made = placed("Subscript", None, vec![made, index])?;
            } else {
                return Ok(made);
            }
        }
    }

    /// The arguments of a call or class, and its closing bracket.
    fn arguments(&mut self) -> Out<Vec<Node>> {
        let (mut kids, mut keywords) = (Vec::new(), Vec::new());
        let mut unpacked = false;
        while !self.is(")") {
            if self.eat("**") {
                unpacked = true;
                keywords.push(node("keyword", vec![self.expression()?])?);
            } else if self.name_at(0).is_some() && self.op_at(1, "=") {
                self.skip(2);
                keywords.push(node("keyword", vec![self.expression()?])?);
            } else if self.eat("*") {
                if unpacked {
                    return self.fail("iterable unpacking follows keyword unpacking");
                }
                kids.push(placed("Starred", None, vec![self.expression()?])?);
            } else {
                let start = self.at;
                let value = self.named()?;
                if self.is("=") {
                    let why = "an argument cannot contain an assignment".to_owned();
                    return Err(Fault::Syntax(why, self.line(start)));
                }
                if !keywords.is_empty() {
                    return self.fail("positional argument follows keyword argument");
                }
                if self.starts_loop() {
                    let made = self.comprehension("GeneratorExp", vec![value])?;
                    if !kids.is_empty() || !self.is(")") {
                        return self.fail("Generator expression must be parenthesized");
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

    fn index(&mut self) -> Out<Node> {
        let first = self.slice()?;
        if !self.is(",") && first.kind != "Starred" {
            self.want("]")?;
            return Ok(first);
        }
        let mut kids = vec![first];
        while self.eat(",") && !self.is("]") {
            kids.push(self.slice()?);
        }
        self.want("]")?;
        placed("Tuple", None, kids)
    }

    fn slice(&mut self) -> Out<Node> {
        let mut kids = Vec::new();
        if !self.is(":") {
            let first = self.item(true)?;
            if !self.is(":") {
                return Ok(first);
            }
            if matches!(first.kind, "Starred" | "NamedExpr") {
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
            return self.fail("unpacking cannot be used in comprehension");
        }
        while self.starts_loop() {
            self.eat_word("async");
            self.skip(1);
            let mut parts = vec![self.targets()?];
            if !self.is_word("in") {
                return self.fail("'in' expected after for-loop variables");
            }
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
            T::Text { .. } | T::FormatStart { .. } => self.strings(),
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
                    kids = self.more_items(first, true)?;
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
        let made = if self.is_word("yield") {
            self.value()?
        } else {
            let first = self.item(true)?;
            if self.starts_loop() {
                self.comprehension("GeneratorExp", vec![first])?
            } else if self.is(",") {
                placed("Tuple", None, self.more_items(first, true)?)?
            } else if first.kind == "Starred" {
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
            } else {
                let first = self.item(true)?;
                if values.is_empty() && !self.is(":") {
                    break if self.starts_loop() {
                        self.comprehension("SetComp", vec![first])?
                    } else {
                        node("Set", self.more_items(first, true)?)?
                    };
                }
                if matches!(first.kind, "Starred" | "NamedExpr") {
                    return self.fail(GENERIC);
                }
                self.want(":")?;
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
        let mut kids = vec![self.value()?];
        if self.eat("=") {
            // `{x=}` shows the source of the field, without its comments.
            for at in start..self.token(0).at {
                let near = self.comments.partition_point(|(_, end)| *end <= at);
                if !self.comments.get(near).is_some_and(|(from, _)| *from <= at) {
                    plain(text, self.src[at]);
                }
            }
        }
        if self.is("!") {
            let end = self.token(0).end;
            self.skip(1);
            let known = ["s", "r", "a"].iter().any(|word| self.is_word(word));
            if !known || self.token(0).at != end {
                return self.fail("invalid conversion character");
            }
            self.skip(1);
        }
        if self.eat(":") {
            let (mut inner, mut more) = (Vec::new(), String::new());
            self.format_parts(&mut inner, &mut more, template)?;
            flush(&mut inner, &mut more)?;
            kids.push(node("JoinedStr", inner)?);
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
    fn trees_match_the_python_ast_module() {
        for (code, want) in [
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
    fn unusual_but_valid_source_is_read() {
        for code in [
            "a\u{b7}b = 1",
            "e\u{301}t\u{e9} = 1",
            "if a:\n\\\n    b\nc",
            "if a:\n  \\\n      b\n  c",
        ] {
            assert!(parse(code).is_ok(), "{code}");
        }
        assert!(parse("\u{301}a = 1").is_err());
    }

    #[test]
    fn what_python_rejects_is_a_syntax_error() {
        // The parser runs on a thread of its own for the room this takes.
        let nested = format!("{}a{}", "(".repeat(201), ")".repeat(201));
        assert!(matches!(
            crate::ast_diff::python_rows(&nested),
            Ok(rows) if rows.len() == 1
        ));
        for code in [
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
            "else = 1",
            "\\\n",
        ] {
            assert!(matches!(parse(code), Err(Fault::Syntax(..))), "{code}");
        }
        let line = |code| match parse(code) {
            Err(Fault::Syntax(_, line)) => line,
            _ => 0,
        };
        assert_eq!(line("a\nb\nc = = d"), 3);
    }

    /// Two broken versions compare equal when Python gives both the same report, so what the reports tell
    /// apart must match, not their words.
    #[test]
    fn faults_are_told_apart_as_python_tells_them() {
        let fault = |code: &str| match parse(code) {
            Err(Fault::Syntax(why, line)) => (why, line),
            _ => panic!("{code} is valid"),
        };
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
        ] {
            assert_eq!(fault(one), fault(other), "{one} / {other}");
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
        ] {
            assert_ne!(fault(one), fault(other), "{one} / {other}");
        }
    }
}
