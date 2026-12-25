// AI-hint: Law-9 extension gate: every bare ${MIOS_*} the Quadlet renderer leaves unbaked must be supplied at runtime by the unit's own [Service] Environment= or by the install.env system-sync-env renders.
// AI-related: tools/native/mios-render-quadlets/src/main.rs, usr/libexec/mios/system-sync-env.sh, usr/share/mios/mios.toml

use crate::Report;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const CHECK: &str = "protected-refs";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// The renderer's rule, reproduced: a unit declaring `Environment=` or
/// `EnvironmentFile=` **in `[Service]`** owns its Exec refs. The section is
/// load-bearing -- `[Container] Environment=` is podman's `--env` and confers
/// nothing on systemd's expansion.
pub fn declares_unit_environment(content: &str) -> bool {
    let mut in_service = false;
    for line in content.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            in_service = t == "[Service]";
            continue;
        }
        if in_service && (t.starts_with("Environment=") || t.starts_with("EnvironmentFile=")) {
            return true;
        }
    }
    false
}

pub fn directive_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let eq = t.find('=')?;
    Some(t[..eq].trim())
}

pub fn continues(line: &str) -> bool {
    line.trim_end().ends_with('\\')
}

pub fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') || t.starts_with(';')
}

/// Names referenced as a BARE `${MIOS_*}`. `${VAR:-default}` is excluded on
/// purpose: systemd never expands that form, so the renderer always bakes it
/// and it is never left to arrive at runtime.
fn bare_refs(line: &str, out: &mut BTreeSet<String>) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] != b'$' || bytes[i + 1] != b'{' {
            i += 1;
            continue;
        }
        let start = i + 2;
        let Some(close) = line[start..].find('}') else {
            break;
        };
        let inner = &line[start..start + close];
        if inner.starts_with("MIOS_")
            && inner
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            out.insert(inner.to_string());
        }
        i = start + close + 1;
    }
}

/// The words of a systemd directive value, quotes removed. systemd accepts
/// several whitespace-separated words on one directive and allows quoting one
/// that contains spaces.
pub fn unquoted_words(rest: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut tok = String::new();
    let mut quote: Option<char> = None;
    let push = |t: &mut String, out: &mut Vec<String>| {
        if !t.is_empty() {
            out.push(std::mem::take(t));
        }
    };
    for c in rest.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => tok.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => push(&mut tok, &mut out),
            None => tok.push(c),
        }
    }
    push(&mut tok, &mut out);
    out
}

/// Names a `[Service] Environment=` line assigns.
fn env_assignments(rest: &str, out: &mut BTreeSet<String>) {
    for word in unquoted_words(rest) {
        if let Some((k, _)) = word.split_once('=') {
            let k = k.trim();
            if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                out.insert(k.to_string());
            }
        }
    }
}

/// Names a unit writes into its own `EnvironmentFile=` before it starts; systemd would replace a single `%`.
fn written_before_start(commands: &[&str], env_files: &BTreeSet<&str>, out: &mut BTreeSet<String>) {
    for command in commands {
        let target = command.rsplit_once('>').map_or("", |(_, path)| path);
        let target = target.trim().trim_end_matches(['\'', '"']);
        if !env_files.contains(target) || command.replace("%%", "").contains('%') {
            continue;
        }
        let words = command.split(|c: char| c.is_whitespace() || c == '"' || c == '\'');
        for word in words {
            env_assignments(word, out);
        }
    }
}

