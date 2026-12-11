# wf-hollow-negatives -- HOLLOW-01 paired negatives for projections/templates/selftest

Branch `claude/wf5-hollow-negatives` from origin/main 771548465. Uncommitted (lane: no add/commit/push).
Owned: src/mios-rs/miosd/src/drift/{projections,templates,selftest}.rs. Test-only (`#[cfg(test)]`); no check behaviour changed.

## DoD
- Every check in the three modules has an in-module unit test with a passing fixture and a planted-defect fixture that fails.
- Positive: `cargo test -p miosd --lib -- drift::projections drift::templates drift::selftest` all pass.
- Negative: making the checks a constant Pass makes their tests fail.

## Evidence
- Positive: 15 passed, 0 failed (target x86_64-unknown-linux-gnu, shared CARGO_TARGET_DIR).
- Negative: every `run()` in the three modules replaced with a constant `Pass("MUTANT")` -> 0 passed, 15 failed. Nut mutated alone -> its shared test fails at `check_nut_projection: Pass("MUTANT")`. Files restored from backup; diff holds only the test additions (+588 lines, 3 files).
- rustfmt clean for the 3 files; clippy (--lib --tests) reports nothing in them.

## Covered both ways (15 checks)
- In process, real SSOT copied into a temp root, rendered, then a hand edit planted: check_blade_dropins, check_ipa_enroll_projection, check_bootc_install_projection (both files), check_uki_cmdline_projection, check_cockpit_projection (cockpit.conf and the HA preset managed block).
- Fixture renderer under bash: check_kargs_projection (also missing target -> Fail).
- Pure SSOT/filesystem: check_verb_templates (mismatched braces, malformed placeholder, later bad placeholder, no subjects, verbs missing), check_verb_backends (missing backend, directory instead of file, update cmd missing, empty verbs), check_soft_mode_not_committed (each of build.sh, Justfile, .yml, .yaml planted; non-YAML not scanned; SOFT=0 passes; missing build.sh fails).
- Native tool exit mapping, using a stand-in script at the fixture root's tools/native/target/release path. The stand-in refuses unexpected argv and writes a marker the test asserts on, so a shadowing host tool fails the test instead of passing it silently: check_pod_quadlets, check_egress_firewall (mios-gen `<verb> --root R --check`), check_template_conformance (mios-template-conform), check_negative_test_coverage (mios-gate negative-coverage). These prove the delegation and the exit-to-verdict mapping, not the native tools' own logic. That logic belongs to the tools' own tests.

## Negative only
- check_chrony_projection, check_nut_projection: these dispatch through `current_exe() build-phase`, and under libtest current_exe is the test binary, so a clean-render positive cannot be fixtured in module. Missing target and blank target both Fail.

## Found, not fixed (outside owned paths / behaviour change)
- check_soft_mode_not_committed misses Just's assignment syntax: `export MIOS_SSOT_LINT_SOFT := '1'` does not match `\s*(?:=|:)\s*['"]?1`, because the `=` after `:` is not allowed. The test uses `VAR=1 cmd` recipe lines instead.
- regen.rs uses one scratch dir per process (`mios-drift-{pid}`), so concurrent regen tests (regen.rs an_all_empty_projection and the new kargs test) can collide. No flake seen in 3 full drift:: runs.
- Pre-existing: drift::security::tests::real_compilers_* fails in this container, both with and without these tests (shellcheck not installed).

## Next
Coordinator: review, then adopt onto main through the normal gates.
