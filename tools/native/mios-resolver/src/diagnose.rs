// AI-hint: Span-anchored diagnostics for a mios.toml layer -- a parse failure, a malformed [colors] hex or a non-integer [ports] value is reported at its byte range in the file (miette), as a typed thiserror variant a gate can match.
// AI-related: tools/native/mios-resolver/src/layers.rs, tools/native/mios-resolver/src/lib.rs, usr/share/mios/mios.toml
use miette::{Diagnostic, NamedSource, SourceSpan};
use thiserror::Error;

/// A configuration fault located in one layer file. Spans are byte offsets
/// into the file text, so multi-byte characters before the fault do not shift
/// the highlight.
#[derive(Error, Debug, Diagnostic)]
pub enum ConfigDiagnostic {
    #[error("{file}: {message}")]
    #[diagnostic(
        code(mios_resolver::parse),
        help("fix the TOML syntax at the marked position")
    )]
    Parse {
        file: String,
        message: String,
        #[source_code]
        src: NamedSource,
        #[label("here")]
        span: SourceSpan,
    },

    #[error("{file}: malformed hex colour for [colors].{key}")]
    #[diagnostic(
        code(mios_resolver::invalid_color_hex),
        help("use a quoted hex colour such as \"#363450\" (3, 4, 6 or 8 hex digits after #)")
    )]
    InvalidColorHex {
        file: String,
        key: String,
        #[source_code]
        src: NamedSource,
        #[label("not a hex colour")]
        span: SourceSpan,
    },

    #[error("{file}: [ports].{key} = {value} is not a TCP port: write an integer from 1 to 65535")]
    #[diagnostic(
        code(mios_resolver::invalid_port),
        help("write the port as a bare integer, e.g. {key} = 8080")
    )]
    InvalidPort {
        file: String,
        key: String,
        value: String,
        #[source_code]
        src: NamedSource,
        #[label("not a valid port")]
        span: SourceSpan,
    },
}

fn is_hex_colour(text: &str) -> bool {
    match text.strip_prefix('#') {
        Some(digits) => {
            matches!(digits.len(), 3 | 4 | 6 | 8) && digits.bytes().all(|b| b.is_ascii_hexdigit())
        }
        None => false,
    }
}

fn span_of(range: std::ops::Range<usize>) -> SourceSpan {
    (range.start, range.end.saturating_sub(range.start)).into()
}

/// Byte range of the value of `key` inside the `[section]` table of `body`,
/// found by walking the lines (offsets are byte offsets of the original text,
/// so multi-byte characters earlier in the file do not shift it).
fn value_span(body: &str, section: &str, key: &str) -> Option<std::ops::Range<usize>> {
    let mut current = String::new();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let text = line.trim_end_matches(['\n', '\r']);
        let trimmed = text.trim_start();
        if let Some(header) = trimmed.strip_prefix('[') {
            if !header.starts_with('[') {
                current = header.split(']').next().unwrap_or("").trim().to_string();
            }
        } else if current == section {
            if let Some((name, value)) = trimmed.split_once('=') {
                if name.trim().trim_matches(['"', '\'']) == key {
                    let lead = text.len() - value.trim_start().len();
                    let value = value.trim_start();
                    let end = if value.starts_with('"') || value.starts_with('\'') {
                        let quote = &value[..1];
                        value[1..].find(quote).map_or(value.len(), |i| i + 2)
                    } else {
                        value.find('#').unwrap_or(value.len())
                    };
                    let len = value[..end].trim_end().len();
                    return Some(offset + lead..offset + lead + len);
                }
            }
        }
        offset += line.len();
    }
    None
}

/// One layer's text as a table, whatever its values are.
pub fn parse_layer(name: &str, body: &str) -> Result<toml::Table, Box<ConfigDiagnostic>> {
    body.parse().map_err(|error: toml::de::Error| {
        Box::new(ConfigDiagnostic::Parse {
            file: name.to_string(),
            message: error.message().to_string(),
            src: NamedSource::new(name, body.to_string()),
            span: span_of(error.span().unwrap_or(0..0)),
        })
    })
}

/// Check `body` (the text of `name`): TOML syntax, then every scalar under
/// `[colors]` and `[ports]`. Arrays and sub-tables under `[ports]` (category
/// schemas, lists) and `stack_id` are structural and not port numbers.
pub fn check_layer(name: &str, body: &str) -> Result<toml::Table, Box<ConfigDiagnostic>> {
    let source = || NamedSource::new(name, body.to_string());
    let table = parse_layer(name, body)?;
    let section = |name: &str| table.get(name).and_then(toml::Value::as_table);
    for (key, value) in section("colors").into_iter().flatten() {
        if !matches!(value, toml::Value::String(s) if is_hex_colour(s)) {
            return Err(Box::new(ConfigDiagnostic::InvalidColorHex {
                file: name.to_string(),
                key: key.clone(),
                src: source(),
                span: span_of(value_span(body, "colors", key).unwrap_or(0..0)),
            }));
        }
    }
    for (key, value) in section("ports").into_iter().flatten() {
        let ok = key == "stack_id"
            || match value {
                toml::Value::Integer(n) => (1..=65535).contains(n),
                toml::Value::Array(_) | toml::Value::Table(_) => true,
                _ => false,
            };
        if !ok {
            return Err(Box::new(ConfigDiagnostic::InvalidPort {
                file: name.to_string(),
                key: key.clone(),
                // toml's Display writes a date as its serde wrapper table.
                value: match value {
                    toml::Value::Datetime(date) => date.to_string(),
                    other => other.to_string(),
                },
                src: source(),
                span: span_of(value_span(body, "ports", key).unwrap_or(0..0)),
            }));
        }
    }
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_span_is_a_byte_range_after_multibyte_text() {
        let body = "# é\n[colors]\nbg = \"nope\"\n";
        let Err(error) = check_layer("t.toml", body) else {
            panic!("expected a diagnostic")
        };
        let ConfigDiagnostic::InvalidColorHex { span, .. } = *error else {
            panic!("wrong variant")
        };
        assert_eq!(&body[span.offset()..span.offset() + span.len()], "\"nope\"");
    }

    #[test]
    fn port_string_is_rejected_and_integers_pass() {
        for bad in ["\"x\"", "0", "65536", "1.5", "true", "1979-05-27"] {
            let error = check_layer("t", &format!("[ports]\nssh = {bad}\n")).unwrap_err();
            let want = format!("t: [ports].ssh = {bad} is not a TCP port: ");
            assert!(error.to_string().starts_with(&want), "{error}");
        }
        assert!(check_layer("t", "[ports]\nssh = 22\nlist = [\"a\"]\n").is_ok());
    }
}
