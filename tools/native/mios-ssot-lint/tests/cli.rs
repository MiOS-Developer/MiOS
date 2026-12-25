// AI-hint: trycmd golden-master harness for mios-ssot-lint: each tests/cmd/*.toml pins stdout, stderr and exit code over its *.in fixture root.
// AI-doc: usr/share/doc/mios/manual/automation.md
// Pattern for every verb port: snapshot first, port, prove parity, then retire the script.
// Refresh a golden deliberately with TRYCMD=overwrite cargo test -p mios-ssot-lint.
#[test]
fn cli_snapshots() {
    trycmd::TestCases::new()
        .register_bin(
            "mios-ssot-lint",
            std::path::Path::new(env!("CARGO_BIN_EXE_mios-ssot-lint")),
        )
        .case("tests/cmd/*.toml");
}

#[test]
fn a_placeholder_needs_a_slot_and_a_resolver_line() {
    const SLOT: &str = "slots=(\n    (\"foo.bar\", \"MIOS_X\"),\n)\n";
    const LINE: &str = "MIOS_X=1\n";
    const EXEC: &str = "Exec=run --x ${MIOS_X:-d}";
    let both = "userenv.sh slot/export + resolver emission (env-baseline)";
    let root = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("wiring");
    for (name, slot, line, unit, soft, code, missing) in [
        ("wired on both ends", SLOT, LINE, EXEC, "", 0, ""),
        ("wired on no end", "# none\n", "# none\n", EXEC, "", 1, both),
        (
            "not emitted",
            SLOT,
            "# none\n",
            EXEC,
            "",
            1,
            "resolver emission (env-baseline)",
        ),
        (
            "only another value names it",
            SLOT,
            "MIOS_Y=MIOS_X=1\n",
            EXEC,
            "",
            1,
            "resolver emission (env-baseline)",
        ),
        (
            "no slot",
            "# none\n",
            LINE,
            EXEC,
            "",
            1,
            "userenv.sh slot/export",
        ),
        (
            "a comment is no slot",
            "# MIOS_X is great\n",
            LINE,
            EXEC,
            "",
            1,
            "userenv.sh slot/export",
        ),
        (
            "the name before = is no second placeholder",
            SLOT,
            LINE,
            "Environment=MIOS_X=${MIOS_X:-d}",
            "",
            0,
            "",
        ),
        (
            "soft mode reports and passes",
            "# none\n",
            "# none\n",
            EXEC,
            "1",
            0,
            both,
        ),
    ] {
        for (path, text) in [
            ("tools/lib/userenv.sh", slot),
            ("usr/share/mios/reference/env-baseline.txt", line),
            ("usr/share/containers/systemd/a.container", unit),
        ] {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let done = std::process::Command::new(env!("CARGO_BIN_EXE_mios-ssot-lint"))
            .env("MIOS_SSOT_LINT_ROOT", &root)
            .env("MIOS_SSOT_LINT_SOFT", soft)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stderr);
        assert_eq!(done.status.code(), Some(code), "{name}: {said}");
        let found = said.lines().find_map(|l| {
            l.split_once("dead key $MIOS_X -- ")?
                .1
                .split_once("MISSING from: ")
        });
        assert_eq!(found.map_or("", |f| f.1), missing, "{name}: {said}");
        assert!(
            String::from_utf8_lossy(&done.stdout).contains("checked 1 placeholder(s)"),
            "{name}"
        );
    }
}
