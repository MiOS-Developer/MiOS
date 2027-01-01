// AI-hint: Ingest normalization for SSOT text: strips a leading UTF-8 BOM and folds CRLF to LF so a Windows (core.autocrlf / BOM-prepending editor) checkout resolves byte-identically to an LF checkout.
// AI-related: .gitattributes, tools/native/mios-resolver/src/layers.rs, tools/native/mios-ssot-lint/src/normalize.rs, src/mios-rs/mios-tests/src/ssot_and_config/sync.rs

use std::borrow::Cow;

const BOM: &str = "\u{feff}";

/// `text` with one leading BOM removed and every CRLF folded to LF. Borrowed
/// (no copy) when the input is already canonical.
pub fn normalize_text(text: &str) -> Cow<'_, str> {
    let body = text.strip_prefix(BOM).unwrap_or(text);
    if body.contains("\r\n") {
        Cow::Owned(body.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_and_bom_fold_to_the_lf_text() {
        let lf = "[a]\nk = 1\n";
        assert_eq!(normalize_text("\u{feff}[a]\r\nk = 1\r\n"), lf);
        assert!(matches!(normalize_text(lf), Cow::Borrowed(_)));
        assert_eq!(normalize_text("a\rb"), "a\rb"); // lone CR is data, not a line ending
    }
}
