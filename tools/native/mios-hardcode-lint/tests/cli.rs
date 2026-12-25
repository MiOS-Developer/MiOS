// AI-hint: Runs the mios-hardcode-lint program: every golden fixture in tests/cli byte for byte, and one table of small planted trees with the exit code and verdict of each.
// AI-related: tools/native/mios-hardcode-lint/src/main.rs, tools/native/mios-hardcode-lint/tests/cli/README.md
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Exit code, stdout, stderr.
type Outcome = (i64, String, String);

fn lint(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Outcome {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-hardcode-lint"))
        .args(args)
        .current_dir(dir)
        .env_remove("MIOS_HARDCODE_LINT_SOFT")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    let code = out.status.code().expect("the lint was killed");
    (code.into(), text(out.stdout), text(out.stderr))
}

/// Copies a fixture folder without the `.fixture` suffix that hides it from the repository lint.
fn unpack(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if path.is_dir() {
            unpack(&path, &to.join(name));
        } else {
            let name = name.strip_suffix(".fixture").unwrap_or(name);
            fs::copy(&path, to.join(name)).unwrap();
        }
    }
}

#[test]
fn the_program_reproduces_every_golden_fixture() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cli");
    let mut specs: Vec<PathBuf> = fs::read_dir(&corpus)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "toml"))
        .collect();
    specs.sort();
    assert!(specs.len() >= 12, "only {} fixtures", specs.len());
    for path in specs {
        let spec: toml::Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        let args = spec["args"].as_array().unwrap();
        let args: Vec<_> = args.iter().map(|a| a.as_str().unwrap()).collect();
        let env = spec.get("env").map(|e| e["add"].as_table().unwrap());
        let env: Vec<_> = env
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.as_str(), v.as_str().unwrap()))
            .collect();
        let dir = tempfile::tempdir().unwrap();
        unpack(&path.with_extension("in"), dir.path());
        // Git keeps no empty folder, and one fixture needs one.
        fs::create_dir(dir.path().join("empty")).unwrap();
        let text = |key: &str| spec[key].as_str().unwrap().to_owned();
        let want = (
            spec["status"]["code"].as_integer().unwrap(),
            text("stdout"),
            text("stderr"),
        );
        assert_eq!(lint(dir.path(), &args, &env), want, "{}", path.display());
    }
}

#[test]
fn planted_trees_pass_and_fail_as_a_whole() {
    let long = format!("x = '{}'\n", "A".repeat(70_000));
    let deep: String = (0..12).map(|i| format!("level_{i}/")).collect();
    let deep = format!("{deep}deep.py");
    let five = ["0", "1", "2", "3", "4"].map(|i| {
        (
            format!("module_{i}.py"),
            format!("# Timeless module {i}\nRESULT = {i} * 10\n"),
        )
    });
    let five: Vec<(&str, &[u8])> = five.iter().map(|(n, t)| (&**n, t.as_bytes())).collect();
    let good: (&str, &[u8]) = ("valid.py", b"x = 1\n");
    let soft = [("MIOS_HARDCODE_LINT_SOFT", "1")];
    let address = "HARDCODED-PORT/IP: ";

    // Files, what follows the folder in its argument, environment, and the files scanned or the exit code and findings.
    type Row<'a> = (
        &'a str,
        &'a [(&'a str, &'a [u8])],
        &'a str,
        &'a [(&'a str, &'a str)],
        Result<usize, (i64, &'a [String])>,
    );
    let rows: &[Row] = &[
        (
            "one clean file",
            &[("clean_app.py", b"# Timeless module\nx = 42\n")],
            "",
            &[],
            Ok(1),
        ),
        ("five clean files", &five, "", &[], Ok(5)),
        (
            "a clean shell script",
            &[("test.sh", b"#!/bin/bash\necho hello\n")],
            "",
            &[],
            Ok(1),
        ),
        (
            "an empty file beside a good one",
            &[("empty.py", b""), good],
            "",
            &[],
            Ok(1),
        ),
        (
            "a line of 70000 characters",
            &[("long.py", long.as_bytes())],
            "",
            &[],
            Ok(1),
        ),
        (
            "a binary file beside a good one",
            &[("binary.bin", b"\x00\xff\xfe\x00\x12\x34\x56\x78"), good],
            "",
            &[],
            Ok(1),
        ),
        (
            "a file 12 folders deep",
            &[(&deep, b"y = 100\n")],
            "",
            &[],
            Ok(1),
        ),
        ("a root written as DIR/.", &[good], "/.", &[], Ok(1)),
        (
            "an address in 203.0.113.0/24",
            &[("bad.py", b"REMOTE_IP = \"203.0.113.88\"\n")],
            "",
            &[],
            Err((1, &[format!("bad.py:1: {address}203.0.113.88")])),
        ),
        (
            "an address in 198.51.100.0/24",
            &[("bad.py", b"ROUTABLE = \"198.51.100.22\"\n")],
            "",
            &[],
            Err((1, &[format!("bad.py:1: {address}198.51.100.22")])),
        ),
        (
            "an address beside a cloud URL",
            &[(
                "bad.py",
                b"CLOUD_URL = \"https://api.openai.com/v1\"\nROUTABLE = \"198.51.100.99\"\n",
            )],
            "",
            &[],
            Err((1, &[format!("bad.py:2: {address}198.51.100.99")])),
        ),
        (
            "a date in a comment",
            &[("date_leak.py", b"# Updated on 2026-10-06\nx = 1\n")],
            "",
            &[],
            Err((
                1,
                &["date_leak.py:1: DATE-IN-COMMENT: # Updated on 2026-10-06".into()],
            )),
        ),
        (
            "an address in advisory mode",
            &[("bad.py", b"ROUTABLE = \"198.51.100.22\"\n")],
            "",
            &soft,
            Err((0, &[format!("bad.py:1: {address}198.51.100.22")])),
        ),
    ];
    for (case, files, suffix, env, want) in rows {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in *files {
            let path = dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        let root = format!("{}{suffix}", dir.path().display());
        let (code, out, err) = lint(Path::new("/"), &["--root", &root], env);
        match want {
            Ok(scanned) => {
                let pass = format!("[mios-hardcode-lint] PASS: {scanned} file(s) scanned; ");
                assert!(out.starts_with(&pass), "{case}: {out}{err}");
                assert_eq!((code, &*err), (0, ""), "{case}");
            }
            Err((exit, findings)) => {
                let count = findings.len();
                let lines = findings.iter().map(|f| format!("    {root}/{f}\n"));
                let fail = format!("[mios-hardcode-lint] FAIL: {count} NO-HARDCODE");
                let wanted = lines.collect::<String>() + &fail;
                assert!(err.starts_with(&wanted), "{case}: {out}{err}");
                assert_eq!((code, &*out), (*exit, ""), "{case}");
            }
        }
    }
}
