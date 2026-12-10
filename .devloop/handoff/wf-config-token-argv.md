# wf-config-token-argv (lane receipt, uncommitted)

Base: origin/main 8bdb5a6. Branch: claude/wf-config-token-argv. Owned: usr/libexec/mios/mios-configurator-launch, tests/test-portal-settings.py.

- miosd gets `--token-file "$TOKEN_FILE"` (0600); curl probes with `X-Portal-Token` from a config on stdin (`curl -K -`), so the token is on no argv.
- TOKEN_DIR is created `mkdir -m 0700`; a symlink, non-directory, foreign-owned or non-0700 dir is refused (exit 1, no token file).
- `$RANDOM` fallback removed: openssl, then /dev/urandom, else exit 1. Launcher 117 -> 116 lines.
- Tests: TheLauncherKeepsTheTokenOffArgv (recorder curl/miosd); 32/32 pass. Negatives: `--token "$TOKEN"` fails naming miosd; `?token=${TOKEN}` on probe fails naming curl; old `chmod || true` dir handling fails both refusal cases (root ran the uid-65534 case); `$RANDOM` fails.
- Residual (documented, out of scope): the browser hand-off URL still carries `?token=`.
- Unverified: a live miosd e2e (the local debug miosd exits on unset MIOS_PORTAL_CONFIG_MAX_BODY_BYTES); header auth checked by reading lib.rs is_authenticated (x-portal-token) and real curl against a stub server.
Next: coordinator review and adopt.
