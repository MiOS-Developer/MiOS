// AI-hint: Integration test for mios-gate's negative-coverage check: exit code and diagnostics of the program over fixture trees.
// AI-related: src/mios-rs/mios-gate/src/negative_coverage.rs, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs

use std::fs;
use std::process::Command;

#[test]
fn the_exit_code_and_the_diagnostic_follow_the_tree() {
    const FAULTS: &str = "src/mios-rs/mios-tests/src/repo_checks/faults";
    let rows = [
        (
            "check_alpha",
            0,
            "1 check(s) turned red by a planted fault or exempt (0 exempt)".to_owned(),
        ),
        (
            "check_orphan",
            1,
            format!(
                "check_orphan: no planted fault in {FAULTS} turns it red, and it is not exempt"
            ),
        ),
    ];
    for (started, code, says) in rows {
        let tmp = tempfile::tempdir().unwrap();
        for (file, text) in [
            (
                "automation/98-drift-checks.sh",
                format!("main() {{\n    {started}\n}}\n"),
            ),
            (&format!("{FAULTS}/mod.rs"), "\n    one::FAULTS,\n".into()),
            (
                &format!("{FAULTS}/one.rs"),
                "pub const FAULTS: &[Fault] = &[Fault { check: \"check_alpha\", rows: &[(\"a\", &[], &[\"b\"])] }];\n".into(),
            ),
            (
                "usr/share/mios/mios.toml",
                "[testing.negative_coverage_exempt]\nmax_exempt = 0\nexempt = []\n".into(),
            ),
        ] {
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
        assert_eq!(
            (out.status.code(), text.trim()),
            (Some(code), &*format!("[negative-coverage] {says}")),
            "{started}"
        );
    }
}
