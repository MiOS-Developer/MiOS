<!-- AI-hint: Mutation audit of the drift gate heredocs (task 2391): which checks turn red under a deliberate edit, and the follow-up for the remaining check_* subcommands. -->
<!-- AI-related: automation/98-drift-checks.sh, tools/drift-checks.py, tests/test-task-2391-audit-remaining-gate-heredocs.py -->
# Gate heredoc mutation audit (task 2391)

Row premise (53 heredocs, 2340 lines) is stale: c315d40f6 moved the gate's Python into
`tools/drift-checks.py`; `automation/98-drift-checks.sh` now holds two `<<'PY'` heredocs.
Each verdict below was produced by editing a scratch copy of the tree and running the check
(`tests/test-task-2391-audit-remaining-gate-heredocs.py`).

| Check | Heredoc | Verdict | Edit that turned it red |
|---|---|---|---|
| check_deploy_plane | ventoy.json auto_install binding | RED-CONFIRMED | rename key `auto_install`; point every kickstart template elsewhere; append `{` (unparseable). Weak spot: basenames in a set, so breaking one of the two duplicate entries per ISO stays green (pinned in test, no follow-up: both entries are the same ISO under two search roots). |
| check_oci_archive_path | `[field.data_partition].image_archive` present | RED-CONFIRMED | delete the key; set it to `""` |

The remaining ~250 `check_*` functions dispatch to `tools/drift-checks.py` subcommands and the native
`mios-drift-runner`; auditing those is a separate task (follow-up proposed: one mutation per subcommand).
