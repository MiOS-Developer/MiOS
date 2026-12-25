// AI-hint: trycmd whole-CLI golden masters: stdout/stderr/exit of each migration target, recorded from the current scripts via tests/run.sh (run.sh is registered as `golden`). Accept a deliberate change with TRYCMD=overwrite and review the git diff.
// AI-related: tests/run.sh
use std::{path::Path, process::Command};

/// The directory cargo builds this workspace's programs into, whatever target directory is set.
fn built_programs() -> std::path::PathBuf {
    let exe = std::env::current_exe().expect("test program path");
    exe.ancestors()
        .find(|dir| dir.join("mios-gen").is_file())
        .expect("mios-gen is built: cargo build -p mios-gen -p mios-oscap-gate")
        .to_path_buf()
}

const TARGETS: [&str; 4] = [
    "oscap-gate",
    "enroll-mok-status",
    "clevis-luks-gen",
    "cosign-policy-check",
];

#[test]
fn golden_cli() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cases = trycmd::TestCases::new();
    if std::env::var_os("MIOS_NATIVE_BIN_DIR").is_none() {
        cases.env("MIOS_NATIVE_BIN_DIR", built_programs().to_string_lossy());
    }
    cases.register_bin("golden", here.join("tests/run.sh"));
    for target in TARGETS {
        let case = format!("tests/cmd/{target}.trycmd");
        assert!(here.join(&case).is_file(), "{case} is missing");
        cases.case(case);
    }
}

#[test]
fn stubs_and_runner_refuse_the_real_system() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    for (script, scratch, code) in [
        ("data/stubs/mokutil", None, 97),
        ("data/stubs/mokutil", Some("/"), 97),
        ("data/stubs/openssl", None, 97),
        ("data/stubs/openssl", Some("/"), 97),
        ("run.sh", None, 98),
    ] {
        let mut run = Command::new("bash");
        run.arg(tests.join(script))
            .arg("--sb-state")
            .env_remove("MIOS_GOLDEN_SCRATCH");
        run.envs(scratch.map(|dir| ("MIOS_GOLDEN_SCRATCH", dir)));
        assert_eq!(
            run.output().unwrap().status.code(),
            Some(code),
            "{script} {scratch:?}"
        );
    }
}
