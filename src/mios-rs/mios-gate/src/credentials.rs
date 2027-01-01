// AI-hint: Law-11 extension gate: fails any credential literal baked into a world-readable unit this tree owns (git-tracked or not ignored; every file outside a checkout) whose exact path:KEY=value is not on the shrink-only register.
// AI-related: usr/share/mios/mios.toml, usr/share/containers/systemd, usr/lib/systemd/system, tools/native/mios-gen/src/pod_quadlets.rs

use crate::protected_refs::unquoted_words;
use crate::Report;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHECK: &str = "credential-literals";

/// Law 11 scans only .env files; a Quadlet is a world-readable unit under /usr
/// and carries the same hazard.
const UNIT_DIRS: [&str; 2] = ["usr/share/containers/systemd", "usr/lib/systemd/system"];

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// A credential-shaped variable name or an explicit key from [security.secret_keys].
/// Counters and feature flags are not credentials, however they are spelled.
fn is_credential_key(key: &str, explicit: &BTreeSet<String>) -> bool {
    if explicit.contains(key) {
        return true;
    }
    let looks = key.contains("PASSWORD")
        || key.contains("SECRET")
        || key.contains("APIKEY")
        || key.contains("API_KEY")
        || key.contains("TOKEN");
    if !looks {
        return false;
    }
    let not_cred = key.contains("MAX_TOKENS")
        || key.ends_with("_TOKENS")
        || key.starts_with("ENABLE_")
        || key.ends_with("_ENABLED")
        || key.contains("NUM_")
        || key.ends_with("_LIMIT");
    !not_cred
}

/// True when the value is a real baked literal rather than an indirection.
fn is_literal(val: &str) -> bool {
    if val.is_empty() || val.starts_with("${") || val.starts_with('%') {
        return false; // indirected through an env var or a systemd specifier
    }
    let lower = val.to_ascii_lowercase();
    if lower == "true" || lower == "false" {
        return false;
    }
    !val.chars().all(|c| c.is_ascii_digit())
}

/// Every KEY=VALUE on one unit line that could carry a credential.
///
/// `Environment=` is the declarative surface. `--env KEY=VALUE` on an Exec line
/// is the OTHER one, and scanning only the first measured the wrong property:
/// mios-agents.service hands its container a password as
/// `--env PASSWORD=${MIOS_IDENTITY_DEFAULT_PASSWORD}` on an ExecStart continuation.
///
/// Both carry several pairs per line and quote them (`Environment="K=v w" X=1`),
/// so they are read as systemd words: a quoted literal is still a literal.
///
/// Bare `-e` is deliberately NOT matched: it collides with ordinary flags such
/// as `bash -e`, and nothing in the corpus uses it to pass an environment pair.
fn credential_pairs(line: &str) -> Vec<(String, String)> {
    let trimmed = line.trim();
    let mut words = Vec::new();

    if let Some(rest) = trimmed.strip_prefix("Environment=") {
        words = unquoted_words(rest);
    }

    // A single Exec line can carry several `--env` flags, so walk them all
    // rather than taking the first.
    let mut hay = trimmed;
    while let Some(idx) = hay.find("--env") {
        let after = &hay[idx + "--env".len()..];
        hay = after;
        // `--env KEY=V` and `--env=KEY=V` both occur in podman invocations.
        let after = after.strip_prefix('=').unwrap_or(after);
        words.extend(unquoted_words(after).into_iter().next());
    }

    words
        .iter()
        .filter_map(|w| w.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out)?;
        } else if p.is_file() {
            out.push(p);
        }
    }
    Ok(())
}

