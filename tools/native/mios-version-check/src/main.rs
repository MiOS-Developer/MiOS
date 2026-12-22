// AI-hint: Rust native tool for version SSOT verification (WS-LANG / ADR-0011 / task_1078).
// Port of automation/98-drift-checks.sh check_version_ssot (task_2059): VERSION, every *Containerfile*
// ARG MIOS_VERSION, usr/lib/os-release (VERSION/BUILD_ID/IMAGE_VERSION/OSTREE_VERSION/PRETTY_NAME/CPE_NAME/
// VERSION_ID/PLATFORM_ID) and every Cargo manifest version against mios.toml [meta].mios_version.
// The stray-literal scan stays in `mios-gate version-literals-ssot` (ADR-0021), not here.

#![deny(clippy::unwrap_used, clippy::panic, clippy::todo)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::panic))]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

fn find_repo_root() -> PathBuf {
    if let Ok(root) = env::var("MIOS_DRIFT_ROOT") {
        if !root.is_empty() {
            return PathBuf::from(root);
        }
    }

    let mut dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        if dir.join("VERSION").exists() && dir.join("usr/share/mios/mios.toml").exists() {
            return dir;
        }
        if !dir.pop() {
            break;
        }
    }
    PathBuf::from(".")
}

fn first_assign(path: &Path, key: &str) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    content.lines().find_map(|l| {
        let t = l.trim_start();
        let rest = t.strip_prefix(key)?;
        let rest = rest.trim_start().strip_prefix('=')?;
        Some(rest.trim().to_string())
    })
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    let v = v.strip_prefix('"').unwrap_or(v);
    v.trim_end().trim_end_matches('"').to_string()
}

/// mios.toml `[meta].mios_version`: first `mios_version` line, first quoted string.
fn extract_toml_version(path: &Path) -> Option<String> {
    let raw = first_assign(path, "mios_version")?;
    let start = raw.find('"')? + 1;
    let end = raw[start..].find('"')? + start;
    Some(raw[start..end].to_string())
}

/// `[versions].fedora` in mios.toml.
fn extract_fedora(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_versions = false;
    for l in content.lines() {
        if l.starts_with('[') {
            in_versions = l == "[versions]";
            continue;
        }
        if in_versions {
            if let Some(rest) = l.trim_start().strip_prefix("fedora") {
                if let Some(v) = rest.trim_start().strip_prefix('=') {
                    let start = v.find('"')? + 1;
                    let end = v[start..].find('"')? + start;
                    return Some(v[start..end].to_string());
                }
            }
        }
    }
    None
}

fn extract_containerfile_version(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    content.lines().find_map(|l| {
        let rest = l.strip_prefix("ARG")?;
        if !rest.starts_with(char::is_whitespace) {
            return None;
        }
        let rest = rest.trim_start().strip_prefix("MIOS_VERSION=")?;
        Some(rest.split_whitespace().next().unwrap_or("").to_string())
    })
}

fn osr_value(content: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    content
        .lines()
        .find_map(|l| l.strip_prefix(prefix.as_str()).map(unquote))
}

fn containerfiles(root: &Path) -> Vec<String> {
    let git = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "*Containerfile*"])
        .output();
    if let Ok(o) = git {
        let listed: Vec<String> = String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(str::to_string)
            .collect();
        if o.status.success() && !listed.is_empty() {
            return listed;
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p.is_dir() {
                if name != ".git" && name != "target" {
                    stack.push(p);
                }
            } else if name.contains("Containerfile") {
                if let Ok(r) = p.strip_prefix(root) {
                    out.push(r.to_string_lossy().to_string());
                }
            }
        }
    }
    out.sort();
    out
}

fn manifest_version(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_pkg = false;
    for l in content.lines() {
        if l.starts_with('[') {
            in_pkg = l == "[package]" || l == "[workspace.package]";
            continue;
        }
        if in_pkg {
            if let Some(rest) = l.trim_start().strip_prefix("version") {
                if let Some(v) = rest.trim_start().strip_prefix('=') {
                    let v = v.trim_start();
                    if let Some(v) = v.strip_prefix('"') {
                        return v.find('"').map(|e| v[..e].to_string());
                    }
                }
            }
        }
    }
    None
}

fn manifests(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in ["tools/native", "src/mios-rs"] {
        let b = root.join(base);
        out.push(b.join("Cargo.toml"));
        if let Ok(rd) = fs::read_dir(&b) {
            let mut subs: Vec<PathBuf> =
                rd.flatten().map(|e| e.path().join("Cargo.toml")).collect();
            subs.sort();
            out.extend(subs);
        }
    }
    out
}

