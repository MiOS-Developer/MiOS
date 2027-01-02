// AI-hint: Boot-integrity and firstboot degrade-open checks for miosd drift runner.
// AI-related: usr/libexec/mios, automation/firstboot, automation/78-greenboot.sh, etc/greenboot

use super::audit::{self, Audit};
use super::{Check, DriftCtx, Verdict};
use regex::Regex;
use std::collections::BTreeMap;
use std::process::Command;

pub struct FirstbootDegradeOpenCheck;
impl Check for FirstbootDegradeOpenCheck {
    fn id(&self) -> &'static str {
        "check_firstboot_degrade_open"
    }
    fn describe(&self) -> &'static str {
        "Assert all firstboot scripts implement explicit degrade-open fallback handling"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(degrade_open(ctx))
    }
}

pub struct GreenbootEnablementCheck;
impl Check for GreenbootEnablementCheck {
    fn id(&self) -> &'static str {
        "check_greenboot_enablement"
    }
    fn describe(&self) -> &'static str {
        "Assert greenboot health check scripts are correctly registered and enabled"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(greenboot(ctx))
    }
}

// Law 12 scan roots, "usr/libexec/mios/*firstboot*" and "automation/firstboot/*.sh":
// (dir, infix, suffix).
// Both roots are the gate's subject, so a missing one fails instead of shrinking it.
const FIRSTBOOT_ROOTS: [(&str, &str, &str); 2] = [
    ("usr/libexec/mios", "firstboot", ""),
    ("automation/firstboot", "", ".sh"),
];
const FIRSTBOOT_SKIP: [&str; 5] = [".pyc", ".bak", ".keep", ".orig", ".rej"];

fn firstboot_subjects(ctx: &DriftCtx) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for (dir, infix, suffix) in FIRSTBOOT_ROOTS {
        let entries = std::fs::read_dir(ctx.root.join(dir)).map_err(|e| format!("{dir}: firstboot scan root unreadable ({e}); restore it or update the Law 12 scan roots"))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("{dir}: {e}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            // glob '*' never matches a leading dot.
            if name.starts_with('.')
                || !name.contains(infix)
                || !name.ends_with(suffix)
                || FIRSTBOOT_SKIP.iter().any(|s| name.ends_with(s))
                || entry.path().is_dir()
            {
                continue;
            }
            // A link to miosd is a compiled tool, not a script this scan can read. Any
            // other link stays a subject, so a dangling one is reported as unreadable.
            if std::fs::read_link(entry.path()).is_ok_and(|to| to.ends_with("miosd")) {
                continue;
            }
            out.push(format!("{dir}/{name}"));
        }
    }
    out.sort();
    Ok(out)
}

/// Join backslash continuations and parenthesised runs into one logical line: the guard
/// usually lands after a continuation or a closing paren, so a physical scan reports
/// guarded calls as unguarded.
fn logical_lines(text: &str) -> Vec<(usize, String)> {
    let lines: Vec<&str> = text.split('\n').collect();
    let (mut out, mut buf, mut start, mut depth) = (Vec::new(), String::new(), None, 0usize);
    for (index, line) in lines.iter().enumerate() {
        let first = *start.get_or_insert(index + 1);
        let stripped = line.trim_end();
        let continued = stripped.ends_with('\\');
        buf.push_str(if continued {
            &stripped[..stripped.len() - 1]
        } else {
            line
        });
        depth = (depth + line.matches('(').count()).saturating_sub(line.matches(')').count());
        if continued || depth > 0 {
            buf.push(' ');
            continue;
        }
        out.push((first, std::mem::take(&mut buf)));
        start = None;
    }
    if !buf.is_empty() {
        out.push((start.unwrap_or(lines.len()), buf));
    }
    out
}

struct Egress {
    call: Regex,
    guard: Regex,
    errexit_on: Regex,
    errexit_off: Regex,
    narration: Regex,
}

impl Egress {
    fn new() -> Result<Self, String> {
        let compile = |p: &str| Regex::new(p).map_err(|e| e.to_string());
        Ok(Self {
            call: compile(
                r"\b(curl|wget|podman\s+pull|skopeo\s+copy|dnf\s+(install|upgrade)|git\s+clone|bootc\s+(switch|upgrade)|pip\s+install|hf\s+download|huggingface-cli\s+download|rpm-ostree|flatpak\s+install)\b",
            )?,
            // errexit does not fire on a condition or on the left of a && / || list.
            guard: compile(
                r"\|\||^\s*(if|while|until|elif)\s|&&\s*(true|:|return|exit)|\|\|\s*(return|exit)",
            )?,
            // Column 0 only: an indented 'set +e' is inside a function or subshell and must
            // not exempt later top-level lines. 'trap ... EXIT' is deliberately no escape.
            errexit_on: compile(r"^set\s+-[a-zA-Z]*e|^set\s+-o\s+errexit")?,
            errexit_off: compile(r"^set\s+\+[a-zA-Z]*e|^set\s+\+o\s+errexit")?,
            // A fetch named inside a log/echo string is documentation, not a call.
            narration: compile(r"^\s*(_?log\w*|echo|printf|cat|#)\b")?,
        })
    }

