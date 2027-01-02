// AI-hint: Shared diagnostics for the native projectors: maps a failing [section].key of mios.toml to its BYTE range (UTF-8 safe) and renders it as a miette diagnostic with label and help.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-resolver/src/sigstore.rs, tools/native/mios-diagnostics/src/main.rs

// main.rs names this crate by its public name in both builds.
extern crate self as mios_diagnostics;
/// The program itself, for the binary that hosts it ([build.native.folded]).
#[path = "main.rs"]
pub mod cli;

use miette::{Diagnostic, NamedSource, SourceSpan};
use std::ops::Range;
use thiserror::Error;
use toml::{Table, Value};

/// Typed error a drift-gate can match on; `Display` is the one-line summary.
#[derive(Debug, Error, Diagnostic)]
pub enum SsotError {
    #[error("invalid value for [{section}].{key}: {detail}")]
    #[diagnostic(code(mios::ssot::invalid_value))]
    InvalidValue {
        section: String,
        key: String,
        detail: String,
        #[source_code]
        src: NamedSource,
        #[label("this value is invalid")]
        span: SourceSpan,
        #[help]
        help: String,
    },
    #[error("mios.toml does not parse: {0}")]
    #[diagnostic(code(mios::ssot::parse))]
    Parse(String),
}

impl SsotError {
    pub fn code_name(&self) -> &'static str {
        match self {
            SsotError::InvalidValue { .. } => "invalid_value",
            SsotError::Parse(_) => "parse",
        }
    }
}

