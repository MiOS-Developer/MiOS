// AI-hint: trycmd whole-CLI golden masters: stdout/stderr/exit of each migration target, recorded from the current scripts via tests/run.sh (run.sh is registered as `golden`). Accept a deliberate change with TRYCMD=overwrite and review the git diff.
// AI-related: tests/run.sh, tests/cmd/*.trycmd


#[test]
fn golden_cli() {
    trycmd::TestCases::new().register_bin("golden", std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/run.sh")).case("tests/cmd/*.trycmd");
}
