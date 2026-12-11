# wf-gate-negcov-empty receipt

- Base: origin/main 7ce3ae9e5610439daed6a6e03e702a52a053f87f, branch claude/wf4-gate-negcov-empty (uncommitted).
- Owned path changed: src/mios-rs/mios-gate/src/negative_coverage.rs (+88, fix + 3 unit tests).
- Fix: before the coverage comparison, FAIL (ok=false) when 98-drift-checks.sh is empty, when
  drift-gate-negatives.sh is empty, or when the dispatched check_* set from main() is empty; each
  cause is a named finding. Summary: "0 dispatched check(s): nothing to compare, refusing a vacuous pass".

## Controls (measured)
- Baseline main: zero-byte tree -> rc=0 "0 dispatched check(s) all covered" (the bug reproduced).
- Positive: zero-byte tree -> rc=1 with 3 named findings; real tree -> rc=1, finding text identical to
  main (check_portal_home_bundle, check_remote_projections uncovered; not fixed or exempted).
  Unit tests negative_coverage::tests::{zero_byte_tree_fails_naming_why,
  empty_dispatch_set_fails_even_with_nonempty_files, covered_dispatch_still_passes} pass;
  tests/negative_coverage.rs 4/4 pass; all other integration test binaries pass.
- Negative: fix block removed (tests kept) -> zero-byte tree rc=0 again, and the two empty-case unit
  tests FAIL. Restored; diff holds only this fix.
- Pre-existing, unrelated: powershell::tests x2 and shell_lint::tests x1 fail with and without the
  fix (pwsh and shellcheck absent on this host). Not run or fixed here.

## Next action
Coordinator reviews and adopts; no git add/commit/push done by the lane.
