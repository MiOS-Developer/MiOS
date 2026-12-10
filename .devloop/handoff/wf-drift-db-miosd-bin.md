# wf-drift-db-miosd-bin -- lane receipt

## Definition of Done (written before code)

- `check_drift_projection` passes on a fresh checkout with no `src/mios-rs/target/` and no
  installed `/usr/libexec/mios/miosd`, when run by a miosd built elsewhere
  (`CARGO_TARGET_DIR` outside the worktree).
- The cleared-environment HARNESS receives `MIOS_MIOSD_BIN`: an explicit operator value from
  miosd's own environment wins; otherwise the running miosd (`std::env::current_exe()`).
- Positive: `<out-of-tree miosd> drift-check --only check_drift_projection` against the fresh
  worktree root -> PASS.
- Negative: with the pass-through removed, the same command fails with
  "seeding the in-memory database failed".
- `cargo test -p miosd drift::db` passes.
- Owned paths only: `src/mios-rs/miosd/src/drift/db.rs` (+ this receipt). No git add/commit/push.

## Result (measured 2026-12-10)

Base: origin/claude/project-thread-guxq01 @ 34e65f467; worktree /home/user/wt/drift-db-miosd-bin,
branch claude/wf2-drift-db-miosd-bin (uncommitted). Change: `projection()` in
`src/mios-rs/miosd/src/drift/db.rs` sets `MIOS_MIOSD_BIN` on the cleared-env harness (explicit
parent value wins, else `std::env::current_exe()`). `seed-db-config.py` unchanged.

- Fresh tree: no `src/mios-rs/target/`, no `/usr/libexec/mios/miosd`; miosd built to
  `/home/user/wt/.target/drift-db-miosd-bin` (x86_64-unknown-linux-gnu, debug).
- Positive: `env -u MIOS_MIOSD_BIN <miosd> drift-check --only check_drift_projection --root <wt>`
  -> `PASS ... (184 config_kv scopes, 9 routing domains, 132 verbs): 325 subject(s)`, exit 0.
- Negative (pass-through replaced by `let _ = bin;`, rebuilt): `FAIL ... seed-db-config.py:
  seeding the in-memory database failed (diagnostic values withheld)`, exit 1. Restored, rebuilt,
  positive re-run PASS.
- `cargo test -p miosd drift::db`: 5 passed, 0 failed (lib and bin targets).
- Not run: full drift-check suite, clippy, release build. `cargo fmt --check` reports a
  pre-existing diff in miosd/src/main.rs only (not touched here).
- Next: coordinator review and adoption.
