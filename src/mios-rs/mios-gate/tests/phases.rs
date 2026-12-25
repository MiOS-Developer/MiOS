// AI-hint: Table tests for mios-gate's phase-registry and phase-ratchet checks over fixture automation trees.
// AI-related: src/mios-rs/mios-gate/src/phases.rs, usr/share/mios/mios.toml, automation/build.sh

use std::fs;
use std::path::Path;
use std::process::Command;

const SSOT: &str = "usr/share/mios/mios.toml";

fn put(dir: &Path, rel: &str, body: impl AsRef<[u8]>) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// Replaces text that must be there, so a plant that lands nowhere fails.
fn edit(dir: &Path, rel: &str, from: &str, to: &str) {
    let text = fs::read_to_string(dir.join(rel)).unwrap();
    assert!(text.contains(from), "{rel} does not hold {from}");
    put(dir, rel, text.replacen(from, to, 1));
}

/// Runs the check and returns its exit code, findings and summary; the tree's path reads ROOT.
fn gate(dir: &Path, check: &str) -> (i32, Vec<String>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
        .args([check, "--format", "json", "--root"])
        .arg(dir)
        .env_remove("MIOS_TOML")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).replace(&*dir.to_string_lossy(), "ROOT");
    let report: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let code = out.status.code().unwrap_or(-1);
    let status = ["clean", "violations", "could_not_run"].get(code as usize);
    let listed = report["findings"].as_array().into_iter().flatten();
    let mut findings: Vec<String> = listed
        .map(|f| f.as_str().unwrap_or("not a string").to_string())
        .collect();
    if report["check"] != check || report["status"].as_str() != status.copied() {
        findings.push(format!("no {check} report for exit {code}: {text:?}"));
    }
    let summary = report["summary"].as_str().unwrap_or_default();
    (code, findings, summary.to_string())
}

/// Exit 1 wants exactly these findings; exit 0 and 2 want no finding and a summary holding each text.
fn judge(
    bad: &mut Vec<String>,
    name: &str,
    got: (i32, Vec<String>, String),
    code: i32,
    want: &[&str],
) {
    let as_wanted = got.0 == code
        && if code == 1 {
            got.1 == want
        } else {
            got.1.is_empty() && want.iter().all(|w| got.2.contains(w))
        };
    if !as_wanted {
        bad.push(format!("{name}: want exit {code} {want:?}, got {got:#?}"));
    }
}

/// Two registered phases with their headers, a script that is no phase, and exact ceilings.
fn tree(dir: &Path) {
    put(
        dir,
        "automation/01-a.sh",
        "#!/usr/bin/env bash\n# MIOS_APPLY_CLASS=universal\ntrue\n",
    );
    put(
        dir,
        "automation/02-b.sh",
        "#!/usr/bin/env bash\n#MIOS_APPLY_CLASS=bake-only\ntrue\n",
    );
    put(dir, "automation/lint-x.sh", "true\n");
    put(
        dir,
        SSOT,
        "[legibility]\nmax_automation_phases = 2\n[build.phases]\nunregistered = []\nmax_unregistered = 0\nlist = [\n  \
         { ordinal = \"01\", name = \"a\", script = \"01-a.sh\", fatal = true, apply_class = \"universal\" },\n  \
         { ordinal = \"02\", name = \"b\", script = \"02-b.sh\", fatal = true, apply_class = \"bake-only\" },\n]\n",
    );
}

/// Registers one more phase, as the last row of the list.
fn register(dir: &Path, row: &str) {
    edit(dir, SSOT, "},\n]\n", &format!("}},\n  {{ {row} }},\n]\n"));
}

fn native(dir: &Path, handler: &str) {
    register(
        dir,
        &format!("ordinal = \"42\", name = \"n\", script = \"42-chrony-render.sh\", native = {handler:?}, apply_class = \"universal\""),
    );
}

fn rogue(dir: &Path) {
    put(dir, "automation/55-rogue.sh", "#!/bin/bash\nexit 0\n");
}

const ROGUE: &str = "55-rogue.sh: on disk but NOT in [build.phases].list, so build.sh never runs it -- register the phase, or name it in [build.phases].unregistered with a reason";
const OVER_0: &str = "1 unregistered phase script(s) exceeds the register ceiling 0 -- register the phase instead of raising max_unregistered";
const STALE: &str = "01-a.sh: named in [build.phases].unregistered but it is registered (or gone) -- drop it from the register";
const ABSENT: &str =
    "42-chrony-render.sh: registered in [build.phases].list but absent from automation/";

