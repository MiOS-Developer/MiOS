// AI-hint: Command-line tests of mios-ssot-lint: a trycmd golden per tests/cmd/*.toml, and tables for value-dup, census and placeholders.
// AI-doc: usr/share/doc/mios/manual/automation.md
// Pattern for every verb port: snapshot first, port, prove parity, then retire the script.
// Refresh a golden deliberately with TRYCMD=overwrite cargo test -p mios-ssot-lint.
use std::{fs, path::Path, process::Command};

#[test]
fn cli_snapshots() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let cases = trycmd::TestCases::new();
    cases.register_bin(
        "mios-ssot-lint",
        std::path::Path::new(env!("CARGO_BIN_EXE_mios-ssot-lint")),
    );
    for (name, code) in [("pass", 0), ("orphan", 1), ("empty", 0), ("nofiles", 2)] {
        let case = format!("tests/cmd/{name}.toml");
        let golden = std::fs::read_to_string(here.join(&case)).unwrap();
        assert!(
            golden.contains(&format!("status.code = {code}\n")),
            "{case} is not exit {code}"
        );
        cases.case(case);
    }
}

const BIN: &str = env!("CARGO_BIN_EXE_mios-ssot-lint");

/// The exit code and the whole output.
fn lint(root: &Path, args: &[&str]) -> (i32, String) {
    let done = Command::new(BIN)
        .current_dir(root)
        .env("MIOS_SSOT_LINT_ROOT", root)
        .args(args)
        .output()
        .unwrap();
    let said = [done.stdout, done.stderr].concat();
    (
        done.status.code().unwrap(),
        String::from_utf8(said).unwrap(),
    )
}

fn put(root: &Path, file: &str, body: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

#[test]
fn one_value_under_two_names_is_refused() {
    const DUP: &str = "MIOS_A_PORT=9123\nMIOS_B_PORT=9123\nMIOS_C=other\n";
    const THREE: &str = "MIOS_A_PORT=9123\nMIOS_B_PORT=9123\nMIOS_C_PORT=9123\n";
    const A_B: &str = "MIOS_A_PORT\tMIOS_B_PORT\tkeep-distinct\t# two unrelated listeners that merely agree today\n";
    const NEW: &str = "[value-dup-drift] NEW duplicate-value group";
    let explained = format!("{A_B}{}", A_B.replace("_B_", "_C_"));
    let names = |b: &str| {
        format!(
            r#"{{"sources":{{"MIOS_A_PORT":"a.port","MIOS_B_PORT":"{b}","MIOS_C_PORT":"c.port"}}}}"#
        )
    };
    let (one, two) = (names("a.port"), names("b.port"));
    let ledger = |keys: &str, ceiling: &str| format!("9123\t{keys}\n{ceiling}");
    let held = "2\tMIOS_A_PORT,MIOS_B_PORT";
    let grown = format!("{DUP}MIOS_D_PORT=9123\n");
    let (short, derive) = (
        A_B.replace("two unrelated listeners that merely agree today", "short"),
        A_B.replace("keep-distinct", "derive"),
    );
    // Name, environment, alias table, sources, ledger, exit code, wanted text.
    type Row<'a> = (&'a str, &'a str, &'a str, &'a str, String, i32, &'a str);
    let rows: Vec<Row> = vec![
        ("a new group", DUP, "", "", String::new(), 1, NEW),
        (
            "a new group names its keys",
            DUP,
            "",
            "",
            String::new(),
            1,
            "'9123' is declared by MIOS_A_PORT, MIOS_B_PORT",
        ),
        (
            "a reasoned row",
            DUP,
            A_B,
            "",
            String::new(),
            0,
            "1 coincidental",
        ),
        (
            "a third name",
            THREE,
            A_B,
            &two,
            String::new(),
            1,
            "'9123' is declared by MIOS_A_PORT, MIOS_C_PORT",
        ),
        (
            "a row for each",
            THREE,
            &explained,
            &two,
            String::new(),
            0,
            "1 coincidental",
        ),
        ("a short reason", DUP, &short, "", String::new(), 1, NEW),
        ("a derive row", DUP, &derive, "", String::new(), 1, NEW),
        (
            "protocol, punctuation and empty values",
            "MIOS_A=80\nMIOS_B=80\nMIOS_C=/\nMIOS_D=/\nMIOS_E=\nMIOS_F=\n",
            "",
            "",
            String::new(),
            0,
            "",
        ),
        (
            "two names of one declaration",
            DUP,
            "",
            &one,
            String::new(),
            0,
            "",
        ),
        ("two declarations", DUP, "", &two, String::new(), 1, NEW),
        (
            "a group on the ledger",
            DUP,
            "",
            "",
            ledger(held, "#!ceiling\t1\n"),
            0,
            "",
        ),
        (
            "a ceiling left high",
            DUP,
            "",
            "",
            ledger(held, "#!ceiling\t2\n"),
            1,
            "BELOW the ratchet ceiling",
        ),
        (
            "no ceiling",
            DUP,
            "",
            "",
            ledger(held, ""),
            1,
            "no #!ceiling",
        ),
        (
            "a group that grew",
            &grown,
            "",
            "",
            ledger(held, "#!ceiling\t1\n"),
            1,
            "GREW",
        ),
        (
            "a count that disagrees",
            DUP,
            "",
            "",
            ledger("3\tMIOS_A_PORT", "#!ceiling\t1\n"),
            1,
            "disagrees",
        ),
        ("an empty environment", "", "", "", String::new(), 1, ""),
    ];
    for (name, env, aliases, sources, ledger, code, wanted) in rows {
        let dir = tempfile::tempdir().unwrap();
        let mut args = vec!["value-dup"];
        for (flag, file, body) in [
            ("--env", "env", env),
            ("--aliases", "aliases", aliases),
            ("--sources-json", "names", sources),
            ("--baseline", "ledger", &ledger),
        ] {
            if !body.is_empty() || ["env", "aliases"].contains(&file) {
                put(dir.path(), file, body);
                args.extend([flag, file]);
            }
        }
        let (got, said) = lint(dir.path(), &args);
        assert!(
            got == code && said.contains(wanted),
            "{name}: exit {got}\n{said}"
        );
        assert!(
            name != "a third name" || !said.contains("MIOS_B_PORT"),
            "{said}"
        );
    }
    let none = [
        "value-dup",
        "--env",
        "/nonexistent",
        "--aliases",
        "/nonexistent",
    ];
    assert_eq!(lint(Path::new("/"), &none).0, 1);
}