/// Byte range of the value of `key` inside the `nth` (0-based) table whose
/// header is `[header]` or `[[header]]`. Offsets are bytes into `src`, so
/// multi-byte characters earlier in the file never shift the highlight.
pub fn locate(src: &str, header: &str, key: &str, nth: usize) -> Option<Range<usize>> {
    let single = format!("[{header}]");
    let double = format!("[[{header}]]");
    let mut seen = 0usize;
    let mut in_table = false;
    let mut offset = 0usize;
    for line in src.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let t = line.trim();
        if t.starts_with('[') {
            in_table = false;
            if t == single || t == double {
                in_table = seen == nth;
                seen += 1;
            }
            continue;
        }
        if !in_table {
            continue;
        }
        let ws = line.len() - line.trim_start().len();
        let rest = &line[ws..];
        let Some(after) = rest.strip_prefix(key) else {
            continue;
        };
        let Some(eq) = after.trim_start().strip_prefix('=') else {
            continue;
        };
        let val_off = start + ws + key.len() + (after.len() - after.trim_start().len()) + 1;
        let raw = &line[val_off - start..];
        let lead = raw.len() - raw.trim_start().len();
        let body = &raw[lead..];
        let _ = eq;
        // Cut a trailing comment that sits outside any string.
        let mut quote = false;
        let mut end = body.len();
        for (i, c) in body.char_indices() {
            match c {
                '"' => quote = !quote,
                '#' if !quote => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let body = body[..end].trim_end();
        let s = val_off + lead;
        return Some(s..s + body.len());
    }
    None
}

fn invalid(
    src: &str,
    name: &str,
    header: &str,
    key: &str,
    nth: usize,
    detail: String,
    help: String,
) -> SsotError {
    let r = locate(src, header, key, nth).unwrap_or(0..0);
    SsotError::InvalidValue {
        section: header.to_string(),
        key: key.to_string(),
        detail,
        src: NamedSource::new(name, src.to_string()),
        span: (r.start, r.end - r.start).into(),
        help,
    }
}

const DEFAULT_TYPES: [&str; 2] = ["insecureAcceptAnything", "reject"];
const SCOPE_TYPES: [&str; 3] = ["insecureAcceptAnything", "reject", "sigstoreSigned"];

fn one_of(v: Option<&Value>, allowed: &[&str]) -> Result<(), String> {
    match v {
        None => Ok(()),
        Some(Value::String(s)) if allowed.contains(&s.as_str()) => Ok(()),
        Some(Value::String(s)) => Err(format!("`{s}` is not one of {}", allowed.join(", "))),
        Some(_) => Err("expected a string".to_string()),
    }
}

/// Validate [security.sigstore] and [pods.*]; the first bad value is returned
/// with its span. `src` is the merged mios.toml text, `name` its display path.
// The error carries the source text for its diagnostic; it is built once, right before exit.
#[allow(clippy::result_large_err)]
pub fn check(src: &str, name: &str) -> Result<(), SsotError> {
    let doc: Table = src
        .parse()
        .map_err(|e: toml::de::Error| SsotError::Parse(e.to_string()))?;
    if let Some(sig) = doc
        .get("security")
        .and_then(|s| s.get("sigstore"))
        .and_then(Value::as_table)
    {
        let h = "security.sigstore";
        if let Err(d) = one_of(sig.get("policy_mode"), &DEFAULT_TYPES) {
            return Err(invalid(
                src,
                name,
                h,
                "policy_mode",
                0,
                d,
                "use insecureAcceptAnything or reject (insecureAcceptEverything is not a type)"
                    .into(),
            ));
        }
        if let Some(v) = sig.get("cosign_major") {
            if !v.is_integer() {
                return Err(invalid(
                    src,
                    name,
                    h,
                    "cosign_major",
                    0,
                    "expected an integer".into(),
                    "write the compatibility channel as a bare number, e.g. cosign_major = 2"
                        .into(),
                ));
            }
        }
        if let Some(scopes) = sig.get("scopes").and_then(Value::as_array) {
            for (i, sc) in scopes.iter().enumerate() {
                if let Err(d) = one_of(sc.get("type"), &SCOPE_TYPES) {
                    return Err(invalid(
                        src,
                        name,
                        "security.sigstore.scopes",
                        "type",
                        i,
                        d,
                        "use sigstoreSigned, insecureAcceptAnything or reject".into(),
                    ));
                }
            }
        }
    }
    if let Some(pods) = doc.get("pods").and_then(Value::as_table) {
        for (pod, body) in pods {
            let h = format!("pods.{pod}");
            for key in ["members", "after", "wants", "wanted_by"] {
                if let Some(v) = body.get(key) {
                    let ok = v.as_array().is_some_and(|a| a.iter().all(Value::is_str));
                    if !ok {
                        return Err(invalid(
                            src,
                            name,
                            &h,
                            key,
                            0,
                            "expected an array of strings".into(),
                            format!("write {key} = [\"unit-name\", ...]"),
                        ));
                    }
                }
            }
            if let Some(v) = body.get("network") {
                if !v.is_str() {
                    return Err(invalid(
                        src,
                        name,
                        &h,
                        "network",
                        0,
                        "expected a string".into(),
                        "write network = \"host\" or a podman network name".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_bad_value_is_named_and_marked() {
        // The document, the marked text, the key and its fault; no text means the document is good.
        let rows = [
            ("", "", ""),
            ("[security.sigstore]\npolicy_mode = \"reject\"\ncosign_major = 2\n", "", ""),
            ("[pods.ai]\nmembers = [\"a\"]\nnetwork = \"host\"\n", "", ""),
            (
                "# a note in \u{e9}\u{4e2d}\n[security.sigstore]\npolicy_mode = \"all # of it\"  # why\n",
                "\"all # of it\"",
                "[security.sigstore].policy_mode: `all # of it` is not one of insecureAcceptAnything, reject",
            ),
            (
                "[security.sigstore]\ncosign_major = \"2\"\n",
                "\"2\"",
                "[security.sigstore].cosign_major: expected an integer",
            ),
            (
                "[[security.sigstore.scopes]]\ntype = \"reject\"\n[[security.sigstore.scopes]]\ntype = \"x\"\n",
                "\"x\"",
                "[security.sigstore.scopes].type: `x` is not one of",
            ),
            ("[pods.ai]\nafter = [1]\n", "[1]", "[pods.ai].after: expected an array of strings"),
            ("[pods.ai]\nnetwork = 1\n", "1", "[pods.ai].network: expected a string"),
        ];
        for (text, marked, fault) in rows {
            match check(text, "mios.toml") {
                Ok(()) => assert_eq!(fault, "", "{text}"),
                Err(error) => {
                    assert!(
                        !fault.is_empty() && error.to_string().contains(fault),
                        "{text}: {error}"
                    );
                    let SsotError::InvalidValue { span, .. } = error else {
                        panic!("{text}: {error}")
                    };
                    assert_eq!(
                        &text[span.offset()..span.offset() + span.len()],
                        marked,
                        "{text}"
                    );
                }
            }
        }
        assert_eq!(
            check("[pods", "mios.toml").unwrap_err().code_name(),
            "parse"
        );
    }
}
