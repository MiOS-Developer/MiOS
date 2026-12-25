// AI-hint: Runs the shipped lint on every tree in tests/cli and compares its exit code and its whole output with the recorded ones.
// AI-related: tools/native/mios-hardcode-lint/tests/cli/README.md, tools/native/mios-hardcode-lint/src/main.rs
use std::{collections::BTreeMap, fs, path::Path, process::Command};

/// Copies a recorded tree; `.fixture` keeps its files out of the lint of this repository.
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let name = entry.file_name().into_string().unwrap();
        let target = to.join(name.strip_suffix(".fixture").unwrap_or(&name));
        if entry.path().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Exit code, output and messages of the lint in this folder.
fn lint(dir: &Path, args: &[&str], soft: bool) -> (i64, String, String) {
    let mut lint = Command::new(env!("CARGO_BIN_EXE_mios-hardcode-lint"));
    lint.args(args)
        .current_dir(dir)
        .env_remove("MIOS_HARDCODE_LINT_SOFT");
    if soft {
        lint.env("MIOS_HARDCODE_LINT_SOFT", "1");
    }
    let done = lint.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        done.status.code().unwrap().into(),
        text(done.stdout),
        text(done.stderr),
    )
}

#[test]
fn every_recorded_run_is_reproduced() {
    let recorded = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cli");
    let mut codes = BTreeMap::new();
    for entry in fs::read_dir(&recorded).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|kind| kind != "toml") {
            continue;
        }
        let case = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let spec: toml::Table = fs::read_to_string(&path).unwrap().parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        copy(&path.with_extension("in"), dir.path());
        fs::create_dir(dir.path().join("empty")).unwrap();
        let args = spec["args"].as_array().unwrap().iter();
        let args: Vec<&str> = args.map(|arg| arg.as_str().unwrap()).collect();
        let expected = (
            spec["status"]["code"].as_integer().unwrap(),
            spec["stdout"].as_str().unwrap().to_owned(),
            spec["stderr"].as_str().unwrap().to_owned(),
        );
        let soft = spec.contains_key("env");
        assert_eq!(lint(dir.path(), &args, soft), expected, "{case}");
        if soft {
            assert_eq!(lint(dir.path(), &args, false).0, 1, "{case} without soft");
        }
        codes.insert(case, expected.0);
    }
    for (case, code) in [
        ("pass", 0),
        ("soft", 0),
        ("date-in-comment-py", 1),
        ("empty-root", 1),
        ("missing-root", 1),
    ] {
        assert_eq!(codes.get(case), Some(&code), "{case}");
    }
}
