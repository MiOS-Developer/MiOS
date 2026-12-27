// AI-hint: Native boot-cycle diff accrual CLI; classifies persisted change paths and writes the operator review ledger.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/deploy/diff_accrual.py, usr/lib/systemd/system/mios-diff-accrue.service
// AI-functions: main, run, parse_options, paths_from_ssot, build_ledger, ingest_snapshots, classify_risk

#![forbid(unsafe_code)]

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const SAFE_PATTERNS: &[&str] = &[
    ".config/*",
    "config/*",
    "etc/skel/*",
    "var/lib/mios/ai/skills/*",
    "etc/NetworkManager/system-connections/*",
    "usr/share/doc/*",
    "usr/share/mios/themes/*",
    "*.md",
];

const HIGH_RISK_PATTERNS: &[&str] = &[
    "etc/pam.d/*",
    "etc/shadow*",
    "etc/sudoers*",
    "usr/bin/*",
    "usr/sbin/*",
    "usr/lib/systemd/*",
    "etc/systemd/*",
    "etc/kargs.d/*",
    "etc/kernel/*",
    "etc/nftables/*",
    "usr/share/mios/security/egress.nft",
    "etc/containers/*",
    "etc/crio/*",
];

#[derive(Debug)]
struct Options {
    snapshots_dir: PathBuf,
    ledger_path: PathBuf,
    dry_run: bool,
    json_output: bool,
    verbose: bool,
}

fn main() -> ExitCode {
    match run(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mios-diff-accrue: {error}");
            ExitCode::from(2)
        }
    }
}

fn run(args: &[String]) -> Result<(), String> {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" {
        print_usage();
        return Ok(());
    }
    if args[0] != "accrue" {
        return Err("usage: mios-diff-accrue accrue [--snapshots-dir DIR] [--ledger-out FILE] [--dry-run] [--json] [--verbose]".into());
    }

    let (default_snapshots, default_ledger) = paths_from_ssot()?;
    let options = parse_options(args, default_snapshots, default_ledger)?;
    let ledger = build_ledger(&options.snapshots_dir, options.verbose)?;
    if !options.dry_run {
        let bytes = serde_json::to_vec_pretty(&ledger)
            .map_err(|error| format!("cannot serialize accrued ledger: {error}"))?;
        mios_resolver::atomic_write::write_atomic(&options.ledger_path, &bytes)
            .map_err(|error| format!("cannot write {}: {error}", options.ledger_path.display()))?;
    }

    if options.json_output {
        let output = json!({"status": "ok", "ledger": ledger});
        println!(
            "{}",
            serde_json::to_string_pretty(&output).map_err(|e| e.to_string())?
        );
    } else {
        println!(
            "[diff-accrual] {} changes (Safe: {}, High-Risk: {}, Review: {}){}",
            count(&ledger, "total_diffs"),
            count(&ledger, "safe_count"),
            count(&ledger, "high_risk_count"),
            count(&ledger, "review_count"),
            if options.dry_run {
                " (dry run)".to_string()
            } else {
                format!("; ledger {}", options.ledger_path.display())
            }
        );
    }
    Ok(())
}

fn print_usage() {
    println!("usage: mios-diff-accrue accrue [--snapshots-dir DIR] [--ledger-out FILE] [--dry-run] [--json] [--verbose]");
}

fn paths_from_ssot() -> Result<(PathBuf, PathBuf), String> {
    let doc = mios_resolver::resolve_merged(None, false)
        .map_err(|error| format!("cannot resolve layered mios.toml: {error}"))?;
    let table = doc
        .get("diff_accrual")
        .and_then(|value| value.as_table())
        .ok_or_else(|| "missing [diff_accrual] in layered mios.toml".to_string())?;
    let path = |key: &str| -> Result<PathBuf, String> {
        table
            .get(key)
            .and_then(|value| value.as_str())
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| format!("[diff_accrual].{key} must be a nonempty path"))
    };
    Ok((path("snapshot_dir")?, path("ledger_path")?))
}

