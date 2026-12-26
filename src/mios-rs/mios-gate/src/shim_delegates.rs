// AI-hint: Verify the executable of each crate-backed shim against Cargo's workspace binary targets.
// AI-related: automation/98-drift-checks.sh, usr/share/mios/mios.toml [langx.ported], tests/test-drift-gate.py
use crate::Report;
use serde_json::Value;
use std::{collections::BTreeSet, path::Path, process::Command};

fn binaries(root: &Path) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    for workspace in ["tools/native", "src/mios-rs"] {
        let dir = root.join(workspace);
        if !dir.join("Cargo.toml").is_file() {
            continue;
        }
        // Cargo resolves member globs, exclusions and custom binary paths. No dependency fetches.
        let out = Command::new("cargo")
            .current_dir(&dir)
            .args([
                "metadata",
                "--offline",
                "--locked",
                "--no-deps",
                "--format-version",
                "1",
            ])
            .output()
            .map_err(|e| format!("{workspace}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{workspace}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let meta: Value = serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
        for package in meta["packages"]
            .as_array()
            .ok_or("missing Cargo packages")?
        {
            let name = package["name"].as_str().ok_or("missing package name")?;
            for target in package["targets"].as_array().ok_or("missing targets")? {
                if target["name"] == name
                    && target["kind"][0] == "bin"
                    && target["src_path"]
                        .as_str()
                        .is_some_and(|p| Path::new(p).is_file())
                {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    Ok(names)
}

fn inspect(root: &Path, findings: &mut Vec<String>) -> Result<usize, String> {
    let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml"))
        .map_err(|e| e.to_string())?;
    let cfg = text.parse::<toml::Value>().map_err(|e| e.to_string())?;
    let Some(entries) = cfg.get("langx").and_then(|v| v.get("ported")) else {
        return Ok(0);
    };
    let mut count = 0;
    let bins = binaries(root)?;
    for (verb, entry) in entries.as_table().ok_or("invalid langx.ported")? {
        let Some(value) = entry.get("crate") else {
            continue;
        };
        let name = value.as_str().ok_or("invalid crate name")?;
        count += 1;
        if !bins.contains(name) {
            findings.push(format!(
                "{verb}: {name} is not a workspace member with a matching binary target"
            ));
        }
        let rel = entry.get("bash").and_then(|v| v.as_str()).unwrap_or("");
        let Ok(body) = std::fs::read_to_string(root.join(rel)) else {
            findings.push(format!("{verb}: shim {rel} is missing"));
            continue;
        };
        // Only the executable word counts, never an argument, comment or later unreachable exec.
        let exec = body
            .lines()
            .map(str::trim)
            .find(|s| !s.is_empty() && !s.starts_with('#') && !s.starts_with("set -"));
        let mut words = exec.unwrap_or_default().split_whitespace();
        let path = format!(r"(?:/(?:[\w.-]+/)*)?{}", regex::escape(name));
        let fallback = format!(r"\$\{{[A-Za-z_][A-Za-z_0-9]*:-{path}\}}");
        let pattern = format!(r#"^(?:{path}|'{path}'|"{path}"|{fallback}|"{fallback}")$"#);
        let re = regex::Regex::new(&pattern).map_err(|e| e.to_string())?;
        if words.next() != Some("exec") || !re.is_match(words.next().unwrap_or("")) {
            findings.push(format!(
                "{verb}: {rel} has no `exec` line dispatching to {name}"
            ));
        }
    }
    Ok(count)
}

pub fn check(root: &Path) -> Report {
    let mut findings = Vec::new();
    let result = inspect(root, &mut findings);
    Report {
        check: "shim-delegates".into(),
        ok: result.is_ok() && findings.is_empty(),
        summary: format!(
            "{} ported verb(s) exec a workspace-member crate",
            result.as_ref().copied().unwrap_or_default()
        ),
        could_not_run: result.err(),
        findings,
    }
}
