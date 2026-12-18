// AI-hint: trycmd golden-master harness for mios-ssot-lint: each tests/cmd/*.toml pins stdout, stderr and exit code over its *.in fixture root.
// AI-doc: usr/share/doc/mios/manual/automation.md
// Pattern for every verb port: snapshot first, port, prove parity, then retire the script.
// Refresh a golden deliberately with TRYCMD=overwrite cargo test -p mios-ssot-lint.
#[test]
fn cli_snapshots() {
    trycmd::TestCases::new()
        .register_bin("mios-ssot-lint", std::path::Path::new(env!("CARGO_BIN_EXE_mios-ssot-lint")))
        .case("tests/cmd/*.toml");
}