fn parse_options(
    args: &[String],
    snapshots_dir: PathBuf,
    ledger_path: PathBuf,
) -> Result<Options, String> {
    let mut result = Options {
        snapshots_dir,
        ledger_path,
        dry_run: false,
        json_output: false,
        verbose: false,
    };
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--snapshots-dir" | "--snapshot-dir" => {
                index += 1;
                result.snapshots_dir = PathBuf::from(argument(args, index, "--snapshots-dir")?);
            }
            "--ledger-out" | "--ledger" | "--out" => {
                index += 1;
                result.ledger_path = PathBuf::from(argument(args, index, "--ledger-out")?);
            }
            "--dry-run" => result.dry_run = true,
            "--json" => result.json_output = true,
            "--verbose" | "-v" => result.verbose = true,
            option => return Err(format!("unknown option {option:?}")),
        }
        index += 1;
    }
    Ok(result)
}

fn argument<'a>(args: &'a [String], index: usize, option: &str) -> Result<&'a str, String> {
    args.get(index)
        .map(String::as_str)
        .filter(|value| !value.starts_with('-'))
        .ok_or_else(|| format!("{option} requires a path"))
}

fn build_ledger(snapshots_dir: &Path, verbose: bool) -> Result<Value, String> {
    let accrued = ingest_snapshots(snapshots_dir, verbose)?;
    let mut entries: Vec<Value> = accrued.into_values().collect();
    entries.sort_by(|left, right| {
        risk_rank(left).cmp(&risk_rank(right)).then_with(|| {
            left.get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .cmp(
                    right
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                )
        })
    });
    let safe = selected(&entries, "safe");
    let high_risk = selected(&entries, "high-risk");
    let review = selected(&entries, "review");
    Ok(json!({
        "schema_version": "1.0",
        "generated_at": OffsetDateTime::now_utc()
            .format(&Rfc3339)
            .map_err(|error| format!("cannot format ledger timestamp: {error}"))?,
        "total_diffs": entries.len(),
        "total_accrued": entries.len(),
        "safe_count": safe.len(),
        "high_risk_count": high_risk.len(),
        "review_count": review.len(),
        "safe_diffs": safe,
        "high_risk_diffs": high_risk,
        "review_diffs": review,
        "entries": entries,
        "status": "ready_for_review"
    }))
}

fn ingest_snapshots(
    snapshots_dir: &Path,
    verbose: bool,
) -> Result<BTreeMap<String, Value>, String> {
    let directory = match fs::read_dir(snapshots_dir) {
        Ok(directory) => directory,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("cannot read {}: {error}", snapshots_dir.display())),
    };
    let mut files = Vec::new();
    for entry in directory {
        let entry = entry.map_err(|error| format!("cannot enumerate snapshots: {error}"))?;
        let path = entry.path();
        if entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
            && path.extension().and_then(|value| value.to_str()) == Some("json")
        {
            files.push(path);
        }
    }
    files.sort();

    let mut accrued = BTreeMap::new();
    for file in files {
        let snapshot = match fs::read_to_string(&file)
            .map_err(|error| format!("{}: {error}", file.display()))
            .and_then(|text| {
                serde_json::from_str::<Value>(&text).map_err(|error| error.to_string())
            }) {
            Ok(snapshot) => snapshot,
            Err(error) if verbose => {
                eprintln!(
                    "[diff-accrual] skipped invalid snapshot {}: {error}",
                    file.display()
                );
                continue;
            }
            Err(_) => continue,
        };
        let changes = snapshot
            .get("changes")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
            .or_else(|| snapshot.get("files").and_then(Value::as_array));
        let Some(changes) = changes else { continue };
        for change in changes {
            let Some(path) = change.get("path").and_then(Value::as_str) else {
                continue;
            };
            let path = normalize_path(path);
            if path.is_empty() {
                continue;
            }
            let entry = json!({
                "path": path,
                "status": change.get("status").cloned().unwrap_or_else(|| json!("M")),
                "type": change.get("type").cloned().unwrap_or_else(|| json!("modified")),
                "size_bytes": change.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
                "risk": classify_risk(&path),
                "last_observed": snapshot.get("timestamp").cloned().unwrap_or(Value::Null),
                "boot_id": snapshot.get("boot_id").cloned().unwrap_or(Value::Null),
            });
            accrued.insert(path, entry);
        }
    }
    Ok(accrued)
}

