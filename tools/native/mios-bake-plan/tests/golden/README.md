<!-- AI-hint: Provenance and intent for the retired Python bake-plan output goldens used by the native parity test. -->
# Bake-plan parity oracle

The `.list` files are byte-for-byte output from the former
`tools/generate-bake-plan.py` run against the committed `usr/share/mios/mios.toml`
`[build.bake]` section. The test adds one synthetic container reference for
each non-localhost core image, so the retired Python planner can produce a
complete plan without restoring the old build tree. The Python generator was
retired in commit `7b2fa67f7c`; these files preserve its output as a reviewable
golden.

The positive test requires the Rust binary to match all three files. The
negative test clears `firstboot_tokens` only in the Rust fixture, checks that
the native plan changes, and requires the comparison against the Python golden
to report drift.

`04-extra.list` was refreshed by hand on 2026-12-21 when `[build.bake].core`
pinned `guacamole` and `guacd` to `1.6.0` (previously `latest`); no other line
changed.

`04-extra.list` and `firstboot.list` were refreshed on 2027-01-01: since commit
`4ab473f33` the image build bakes `mios-micro`, so it is no longer pulled on first
boot. No other line changed.