/// Per unit: the bare refs the renderer protects, and the names the unit's own
/// `[Service]` lines supply.
fn scan_unit(
    content: &str,
    runtime_ref_directives: &[String],
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut protected = BTreeSet::new();
    let mut supplied = BTreeSet::new();
    if !declares_unit_environment(content) {
        return (protected, supplied);
    }
    let (mut env_files, mut before_start) = (BTreeSet::new(), Vec::new());
    let mut in_service = false;
    let mut in_runtime_ref = false;
    for line in content.lines() {
        let t = line.trim();
        if !in_runtime_ref && t.starts_with('[') && t.ends_with(']') {
            in_service = t == "[Service]";
            continue;
        }
        if is_comment(line) {
            continue;
        }
        if in_service {
            if let Some(rest) = t.strip_prefix("Environment=") {
                env_assignments(rest, &mut supplied);
            } else if let Some(path) = t.strip_prefix("EnvironmentFile=") {
                env_files.insert(path.trim_start_matches('-'));
            } else if let Some(command) = t.strip_prefix("ExecStartPre=") {
                before_start.push(command);
            }
        }
        if !in_runtime_ref {
            in_runtime_ref = match directive_of(line) {
                Some(d) => runtime_ref_directives.iter().any(|r| r == d),
                None => false,
            };
        }
        if in_runtime_ref {
            bare_refs(line, &mut protected);
        }
        // A directive continued with a trailing backslash owns its
        // continuation lines: mios-agents.service writes its whole `podman run`
        // that way and carries twelve of its thirteen refs there.
        if !continues(line) {
            in_runtime_ref = false;
        }
    }
    written_before_start(&before_start, &env_files, &mut supplied);
    (protected, supplied)
}

fn walk(
    dir: &Path,
    depth: usize,
    max_depth: usize,
    exts: &BTreeSet<String>,
    out: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    if depth > max_depth {
        return Ok(());
    }
    let mut entries = std::fs::read_dir(dir)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, depth + 1, max_depth, exts, out)?;
        } else if p.is_file() {
            let keep = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| exts.contains(e))
                .unwrap_or(false);
            if keep {
                out.push(p);
            }
        }
    }
    Ok(())
}

