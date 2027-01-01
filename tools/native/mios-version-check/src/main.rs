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

fn unquote(v: &str) -> String {
    let v = v.trim();
    let v = v.strip_prefix('"').unwrap_or(v);
    v.trim_end().trim_end_matches('"').to_string()
}

/// mios.toml `[meta].mios_version`: strictly inside `[meta]`, rejecting empty or duplicate definitions (task_3208).
fn extract_toml_version(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let mut in_meta = false;
    let mut found: Option<String> = None;
    for l in content.lines() {
        let trimmed = l.trim();
        if trimmed.starts_with('[') {
            in_meta = trimmed == "[meta]";
            continue;
        }
        if !in_meta {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("mios_version") {
            let Some(v) = rest.trim_start().strip_prefix('=') else {
                continue;
            };
            let start = v.find('"')? + 1;
            let end = v[start..].find('"')? + start;
            let val = v[start..end].trim();
            if val.is_empty() || found.is_some() {
                return None;
            }
            found = Some(val.to_string());
        }
    }
    found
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

/// The cut check_version_ssot takes from the first `KEY=` line with
/// `sed -E 's/.*<marker>//; s/"[[:space:]]*$//'`: the text after the last marker, or the whole
/// line when the marker is absent, so a line that lost its marker is still reported.
fn osr_tail(content: &str, key: &str, marker: &str) -> Option<String> {
    let prefix = format!("{key}=");
    let line = content.lines().find(|l| l.starts_with(prefix.as_str()))?;
    let cut = line
        .rfind(marker)
        .map_or(line, |i| &line[i + marker.len()..]);
    let cut = cut.trim_end().strip_suffix('"').unwrap_or(cut);
    Some(cut.to_string())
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
            // The entry's own type, as `find -type f` reads it: a symlink is neither followed
            // (a link to a parent directory would never end) nor counted as a file.
            let Ok(kind) = e.file_type() else { continue };
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if kind.is_dir() {
                if name != ".git" && name != "target" {
                    stack.push(p);
                }
            } else if kind.is_file() && name.contains("Containerfile") {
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
        if let Some(v) =
            osr_tail(&osr, "PRETTY_NAME", "MiOS ").filter(|v| !v.is_empty() && *v != ssot)
        {
            bad.push(format!(
                "    os-release PRETTY_NAME version = [{v}], expected [{ssot}]"
            ));
        }
        if let Some(v) =
            osr_tail(&osr, "CPE_NAME", ":mios:").filter(|v| !v.is_empty() && *v != ssot)
        {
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
        if let Some(v) = manifest_version(&m).filter(|v| !v.is_empty() && *v != ssot) {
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

pub fn main() {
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
    fn os_release_line_without_its_marker_is_still_raised() {
        assert_eq!(
            osr_tail("PRETTY_NAME=\"MiOS 1.2.3\"  \n", "PRETTY_NAME", "MiOS "),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            osr_tail("PRETTY_NAME=\"Other 1.2.3\"\n", "PRETTY_NAME", "MiOS "),
            Some("PRETTY_NAME=\"Other 1.2.3".to_string())
        );
        assert_eq!(
            osr_tail("VERSION=\"1.2.3\"\n", "PRETTY_NAME", "MiOS "),
            None
        );
        let d = scratch("marker", "1.2.3");
        let osr = d.join("usr/lib/os-release");
        let text = fs::read_to_string(&osr).unwrap();
        fs::write(
            &osr,
            text.replace("MiOS 1.2.3", "Other 1.2.3")
                .replace(":mios:", ":other:"),
        )
        .unwrap();
        let bad = check(&d).unwrap();
        assert!(
            bad.iter()
                .any(|l| l.contains("os-release PRETTY_NAME version = [")),
            "{bad:?}"
        );
        assert!(
            bad.iter()
                .any(|l| l.contains("os-release CPE_NAME version = [")),
            "{bad:?}"
        );
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn every_surface_is_compared_on_its_own() {
        let d = scratch("each", "1.2.3");
        let os_release = d.join("usr/lib/os-release");
        let more = "IMAGE_VERSION=\"1.2.3\"\nOSTREE_VERSION=\"1.2.3\"\n";
        let osr = fs::read_to_string(&os_release).unwrap() + more;
        fs::write(&os_release, osr).unwrap();
        fs::write(d.join("Containerfile.alt"), "ARG MIOS_VERSION=1.2.3\n").unwrap();
        fs::create_dir_all(d.join("tools/native/crate-a")).unwrap();
        for (file, table) in [
            ("tools/native/Cargo.toml", "workspace.package"),
            ("tools/native/crate-a/Cargo.toml", "package"),
        ] {
            fs::write(d.join(file), format!("[{table}]\nversion = \"1.2.3\"\n")).unwrap();
        }
        assert_eq!(check(&d).unwrap(), Vec::<String>::new());
        // File|text|its replacement|what the violation names.
        let rows = r#"VERSION|1.2.3|9.9.9|VERSION file
Containerfile|1.2.3|9.9.9|Containerfile ARG MIOS_VERSION
Containerfile.alt|1.2.3|9.9.9|Containerfile.alt ARG MIOS_VERSION
usr/lib/os-release|VERSION="1.2.3|VERSION="9.9.9|os-release VERSION =
usr/lib/os-release|BUILD_ID="1.2.3|BUILD_ID="9.9.9|os-release BUILD_ID
usr/lib/os-release|IMAGE_VERSION="1.2.3|IMAGE_VERSION="9.9.9|os-release IMAGE_VERSION
usr/lib/os-release|OSTREE_VERSION="1.2.3|OSTREE_VERSION="9.9.9|os-release OSTREE_VERSION
usr/lib/os-release|MiOS 1.2.3|MiOS 9.9.9|os-release PRETTY_NAME
usr/lib/os-release|:mios:1.2.3|:mios:9.9.9|os-release CPE_NAME
usr/lib/os-release|VERSION_ID="45|VERSION_ID="1.2.3|os-release VERSION_ID
usr/lib/os-release|platform:f45|platform:f44|os-release PLATFORM_ID
tools/native/Cargo.toml|1.2.3|9.9.9|tools/native/Cargo.toml version
tools/native/crate-a/Cargo.toml|1.2.3|9.9.9|tools/native/crate-a/Cargo.toml version"#;
        for row in rows.lines() {
            let [file, from, to, named] = row.split('|').collect::<Vec<_>>()[..] else {
                panic!("{row}");
            };
            let good = fs::read_to_string(d.join(file)).unwrap();
            assert!(good.contains(from), "{file} has no {from}");
            fs::write(d.join(file), good.replacen(from, to, 1)).unwrap();
            let bad = check(&d).unwrap();
            assert!(
                matches!(&bad[..], [one] if one.contains(named)),
                "{file} {to}: {bad:?}"
            );
            fs::write(d.join(file), good).unwrap();
        }
        fs::write(d.join("usr/share/mios/mios.toml"), "[meta]\n").unwrap();
        assert!(check(&d).unwrap_err().contains("empty/unparseable"));
        let _ = fs::remove_dir_all(d);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_walk_does_not_follow_a_symlink_loop() {
        let d = scratch("loop", "1.2.3");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(
            d.join("sub/Containerfile.inner"),
            "ARG MIOS_VERSION=1.2.3\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&d, d.join("sub/up")).unwrap();
        std::os::unix::fs::symlink(d.join("Containerfile"), d.join("Containerfile.link")).unwrap();
        let found = containerfiles(&d);
        assert!(
            found.contains(&"sub/Containerfile.inner".to_string()),
            "{found:?}"
        );
        assert!(
            found
                .iter()
                .all(|f| !f.contains("up/") && f != "Containerfile.link"),
            "{found:?}"
        );
        let _ = fs::remove_dir_all(d);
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
