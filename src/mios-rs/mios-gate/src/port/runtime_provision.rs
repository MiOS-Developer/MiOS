// AI-hint: Gates that the daemon governor has no hole (ungated loop, dead knob, drifted budget fallback) and that every first-boot provisioner is whole (fetcher, unit, preset, tmpfiles).
// AI-related: usr/libexec/mios/mios-daemon, usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, usr/share/mios/mios.toml, usr/lib/systemd/system-preset/90-mios.preset
use super::support::{self, Check, Ctx, Walk};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("daemon-governor", |ctx: &Ctx| {
        governor(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("firstboot-provisioners", |ctx: &Ctx| {
        provisioners(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const DAEMON: &str = "usr/libexec/mios/mios-daemon";
const CHAT: &str = "usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py";
/// Serves interactive requests instead of starting autonomous work; gating it would throttle a person.
const EXEMPT_LOOPS: [&str; 1] = ["daemon_agent_server_loop"];
/// Knobs agent-pipe consumes, which owns the budget plane.
const ELSEWHERE: [&str; 4] = [
    "conversation_token_ceil",
    "autonomous_token_ceil",
    "autonomous_max_inflight",
    "window_s",
];

const UNIT_DIR: &str = "usr/lib/systemd/system";
const PRESET: &str = "usr/lib/systemd/system-preset/90-mios.preset";
const TMPFILES_DIR: &str = "usr/lib/tmpfiles.d";
/// Unit, the fetcher it runs, and the /var directories that fetcher writes into.
const PROVISIONERS: [(&str, &str, &[&str]); 1] = [(
    "mios-models-firstboot.service",
    "usr/libexec/mios/mios-models-firstboot",
    &["/var/lib/mios/llamacpp/models"],
)];

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Python's text mode: every line ending reads as `\n`.
fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn lossy(path: &Path) -> Result<String, String> {
    support::text_lossy(path)
        .map(|t| newlines(&t))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn table<'a>(ssot: &'a Value, name: &str) -> Result<Vec<(&'a String, &'a Value)>, String> {
    match ssot.get(name) {
        None => Ok(Vec::new()),
        Some(Value::Table(t)) => Ok(t.iter().collect()),
        Some(_) => Err(format!("[{name}] is not a table")),
    }
}

/// Code that may consume a knob. A name in a test file or a comment line is not a consumer.
fn consumer_sources(root: &Path) -> Vec<String> {
    ["usr/libexec/mios", "usr/lib/mios"]
        .iter()
        .flat_map(|base| support::walk(&root.join(base), Walk::default()))
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            !name.starts_with("test_") && (name.ends_with(".py") || name.starts_with("mios-"))
        })
        .filter_map(|path| lossy(&path).ok())
        .map(|text| {
            let code = text.lines().filter(|l| !l.trim_start().starts_with('#'));
            code.collect::<Vec<_>>().join("\n")
        })
        .collect()
}

fn drifted_fallbacks(root: &Path, budget: &[(&String, &Value)]) -> Result<Vec<String>, String> {
    let path = root.join(CHAT);
    if !support::present(root, &path)? {
        return Ok(Vec::new());
    }
    let text = support::text(&path)?;
    // What Python's int() accepts: single underscores between digits.
    let digits = regex(r"^[+-]?[0-9]+(_[0-9]+)*$")?;
    let mut drifted = Vec::new();
    for (key, want) in budget {
        let Some(found) = regex(&format!(r#""{key}",\s*([0-9_]+)"#))?.captures(&text) else {
            continue;
        };
        let number = match want {
            Value::Integer(i) => Some(*i),
            Value::Float(f) => f.is_finite().then_some(*f as i64),
            Value::Boolean(b) => Some(i64::from(*b)),
            Value::String(s) if digits.is_match(s.trim()) => s.trim().replace('_', "").parse().ok(),
            _ => None,
        };
        let number = number.ok_or_else(|| format!("[budget].{key} is not a number"))?;
        if found[1].replace('_', "").parse() != Ok(number) {
            let want = want
                .as_str()
                .map_or_else(|| support::repr(want), str::to_owned);
            drifted.push(format!("{key}: fallback {} != SSOT {want}", &found[1]));
        }
    }
    Ok(drifted)
}

fn governor(root: &Path) -> Result<Check, String> {
    let src = newlines(&support::text(&root.join(DAEMON))?);
    let ssot = support::ssot(root)?;
    let mut daemon = table(&ssot, "daemon")?;
    daemon.retain(|(_, v)| !v.is_table());
    let budget = table(&ssot, "budget")?;

    let loops: Vec<(usize, &str)> = regex(r"(?m)^def (\w+_loop)\(")?
        .captures_iter(&src)
        .filter_map(|c| c.get(1))
        .map(|m| (m.start(), m.as_str()))
        .collect();
    let mut bad = Vec::new();
    for (i, (start, name)) in loops.iter().enumerate() {
        let end = loops.get(i + 1).map_or(src.len(), |next| next.0);
        if !EXEMPT_LOOPS.contains(name) && !src[*start..end].contains("_pressure_should_skip") {
            bad.push(format!(
                "autonomous loop without the host-pressure gate: {name}"
            ));
        }
    }
    let sources = consumer_sources(root);
    for (key, _) in &daemon {
        let quoted = [format!("\"{key}\""), format!("'{key}'")];
        let consumed = sources.iter().any(|s| quoted.iter().any(|q| s.contains(q)));
        if !ELSEWHERE.contains(&key.as_str()) && !consumed {
            bad.push(format!(
                "SSOT knob declared but never consumed: [daemon].{key}"
            ));
        }
    }
    bad.extend(
        drifted_fallbacks(root, &budget)?
            .iter()
            .map(|d| format!("agent-pipe budget fallback drifted from the SSOT -- {d}")),
    );
    Ok(Check::of(
        bad,
        format!(
            "daemon governor complete ({} autonomous loops gated, {} [daemon] + {} [budget] knobs consumed)",
            loops.len() as i64 - EXEMPT_LOOPS.len() as i64,
            daemon.len(),
            budget.iter().filter(|(_, v)| !v.is_table()).count()
        ),
    ))
}

/// Every path declared by a directory or file line of tmpfiles.d.
fn tmpfiles_paths(root: &Path) -> Result<BTreeSet<String>, String> {
    let dir = root.join(TMPFILES_DIR);
    let mut declared = BTreeSet::new();
    if !dir.is_dir() {
        return Ok(declared);
    }
    let unreadable = |e: std::io::Error| format!("{}: {e}", dir.display());
    for entry in std::fs::read_dir(&dir).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if !entry.file_name().to_string_lossy().ends_with(".conf") {
            continue;
        }
        for line in lossy(&entry.path())?.lines() {
            let mut fields = line.split_whitespace();
            if let (Some("d" | "D" | "v" | "f" | "F"), Some(path)) = (fields.next(), fields.next())
            {
                declared.insert(path.to_owned());
            }
        }
    }
    Ok(declared)
}

/// The first `key=` of a unit file; empty when absent.
fn unit_field(text: &str, key: &str) -> Result<String, String> {
    let found = regex(&format!(r"(?m)^{key}\s*=\s*(.*)$"))?.captures(text);
    Ok(found.map_or_else(String::new, |c| c[1].trim().to_owned()))
}

fn provisioners(root: &Path) -> Result<Check, String> {
    let declared = tmpfiles_paths(root)?;
    let mut bad = Vec::new();
    for (unit_name, fetcher_rel, var_dirs) in PROVISIONERS {
        let unit_path = root.join(UNIT_DIR).join(unit_name);
        let fetcher_path = root.join(fetcher_rel);
        if !fetcher_path.is_file() {
            bad.push(format!("{unit_name}: fetcher {fetcher_rel} does not exist"));
            continue;
        }
        if !unit_path.is_file() {
            bad.push(format!("{unit_name}: unit file missing from {UNIT_DIR}/"));
            continue;
        }
        let unit = lossy(&unit_path)?;

        let exec = unit_field(&unit, "ExecStart")?;
        let program = fetcher_rel.rsplit('/').next().unwrap_or(fetcher_rel);
        if !exec.contains(program) {
            bad.push(format!(
                "{unit_name}: ExecStart does not run {fetcher_rel} (got {})",
                support::repr_str(&exec)
            ));
        }

        let condition = unit_field(&unit, "ConditionPathExists")?;
        let fetcher = lossy(&fetcher_path)?;
        match condition.strip_prefix('!').map(str::trim) {
            None => bad.push(format!(
                "{unit_name}: no ConditionPathExists=!<sentinel> gate (got {}) -- the oneshot would re-run every boot",
                support::repr_str(&condition)
            )),
            Some(sentinel) if !fetcher.contains(sentinel) => bad.push(format!(
                "{unit_name}: gates on {sentinel} but the fetcher never names that path -- the sentinel is never written, so the unit runs forever"
            )),
            Some(_) => {}
        }

        let preset = root.join(PRESET);
        let enabled = format!(r"(?m)^enable\s+{}\s*$", regex::escape(unit_name));
        if !preset.is_file() {
            bad.push(format!("{PRESET} is missing"));
        } else if !regex(&enabled)?.is_match(&lossy(&preset)?) {
            bad.push(format!(
                "{unit_name}: not enabled in {PRESET} -- installed but never started"
            ));
        }

        for dir in var_dirs.iter().filter(|d| !declared.contains(**d)) {
            bad.push(format!(
                "{unit_name}: writes {dir}, which no tmpfiles.d file declares (Architectural Law 2: no mkdir in /var)"
            ));
        }
    }
    Ok(Check::of(
        bad,
        format!(
            "first-boot provisioner triples are whole (checked={} fetcher+unit+preset+tmpfiles)",
            PROVISIONERS.len()
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        tmp
    }

    const GATED: &str = "A = num(\"knob_a\")\ndef worker_loop():\n    _pressure_should_skip()\n\ndef daemon_agent_server_loop():\n    pass\n";
    const KNOBS: &str =
        "[daemon]\nknob_a = 1\n[daemon.sub]\nx = 1\n[budget]\nautonomous_max_inflight = 1000\n";

    #[test]
    fn a_complete_governor_is_clean() {
        let tmp = tree(&[
            (DAEMON, GATED),
            (support::SSOT, KNOBS),
            (CHAT, "f(\"autonomous_max_inflight\", 1_000)\n"),
        ]);
        let check = governor(tmp.path()).unwrap();
        assert!(check.findings.is_empty(), "{:?}", check.findings);
        assert_eq!(check.summary, "daemon governor complete (1 autonomous loops gated, 1 [daemon] + 1 [budget] knobs consumed)");
    }

    #[test]
    fn each_governor_hole_is_found() {
        let tmp = tree(&[
            (
                DAEMON,
                "# \"knob_a\" in prose\ndef rogue_loop():\n    pass\ndef worker_loop():\n    _pressure_should_skip()\n",
            ),
            ("usr/libexec/mios/test_mios_thing.py", "X = \"knob_a\"\n"),
            (support::SSOT, KNOBS),
            (CHAT, "f(\"autonomous_max_inflight\", 9)\n"),
        ]);
        assert_eq!(
            governor(tmp.path()).unwrap().findings,
            [
                "autonomous loop without the host-pressure gate: rogue_loop",
                "SSOT knob declared but never consumed: [daemon].knob_a",
                "agent-pipe budget fallback drifted from the SSOT -- autonomous_max_inflight: fallback 9 != SSOT 1000",
            ]
        );
        std::fs::remove_file(tmp.path().join(DAEMON)).unwrap();
        assert!(governor(tmp.path()).is_err());
    }

    #[test]
    fn a_budget_value_that_is_no_integer_is_never_clean() {
        let run = |value: &str, fallback: &str| {
            let ssot = format!("[daemon]\nwindow_s = 1\n[budget]\nwindow_s = {value}\n");
            let chat = format!("f(\"window_s\", {fallback})\n");
            governor(tree(&[(DAEMON, GATED), (support::SSOT, &ssot), (CHAT, &chat)]).path())
        };
        for value in ["nan", "inf", "\"1__0\"", "\"x\"", "[1]"] {
            assert!(run(value, "0").is_err(), "{value}");
        }
        for value in ["1000", "1000.7", "\" 1_000 \""] {
            assert!(run(value, "1_000").unwrap().findings.is_empty(), "{value}");
            assert_eq!(run(value, "7").unwrap().findings.len(), 1, "{value}");
        }
    }

    const FETCHER: &str = PROVISIONERS[0].1;
    const UNIT: &str = "usr/lib/systemd/system/mios-models-firstboot.service";

    #[test]
    fn a_whole_provisioner_is_clean() {
        let tmp = tree(&[
            (FETCHER, "DONE = \"/var/lib/mios/.done\"\n"),
            (
                UNIT,
                "[Unit]\nConditionPathExists=!/var/lib/mios/.done\n[Service]\nExecStart=/usr/libexec/mios/mios-models-firstboot\n",
            ),
            (PRESET, "enable mios-models-firstboot.service\n"),
            (
                "usr/lib/tmpfiles.d/m.conf",
                "d /var/lib/mios/llamacpp/models 0750 827 827 -\n",
            ),
        ]);
        let check = provisioners(tmp.path()).unwrap();
        assert!(check.findings.is_empty(), "{:?}", check.findings);
    }

    #[test]
    fn each_provisioner_gap_is_found() {
        let tmp = tree(&[
            (FETCHER, "pass\n"),
            (
                UNIT,
                "[Unit]\nConditionPathExists=!/var/lib/mios/.done\n[Service]\nExecStart=/usr/bin/true\n",
            ),
            (PRESET, "enable mios-models-firstboot.service.bak\n"),
            (
                "usr/lib/tmpfiles.d/m.conf",
                "# d /var/lib/mios/llamacpp/models\n",
            ),
        ]);
        let found = || provisioners(tmp.path()).unwrap().findings;
        assert_eq!(
            found(),
            [
                "mios-models-firstboot.service: ExecStart does not run usr/libexec/mios/mios-models-firstboot (got '/usr/bin/true')",
                "mios-models-firstboot.service: gates on /var/lib/mios/.done but the fetcher never names that path -- the sentinel is never written, so the unit runs forever",
                "mios-models-firstboot.service: not enabled in usr/lib/systemd/system-preset/90-mios.preset -- installed but never started",
                "mios-models-firstboot.service: writes /var/lib/mios/llamacpp/models, which no tmpfiles.d file declares (Architectural Law 2: no mkdir in /var)",
            ]
        );
        std::fs::write(tmp.path().join(UNIT), "").unwrap();
        assert_eq!(
            found()[1],
            "mios-models-firstboot.service: no ConditionPathExists=!<sentinel> gate (got '') -- the oneshot would re-run every boot"
        );
        std::fs::remove_file(tmp.path().join(PRESET)).unwrap();
        assert_eq!(
            found()[2],
            "usr/lib/systemd/system-preset/90-mios.preset is missing"
        );
        std::fs::remove_file(tmp.path().join(UNIT)).unwrap();
        assert_eq!(
            found(),
            ["mios-models-firstboot.service: unit file missing from usr/lib/systemd/system/"]
        );
        std::fs::remove_file(tmp.path().join(FETCHER)).unwrap();
        assert_eq!(
            found(),
            ["mios-models-firstboot.service: fetcher usr/libexec/mios/mios-models-firstboot does not exist"]
        );
    }
}
