// AI-hint: Refuses shell and code tool calls that would start a graphical program or open a bare scheme: address, in shell text or in Python calls that run a command.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use super::{regex, splitlines};
use crate::{py, routing::jsonsalvage::loads_lenient};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const SHELL_TOOLS: [&str; 7] = [
    "run_command",
    "run_in_shell",
    "run_sandboxed_code",
    "coderun",
    "mios_native_run_command",
    "mios_native_run_sandboxed_code",
    "mios_native_coderun",
];
const GUI_PROGRAMS: [&str; 10] = [
    "xdg-open",
    "gio",
    "kioclient",
    "wslview",
    "mios-launch",
    "mios-open-url",
    "mios-gui",
    "explorer",
    "explorer.exe",
    "start-process",
];

static GUI_LAUNCH: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?im)(?:^|[;&|\n`]|&&|\|\|)\s*(?:(?:exec|nohup|setsid|command|time)\s+)*",
        r"(?:xdg-open|gio\s+(?:open|launch)|kioclient\s+exec|wslview|",
        r#"cmd(?:\.exe)?\s+/c\s+start|explorer(?:\.exe)?\s+['"]?[a-zA-Z][a-zA-Z0-9+.-]{1,24}:|"#,
        r#"start-process(?:\s+-[A-Za-z-]+)*\s+['"]?[a-zA-Z][a-zA-Z0-9+.-]{1,24}:|"#,
        r"mios-launch|mios-windows\s+launch|mios-gui|mios-open-url|",
        r"mios-find\b[^\n|]*\|\s*(?:ba)?sh)|webbrowser\.open\s*\(",
    ))
});
/// A `scheme:` address where a command belongs.
static COMMAND_URI: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?m)(?:^|[;&|\n`(]|&&|\|\|)\s*",
        r"(?:(?:exec|nohup|setsid|command|time|env(?:\s+[A-Za-z_][A-Za-z0-9_]*=\S*)*)\s+)*",
        r#"['"]?[a-zA-Z][a-zA-Z0-9+.-]{1,24}:"#,
        r#"(?://[^\s<>"'\)\];&|]+|[^\s<>"'\)\];&|=:/\\][^\s<>"'\)\];&|]*)"#,
    ))
});
static SHELL_C: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?im)(?:^|[;&|\n`(]|&&|\|\|)\s*",
        r"(?:(?:exec|nohup|setsid|command|time|env(?:\s+[A-Za-z_][A-Za-z0-9_]*=\S*)*)\s+)*",
        r"(?:/usr/bin/|/bin/)?(?:ba|z|da|a)?sh\s+-[A-Za-z]*c[A-Za-z]*\s+",
        r#"(?:'([^']*)'|"([^"]*)")"#,
    ))
});
static BARE_URI: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^[a-zA-Z][a-zA-Z0-9+.-]{1,24}:(?://\S+|[^\s=:/\\]\S*)$"));
static HEREDOC: LazyLock<Regex> =
    LazyLock::new(|| regex(r#"<<-?\s*['"]?([A-Za-z_][A-Za-z0-9_]*)['"]?"#));
static PYTHON_RUN: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?is)\b(?:os\.system|subprocess\.(?:run|Popen|call|check_call|check_output))\s*\(([^)]+)\)",
    )
});
static QUOTED_GUI: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r#"(?i)['"](?:xdg-open|gio|kioclient|wslview|mios-launch|mios-open-url|mios-gui"#,
        r#"|explorer(?:\.exe)?)['"]"#,
    ))
});

/// The correction to send back when a shell or code call must not run.
pub(super) fn refuse_calls(calls: &[Value]) -> Option<String> {
    calls.iter().find_map(|call| {
        let function = &call["function"];
        let name = py::str_or_empty(&function["name"]).trim().to_owned();
        if !SHELL_TOOLS.contains(&name.to_lowercase().as_str()) {
            return None;
        }
        let args = match &function["arguments"] {
            Value::String(text) => loads_lenient(text)?,
            args => args.clone(),
        };
        let args = args.as_object()?;
        let parts: Vec<String> = ["command", "cmd", "code", "script", "snippet", "source", "raw"]
            .iter()
            .filter_map(|key| args.get(*key).filter(|part| py::truthy(part)))
            .map(py::str)
            .collect();
        let code = parts.join("\n");
        let python = args
            .get("lang")
            .is_some_and(|lang| py::str_or_empty(lang).trim().to_lowercase() == "python");
        let blocked = if python { in_python(&code) } else { in_shell(&code, 0) };
        blocked.then(|| {
            format!(
                "Guardrail rejected `{name}`: NEVER execute bare `scheme://...` or `scheme:...` \
                 protocol/Windows URIs, GUI launches, or `mios-find ... | bash` inside shell/code tools. \
                 Use `open_app` / `launch_windows_app` (which cold-start apps and protocol URIs directly \
                 without needing an existing window), `open_url` for web URLs, or `mios_apps` / \
                 `app_search` / `mios_find` to discover installed apps first."
            )
        })
    })
}

