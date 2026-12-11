# wf-db-seed-coverage receipt

- Lane: db-seed-coverage
- Worktree: /home/user/wt/db-seed-coverage (base HEAD 7ce3ae9e5, uncommitted; no git add/commit/push)
- Owned paths changed: usr/libexec/mios/seed-db-config.py, usr/libexec/mios/test_mios_firstboot_seeders.py
- materialize-config-toml.py: not changed (round trip passed without it)

## Change
`_CANONICAL_SECTIONS` in seed-db-config.py gains `shared_login`, `k3s`, `ide`
(SSOT sections that never reached config_kv). Test `TestSeedSectionCoverage`
(positive on the repo SSOT, negative with `ide` dropped) added.

## DoD and evidence
miosd built from this worktree (CARGO_TARGET_DIR=/home/user/wt/.target/shared,
target x86_64-unknown-linux-gnu, debug=0, incremental=0; build 39.5s, exit 0).

Positive:
- `miosd drift-check --root <wt> --only check_db_seed_coverage` -> PASS, exit 0
  (187 allowlisted, seeded by name: packages, routing, security, verbs; 189 subjects)
- `miosd drift-check --root <wt> --only check_drift_projection` -> PASS, exit 0
  (DB->TOML round trip lossless: 187 config_kv scopes, 9 routing domains, 132 verbs; 328 subjects)
- `python3 -m pytest usr/libexec/mios/test_mios_firstboot_seeders.py` -> 31 passed, 15 subtests passed

Negative (planted, then restored byte-identical, cmp OK):
- `ide` removed from the allowlist -> check_db_seed_coverage FAIL, exit 1:
  `usr/share/mios/mios.toml:5470: section [ide] is not handled by usr/libexec/mios/seed-db-config.py`
- Base (HEAD) seed-db-config.py -> FAIL naming [shared_login], [k3s], [ide]
- After restore: check_db_seed_coverage PASS, exit 0

## Not run
- Full `miosd drift-check` (all checks), `just drift-gate`, image build. Only the two named checks were run.
- The projection double is in-memory (miosd harness); no live PostgreSQL.

## Next action
Coordinator: review the 2-file diff and adopt through the normal gates.
