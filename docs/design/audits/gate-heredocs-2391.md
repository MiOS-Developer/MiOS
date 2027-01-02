<!-- AI-hint: Mutation audit of the drift gate heredocs (task 2391): which checks turn red under a deliberate edit, and the follow-up for the remaining check_* subcommands. -->
<!-- AI-related: automation/98-drift-checks.sh, tools/drift-checks.py, src/mios-rs/mios-tests/src/repo_checks/faults/media_and_installers.rs, src/mios-rs/miosd/src/drift/deploy.rs -->
# Gate heredoc mutation audit (task 2391)

Row premise (53 heredocs, 2340 lines) is stale: c315d40f6 moved the gate's Python into
`tools/drift-checks.py`; `automation/98-drift-checks.sh` now holds two `<<'PY'` heredocs.
Each verdict below was produced by editing a scratch copy of the tree and running the check
(now rows of `src/mios-rs/mios-tests/src/repo_checks/faults/media_and_installers.rs` and `src/mios-rs/miosd/src/drift/deploy.rs`).

| Check | Heredoc | Verdict | Edit that turned it red |
|---|---|---|---|

The remaining ~250 `check_*` functions dispatch to `tools/drift-checks.py` subcommands and the native
`mios-drift-runner`; auditing those is a separate task (follow-up proposed: one mutation per subcommand).
