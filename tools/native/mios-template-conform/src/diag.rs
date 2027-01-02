// AI-hint: Spanned operator diagnostics for mios-template-conform -- thiserror variants rendered with miette on stderr only.
// AI-related: /usr/share/mios/mios.toml, tools/native/mios-template-conform/src/main.rs

//! A non-conforming file is modelled as a matchable [`ConformError`]. The `Display` text of each
//! variant is the exact one-line message the drift-gate greps for; the miette report (source
//! excerpt, byte-offset span, help) is rendered separately and goes to stderr only.

use miette::{Diagnostic, GraphicalReportHandler, GraphicalTheme, NamedSource, SourceSpan};
use thiserror::Error;

#[derive(Debug, Error, Diagnostic)]
pub enum ConformError {
    #[error("Missing AI-hint header (required by {template})")]
    #[diagnostic(code(mios::conform::missing_header))]
    MissingHeader {
        template: String,
        #[source_code]
        src: NamedSource,
        #[label("first non-comment line: the AI-hint header belongs above it")]
        span: SourceSpan,
        #[help]
        help: String,
    },
    #[error("Missing required body marker {marker:?} (required by {template})")]
    #[diagnostic(code(mios::conform::missing_marker))]
    MissingMarker {
        marker: String,
        template: String,
        #[source_code]
        src: NamedSource,
        #[label("{marker} is expected after this line")]
        span: SourceSpan,
        #[help]
        help: String,
    },
    #[error("Out-of-order or missing required ordered marker {marker:?} (required by {template})")]
    #[diagnostic(code(mios::conform::ordered_marker))]
    OrderedMarker {
        marker: String,
        template: String,
        #[source_code]
        src: NamedSource,
        #[label("{marker} must appear after this point")]
        span: SourceSpan,
        #[help]
        help: String,
    },
    #[error("Stale install exemption: the unit has {marker:?}; drop it from [templates.{template}].install_exemptions")]
    #[diagnostic(code(mios::conform::stale_exemption))]
    StaleExemption {
        marker: String,
        template: String,
        #[source_code]
        src: NamedSource,
        #[label("this section makes the exemption stale")]
        span: SourceSpan,
        #[help]
        help: String,
    },
    #[error(
        "Install exemption cites Ruling {ruling}, but the unit does not (required by {template})"
    )]
    #[diagnostic(code(mios::conform::exemption_ruling))]
    ExemptionRuling {
        ruling: String,
        template: String,
        #[source_code]
        src: NamedSource,
        #[label("cite Ruling {ruling} in this unit")]
        span: SourceSpan,
        #[help]
        help: String,
    },
    #[error("File too large to check ({bytes} bytes > {limit})")]
    #[diagnostic(
        code(mios::conform::too_large),
        help("split the file or move generated content out of the governed path")
    )]
    TooLarge { bytes: u64, limit: u64 },
}

fn named(path: &str, content: &str) -> NamedSource {
    NamedSource::new(path, content.to_string())
}

/// Byte span of the whole line containing byte offset `at` (clamped; always on char boundaries
/// because line breaks are ASCII). Never empty unless the file is.
pub fn line_span(content: &str, at: usize) -> SourceSpan {
    let at = at.min(content.len());
    let start = content[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = content[at..].find('\n').map_or(content.len(), |i| at + i);
    (start, end - start).into()
}

fn is_comment_or_blank(line: &str) -> bool {
    let t = line.trim_start();
    t.is_empty()
        || ["#", "//", ";", "--", "<!--", "/*", "*"]
            .iter()
            .any(|p| t.starts_with(p))
}

/// Byte offset of the first line that is neither blank nor a comment (0 when there is none).
fn first_code_offset(content: &str) -> usize {
    let mut off = 0;
    for line in content.split_inclusive('\n') {
        if !is_comment_or_blank(line) {
            return off;
        }
        off += line.len();
    }
    0
}

/// Start of the last non-blank line, where an absent trailing marker is expected.
fn last_line_offset(content: &str) -> usize {
    let t = content.trim_end();
    t.rfind('\n').map_or(0, |i| i + 1)
}

pub fn missing_header(path: &str, content: &str, template: &str) -> ConformError {
    ConformError::MissingHeader {
        template: template.into(),
        src: named(path, content),
        span: line_span(content, first_code_offset(content)),
        help: format!(
            "add `# AI-hint:` (or the file's comment form) above this line; or start from the template: run `mios new {template}`"
        ),
    }
}

pub fn missing_marker(path: &str, content: &str, template: &str, marker: &str) -> ConformError {
    let help = if marker == "[Install]" {
        "add an [Install] section".to_string()
    } else {
        format!("add `{marker}`; or start from the template: run `mios new {template}`")
    };
    ConformError::MissingMarker {
        marker: marker.into(),
        template: template.into(),
        src: named(path, content),
        span: line_span(content, last_line_offset(content)),
        help,
    }
}

pub fn ordered_marker(
    path: &str,
    content: &str,
    template: &str,
    marker: &str,
    after: usize,
) -> ConformError {
    ConformError::OrderedMarker {
        marker: marker.into(),
        template: template.into(),
        src: named(path, content),
        span: line_span(content, after.saturating_sub(1)),
        help: format!(
            "place `{marker}` after the preceding required marker; or run `mios new {template}`"
        ),
    }
}

pub fn stale_exemption(path: &str, content: &str, template: &str, marker: &str) -> ConformError {
    let at = content.find(marker).unwrap_or(0);
    ConformError::StaleExemption {
        marker: marker.into(),
        template: template.into(),
        src: named(path, content),
        span: line_span(content, at),
        help: format!("remove {path} from [templates.{template}].install_exemptions in mios.toml"),
    }
}

pub fn exemption_ruling(path: &str, content: &str, template: &str, ruling: &str) -> ConformError {
    ConformError::ExemptionRuling {
        ruling: ruling.into(),
        template: template.into(),
        src: named(path, content),
        span: line_span(content, first_code_offset(content)),
        help: format!("add a comment citing `Ruling {ruling}`, or add an [Install] section"),
    }
}

/// Render one diagnostic as plain unicode text (no colour codes).
pub fn render(err: &ConformError) -> String {
    let mut out = String::new();
    let handler = GraphicalReportHandler::new_themed(GraphicalTheme::unicode_nocolor());
    if handler.render_report(&mut out, err).is_err() {
        return err.to_string();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_span_skips_comments_and_is_byte_exact() {
        let c = "# héllo\n\n[Unit]\nX=1\n";
        let e = missing_header("a.service", c, "systemd-unit");
        match e {
            ConformError::MissingHeader { span, .. } => {
                assert_eq!(&c[span.offset()..span.offset() + span.len()], "[Unit]");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn display_is_the_summary_line() {
        let e = missing_marker("a", "x\n", "t", "[Install]");
        assert_eq!(
            e.to_string(),
            "Missing required body marker \"[Install]\" (required by t)"
        );
    }
}
