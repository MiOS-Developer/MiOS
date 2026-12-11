# wf-hollow-batch2 -- HOLLOW-01 paired run()-level tests, batch 2

Branch `claude/wf6-hollow-batch2` from origin/main 32ff81905. Uncommitted (lane: no add/commit/push).
Owned: `#[cfg(test)]` blocks of src/mios-rs/miosd/src/drift/{aiplane,db,modules,ports,resolver,security,converge}.rs, plus the 14 exemption comments in usr/share/mios/mios.toml `[testing.negative_coverage_exempt]`. No check behaviour changed.

## DoD
- Each of the 14 listed checks has an in-module unit test that runs the registered `Check::run` on a passing fixture (Pass) and on a planted defect (Fail).
- Positive: `cargo test -p miosd --lib -- drift::` passes for those tests.
- Negative: making every one of the 14 `run()` bodies a constant `Pass("MUTANT")` makes the tests fail.

## Finding that shaped the work
Most of these checks already had thorough tests of their inner audit fn (`coverage`, `structured`, `capabilities`, `rbac`, `sql_safety`, `boundary`, `wiring`, `bare_port_literals`, `userenv_parity`, `converge`, `compiler_lint`). Those tests never call `Check::run`, so a `run()` that stopped calling its audit stayed green. The new tests go through `run()` and reuse each module's existing fixture helpers (`write`/`put`, `structured_ssot`, `CAPS_SSOT`/`committed`, `corpus`/`DOCS`, `CONVERGE`/`LANE`, `TAGGER_FIXTURE`/`HINT_POLICY`).

## Covered both ways (14 checks)
- aiplane.rs: check_hint_coverage (one untagged file under ceiling 1 -> planted second -> Fail), check_structured (served lane -> deleted tools.json target -> Fail), check_capability_manifest (matching projection -> tier drift -> Fail).
- db.rs: check_rbac_tiers (catalog ceilings -> unknown tier -> Fail), check_cli_sql_safety (clean CLI incl. a commented `post_sql(` -> planted `post_sql(` line -> Fail).
- modules.rs: check_module_boundary (`import serverless` -> `from server import app` -> Fail), check_unwired_modules (referenced import -> bare import with no reference -> Fail).
- ports.rs: check_no_bare_port_literals (102-file corpus -> planted retired port 3030 -> Fail).
- resolver.rs: check_userenv_parity (identical twins -> one-byte drift -> Fail).
- converge.rs: check_converge_ssot (in-bounds SSOT -> zstd level 20 -> Fail).
- templates.rs: check_verb_backends was already covered through run() by wave 5; not changed here, included in the mutation run.
- Stand-in external tools (refuse unexpected argv with exit 64, leave a marker the test asserts):
  - check_globals_ports, check_globals_image_parity: stand-in `mios-gen` at the fixture's tools/native/target/release, accepts only `render-globals --check --root R`, exits 1 when a planted `globals-drifted` file exists.
  - check_python_lint: `[drift.lint].python` set to an absolute-path stand-in in a separate tempdir, accepts only `-c <compile program> <file>`, exits 1 on a file carrying the planted marker. Git-tracked fixture (the check lints `git ls-files`).
  These prove the delegation and exit-to-verdict mapping, not mios-gen's or CPython's own logic.

## Evidence
- Positive: `cargo test -p miosd --lib -- drift::` -> 88 passed, 1 failed. The failure is the pre-existing `drift::security::tests::real_compilers_*` (shellcheck not installed here; `which shellcheck` empty), same as the wave 5 receipt.
- Negative: `if true { return Verdict::Pass("MUTANT".into()); }` injected at the top of the 14 `run()` bodies -> 16 failed (the 15 run()-level tests incl. the existing db zero-byte one, plus the pre-existing shellcheck one), 26 passed; 14 failure messages show `MUTANT`. Files restored from backup; `git diff` holds only additions in the 7 .rs files (+401 lines, 0 removed) plus the mios.toml comment edits.
- rustfmt --check clean on all drift/*.rs; clippy `-p miosd --lib --tests` reports nothing in the changed files.
- `mios-gate negative-coverage --root <worktree>`: green, 249 dispatched checks covered or exempt.

## mios.toml exemptions: reworded, not removed
The negative-coverage gate counts only `tests/drift-gate-negatives.sh`, so Rust unit tests do not cover a check in its sense, and removing an entry would turn it red. The old reasons ("requires flake8/black toolchain", "requires state convergence engine runtime", ...) were false: each check is now fixtured. The 14 comments now say: no shell negative yet; covered both ways through Check::run by unit tests in miosd/src/drift/<module>.rs. Exempt name set unchanged (53 entries, 52 unique: check_static_linkage is listed twice, pre-existing).

## Next
Coordinator: review, then adopt onto main through the normal gates. Follow-up (outside this lane): either add shell negatives for these 14 in tests/drift-gate-negatives.sh, or teach the gate to count in-module Rust tests, then drop the exemptions.
