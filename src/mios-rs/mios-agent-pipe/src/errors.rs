// AI-hint: The error of a mios.toml value that is missing or malformed, naming its section and key and how to repair it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/errors.py, src/mios-rs/mios-agent-pipe/src/kernel/config.rs
use regex::Regex;
use std::{fmt, ops::Range, sync::LazyLock};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MiosConfigError {
    pub message: String,
    pub section: String,
    pub key: String,
    pub help: String,
    /// The file that sets the value, and its line with the value underlined.
    place: Option<Box<(String, String)>>,
}

/// Words in the name of a setting whose value no message may show.
const SECRET: [&str; 13] = [
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "auth_pass",
    "auth_key",
    "authkey",
    "private_key",
    "passphrase",
    "credential",
    "cookie",
];

/// Where the TOML text `source` gives `key` in the table `[section]` its value, in bytes.
fn locate_key(source: &str, section: &str, key: &str) -> Option<Range<usize>> {
    static HEADER: LazyLock<Regex> = LazyLock::new(|| regex(r"^\[\s*([^\[\]]+?)\s*\]\s*(?:#.*)?$"));
    static VALUE: LazyLock<Regex> = LazyLock::new(|| regex(r#"^(?:"[^"]*"|'[^']*'|[^#]*[^#\s])"#));
    let name = regex::escape(key);
    let set = Regex::new(&format!(r#"^\s*(?:{name}|"{name}")\s*=\s*"#)).ok()?;
    let (mut inside, mut at) = (false, 0);
    for line in source.split_inclusive('\n') {
        if let Some(header) = HEADER.captures(line.trim()) {
            inside = header[1].replace(' ', "") == section;
        } else if let Some(found) = set.find(line).filter(|_| inside) {
            let rest = line[found.end()..].trim_end_matches(['\r', '\n']);
            let length = VALUE.find(rest).map_or(rest.len(), |value| value.end());
            let start = at + found.end();
            return Some(start..start + length);
        }
        at += line.len();
    }
    None
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

impl MiosConfigError {
    pub fn new(message: impl Into<String>, section: &str, key: &str, help: &str) -> Self {
        MiosConfigError {
            message: message.into(),
            section: section.into(),
            key: key.into(),
            help: help.into(),
            place: None,
        }
    }

    /// Says that the file `path`, which reads `source`, sets the value. Only the line of the value is kept.
    pub fn found_in(mut self, path: &str, source: &str) -> Self {
        let excerpt = self.excerpt(source).unwrap_or_default();
        self.place = Some(Box::new((path.into(), excerpt)));
        self
    }

    fn excerpt(&self, source: &str) -> Option<String> {
        let Range { start, end } = locate_key(source, &self.section, &self.key)?;
        let first = source[..start].rfind('\n').map_or(0, |at| at + 1);
        let last = source[end..].find('\n').map_or(source.len(), |at| end + at);
        let (before, after) = (&source[first..start], &source[end..last]);
        let name = format!("{}.{}", self.section, self.key).to_lowercase();
        let value = match SECRET.iter().any(|word| name.contains(word)) {
            true => "\"<redacted>\"",
            false => &source[start..end],
        };
        let number = source[..first].matches('\n').count() + 1;
        let (indent, width) = (before.chars().count(), value.chars().count().max(1));
        Some(format!(
            "\n  = span: bytes {start}..{end}, line {number}\n{number:>4} | {before}{value}{after}\n     | {}{}",
            " ".repeat(indent),
            "^".repeat(width)
        ))
    }
}

impl fmt::Display for MiosConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (path, excerpt) = match self.place.as_deref() {
            Some((path, excerpt)) => (path.as_str(), excerpt.as_str()),
            None => ("mios.toml", ""),
        };
        write!(
            f,
            "error: {}\n  --> {path} [{}]",
            self.message, self.section
        )?;
        if !self.key.is_empty() {
            write!(f, ".{}", self.key)?;
        }
        f.write_str(excerpt)?;
        if !self.help.is_empty() {
            write!(f, "\n  help: {}", self.help)?;
        }
        Ok(())
    }
}

impl std::error::Error for MiosConfigError {}

impl From<MiosConfigError> for String {
    fn from(error: MiosConfigError) -> String {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_names_the_setting_and_its_repair() {
        for (key, help, shown) in [
            (
                "bg",
                "use #RRGGBB",
                "error: not a color\n  --> mios.toml [colors].bg\n  help: use #RRGGBB",
            ),
            ("bg", "", "error: not a color\n  --> mios.toml [colors].bg"),
            ("", "", "error: not a color\n  --> mios.toml [colors]"),
        ] {
            let error = MiosConfigError::new("not a color", "colors", key, help);
            assert_eq!(String::from(error), shown, "{key:?} {help:?}");
        }
        // With the file that sets it, the line is shown, unless it is a secret.
        let source = "# palette caf\u{e9}\n[colors]\nbg = \"#36345\"  # note \u{e9}\n\"fg\"='x'\n  [ ports ] # c\n\
            \tmcp   = oops # n\n[portal]\npassword = \"hun \u{e9} ter\" # x\n[t]\ne = \n";
        for (section, key, shown) in [
            (
                "colors",
                "bg",
                "\n  = span: bytes 30..38, line 3\n   3 | bg = \"#36345\"  # note \u{e9}\n     |      ^^^^^^^^",
            ),
            (
                "colors",
                "fg",
                "\n  = span: bytes 55..58, line 4\n   4 | \"fg\"='x'\n     |      ^^^",
            ),
            (
                "ports",
                "mcp",
                "\n  = span: bytes 84..88, line 6\n   6 | \tmcp   = oops # n\n     |          ^^^^",
            ),
            ("ports", "bg", ""),
            ("colors", "mcp", ""),
            (
                "portal",
                "password",
                "\n  = span: bytes 113..125, line 8\n   8 | password = \"<redacted>\" # x\n     |            ^^^^^^^^^^^^",
            ),
            (
                "t",
                "e",
                "\n  = span: bytes 139..139, line 11\n  11 | \n     | ^",
            ),
        ] {
            let error = MiosConfigError::new("m", section, key, "h").found_in("/f", source);
            assert!(!format!("{error:?}").contains("hun"), "{key}");
            let shown = format!("error: m\n  --> /f [{section}].{key}{shown}\n  help: h");
            assert_eq!(error.to_string(), shown, "{section}.{key}");
        }
    }
}