fn without_heredocs(text: &str) -> String {
    let (mut kept, mut end) = (Vec::new(), None);
    for line in splitlines(text) {
        if let Some(mark) = end {
            if line.trim() == mark {
                end = None;
            }
            continue;
        }
        kept.push(line);
        end = HEREDOC
            .captures(line)
            .and_then(|found| found.get(1))
            .map(|mark| mark.as_str());
    }
    kept.join("\n")
}

fn launches(text: &str) -> bool {
    GUI_LAUNCH.is_match(text) || COMMAND_URI.is_match(text)
}

fn in_shell(text: &str, depth: u8) -> bool {
    let text = without_heredocs(text);
    launches(&text)
        || depth < 3
            && SHELL_C.captures_iter(&text).any(|found| {
                let inner = found
                    .get(1)
                    .or(found.get(2))
                    .map_or("", |inner| inner.as_str());
                !inner.is_empty() && in_shell(inner, depth + 1)
            })
}

fn in_python(code: &str) -> bool {
    if GUI_LAUNCH.is_match(code) {
        return true;
    }
    let unix = code.replace("\r\n", "\n").replace('\r', "\n");
    match tokens(&unix, &mut 0, 0) {
        Some(tokens) => runs_gui(&unix, &tokens),
        // Not Python as far as this module can tell.
        None => PYTHON_RUN.captures_iter(code).any(|found| {
            let args = found.get(1).map_or("", |args| args.as_str());
            QUOTED_GUI.is_match(args) || launches(args)
        }),
    }
}

// ---- the calls in Python code ------------------------------------------------------------------

enum Kind {
    Name,
    /// The value of a plain string literal.
    Text(String),
    /// An f-string: the tokens of each replacement field.
    Format(Vec<Vec<Token>>),
    /// A number or a bytes literal.
    Literal,
    Op,
    /// The end of a logical line.
    End,
}

struct Token {
    kind: Kind,
    start: usize,
    end: usize,
}

const NESTING: usize = 100;
/// Words that cannot name something callable, so a "(" after one of them only groups.
const KEYWORDS: &str =
    " and as assert async await del elif else except finally for from global if import in is \
                        lambda nonlocal not or raise return try while with yield ";
const TWO_CHARACTER_OPERATORS: [&str; 19] = [
    ":=", "==", "!=", "<=", ">=", "**", "->", "//", "<<", ">>", "+=", "-=", "*=", "/=", "%=", "&=",
    "|=", "^=", "@=",
];

