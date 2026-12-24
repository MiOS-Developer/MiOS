// AI-hint: Checks over the shipped unit files: root-unit roster and hardening, preset decisions, dependency closure, greenboot probe coverage, and an OS updater in the package set.
// AI-related: usr/lib/systemd/system, usr/lib/systemd/system-preset/90-mios.preset, usr/lib/greenboot/check, usr/share/mios/mios.toml
use super::support::{self, Check, Walk, SSOT};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::process::{Command, Output};
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("greenboot", |c| {
        greenboot(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("os-update-timer-enabled", |c| {
        os_update(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("preset-roster-complete", |c| {
        preset_roster(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("unit-dependency-closure", |c| {
        dependency_closure(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("unit-security", |c| {
        unit_security(&c.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const UNITS: &str = "usr/lib/systemd/system";
const QUADLETS: &str = "usr/share/containers/systemd";

/// `dotted` in `doc`: None when absent, an error when a parent is not a table.
fn field<'a>(doc: &'a Value, dotted: &str) -> Result<Option<&'a Value>, String> {
    let mut value = doc;
    for key in dotted.split('.') {
        let table = value
            .as_table()
            .ok_or_else(|| format!("{SSOT}: {dotted}: the parent of {key} is not a table"))?;
        match table.get(key) {
            Some(next) => value = next,
            None => return Ok(None),
        }
    }
    Ok(Some(value))
}

/// Python's `str()` of a value.
fn string(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| support::repr(value), str::to_owned)
}

fn list(doc: &Value, dotted: &str) -> Result<Vec<String>, String> {
    match field(doc, dotted)? {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.iter().map(string).collect()),
        Some(_) => Err(format!("{SSOT}: {dotted} is not a list")),
    }
}

/// Sorted entry names of a directory; empty when this tree never had it.
fn names(root: &Path, rel: &str) -> Result<Vec<String>, String> {
    let dir = root.join(rel);
    if !support::present(root, &dir)? {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(&dir).and_then(Iterator::collect::<io::Result<Vec<_>>>);
    let mut names = entries
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .iter()
        .map(|e| {
            let name = e.file_name().into_string();
            name.map_err(|n| format!("{rel}: file name {n:?} is not UTF-8"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    names.sort_unstable();
    Ok(names)
}

/// A file's text with universal newlines and undecodable bytes replaced.
fn read(path: &Path) -> Result<String, String> {
    support::text_lossy(path)
        .map(|t| t.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Units a package or systemd ships, not this tree.
fn upstream_units(ssot: &Value) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::from_iter(list(ssot, "drift.units_verify.external_units")?);
    if let Some(units) = field(ssot, "units")? {
        let units = units
            .as_table()
            .ok_or_else(|| format!("{SSOT}: units is not a table"))?;
        let external = |u: &Value| u.get("external").and_then(Value::as_bool) == Some(true);
        names.extend(
            units
                .iter()
                .filter(|(_, u)| external(u))
                .map(|(n, _)| n.clone()),
        );
    }
    Ok(names)
}

/// Whether [Service] sets at least one hardening directive to an effective value; the last
/// assignment of a directive wins.
fn hardened(unit: &str) -> bool {
    let mut section = "";
    let mut service = BTreeMap::new();
    for line in unit.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.starts_with('[') {
            section = line;
        } else if let (true, Some((k, v))) = (section == "[Service]", line.split_once('=')) {
            service.insert(k.trim(), v.trim());
        }
    }
    let get = |key| service.get(key).copied().unwrap_or_default();
    let on = |key| ["yes", "true", "1", "on"].contains(&get(key).to_lowercase().as_str());
    on("NoNewPrivileges")
        || ["strict", "full"].contains(&get("ProtectSystem"))
        || on("PrivateTmp")
        || on("ProtectHome")
        || ["read-only", "tmpfs"].contains(&get("ProtectHome").to_lowercase().as_str())
        || !get("SystemCallFilter").is_empty()
        || !get("CapabilityBoundingSet").is_empty()
}

/// Root entries without a justification, and root services on no roster.
fn roster_findings(
    root: &Path,
    ssot: &Value,
    units: &[String],
    unconfined: &[String],
) -> Result<Vec<String>, String> {
    let mut privileged = list(ssot, "security.privileged_units.root")?;
    if privileged.is_empty() {
        return Ok(Vec::new());
    }
    privileged.sort_unstable();
    privileged.dedup();
    let justified = field(ssot, "security.privileged_units.justification")?;
    let mut findings: Vec<String> = privileged
        .iter()
        .filter(|n| {
            let why = justified.and_then(|j| j.get(n.as_str()));
            why.is_none_or(|w| string(w).trim().is_empty())
        })
        .map(|n| format!("[security.privileged_units] root entry {n} has no justification"))
        .collect();
    let legacy = list(ssot, "security.privileged_units.legacy_root")?;
    let service = regex(r"(?m)^\[Service\]")?;
    let user = regex(r"(?m)^\s*User\s*=\s*(\S*)")?;
    for unit in units.iter().filter(|u| u.ends_with(".service")) {
        let path = root.join(UNITS).join(unit);
        if !path.is_file() {
            continue;
        }
        let text = read(&path)?;
        let Some(start) = service.find(&text) else {
            continue;
        };
        let body = &text[start.end()..];
        let body = body.find("\n[").map_or(body, |end| &body[..end]);
        let is_root = user
            .captures(body)
            .is_none_or(|c| ["root", "0", ""].contains(&&c[1]));
        if is_root
            && ![&privileged[..], unconfined, &legacy]
                .concat()
                .contains(unit)
        {
            findings.push(format!("{UNITS}/{unit}: root service absent from [security.privileged_units] (root/unconfined/legacy_root)"));
        }
    }
    Ok(findings)
}

/// The attestation server must stay disabled: no [Install] target, no preset enabling it.
fn attest_findings(root: &Path) -> Result<Vec<String>, String> {
    const RULING: &str = "ruling Q7: unit must be disabled until Keylime";
    let mut findings = Vec::new();
    for unit in ["mios-attest.service", "mios-attest-server.service"] {
        let path = root.join(UNITS).join(unit);
        if !path.is_file() {
            continue;
        }
        for line in read(&path)?.lines().map(str::trim) {
            if line.starts_with("WantedBy=") && !line.contains("Keylime") {
                findings.push(format!(
                    "{UNITS}/{unit}: mios-attest-server has '{line}' ({RULING})"
                ));
            }
        }
    }
    for dir in ["usr/lib/systemd/system-preset", "etc/systemd/system-preset"] {
        for file in names(root, dir)?.iter().filter(|f| f.ends_with(".preset")) {
            for line in read(&root.join(dir).join(file))?.lines().map(str::trim) {
                if line.starts_with("enable")
                    && (line.contains("mios-attest.service") || line.contains("mios-attest-server"))
                {
                    findings.push(format!(
                        "{dir}/{file}: mios-attest-server enabled in preset ({RULING})"
                    ));
                }
            }
        }
    }
    Ok(findings)
}

/// `systemd-analyze security` over `units`; None when the tool is not installed.
fn analyze(root: &Path, units: &[&String]) -> Result<Option<Output>, String> {
    for bin in ["systemd-analyze", "/usr/sbin/systemd-analyze"] {
        let run = Command::new(bin)
            .arg(format!("--root={}", root.display()))
            .args(["--offline=true", "security"])
            .args(units)
            .output();
        match run {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            run => return run.map(Some).map_err(|e| format!("{bin}: {e}")),
        }
    }
    Ok(None)
}

/// Every unit `systemd-analyze` scored, with its exposure level.
fn scores(stdout: &str) -> Result<Vec<(String, f64)>, String> {
    let line = regex(r"Overall exposure level for (mios-[^:\n]+): ([\d.]+)")?;
    Ok(line
        .captures_iter(stdout)
        .filter_map(|c| Some((c[1].to_owned(), c[2].parse().ok()?)))
        .collect())
}

fn unit_security(root: &Path) -> Result<Check, String> {
    let ssot = support::ssot(root)?;
    let units = names(root, UNITS)?;
    let unconfined = list(&ssot, "security.privileged_units.unconfined")?;
    let findings = roster_findings(root, &ssot, &units, &unconfined)?;
    if !findings.is_empty() {
        return Ok(Check::of(findings, ""));
    }
    let findings = attest_findings(root)?;
    if !findings.is_empty() {
        return Ok(Check::of(findings, ""));
    }

    let ceiling = field(&ssot, "security.privileged_units.max_exposure_score")?
        .and_then(|v| string(v).trim().parse::<f64>().ok())
        .unwrap_or(9.2);
    let oneshot = regex(r"(?m)^\s*Type\s*=\s*oneshot")?;
    let mut findings = Vec::new();
    let mut confined = Vec::new();
    for unit in &units {
        let path = root.join(UNITS).join(unit);
        // A dangling link names a unit of the image, not of this tree.
        if !unit.starts_with("mios-")
            || !unit.ends_with(".service")
            || unconfined.contains(unit)
            || path.is_dir()
            || !path.exists()
        {
            continue;
        }
        let text = read(&path)?;
        if oneshot.is_match(&text) {
            continue;
        }
        confined.push(unit);
        if !hardened(&text) {
            findings.push(format!("{UNITS}/{unit}: long-running service lacks basic sandboxing directives (NoNewPrivileges, ProtectSystem, ProtectHome, PrivateTmp)"));
        }
    }

    let mut notes = Vec::new();
    if !confined.is_empty() {
        if let Some(out) = analyze(root, &confined)? {
            let scored = scores(&String::from_utf8_lossy(&out.stdout))?;
            if scored.len() < confined.len() {
                notes.push(format!(
                    "WARNING: systemd-analyze scored {} of {} units",
                    scored.len(),
                    confined.len()
                ));
            }
            findings.extend(scored.iter().filter(|(_, s)| *s > ceiling).map(|(unit, score)| {
                format!("{unit}: exposure score {score:.1} exceeds threshold {ceiling:.1} (systemd-analyze security ratchet)")
            }));
        } else {
            notes.push(
                "WARNING: systemd-analyze not available (skipping dynamic exposure scoring)"
                    .to_owned(),
            );
        }
    }
    Ok(Check {
        notes,
        ..Check::of(
            findings,
            format!(
                "{} units, {} long-running and confined",
                units.len(),
                confined.len()
            ),
        )
    })
}

fn preset_roster(root: &Path) -> Result<Check, String> {
    const PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";
    let preset = root.join(PRESET);
    if !preset.is_file() {
        let missing = format!("Missing preset file: {}", preset.display());
        return Ok(Check::of(vec![missing], ""));
    }
    let text = support::text(&preset)?.replace('\r', "\n");
    let mut decisions = BTreeMap::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        if let (Some(action @ ("enable" | "disable")), Some(unit)) = (words.next(), words.next()) {
            decisions.insert(unit, action);
        }
    }

    let mut findings = Vec::new();
    for unit in names(root, UNITS)? {
        let kinds = [".service", ".timer", ".path", ".target", ".socket"];
        if unit.starts_with("mios-")
            && kinds.iter().any(|k| unit.ends_with(k))
            && !decisions.contains_key(unit.as_str())
        {
            findings.push(format!(
                "Undeclared MiOS unit: {unit} has no enable/disable decision in {PRESET}"
            ));
        }
    }
    for file in names(root, QUADLETS)? {
        let Some(stem) = file.strip_suffix(".container") else {
            continue;
        };
        let unit = format!("{stem}.service");
        if stem.starts_with("mios-") && !decisions.contains_key(unit.as_str()) {
            findings.push(format!("Undeclared Quadlet unit: {unit} (from {file}) has no enable/disable decision in {PRESET}"));
        }
    }
    let upstream = upstream_units(&support::ssot(root)?)?;
    for (unit, action) in &decisions {
        let quadlet = unit.replace(".service", ".container");
        if !root.join(UNITS).join(unit).exists()
            && !root.join(QUADLETS).join(quadlet).exists()
            && !upstream.contains(*unit)
        {
            findings.push(format!(
                "Orphan preset line: '{action} {unit}' does not resolve to any real or upstream unit"
            ));
        }
    }
    let summary = format!("{} preset decisions", decisions.len());
    Ok(Check::of(findings, summary))
}

/// The template `name@.suffix` that `name@instance.suffix` is an instance of.
fn template_of(unit: &str) -> Option<String> {
    let (name, rest) = unit.split_once('@')?;
    let (_, suffix) = rest.rsplit_once('.')?;
    Some(format!("{name}@.{suffix}"))
}

fn dependency_closure(root: &Path) -> Result<Check, String> {
    let units = names(root, UNITS)?;
    let mut known = upstream_units(&support::ssot(root)?)?;
    known.extend(
        units
            .iter()
            .filter(|u| root.join(UNITS).join(u).is_file())
            .cloned(),
    );
    for file in names(root, QUADLETS)? {
        let Some((base, kind)) = file.rsplit_once('.') else {
            continue;
        };
        match kind {
            "container" => {
                known.extend([format!("{base}.service"), format!("{base}-service")]);
            }
            "pod" => known.extend([format!("{base}-pod.service"), file.clone()]),
            "volume" | "network" | "image" => {
                known.insert(format!("{base}-{kind}.service"));
            }
            _ => {}
        }
    }
    // Only a template this tree ships resolves its instances; an upstream instance is registered
    // by its exact name.
    let resolves = |unit: &str| {
        known.contains(unit)
            || template_of(unit).is_some_and(|t| units.contains(&t))
            || [".mount", ".slice", ".swap"]
                .iter()
                .any(|s| unit.ends_with(s))
            || ["systemd-", "libvirtd", "virt", "cockpit", "k3s-"]
                .iter()
                .any(|p| unit.starts_with(p))
    };

    let mut findings = Vec::new();
    let mut scanned = 0;
    for dir in [UNITS, QUADLETS] {
        for path in support::walk(&root.join(dir), Walk::default()) {
            // A dangling link names a file of the image, not of this tree.
            if !path.exists() {
                continue;
            }
            scanned += 1;
            for line in read(&path)?.lines().map(str::trim) {
                let Some((key, value)) = line.split_once('=') else {
                    continue;
                };
                if ![
                    "After",
                    "Wants",
                    "Requires",
                    "Before",
                    "BindsTo",
                    "Requisite",
                ]
                .contains(&key)
                {
                    continue;
                }
                for unit in value.split_whitespace() {
                    if !unit.starts_with('$') && !resolves(unit) {
                        let rel = support::under(&path, root);
                        findings.push(format!("{rel}: dangling reference {key}={unit}"));
                    }
                }
            }
        }
    }
    Ok(Check::of(findings, format!("{scanned} unit files")))
}

/// The unit a critical service is probed through: its [greenboot.probe] override, else its name.
fn probed_unit(ssot: &Value, service: &str) -> Result<String, String> {
    let probe = match field(ssot, "greenboot.probe")? {
        Some(probe) => probe
            .as_table()
            .ok_or_else(|| format!("{SSOT}: greenboot.probe is not a table"))?,
        None => return Ok(format!("mios-{service}.service")),
    };
    for key in [service.replace('-', "_"), service.to_owned()] {
        let Some(spec) = probe.get(&key) else {
            continue;
        };
        let spec = spec
            .as_table()
            .ok_or_else(|| format!("{SSOT}: greenboot.probe.{key} is not a table"))?;
        if spec.is_empty() {
            continue;
        }
        let unit = spec.get("unit").map(string).unwrap_or_default();
        if !unit.trim().is_empty() {
            return Ok(unit.trim().to_owned());
        }
        break;
    }
    Ok(format!("mios-{service}.service"))
}

fn greenboot(root: &Path) -> Result<Check, String> {
    const REQUIRED: &str = "usr/lib/greenboot/check/required.d";
    // Probes in wanted.d still count as coverage.
    const WANTED: &str = "usr/lib/greenboot/check/wanted.d";
    let ssot = support::ssot(root)?;
    let critical: Vec<String> = list(&ssot, "greenboot.critical_services")?
        .iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let refuse = |why: String| Ok(Check::of(vec![why], ""));
    if critical.is_empty() {
        return refuse("(54) [greenboot].critical_services is empty or absent -- greenboot coverage would pass vacuously over an empty set".into());
    }
    if !critical.iter().any(|s| s == "hermes") {
        return refuse(
            "(54) [greenboot].critical_services must list 'hermes' as a critical service".into(),
        );
    }
    let required = root.join(REQUIRED);
    if !required.is_dir() {
        return refuse(format!(
            "(54) greenboot required checks directory ({}) is missing",
            required.display()
        ));
    }

    let markers = list(&ssot, "greenboot.required.forbidden_markers")?;
    let listed = list(&ssot, "greenboot.required.scripts")?;
    let mut misplaced: Vec<String> = names(root, REQUIRED)?
        .iter()
        .filter(|n| n.ends_with(".sh") && !listed.is_empty() && !listed.contains(n))
        .map(|n| format!("(54) greenboot required.d script {n} is not listed in [greenboot.required].scripts"))
        .collect();
    let service = regex(r"\b(?:mios-)?([a-z0-9][a-z0-9_-]*)\.service\b")?;
    let mut probed = BTreeSet::new();
    let mut ssot_driven = false;
    let mut scripts = 0;
    for dir in [REQUIRED, WANTED] {
        for name in names(root, dir)? {
            let path = root.join(dir).join(&name);
            if !name.ends_with(".sh") || !path.is_file() {
                continue;
            }
            scripts += 1;
            let text = read(&path)?;
            let code: Vec<_> = text
                .lines()
                .filter(|l| !l.trim_start().starts_with('#'))
                .collect();
            let code = code.join("\n");
            if dir == REQUIRED {
                for marker in markers.iter().filter(|m| !m.is_empty()) {
                    if code.contains(marker.as_str()) {
                        misplaced.push(format!("(54) greenboot required.d script {name} holds an app-plane probe ({marker}); move it to wanted.d"));
                    }
                }
            }
            ssot_driven |= code.contains("MIOS_GREENBOOT_CRITICAL_SERVICES");
            probed.extend(service.captures_iter(&code).map(|c| c[1].to_owned()));
        }
    }

    let containers = field(&ssot, "containers")?;
    let mut findings = Vec::new();
    for name in &critical {
        if ssot_driven {
            let unit = probed_unit(&ssot, name)?;
            let stem = unit.strip_suffix(".service").unwrap_or(&unit);
            let shipped = containers.and_then(|c| c.get(stem)).is_some()
                || root.join(UNITS).join(&unit).is_file();
            if !shipped {
                findings.push(format!("(54) [greenboot].critical_services names '{name}', but the probe would derive {unit}, which is not a shipped unit or a declared container"));
            }
        } else if !probed.contains(name.strip_prefix("mios-").unwrap_or(name)) {
            findings.push(format!("(54) greenboot missing health-check script for critical service: {name} (no required.d script references {name}.service outside comments)"));
        }
    }
    findings.append(&mut misplaced);
    let summary = format!(
        "{} critical services, {scripts} check scripts",
        critical.len()
    );
    Ok(Check::of(findings, summary))
}

/// Whether any package list below `value` names an OS updater.
fn has_updater(value: &Value) -> bool {
    match value {
        Value::Table(t) => t.iter().any(|(_, v)| has_updater(v)),
        Value::Array(a) => a
            .iter()
            .any(|p| matches!(p.as_str(), Some("uupd" | "bootc"))),
        _ => false,
    }
}

fn os_update(root: &Path) -> Result<Check, String> {
    let ssot = support::ssot(root)?;
    if ssot.get("packages").is_some_and(has_updater) {
        return Ok(Check::pass("[packages] declares an OS updater"));
    }
    let missing = "no OS updater package (uupd or bootc) declared in mios.toml [packages]";
    Ok(Check::of(vec![missing.to_owned()], ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (file, text) in files {
            let path = tmp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        tmp
    }

    fn findings(run: fn(&Path) -> Result<Check, String>, files: &[(&str, &str)]) -> Vec<String> {
        run(tree(files).path()).unwrap().findings
    }

    #[test]
    fn nothing_is_clean_without_the_ssot() {
        for (name, run) in CHECKS {
            let tmp = tree(&[(PRESET, "")]);
            let root = tmp.path().to_owned();
            let outcome = run(&support::Ctx { root, args: vec![] });
            assert!(outcome.cannot_run.is_some(), "{name}");
        }
    }

    #[test]
    fn root_units_are_rostered_and_justified() {
        let ssot = "[security.privileged_units]\nmax_exposure_score = 10\nroot = ['a.service', 'b.service']\nunconfined = ['mios-u.service']\njustification = { 'a.service' = 'why' }\n";
        let unit = "usr/lib/systemd/system/mios-x.service";
        assert_eq!(
            findings(unit_security, &[(SSOT, ssot), (unit, "[Service]\nType=oneshot\n[Install]\nUser=x\n")]),
            [
                "[security.privileged_units] root entry b.service has no justification",
                "usr/lib/systemd/system/mios-x.service: root service absent from [security.privileged_units] (root/unconfined/legacy_root)",
            ]
        );
        let ssot = ssot.replace(", 'b.service'", "");
        let clean = "[Service]\nUser=x\nProtectHome=tmpfs\nExecStart=/bin/true\n";
        let exempt = "usr/lib/systemd/system/mios-u.service";
        let files = [(SSOT, &*ssot), (unit, clean), (exempt, "[Service]\n")];
        assert_eq!(findings(unit_security, &files), [""; 0]);
        let disabled = clean.replace("tmpfs", "tmpfs\nProtectHome=no\n# PrivateTmp=yes");
        assert_eq!(
            findings(unit_security, &[(SSOT, &ssot), (unit, &disabled)]),
            ["usr/lib/systemd/system/mios-x.service: long-running service lacks basic sandboxing directives (NoNewPrivileges, ProtectSystem, ProtectHome, PrivateTmp)"]
        );
    }

    #[test]
    fn the_attestation_server_stays_disabled() {
        let files = [
            (SSOT, ""),
            (
                "usr/lib/systemd/system/mios-attest.service",
                "[Install]\nWantedBy=multi-user.target\n",
            ),
            (PRESET, "enable mios-attest.service\n"),
        ];
        assert_eq!(
            findings(unit_security, &files),
            [
                "usr/lib/systemd/system/mios-attest.service: mios-attest-server has 'WantedBy=multi-user.target' (ruling Q7: unit must be disabled until Keylime)",
                "usr/lib/systemd/system-preset/90-mios.preset: mios-attest-server enabled in preset (ruling Q7: unit must be disabled until Keylime)",
            ]
        );
    }

    #[test]
    fn exposure_levels_are_read_per_unit() {
        let out = "x\n→ Overall exposure level for mios-a.service: 9.6 UNSAFE :-{\n→ Overall exposure level for other.service: 9.9 UNSAFE\n";
        assert_eq!(scores(out).unwrap(), [("mios-a.service".to_owned(), 9.6)]);
    }

    #[test]
    fn presets_decide_every_unit_and_name_real_ones() {
        let ssot = "[units.'up.service']\nexternal = true\n";
        let units = [
            (SSOT, ssot),
            ("usr/lib/systemd/system/mios-a.timer", ""),
            ("usr/share/containers/systemd/mios-q.container", ""),
        ];
        let with = |preset| [&units[..], &[(PRESET, preset)]].concat();
        assert_eq!(
            findings(preset_roster, &with("enable up.service\n# enable mios-a.timer\ndisable gone.service\n")),
            [
                "Undeclared MiOS unit: mios-a.timer has no enable/disable decision in usr/lib/systemd/system-preset/90-mios.preset",
                "Undeclared Quadlet unit: mios-q.service (from mios-q.container) has no enable/disable decision in usr/lib/systemd/system-preset/90-mios.preset",
                "Orphan preset line: 'disable gone.service' does not resolve to any real or upstream unit",
            ]
        );
        let clean = "enable up.service\nenable mios-a.timer\ndisable mios-q.service\n";
        assert_eq!(findings(preset_roster, &with(clean)), [""; 0]);
    }

    #[test]
    fn every_dependency_resolves() {
        let ssot = "[drift.units_verify]\nexternal_units = ['up@one.service']\n";
        let unit = |text| {
            [
                (SSOT, ssot),
                ("usr/lib/systemd/system/t@.service", ""),
                ("usr/share/containers/systemd/users/p.pod", ""),
                ("usr/share/containers/systemd/n.network", ""),
                ("usr/lib/systemd/system/a.service.d/x.conf", text),
            ]
        };
        let clean = "[Unit]\nAfter=t@9.service up@one.service n-network.service\nWants=$X -.mount\n#After=gone.service\n";
        assert_eq!(findings(dependency_closure, &unit(clean)), [""; 0]);
        assert_eq!(
            findings(dependency_closure, &unit("After=up@two.service\nRequires= p-pod.service\n")),
            [
                "usr/lib/systemd/system/a.service.d/x.conf: dangling reference After=up@two.service",
                "usr/lib/systemd/system/a.service.d/x.conf: dangling reference Requires=p-pod.service",
            ]
        );
    }

    #[test]
    fn critical_services_are_probed_from_wanted_checks() {
        let ssot = "[greenboot]\ncritical_services = ['hermes', 'db']\n[greenboot.required]\nscripts = ['1.sh']\nforbidden_markers = ['/v1/models']\n[greenboot.probe]\nhermes = { unit = 'worker.service' }\n[containers.mios-db]\n";
        let required = "usr/lib/greenboot/check/required.d/1.sh";
        let wanted = "usr/lib/greenboot/check/wanted.d/2.sh";
        let worker = "usr/lib/systemd/system/worker.service";
        let driven = "for s in $MIOS_GREENBOOT_CRITICAL_SERVICES\n";
        let clean = [(SSOT, ssot), (required, "# /v1/models\n"), (wanted, driven)];
        assert_eq!(
            findings(greenboot, &[&clean[..], &[(worker, "")]].concat()),
            [""; 0]
        );
        assert_eq!(
            findings(greenboot, &clean),
            ["(54) [greenboot].critical_services names 'hermes', but the probe would derive worker.service, which is not a shipped unit or a declared container"]
        );
        let broken = [
            (SSOT, ssot),
            (required, "curl /v1/models\n"),
            (
                "usr/lib/greenboot/check/required.d/9.sh",
                "systemctl is-active mios-hermes.service\n# db.service",
            ),
        ];
        assert_eq!(
            findings(greenboot, &broken),
            [
                "(54) greenboot missing health-check script for critical service: db (no required.d script references db.service outside comments)",
                "(54) greenboot required.d script 9.sh is not listed in [greenboot.required].scripts",
                "(54) greenboot required.d script 1.sh holds an app-plane probe (/v1/models); move it to wanted.d",
            ]
        );
    }

    #[test]
    fn an_os_updater_is_packaged() {
        let run = |ssot| findings(os_update, &[(SSOT, ssot)]);
        assert_eq!(run("[packages.a]\npkgs = ['x', 'uupd']\n"), [""; 0]);
        assert_eq!(
            run("[packages.a]\npkgs = ['bootc-image-builder']\nnote = 'bootc'\n"),
            ["no OS updater package (uupd or bootc) declared in mios.toml [packages]"]
        );
    }
}