type Row = (&'static str, fn(&Path), i32, &'static [&'static str]);

fn run(check: &str, rows: &[Row]) {
    let mut bad = Vec::new();
    for (name, plant, code, want) in rows {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path());
        plant(dir.path());
        judge(&mut bad, name, gate(dir.path(), check), *code, want);
    }
    let shipped = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
    let before = fs::read(shipped.join(SSOT)).unwrap();
    judge(
        &mut bad,
        "shipped tree",
        gate(shipped, check),
        0,
        &["phase script(s) on disk"],
    );
    if fs::read(shipped.join(SSOT)).unwrap() != before {
        bad.push("shipped tree: the check changed the SSOT".to_string());
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[test]
fn every_phase_script_is_registered_and_agrees_with_its_row() {
    run("phase-registry", &[
        ("registered in full", |_| {}, 0, &["2 phase script(s) on disk, 2 registered, 0 on the shrink-only register (ceiling 0)"]),
        ("a script nobody registered", rogue, 1, &[ROGUE, OVER_0]),
        (
            "named on the register at its ceiling",
            |d| {
                rogue(d);
                edit(d, SSOT, "unregistered = []\nmax_unregistered = 0", "unregistered = [\"55-rogue.sh\"]\nmax_unregistered = 1");
            },
            0,
            &["3 phase script(s) on disk, 2 registered, 1 on the shrink-only register (ceiling 1)"],
        ),
        (
            "a raised ceiling does not absorb it",
            |d| {
                rogue(d);
                edit(d, SSOT, "max_unregistered = 0", "max_unregistered = 999");
            },
            1,
            &[ROGUE, "[build.phases].max_unregistered is 999 but only 1 script(s) are unregistered -- lower the ceiling to 1"],
        ),
        (
            "a ceiling above the measurement",
            |d| edit(d, SSOT, "max_unregistered = 0", "max_unregistered = 3"),
            1,
            &["[build.phases].max_unregistered is 3 but only 0 script(s) are unregistered -- lower the ceiling to 0"],
        ),
        (
            "an exception for a registered script",
            |d| edit(d, SSOT, "unregistered = []\nmax_unregistered = 0", "unregistered = [\"01-a.sh\"]\nmax_unregistered = 1"),
            1,
            &[STALE, "[build.phases].max_unregistered is 1 but only 0 script(s) are unregistered -- lower the ceiling to 0"],
        ),
        (
            "a registered script that is gone",
            |d| fs::remove_file(d.join("automation/02-b.sh")).unwrap(),
            1,
            &["02-b.sh: registered in [build.phases].list but absent from automation/"],
        ),
        (
            "an ordinal that is not the script's",
            |d| edit(d, SSOT, "ordinal = \"01\"", "ordinal = \"99\""),
            1,
            &["01-a.sh: ordinal \"99\" does not match the script's own numeric prefix"],
        ),
        (
            "a row that names no script",
            |d| register(d, "ordinal = \"03\", name = \"c\""),
            1,
            &["a [build.phases].list entry has no `script` key"],
        ),
        (
            "a script registered twice",
            |d| register(d, "ordinal = \"01\", name = \"c\", script = \"01-a.sh\", apply_class = \"universal\""),
            1,
            &["01-a.sh: duplicate phase identity"],
        ),
        (
            "a name that is no phase",
            |d| register(d, "name = \"x\", script = \"lint-x.sh\", apply_class = \"universal\""),
            1,
            &["lint-x.sh: invalid phase identity", "lint-x.sh: registered in [build.phases].list but absent from automation/"],
        ),
        (
            "a phase with a space in its name",
            |d| {
                register(d, "ordinal = \"03\", name = \"c\", script = \"03-c d.sh\", apply_class = \"universal\"");
                put(d, "automation/03-c d.sh", "# MIOS_APPLY_CLASS=universal\n");
            },
            1,
            &["03-c d.sh: invalid phase identity"],
        ),
        (
            "an empty script",
            |d| put(d, "automation/01-a.sh", ""),
            1,
            &["01-a.sh: missing `# MIOS_APPLY_CLASS` header in automation/01-a.sh"],
        ),
        (
            "a row without a class",
            |d| edit(d, SSOT, ", apply_class = \"universal\"", ""),
            1,
            &["01-a.sh: [build.phases].list entry is missing `apply_class`"],
        ),
        (
            "a header of another class",
            |d| edit(d, "automation/01-a.sh", "=universal", "=bake-only"),
            1,
            &["01-a.sh: header MIOS_APPLY_CLASS=bake-only disagrees with SSOT apply_class=universal"],
        ),
        (
            "no header",
            |d| put(d, "automation/01-a.sh", "true\n"),
            1,
            &["01-a.sh: missing `# MIOS_APPLY_CLASS` header in automation/01-a.sh"],
        ),
        (
            "a header far below the top",
            |d| put(d, "automation/01-a.sh", format!("{}# MIOS_APPLY_CLASS=universal\n", "true\n".repeat(20))),
            1,
            &["01-a.sh: missing `# MIOS_APPLY_CLASS` header in automation/01-a.sh"],
        ),
        (
            "a script that cannot be read",
            |d| put(d, "automation/01-a.sh", b"\xff\n"),
            1,
            &["01-a.sh: could not read script to check apply_class: stream did not contain valid UTF-8"],
        ),
        ("a native phase needs no script", |d| native(d, "chrony"), 0, &["2 phase script(s) on disk, 3 registered"]),
        (
            "a native phase with a script",
            |d| {
                native(d, "chrony");
                put(d, "automation/42-chrony-render.sh", "exit 0\n");
            },
            1,
            &["42-chrony-render.sh: native phase has a competing shell implementation"],
        ),
        ("an unknown native handler", |d| native(d, "unknown"), 1, &["42-chrony-render.sh: invalid native phase handler: unknown variant `unknown`, expected one of `chrony`, `nut`, `enable-wants`", ABSENT]),
        ("a native handler in capitals", |d| native(d, "Chrony"), 1, &["42-chrony-render.sh: invalid native phase handler: unknown variant `Chrony`, expected one of `chrony`, `nut`, `enable-wants`", ABSENT]),
        ("an empty native handler", |d| native(d, ""), 1, &["42-chrony-render.sh: invalid native phase handler: unknown variant ``, expected one of `chrony`, `nut`, `enable-wants`", ABSENT]),
        ("an empty list", |d| put(d, SSOT, "[build.phases]\nmax_unregistered = 0\nlist = []\n"), 2, &["mios.toml [build.phases].list is absent or empty"]),
        ("no list", |d| put(d, SSOT, "[build.phases]\nmax_unregistered = 0\n"), 2, &["mios.toml [build.phases].list is absent or empty"]),
        ("no ceiling", |d| edit(d, SSOT, "max_unregistered = 0\n", ""), 2, &["mios.toml [build.phases].max_unregistered is absent"]),
        ("no table", |d| put(d, SSOT, "[other]\nk = 1\n"), 2, &["mios.toml [build.phases].list is absent or empty"]),
        ("an SSOT that does not parse", |d| put(d, SSOT, "[[["), 2, &["usr/share/mios/mios.toml did not parse"]),
        (
            "no phase script",
            |d| {
                fs::remove_file(d.join("automation/01-a.sh")).unwrap();
                fs::remove_file(d.join("automation/02-b.sh")).unwrap();
            },
            2,
            &["automation/ holds no NN-*.sh phase scripts, so nothing was compared"],
        ),
        ("no automation directory", |d| fs::remove_dir_all(d.join("automation")).unwrap(), 2, &["ROOT/automation is missing"]),
        ("no SSOT", |d| fs::remove_file(d.join(SSOT)).unwrap(), 2, &["ROOT/usr/share/mios/mios.toml is missing"]),
    ]);
}

#[test]
fn the_phase_count_equals_its_ceiling() {
    const NO_CEILING: &[&str] =
        &["mios.toml [legibility].max_automation_phases is absent, unreadable or not a count"];
    const NO_SCRIPT: &[&str] =
        &["automation/ holds no NN-*.sh phase script, so nothing was counted"];
    run("phase-ratchet", &[
        ("at the ceiling, other scripts not counted", |_| {}, 0, &["2 phase script(s) on disk (ceiling 2)"]),
        (
            "above the ceiling",
            |d| edit(d, SSOT, "max_automation_phases = 2", "max_automation_phases = 1"),
            1,
            &["2 phase script(s) exceed [legibility].max_automation_phases = 1 -- fold a phase instead of raising the ceiling"],
        ),
        (
            "below the ceiling",
            |d| edit(d, SSOT, "max_automation_phases = 2", "max_automation_phases = 4"),
            1,
            &["[legibility].max_automation_phases is 4 but only 2 phase script(s) exist -- lower the ceiling to 2"],
        ),
        ("no ceiling", |d| edit(d, SSOT, "max_automation_phases = 2", "k = 1"), 2, NO_CEILING),
        ("a ceiling that is no count", |d| edit(d, SSOT, "max_automation_phases = 2", "max_automation_phases = true"), 2, NO_CEILING),
        (
            "the ceiling under its former name",
            |d| edit(d, SSOT, "max_automation_phases = 2", concat!("k = 1\n[build.ratchet]\nmax_phase_", "scripts = 2")),
            2,
            NO_CEILING,
        ),
        ("no SSOT", |d| fs::remove_file(d.join(SSOT)).unwrap(), 2, NO_CEILING),
        (
            "no script, and a ceiling of none",
            |d| {
                fs::remove_file(d.join("automation/01-a.sh")).unwrap();
                fs::remove_file(d.join("automation/02-b.sh")).unwrap();
                edit(d, SSOT, "max_automation_phases = 2", "max_automation_phases = 0");
            },
            2,
            NO_SCRIPT,
        ),
        ("no automation directory", |d| fs::remove_dir_all(d.join("automation")).unwrap(), 2, NO_SCRIPT),
    ]);
}
