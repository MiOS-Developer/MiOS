// AI-hint: Two-layer error model for native verbs. DiagError is the matchable layer (drift-gates match variants); TomlDiagnostic is the operator layer (miette: file, byte span, label, help).
// AI-related: tools/native/mios-size-ceiling/src/main.rs, usr/share/mios/mios.toml

//! Shared error foundation. Spans are BYTE offsets into the source text, as
//! miette requires, so multi-byte UTF-8 before the span still highlights the
//! right text.

#![forbid(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use miette::{Diagnostic, NamedSource, SourceSpan};
use thiserror::Error;

/// Matchable layer: internal / resolver failures a caller can branch on.
#[derive(Debug, Error)]
pub enum DiagError {
    #[error("{path}: could not be read: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("[{section}].{key} is absent")]
    MissingKey { section: String, key: String },
    #[error("[{section}].{key} is invalid: {reason}")]
    BadValue {
        section: String,
        key: String,
        reason: String,
    },
    /// Operator layer, carried through the matchable one.
    #[error(transparent)]
    Toml(#[from] Box<TomlDiagnostic>),
}

impl Diagnostic for DiagError {
    fn code<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        match self {
            DiagError::Toml(d) => d.code(),
            DiagError::Io { .. } => Some(Box::new("mios::io")),
            DiagError::MissingKey { .. } => Some(Box::new("mios::missing_key")),
            DiagError::BadValue { .. } => Some(Box::new("mios::bad_value")),
        }
    }
    fn help<'a>(&'a self) -> Option<Box<dyn std::fmt::Display + 'a>> {
        match self {
            DiagError::Toml(d) => d.help(),
            _ => None,
        }
    }
    fn source_code(&self) -> Option<&dyn miette::SourceCode> {
        match self {
            DiagError::Toml(d) => d.source_code(),
            _ => None,
        }
    }
    fn labels(&self) -> Option<Box<dyn Iterator<Item = miette::LabeledSpan> + '_>> {
        match self {
            DiagError::Toml(d) => d.labels(),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, DiagError>;

/// Operator layer: points at the exact byte range in the TOML that broke.
#[derive(Debug, Error, Diagnostic)]
#[error("{message}")]
#[diagnostic(code(mios::toml))]
pub struct TomlDiagnostic {
    message: String,
    #[source_code]
    src: NamedSource,
    #[label("{label}")]
    span: SourceSpan,
    label: String,
    #[help]
    help: Option<String>,
}

impl TomlDiagnostic {
    pub fn span(&self) -> (usize, usize) {
        (self.span.offset(), self.span.len())
    }
}

/// Wrap a `toml` parse error with its byte span. Without a span the whole
/// first line is highlighted rather than nothing.
pub fn toml_error(path: &Path, src: &str, err: &toml::de::Error) -> DiagError {
    let (off, len) = match err.span() {
        Some(r) => (r.start, r.end.saturating_sub(r.start).max(1)),
        None => (0, src.find('\n').unwrap_or(src.len()).max(1)),
    };
    let (off, len) = clamp(src, off, len);
    DiagError::Toml(Box::new(TomlDiagnostic {
        message: err.message().to_string(),
        src: NamedSource::new(path.display().to_string(), src.to_string()),
        span: (off, len).into(),
        label: "here".into(),
        help: Some("fix the TOML syntax at this position".into()),
    }))
}

/// Point at the value of `key` inside `[section]` (dotted section names ok).
/// Falls back to the key's section header, then to the file start.
pub fn value_error(
    path: &Path,
    src: &str,
    section: &str,
    key: &str,
    reason: &str,
    help: &str,
) -> DiagError {
    let (off, len) = locate_value(src, section, key);
    let (off, len) = clamp(src, off, len);
    DiagError::Toml(Box::new(TomlDiagnostic {
        message: format!("[{section}].{key} is invalid: {reason}"),
        src: NamedSource::new(path.display().to_string(), src.to_string()),
        span: (off, len).into(),
        label: reason.to_string(),
        help: Some(help.to_string()),
    }))
}

/// Byte (offset, len) of the value text for `key` under `[section]`.
pub fn locate_value(src: &str, section: &str, key: &str) -> (usize, usize) {
    let header = format!("[{section}]");
    let mut in_section = false;
    let mut header_at = None;
    let mut pos = 0usize;
    for line in src.split_inclusive('\n') {
        let t = line.trim();
        if t.starts_with('[') {
            in_section = t == header;
            if in_section {
                header_at = Some((pos + line.len() - line.trim_start().len(), t.len()));
            }
        } else if in_section {
            if let Some((k, _)) = t.split_once('=') {
                if k.trim().trim_matches('"') == key {
                    // `=` is ASCII, so this byte index is valid in `line`.
                    if let Some(eq) = line.find('=') {
                        let rest = &line[eq + 1..];
                        let lead = rest.len() - rest.trim_start().len();
                        let body = rest.trim();
                        return (pos + eq + 1 + lead, body.len().max(1));
                    }
                }
            }
        }
        pos += line.len();
    }
    header_at.unwrap_or((0, 1))
}

/// Keep a span inside the text and on char boundaries.
fn clamp(src: &str, off: usize, len: usize) -> (usize, usize) {
    let mut start = off.min(src.len());
    while !src.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + len).min(src.len());
    while !src.is_char_boundary(end) {
        end += 1;
    }
    (start, (end - start).max(usize::from(!src.is_empty())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_prefix_uses_byte_offsets() {
        let src = "# héllo ☃\n[security.x]\nport = \"oops\"\n";
        let (o, l) = locate_value(src, "security.x", "port");
        assert_eq!(&src[o..o + l], "\"oops\"");
    }

    #[test]
    fn missing_key_falls_back_to_header() {
        let src = "[a]\nb = 1\n";
        let (o, l) = locate_value(src, "a", "zzz");
        assert_eq!(&src[o..o + l], "[a]");
    }

    #[test]
    fn parse_error_has_span() {
        let src = "a = = 1\n";
        let e = src.parse::<toml::Table>().unwrap_err();
        match toml_error(Path::new("x.toml"), src, &e) {
            DiagError::Toml(d) => assert!(d.span().1 >= 1),
            other => panic!("wrong variant {other:?}"),
        }
    }
}
