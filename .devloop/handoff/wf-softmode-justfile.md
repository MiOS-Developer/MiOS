# wf-softmode-justfile receipt

- Base: origin/main 32ff81905 (branch claude/wf6-softmode-justfile, uncommitted worktree /home/user/wt/softmode-justfile)
- Owned: src/mios-rs/miosd/src/drift/selftest.rs (+ this receipt)
- Change: check_soft_mode_not_committed separator `(?:=|:)` -> `(?:=|:=?)` so Justfile `:=` assignments
  (`export X := '1'`, `X := "1"`, `X := 1`, `X:='1'`) are caught; under `set export` a plain assignment is
  exported, so the same match covers it. New test `justfile_assignment_soft_mode_is_found`.
- Positive: `cargo test -p miosd -- drift::selftest` 4/4 pass; real tree `miosd drift-check --only
  check_soft_mode_not_committed` PASS (7 subjects); 0/''/""/false assignments pass in the unit test.
- Negative: pattern reverted -> justfile_assignment_soft_mode_is_found FAILS; restored. Planted
  `export MIOS_SSOT_LINT_SOFT := '1'` in the real Justfile -> FAIL `Justfile:2`; restored.
- Not covered: just `env("MIOS_..._SOFT", "1")` defaults or recipe `[env(...)]` attributes; a value of
  e.g. `10` matches (pre-existing behaviour, unchanged).
