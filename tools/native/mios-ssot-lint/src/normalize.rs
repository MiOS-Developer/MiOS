// AI-hint: Normalization assertion for census inputs: no CRLF, no BOM, ends in a newline (std-only twin of mios-ssot-walk ingest rules).
// AI-related: .gitattributes, tools/native/mios-ssot-walk/src/ingest.rs

/// Defects that would false-drift a byte-exact gate on a CRLF/BOM checkout.
pub fn defects(text: &str) -> Vec<&'static str> {
    let mut d = Vec::new();
    if text.starts_with('\u{feff}') {
        d.push("leading BOM");
    }
    if text.contains("\r\n") {
        d.push("CRLF line endings");
    }
    if !text.is_empty() && !text.ends_with('\n') {
        d.push("no trailing newline");
    }
    d
}

/// Text with a leading BOM and CR-before-LF removed.
pub fn ingest(text: &str) -> String {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_each_defect_and_ingest_repairs_it() {
        assert!(defects("a\n").is_empty());
        assert_eq!(
            defects("\u{feff}a\r\nb"),
            ["leading BOM", "CRLF line endings", "no trailing newline"]
        );
        assert_eq!(ingest("\u{feff}a\r\nb\r\n"), "a\nb\n");
    }
}