/// Every drift violation, in the 4-space-indented form check_version_ssot prints.
/// Err = the SSOT itself is unreadable.
fn check(root: &Path) -> Result<Vec<String>, String> {
    let toml = root.join("usr/share/mios/mios.toml");
    let ssot = extract_toml_version(&toml)
        .filter(|v| !v.is_empty())
        .ok_or("version SSOT: mios.toml [meta].mios_version is empty/unparseable")?;
    let mut bad = Vec::new();

    let vfile: String = fs::read_to_string(root.join("VERSION"))
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if vfile != ssot {
        bad.push(format!("    VERSION file = [{vfile}], expected [{ssot}]"));
    }

    for cf in containerfiles(root) {
        let p = root.join(&cf);
        if !p.is_file() {
            continue;
        }
        if let Some(v) = extract_containerfile_version(&p).filter(|v| !v.is_empty() && *v != ssot) {
            bad.push(format!(
                "    {cf} ARG MIOS_VERSION default = [{v}], expected [{ssot}]"
            ));
        }
    }

    if let Ok(osr) = fs::read_to_string(root.join("usr/lib/os-release")) {
        for key in ["VERSION", "BUILD_ID", "IMAGE_VERSION", "OSTREE_VERSION"] {
            if let Some(v) = osr_value(&osr, key).filter(|v| !v.is_empty() && *v != ssot) {
                bad.push(format!("    os-release {key} = [{v}], expected [{ssot}]"));
            }
        }
        let tail = |key: &str, marker: &str| {
            osr_value(&osr, key).and_then(|raw| {
                raw.rfind(marker)
                    .map(|i| raw[i + marker.len()..].to_string())
            })
        };
        if let Some(v) = tail("PRETTY_NAME", "MiOS ").filter(|v| !v.is_empty() && *v != ssot) {
            bad.push(format!(
                "    os-release PRETTY_NAME version = [{v}], expected [{ssot}]"
            ));
        }
        if let Some(v) = tail("CPE_NAME", ":mios:").filter(|v| !v.is_empty() && *v != ssot) {
            bad.push(format!(
                "    os-release CPE_NAME version = [{v}], expected [{ssot}]"
            ));
        }
        let fedora = extract_fedora(&toml).unwrap_or_default();
        let vid = osr_value(&osr, "VERSION_ID").unwrap_or_default();
        if vid != fedora {
            bad.push(format!(
                "    os-release VERSION_ID = [{vid}], expected [{fedora}] ([versions].fedora; too many dots if MiOS's release)"
            ));
        }
        let pid = osr_value(&osr, "PLATFORM_ID").unwrap_or_default();
        if fedora.is_empty() {
            bad.push("    mios.toml [versions].fedora is empty/unparseable".to_string());
        } else if pid != format!("platform:f{fedora}") {
            bad.push(format!(
                "    os-release PLATFORM_ID = [{pid}], expected [platform:f{fedora}] ([versions].fedora)"
            ));
        }
    }

    for m in manifests(root) {
        if let Some(v) = manifest_version(&m).filter(|v| *v != ssot) {
            let rel = m
                .strip_prefix(root)
                .unwrap_or(&m)
                .to_string_lossy()
                .to_string();
            bad.push(format!("    {rel} version = [{v}], expected [{ssot}]"));
        }
    }
    Ok(bad)
}

fn main() {
    let root = find_repo_root();
    match check(&root) {
        Err(e) => {
            eprintln!("[mios-version-check] ERROR: {e}");
            exit(2);
        }
        Ok(bad) if !bad.is_empty() => {
            for l in &bad {
                eprintln!("{l}");
            }
            eprintln!("[mios-version-check] VIOLATION: version drift from SSOT mios.toml [meta].mios_version ({} surface(s))", bad.len());
            exit(1);
        }
        Ok(_) => println!("[mios-version-check] PASS: version SSOT verified"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str, os_ver: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mios_vc_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("usr/share/mios")).unwrap();
        fs::create_dir_all(d.join("usr/lib")).unwrap();
        fs::write(d.join("VERSION"), "1.2.3\n").unwrap();
        fs::write(
            d.join("usr/share/mios/mios.toml"),
            "[meta]\nmios_version = \"1.2.3\"\n[versions]\nfedora = \"45\"\n",
        )
        .unwrap();
        fs::write(d.join("Containerfile"), "ARG MIOS_VERSION=1.2.3\n").unwrap();
        fs::write(
            d.join("usr/lib/os-release"),
            format!("VERSION=\"{os_ver}\"\nVERSION_ID=\"45\"\nPLATFORM_ID=\"platform:f45\"\nPRETTY_NAME=\"MiOS {os_ver}\"\nCPE_NAME=\"cpe:/o:x:mios:{os_ver}\"\nBUILD_ID=\"{os_ver}\"\n"),
        )
        .unwrap();
        d
    }

    #[test]
    fn clean_tree_passes_and_each_surface_drift_is_raised() {
        let d = scratch("ok", "1.2.3");
        assert_eq!(check(&d).unwrap(), Vec::<String>::new());
        let d2 = scratch("bad", "9.9.9");
        let bad = check(&d2).unwrap();
        assert_eq!(bad.len(), 4, "{bad:?}");
        fs::write(d2.join("Containerfile"), "ARG MIOS_VERSION=0.0.1\n").unwrap();
        assert!(check(&d2)
            .unwrap()
            .iter()
            .any(|l| l.contains("Containerfile ARG")));
        let _ = fs::remove_dir_all(d);
        let _ = fs::remove_dir_all(d2);
    }

    #[test]
    fn extract_toml_version_reads_first_assignment() {
        let d = scratch("toml", "1.2.3");
        assert_eq!(
            extract_toml_version(&d.join("usr/share/mios/mios.toml")),
            Some("1.2.3".to_string())
        );
        let _ = fs::remove_dir_all(d);
    }
}
