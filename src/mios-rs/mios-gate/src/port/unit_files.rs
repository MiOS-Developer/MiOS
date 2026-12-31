// AI-hint: Checks over the shipped unit files: root-unit roster and hardening, preset decisions, dependency closure, greenboot probe coverage, and an OS updater in the package set.
// AI-related: usr/lib/systemd/system, usr/lib/systemd/system-preset/90-mios.preset, usr/lib/greenboot/check, usr/share/mios/mios.toml
use super::support::{self, Check, SSOT};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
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
pub(super) const QUADLETS: &str = "usr/share/containers/systemd";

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
pub(super) fn string(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| support::repr(value), str::to_owned)
}

pub(super) fn list(doc: &Value, dotted: &str) -> Result<Vec<String>, String> {
    match field(doc, dotted)? {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => Ok(items.iter().map(string).collect()),
        Some(_) => Err(format!("{SSOT}: {dotted} is not a list")),
    }
}

/// Sorted entry names of a directory; empty when this tree never had it.
pub(super) fn names(root: &Path, rel: &str) -> Result<Vec<String>, String> {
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
pub(super) fn read(path: &Path) -> Result<String, String> {
    support::text_lossy(path)
        .map(|t| t.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(|e| format!("{}: {e}", path.display()))
}

pub(super) fn regex(pattern: &str) -> Result<Regex, String> {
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

/// How many units `systemd-analyze` scored, and a finding for each above `ceiling`.
fn exposures(stdout: &str, ceiling: f64) -> Result<(usize, Vec<String>), String> {
    let line = regex(r"Overall exposure level for (mios-[^:\n]+): ([\d.]+)")?;
    let (mut scored, mut findings) = (0, Vec::new());
    for found in line.captures_iter(stdout) {
        let Ok(score) = found[2].parse::<f64>() else {
            continue;
        };
        scored += 1;
        if score > ceiling {
            findings.push(format!(
                "{}: exposure score {score:.1} exceeds threshold {ceiling:.1} (systemd-analyze security ratchet)",
                &found[1]
            ));
        }
    }
    Ok((scored, findings))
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
            let (scored, exposed) = exposures(&String::from_utf8_lossy(&out.stdout), ceiling)?;
            if scored < confined.len() {
                notes.push(format!(
                    "WARNING: systemd-analyze scored {} of {} units",
                    scored,
                    confined.len()
                ));
            }
            findings.extend(exposed);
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

/// Every file below `dir`, not following linked directories; one that cannot be listed is an error.
fn files_below(root: &Path, dir: &str) -> Result<Vec<PathBuf>, String> {
    let (mut files, mut below) = (Vec::new(), Vec::new());
    for name in names(root, dir)? {
        let path = root.join(dir).join(&name);
        if !path.is_dir() {
            files.push(path);
        } else if !path.is_symlink() && !support::WALK_SKIP_DIRS.contains(&name.as_str()) {
            below.extend(files_below(root, &format!("{dir}/{name}"))?);
        }
    }
    files.extend(below);
    Ok(files)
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
        for path in files_below(root, dir)? {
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

/// The test bench of this module and storage_tiers: a small tree, a planted change, the exact outcome.
#[cfg(test)]
pub mod planted {
    use super::super::{support::Ctx, Named};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// A file's text, or one of the markers below. `@` in a link target is the tree's root.
    pub type Files<'a> = &'a [(&'a str, &'a str)];
    /// Check, case, the files planted over the check's base tree, the findings wanted.
    pub type Row<'a> = (&'a str, &'a str, Files<'a>, &'a [&'a str]);
    /// Removes the path planted before it.
    pub const GONE: &str = "\0gone";
    /// Puts everything planted before it into a git index.
    pub const INDEXED: (&str, &str) = (".git", "\0index");
    const LINK: &str = "-> ";

    pub fn tree(files: &[Files]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, body) in files.iter().copied().flatten() {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            if (*rel, *body) == INDEXED {
                for args in [&["init", "-q"][..], &["add", "-A"]] {
                    let git = Command::new("git")
                        .arg("-C")
                        .arg(tmp.path())
                        .args(args)
                        .status();
                    assert!(git.unwrap().success(), "git {args:?}");
                }
            } else if *body == GONE && path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            } else if *body == GONE {
                std::fs::remove_file(path).unwrap();
            } else if let Some(target) = body.strip_prefix(LINK) {
                let target = target.replace('@', tmp.path().to_str().unwrap());
                std::os::unix::fs::symlink(target, path).unwrap();
            } else {
                std::fs::write(path, body).unwrap();
            }
        }
        tmp
    }

    /// The checkout these sources belong to.
    pub fn shipped() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    /// The findings of one check, or the reason it could not run; `@` is the root.
    pub fn outcome(checks: &[Named], check: &str, root: &Path) -> Vec<String> {
        let (_, run) = checks.iter().find(|c| c.0 == check).unwrap();
        let out = run(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        });
        let lines = match out.cannot_run {
            Some(why) => vec![format!("cannot run: {why}")],
            None => out.findings,
        };
        let root = root.to_str().unwrap();
        lines.iter().map(|l| l.replace(root, "@")).collect()
    }

    /// Runs every row, then fails with all that differ.
    pub fn verify(checks: &[Named], base: fn(&str) -> Files<'static>, rows: &[Row]) {
        let mut failed = Vec::new();
        for (check, case, files, want) in rows {
            let tmp = tree(&[base(check), files]);
            let got = outcome(checks, check, tmp.path());
            if got != *want {
                failed.push(format!("{check}, {case}:\n got {got:#?}\nwant {want:#?}"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::planted::{outcome, shipped, tree, verify, Files, Row, GONE, INDEXED};
    use super::*;

    const PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";
    const X: &str = "usr/lib/systemd/system/mios-x.service";
    const REQUIRED: &str = "usr/lib/greenboot/check/required.d/1.sh";
    const WANTED: &str = "usr/lib/greenboot/check/wanted.d/2.sh";
    const HARDENED: &str = "[Service]\nUser=x\nProtectHome=tmpfs\nExecStart=/bin/true\n";
    const BARE: &str = "[Service]\nUser=x\nExecStart=/bin/true\n";
    /// No root roster: only the sandboxing of long-running units is judged.
    const UNROSTERED: &str = "[security.privileged_units]\nmax_exposure_score = 10.0\nunconfined = ['mios-exempt.service']\n";
    const LACKS: &str = "usr/lib/systemd/system/mios-x.service: long-running service lacks basic sandboxing directives (NoNewPrivileges, ProtectSystem, ProtectHome, PrivateTmp)";
    const UNLISTED: &str = "usr/lib/systemd/system/mios-x.service: root service absent from [security.privileged_units] (root/unconfined/legacy_root)";
    const NO_SSOT: &str =
        "cannot run: @/usr/share/mios/mios.toml: No such file or directory (os error 2)";

    /// A tree in which the check finds nothing.
    fn base(check: &str) -> Files<'static> {
        match check {
            "greenboot" => &[
                (SSOT, "[greenboot]\ncritical_services = ['hermes', 'db']\n[greenboot.required]\nscripts = ['1.sh']\nforbidden_markers = ['/v1/models']\n[greenboot.probe]\nhermes = { unit = 'worker.service' }\n[containers.mios-db]\n"),
                (REQUIRED, "# /v1/models\n"),
                (WANTED, "for s in $MIOS_GREENBOOT_CRITICAL_SERVICES\n"),
                ("usr/lib/systemd/system/worker.service", ""),
            ],
            "os-update-timer-enabled" => &[(SSOT, "[packages.a]\npkgs = ['x', 'uupd']\n")],
            "preset-roster-complete" => &[
                (SSOT, "[units.'up.service']\nexternal = true\n[units.'own.service']\nexternal = false\n"),
                ("usr/lib/systemd/system/mios-a.timer", ""),
                ("usr/lib/systemd/system/mios-a.timer.d/x.conf", ""),
                ("usr/share/containers/systemd/mios-q.container", ""),
                (PRESET, "enable up.service\nenable mios-a.timer\ndisable mios-q.service\n"),
            ],
            "unit-dependency-closure" => &[
                (SSOT, "[drift.units_verify]\nexternal_units = ['up@one.service', 'getty-pre.target']\n[units.'greetd.service']\nexternal = true\n"),
                ("usr/lib/systemd/system/t@.service", ""),
                ("usr/share/containers/systemd/users/p.pod", ""),
                ("usr/share/containers/systemd/n.network", ""),
                ("usr/share/containers/systemd/c.container", ""),
                ("usr/share/containers/systemd/w.pod", ""),
                ("usr/share/containers/systemd/v.volume", ""),
                ("usr/share/containers/systemd/i.image", ""),
                (X, "[Unit]\nAfter=t@9.service up@one.service n-network.service getty-pre.target greetd.service\nWants=$X -.mount a.slice b.swap systemd-x.service\nBefore=c.service c-service w-pod.service w.pod v-volume.service i-image.service\n#After=gone.service\n;After=gone.service\n"),
            ],
            _ => &[
                (SSOT, "[security.privileged_units]\nmax_exposure_score = 10\nroot = ['a.service']\nunconfined = ['mios-u.service']\nlegacy_root = ['old.service']\njustification = { 'a.service' = 'why' }\n"),
                (X, HARDENED),
                ("usr/lib/systemd/system/mios-u.service", "[Service]\n"),
                ("usr/lib/systemd/system/old.service", "[Service]\nUser=root\n"),
                ("usr/lib/systemd/system/a.service", "[Service]\nType=oneshot\n"),
            ],
        }
    }

    #[test]
    fn each_check_reports_exactly_what_is_planted() {
        let rows: &[Row] = &[
            ("unit-security", "sound tree", &[], &[]),
            ("unit-security", "no SSOT", &[(SSOT, GONE)], &[NO_SSOT]),
            ("unit-security", "root entries without a reason", &[(SSOT, "[security.privileged_units]\nmax_exposure_score = 10\nroot = ['b.service', 'a.service', 'c.service']\nunconfined = ['mios-u.service']\nlegacy_root = ['old.service']\njustification = { 'a.service' = 'why', 'c.service' = ' ' }\n")], &[
                "[security.privileged_units] root entry b.service has no justification",
                "[security.privileged_units] root entry c.service has no justification",
            ]),
            ("unit-security", "unlisted oneshot; User= outside [Service]", &[(X, "[Service]\nType=oneshot\n[Install]\nUser=x\n")], &[UNLISTED]),
            ("unit-security", "unlisted, User=0", &[(X, "[Service]\nUser=0\nNoNewPrivileges=yes\n")], &[UNLISTED]),
            ("unit-security", "no root roster, hardened", &[(SSOT, UNROSTERED), (X, "[Service]\nNoNewPrivileges=yes\nProtectSystem=strict\n"), ("usr/lib/systemd/system/mios-u.service", GONE)], &[]),
            ("unit-security", "no root roster, exempt and oneshot units", &[(SSOT, UNROSTERED), (X, "[Service]\nType=oneshot\n"), ("usr/lib/systemd/system/mios-u.service", GONE), ("usr/lib/systemd/system/mios-exempt.service", "[Service]\n")], &[]),
            ("unit-security", "no root roster, bare unit", &[(SSOT, UNROSTERED), (X, "[Service]\nType=simple\n"), ("usr/lib/systemd/system/mios-u.service", GONE)], &[LACKS]),
            ("unit-security", "bare unit", &[(X, BARE)], &[LACKS]),
            ("unit-security", "one directive of each other kind", &[
                (X, "[Service]\nUser=x\nSystemCallFilter=@system-service\n"),
                ("usr/lib/systemd/system/mios-y.service", "[Service]\nUser=x\nCapabilityBoundingSet=CAP_CHOWN\n"),
                ("usr/lib/systemd/system/mios-z.service", "[Service]\nUser=x\nPrivateTmp=true\n"),
            ], &[]),
            ("unit-security", "disabling values", &[(X, "[Service]\nUser=x\nNoNewPrivileges=no\nProtectSystem=no\nPrivateTmp=no\n")], &[LACKS]),
            ("unit-security", "commented directive", &[(X, "[Service]\nUser=x\n# NoNewPrivileges=yes\n;PrivateTmp=yes\n")], &[LACKS]),
            ("unit-security", "directive in another section", &[(X, "[Unit]\nPrivateTmp=yes\n[Service]\nUser=x\n")], &[LACKS]),
            ("unit-security", "the last assignment wins", &[(X, "[Service]\nUser=x\nProtectHome=tmpfs\nProtectHome=no\n# PrivateTmp=yes\n")], &[LACKS]),
            ("unit-security", "attestation server enabled", &[
                ("usr/lib/systemd/system/mios-attest.service", "[Install]\nWantedBy=multi-user.target\n"),
                ("usr/lib/systemd/system/mios-attest-server.service", "[Install]\nWantedBy=Keylime.target\nWantedBy=a.target\n"),
                (PRESET, "disable mios-attest.service\nenable mios-attest.service\n"),
                ("etc/systemd/system-preset/1.preset", "enable mios-attest-server.service\n"),
            ], &[
                "usr/lib/systemd/system/mios-attest.service: mios-attest-server has 'WantedBy=multi-user.target' (ruling Q7: unit must be disabled until Keylime)",
                "usr/lib/systemd/system/mios-attest-server.service: mios-attest-server has 'WantedBy=a.target' (ruling Q7: unit must be disabled until Keylime)",
                "usr/lib/systemd/system-preset/90-mios.preset: mios-attest-server enabled in preset (ruling Q7: unit must be disabled until Keylime)",
                "etc/systemd/system-preset/1.preset: mios-attest-server enabled in preset (ruling Q7: unit must be disabled until Keylime)",
            ]),
            ("unit-security", "tracked units gone", &[INDEXED, (UNITS, GONE)], &["cannot run: usr/lib/systemd/system is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"]),
            ("preset-roster-complete", "sound tree", &[], &[]),
            ("preset-roster-complete", "no SSOT", &[(SSOT, GONE)], &[NO_SSOT]),
            ("preset-roster-complete", "no preset", &[(PRESET, GONE)], &["Missing preset file: @/usr/lib/systemd/system-preset/90-mios.preset"]),
            ("preset-roster-complete", "undecided units and orphan lines", &[
                ("usr/lib/systemd/system/mios-s.socket", ""),
                ("usr/lib/systemd/system/other.service", ""),
                (PRESET, "enable up.service\n# enable mios-a.timer\ndisable gone.service\nenable own.service\n"),
            ], &[
                "Undeclared MiOS unit: mios-a.timer has no enable/disable decision in usr/lib/systemd/system-preset/90-mios.preset",
                "Undeclared MiOS unit: mios-s.socket has no enable/disable decision in usr/lib/systemd/system-preset/90-mios.preset",
                "Undeclared Quadlet unit: mios-q.service (from mios-q.container) has no enable/disable decision in usr/lib/systemd/system-preset/90-mios.preset",
                "Orphan preset line: 'disable gone.service' does not resolve to any real or upstream unit",
                "Orphan preset line: 'enable own.service' does not resolve to any real or upstream unit",
            ]),
            ("unit-dependency-closure", "sound tree", &[], &[]),
            ("unit-dependency-closure", "no SSOT", &[(SSOT, GONE)], &[NO_SSOT]),
            ("unit-dependency-closure", "tracked Quadlets gone", &[INDEXED, (QUADLETS, GONE)], &["cannot run: usr/share/containers/systemd is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"]),
            ("unit-dependency-closure", "names near registered ones", &[(X, "[Unit]\nAfter=greetd-missing.service getty-pre-missing.target\nBindsTo=up@one_missing.service\n")], &[
                "usr/lib/systemd/system/mios-x.service: dangling reference After=greetd-missing.service",
                "usr/lib/systemd/system/mios-x.service: dangling reference After=getty-pre-missing.target",
                "usr/lib/systemd/system/mios-x.service: dangling reference BindsTo=up@one_missing.service",
            ]),
            ("unit-dependency-closure", "drop-in and nested Quadlet", &[
                ("usr/lib/systemd/system/a.service.d/x.conf", "After=up@two.service\nRequires= p-pod.service\n"),
                ("usr/share/containers/systemd/users/u.container", "Requisite=gone.service\n"),
            ], &[
                "usr/lib/systemd/system/a.service.d/x.conf: dangling reference After=up@two.service",
                "usr/lib/systemd/system/a.service.d/x.conf: dangling reference Requires=p-pod.service",
                "usr/share/containers/systemd/users/u.container: dangling reference Requisite=gone.service",
            ]),
            ("greenboot", "sound tree", &[], &[]),
            ("greenboot", "no SSOT", &[(SSOT, GONE)], &[NO_SSOT]),
            ("greenboot", "empty critical set", &[(SSOT, "[greenboot]\ncritical_services = [' ']\n")], &["(54) [greenboot].critical_services is empty or absent -- greenboot coverage would pass vacuously over an empty set"]),
            ("greenboot", "hermes not critical", &[(SSOT, "[greenboot]\ncritical_services = ['db']\n")], &["(54) [greenboot].critical_services must list 'hermes' as a critical service"]),
            ("greenboot", "no required.d", &[("usr/lib/greenboot/check/required.d", GONE)], &["(54) greenboot required checks directory (@/usr/lib/greenboot/check/required.d) is missing"]),
            ("greenboot", "derived unit not shipped", &[("usr/lib/systemd/system/worker.service", GONE)], &["(54) [greenboot].critical_services names 'hermes', but the probe would derive worker.service, which is not a shipped unit or a declared container"]),
            ("greenboot", "critical service without a unit", &[(SSOT, "[greenboot]\ncritical_services = ['hermes', 'mios-absent']\n[containers.mios-hermes]\n")], &["(54) [greenboot].critical_services names 'mios-absent', but the probe would derive mios-mios-absent.service, which is not a shipped unit or a declared container"]),
            ("greenboot", "probe script gone", &[(WANTED, GONE)], &[
                "(54) greenboot missing health-check script for critical service: hermes (no required.d script references hermes.service outside comments)",
                "(54) greenboot missing health-check script for critical service: db (no required.d script references db.service outside comments)",
            ]),
            ("greenboot", "named units cover services", &[(WANTED, "is-active mios-hermes.service db.service\n")], &[]),
            ("greenboot", "app probe and unlisted script in required.d", &[
                (REQUIRED, "curl /v1/models\n"),
                (WANTED, GONE),
                ("usr/lib/greenboot/check/required.d/9.sh", "systemctl is-active mios-hermes.service\n# db.service"),
            ], &[
                "(54) greenboot missing health-check script for critical service: db (no required.d script references db.service outside comments)",
                "(54) greenboot required.d script 9.sh is not listed in [greenboot.required].scripts",
                "(54) greenboot required.d script 1.sh holds an app-plane probe (/v1/models); move it to wanted.d",
            ]),
            ("os-update-timer-enabled", "uupd packaged", &[], &[]),
            ("os-update-timer-enabled", "bootc packaged", &[(SSOT, "[packages.a.b]\npkgs = ['bootc']\n")], &[]),
            ("os-update-timer-enabled", "no SSOT", &[(SSOT, GONE)], &[NO_SSOT]),
            ("os-update-timer-enabled", "only a like-named package and a note", &[(SSOT, "[packages.a]\npkgs = ['bootc-image-builder']\nnote = 'bootc'\n")], &["no OS updater package (uupd or bootc) declared in mios.toml [packages]"]),
        ];
        verify(CHECKS, base, rows);
    }

    #[test]
    fn the_shipped_policy_and_exposure_scores_read_as_declared() {
        let root = shipped();
        let ssot = support::ssot(&root).unwrap();
        let strings = |key: &str| support::strings(&ssot, key);
        let without = |all: &[&str], list: Vec<String>| -> Vec<String> {
            let absent = all.iter().filter(|n| !list.iter().any(|l| l == *n));
            absent.map(|n| (*n).to_owned()).collect()
        };
        let empty = |keys: &[&str]| -> Vec<String> {
            let empty = keys.iter().filter(|k| strings(k).is_empty());
            empty.map(|k| (*k).to_owned()).collect()
        };

        let app = ["40-mios-ai-plane.sh", "55-mios-db-check.sh"];
        let checks = root.join("usr/lib/greenboot/check");
        let misplaced = app.iter().filter(|n| {
            checks.join("required.d").join(n).exists() || !checks.join("wanted.d").join(n).exists()
        });
        let misplaced = misplaced.map(|n| (*n).to_owned()).collect();
        // The shipped markers recognise the shipped probe once it sits in required.d.
        let shipped_ssot = support::text(&root.join(SSOT)).unwrap();
        let probe = support::text(&checks.join("wanted.d").join(app[0])).unwrap();
        let moved = tree(&[&[
            (SSOT, &shipped_ssot),
            (
                "usr/lib/greenboot/check/required.d/40-mios-ai-plane.sh",
                &probe,
            ),
        ]]);
        let mut moved = outcome(CHECKS, "greenboot", moved.path());
        moved.retain(|f| f.contains(app[0]));

        let privileged = [
            "k3s.service",
            "mios-k3s-init.service",
            "mios-libvirtd-setup.service",
            "mios-ha-bootstrap.service",
            "mios-mok-enroll.service",
            "mios-luks-enroll.service",
            "mios-ceph-bootstrap.service",
            "mios-freeipa-enroll.service",
        ];
        // mios-k3s-init.service is on the roster ahead of its unit.
        let authored: Vec<_> = privileged
            .into_iter()
            .filter(|u| *u != "mios-k3s-init.service")
            .collect();
        let units = ssot["units"].as_table().unwrap().keys().cloned().collect();
        let mut terse = strings("security.privileged_units.root");
        terse.extend(strings("security.privileged_units.unconfined"));
        let reasons = &ssot["security"]["privileged_units"]["justification"];
        // hermes-worker.service is unconfined with no reason written yet: the one known gap.
        terse.retain(|u| {
            let why = reasons.get(u).and_then(Value::as_str).unwrap_or_default();
            why.trim().chars().count() < 20 && u != "hermes-worker.service"
        });

        let analyzed = "x\n→ Overall exposure level for mios-a.service: 9.6 UNSAFE :-{\n→ Overall exposure level for other.service: 9.9 UNSAFE\n→ Overall exposure level for mios-b.service: 9.2 UNSAFE\n";
        let (scored, exposed) = exposures(analyzed, 9.2).unwrap();

        let rows: [(&str, Vec<String>, &[&str]); 11] = [
            ("shipped greenboot split", outcome(CHECKS, "greenboot", &root), &[]),
            ("empty greenboot lists", empty(&["greenboot.required.scripts", "greenboot.required.forbidden_markers"]), &[]),
            ("app probes missing from wanted.scripts", without(&app, strings("greenboot.wanted.scripts")), &[]),
            ("app probes missing from required.scripts", without(&app, strings("greenboot.required.scripts")), &app),
            ("app probes in the wrong directory", misplaced, &[]),
            ("app probe moved to required.d", moved, &[
                "(54) greenboot required.d script 40-mios-ai-plane.sh is not listed in [greenboot.required].scripts",
                "(54) greenboot required.d script 40-mios-ai-plane.sh holds an app-plane probe (MIOS_GREENBOOT_CRITICAL_SERVICES); move it to wanted.d",
            ]),
            ("privileged units missing from the root roster", without(&privileged, strings("security.privileged_units.root")), &[]),
            ("privileged units missing from [units]", without(&authored, units), &[]),
            ("rostered units without a written reason", terse, &[]),
            ("empty legacy_root", empty(&["security.privileged_units.legacy_root"]), &[]),
            ("units over the ceiling", exposed, &["mios-a.service: exposure score 9.6 exceeds threshold 9.2 (systemd-analyze security ratchet)"]),
        ];
        let mut failed: Vec<String> = rows
            .into_iter()
            .filter(|(_, got, want)| got != want)
            .map(|(case, got, want)| format!("{case}:\n got {got:#?}\nwant {want:#?}"))
            .collect();
        if scored != 2 {
            failed.push(format!("scored units: got {scored}, want 2"));
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    const TMPFILES: &str = "usr/lib/tmpfiles.d/50-mios.conf";

    /// What keeps the Portal's status files from being written, or fresh, on a machine set up from this tree.
    /// It judges the units as [units] declares them; that the unit files agree is `ssot-units`' to say.
    fn status_writer_faults(root: &Path) -> Vec<String> {
        let ssot = support::ssot(root).unwrap();
        let status = &ssot["portal"]["status"];
        let number = |key: &str| status[key].as_integer().unwrap();
        let folder = status["snapshot_dir"].as_str().unwrap();
        let units = ssot["units"].as_table().unwrap();
        let agents = &ssot["user_units"]["mios-status-agents.service"]["Service"];
        let (writer, timer) = (
            &units["mios-podman-ps.service"]["Service"],
            &units["mios-podman-ps.timer"]["Timer"],
        );
        let values = |section: &Value, key: &str| match section.get(key) {
            Some(Value::Array(lines)) => lines.iter().map(string).collect(),
            line => Vec::from_iter(line.map(string)),
        };
        let seconds = |section: &Value, key: &str| -> Option<i64> {
            let value = section.get(key).map(string)?;
            let digits = value.trim_end_matches(|c: char| !c.is_ascii_digit());
            let unit = match value[digits.len()..].trim() {
                "s" | "sec" => 1,
                "min" => 60,
                "h" => 3600,
                _ => return None,
            };
            Some(digits.parse::<i64>().ok()? * unit)
        };
        let writes = |key: &str| -> Vec<String> {
            let mut lines = values(writer, key);
            lines.retain(|line| line.contains("portal-spec") || line.contains("portal_spec"));
            lines
        };
        let tmpfiles = support::text(&root.join(TMPFILES)).unwrap();
        let mut made = tmpfiles
            .lines()
            .filter(|l| l.starts_with("d ") && l.contains("/status"))
            .filter_map(|l| l.split_whitespace().nth(1));
        let barred = |section: &Value| {
            let grants = values(section, "ReadWritePaths").join(" ");
            values(section, "ProtectSystem")
                .last()
                .is_some_and(|v| v == "strict")
                && !grants.split_whitespace().any(|g| g == folder)
        };
        let faults = [
            (
                "the writer is not the one ExecStopPost=- line",
                writes("ExecStopPost") != ["-/usr/bin/miosd portal-spec"]
                    || !writes("ExecStartPost").is_empty(),
            ),
            (
                "the timer is slower than stale_after_s",
                seconds(timer, "OnUnitActiveSec").is_none_or(|s| s >= number("stale_after_s")),
            ),
            (
                "two probes do not fit in TimeoutStopSec",
                seconds(writer, "TimeoutStopSec")
                    .is_none_or(|s| 2 * number("probe_timeout_s") >= s),
            ),
            (
                "a retired mios-status-spec unit is back",
                units.keys().any(|u| u.starts_with("mios-status-spec")),
            ),
            (
                "tmpfiles does not make exactly snapshot_dir",
                made.next() != Some(folder) || made.next().is_some(),
            ),
            ("the spec writer may not write snapshot_dir", barred(writer)),
            (
                "the agents writer may not write snapshot_dir",
                barred(agents),
            ),
        ];
        let faults = faults.iter().filter(|(_, bad)| *bad);
        faults.map(|(what, _)| (*what).to_owned()).collect()
    }

    #[test]
    fn the_portal_status_writers_fit_their_settings() {
        const NO_WRITER: &str = "the writer is not the one ExecStopPost=- line";
        const NO_ROOM: &str = "two probes do not fit in TimeoutStopSec";
        const AGENTS: &str = "[user_units.\"mios-status-agents.service\".Service]\n";
        const HOST: &str = "[units.\"mios-podman-ps.service\".Service]\n";
        const TIMER: &str = "[units.\"mios-podman-ps.timer\".Timer]\n";
        const EVERY: &str = "OnBootSec = \"10s\"\nOnUnitActiveSec = \"15s\"";
        const STOP: &str = "miosd portal-spec\"\nTimeoutStopSec = \"60s\"";
        let strict = |table: &str, grants: &str| {
            format!("{table}ProtectSystem = \"strict\"\nReadWritePaths = \"{grants}\"\n")
        };
        // Case, file, what is replaced by what in it, the faults wanted.
        let rows: &[(&str, &str, &str, &str, &[&str])] = &[
            ("the shipped settings", SSOT, "", "", &[]),
            (
                "a writer that a failing podman skips",
                SSOT,
                "ExecStopPost = \"-/usr/bin/miosd portal",
                "ExecStartPost = \"-/usr/bin/miosd portal",
                &[NO_WRITER],
            ),
            (
                "a writer that can fail the unit",
                SSOT,
                "\"-/usr/bin/miosd portal",
                "\"/usr/bin/miosd portal",
                &[NO_WRITER],
            ),
            (
                "no room for two probes",
                SSOT,
                "\nprobe_timeout_s = 20 ",
                "\nprobe_timeout_s = 30 ",
                &[NO_ROOM],
            ),
            (
                "no time limit",
                SSOT,
                STOP,
                "miosd portal-spec\"",
                &[NO_ROOM],
            ),
            (
                "a timer as slow as the limit",
                SSOT,
                EVERY,
                "OnUnitActiveSec = \"2min\"",
                &["the timer is slower than stale_after_s"],
            ),
            (
                "a retired unit",
                SSOT,
                TIMER,
                &format!("[units.\"mios-status-spec.timer\".Timer]\n{TIMER}"),
                &["a retired mios-status-spec unit is back"],
            ),
            (
                "another status directory",
                TMPFILES,
                "d /run/mios/status ",
                "d /run/mios/status2 ",
                &["tmpfiles does not make exactly snapshot_dir"],
            ),
            (
                "a strict spec writer without the grant",
                SSOT,
                HOST,
                &strict(HOST, "/run/other"),
                &["the spec writer may not write snapshot_dir"],
            ),
            (
                "a strict agents writer without the grant",
                SSOT,
                AGENTS,
                &strict(AGENTS, "/run/other"),
                &["the agents writer may not write snapshot_dir"],
            ),
            (
                "a strict agents writer with the grant",
                SSOT,
                AGENTS,
                &strict(AGENTS, "/run/other /run/mios/status"),
                &[],
            ),
        ];
        let text = |rel: &str| support::text(&shipped().join(rel)).unwrap();
        let (ssot, tmpfiles) = (text(SSOT), text(TMPFILES));
        for (case, file, from, to, want) in rows {
            let plant = |rel: &str, text: &str| {
                assert!(rel != *file || text.contains(from), "{case}: {from}");
                let times = usize::from(rel == *file);
                text.replacen(from, to, times)
            };
            let (ssot, tmpfiles) = (plant(SSOT, &ssot), plant(TMPFILES, &tmpfiles));
            let dir = tree(&[&[(SSOT, &ssot), (TMPFILES, &tmpfiles)]]);
            assert_eq!(status_writer_faults(dir.path()), *want, "{case}");
        }
    }

    /// The Settings page's own code, run on the shipped mios.toml: which of these settings it shows.
    #[test]
    fn the_settings_page_offers_the_status_poll_rate_and_no_host_constant() {
        const PAGE: &str = r##"
import { readFileSync } from "node:fs";
const [root, ...ids] = process.argv.slice(1);
const toml = await import(root + "/usr/lib/mios/ts/portal/toml.ts");
const page = await import(root + "/usr/lib/mios/ts/portal/settings.ts");
const shipped = readFileSync(root + "/usr/share/mios/mios.toml", "utf8");
const model = page.makeModel(shipped, toml.parseToml(shipped), null);
for (const id of ids) {
  const path = page.splitPath(id);
  const mark = 'data-field="' + toml.pathId(path).replace(/"/g, "&quot;") + '"';
  // A small table is shown on the page of the table above it.
  const homes = [path.slice(0, -1), path.slice(0, -2)].map((p) => toml.pathId(p));
  if (homes.some((home) => home && (page.settingsPage(model, "#", home, "", -1) || "").includes(mark))) console.log(id);
}"##;
        let keys = [
            "snapshot_dir",
            "repo_root",
            "probe_timeout_s",
            "request_timeout_s",
            "refresh_s",
        ];
        let out = Command::new("node")
            .args(["--no-warnings", "--input-type=module", "-e", PAGE, "--"])
            .arg(shipped().canonicalize().unwrap())
            .args(keys.map(|key| format!("portal.status.{key}")))
            .output();
        let out = match out {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                eprintln!("skipped: node is not installed");
                return;
            }
            out => out.unwrap(),
        };
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        assert!(out.status.success(), "{}", text(&out.stderr));
        assert_eq!(text(&out.stdout), "portal.status.refresh_s\n");
    }
}
