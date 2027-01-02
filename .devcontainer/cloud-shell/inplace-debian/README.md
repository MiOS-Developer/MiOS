<!-- AI-hint: Scoped MiOS development setup on a managed Debian 13 shell: prerequisites, steps and limits. -->
# Scoped MiOS development on the managed Debian shell

This source profile packages the setup verified in the existing Codex Cloud
task. It is a development overlay in the ordinary Debian 13 shell, not a
Fedora/bootc conversion, a nested image or a fleet deployment.

Prerequisites: the existing UID 1000 on amd64 Debian 13; 16 GiB free workspace
safety reserve; default host Git/curl/tar/dpkg-deb/GPG, uv/Python, Node/npm,
compiler/make/pkgconf, system CA and Debian archive keyring; package access
through the existing approved routes. Missing prerequisites fail closed.

## Setup field

`setup-field.sh` is the exact non-secret Bash Install field content. It checks
this reviewed bundle, builds and registers the scoped development tools, then
runs `verify.sh`. It requires this directory AND the matching caller fix in
the selected checkout. `source-checksums.json` guards the source/lock inputs.

This source delta must be present in the repository revision used by a fresh
task before that field can work. The base checkout alone does not have these
files. No merge, push, environment settings apply, publication or genuinely
fresh task has been performed or claimed by creating this package.

`start-field.md` is the exact proposed Start instructions. Neither file reads,
copies, creates or changes the managed Tailscale secret or any settings binding.
They do not enroll Tailnet nodes. Existing proxy/CA settings are inherited.

## Installed scope and verification

The prefix is `/workspace/mios-inplace-dev`. Source libraries/SSOT/assets are
linked into its overlay; host `/usr`, `/etc`, `/var`, PAM, sudo, identity, DNS
and Tailscale are not overlaid. No-clobber command launchers are registered in
the existing user's `~/.local/bin`; conflicts stop setup. Account name is derived
from UID 1000; the account/home are never renamed.

The setup builds the two native workspaces with locked inputs, validates
vendored tmux-mcp, installs constrained/frozen Python packages and signed Debian
tmux dependencies in the prefix, verifies the code-server release asset, applies
MiOS IDE CSS/settings, and installs the integrity-locked OpenCode platform binary
without npm lifecycle scripts. No private config, runtime PID record, venv,
download cache, binary, password or secret file is part of this source package.

`verify.sh` runs source-bundle and rollback fixtures; 19 targeted socket-owner,
authorization and session-isolation tests; IDE/gateway loopback health; private
stdio and actual HTTP MCP terminal tests; and protected-state verification.
The HTTP fixture stops in `finally` and never persists its terminal capability.

Agent-pipe uses lifespan-off mode: no autonomous startup or inference is
claimed. The API and IDE bind only to loopback. Resume checks boot ID/PID/start
time before reusing its own process receipts and refuses unrelated listeners.
Other harness CLIs/extensions, production services, models/database/Portal
login, some legacy hardcoded FHS dispatcher verbs, and Windows wallpaper are
outside the verified compatible profile. Use direct registered native helpers.

## Source-only checks and rollback

```bash
MIOS_CASE='Debian bundle' cargo test --manifest-path src/mios-rs/Cargo.toml -p mios-tests cloud
bash .devcontainer/cloud-shell/inplace-debian/verify.sh
```

The Rust test cases use temporary prefixes and no services/network/home writes.
Negative controls prove no-clobber conflicts, symlink-ancestor rejection and
retention of user-modified files during rollback.

```bash
bash .devcontainer/cloud-shell/inplace-debian/rollback.sh
```

Rollback stops only recorded owned development services and removes only
recorded links/unchanged generated helper files. Modified files and namespaced
dependencies/evidence are retained for recovery. It never deletes checkouts or
restores/changes system identity or network files.

Live ownership uses sock_diag first and kernel thread-local procfs as a strict
fallback. Root is never inferred without its socket cgroup; headers confer no
identity. No authorization policy or negative assertion is relaxed here.
