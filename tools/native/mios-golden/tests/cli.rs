// AI-hint: trycmd whole-CLI golden masters: stdout/stderr/exit of each migration target, recorded from the current scripts via tests/run.sh (run.sh is registered as `golden`). Accept a deliberate change with TRYCMD=overwrite and review the git diff.
// AI-related: tests/run.sh

/// The directory cargo builds this workspace's programs into, whatever target directory is set.
fn built_programs() -> std::path::PathBuf {
    let exe = std::env::current_exe().expect("test program path");
    exe.ancestors()
        .find(|dir| dir.join("mios-gen").is_file())
        .expect("mios-gen is built: cargo build -p mios-gen -p mios-oscap-gate")
        .to_path_buf()
}

#[test]
fn golden_cli() {
    let run = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/run.sh");
    let cases = trycmd::TestCases::new();
    if std::env::var_os("MIOS_NATIVE_BIN_DIR").is_none() {
        cases.env("MIOS_NATIVE_BIN_DIR", built_programs().to_string_lossy());
    }
    cases.register_bin("golden", run).case("tests/cmd/*.trycmd");
}
