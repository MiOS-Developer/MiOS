# wf-pipenum-empty-tree -- PIPENUM-01 zero-byte-tree follow-up

- Task: task_00000000YK280SGSRT8E19WZ7S (PIPENUM-01)
- Base: origin/main 7ce3ae9e5610439daed6a6e03e702a52a053f87f
- Worktree: /home/user/wt/pipenum-empty-tree (branch claude/wf4-pipenum-empty-tree), uncommitted
- Owned paths: src/mios-rs/miosd/src/drift/{aiplane,boot,db,hardcode,laws,regen,resolver,security,selftest,supply_chain}.rs

## DoD

1. Zero-byte tree (every tracked path present, every file 0 bytes): none of the fixed checks PASS.
2. Real tree: same verdict for all 74 checks before and after.
3. Negative: reverting one fix makes it PASS on the zero-byte tree again.
4. `cargo test -p miosd drift`: the new tests pass.

## Change

Convention used: the existing `audit::finish(0, ..)` -> Fail ("no subjects examined"). A zero-byte
file is no longer counted as an examined subject, so a scan over an all-empty corpus reaches 0.

- `check_vllm_name_canonical`, `check_no_hardcoded_ssot_literal`, `check_cli_sql_safety`,
  `check_no_mkdir_in_var`, `check_firstboot_degrade_open`, `check_soft_mode_not_committed`:
  zero-byte files skipped, count = non-empty files read.
- `check_cli_eval_safety`: zero-byte files skipped, so they no longer meet the 20-backend floor.
- `check_containerfile_pinned_clones`: the 5-file floor counts non-empty Containerfiles.
- `check_userenv_parity`: an empty authoritative twin fails ("0 bytes" was reported as parity).
- `check_kargs_projection` (shared `regen_and_diff` helper, regen.rs): fails when the committed
  projection has no non-blank file, before running the renderer.

## Evidence

- Zero-byte tree: before PASS 11 FAIL 62 SKIP 1; after PASS 1 FAIL 72 SKIP 1.
- The one remaining PASS is `check_etc_duplicates` (37 subjects). Left as is on purpose: it compares
  Quadlet FILENAMES, so empty contents do not change its answer.
- Real tree: the same verdict for all 74 checks before and after (`PASS 46 FAIL 27 SKIP 1` both
  times). The 27 FAILs come from this container (no `mios-gate`/native tools, etc.) and also fail
  on main. The only text change: the vllm scan reads 711 subjects, not 712, because one tracked
  file is zero bytes.
- Negative controls: with the `resolver.rs` guard disabled, `--only check_userenv_parity` on the
  zero-byte tree PASSes ("(0 bytes)") and `two_empty_twins_are_not_parity` fails. With the regen.rs
  guard disabled, `an_all_empty_projection_is_not_a_match` fails. Both were restored and both
  tests pass again.
- `cargo test -p miosd drift --no-fail-fast`: all new tests pass (lib 61/62, bin 63/64,
  integration 2/2). The one failure is `security::tests::real_compilers_...`, which stops at
  "Required lint compiler shellcheck: No such file or directory". It fails because this container
  has no `shellcheck`, and it exercises `compiler_lint`, which this change does not touch.
- Clippy (`--all-targets`) produced no warnings. rustfmt is clean on all 10 files.

## Not done (outside owned paths)

- `check_negative_test_coverage` delegates to native `mios-gate negative-coverage`
  (src/mios-rs/mios-gate/src/negative_coverage.rs). That code PASSes with "0 dispatched check(s)
  all covered" when `98-drift-checks.sh` is empty. The fix is to fail when `dispatched.is_empty()`.
  It needs a lane that owns mios-gate. In this container the check FAILs anyway, because the
  binary is not installed.

## Next action

The coordinator reviews the diff, then commits it under normal gates.