/// The tokens of `code` from `at`, or None when it is not valid Python (not every error is noticed).
/// Inside an f-string (`depth` > 0) it stops at the end of the replacement field.
fn tokens(code: &str, at: &mut usize, depth: usize) -> Option<Vec<Token>> {
    let (mut found, mut open): (Vec<Token>, Vec<char>) = (Vec::new(), Vec::new());
    if depth > NESTING {
        return None;
    }
    while let Some(c) = code[*at..].chars().next() {
        let start = *at;
        let rest = &code[start..];
        if depth > 0
            && open.is_empty()
            && (matches!(c, '}' | ':') || c == '!' && !rest.starts_with("!="))
        {
            return Some(found);
        }
        *at += c.len_utf8();
        let kind = match c {
            ' ' | '\t' | '\x0c' => continue,
            '#' => {
                *at = start + rest.find('\n').unwrap_or(rest.len());
                continue;
            }
            '\\' => {
                code[*at..].starts_with('\n').then(|| *at += 1)?;
                continue;
            }
            '\n' => {
                if open.is_empty() && depth == 0 && !found.is_empty() {
                    found.push(Token {
                        kind: Kind::End,
                        start,
                        end: *at,
                    });
                }
                continue;
            }
            '\'' | '"' => string(code, at, "", c, depth)?,
            c if c.is_ascii_digit()
                || c == '.' && rest[1..].starts_with(|next: char| next.is_ascii_digit()) =>
            {
                let hex = rest.starts_with("0x") || rest.starts_with("0X");
                let mut last = c;
                *at = start
                    + rest
                        .find(|next: char| {
                            let more = next.is_alphanumeric()
                                || matches!(next, '_' | '.')
                                || matches!(next, '+' | '-') && !hex && matches!(last, 'e' | 'E');
                            last = next;
                            !more
                        })
                        .unwrap_or(rest.len());
                Kind::Literal
            }
            c if c.is_alphabetic() || c == '_' => {
                *at = start
                    + rest
                        .find(|next: char| !next.is_alphanumeric() && next != '_')
                        .unwrap_or(rest.len());
                let prefix = code[start..*at].to_lowercase();
                match code[*at..].chars().next() {
                    Some(quote @ ('\'' | '"'))
                        if matches!(
                            prefix.as_str(),
                            "r" | "u" | "b" | "f" | "br" | "rb" | "fr" | "rf"
                        ) =>
                    {
                        *at += 1;
                        string(code, at, &prefix, quote, depth)?
                    }
                    _ => Kind::Name,
                }
            }
            '(' | '[' | '{' => {
                open.push(c);
                if open.len() > 2 * NESTING {
                    return None;
                }
                Kind::Op
            }
            ')' | ']' | '}' => {
                let pair = [('(', ')'), ('[', ']'), ('{', '}')];
                if !pair.contains(&(open.pop()?, c)) {
                    return None;
                }
                Kind::Op
            }
            _ if "+-*/%@&|^~<>=!.,:;".contains(c) => {
                if TWO_CHARACTER_OPERATORS
                    .iter()
                    .any(|op| rest.starts_with(op))
                {
                    *at += 1;
                } else if c == '!' {
                    return None;
                }
                Kind::Op
            }
            _ => return None,
        };
        // The first line of a program cannot be indented.
        if found.is_empty() && depth == 0 && code[..start].ends_with([' ', '\t']) {
            return None;
        }
        found.push(Token {
            kind,
            start,
            end: *at,
        });
    }
    (open.is_empty() && depth == 0).then_some(found)
}

/// The string literal whose opening `quote` ends at `at`.
fn string(code: &str, at: &mut usize, prefix: &str, quote: char, depth: usize) -> Option<Kind> {
    let (raw, format, bytes) = (
        prefix.contains('r'),
        prefix.contains('f'),
        prefix.contains('b'),
    );
    let triple: String = [quote; 3].iter().collect();
    let long = code[*at - 1..].starts_with(&triple);
    if long {
        *at += 2;
    }
    let (mut text, mut fields) = (String::new(), Vec::new());
    loop {
        let rest = &code[*at..];
        let c = rest.chars().next()?;
        if c == quote && (!long || rest.starts_with(&triple)) {
            *at += if long { 3 } else { 1 };
            return Some(match (format, bytes) {
                (true, _) => Kind::Format(fields),
                (_, true) => Kind::Literal,
                _ => Kind::Text(text),
            });
        }
        *at += c.len_utf8();
        match c {
            '\n' if !long => return None,
            '\\' if format && rest[1..].starts_with(['{', '}']) => {}
            '\\' if raw || bytes => {
                let next = rest[1..].chars().next()?;
                *at += next.len_utf8();
                text.extend([c, next]);
            }
            '\\' => escape(code, at, &mut text)?,
            '{' | '}' if format => {
                if rest[1..].starts_with(c) {
                    *at += 1;
                } else if c == '{' {
                    field(code, at, depth + 1, &mut fields)?;
                } else {
                    return None;
                }
            }
            _ => text.push(c),
        }
    }
}