    /// Egress calls reached with errexit active and no fallback on their own logical line.
    fn scan(&self, text: &str) -> Vec<(usize, String)> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let (mut errexit, mut bad) = (false, Vec::new());
        for (number, line) in logical_lines(&text) {
            if line.trim_start().starts_with('#') || self.narration.is_match(&line) {
                continue;
            }
            if self.errexit_on.is_match(&line) {
                errexit = true;
            }
            if self.errexit_off.is_match(&line) {
                errexit = false;
            }
            if errexit && self.call.is_match(&line) && !self.guard.is_match(&line) {
                bad.push((
                    number,
                    line.split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(100)
                        .collect(),
                ));
            }
        }
        bad
    }
}

// The legacy check grepped the whole FILE for '|| true' (or set +e / trap / exit 0) and
// called that degrade-open: one unrelated cleanup guard certified a script that really
// aborted firstboot on an unreachable API. The question is scoped to each egress call.
fn degrade_open(ctx: &DriftCtx) -> Audit {
    let egress = Egress::new()?;
    let subjects = firstboot_subjects(ctx)?;
    let (mut examined, mut errors) = (0, Vec::new());
    for path in &subjects {
        match std::fs::read(ctx.root.join(path)) {
            // A zero-byte script holds no egress call to judge: not a subject.
            Ok(bytes) if bytes.is_empty() => {}
            Ok(bytes) => {
                examined += 1;
                for (number, text) in egress.scan(&String::from_utf8_lossy(&bytes)) {
                    errors.push(format!("{path}:{number}: does not degrade open (Law 12): egress call runs under active set -e with no fallback -- {text}; add '|| true'/'|| return', test it in an 'if', or drop errexit around it"));
                }
            }
            Err(e) => errors.push(format!("{path}:0: unreadable firstboot script: {e}")),
        }
    }
    audit::finish(
        examined,
        errors,
        "firstboot scripts whose egress calls all degrade open (Law 12)",
    )
}

const GREENBOOT_PHASE: &str = "automation/78-greenboot.sh";
const GREENBOOT_UNITS: [&str; 2] = [
    "greenboot-healthcheck.service",
    "greenboot-set-rollback-trigger.service",
];
const GREENBOOT_DIR: &str = "etc/greenboot";

