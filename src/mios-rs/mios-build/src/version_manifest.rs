// AI-hint: Structured build version-manifest API behind `miosd record-version` / `miosd capture-quadlet-digests`; writes the TSV (component, version, resolved_to, recorded_at) plus a JSON sidecar and rejects malformed rows.
// AI-related: automation/lib/common.sh (record_version), automation/build.sh (_post_image_digests), usr/share/mios/mios.toml [build.version_manifest]
use serde::Serialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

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
pub fn format_row(component: &str, version: &str, resolved_to: &str, ts: &str) -> Result<String, String> {
    if component.trim().is_empty() {
        return Err("component is empty".into());
    }
    if version.trim().is_empty() {
        return Err(format!("version for '{component}' is empty"));
    }
    for (n, v) in [("component", component), ("version", version), ("resolved_to", resolved_to)] {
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
        rows.push(Row { component: c[0].into(), version: c[1].into(), resolved_to: c[2].into(), recorded_at: c[3].into() });
    }
    Ok(rows)
}

pub fn manifest_path() -> PathBuf {
    PathBuf::from(std::env::var("MIOS_VERSION_MANIFEST").unwrap_or_else(|_| DEFAULT_MANIFEST.into()))
}

fn json_path(tsv: &Path) -> PathBuf {
    let mut s = tsv.as_os_str().to_owned();
    s.push(".json");
    PathBuf::from(s)
}

/// Append one validated row to the TSV and refresh the JSON sidecar.
pub fn record(path: &Path, component: &str, version: &str, resolved_to: &str, ts: &str) -> Result<(), String> {
    let row = format_row(component, version, resolved_to, ts)?;
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut f = fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| e.to_string())?;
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
    match record(&manifest_path(), &args[0], &args[1], to, &crate::phase_log::timestamp()) {
        Ok(()) => {
            println!("{}", crate::phase_log::mios_log(&crate::phase_log::timestamp(), &format!("Version: {} = {}", args[0], args[1])).trim_end());
            0
        }
        Err(e) => {
            eprintln!("record-version: {e}");
            1
        }
    }
}

fn skopeo_digest(image: &str) -> Option<(String, String)> {
    let o = Command::new("skopeo").args(["inspect", "--format", "{{.Digest}}", &format!("docker://{image}")]).output().ok()?;
    let d = String::from_utf8_lossy(&o.stdout).trim().to_string();
    Some((d, String::from_utf8_lossy(&o.stderr).to_string()))
}

pub fn valid_digest(d: &str) -> bool {
    d.len() == 71 && d.starts_with("sha256:") && d[7..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `miosd capture-quadlet-digests [--mirror registry=mirror]... [--dir <quadlet-dir>]...`
/// Mirrors build.sh `_post_image_digests`: 0 ok, 1 any failure, 125 nothing found / no skopeo.
pub fn run_capture(args: &[String]) -> i32 {
    let mut mirrors: BTreeMap<String, String> = BTreeMap::new();
    let mut dirs: Vec<String> = vec![];
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match (a.as_str(), it.next()) {
            ("--mirror", Some(kv)) => {
                if let Some((k, v)) = kv.split_once('=') { mirrors.insert(k.into(), v.into()); }
            }
            ("--dir", Some(d)) => dirs.push(d.clone()),
            _ => { eprintln!("capture-quadlet-digests: usage: [--mirror reg=mirror]... [--dir D]..."); return 2; }
        }
    }
    if dirs.is_empty() {
        dirs = vec!["/usr/share/containers/systemd".into(), "/etc/containers/systemd".into()];
    }
    if Command::new("skopeo").arg("--version").output().is_err() {
        eprintln!("capture-quadlet-digests: skopeo unavailable");
        return 125;
    }
    let plan = std::env::var("MIOS_BAKE_PLAN").unwrap_or_else(|_| "/usr/libexec/mios/mios-bake-plan".into());
    let (mut inspected, mut failed) = (0, 0);
    for dir in dirs {
        let mut files: Vec<PathBuf> = match fs::read_dir(&dir) {
            Ok(r) => r.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "container")).collect(),
            Err(_) => continue,
        };
        files.sort();
        for q in files {
            let text = fs::read_to_string(&q).unwrap_or_default();
            let Some(img) = text.lines().find_map(|l| l.strip_prefix("Image=")).map(str::to_string) else { continue };
            if img.starts_with("localhost/") {
                println!("[SKIP] Registry digest for locally-built image {img}");
                continue;
            }
            inspected += 1;
            let resolved = Command::new(&plan).args(["latest-image", &img]).output().ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|s| !s.is_empty());
            let Some(resolved) = resolved else {
                eprintln!("[FAIL] Registry image {img} could not resolve its floating release");
                failed += 1;
                continue;
            };
            let mut via = String::new();
            let (mut digest, err) = skopeo_digest(&resolved).unwrap_or_default();
            if !valid_digest(&digest) || digest.is_empty() {
                digest.clear();
                let registry = resolved.split('/').next().unwrap_or("");
                if let (Some(m), true) = (mirrors.get(registry), err.to_lowercase().contains("toomanyrequests")) {
                    let rest = resolved.split_once('/').map(|x| x.1).unwrap_or("");
                    if let Some((d, _)) = skopeo_digest(&format!("{m}/{rest}")) {
                        digest = d;
                        via = format!(" via {m}");
                    }
                }
            }
            if !valid_digest(&digest) {
                eprintln!("[FAIL] Registry image {resolved} has no verified SHA-256 digest");
                failed += 1;
                continue;
            }
            if !via.is_empty() {
                println!("[INFO] Registry image {resolved} rate-limited; digest read{via}");
            }
            let name = q.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if let Err(e) = record(&manifest_path(), &format!("quadlet:{name}"), &resolved, &format!("{digest}{via}"), &crate::phase_log::timestamp()) {
                eprintln!("[FAIL] {e}");
                failed += 1;
            }
        }
    }
    if inspected == 0 {
        eprintln!("capture-quadlet-digests: no registry image digest subjects discovered");
        return 125;
    }
    i32::from(failed > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn good_rows_reach_both_files_and_bad_ones_neither() {
        let dir = tempfile::tempdir().unwrap();
        let tsv = dir.path().join("v.tsv");
        let json = dir.path().join("v.tsv.json");
        for bad in [["", "1", ""], ["a", " ", ""], ["a\tb", "1", ""], ["a", "1\n2", ""], ["a", "1", "x\ry"]] {
            assert!(record(&tsv, bad[0], bad[1], bad[2], "now").is_err(), "{bad:?}");
        }
        assert_eq!(run_record(&["only".into()]), 2);
        assert!(!tsv.exists() && !json.exists());

        record(&tsv, "kernel", "6.1", "from base", "now").unwrap();
        record(&tsv, "mios", "1.0", "", "later").unwrap();
        let written = fs::read_to_string(&tsv).unwrap();
        assert_eq!(written, format!("{HEADER}\nkernel\t6.1\tfrom base\tnow\nmios\t1.0\t\tlater\n"));
        let listed: serde_json::Value = serde_json::from_str(&fs::read_to_string(&json).unwrap()).unwrap();
        assert_eq!(listed[0]["component"], "kernel");
        assert_eq!(listed[1]["recorded_at"], "later");
        assert_eq!(listed.as_array().unwrap().len(), 2);
    }
}