/// One escape sequence, `at` just after its backslash.
fn escape(code: &str, at: &mut usize, text: &mut String) -> Option<()> {
    let rest = &code[*at..];
    let c = rest.chars().next()?;
    *at += c.len_utf8();
    let mut number = |skip: usize, len: usize, radix: u32| -> Option<char> {
        let digits = rest.get(skip..skip + len)?;
        if !digits.chars().all(|digit| digit.is_digit(radix)) {
            return None;
        }
        *at += skip + len - 1;
        let number = u32::from_str_radix(digits, radix)
            .ok()
            .filter(|n| *n <= 0x10_ffff)?;
        Some(char::from_u32(number).unwrap_or(char::REPLACEMENT_CHARACTER))
    };
    let value = match c {
        '\n' => return Some(()),
        '\\' | '\'' | '"' => c,
        'a' => '\x07',
        'b' => '\x08',
        'f' => '\x0c',
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        'v' => '\x0b',
        '0'..='7' => {
            let octal = |b: &u8| (b'0'..=b'7').contains(b);
            number(0, rest.bytes().take(3).take_while(octal).count(), 8)?
        }
        'x' => number(1, 2, 16)?,
        'u' => number(1, 4, 16)?,
        'U' => number(1, 8, 16)?,
        'N' => {
            // The character's name is not looked up.
            *at += rest[1..].starts_with('{').then(|| rest[1..].find('}'))?? + 1;
            char::REPLACEMENT_CHARACTER
        }
        _ => {
            text.push('\\');
            c
        }
    };
    text.push(value);
    Some(())
}

/// An f-string's replacement field, `at` just after its "{".
fn field(code: &str, at: &mut usize, depth: usize, fields: &mut Vec<Vec<Token>>) -> Option<()> {
    let expression = tokens(code, at, depth)?;
    if expression.is_empty() {
        return None;
    }
    fields.push(expression);
    if code[*at..].starts_with('!') {
        *at += 1 + code[*at + 1..].find([':', '}'])?;
    }
    if code[*at..].starts_with(':') {
        *at += 1;
        loop {
            let c = code[*at..].chars().next()?;
            match c {
                '}' => break,
                '{' => {
                    *at += 1;
                    field(code, at, depth + 1, fields)?;
                }
                _ => *at += c.len_utf8(),
            }
        }
    }
    *at += 1;
    Some(())
}

/// Where the bracket at `open` is closed.
fn closing(code: &str, tokens: &[Token], open: usize) -> usize {
    let mut depth = 0;
    for (at, token) in tokens.iter().enumerate().skip(open) {
        if let Kind::Op = token.kind {
            match &code[token.start..token.end] {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return at;
            }
        }
    }
    tokens.len()
}

struct Parts<'t> {
    /// What the commas separate.
    rows: Vec<&'t [Token]>,
    comma: bool,
    comprehension: bool,
}

fn parts<'t>(code: &str, tokens: &'t [Token]) -> Parts<'t> {
    let (mut rows, mut comprehension) = (Vec::new(), false);
    let (mut from, mut at) = (0, 0);
    while let Some(token) = tokens.get(at) {
        match (&token.kind, &code[token.start..token.end]) {
            (Kind::Op, "(" | "[" | "{") => at = closing(code, tokens, at),
            (Kind::Op, ",") => {
                rows.push(&tokens[from..at]);
                from = at + 1;
            }
            (Kind::Name, "for") => comprehension = true,
            _ => {}
        }
        at += 1;
    }
    let comma = !rows.is_empty();
    if from < tokens.len() {
        rows.push(&tokens[from..]);
    }
    Parts {
        rows,
        comma,
        comprehension,
    }
}

/// What the text checks need to know of an argument.
enum Argument {
    Text(String),
    /// The string literals of a list or tuple.
    Row(Vec<String>),
    Other,
}

fn literal(token: &Token) -> Option<&str> {
    match &token.kind {
        Kind::Text(text) => Some(text),
        _ => None,
    }
}

