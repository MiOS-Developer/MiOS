// AI-hint: Integration tests for mios-gate's negative-coverage check: exit code and diagnostics of the program over fixture trees.
// AI-related: src/mios-rs/mios-gate/src/negative_coverage.rs, tests/drift-gate-negatives.sh

use std::fs;
use std::process::Command;

#[test]
fn the_exit_code_and_the_diagnostic_follow_the_tree() {
    const PLACE: &str = "[negative-coverage] ";
    let gate = |checks: &[&str]| format!("main() {{\n    {}\n}}\n", checks.join("\n    "));
    let negatives = |checks: &[&str]| {
        let tests = checks.iter().map(|c| format!("test_x() {{ {c}; }}\n"));
        format!("#!/usr/bin/env bash\n{}", tests.collect::<String>())
    };
    let exempt = |checks: &[&str]| {
        let names = checks.iter().map(|c| format!("  \"{c}\",\n"));
        format!(
            "[testing.negative_coverage_exempt]\nexempt = [\n{}]\n",
            names.collect::<String>()
        )
    };
    // The gate script, then the harness and the settings where the tree has them.
    let both = &["check_alpha", "check_beta"];
    let rows = [
        (
            "every dispatch covered",
            gate(both),
            Some((negatives(both), exempt(&[]))),
            0,
            "2 dispatched check(s) all covered by negatives or exempt (0 exempt)",
        ),
        (
            "an uncovered dispatch",
            gate(&["check_alpha", "check_orphan"]),
            Some((negatives(&["check_alpha"]), exempt(&[]))),
            1,
            "dispatched drift checks lacking negative test coverage and not exempt: ['check_orphan']",
        ),
        (
            "an uncovered dispatch that is exempt",
            gate(&["check_alpha", "check_special"]),
            Some((negatives(&["check_alpha"]), exempt(&["check_special"]))),
            0,
            "2 dispatched check(s) all covered by negatives or exempt (1 exempt)",
        ),
        (
            "harness and settings missing",
            gate(&[]),
            None,
            1,
            "a required SSOT file is missing (98-drift-checks.sh, drift-gate-negatives.sh or mios.toml), so nothing was compared",
        ),
    ];
    let mut failed = Vec::new();
    for (name, script, rest, code, says) in rows {
        let tmp = tempfile::tempdir().unwrap();
        let mut files = vec![("automation/98-drift-checks.sh", script)];
        if let Some((harness, settings)) = rest {
            files.push(("tests/drift-gate-negatives.sh", harness));
            files.push(("usr/share/mios/mios.toml", settings));
        }
        for (file, text) in files {
            let path = tmp.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
            .args(["negative-coverage", "--root"])
            .arg(tmp.path())
            .output()
            .unwrap();
        let text = [out.stdout, out.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        if out.status.code() != Some(code) || text.trim() != format!("{PLACE}{says}") {
            failed.push(format!(
                "{name}: got {:?} {text:?}, want {code} {says:?}",
                out.status.code()
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