fn normalize_path(path: &str) -> String {
    let mut normalized = path.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    normalized.trim_start_matches('/').to_string()
}

fn classify_risk(path: &str) -> &'static str {
    for pattern in HIGH_RISK_PATTERNS {
        if glob_matches(pattern, path) {
            return "high-risk";
        }
    }
    for pattern in SAFE_PATTERNS {
        if glob_matches(pattern, path) {
            return "safe";
        }
    }
    if path.starts_with("etc/") {
        "high-risk"
    } else {
        "review"
    }
}

fn glob_matches(pattern: &str, path: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == path;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut cursor = 0;
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        let remainder = &path[cursor..];
        let Some(found) = remainder.find(part) else {
            return false;
        };
        if index == 0 && !pattern.starts_with('*') && found != 0 {
            return false;
        }
        cursor += found + part.len();
    }
    pattern.ends_with('*') || cursor == path.len()
}

fn risk_rank(entry: &Value) -> u8 {
    match entry.get("risk").and_then(Value::as_str) {
        Some("high-risk") => 0,
        Some("review") => 1,
        _ => 2,
    }
}

fn selected(entries: &[Value], risk: &str) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry.get("risk").and_then(Value::as_str) == Some(risk))
        .cloned()
        .collect()
}

fn count(ledger: &Value, field: &str) -> usize {
    ledger.get(field).and_then(Value::as_u64).unwrap_or(0) as usize
}

#[cfg(test)]
mod tests {
    use super::{build_ledger, classify_risk};
    use serde_json::json;
    use std::fs;

    #[test]
    fn classifies_safe_and_high_risk_boot_paths() {
        assert_eq!(classify_risk("etc/skel/.bashrc"), "safe");
        assert_eq!(classify_risk("var/lib/mios/ai/skills/agent.md"), "safe");
        assert_eq!(
            classify_risk("etc/NetworkManager/system-connections/home.nmconnection"),
            "safe"
        );
        assert_eq!(classify_risk("usr/bin/mios-helper"), "high-risk");
        assert_eq!(classify_risk("etc/kargs.d/10-iommu.conf"), "high-risk");
        assert_eq!(classify_risk("etc/pam.d/system-auth"), "high-risk");
        assert_eq!(classify_risk("etc/pam.d/README.md"), "high-risk");
        assert_eq!(classify_risk("var/lib/mios/unknown/file"), "review");
    }

    #[test]
    fn accrues_latest_change_into_structured_risk_ledger() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = tempfile::tempdir()?;
        let snapshot = json!({
            "timestamp": "20261226T120000Z",
            "boot_id": "previous-boot",
            "changes": [
                {"path": "var/lib/mios/ai/skills/example.md", "status": "??", "type": "untracked"},
                {"path": "etc/pam.d/system-auth", "status": "M ", "type": "modified"}
            ]
        });
        fs::write(
            directory.path().join("prior-boot.json"),
            serde_json::to_vec(&snapshot)?,
        )?;
        let ledger = build_ledger(directory.path(), false)?;
        assert_eq!(ledger["total_diffs"], 2);
        assert_eq!(ledger["safe_count"], 1);
        assert_eq!(ledger["high_risk_count"], 1);
        assert_eq!(ledger["status"], "ready_for_review");
        Ok(())
    }
}
