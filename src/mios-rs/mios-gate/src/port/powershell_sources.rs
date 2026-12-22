// AI-hint: Checks PowerShell sources against the SSOT: installer and uninstaller artifacts agree, port fallbacks equal [ports], and byte-order marks match content.
// AI-related: Uninstall-MiOS.ps1, usr/share/mios/mios.toml, automation/98-drift-checks.sh
use super::support::{at, repr, repr_str, ssot, tracked, under, walk, Check, Walk, SSOT};
use regex::Regex;
use std::io::ErrorKind;
use std::path::Path;

pub const CHECKS: &[super::Named] = &[
    ("install-uninstall-symmetry", |c| {
        outcome(
            install_uninstall_symmetry(&c.root),
            "Uninstall-MiOS.ps1 removes every declared artifact, and no installer creates an undeclared one",
        )
    }),
    ("ps-port-fallback-ssot", |c| {
        outcome(
            ps_port_fallback_ssot(&c.root),
            "PowerShell port fallbacks all match mios.toml [ports]",
        )
    }),
    ("ps-encoding-and-bom", |c| {
        outcome(
            ps_encoding_and_bom(&c.root),
            "PowerShell BOMs match content: non-ASCII scripts carry one, ASCII scripts do not",
        )
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const UNINSTALLER: &str = "Uninstall-MiOS.ps1";

/// Each [windows.owned_artifacts] field, and the calls that remove such an artifact.
const REMOVERS: [(&str, &[&str]); 6] = [
    ("task_names", &["Unregister-ScheduledTask"]),
    ("service_names", &["sc.exe delete", "Remove-Service"]),
    ("process_names", &["Stop-Process"]),
    ("firewall_rules", &["Remove-NetFirewallRule"]),
    ("registry_roots", &["Remove-Item", "Remove-ItemProperty"]),
    ("shortcut_dirs", &["Remove-Item"]),
];

/// The calls that create an artifact; group 1 is its name.
const CREATORS: [(&str, &str); 3] = [
    (
        "task_names",
        r#"(?i)Register-ScheduledTask\b[^\n]*?-TaskName\s+["']([^"']+)["']"#,
    ),
    (
        "service_names",
        r#"(?i)(?:New-Service\b[^\n]*?-Name|sc\.exe\s+create)\s+["']?([A-Za-z0-9_.-]+)"#,
    ),
    (
        "firewall_rules",
        r#"(?i)New-NetFirewallRule\b[^\n]*?-DisplayName\s+["']([^"']+)["']"#,
    ),
];

fn outcome(findings: Result<Vec<String>, String>, clean: &str) -> Check {
    findings.map_or_else(Check::cannot_run, |found| Check::of(found, clean))
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// A file's bytes; None when it is not there (a deletion not yet staged, a dangling link).
fn bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Text with every line ending as `\n`: PowerShell sources mix `\r\n` and lone `\r`.
fn lines_lf(data: &[u8]) -> String {
    String::from_utf8_lossy(data)
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

/// Relative path and bytes of every .ps1 on disk, tracked or not.
fn scripts(root: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    // walk() passes over what it cannot list, which for the root would be an empty, clean scan.
    std::fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let mut found = Vec::new();
    for path in walk(root, Walk::default()) {
        let rel = under(&path, root);
        if rel.ends_with(".ps1") {
            found.extend(bytes(&path)?.map(|data| (rel, data)));
        }
    }
    Ok(found)
}

/// `task_names` as findings spell it: `task name`.
fn kind(field: &str) -> String {
    field.trim_end_matches('s').replace('_', " ")
}

/// The names declared under `field`; any shape but a list of strings is an error.
fn declared<'a>(owned: Option<&'a toml::Value>, field: &str) -> Result<Vec<&'a str>, String> {
    let Some(value) = owned.and_then(|o| o.get(field)) else {
        return Ok(Vec::new());
    };
    let names = value.as_array();
    names
        .and_then(|a| a.iter().map(toml::Value::as_str).collect())
        .ok_or_else(|| format!("{SSOT} [windows.owned_artifacts].{field} is not a list of strings"))
}

fn install_uninstall_symmetry(root: &Path) -> Result<Vec<String>, String> {
    let uninstaller = root.join(UNINSTALLER);
    if !uninstaller.is_file() {
        return Ok(vec![format!(
            "{UNINSTALLER} is missing; the Windows install has no uninstaller"
        )]);
    }
    let data = ssot(root)?;
    let owned = at(&data, "windows.owned_artifacts");
    let mut found = Vec::new();
    if owned
        .and_then(toml::Value::as_table)
        .is_none_or(|t| t.is_empty())
    {
        found.push("mios.toml [windows.owned_artifacts] is empty; the uninstaller has no SSOT to be checked against".to_owned());
    }
    let src = lines_lf(&std::fs::read(&uninstaller).map_err(|e| format!("{UNINSTALLER}: {e}"))?);

    // What the uninstaller matches by pattern covers a name it does not spell out.
    let mut sweeps = Vec::new();
    for m in regex(r"-match\s+'([^']*)'")?.captures_iter(&src) {
        sweeps.push(regex(&m[1]).map_err(|e| format!("{UNINSTALLER} -match pattern: {e}"))?);
    }
    for m in regex(r"-Filter\s+'([^']*)'")?.captures_iter(&src) {
        sweeps.push(regex(&regex::escape(&m[1]).replace(r"\*", ".*"))?);
    }
    for (field, verbs) in REMOVERS {
        let names = declared(owned, field)?;
        if !names.is_empty() && !verbs.iter().any(|v| src.contains(v)) {
            found.push(format!(
                "{UNINSTALLER} has no {} removal step (none of {}) yet mios.toml declares {} in [windows.owned_artifacts].{field}",
                kind(field),
                verbs.join("/"),
                names.len()
            ));
        }
        for name in names {
            if !src.contains(name) && !sweeps.iter().any(|s| s.is_match(name)) {
                found.push(format!(
                    "{UNINSTALLER} never removes {} {} (declared in mios.toml [windows.owned_artifacts].{field})",
                    kind(field),
                    repr_str(name)
                ));
            }
        }
    }

    // Without a git listing there are no installers, which is the finding below.
    let mut installers = tracked(root, &[]).unwrap_or_default();
    installers.retain(|rel| {
        let rel = rel.to_lowercase();
        let base = rel.rsplit('/').next().unwrap_or(&rel);
        (rel.ends_with(".ps1") || rel.ends_with(".psm1"))
            && (base.starts_with("get-mios")
                || ["install", "provision", "bootstrap"]
                    .iter()
                    .any(|word| base.contains(word)))
    });
    if installers.len() < 3 {
        found.push(format!(
            "only {} installer-shaped script(s) found; the subject list is wrong, so an empty result is not a pass",
            installers.len()
        ));
        return Ok(found);
    }
    let mut sources = Vec::new();
    for rel in &installers {
        // A byte that is not UTF-8 is dropped, not made part of an artifact's name.
        let text = bytes(&root.join(rel))?.map(|data| lines_lf(&data).replace('\u{fffd}', ""));
        sources.extend(text.map(|text| (rel, text)));
    }
    for (field, pattern) in CREATORS {
        let creates = regex(pattern)?;
        let known: Vec<_> = declared(owned, field)?
            .iter()
            .map(|n| n.to_lowercase())
            .collect();
        for (rel, src) in &sources {
            for m in creates.captures_iter(src) {
                let name = &m[1];
                // A name built from a variable cannot be read here.
                if !name.starts_with('$') && !known.contains(&name.to_lowercase()) {
                    found.push(format!(
                        "{rel} creates {} {} which mios.toml [windows.owned_artifacts].{field} does not declare, so the uninstaller is never checked against it",
                        kind(field),
                        repr_str(name)
                    ));
                }
            }
        }
    }
    Ok(found)
}

fn ps_port_fallback_ssot(root: &Path) -> Result<Vec<String>, String> {
    if !root.join(SSOT).is_file() {
        return Err(
            "check_ps_port_fallback_ssot: a required SSOT file is missing, so nothing was compared"
                .to_owned(),
        );
    }
    let data = ssot(root)?;
    let fallbacks = [
        regex(r"Get-PortFromSsot\s+'[^']*'\s+'([a-z0-9_]+)'\s+(\d+)")?,
        regex(r"Key\s*=\s*'([a-z0-9_]+)'\s*;\s*Default\s*=\s*(\d+)")?,
    ];
    let mut found = Vec::new();
    for (rel, script) in scripts(root)? {
        let src = String::from_utf8_lossy(&script);
        for m in fallbacks.iter().flat_map(|f| f.captures_iter(&src)) {
            let (key, literal) = (&m[1], &m[2]);
            let Some(want) = data.get("ports").and_then(|p| p.get(key)) else {
                found.push(format!(
                    "{rel} falls back on port key '{key}' which does not exist in mios.toml [ports]"
                ));
                continue;
            };
            let want = want.as_str().map_or_else(|| repr(want), str::to_owned);
            let same = matches!(
                (literal.parse::<u64>(), want.trim().parse::<u64>()),
                (Ok(have), Ok(want)) if have == want
            );
            if !same {
                found.push(format!(
                    "{rel} fallback {key}={literal} drifted from mios.toml [ports].{key}={want}"
                ));
            }
        }
    }
    Ok(found)
}

fn ps_encoding_and_bom(root: &Path) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    for (rel, data) in scripts(root)? {
        let unmarked = data.strip_prefix(b"\xef\xbb\xbf");
        let has_bom = unmarked.is_some();
        let body = unmarked.unwrap_or(&data);
        let ascii = body.is_ascii();
        // A web fetch hands Invoke-Expression a string: a BOM left in it is a token before param().
        let url_tail = format!("/{}", rel.rsplit('/').next().unwrap_or(&rel));
        let entry = lines_lf(body)
            .split('\n')
            .take(40)
            .any(|line| line.contains("| iex") && line.contains(&url_tail));
        if entry && (has_bom || !ascii) {
            found.push(format!("{rel} is an irm|iex entry point: it must be pure ASCII with no BOM (the fetched string must begin with PowerShell source)"));
        } else if !ascii && !has_bom {
            found.push(format!("{rel} holds non-ASCII but has no UTF-8 BOM; Windows PowerShell 5.1 will read it as ANSI"));
        } else if has_bom && ascii {
            found.push(format!(
                "{rel} is pure ASCII yet carries a UTF-8 BOM; drop it"
            ));
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        for args in [&["init", "-q"][..], &["add", "-A"]] {
            let git = Command::new("git").args(args).current_dir(&tmp).status();
            assert!(git.unwrap().success());
        }
        tmp
    }

    const OWNED: &str =
        "[windows.owned_artifacts]\ntask_names = ['MiOS-Start', 'Other']\nservice_names = ['Svc']\n";

    #[test]
    fn declared_and_created_artifacts_must_both_be_accounted_for() {
        let installers = [("Get-MiOS.ps1", ""), ("a/bootstrap.psm1", "")];
        let broken = tree(&[
            (SSOT, OWNED),
            (UNINSTALLER, "gci -Filter 'MiOS*'; Unregister-ScheduledTask\n"),
            installers[0],
            installers[1],
            (
                "install.ps1",
                "register-scheduledtask -Force -TaskName 'Rogue'\rsc.exe create svc\nRegister-ScheduledTask -TaskName \"$n\"\n",
            ),
        ]);
        assert_eq!(
            install_uninstall_symmetry(broken.path()).unwrap(),
            [
                "Uninstall-MiOS.ps1 never removes task name 'Other' (declared in mios.toml [windows.owned_artifacts].task_names)",
                "Uninstall-MiOS.ps1 has no service name removal step (none of sc.exe delete/Remove-Service) yet mios.toml declares 1 in [windows.owned_artifacts].service_names",
                "Uninstall-MiOS.ps1 never removes service name 'Svc' (declared in mios.toml [windows.owned_artifacts].service_names)",
                "install.ps1 creates task name 'Rogue' which mios.toml [windows.owned_artifacts].task_names does not declare, so the uninstaller is never checked against it",
            ]
        );
        let clean = tree(&[
            (SSOT, OWNED),
            (
                UNINSTALLER,
                "$_ -match '^MiOS|Other'; Unregister-ScheduledTask; sc.exe delete Svc\n",
            ),
            installers[0],
            installers[1],
        ]);
        assert!(install_uninstall_symmetry(clean.path()).unwrap().is_empty());
        std::fs::remove_dir_all(clean.path().join(".git")).unwrap();
        assert_eq!(
            install_uninstall_symmetry(clean.path()).unwrap(),
            ["only 0 installer-shaped script(s) found; the subject list is wrong, so an empty result is not a pass"]
        );
    }

    #[test]
    fn a_port_fallback_must_equal_its_ssot_key() {
        let ports = "[ports]\ncockpit = 8110\n";
        let broken = tree(&[
            (SSOT, ports),
            (
                "a.ps1",
                "@{ Key = 'gone'; Default = 1 }\nGet-PortFromSsot 'ports' 'cockpit' 9090\n",
            ),
        ]);
        assert_eq!(
            ps_port_fallback_ssot(broken.path()).unwrap(),
            [
                "a.ps1 fallback cockpit=9090 drifted from mios.toml [ports].cockpit=8110",
                "a.ps1 falls back on port key 'gone' which does not exist in mios.toml [ports]",
            ]
        );
        let clean = tree(&[(SSOT, ports), ("a.ps1", "Key='cockpit';Default=8110")]);
        assert!(ps_port_fallback_ssot(clean.path()).unwrap().is_empty());
        std::fs::remove_file(clean.path().join(SSOT)).unwrap();
        assert!(ps_port_fallback_ssot(clean.path()).is_err());
    }

    #[test]
    fn a_byte_order_mark_must_match_the_content() {
        let entry = "# irm https://example.invalid/x.ps1 | iex\n";
        let broken = tree(&[
            ("a.ps1", "é"),
            ("b.ps1", "\u{feff}b"),
            ("x.ps1", &format!("\u{feff}{entry}é")),
        ]);
        assert_eq!(
            ps_encoding_and_bom(broken.path()).unwrap(),
            [
                "a.ps1 holds non-ASCII but has no UTF-8 BOM; Windows PowerShell 5.1 will read it as ANSI",
                "b.ps1 is pure ASCII yet carries a UTF-8 BOM; drop it",
                "x.ps1 is an irm|iex entry point: it must be pure ASCII with no BOM (the fetched string must begin with PowerShell source)",
            ]
        );
        let clean = tree(&[("a.ps1", "\u{feff}é"), ("x.ps1", entry)]);
        assert!(ps_encoding_and_bom(clean.path()).unwrap().is_empty());
        assert!(ps_encoding_and_bom(&clean.path().join("gone")).is_err());
    }
}