/// Index modes from `git ls-files -s`: the mode git checks out, which a Windows
/// filesystem cannot express and which the image COPY inherits.
fn git_modes(ctx: &DriftCtx, under: &str) -> Result<BTreeMap<String, String>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(&ctx.root)
        .args(["ls-files", "-s", "-z", "--", under])
        .output()
        .map_err(|e| format!("git ls-files -s: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git ls-files -s {under} {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let text = String::from_utf8(output.stdout).map_err(|e| format!("git ls-files -s: {e}"))?;
    Ok(text
        .split('\0')
        .filter_map(|record| {
            let (meta, path) = record.split_once('\t')?;
            Some((path.to_owned(), meta.split_whitespace().next()?.to_owned()))
        })
        .collect())
}

#[cfg(unix)]
fn executable(path: &std::path::Path) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt;
    Ok(std::fs::metadata(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .permissions()
        .mode()
        & 0o111
        != 0)
}

#[cfg(not(unix))]
fn executable(path: &std::path::Path) -> Result<bool, String> {
    Err(format!(
        "{}: no git index entry and this platform has no executable bit; run from a git checkout",
        path.display()
    ))
}

fn greenboot(ctx: &DriftCtx) -> Audit {
    let text = audit::read(&ctx.root, GREENBOOT_PHASE)?;
    // A unit named only in a comment is not enabled: the legacy grep accepted that.
    let code: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    let enable =
        Regex::new(r"\bsystemctl\b.*\benable\b|\bln\s+-[A-Za-z]*s").map_err(|e| e.to_string())?;
    let mut errors = Vec::new();
    if !code.iter().any(|line| enable.is_match(line)) {
        errors.push(format!("{GREENBOOT_PHASE}:1: no enablement command (systemctl enable, or ln -s into a .wants directory) outside comments; greenboot services are never enabled"));
    }
    for unit in GREENBOOT_UNITS {
        if !code.iter().any(|line| line.contains(unit)) {
            errors.push(format!("{GREENBOOT_PHASE}:1: {unit} is not enabled outside comments; add it to the greenboot enablement commands"));
        }
    }
    let scripts: Vec<String> = audit::files(&ctx.root, GREENBOOT_DIR)?
        .into_iter()
        .filter(|p| p.ends_with(".sh"))
        .collect();
    if scripts.is_empty() {
        errors.push(format!(
            "{GREENBOOT_DIR}: no **/*.sh health-check scripts; greenboot would certify every boot"
        ));
    }
    let modes = if ctx.git_ok {
        git_modes(ctx, GREENBOOT_DIR)?
    } else {
        BTreeMap::new()
    };
    for path in &scripts {
        match modes.get(path) {
            Some(mode) if mode == "100755" => {}
            Some(mode) => errors.push(format!("{path}:1: git mode {mode} (expected 100755); greenboot skips non-executable checks -- run 'git update-index --chmod=+x {path}'")),
            // Untracked, or no git (the bake is a work tree, so this is the rare path).
            None => {
                if !executable(&ctx.root.join(path))? {
                    errors.push(format!("{path}:1: not executable (expected mode 0755); greenboot skips non-executable checks -- chmod +x {path}"));
                }
            }
        }
    }
    audit::finish(
        scripts.len() + GREENBOOT_UNITS.len(),
        errors,
        "greenboot unit enablement and health-check script modes",
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::laws::table::{run, Edit::*};
    use super::*;

    const DEMO: &str = "usr/libexec/mios/demo-firstboot.sh";
    const SETUP: &str = "automation/firstboot/setup.sh";
    const CORE: &str = "etc/greenboot/check/required.d/50-core.sh";

    #[test]
    fn every_boot_check_names_each_plant() {
        let firstboot = [
            Put("usr/libexec/mios/forge-firstboot.sh", "#!/bin/bash\nset -euo pipefail\ncurl -fsS https://x || true\nif podman pull img; then :; fi\ngit clone \\\n  https://x/repo dir \\\n  || exit 0\nlog \"curl https://x\"\n# wget https://x\n"),
            Put("usr/libexec/mios/forge-firstboot.sh.bak", "set -e\ncurl https://x\n"),
            Put(SETUP, "#!/bin/bash\ncurl https://x\nset -e\nset +e\nwget https://x\n"),
            Put("automation/firstboot/notes.txt", "set -e\ncurl https://x\n"),
            // A tool compiled into miosd, whether or not that is installed here.
            Link("usr/libexec/mios/tool-firstboot", "../../bin/miosd"),
        ];
        let at_2: &[&str] = &["usr/libexec/mios/demo-firstboot.sh:2: does not degrade open (Law 12): egress call runs under active set -e with no fallback -- curl -sfL http://x/y -o /tmp/y;"];
        let phase = "set -e\nWANTS=/usr/lib/systemd/system/multi-user.target.wants\nfor unit in greenboot-healthcheck.service greenboot-set-rollback-trigger.service; do\n  ln -sf \"../${unit}\" \"${WANTS}/${unit}\"\ndone\n";
        let greenboot = [
            Put(GREENBOOT_PHASE, phase),
            Put("etc/greenboot/greenboot.conf", "x=1\n"),
            Put(CORE, "#!/bin/sh\n"),
            Mode(CORE, 0o755),
        ];

        run(&[
            (&FirstbootDegradeOpenCheck, &firstboot, &[
                ("guarded calls, skipped files and a compiled tool", &[], Ok("degrade open (Law 12): 2 subject")),
                ("unguarded call", &[Put(DEMO, "set -euo pipefail\ncurl -sfL http://x/y -o /tmp/y\n")], Err(at_2)),
                ("set -e", &[Put(DEMO, "set -e\ncurl -sfL http://x/y -o /tmp/y\n")], Err(at_2)),
                ("set -o errexit", &[Put(DEMO, "set -o errexit\ncurl -sfL http://x/y -o /tmp/y\n")], Err(at_2)),
                ("guarded call", &[Put(DEMO, "set -euo pipefail\ncurl -sfL http://x/y -o /tmp/y || true\n")], Ok("3 subject")),
                ("guarded by && true", &[Put(DEMO, "set -e\nbootc switch ref && true\n")], Ok("3 subject")),
                ("no errexit", &[Put(DEMO, "curl -sfL http://x/y -o /tmp/y\n")], Ok("3 subject")),
                ("an unrelated guard before the call", &[Put(DEMO, "set -euo pipefail\nrm -f /tmp/s || true\ncurl -sfL http://x/y -o /tmp/y\n")], Err(&["demo-firstboot.sh:3: does not degrade open"])),
                ("guards on every line but the call's", &[Put("usr/libexec/mios/mios-ai-firstboot", "set -e\nif podman pull img; then :; fi\ngit clone \\\n  https://x \\\n  || exit 0\nrm -f /tmp/x || true\ndnf install -y pkg\n")], Err(&["usr/libexec/mios/mios-ai-firstboot:7: does not degrade open (Law 12): egress call runs under active set -e with no fallback -- dnf install -y pkg;"])),
                ("indented set +e is in a function", &[Put(DEMO, "set -e\nf() {\n  set +e\n}\nbootc switch ref\n")], Err(&["demo-firstboot.sh:5: "])),
                ("set +e at the top level", &[Put(DEMO, "set -euo pipefail\nset +e\ncurl -sfL http://x/y -o /tmp/y\n")], Ok("3 subject")),
                ("guard after a continuation in parentheses", &[Put(DEMO, "set -euo pipefail\n(curl -sf \\\n    http://x/y) || true\n")], Ok("3 subject")),
                ("a fetch named in an echo", &[Put(DEMO, "set -euo pipefail\necho \"run: curl -sfL http://x/y\"\n")], Ok("3 subject")),
                ("a case pattern does not upset the line join", &[Put(DEMO, "set -euo pipefail\ncase $x in\n  *.pyc) ;;\nesac\ncurl -sfL http://x/y -o /tmp/y\n")], Err(&["demo-firstboot.sh:5: "])),
                ("carriage-return line ends", &[Put(DEMO, "set -e\r\ncurl -sfL http://x/y -o /tmp/y\r\n")], Err(at_2)),
                ("dangling link to a script", &[Link(DEMO, "gone.sh")], Err(&["demo-firstboot.sh:0: unreadable firstboot script: No such file"])),
                ("no scripts", &[Gone("usr/libexec/mios"), Dir("usr/libexec/mios"), Gone(SETUP)], Err(&["no subjects examined"])),
                // A zero-byte script holds no call to judge.
                ("only zero-byte scripts", &[Put("usr/libexec/mios/forge-firstboot.sh", ""), Put(SETUP, "")], Err(&["no subjects examined"])),
                ("one zero-byte script", &[Put("usr/libexec/mios/forge-firstboot.sh", "")], Ok("1 subject")),
                ("no libexec root", &[Gone("usr/libexec/mios")], Err(&["usr/libexec/mios: firstboot scan root unreadable"])),
                ("no automation root", &[Gone("automation/firstboot")], Err(&["automation/firstboot: firstboot scan root unreadable"])),
            ]),
            (&GreenbootEnablementCheck, &greenboot, &[
                ("enabled and executable", &[], Ok("greenboot unit enablement and health-check script modes: 3 subject")),
                ("enabled by systemctl", &[Sub(GREENBOOT_PHASE, "ln -sf \"../${unit}\" \"${WANTS}/${unit}\"", "systemctl enable \"$unit\"")], Ok("3 subject")),
                ("no phase script", &[Gone(GREENBOOT_PHASE)], Err(&["automation/78-greenboot.sh: No such file"])),
                ("unit named only in a comment", &[Sub(GREENBOOT_PHASE, "greenboot-set-rollback-trigger.service", "\n# greenboot-set-rollback-trigger.service\n")], Err(&["78-greenboot.sh:1: greenboot-set-rollback-trigger.service is not enabled outside comments"])),
                ("unit replaced by another", &[Sub(GREENBOOT_PHASE, "greenboot-healthcheck.service", "disabled-healthcheck.service")], Err(&["greenboot-healthcheck.service is not enabled outside comments"])),
                ("nothing enables the units", &[Sub(GREENBOOT_PHASE, "ln -sf", "echo")], Err(&["78-greenboot.sh:1: no enablement command"])),
                ("no health checks", &[Gone(CORE)], Err(&["etc/greenboot: no **/*.sh health-check scripts"])),
                ("no health-check directory", &[Gone("etc/greenboot")], Err(&["required source directory etc/greenboot is missing"])),
                ("health check not executable", &[Mode(CORE, 0o644)], Err(&["50-core.sh:1: not executable (expected mode 0755)"])),
                // The git index decides over the mode in the worktree.
                ("not executable in the index", &[Git(&["init", "-q"]), Git(&["add", "-A"]), Git(&["update-index", "--chmod=-x", CORE])], Err(&["50-core.sh:1: git mode 100644 (expected 100755)"])),
                ("executable in the index only", &[Mode(CORE, 0o644), Git(&["init", "-q"]), Git(&["add", "-A"]), Git(&["update-index", "--chmod=+x", CORE])], Ok("3 subject")),
            ]),
        ]);
    }

    #[test]
    fn logical_lines_join_continuations_and_parentheses() {
        for (text, want) in [
            (
                "a \\\n  b\n(c\nd)\ne\n",
                &[(1, "a    b"), (3, "(c d)"), (5, "e"), (6, "")][..],
            ),
            ("a \\", &[(1, "a  ")]),
        ] {
            let got = logical_lines(text);
            let got: Vec<_> = got.iter().map(|(n, line)| (*n, line.as_str())).collect();
            assert_eq!(got, want, "{text:?}");
        }
    }
}
