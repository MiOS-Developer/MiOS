// AI-hint: Span diagnostics for mios.toml: thiserror enum wrapped by miette, byte-offset spans, help text per kind.
// AI-related: src/mios-rs/mios-config/src/lib.rs, usr/share/mios/mios.toml, src/mios-rs/miosd/src/main.rs

//! A bad `[colors]`, port or karg value in `mios.toml` is reported AT its
//! line, with help text. Library layer: [`validator::ValidationError`]
//! (matchable variants). CLI layer: [`SsotDiagnostic`] (`thiserror` enum that
//! derives `miette::Diagnostic`). Spans are byte offsets into the source, so
//! UTF-8 content before the value does not shift the label.

use crate::validator::{MiosValidator, ValidationError};
use miette::{Diagnostic, NamedSource, SourceSpan};
use std::ops::Range;
use thiserror::Error;

#[derive(Debug, Error, Diagnostic)]
pub enum SsotDiagnostic {
    #[error("mios.toml is not valid TOML: {reason}")]
    #[diagnostic(
        code(mios::ssot::syntax),
        help("fix the TOML syntax at the marked position; strings need quotes and tables need [brackets]")
    )]
    Syntax {
        reason: String,
        #[source_code]
        src: NamedSource<String>,
        #[label("parse failed here")]
        span: SourceSpan,
    },

    #[error("'{field}' has the wrong type: expected {expected}, got {got}")]
    #[diagnostic(
        code(mios::ssot::type_mismatch),
        help("set '{field}' to a {expected} value")
    )]
    TypeMismatch {
        field: String,
        expected: String,
        got: String,
        #[source_code]
        src: NamedSource<String>,
        #[label("expected {expected}")]
        span: SourceSpan,
    },

    #[error("required key or section '{field}' is missing")]
    #[diagnostic(
        code(mios::ssot::missing_key),
        help("add '{field}' to mios.toml; the vendor default lives in /usr/share/mios/mios.toml")
    )]
    MissingKey {
        field: String,
        #[source_code]
        src: NamedSource<String>,
        #[label("'{field}' is not defined in or after this point")]
        span: SourceSpan,
    },

    #[error("port {port} for '{key}' is outside 1..65535")]
    #[diagnostic(
        code(mios::ssot::port_range),
        help("use a TCP/UDP port between 1 and 65535")
    )]
    PortOutOfRange {
        key: String,
        port: i64,
        #[source_code]
        src: NamedSource<String>,
        #[label("invalid port")]
        span: SourceSpan,
    },

    #[error("port {port} is assigned to both '{first}' and '{second}'")]
    #[diagnostic(
        code(mios::ssot::port_collision),
        help("give '{second}' a port no other [ports] entry uses")
    )]
    PortCollision {
        first: String,
        second: String,
        port: u16,
        #[source_code]
        src: NamedSource<String>,
        #[label("collides with '{first}'")]
        span: SourceSpan,
    },

    #[error("'{field}' must not be empty or whitespace (Law 7)")]
    #[diagnostic(
        code(mios::ssot::empty_string),
        help("give '{field}' a real value, or remove the key to take the vendor default")
    )]
    EmptyString {
        field: String,
        #[source_code]
        src: NamedSource<String>,
        #[label("empty value")]
        span: SourceSpan,
    },

    #[error("ratchet '{name}' violated: current={current} bound={bound} ({message})")]
    #[diagnostic(
        code(mios::ssot::ratchet),
        help("lower the count or raise the declared bound in mios.toml with a recorded reason")
    )]
    Ratchet {
        name: String,
        current: usize,
        bound: usize,
        message: String,
        #[source_code]
        src: NamedSource<String>,
        #[label("bound declared here")]
        span: SourceSpan,
    },
}

fn named(name: &str, source: &str) -> NamedSource<String> {
    NamedSource::new(name, source.to_string())
}

fn to_span(r: Range<usize>) -> SourceSpan {
    (r.start, r.end.saturating_sub(r.start)).into()
}

/// Byte range of a dotted `section.key` value, or of the `[section]` header
/// when `key_path` names a table, or of the first line when absent.
pub fn locate(source: &str, key_path: &str) -> Range<usize> {
    let mut section = String::new();
    let mut header: Option<Range<usize>> = None;
    let mut offset = 0usize;
    for line in source.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let text = line.trim_end_matches(['\n', '\r']);
        let trimmed = text.trim_start();
        let indent = text.len() - trimmed.len();
        if trimmed.starts_with('[') {
            let inner = trimmed
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or("")
                .trim()
                .replace('"', "");
            section = inner;
            if section == key_path && header.is_none() {
                header = Some(start + indent..start + text.trim_end().len());
            }
            continue;
        }
        let Some(eq) = trimmed.find('=') else {
            continue;
        };
        let key = trimmed[..eq].trim().replace('"', "");
        let full = if section.is_empty() {
            key
        } else {
            format!("{section}.{key}")
        };
        if full == key_path {
            let after = &trimmed[eq + 1..];
            let value = after.trim_start();
            let vstart = start + indent + eq + 1 + (after.len() - value.len());
            let vlen = value_len(value);
            return vstart..vstart + vlen;
        }
    }
    if let Some(h) = header {
        return h;
    }
    // A missing key is reported against its parent section header, if any.
    if let Some((parent, _)) = key_path.rsplit_once('.') {
        if parent != key_path {
            let r = locate(source, parent);
            if !(r.start == 0 && parent.is_empty()) {
                return r;
            }
        }
    }
    0..source.lines().next().map_or(0, str::len)
}