#[test]
fn a_name_that_nothing_emits_is_refused() {
    const UNIT: &str = "usr/lib/systemd/system/x.service";
    const CENSUS: &str = "usr/share/mios/reference/namespace-census.tsv";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    put(
        root,
        "usr/share/mios/referenced_names.txt",
        "MIOS_A\nMIOS_B\n",
    );
    put(
        root,
        "usr/share/mios/reference/env-baseline.txt",
        "MIOS_A=1\nMIOS_C=1\n",
    );
    assert_eq!(lint(root, &["census", "--write", CENSUS]).0, 0);
    let census = fs::read_to_string(root.join(CENSUS)).unwrap();
    assert_eq!(
        census,
        "name\tclass\nMIOS_A\tlive\nMIOS_B\torphan-consumer\nMIOS_C\tdead-key\n"
    );
    let check = ["census", "--check", CENSUS];
    assert_eq!(lint(root, &check).0, 0);
    put(
        root,
        UNIT,
        "[Service]\nExecStart=/bin/true ${MIOS_TYPO_XYZ:-1}\n",
    );
    let (code, said) = lint(root, &check);
    assert!(code == 1 && said.contains("MIOS_TYPO_XYZ"), "{said}");
    put(
        root,
        "usr/share/mios/mios.toml",
        "[namespace_census]\nallow_orphans = [\"MIOS_TYPO_XYZ\"]\n",
    );
    assert_eq!(lint(root, &check).0, 0);
    assert_eq!(lint(root, &["census", "--check", "nope.tsv"]).0, 1);
}

#[test]
fn a_name_only_tests_use_or_a_script_sets_itself_is_no_orphan() {
    const CENSUS: &str = "usr/share/mios/reference/namespace-census.tsv";
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let git = |args: &[&str]| {
        let done = Command::new("git").arg("-C").arg(root).args(args).status();
        assert!(done.unwrap().success(), "git {args:?}");
    };
    put(
        root,
        "usr/share/mios/mios.toml",
        "[drift.var_closure]\ntest_dirs = [\"tests\"]\ntest_file_globs = [\"test_*\"]\n\
         [unit]\ncomment_1 = \"Environment=MIOS_NOTED=1\"\n",
    );
    let names = [
        "MIOS_COMMENT",
        "MIOS_COPIED",
        "MIOS_EARLY",
        "MIOS_FAMILY",
        "MIOS_GONE",
        "MIOS_NOTED",
        "MIOS_PASSED",
        "MIOS_READ",
        "MIOS_SET",
        "MIOS_TESTED",
        "MIOS_WRITTEN",
    ];
    put(
        root,
        "usr/share/mios/referenced_names.txt",
        &(names.join("\n") + "\n"),
    );
    put(
        root,
        "usr/share/mios/reference/env-baseline.txt",
        "MIOS_A=1\n",
    );
    put(root, CENSUS, "name\tclass\n");
    put(
        root,
        "bin/reader",
        "# MIOS_COMMENT\nMIOS_SET=1\necho $MIOS_SET $MIOS_PASSED $MIOS_WRITTEN\n\
         MIOS_COPIED=\"${MIOS_COPIED:-1}\"\n[ $MIOS_READ = 1 ]\necho MIOS_FAMILY_$1 $MIOS_NOTED\n",
    );
    put(root, "tests/run", "echo $MIOS_TESTED\n");
    put(
        root,
        "src/a.rs",
        "#[cfg(test)]\nuse x;\nfn a() {\n    var(\"MIOS_EARLY\");\n    c.env(\"MIOS_PASSED\", \"1\");\n    format!(\"MIOS_WRITTEN={v}\");\n}\n\
         #[cfg(test)]\nmod t {\n    c.env(\"MIOS_READ\", \"1\");\n}\n",
    );
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    let (code, said) = lint(root, &["census", "--check", CENSUS]);
    let refused: Vec<_> = names.iter().filter(|n| said.contains(*n)).collect();
    assert_eq!(
        (code, refused),
        (
            1,
            vec![
                &"MIOS_COPIED",
                &"MIOS_EARLY",
                &"MIOS_GONE",
                &"MIOS_NOTED",
                &"MIOS_READ"
            ]
        )
    );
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