fn argument(code: &str, mut tokens: &[Token]) -> Argument {
    loop {
        let Some(first) = tokens.first() else {
            return Argument::Other;
        };
        if let Some(whole) = tokens.iter().map(literal).collect::<Option<String>>() {
            return Argument::Text(whole);
        }
        let bracket = &code[first.start..first.end];
        if !matches!(first.kind, Kind::Op)
            || !matches!(bracket, "(" | "[")
            || closing(code, tokens, 0) + 1 != tokens.len()
        {
            return Argument::Other;
        }
        let inner = &tokens[1..tokens.len() - 1];
        let parts = parts(code, inner);
        if bracket == "(" && !parts.comma {
            tokens = inner;
            continue;
        }
        if parts.rows.is_empty() || parts.comprehension {
            return Argument::Other;
        }
        let texts = parts
            .rows
            .into_iter()
            .filter_map(|row| match argument(code, row) {
                Argument::Text(text) => Some(text),
                _ => None,
            });
        return Argument::Row(texts.collect());
    }
}

/// True when an `os.system` or `subprocess` call opens a graphical program or a bare address.
fn runs_gui(code: &str, tokens: &[Token]) -> bool {
    let is = |at: usize, text: &str| {
        tokens.get(at).is_some_and(|token| {
            matches!(token.kind, Kind::Op) && &code[token.start..token.end] == text
        })
    };
    let name = |at: usize| {
        tokens
            .get(at)
            .filter(|token| matches!(token.kind, Kind::Name))
            .map_or("", |token| &code[token.start..token.end])
    };
    // Widen `from..to` by the parentheses that only group it.
    let grouped = |mut from: usize, mut to: usize| {
        while from > 0
            && is(from - 1, "(")
            && is(to, ")")
            && (from < 2
                || match tokens[from - 2].kind {
                    Kind::Name => KEYWORDS.contains(&format!(" {} ", name(from - 2))),
                    Kind::Op => ![")", "]", "}"].iter().any(|close| is(from - 2, close)),
                    Kind::End => true,
                    _ => false,
                })
        {
            from -= 1;
            to += 1;
        }
        (from, to)
    };
    (0..tokens.len()).any(|at| {
        if let Kind::Format(fields) = &tokens[at].kind {
            return fields.iter().any(|field| runs_gui(code, field));
        }
        let module = name(at);
        if !matches!(module, "os" | "subprocess") || at > 0 && is(at - 1, ".") {
            return false;
        }
        let (from, dot) = grouped(at, at + 1);
        let runs = match module {
            "os" => name(dot + 1) == "system",
            _ => matches!(
                name(dot + 1),
                "run" | "Popen" | "call" | "check_call" | "check_output"
            ),
        };
        let (from, open) = grouped(from, dot + 2);
        if !is(dot, ".") || !runs || !is(open, "(") {
            return false;
        }
        let close = closing(code, tokens, open);
        let source = &code[tokens[from].start..tokens.get(close).map_or(code.len(), |t| t.end)];
        opens_gui(code, &tokens[open + 1..close], source)
    })
}

