// AI-hint: trycmd fixtures pinning the `miosd drift-check` PASS/FAIL contract (task 2168).
// AI-related: src/drift/mod.rs, tests/cmd/*.trycmd

#[test]
fn drift_check_cli_contract() {
    trycmd::TestCases::new()
        .register_bin("miosd", std::path::Path::new(env!("CARGO_BIN_EXE_miosd")))
        .case("tests/cmd/*.trycmd");
}
