// AI-hint: How mios-hardcode-lint treats its arguments: several roots, a single file, a root without files, roots that do not exist, and the soft mode.
// AI-related: tools/native/mios-hardcode-lint/src/main.rs, tools/native/mios-hardcode-lint/tests/cli/README.md
use std::{fs, process::Command};

#[test]
fn roots_are_added_up_and_findings_fail_unless_soft() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["one", "two"] {
        fs::create_dir(dir.path().join(name)).unwrap();
        fs::write(dir.path().join(name).join("a.py"), "x = 1\n").unwrap();
    }
    fs::create_dir(dir.path().join("none")).unwrap();
    let large = "x = 1\n".repeat(50_000);
    fs::write(dir.path().join("two/a large-file 01.py"), large).unwrap();
    for (roots, code, wanted) in [
        (&["one", "two"][..], 0, "PASS: 3 file(s) scanned"),
        (&["two/"], 0, "PASS: 2 file(s) scanned"),
        (&["none"], 1, "FAIL: scanned 0 files under none"),
        (&["one/a.py"], 0, "PASS: 1 file(s) scanned"),
        (
            &["no1", "one", "no2"],
            1,
            "FAIL: root(s) do not exist: no1, no2\n",
        ),
    ] {
        let run = Command::new(env!("CARGO_BIN_EXE_mios-hardcode-lint"))
            .args(roots)
            .current_dir(dir.path())
            .env_remove("MIOS_HARDCODE_LINT_SOFT")
            .output()
            .unwrap();
        let (said, silent) = if code == 0 {
            (run.stdout, run.stderr)
        } else {
            (run.stderr, run.stdout)
        };
        let said = String::from_utf8(said).unwrap();
        assert_eq!(run.status.code(), Some(code), "{roots:?}: {said}");
        assert!(
            said.contains(wanted) && silent.is_empty(),
            "{roots:?}: {said}"
        );
    }

    fs::write(dir.path().join("one/a.py"), "# on 2026-10-06\n").unwrap();
    for (soft, code) in [("0", 1), ("1", 0)] {
        let run = Command::new(env!("CARGO_BIN_EXE_mios-hardcode-lint"))
            .arg(dir.path())
            .env("MIOS_HARDCODE_LINT_SOFT", soft)
            .output()
            .unwrap();
        let said = String::from_utf8(run.stderr).unwrap();
        assert_eq!(run.status.code(), Some(code), "soft={soft}: {said}");
        assert!(said.contains("FAIL: 1 NO-HARDCODE violation(s)"), "{said}");
        assert_eq!(said.contains("advisory, exit 0"), soft == "1", "{said}");
    }
}
