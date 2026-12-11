# Lane receipt: negcov-bash-checks

- Base: origin/main 771548465489046dfb224a6fae8c32418e84c5fe; branch claude/wf5-negcov-bash-checks (uncommitted, worktree /home/user/wt/negcov-bash-checks)
- Owned path changed: tests/drift-gate-negatives.sh (+78 lines, nothing removed)

## Change
- `_neg_scratch_copy` / `_neg_scratch_gate`: copy only what a check reads into a mktemp root and run the real
  automation/98-drift-checks.sh against it (MIOS_DRIFT_CHECK_ROOT=<scratch>). The real tree is never written.
- `test_portal_home_bundle`: green on the unplanted copy, then red naming the file for (1) a hand edit to
  usr/share/mios/portal/home.js, (2) a hand edit to usr/share/mios/configurator/mios.html, (3) node absent from
  PATH under MIOS_DRIFT_REQUIRE_TOOLS=1; green again after restore. Dies (not skips) when node is missing.
- `test_remote_projections`: green on the copy (mios.toml + usr/lib/firewalld/services), red naming
  `stream-firewall` and `mios-sunshine.xml is stale` after a hand edit to that service; green after restore.
  Dies when native mios-gen is not built.
- Both registered in main().

## Controls (run)
- Positive: `mios-gate negative-coverage --root .` -> "249 dispatched check(s) all covered ... (52 exempt)", rc 0;
  without the change it lists exactly check_portal_home_bundle and check_remote_projections.
  `bash automation/98-drift-checks.sh check_negative_test_coverage` -> verified, rc 0.
  `bash tests/drift-gate-negatives.sh test_portal_home_bundle` rc 0; `... test_remote_projections` rc 0
  (MIOS_NATIVE_BIN_DIR=shared debug target). git status after each: only the test file modified.
- Negative (scratch copy of automation/ + tests/, rest symlinked): check_portal_home_bundle made always-pass ->
  test fails; node-missing violation turned into a skip -> test fails on step (3); check_remote_projections made
  always-pass -> test fails; its stream-firewall --check step replaced -> test fails.

## Not run
- `miosd drift-check --only check_negative_test_coverage` (miosd not built; mios-gate negative-coverage and the
  bash check were run instead). Full drift-gate-negatives.sh suite not run. shellcheck not installed here.
