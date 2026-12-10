# wf-secret-keys-redact (task_01M789ZS9RECVHS2BVGMJF60K5)

Base: 8bdb5a6 (origin/main). Branch claude/wf-secret-keys-redact, worktree /home/user/wt/secret-keys-redact.
Status: uncommitted. The worker did not stage, commit or push anything.

## Changed (owned paths only)
- usr/lib/mios/mios_toml.py: secret_projection(data) reads [security.secret_keys].keys and returns two sets: the listed names plus every walked leaf whose canonical name or an alias is listed, with all of that leaf's spellings. redact_toml_text() fails closed. --emit=shell filters with it. New --redact-toml=PATH refuses when the list cannot be resolved.
- tools/native/mios-resolver/src/names.rs: names::secret_projection (the Rust twin).
- tools/native/mios-resolver/src/emit.rs: emit_shell drops secret names from its exports and from the referenced-name passthrough. emit_login_shell drops them as well.
- usr/libexec/mios/seed-db-config.py: secret_paths() is lexical (canonical names only), because the miosd DB round-trip harness stubs out mios_toml. without_secrets() and config_kv_rows() use it, and system_config uses the same filtered copy.
- usr/libexec/mios/system-sync-env.sh: --show-source sends each layer through mios_toml --redact-toml and prints "# <redacted: layer withheld>" if that fails. The file stays at 213 lines.
- Tests: TestSeedNoSecret in test_mios_firstboot_seeders.py (includes a parity check that the seeder's paths equal mios_toml's), TestLoginShellCarriesNoCredential in tests/test-credential-ssot.py, and inline Rust tests in names.rs and emit.rs.

## Controls
- Positive (the lane's command): passes. Seeders 29 OK. Credential tests 152 OK (14 skipped). Grep count 0. mios-resolver 141 tests pass. bash -n OK.
- Negative, run in a scratch copy:
  - (a) Seeder filter removed: fails with "config_kv seeds the secret identity.default_password".
  - (b) Python filter removed: grep count 2, and the test reports MIOS_DEFAULT_PASSWORD and MIOS_IDENTITY_DEFAULT_PASSWORD.
  - (c) Rust filter removed: fails with "emit_shell leaked MIOS_IDENTITY_DEFAULT_PASSWORD".
  - (d) MIOS_TTYD_AUTH_PASS removed from the list: ttyd.auth_pass is no longer filtered by the projection, the seeder or --show-source.

## Open / next action
- The miosd drift DB round-trip gate (src/mios-rs/miosd/src/drift/db.rs `projection`) is not owned by this lane. It will now report identity.default_password, identity.admin_password, portal.password and ttyd.auth_pass as "not lossless through config_kv". The gate needs to exempt secret_keys-projected paths. This was found by replaying its HARNESS against a stub miosd; miosd itself was not built or run.
- Paths that appear only in [security.secret_keys].paths and project to no listed key are not filtered by this lane. They include pgvector.pass, auth.*, field.sysrescue.wipe_passphrase and portal.secret. For example, MIOS_FIELD_SYSRESCUE_WIPE_PASSPHRASE is still exported.
- `miosd resolve --shell` (the fallback tier in userenv.sh) and `--emit=json` were not changed.
