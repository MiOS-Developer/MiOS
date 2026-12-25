// AI-hint: trycmd fixtures pinning the `miosd drift-check` PASS/FAIL contract (task 2168).
// AI-related: src/drift/mod.rs

#[test]
fn drift_check_cli_contract() {
    for (case, verdict) in [("pass", "PASS 1 FAIL 0"), ("fail", "? 1\n")] {
        let case = format!("tests/cmd/drift-backfill-{case}.trycmd");
        assert!(
            std::fs::read_to_string(&case).unwrap().contains(verdict),
            "{case}"
        );
    }
    trycmd::TestCases::new()
        .register_bin("miosd", std::path::Path::new(env!("CARGO_BIN_EXE_miosd")))
        .case("tests/cmd/*.trycmd");
}
