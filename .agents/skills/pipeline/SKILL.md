---
name: pipeline
description: Run the sequential MiOS CI/CD pipeline - environment checks, SSOT integrity, standing mios-gate audits, unit tests with two-sided controls, credential audits, projection sync and the artifacting cycle. Use for /pipeline, a gate audit, or before committing MiOS changes.
---

# MiOS pipeline (AGY)

Sequential verification and build cycle for agents in MiOS CI/CD. The
`mios-cicd` plugin rules (`.agents/plugins/mios-cicd/rules/AGENTS.md`) apply
while it runs. Run every step from the repository root.

## Step 1: Pre-flight environment
- Confirm the container or host tools: `bootc`, `podman`, `systemd`, `rustc`, `cargo`.
- Confirm `MIOS_AI_ENDPOINT` is reachable and OpenAI-API compliant.
- Confirm a Linux keyring (`gnome-keyring` or `secret-tool`) for credential retrieval.

## Step 2: SSOT integrity and phase registry
```bash
python3 -c "import tomllib; tomllib.load(open('usr/share/mios/mios.toml', 'rb'))"
src/mios-rs/target/debug/mios-gate phase-registry --root /workspaces/MiOS
src/mios-rs/target/debug/mios-gate ratchet-direction --root /workspaces/MiOS
```

## Step 3: Tests and regressions
```bash
bash tools/lib/native.sh mios-gate ci-suites.py --check
python3 tests/<test-name>.py        # each affected test
```
Run targeted tier 1 tests for the changed domains. Every change needs two
sided controls: the positive control passes, and a planted negative control
fails for the expected reason.

## Step 4: Security and credentials audit
```bash
src/mios-rs/target/debug/mios-gate credential-literals --root /workspaces/MiOS
src/mios-rs/target/debug/mios-gate version-literals-ssot --root /workspaces/MiOS
src/mios-rs/target/debug/mios-gate signature-policy --root /workspaces/MiOS
```
Zero credential literals in system units and scripts.

## Step 5: Projection sync
```bash
bash ./tools/sync-generated.sh
git diff --exit-code
git status --porcelain
```
No unsynchronized or unstaged projection diffs may remain.

## Step 6: Artifacting (release cycles)
For a release, continue with the `artifacting` skill
(`.agents/skills/artifacting/SKILL.md`): UKI kargs, SBOM and signature
policy, manpage and globals projections, test receipts and ledger entries.
