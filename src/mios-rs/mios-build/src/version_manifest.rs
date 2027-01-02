// AI-hint: Structured build version-manifest API behind `miosd record-version`; writes the TSV (component, version, resolved_to, recorded_at) plus a JSON sidecar and rejects malformed rows.
// AI-related: automation/lib/common.sh (record_version), usr/share/mios/mios.toml [build.version_manifest]
use serde::Serialize;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const HEADER: &str = "component\tversion\tresolved_to\trecorded_at";
pub const DEFAULT_MANIFEST: &str = "/tmp/mios-build-versions.tsv";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Row {
    pub component: String,
    pub version: String,
    pub resolved_to: String,
    pub recorded_at: String,
}

fn field_ok(s: &str) -> bool {
    !s.contains(['\t', '\n', '\r'])
}

/// Validate and format one TSV row (no trailing newline).
pub fn format_row(
    component: &str,
    version: &str,
    resolved_to: &str,
    ts: &str,
) -> Result<String, String> {
    if component.trim().is_empty() {
        return Err("component is empty".into());
    }
    if version.trim().is_empty() {
        return Err(format!("version for '{component}' is empty"));
    }
    for (n, v) in [
        ("component", component),
        ("version", version),
        ("resolved_to", resolved_to),
    ] {
        if !field_ok(v) {
            return Err(format!("{n} contains a tab or newline"));
        }
    }
    Ok(format!("{component}\t{version}\t{resolved_to}\t{ts}"))
}

/// Parse a manifest TSV; every data row must have exactly four columns.
pub fn parse(text: &str) -> Result<Vec<Row>, String> {
    let mut lines = text.lines();
    match lines.next() {
        Some(h) if h == HEADER => {}
        Some(_) => return Err("bad header".into()),
        None => return Ok(vec![]),
    }
    let mut rows = vec![];
    for (i, l) in lines.enumerate() {
        let c: Vec<&str> = l.split('\t').collect();
        if c.len() != 4 || c[0].is_empty() || c[1].is_empty() {
            return Err(format!("row {} malformed: {} columns", i + 1, c.len()));
        }
        rows.push(Row {
            component: c[0].into(),
            version: c[1].into(),
            resolved_to: c[2].into(),
            recorded_at: c[3].into(),
        });
    }
    Ok(rows)
}

pub fn manifest_path() -> PathBuf {
    PathBuf::from(
        std::env::var("MIOS_VERSION_MANIFEST").unwrap_or_else(|_| DEFAULT_MANIFEST.into()),
    )
}

fn json_path(tsv: &Path) -> PathBuf {
    let mut s = tsv.as_os_str().to_owned();
    s.push(".json");
    PathBuf::from(s)
}

/// Append one validated row to the TSV and refresh the JSON sidecar.
pub fn record(
    path: &Path,
    component: &str,
    version: &str,
    resolved_to: &str,
    ts: &str,
) -> Result<(), String> {
    let row = format_row(component, version, resolved_to, ts)?;
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    if existing.is_empty() {
        writeln!(f, "{HEADER}").map_err(|e| e.to_string())?;
    }
    writeln!(f, "{row}").map_err(|e| e.to_string())?;
    drop(f);
    // Tolerate legacy malformed rows in the JSON view only by reporting them.
    let rows = parse(&fs::read_to_string(path).map_err(|e| e.to_string())?)?;
    let json = serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?;
    fs::write(json_path(path), json + "\n").map_err(|e| e.to_string())
}

/// `miosd record-version <component> <version> [resolved_to]`; returns exit code.
pub fn run_record(args: &[String]) -> i32 {
    if args.len() < 2 || args.len() > 3 {
        eprintln!("record-version: usage: <component> <version> [resolved_to]");
        return 2;
    }
    let to = args.get(2).map(String::as_str).unwrap_or("");
    match record(
        &manifest_path(),
        &args[0],
        &args[1],
        to,
        &crate::phase_log::timestamp(),
    ) {
        Ok(()) => {
            println!(
                "{}",
                crate::phase_log::mios_log(
                    &crate::phase_log::timestamp(),
                    &format!("Version: {} = {}", args[0], args[1])
                )
                .trim_end()
            );
            0
        }
        Err(e) => {
            eprintln!("record-version: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn good_rows_reach_both_files_and_bad_ones_neither() {
        let dir = tempfile::tempdir().unwrap();
        let tsv = dir.path().join("v.tsv");
        let json = dir.path().join("v.tsv.json");
        for bad in [
            ["", "1", ""],
            ["a", " ", ""],
            ["a\tb", "1", ""],
            ["a", "1\n2", ""],
            ["a", "1", "x\ry"],
        ] {
            assert!(
                record(&tsv, bad[0], bad[1], bad[2], "now").is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(run_record(&["only".into()]), 2);
        assert!(!tsv.exists() && !json.exists());

        record(&tsv, "kernel", "6.1", "from base", "now").unwrap();
        record(&tsv, "mios", "1.0", "", "later").unwrap();
        let written = fs::read_to_string(&tsv).unwrap();
        assert_eq!(
            written,
            format!("{HEADER}\nkernel\t6.1\tfrom base\tnow\nmios\t1.0\t\tlater\n")
        );
        let listed: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(listed[0]["component"], "kernel");
        assert_eq!(listed[1]["recorded_at"], "later");
        assert_eq!(listed.as_array().unwrap().len(), 2);
    }
}