/// Length in bytes of the value expression on one line (quote-aware, comment-free).
fn value_len(value: &str) -> usize {
    let bytes = value.as_bytes();
    let mut in_str: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match in_str {
            Some(q) => {
                if b == b'\\' && q == b'"' {
                    i += 1;
                } else if b == q {
                    in_str = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    in_str = Some(b);
                } else if b == b'#' {
                    return value[..i].trim_end().len();
                }
            }
        }
        i += 1;
    }
    value.trim_end().len()
}

/// Wrap one validator error as a span diagnostic against `source`.
pub fn diagnose_error(name: &str, source: &str, err: &ValidationError) -> SsotDiagnostic {
    let src = named(name, source);
    match err {
        ValidationError::Syntax(reason) => SsotDiagnostic::Syntax {
            reason: reason.clone(),
            src,
            span: to_span(0..source.lines().next().map_or(0, str::len)),
        },
        ValidationError::MissingSection(f) | ValidationError::MissingField(f) => {
            SsotDiagnostic::MissingKey {
                field: f.clone(),
                src,
                span: to_span(locate(source, f)),
            }
        }
        ValidationError::InvalidType {
            field,
            expected,
            got,
        } => SsotDiagnostic::TypeMismatch {
            field: field.clone(),
            expected: expected.clone(),
            got: got.clone(),
            src,
            span: to_span(locate(source, field)),
        },
        ValidationError::PortOutOfRange { key, port } => SsotDiagnostic::PortOutOfRange {
            key: key.clone(),
            port: *port,
            src,
            span: to_span(locate(source, key)),
        },
        ValidationError::PortCollision { key1, key2, port } => SsotDiagnostic::PortCollision {
            first: key1.clone(),
            second: key2.clone(),
            port: *port,
            src,
            span: to_span(locate(source, key2)),
        },
        ValidationError::Law7EmptyString { field } => SsotDiagnostic::EmptyString {
            field: field.clone(),
            src,
            span: to_span(locate(source, field)),
        },
        ValidationError::RatchetViolation {
            name: rname,
            current,
            bound,
            message,
        } => SsotDiagnostic::Ratchet {
            name: rname.clone(),
            current: *current,
            bound: *bound,
            message: message.clone(),
            src,
            span: to_span(locate(source, rname)),
        },
    }
}

/// Diagnose a whole document: a TOML syntax error carries the parser's own
/// byte span; otherwise every validator error is located at its key.
pub fn diagnose_str(name: &str, source: &str) -> Vec<SsotDiagnostic> {
    if let Err(e) = source.parse::<toml::Value>() {
        let span = e.span().unwrap_or(0..0);
        return vec![SsotDiagnostic::Syntax {
            reason: e.message().to_string(),
            src: named(name, source),
            span: to_span(span),
        }];
    }
    MiosValidator::validate_str(source)
        .errors
        .iter()
        .map(|e| diagnose_error(name, source, e))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use miette::Diagnostic;

    fn slice<'a>(src: &'a str, d: &SsotDiagnostic) -> &'a str {
        let l = d.labels().unwrap().next().unwrap();
        &src[l.offset()..l.offset() + l.len()]
    }

    #[test]
    fn port_out_of_range_points_at_value_past_utf8() {
        let src = "# café ☃ comment\n[ports]\nhermes = 99999 # why\n";
        let err = ValidationError::PortOutOfRange {
            key: "ports.hermes".into(),
            port: 99999,
        };
        let d = diagnose_error("mios.toml", src, &err);
        assert_eq!(slice(src, &d), "99999");
        assert!(d.help().unwrap().to_string().contains("65535"));
        assert_eq!(d.code().unwrap().to_string(), "mios::ssot::port_range");
    }

    #[test]
    fn syntax_error_uses_parser_byte_span() {
        let src = "[a]\nname = \"é\"\nbad = = 1\n";
        let ds = diagnose_str("mios.toml", src);
        assert!(matches!(ds[0], SsotDiagnostic::Syntax { .. }));
        let l = ds[0].labels().unwrap().next().unwrap();
        assert!(l.offset() >= src.find("bad").unwrap());
        assert!(l.offset() <= src.len());
    }

    #[test]
    fn missing_key_falls_back_to_section_header() {
        let src = "[ports]\nx = 1\n";
        let d = diagnose_error(
            "m",
            src,
            &ValidationError::MissingField("ports.hermes".into()),
        );
        assert_eq!(slice(src, &d), "[ports]");
    }

    #[test]
    fn locate_ignores_other_sections_with_same_key() {
        let src = "[a]\nk = \"one\"\n[b]\nk = \"two\" # c\n";
        let r = locate(src, "b.k");
        assert_eq!(&src[r], "\"two\"");
    }
}
