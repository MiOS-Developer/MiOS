# Lane receipt: template-violations

- Base: origin/main 7d5727d57038d8160b50e9f934ded6493ddcaebe
- Worktree: /home/user/wt/template-violations (branch claude/wf3-template-violations), uncommitted
- Status: fix complete and verified; one scope excursion needs coordinator acceptance (below)

## DoD

1. `MIOS_STRICT=1 MIOS_THEME_ROOT=$PWD MIOS_TOML_ROOT=$PWD python3 usr/libexec/mios/check-template-conformance --root $PWD`
   reports only `tools/native/mios-gen/tests/k3s_node_ip.rs` and
   `usr/lib/systemd/system/mios-k3s-cluster-config.service` (owned by another thread, left alone).
2. Removing any one fix raises the count and names the file.
3. `mios-unit-gen --check` stays at 299/299 faithful (no hand-edited projection output).
4. No runtime change: no WantedBy/RequiredBy/Alias added, no unit enabled.

## Scope excursion: usr/share/mios/mios.toml

All nine units are projections of `[units.*]` in `usr/share/mios/mios.toml`;
`mios-unit-gen --check` fails a hand edit of the unit files (measured: editing
only the SSOT, or only a unit file, gives `1 drifted` / `DRIFTED <unit>`). So the
fix is 16 added lines in mios.toml, then `mios-unit-gen --write`, which rewrote
exactly these nine unit files. mios.toml is NOT in this lane's owned_paths. The
k3s thread will likely edit `[units."mios-k3s-cluster-config.service"]` in the same
file (different hunk).

## What changed (SSOT)

- `[Install]` (four units missing it): a comment-only `[units."<u>".Install]` table,
  rendered as `# No WantedBy: <how it starts>` + an empty `[Install]` header.
  An empty [Install] is the same "no installation config" to systemd as no section,
  so enablement and runtime are unchanged. The template's only other route,
  `[templates.systemd-unit.install_exemptions]`, requires an operator `Ruling <id>`
  that none of these units has; none was invented.
  - mios-mesh-lanes.service: started by mios-mesh-lanes.timer (WantedBy=timers.target)
  - mios-agent-share-config.service: Requires= of mios-agent-share.service; preset `disable`
  - mios-operator-identity.service: Requires= of the operator services; preset `disable`
  - mios-gdm-remote.service: started by mios-rdp gnome, never enabled; preset `disable`
- AI-hint headers (five units): a `comment = "# AI-hint: ...\n# AI-related: ..."`
  key in each `.Unit` table, the repo convention used by other `[units.*]` entries:
  mios-llm-distributed.service, mios-primary-inference-proof.{service,timer},
  mios-shared-inference-proof.{service,timer}.

## Measured

- Before: `checked=3483 unconforming=11`.
- After: `checked=3483 unconforming=2` (the two k3s files). Native twin
  `mios-template-conform` agrees (same two files, rc=1 because ceiling 0).
- Negative 1: removed `[Install]` from mios-mesh-lanes.service -> `unconforming=3`, names it;
  unit-gen `--check` also reports it DRIFTED. Restored.
- Negative 2: removed the hint from mios-shared-inference-proof.timer -> `unconforming=3`. Restored.
- Negative 3 (SSOT): removed the agent-share-config Install table, `--write` ->
  `unconforming=3`, names mios-agent-share-config.service. Restored; diff byte-identical to before.
- `mios-unit-gen --check`: 299 faithful, 0 drifted.
- `check-ssot.py unit-projection` rc=0, `toml-integrity` rc=0.
- `drift-checks.py`: header-integrity, ai-manifest, unit-security, template-self-conformance,
  projection-registry, drift-projection (with MIOS_MIOSD_BIN set) rc=0.
  unit-dependency-closure and preset-roster-complete rc=1 with output identical to main (pre-existing).
- `systemd-analyze verify` on the nine units: no finding on them (only pre-existing warnings
  from other files: system.slice.d OOMScoreAdjust, mios-agent-pipe.socket, mios-open-terminal).

## Not run / failed for environment

- tests/test-unit-boot-order.py: setUpClass needs `rpm` (not on this host); error is environmental.
- drift-checks docs-ratchet: needs mios-gate built; not measured. legibility-ratchet rc=1 on
  counts this change does not touch (tracked_files, tooling_python_lines).

## Next action

Coordinator: accept or reject the mios.toml excursion, then adopt through normal gates.