/// The install.env a deploy actually leaves on disk. `system-sync-env.sh` is
/// the oracle among the four environment projections because it is the LAST
/// writer of that file: whatever it does not emit is not on the host, however
/// faithfully something earlier wrote it.
fn install_env_names(root: &Path) -> Result<BTreeSet<String>, String> {
    let script = root.join("usr/libexec/mios/system-sync-env.sh");
    if !script.is_file() {
        return Err(format!("{} is missing", script.display()));
    }
    let out = std::process::Command::new("bash")
        .arg(&script)
        .arg("--dry-run")
        .env("MIOS_ROOT", root)
        .current_dir(root)
        .output()
        .map_err(|e| format!("system-sync-env.sh could not be run: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "system-sync-env.sh --dry-run failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut names = BTreeSet::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if let Some((k, _)) = t.split_once('=') {
            names.insert(k.trim().to_string());
        }
    }
    if names.is_empty() {
        return Err("system-sync-env.sh --dry-run emitted no assignments".to_string());
    }
    Ok(names)
}

fn strings(v: Option<&toml::Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn check(root: &Path) -> Report {
    let ssot = root.join("usr/share/mios/mios.toml");
    let Ok(text) = std::fs::read_to_string(&ssot) else {
        return cannot_run(format!("{} could not be read", ssot.display()));
    };
    let Ok(val) = text.parse::<toml::Value>() else {
        return cannot_run("usr/share/mios/mios.toml did not parse");
    };
    let Some(qr) = val.get("build").and_then(|b| b.get("quadlet_render")) else {
        return cannot_run(
            "[build.quadlet_render] is missing, so the renderer's own scope is unknown",
        );
    };

    // Read the SCOPE from the same table the renderer reads. A gate that
    // re-declares the directive list can pass while the renderer protects
    // something the gate never looked at.
    let directives = strings(qr.get("runtime_ref_directives"));
    let exts: BTreeSet<String> = strings(qr.get("extensions")).into_iter().collect();
    let dirs = strings(qr.get("dirs"));
    let max_depth = qr
        .get("max_depth")
        .and_then(|v| v.as_integer())
        .unwrap_or(2)
        .max(1) as usize;
    if directives.is_empty() || exts.is_empty() || dirs.is_empty() {
        return cannot_run(
            "[build.quadlet_render] declares no directives, extensions or dirs -- the scan would be empty",
        );
    }

    let mut files: Vec<PathBuf> = Vec::new();
    for d in &dirs {
        let rel = d.trim_start_matches('/');
        let full = root.join(rel);
        if full.is_dir() {
            if let Err(e) = walk(&full, 1, max_depth, &exts, &mut files) {
                return cannot_run(format!("{d} could not be listed: {e}"));
            }
        }
    }
    if files.is_empty() {
        return cannot_run("no unit files were scanned, so nothing was compared");
    }

    let supplied_globally = match install_env_names(root) {
        Ok(n) => n,
        Err(e) => return cannot_run(e),
    };

    let mut findings: Vec<String> = Vec::new();
    let mut units_with_protection = 0usize;
    let mut refs_checked = 0usize;
    let mut per_unit: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for path in &files {
        let body = match std::fs::read(path) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => return cannot_run(format!("{} could not be read: {e}", path.display())),
        };
        let (protected, supplied_locally) = scan_unit(&body, &directives);
        if protected.is_empty() {
            continue;
        }
        units_with_protection += 1;
        let rel = path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        for name in &protected {
            refs_checked += 1;
            if supplied_locally.contains(name) || supplied_globally.contains(name) {
                continue;
            }
            per_unit.entry(rel.clone()).or_default().push(name.clone());
        }
    }

    // Empty-set pass: if nothing was protected, this gate compared nothing and
    // must say so rather than report a clean tree.
    if refs_checked == 0 {
        return cannot_run(
            "no unit protects a bare ${MIOS_*} on a runtime-ref directive, so nothing was compared",
        );
    }

    for (unit, names) in &per_unit {
        for name in names {
            findings.push(format!(
                "{unit}: ${{{name}}} is left unbaked for systemd to expand, but no [Service] \
                 Environment= in that unit and no install.env line supplies it -- systemd expands \
                 an absent name to the empty string, so the value silently disappears at runtime"
            ));
        }
    }

    let ok = findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary: format!(
            "{refs_checked} protected ref(s) across {units_with_protection} unit(s) all arrive \
             from the unit's own Environment= or from install.env"
        ),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Per unit: the refs left for systemd, and the names its own Environment= supplies.
    #[test]
    fn a_unit_protects_and_supplies_exactly_these_names() {
        let env = "[Service]\nEnvironmentFile=-/x\n";
        let rows: &[(&str, String, &[&str], &[&str])] = &[
            (
                "a bare ref on Exec is protected",
                format!("{env}ExecStart=/bin/x ${{MIOS_A}}\n"),
                &["MIOS_A"],
                &[],
            ),
            (
                "an Environment= line supplies the name",
                "[Service]\nEnvironment=MIOS_A=1\nExecStart=/bin/x ${MIOS_A}\n".into(),
                &["MIOS_A"],
                &["MIOS_A"],
            ),
            (
                "a quoted value still declares its name",
                "[Service]\nEnvironment=\"MIOS_M=Some Model (High)\"\nExecStart=/bin/x ${MIOS_M}\n"
                    .into(),
                &["MIOS_M"],
                &["MIOS_M"],
            ),
            (
                "one line can assign several names",
                "[Service]\nEnvironment=MIOS_A=1 'MIOS_B=x y' C=\"d e\" junk\n".into(),
                &[],
                &["C", "MIOS_A", "MIOS_B"],
            ),
            (
                "a command before the start writes the unit's own env file",
                "[Service]\nEnvironmentFile=-/run/x.env\nExecStartPre=/bin/sh -c 'printf \"MIOS_A=\\\"%%s\\\"\\n\" \"$(get a)\" > /run/x.env'\nExecStart=/bin/x ${MIOS_A}\n"
                    .into(),
                &["MIOS_A"],
                &["MIOS_A"],
            ),
            (
                "it writes another file, or systemd's own %s",
                "[Service]\nEnvironmentFile=/run/x.env\nExecStartPre=/bin/sh -c 'echo MIOS_A=1 > /run/y.env'\nExecStartPre=/bin/sh -c 'printf MIOS_B=%s 1 > /run/x.env'\nExecStart=/bin/x ${MIOS_A}\n"
                    .into(),
                &["MIOS_A"],
                &[],
            ),
            // The renderer always bakes the defaulted form, so it never arrives at runtime.
            (
                "the defaulted form is baked",
                format!("{env}ExecStart=/bin/x ${{MIOS_A:-8900}}\n"),
                &[],
                &[],
            ),
            // Podman's --env confers nothing on systemd's expansion.
            (
                "without [Service] env everything is baked",
                "[Container]\nEnvironment=X=1\nExecStart=/bin/x ${MIOS_A}\n".into(),
                &[],
                &[],
            ),
            (
                "continuation lines belong to their directive",
                format!(
                    "{env}ExecStart=/bin/run \\\n  --env A=${{MIOS_A}} \\\n  --env B=${{MIOS_B}}\n"
                ),
                &["MIOS_A", "MIOS_B"],
                &[],
            ),
            (
                "a directive systemd does not expand is baked",
                format!("{env}Image=registry/${{MIOS_A}}\n"),
                &[],
                &[],
            ),
            (
                "a comment is not a directive, nor part of one it interrupts",
                format!(
                    "{env}#ExecStart=/bin/x ${{MIOS_A}}\nExecStart=/bin/run \\\n# ${{MIOS_B}}\n  ${{MIOS_C}}\n"
                ),
                &["MIOS_C"],
                &[],
            ),
        ];
        let directives = ["ExecStart".to_string(), "ExecStartPre".to_string()];
        let mut failed = Vec::new();
        for (name, unit, protected, supplied) in rows {
            let (p, s) = scan_unit(unit, &directives);
            if !p.iter().eq(protected.iter()) || !s.iter().eq(supplied.iter()) {
                failed.push(format!(
                    "{name}: want {protected:?} {supplied:?}, got {p:?} {s:?}"
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }

    const SCOPE: &str = "[build.quadlet_render]\nextensions=['service']\ndirs=['/units','/absent']\nmax_depth=2\nruntime_ref_directives=['ExecStart']\n";
    const SUPPLY: &str = "echo '# rendered'; echo MIOS_GLOBAL=1\n";

    /// Each protected ref against the unit's own supply and the rendered install.env.
    #[test]
    fn every_protected_ref_must_arrive() {
        let unit = |env: &str, name: &str| {
            format!("[Service]\nEnvironmentFile=-/x\n{env}ExecStart=/bin/x ${{{name}}}\n")
        };
        let missing = |at: &str, name: &str| {
            format!("{at}: ${{{name}}} is left unbaked for systemd to expand, but no [Service] Environment= in that unit \
                     and no install.env line supplies it -- systemd expands an absent name to the empty string, so the value \
                     silently disappears at runtime")
        };
        let global = unit("", "MIOS_GLOBAL");
        type Row<'a> = (
            &'a str,
            &'a str,
            &'a str,
            Vec<(&'a str, String)>,
            Result<Vec<String>, &'a str>,
        );
        let rows: Vec<Row> = vec![
            (
                "install.env supplies it",
                SCOPE,
                SUPPLY,
                vec![("units/a.service", global.clone())],
                Ok(vec![]),
            ),
            (
                "the unit supplies it",
                SCOPE,
                SUPPLY,
                vec![(
                    "units/a.service",
                    unit("Environment=\"MIOS_LANE_MODEL=a b\"\n", "MIOS_LANE_MODEL"),
                )],
                Ok(vec![]),
            ),
            (
                "the supply line is gone and the ref is not",
                SCOPE,
                SUPPLY,
                vec![
                    ("units/a.service", unit("", "MIOS_LANE_MODEL")),
                    ("units/users/b.service", unit("", "MIOS_B")),
                ],
                Ok(vec![
                    missing("units/a.service", "MIOS_LANE_MODEL"),
                    missing("units/users/b.service", "MIOS_B"),
                ]),
            ),
            (
                "files outside the renderer's scope are not judged",
                SCOPE,
                SUPPLY,
                vec![
                    ("units/a.service", global.clone()),
                    ("units/a.txt", unit("", "MIOS_B")),
                    ("units/x/y/deep.service", unit("", "MIOS_C")),
                ],
                Ok(vec![]),
            ),
            (
                "a unit that is not UTF-8 text throughout is still judged",
                SCOPE,
                SUPPLY,
                vec![("units/a.service", format!("latin1:{}", unit("", "MIOS_B")))],
                Ok(vec![missing("units/a.service", "MIOS_B")]),
            ),
            (
                "an unreadable unit",
                SCOPE,
                SUPPLY,
                vec![
                    ("units/a.service", global.clone()),
                    ("units/b.service", "->/proc/self/mem".into()),
                ],
                Err("b.service could not be read"),
            ),
            (
                "no protected ref at all",
                SCOPE,
                SUPPLY,
                vec![("units/a.service", unit("", "OTHER"))],
                Err("nothing was compared"),
            ),
            (
                "no unit files",
                SCOPE,
                SUPPLY,
                vec![],
                Err("no unit files were scanned"),
            ),
            (
                "the renderer that writes install.env fails",
                SCOPE,
                "echo broken >&2; exit 3\n",
                vec![("units/a.service", global.clone())],
                Err("--dry-run failed: broken"),
            ),
            (
                "it emits nothing",
                SCOPE,
                "true\n",
                vec![("units/a.service", global.clone())],
                Err("emitted no assignments"),
            ),
            (
                "it is absent",
                SCOPE,
                "",
                vec![("units/a.service", global.clone())],
                Err("system-sync-env.sh is missing"),
            ),
            (
                "the renderer's scope is absent",
                "[build]\n",
                SUPPLY,
                vec![("units/a.service", global.clone())],
                Err("[build.quadlet_render] is missing"),
            ),
            (
                "the renderer's scope is empty",
                "[build.quadlet_render]\ndirs=['/units']\n",
                SUPPLY,
                vec![("units/a.service", global.clone())],
                Err("the scan would be empty"),
            ),
            (
                "the SSOT does not parse",
                "[build\n",
                SUPPLY,
                vec![("units/a.service", global.clone())],
                Err("did not parse"),
            ),
            (
                "the SSOT is absent",
                "",
                SUPPLY,
                vec![("units/a.service", global)],
                Err("could not be read"),
            ),
        ];
        let mut failed = Vec::new();
        for (name, ssot, script, units, want) in rows {
            let d = tempfile::tempdir().unwrap();
            let plant = |rel: &str, text: &str| {
                let path = d.path().join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                if let Some(to) = text.strip_prefix("->") {
                    std::os::unix::fs::symlink(to, path).unwrap();
                } else if let Some(text) = text.strip_prefix("latin1:") {
                    std::fs::write(path, [b"# \xe9\n", text.as_bytes()].concat()).unwrap();
                } else if !text.is_empty() {
                    std::fs::write(path, text).unwrap();
                }
            };
            plant("usr/share/mios/mios.toml", ssot);
            plant("usr/libexec/mios/system-sync-env.sh", script);
            units.iter().for_each(|(rel, text)| plant(rel, text));
            let r = check(d.path());
            let good = match &want {
                Ok(findings) => {
                    r.could_not_run.is_none()
                        && r.findings == *findings
                        && r.ok == findings.is_empty()
                }
                Err(why) => !r.ok && r.could_not_run.as_ref().is_some_and(|w| w.contains(why)),
            };
            if !good {
                failed.push(format!(
                    "{name}: want {want:?}, got {:?} {:?}",
                    r.could_not_run, r.findings
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