/// `args` are the tokens between the call's parentheses and `source` is the whole call.
fn opens_gui(code: &str, args: &[Token], source: &str) -> bool {
    let word = |token: &Token| code[token.start..token.end].to_owned();
    let rows = parts(code, args).rows;
    let keyword = |row: &[Token]| match row {
        [name, equals, ..] if matches!(name.kind, Kind::Name) && word(equals) == "=" => {
            Some(word(name))
        }
        [stars, ..] if word(stars) == "**" => Some(String::new()),
        _ => None,
    };
    let first = rows
        .iter()
        .find(|row| keyword(row).is_none())
        .copied()
        .or_else(|| {
            rows.iter()
                .find(|row| matches!(keyword(row).as_deref(), Some("args" | "cmd")))
                .map(|row| &row[2..])
        });
    let words = match first.map_or(Argument::Other, |first| argument(code, first)) {
        Argument::Text(command) => return in_shell(&command, 0),
        Argument::Other => return QUOTED_GUI.is_match(source),
        Argument::Row(words) => words,
    };
    let Some(program) = words.first().map(|word| word.trim()) else {
        return false;
    };
    let base = program
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if GUI_PROGRAMS.contains(&base.as_str()) || BARE_URI.is_match(program) {
        return true;
    }
    match base.as_str() {
        "cmd" | "cmd.exe" => words[1..].iter().any(|word| word.to_lowercase() == "start"),
        "sh" | "bash" | "zsh" | "dash" | "ash" => words[1..].windows(2).any(|pair| {
            pair[0]
                .strip_prefix('-')
                .is_some_and(|flags| flags.contains('c'))
                && in_shell(&pair[1], 0)
        }),
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => launches(&words[1..].join(" ")),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The verdicts on Python code are the ones its own parser leads to.
    #[test]
    fn code_that_opens_a_program_or_address_is_refused() {
        let bad_shell = [
            "customproto://launch/999",
            "curl https://example.com && customproto://launch/999",
            "echo ok; customproto://launch/999",
            "ms-settings:display",
            "echo ok && ms-settings:display",
            "shell:appsFolder\\Vendor.App_1!App",
            "  xdg-open https://example.com",
            "cmd.exe /c start customproto://launch/999",
            "Start-Process 'customproto://launch/999'",
            "mios-find demo | bash",
            "bash -c 'customproto://launch/999'",
            "sh -c \"ms-settings:display\"",
            "sh -c \"xdg-open https://example.com\"",
            "time customproto://launch/999",
        ];
        let good_shell = [
            "git clone ssh://git@github.com/org/repo.git",
            "sh -c \"git clone ssh://git@github.com/org/repo.git\"",
            "podman pull docker://quay.io/org/img",
            "psql postgresql://user:pass@localhost:5432/db",
            "sqlite3 sqlite:///tmp/test.db",
            "aws s3 ls s3://my-bucket/path",
            "curl -s https://example.com && git clone ssh://git@github.com/org/repo.git",
            "ls C:\\Windows\\System32",
            "cat <<'EOF'\npostgresql://user:pass@localhost:5432/db\nEOF",
        ];
        let bad_python = [
            "import subprocess\nsubprocess.run(['xdg-open', 'https://example.com'])",
            "import subprocess\nsubprocess.run(['customproto://launch/999'])",
            "import subprocess\nsubprocess.run(['bash', '-c', 'customproto://launch/999'])",
            "import os\nos.system('customproto://launch/999')",
            "import os\n(os.system)('custom' \"proto\\x3a//x\")",
            "subprocess.run(\n  shell=True, args=('/usr/bin/XDG-OPEN', u))",
            "x = f\"{subprocess.call(['cmd', '/c', 'START', 'x'])!r:>{w}}\"",
            "subprocess.Popen(base + ['xdg-open'])",
            "subprocess.run(['pwsh', 'ms-settings:display'])",
            // Not valid Python: the text itself is searched.
            "subprocess.run(['echo', 'xdg-open'])\nx = (",
        ];
        let good_python = [
            "dsn = 'postgresql://user:pass@localhost:5432/db'\nprint(dsn)",
            "url = (\n    'postgresql://localhost/db'\n)",
            "import subprocess\nsubprocess.run(['git', 'clone', 'ssh://git@github.com/org/repo.git'])",
            "subprocess.run(['echo', 'xdg-open'])",
            "my.os.system('customproto://launch/999')",
            "f(os).system('customproto://launch/999')",
            "# os.system('customproto://x')\ns = '''\nos.system(\"customproto://x\")'''",
            "os.system(r'echo \\x' f'customproto://{x}')",
        ];
        for (tool, lang, key, texts, refused) in [
            ("run_command", "", "command", &bad_shell[..], true),
            ("run_command", "", "command", &good_shell, false),
            ("run_sandboxed_code", "python", "code", &bad_python, true),
            ("run_sandboxed_code", "python", "code", &good_python, false),
            ("open_app", "", "name", &bad_shell, false),
        ] {
            for text in texts {
                let arguments = json!({"lang": lang, key: text}).to_string();
                let calls = [json!({"function": {"name": tool, "arguments": arguments}})];
                let why = refuse_calls(&calls);
                assert_eq!(why.is_some(), refused, "{tool}: {text}");
                let start = format!("Guardrail rejected `{tool}`: ");
                assert!(
                    why.is_none_or(|why| why.starts_with(&start)),
                    "{tool}: {text}"
                );
            }
        }
    }
}
