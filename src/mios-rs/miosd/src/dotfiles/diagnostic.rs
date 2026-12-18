// AI-hint: Source-spanned miette diagnostics for the dotfiles projector (bad [colors] hex, unknown @MIOS:token@).
// AI-related: src/mios-rs/miosd/src/dotfiles/template.rs, usr/share/mios/mios.toml
//! Turns projector failures into `miette` diagnostics whose labels carry byte
//! offsets (not char counts) into the offending source text, so a bad
//! `[colors]` value names the `mios.toml` line and an unknown token names the
//! template line.

use super::template::{render_text, LiteralStyle, TemplateError};
use miette::{Diagnostic, NamedSource, SourceSpan};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error, Diagnostic)]
#[error("invalid hex colour {value:?} for [colors].{key} at line {line}")]
#[diagnostic(code(mios::colors::bad_hex), help("use #RGB, #RRGGBB or #RRGGBBAA"))]
pub struct BadHexColor {
    pub key: String,
    pub value: String,
    pub line: usize,
    #[source_code]
    pub src: NamedSource<String>,
    #[label("not a valid hex colour")]
    pub span: SourceSpan,
}

#[derive(Debug, Error, Diagnostic)]
#[error("{message} (line {line})")]
#[diagnostic(code(mios::template::token))]
pub struct TemplateDiagnostic {
    pub message: String,
    pub line: usize,
    #[source_code]
    pub src: NamedSource<String>,
    #[label("this token")]
    pub span: SourceSpan,
}

/// 1-based line number of a byte offset.
pub fn line_of(source: &str, offset: usize) -> usize {
    let end = offset.min(source.len());
    source.as_bytes()[..end].iter().filter(|b| **b == b'\n').count() + 1
}

fn is_hex_colour(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('#') else {
        return false;
    };
    matches!(digits.len(), 3 | 6 | 8) && digits.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Check every string in `[colors]` that is hex-shaped (starts with `#`).
/// The first malformed one becomes a diagnostic labelled at its byte span.
pub fn validate_colors(name: &str, source: &str) -> miette::Result<()> {
    let doc: toml_edit::ImDocument<String> = source
        .parse()
        .map_err(|e: toml_edit::TomlError| miette::miette!("{name}: {e}"))?;
    let Some(colors) = doc.get("colors").and_then(|item| item.as_table()) else {
        return Ok(());
    };
    for (key, item) in colors.iter() {
        let Some(value) = item.as_str() else { continue };
        if value.starts_with('#') && !is_hex_colour(value) {
            let span = item.span().unwrap_or(0..0);
            return Err(BadHexColor {
                key: key.to_string(),
                value: value.to_string(),
                line: line_of(source, span.start),
                src: NamedSource::new(name, source.to_string()),
                span: (span.start, span.end - span.start).into(),
            }
            .into());
        }
    }
    Ok(())
}

pub fn to_diagnostic(name: &str, source: &str, error: &TemplateError) -> TemplateDiagnostic {
    TemplateDiagnostic {
        message: error.to_string(),
        line: line_of(source, error.span.start),
        src: NamedSource::new(name, source.to_string()),
        span: (error.span.start, error.span.end - error.span.start).into(),
    }
}

/// `render_text` returning `miette::Result` with a spanned diagnostic.
pub fn render_text_diag(
    name: &str,
    template: &str,
    resolved: &HashMap<String, String>,
    merged: &toml::Value,
    style: LiteralStyle,
) -> miette::Result<String> {
    render_text(template, resolved, merged, style)
        .map_err(|e| to_diagnostic(name, template, &e).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bad_hex_names_line_and_byte_span() {
        let src = "# λ\n[colors]\nbg = \"#282262\"\nfg = \"#12G456\"\n";
        let err = validate_colors("mios.toml", src).unwrap_err();
        let d = err.downcast_ref::<BadHexColor>().unwrap();
        assert_eq!(d.line, 4);
        assert_eq!(&src[d.span.offset()..d.span.offset() + d.span.len()], "\"#12G456\"");
        assert!(validate_colors("mios.toml", "[colors]\nbg = \"#282262\"\n").is_ok());
    }

    #[test]
    fn unknown_token_is_spanned() {
        let tpl = "a\nλ @MIOS:nope.zzz@\n";
        let err = render_text_diag("t.tpl", tpl, &HashMap::new(), &toml::Value::Table(Default::default()), LiteralStyle::Conf).unwrap_err();
        let d = err.downcast_ref::<TemplateDiagnostic>().unwrap();
        assert_eq!(d.line, 2);
        assert_eq!(&tpl[d.span.offset()..d.span.offset() + d.span.len()], "@MIOS:nope.zzz@");
    }
}