/// The unit files this tree owns.
///
/// In a checkout that is what git tracks, or would track (untracked but not
/// ignored, so a new MiOS unit is scanned before it is added). This repository
/// is also a live root: on a deployed host usr/lib/systemd/system holds every
/// RPM's units next to MiOS's, and the libvirt `virtsecretd.service` line
/// `VIRTSECRETD_ARGS="--timeout 120"` (SECRET inside the daemon's name) read as
/// a MiOS credential literal. Those files are ignored by .gitignore, which is
/// how the tree already says they are not its own. The units MiOS renders are
/// ignored too, but .gitignore names each of those in full, so they count.
/// Outside a checkout (an exported tree, a test fixture) every file under the
/// unit directories is the tree's own, as before.
fn owned_unit_files(root: &Path) -> Result<(usize, Vec<PathBuf>), String> {
    let present = UNIT_DIRS.iter().filter(|d| root.join(d).is_dir()).count();
    if !root.join(".git").exists() {
        let mut files = Vec::new();
        for d in UNIT_DIRS.iter().filter(|d| root.join(d).is_dir()) {
            walk(&root.join(d), &mut files).map_err(|e| format!("cannot list {d}: {e}"))?;
        }
        return Ok((present, files));
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
        ])
        .args(UNIT_DIRS)
        .output()
        .map_err(|e| format!("cannot run git ls-files: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files failed, so the owned unit corpus is unknown: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut files: Vec<PathBuf> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| root.join(String::from_utf8_lossy(s).as_ref()))
        .collect();
    let ignored = root.join(".gitignore");
    if ignored.is_file() {
        let list = std::fs::read_to_string(&ignored).map_err(|e| format!(".gitignore: {e}"))?;
        let rendered = list.lines().filter_map(|line| line.strip_prefix('/'));
        files.extend(
            rendered
                .filter(|line| UNIT_DIRS.iter().any(|dir| line.starts_with(dir)))
                .map(|line| root.join(line)),
        );
    }
    files.retain(|p| p.is_file());
    files.sort();
    files.dedup();
    Ok((present, files))
}

pub fn check(root: &Path) -> Report {
    let ssot = root.join("usr/share/mios/mios.toml");
    if !ssot.is_file() {
        return cannot_run(format!("{} is missing", ssot.display()));
    }
    let Ok(text) = std::fs::read_to_string(&ssot) else {
        return cannot_run("usr/share/mios/mios.toml could not be read");
    };
    let Ok(val) = text.parse::<toml::Value>() else {
        return cannot_run("usr/share/mios/mios.toml did not parse");
    };

    let (present_dirs, files) = match owned_unit_files(root) {
        Ok(v) => v,
        Err(why) => return cannot_run(why),
    };
    // An empty scan is not a clean scan: a moved unit directory would otherwise
    // report "no credential literals" forever.
    if present_dirs == 0 || files.is_empty() {
        return cannot_run("no unit files were scanned, so nothing was compared");
    }

    let sec_table = val.get("security");
    let explicit_secrets: BTreeSet<String> = sec_table
        .and_then(|s| s.get("secret_keys"))
        .and_then(|sk| sk.get("keys"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut found: BTreeSet<String> = BTreeSet::new();
    for path in &files {
        let body = match std::fs::read(path) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => return cannot_run(format!("{} could not be read: {e}", path.display())),
        };
        // Forward slashes always: a backslash spelling made every entry read as
        // NEW on one host and as removed on the other, for an identical tree.
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        for line in body.lines() {
            for (key, value) in credential_pairs(line) {
                if !key
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    continue;
                }
                if !is_credential_key(&key, &explicit_secrets) {
                    continue;
                }
                let value = value.trim();
                if !is_literal(value) {
                    continue;
                }
                // The register pins the VALUE, not just the key. A key-only register
                // cannot tell the shipped placeholder from an operator's real
                // password baked in by a build-environment variable.
                found.insert(format!("{rel}:{key}={value}"));
            }
        }
    }

    let cfg = sec_table.and_then(|s| s.get("credential_literals"));
    let allowed: BTreeSet<String> = cfg
        .and_then(|c| c.get("grandfathered"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .collect()
        })
        .unwrap_or_default();

    let mut findings: Vec<String> = Vec::new();
    if let Some(sec) = sec_table {
        if let Some(sk) = sec.get("secret_keys") {
            let min_keys = sk.get("min_keys").and_then(|m| m.as_integer()).unwrap_or(0);
            if (explicit_secrets.len() as i64) < min_keys {
                findings.push(format!(
                    "[security.secret_keys] declares {} keys, below min_keys floor of {}",
                    explicit_secrets.len(),
                    min_keys
                ));
            }
        }
    }
    for e in &allowed {
        if !e.contains('=') {
            findings.push(format!(
                "{e}: register entry pins no value -- write it as path:KEY=value so a changed \
                 credential is a new finding rather than a silent pass"
            ));
        }
    }
    for f in found.difference(&allowed) {
        findings.push(format!(
            "NEW credential literal baked into a world-readable unit: {f}"
        ));
    }
    for f in allowed.difference(&found) {
        if f.contains('=') {
            findings.push(format!(
                "grandfathered entry no longer present (shrink the list): {f}"
            ));
        }
    }

    let ok = findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary: format!(
            "no new unit credential literals ({} grandfathered, shrink-only, {} unit file(s) scanned)",
            found.len(),
            files.len()
        ),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every pair a unit line carries, and whether its value is a baked literal.
    #[test]
    fn a_unit_line_yields_exactly_these_pairs() {
        type Row<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str, bool)]);
        let rows: &[Row] = &[
            (
                "an --env flag",
                "  --env PASSWORD=hunter2 \\",
                &[("PASSWORD", "hunter2", true)],
            ),
            (
                "an --env= flag",
                "  --env=PASSWORD=hunter2 \\",
                &[("PASSWORD", "hunter2", true)],
            ),
            (
                "an Environment= line",
                "Environment=PASSWORD=hunter2",
                &[("PASSWORD", "hunter2", true)],
            ),
            (
                "every --env flag on a line",
                "ExecStart=/usr/bin/podman run --env A=1 --env PASSWORD=x --env B=2",
                &[
                    ("A", "1", false),
                    ("PASSWORD", "x", true),
                    ("B", "2", false),
                ],
            ),
            (
                "every assignment on an Environment= line, quoted or not",
                "Environment=\"A_TOKEN=x y\" PASSWORD='hunter2' B=\"z\"",
                &[
                    ("A_TOKEN", "x y", true),
                    ("PASSWORD", "hunter2", true),
                    ("B", "z", true),
                ],
            ),
            (
                "a quoted --env pair",
                "ExecStart=podman run --env \"PASSWORD=hunter2\" image",
                &[("PASSWORD", "hunter2", true)],
            ),
            (
                "an indirected value is not a literal",
                "  --env PASSWORD=${MIOS_IDENTITY_DEFAULT_PASSWORD} \\",
                &[("PASSWORD", "${MIOS_IDENTITY_DEFAULT_PASSWORD}", false)],
            ),
            // `bash -e` is an ordinary flag, not an environment pair.
            (
                "a bare -e is not matched",
                "ExecStart=/bin/bash -e PASSWORD=x",
                &[],
            ),
        ];
        let mut failed = Vec::new();
        for (name, line, want) in rows {
            let pairs = credential_pairs(line);
            let got: Vec<_> = pairs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str(), is_literal(v)))
                .collect();
            if got != *want {
                failed.push(format!("{name}: want {want:?}, got {got:?}"));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
