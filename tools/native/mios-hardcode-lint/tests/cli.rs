// AI-hint: Replays every recorded case of tests/cli against mios-hardcode-lint: arguments, exit code, stdout and stderr must match byte for byte.
// AI-related: tools/native/mios-hardcode-lint/tests/cli/README.md, tools/native/mios-hardcode-lint/src/main.rs
use std::{collections::BTreeSet, fs, path::Path, process::Command};

const CLASSES: [&str; 9] = [
    "PASS: ",
    "DATE-IN-COMMENT",
    "DATE-IN-STRING",
    "HEADER: UTF-8 BOM",
    "HEADER: shebang",
    "HARDCODED-PORT/IP",
    "PLAINTEXT-CHPASSWD",
    "root(s) do not exist",
    "advisory, exit 0",
];

/// Copies a case's files without the `.fixture` ending that hides them from the repository's own lint.
fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            copy(&path, &to.join(path.file_name().unwrap()));
        } else {
            assert_eq!(
                path.extension().unwrap(),
                "fixture",
                "the lint would scan {path:?}"
            );
            fs::copy(&path, to.join(path.file_stem().unwrap())).unwrap();
        }
    }
}

#[test]
fn every_recorded_case_is_reproduced() {
    let cases = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cli");
    let (mut printed, mut recorded, mut inputs) = (String::new(), BTreeSet::new(), BTreeSet::new());
    let mut softened = false;
    for entry in fs::read_dir(&cases).unwrap() {
        let path = entry.unwrap().path();
        let stem = path.file_stem().unwrap().to_owned();
        match path.extension().unwrap().to_str().unwrap() {
            "in" => inputs.insert(stem),
            "toml" => recorded.insert(stem),
            "md" => continue,
            _ => panic!("the repository's lint would scan {path:?}"),
        };
    }
    assert_eq!(recorded, inputs, "a case is a .toml and a .in");
    for case in recorded {
        let case = case.to_str().unwrap();
        let text = fs::read_to_string(cases.join(format!("{case}.toml"))).unwrap();
        let spec: toml::Table = text.parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        copy(&cases.join(format!("{case}.in")), dir.path());
        fs::create_dir_all(dir.path().join("empty")).unwrap();
        let mut run = Command::new(env!("CARGO_BIN_EXE_mios-hardcode-lint"));
        run.current_dir(&dir).env_remove("MIOS_HARDCODE_LINT_SOFT");
        run.args(
            spec["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap()),
        );
        if let Some(env) = spec.get("env") {
            softened = true;
            let env = env["add"].as_table().unwrap().iter();
            run.envs(env.map(|(name, value)| (name, value.as_str().unwrap())));
        }
        let ran = run.output().unwrap();
        let got = [ran.stdout, ran.stderr].map(|text| String::from_utf8(text).unwrap());
        let want = ["stdout", "stderr"].map(|key| spec[key].as_str().unwrap());
        assert_eq!(got, want, "{case}");
        let code = spec["status"]["code"].as_integer().unwrap() as i32;
        assert_eq!(ran.status.code(), Some(code), "{case}");
        printed.extend(got);
    }
    assert!(softened, "no case sets the soft mode");
    for class in CLASSES {
        assert!(printed.contains(class), "no case shows {class}");
    }
}
