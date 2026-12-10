# wf-law16-fail-closed -- lane receipt

Base: origin/claude/project-thread-guxq01 @ 34e65f467. Branch claude/wf2-law16-fail-closed (uncommitted).
Owned: usr/libexec/mios/check-template-conformance, automation/98-drift-checks.sh, tests/drift-gate-negatives.sh.

## DoD
- Missing usr/libexec/mios/mios-ai-tag under the tree named by --root exits non-zero when CI (truthy),
  MIOS_DRIFT_REQUIRE_TOOLS=1 or MIOS_STRICT (truthy) is set; exits 0 with a warning only otherwise.
- The tagger is looked up under --root (it was looked up under the script's own ROOT, so --root at a
  scratch tree could not exercise the path).
- check_template_conformance passes MIOS_STRICT=1. Strictness rides env, not argv, because the native
  twin mios-template-conform rejects unknown arguments.
- tests/drift-gate-negatives.sh test_template_conformance_fail_closed: strict/CI/require-tools -> non-zero;
  interactive -> 0. Must fail against the base tool.

## Measured
- negative test with fix: rc=0; with base tool swapped back: rc=1
  ("passed with no tagger under MIOS_STRICT=1"); restored: rc=0.
- direct: MIOS_STRICT=1 / CI=true / MIOS_DRIFT_REQUIRE_TOOLS=1 --root <scratch> -> rc=1; unset or CI=false -> rc=0.
- POSITIVE NOT MET: strict run on the real tree exits 1, "11 unconforming files exceeds ceiling 0".
  Pre-existing: base tool output is byte-identical (rc=1); the native binary (built at
  /home/user/wt/.target/law16) reports the same 11. Files are outside this lane's owned paths.
- check_pipefail_grep_lint rc=0, check_no_silent_tool_skips rc=0. check_negatives_are_effective rc=1 on
  base and branch alike (test_keybind_collisions, test_memory_poisoning_scan, test_portal_product);
  the new test is not listed.
- shell_lines: +16 (15 test, 1 gate). Ratchet already over on base (65269/62131).

## Next
Fix or grandfather the 11 unconforming files (owner: whoever added those units / k3s_node_ip.rs),
then rerun `bash automation/98-drift-checks.sh check_template_conformance`.
