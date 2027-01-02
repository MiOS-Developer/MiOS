<!-- AI-hint: Startup steps of the in-place Debian development profile and what they must leave alone. -->
# MiOS Debian development startup

Use the existing isolated checkouts; do not create another worktree or task.
Preserve existing UID/home, secrets, proxy, CA and network settings. Do not
run wholesale root-overlay, production OS, fleet, Tailscale or autonomous startup.

Run:

```bash
bash /workspace/MiOS/.devcontainer/cloud-shell/inplace-debian/resume.sh
bash /workspace/MiOS/.devcontainer/cloud-shell/inplace-debian/verify.sh
```

The required setup source and dependency prefix must already be present.
Resume owns only its recorded loopback services and fails on unrelated port
collisions. No persistent MCP HTTP service is started: HTTP is checked in a
private ephemeral fixture and stopped; stdio MCP remains available on demand.

If setup is absent, stop and report the missing reviewed source or prerequisite;
do not substitute a distro/image, invent readiness, read credentials, alter
managed settings, or publish. Tailnet and fresh-task gates require separate
verification; the setup does not configure or inspect the managed secret.
