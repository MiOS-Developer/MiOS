# MiOS-Developer/MiOS branch census (against main ac3ccbbdd)

This is the deliverable for task branch-census-mios, requested by the ADR-0029 lease holder ("Local browser handoff") on 2026-11-29. The Monitor session (session_017g2qyj8rXchTBmgqZ34Jun) produced it. It is read-only: it pushed nothing to main and merged nothing.

## Method

- **Snapshot:** all 285 remote heads, fetched at about 19:00Z on 2026-11-29 into `refs/census/*`. Main is `ac3ccbbddf7b921ce77a7f327201a2f8adb80799`, with full history (5922 commits).
- **(a) already in main:** the tip is an ancestor of main, or `git cherry` finds every commit patch-equivalent to one in main.
- **(b) covered by an open PR:** the branch is the head of #115–#128, or all its unique commits are in one of those heads. #64 comes from the fork example-contributor/MiOS and has no branch here.
- **(c) superseded:** one of these holds:
  - `git merge-tree` into main changes nothing;
  - at least 95% of its added non-generated lines already exist in main;
  - at least 80% of its missing lines are in paths main removed or renamed (for example `tools/native/mios-tamagotchi`, which became `tools/native/mios-mons` in f037beabd on 2026-11-11);
  - it is a verification plant or control branch (deliberate defects; never port);
  - it only changes generated files.
- **(c?) probably superseded:** 80–95% of its added lines are in main, or its PR was closed unmerged. Review the residue before dropping it.
- **(d) needs a porting decision:** under 80% is in main, and nothing above explains the rest.
- **Generated files are excluded from the line counts:** `manual-corpus.tsv`, `ROADMAP.md`, the manifests, `ai/v1/metadata.json`, `Cargo.lock`, the names registries and `*/generated/*`. The combined merge re-renders them.
- **Area flags** come from changed paths: ai-tools (agent-pipe, gateway, hermes, mcp), portal, remote-access (rdp, vnc, guacamole, grd, sunshine, selkies), headless (headless, blade), tmux-os, ports-firewall (firewall, portproxy, `[ports]` in mios.toml).
- **Limits:**
  - The line-containment test is a proxy. A branch whose lines exist in main but in a different context is counted as covered.
  - (d) means "not shown to be in main", not "must port". Main may have deliberately rewritten that area since.
  - No branch was built or tested.

## Summary

| class | count |
|---|---:|
| (a) already in main | 95 |
| (b) covered by open PR #115–#128 | 14 |
| (c) superseded | 132 |
| (c?) probably superseded, review residue | 28 |
| (d) needs a porting decision | 16 |
| total | 285 |

Created after this snapshot, so not classified: the coordination deliverable branches `claude/coord-branch-census-bootstrap-20261129`, `claude/coord-day0-build-audit-20261129`, `claude/coord-day0-sanitize-audit-20261129` and `claude/coord-dayN-loops-roadmap-20261129`.

## Overlap with the combined work

These are branches not already in main that touch the combined merge's areas: AI tool use, Portal, remote access, headless, tmux-os, and ports and firewall.

| branch | class | areas | note |
|---|---|---|---|
| `claude/code-session-lryqdr` | d | ai-tools | only 0.17 of 171 added lines in main; would change 14 files; 6 conflicted |
| `claude/mios-blade-access` | c | headless | temporary operator helper and brief; the operator approved deleting it (12:50Z); superseded by the combined he |
| `cloud-session-mios-dev-degrades-open` | c? | ai-tools | 0.89 already in main; 17 residual lines to review |
| `fedora-release-follows-base` | c? | ai-tools | PR #80 closed-unmerged; would still change 9 files, 7 conflicts |
| `fix/preexisting-suites-from-70` | c? | ai-tools | PR #75 closed-unmerged; would still change 6 files, 3 conflicts |
| `goal/chrony-phc` | d | ai-tools | only 0.12 of 329 added lines in main; would change 14 files; 8 conflicted |
| `goal/ci-nongame` | c | ai-tools | 1.00 of its added lines are already in main (integrated by other commits) |
| `goal/suites` | c | ai-tools | 1.00 of its added lines are already in main (integrated by other commits) |
| `lane/rdp-nscodec` | d | remote-access | only 0.60 of 15 added lines in main; would change 3 files; 3 conflicted |
| `mios-ci-fixture-cleanup-wip` | d | remote-access | only 0.00 of 4 added lines in main; would change 2 files; 2 conflicted |
| `mios-ci-source-review` | c | ai-tools,headless | 0.99 of its added lines are already in main (integrated by other commits) |
| `mios-ci-source-review-wip` | c | ai-tools,headless | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756` | c | ai-tools,headless | 0.97 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-desktop` | c | ai-tools | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-gates` | c | ai-tools | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-portal` | c | ai-tools,portal | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-services` | c? | ai-tools,headless | 0.94 already in main; 5 residual lines to review |
| `mios-ci3756-system` | c | ai-tools | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-cloud-handoff` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-day0-gateway-safety-wip` | c? | ai-tools | 0.93 already in main; 66 residual lines to review |
| `mios-day0-model-safety-wip` | c | ai-tools | 0.96 of its added lines are already in main (integrated by other commits) |
| `mios-day0-probe-safety-wip` | c? | ai-tools | 0.91 already in main; 68 residual lines to review |
| `mios-gui-shell-unify` | c | ai-tools | 0.97 of its added lines are already in main (integrated by other commits) |
| `mios-http-error-fixture` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-app-isolation` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-app-verb-guard` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-cursor-flick` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-focus-gesture` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-camera-follow` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-camera-settings` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-controller-form` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-controller-policy` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-input-completion` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-menu-geometry` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-menu-navigation` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-nested-controller-return` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-portal-array-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-array-guard-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-array-safety` | c | ai-tools,portal | 0.99 of its added lines are already in main (integrated by other commits) |
| `mios-portal-delta-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-diagnostic-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-error-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-integrated-review` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-portal-marker-safety` | c | ai-tools,portal | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-portal-marker-safety-wip` | c | ai-tools,portal | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-portal-native-array-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-delta-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-diagnostic-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-mode-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-review` | c | ai-tools,portal | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-portal-native-temporary-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-opaque-type-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-type-control` | c | ai-tools,portal | verification plant/control branch (deliberate defect or control run); never port |
| `mios-rdp-camera-v4l2` | c? | remote-access | 0.92 already in main; 88 residual lines to review |
| `mios-rdp-refinement-lint-wip` | c? | remote-access | 0.85 already in main; 4 residual lines to review |
| `mios-rdp-refinement-src-wip` | c | remote-access | 0.95 of its added lines are already in main (integrated by other commits) |
| `mios-remount-umask-guard` | c | tmux-os | 0.96 of its added lines are already in main (integrated by other commits) |
| `mios-roadmap-units-wip` | d | ai-tools,ports-firewall | only 0.24 of 4062 added lines in main; would change 30 files; 8 conflicted |
| `mios-terminal-pointer-rows-wip` | c | tmux-os | 0.99 of its added lines are already in main (integrated by other commits) |
| `mios-tmuxos-live-fix` | c? | tmux-os | 0.84 already in main; 14 residual lines to review |
| `mios-ui-margin-unify` | c | ai-tools | 1.00 of its added lines are already in main (integrated by other commits) |

Flagged from commit subjects rather than paths:
- `mios-ci-consumer-closure` (c?): "close Portal consumer and inference image dependencies".
- `claude/mios-blade-access` (c): the temporary Blade sshd helper and headless brief. The operator approved deleting it, but this session's proxy cuts off the delete push.

## (d) Needs a porting decision

### `claude/code-session-lryqdr` @ `90481f09d8fa` (2026-11-29)

- **Ahead of main / unique:** 3 / 2. Unique commits: d5801f011 90481f09d
- **What it does:** Post-merge commits after #65: a handoff note on image publication and visibility, a guard for the devcontainer base-image ref, and why Codespaces fail. Files: `.devloop/handoff/mios-codespace-image-ref.md`, `tools/ci-suites.py`, `tests/test-code-server-bake.py`.
- **Measured:** only 0.17 of 171 added lines in main; would change 14 files; 6 conflicted. Missing non-generated lines: 142. Top paths: .devloop/handoff/mios-codespace-image-ref.md(68);tools/ci-suites.py(35);tests/test-code-server-bake.py(28);usr/share/mios/mios.toml(7)
- **Areas:** ai-tools
- **PR:** #65 merged

### `goal/chrony-phc` @ `3991c446c61c` (2026-11-05)

- **Ahead of main / unique:** 1 / 1. Unique commits: 3991c446c
- **What it does:** Time: stop baking a PHC refclock; trust only Hyper-V's clock at runtime. Files: `usr/libexec/mios/mios-chrony-ptp-dropin`, `tests/test-ptp-time.py`, `automation/98-drift-checks.sh`.
- **Measured:** only 0.12 of 329 added lines in main; would change 14 files; 8 conflicted. Missing non-generated lines: 288. Top paths: tests/test-ptp-time.py(134);automation/98-drift-checks.sh(39);usr/libexec/mios/mios-chrony-ptp-dropin(38);src/mios-rs/miosd/tests/integration.rs(35)
- **Areas:** ai-tools

### `lane/rdp-nscodec` @ `c4767f8f2ced` (2026-10-23)

- **Ahead of main / unique:** 1 / 1. Unique commits: c4767f8f2
- **What it does:** Native RDP: advertise NSCodec for clients without AVC420 (the iOS and macOS Windows App). Files: `src/mios-rdp-server/crates/mios-rdp-server/{src/main.rs,Cargo.toml}`.
- **Measured:** only 0.60 of 15 added lines in main; would change 3 files; 3 conflicted. Missing non-generated lines: 6. Top paths: src/mios-rdp-server/crates/mios-rdp-server/src/main.rs(5);src/mios-rdp-server/crates/mios-rdp-server/Cargo.toml(1)
- **Areas:** remote-access

### `lane/sync-dotfiles-native` @ `4a10f2a8fe4f` (2026-10-31)

- **Ahead of main / unique:** 1 / 1. Unique commits: 4a10f2a8f
- **What it does:** WIP Rust port of `tools/sync-dotfiles.py` into mios-gen (cut-off recovery, 2026-10-31). Main still runs the Python script, so this is unported Rust-first work rather than lost work. Files: `tools/native/mios-gen/src/{dotfiles_sync.rs,pyfmt.rs,main.rs,ai_metadata.rs}`. Better suited to Day-N than the combined merge.
- **Measured:** only 0.01 of 935 added lines in main; would change 4 files; 1 conflicted. Missing non-generated lines: 928. Top paths: tools/native/mios-gen/src/dotfiles_sync.rs(724);tools/native/mios-gen/src/pyfmt.rs(183);tools/native/mios-gen/src/main.rs(20);tools/native/mios-gen/src/ai_metadata.rs(1)

### `mios-ci-fixture-cleanup-wip` @ `8a1b85406a79` (2026-11-11)

- **Ahead of main / unique:** 1 / 1. Unique commits: 8a1b85406
- **What it does:** WIP snapshot (4 lines) of the CI fixture cleanup. Files: `tests/test-hyprland-capture-patch-live.py`, `tests/fixtures/mios-rdp/e2e.py`.
- **Measured:** only 0.00 of 4 added lines in main; would change 2 files; 2 conflicted. Missing non-generated lines: 4. Top paths: tests/test-hyprland-capture-patch-live.py(3);tests/fixtures/mios-rdp/e2e.py(1)
- **Areas:** remote-access

### `mios-controller-north-capture-wip` @ `cea33fd863ac` (2026-11-11)

- **Ahead of main / unique:** 1 / 1. Unique commits: cea33fd86
- **What it does:** WIP snapshot: controller north-button capture in the inputd router. Files: `tools/native/mios-inputd/src/router.rs`, `tools/native/mios-gen/src/global_bindings.rs`.
- **Measured:** only 0.54 of 487 added lines in main; would change 4 files; 4 conflicted. Missing non-generated lines: 222. Top paths: tools/native/mios-inputd/src/router.rs(206);tools/native/mios-gen/src/global_bindings.rs(15);tools/native/mios-inputd/src/console.rs(1)

### `mios-dock-keyboard-wip` @ `40b1804b6a59` (2026-11-11)

- **Ahead of main / unique:** 1 / 1. Unique commits: 40b1804b6
- **What it does:** WIP snapshot: dock keyboard in mios-inputd. Files: `tools/native/mios-inputd/src/{runtime.rs,router.rs}`.
- **Measured:** only 0.52 of 2141 added lines in main; would change 10 files; 9 conflicted. Missing non-generated lines: 1035. Top paths: tools/native/mios-inputd/src/runtime.rs(420);tools/native/mios-inputd/src/router.rs(398);tools/native/mios-inputd/src/sessions.rs(90);tools/native/mios-gen/src/global_bindings.rs(64)

### `mios-guide-dock-wip` @ `ad48822f275a` (2026-11-11)

- **Ahead of main / unique:** 1 / 1. Unique commits: ad48822f2
- **What it does:** WIP snapshot: guide dock in mios-inputd. Files: `tools/native/mios-inputd/src/{router.rs,runtime.rs}`.
- **Measured:** only 0.53 of 1906 added lines in main; would change 9 files; 8 conflicted. Missing non-generated lines: 897. Top paths: tools/native/mios-inputd/src/router.rs(397);tools/native/mios-inputd/src/runtime.rs(353);tools/native/mios-inputd/src/sessions.rs(90);tools/native/mios-inputd/src/config.rs(40)

### `mios-hypr3d-input` @ `9dcf823b25ae` (2026-10-30)

- **Ahead of main / unique:** 5 / 4. Unique commits: f925cc210 52382f9b7 bc9bf6de0 9dcf823b2
- **What it does:** Window-FPS: the subsurface churn client becomes a Cargo example; manual ch89 notes. Files: `tools/native/mios-wl-fixtures/examples/mios-subsurface-churn.rs`, `tests/test-window-fps{,-live}.py`.
- **Measured:** only 0.07 of 387 added lines in main; would change 13 files; 4 conflicted. Missing non-generated lines: 360. Top paths: tools/native/mios-wl-fixtures/examples/mios-subsurface-churn.rs(122);tests/test-window-fps-live.py(78);tests/test-window-fps.py(43);tools/native/mios-wl-fixtures/src/lib.rs(27)

### `mios-mon-power-wip` @ `2f7bfa6c6519` (2026-11-11)

- **Ahead of main / unique:** 1 / 1. Unique commits: 2f7bfa6c6
- **What it does:** WIP snapshot: mios-mon power probe. Files: `usr/libexec/mios/mios-mon.py`, `tests/test-mios-mon-shared-probe.py`, `usr/share/mios/mios.toml` (4 lines).
- **Measured:** only 0.11 of 158 added lines in main; would change 3 files; 2 conflicted. Missing non-generated lines: 141. Top paths: tests/test-mios-mon-shared-probe.py(72);usr/libexec/mios/mios-mon.py(65);usr/share/mios/mios.toml(4)

### `mios-pip-resize-gravity` @ `136d90dd1371` (2026-11-01)

- **Ahead of main / unique:** 1 / 1. Unique commits: 136d90dd1
- **What it does:** PiP gravity: 8px magnetic resize snapping, a stationary anchor and mass-scaled throw physics. Files: `tools/native/mios-pip-gravity/src/{gravity.rs,main.rs}`, `tests/test-pip-resize-gravity.py`, `tests/challenger-live-validation.py`.
- **Measured:** only 0.10 of 1173 added lines in main; would change 6 files; 3 conflicted. Missing non-generated lines: 1058. Top paths: tools/native/mios-pip-gravity/src/gravity.rs(428);tests/test-pip-resize-gravity.py(327);tests/challenger-live-validation.py(194);tools/native/mios-pip-gravity/src/main.rs(103)

### `mios-quadlet-port-verification-wip` @ `f8811b9a7c8a` (2026-11-11)

- **Ahead of main / unique:** 1 / 1. Unique commits: f8811b9a7
- **What it does:** WIP snapshot (17 lines) of Quadlet port verification. Files: `tools/native/mios-gen/src/pod_quadlets.rs`. **Overlaps #125 (port placeholders).**
- **Measured:** only 0.76 of 70 added lines in main; would change 1 files; 1 conflicted. Missing non-generated lines: 17. Top paths: tools/native/mios-gen/src/pod_quadlets.rs(17)

### `mios-roadmap-units-wip` @ `5edba85f79ca` (2026-11-11)

- **Ahead of main / unique:** 3 / 2. Unique commits: 968aec357 5edba85f7
- **What it does:** WIP snapshot after a host reset: unit-gen, gate and negative-test progress, including about 2,900 lines in `usr/share/mios/mios.toml`. Files: `usr/share/mios/mios.toml`, `tests/drift-gate-negatives.sh`, `tools/native/mios-unit-gen/tests/projection.rs`. **Large SSOT edit; overlaps #117 (units) and ports.**
- **Measured:** only 0.24 of 4062 added lines in main; would change 30 files; 8 conflicted. Missing non-generated lines: 3077. Top paths: usr/share/mios/mios.toml(2902);tests/drift-gate-negatives.sh(51);tools/native/mios-unit-gen/tests/projection.rs(28);tools/native/mios-unit-gen/src/lib.rs(27)
- **Areas:** ai-tools,ports-firewall

### `mios-session-worker-tests-wip` @ `f9931b26798c` (2026-11-11)

- **Ahead of main / unique:** 1 / 1. Unique commits: f9931b267
- **What it does:** WIP snapshot: mios-inputd session-worker tests. Files: `tools/native/mios-inputd/src/{runtime.rs,router.rs}`.
- **Measured:** only 0.55 of 1514 added lines in main; would change 7 files; 6 conflicted. Missing non-generated lines: 680. Top paths: tools/native/mios-inputd/src/runtime.rs(367);tools/native/mios-inputd/src/router.rs(206);tools/native/mios-inputd/src/sessions.rs(90);tools/native/mios-inputd/src/config.rs(15)

### `mios-vfy-input-platform-merge-wip` @ `8b8c646a195f` (2026-11-11)

- **Ahead of main / unique:** 2 / 1. Unique commits: 8b8c646a1
- **What it does:** WIP snapshot of an input-platform merge (16 lines). Files: `tests/test-keybind-collisions.py`, `tests/test-keymap-overlay.py`.
- **Measured:** only 0.11 of 18 added lines in main; would change 2 files; 2 conflicted. Missing non-generated lines: 16. Top paths: tests/test-keybind-collisions.py(15);tests/test-keymap-overlay.py(1)

### `mios-webtools-producer` @ `975bcd333e13` (2026-11-03)

- **Ahead of main / unique:** 1 / 1. Unique commits: 975bcd333
- **What it does:** Build both webtools consumer images and propagate producer failures. Files: `src/mios-rs/miosd/src/main.rs`, `usr/libexec/mios/mios-webtools-firstboot.sh`.
- **Measured:** only 0.21 of 323 added lines in main; would change 2 files; 1 conflicted. Missing non-generated lines: 254. Top paths: src/mios-rs/miosd/src/main.rs(252);usr/libexec/mios/mios-webtools-firstboot.sh(2)

Recommendation for (d):
- **The nine `*-wip` branches** are "WIP snapshot: uncommitted work in /.worktrees/…" pushes from 2026-11-11, saved during a host reset. Four of them (controller-north-capture, dock-keyboard, guide-dock, session-worker-tests) sit on `tools/native/mios-inputd/src/{router,runtime}.rs`, which main has changed in 3 commits since (latest f735215c6, 2026-11-21). Port them only if their owner confirms the work isn't already redone.
- **Real feature branches:** `lane/rdp-nscodec`, `mios-pip-resize-gravity`, `goal/chrony-phc`, `mios-webtools-producer` and `mios-hypr3d-input`.
- **`claude/code-session-lryqdr`** holds post-merge docs and a WIP guard after #65.

## (c?) Probably superseded: review the residue

| branch | head | in main | residual lines | reason | unique commits |
|---|---|---:|---:|---|---|
| `claude/cool-ride-0tlfzh` | `e55940ae61e6` | 0.48 | 131 | PR #85 closed-unmerged; would still change 11 files, 10 conflicts | eb22095e7 85e551f6d e55940ae6 |
| `cloud-session-mios-dev-degrades-open` | `246ee4bc215d` | 0.89 | 17 | 0.89 already in main; 17 residual lines to review | 246ee4bc2 |
| `fedora-release-follows-base` | `108a07e195aa` | 0.11 | 59 | PR #80 closed-unmerged; would still change 9 files, 7 conflicts | 108a07e19 |
| `fix/plugin-lua-from-srpm` | `35d521acda74` | 0.86 | 14 | 0.86 already in main; 14 residual lines to review | a3d1ff9f5 35d521acd |
| `fix/preexisting-suites-from-70` | `efa857f866ae` | 0.76 | 84 | PR #75 closed-unmerged; would still change 6 files, 3 conflicts | cfa561611 |
| `hypr3d-series-rebase-1e9559c` | `a14e79b8d72b` | 0.79 | 144 | PR #90 closed-unmerged; would still change 15 files, 13 conflicts | a14e79b8d |
| `mios-ci-consumer-closure` | `0b87a7211981` | 0.82 | 3 | 0.82 already in main; 3 residual lines to review | 0b87a7211 |
| `mios-ci3756-services` | `4b7c38bdfaa4` | 0.94 | 5 | 0.94 already in main; 5 residual lines to review | 6030effe0 |
| `mios-controller-focus-tests-wip` | `7579ec9eb700` | 0.84 | 16 | 0.84 already in main; 16 residual lines to review | 7579ec9eb |
| `mios-controller-session-config-wip` | `6239a78a1326` | 0.82 | 121 | 0.82 already in main; 121 residual lines to review | 6239a78a1 |
| `mios-day0-gateway-safety-wip` | `7376d925b481` | 0.93 | 66 | 0.93 already in main; 66 residual lines to review | 7376d925b |
| `mios-day0-probe-safety-wip` | `ffefa33da6b7` | 0.91 | 68 | 0.91 already in main; 68 residual lines to review | ffefa33da |
| `mios-desktop-profiles` | `f1318d5bf47c` | 0.94 | 231 | 0.94 already in main; 231 residual lines to review | 5ec07bd28 104920d2b 2f328059d f57e9f452 65bb05dba 4f0743ce2 f1318d5bf |
| `mios-development-recovery` | `104920d2b3d9` | 0.93 | 93 | 0.93 already in main; 93 residual lines to review | 5ec07bd28 104920d2b |
| `mios-gesture-continuation` | `555eff9ba99d` | 0.94 | 48 | 0.94 already in main; 48 residual lines to review | 555eff9ba |
| `mios-graphical-sessions` | `6cd8fc4ed83e` | 0.93 | 335 | 0.93 already in main; 335 residual lines to review | 5ec07bd28 104920d2b 2f328059d f57e9f452 65bb05dba 4f0743ce2 f1318d5bf 5ee2549e3 16d1fe2cf 6cd8fc4ed |
| `mios-inputd-camera-sticks` | `fc4ad36ec1f6` | 0.91 | 230 | 0.91 already in main; 230 residual lines to review | afbc67d72 1b170e94a 701959427 c0a24f7da 344d079b4 fffa32070 7eeae0dcc fc4ad36ec |
| `mios-inputd-focus-verification` | `04596bcbddba` | 0.91 | 230 | 0.91 already in main; 230 residual lines to review | afbc67d72 1b170e94a 701959427 c0a24f7da 3773bb405 631a2b254 7f77be94d f834adff8 aab8d4be8 9cc296004 64c0b3334 e85c75142 04596bcbd |
| `mios-inputd-frozen-verification-head` | `e85c751422bf` | 0.91 | 229 | 0.91 already in main; 229 residual lines to review | afbc67d72 1b170e94a 701959427 c0a24f7da 3773bb405 631a2b254 7f77be94d f834adff8 aab8d4be8 9cc296004 64c0b3334 e85c75142 |
| `mios-inputd-validation` | `b8223be4aa6a` | 0.91 | 227 | 0.91 already in main; 227 residual lines to review | afbc67d72 1b170e94a 701959427 c0a24f7da 3773bb405 631a2b254 7f77be94d f834adff8 aab8d4be8 9cc296004 64c0b3334 e85c75142 3dda6310d b8223be4a |
| `mios-mons-doll-geometry` | `53b6b6ed4579` | 0.00 | 497 | 389/497 in main after mapping mios-tamagotchi to mios-mons; 108 residual lines to review | d5b129f34 53b6b6ed4 |
| `mios-rdp-camera-v4l2` | `4b842b90e562` | 0.92 | 88 | 0.92 already in main; 88 residual lines to review | 4b842b90e |
| `mios-rdp-refinement-lint-wip` | `05896c3ee169` | 0.85 | 4 | 0.85 already in main; 4 residual lines to review | 05896c3ee |
| `mios-roadmap-units` | `4cdd8fe57a9e` | 0.89 | 79 | 0.89 already in main; 79 residual lines to review | 968aec357 |
| `mios-service-entrypoints` | `ec6a51896240` | 0.89 | 13 | 0.89 already in main; 13 residual lines to review | ec6a51896 |
| `mios-tamagotchi-live` | `afc6356ba469` | 0.74 | 65 | 189/265 in main after mapping mios-tamagotchi to mios-mons; 76 residual lines to review | 8ca8415a5 afc6356ba |
| `mios-tmuxos-live-fix` | `e777a44ee014` | 0.84 | 14 | 0.84 already in main; 14 residual lines to review | e777a44ee |
| `mios-vt-identity` | `cd275a1db952` | 0.88 | 13 | 0.88 already in main; 13 residual lines to review | cd275a1db |

## (b) Covered by open PRs #115–#128

| branch | head | reason |
|---|---|---|
| `claude/mios-gate-bound-images` | `6824283a30ef` | head of open PR #115 |
| `claude/mios-gate-cpp-plugins` | `9fdd513648ea` | head of open PR #128 |
| `claude/mios-gate-legibility-rebaseline` | `966025e04a03` | head of open PR #122 |
| `claude/mios-gate-module-length` | `90353b3e9634` | head of open PR #121 |
| `claude/mios-gate-negative-coverage` | `ba86c19fa50e` | head of open PR #124 |
| `claude/mios-gate-org-slug` | `f9a75d70e3c8` | head of open PR #118 |
| `claude/mios-gate-port-placeholders` | `19c984b96c5f` | head of open PR #125 |
| `claude/mios-gate-registries` | `94d2190e32d9` | head of open PR #120 |
| `claude/mios-gate-rust-owners` | `2ab4b83c56bf` | head of open PR #127 |
| `claude/mios-gate-script-safety` | `acb3e575842a` | head of open PR #116 |
| `claude/mios-gate-task-store` | `ee2f871939af` | head of open PR #119 |
| `claude/mios-gate-units-hints` | `e181ffd8f303` | head of open PR #117 |
| `claude/mios-gate-value-dup` | `50f1d4e4377e` | head of open PR #123 |
| `claude/mios-gate-windows-restore` | `c0384fde4a90` | head of open PR #126 |

## (c) Superseded

| branch | head | last | reason |
|---|---|---|---|
| `claude/mios-blade-access` | `e6db842fac7e` | 2026-11-29 | temporary operator helper and brief; the operator approved deleting it (12:50Z); superseded by the combined headless Bla |
| `goal/ci-nongame` | `c58409c3daaf` | 2026-11-05 | 1.00 of its added lines are already in main (integrated by other commits) |
| `goal/rust-native` | `d93c430f796c` | 2026-11-05 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `goal/suites` | `739ad3a4ad50` | 2026-11-05 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ascii-overlay-diag-head` | `fd9faf6e2197` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-a-head` | `54478baa6e93` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-b1-head` | `591ff66d404d` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-b2-head` | `a2baf5437070` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-c-head` | `8086f65d5c32` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-d-head` | `d7a4f05e4ace` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-e-head` | `5e5a2a85f9a0` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-f-head` | `3e72a133673b` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-plant-g-head` | `85b403508eda` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-cam-g10-verify-head` | `24a319495519` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-ci-account-closure` | `6a4530306477` | 2026-11-03 | 0.96 of its added lines are already in main (integrated by other commits) |
| `mios-ci-source-review` | `4196e0180c51` | 2026-11-06 | 0.99 of its added lines are already in main (integrated by other commits) |
| `mios-ci-source-review-wip` | `7e06a8b14324` | 2026-11-11 | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756` | `139319c99494` | 2026-11-06 | 0.97 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-agy` | `f4785ebd4f40` | 2026-11-06 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-browser` | `d8a36e402b68` | 2026-11-06 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-checkers` | `5994997a94c7` | 2026-11-06 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-desktop` | `ee78b2a89b6c` | 2026-11-06 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-gates` | `3840be2bd495` | 2026-11-06 | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-glass` | `222252b29b1e` | 2026-11-06 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-layout` | `23d7dbea25bc` | 2026-11-06 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-portal` | `e068d73c5fa1` | 2026-11-06 | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-ci3756-system` | `425a4d968207` | 2026-11-06 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-ci95-fixture-repair-wip` | `b32f4bf4193c` | 2026-11-11 | 0.96 of its added lines are already in main (integrated by other commits) |
| `mios-cloud-handoff` | `fc89aae34d83` | 2026-11-08 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-configurator-save` | `ba7f4f24c6a6` | 2026-11-06 | 0.97 of its missing lines are in paths main has since removed or renamed |
| `mios-configurator-save-control` | `b64bfc608961` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-controller-motion-wip` | `3e664f2c044c` | 2026-11-11 | 0.99 of its added lines are already in main (integrated by other commits) |
| `mios-day0-model-safety-wip` | `ac4d9f4a1698` | 2026-11-11 | 0.96 of its added lines are already in main (integrated by other commits) |
| `mios-gate-schema-control-head` | `251efe767240` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-gui-shell-unify` | `caf1081f730b` | 2026-11-01 | 0.97 of its added lines are already in main (integrated by other commits) |
| `mios-http-error-fixture` | `14ac92d33e67` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-app-isolation` | `9ce218b3e549` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-app-verb-guard` | `26641b342c9e` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-cursor-control-head` | `3fae8528d6e6` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-inputd-cursor-flick` | `528973f96a14` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-focus-gesture` | `3f3dac3beab2` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-inputd-schema-control-head` | `b15087d4625a` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-inputd-uid-control-head` | `1e52690d7131` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-lint-greenboot` | `b288169bac82` | 2026-11-06 | 0.97 of its missing lines are in paths main has since removed or renamed |
| `mios-lint-greenboot-new-control` | `581c2492e940` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-lint-greenboot-old-control` | `86ccb10294ac` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-ascii-overlay` | `e9decf048309` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-browser-pointer-verify-wip` | `74de99bfd18a` | 2026-11-11 | merging it into main changes nothing (content already in main) |
| `mios-mons-camera` | `71fbea718967` | 2026-11-04 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-camera-controls` | `ba32022c05b5` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-camera-follow` | `0e7c693b8242` | 2026-11-08 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-camera-hint-control` | `fd2cf9da5a76` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-camera-precedence-control` | `39946c7a4ec1` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-camera-settings` | `8358aef0e75b` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-camera-yaw-audit-head` | `58d1882811a5` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-care-hud-control` | `7cebb4962226` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-console-projection-wip` | `3ee075e25bd2` | 2026-11-11 | changes only generated files (ROADMAP, manifests, corpus ledger) that main re-renders |
| `mios-mons-controller-form` | `a58157a4c83d` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-controller-policy` | `63fc6fd2fa2c` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-eyes-preview` | `2e22bf54419e` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-face-shaded-band` | `c0a24f7da69a` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-facet-review` | `585f04073587` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-habitat-wip` | `4ed4ac866d26` | 2026-11-11 | 677/718 of its added lines are in main once tools/native/mios-tamagotchi is mapped to mios-mons (renamed in f037beabd) |
| `mios-mons-handoff-projection-wip` | `4f47b7174ad2` | 2026-11-11 | changes only generated files (ROADMAP, manifests, corpus ledger) that main re-renders |
| `mios-mons-hud-negative-head` | `abfe2e8d3b44` | 2026-11-05 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-input-completion` | `fb49657e85fb` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-input-followup` | `02f8505cb08e` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-kaomoji-scale` | `9f20004d749b` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-kaomoji-scale-build-head` | `c0a24f7da69a` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-legible-render` | `48c3cb981283` | 2026-11-05 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-legible-render-build-head` | `48c3cb981283` | 2026-11-05 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-menu-alias-control` | `dd6eac2b7bcd` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-menu-geometry` | `26eb01d49238` | 2026-11-08 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-menu-navigation` | `fb49657e85fb` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-orbit-control` | `515a49935cef` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-orbit-verification` | `797f0b986994` | 2026-11-07 | merging it into main changes nothing (content already in main) |
| `mios-mons-overlay-preview` | `0341412b4b08` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-preview-negative-head` | `0f1f65c1b685` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-prompt-cache-control` | `5b771f89819d` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-render-controls-head` | `cb58072372f1` | 2026-11-06 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-seed-editor-wip` | `5ac2d2fa6cec` | 2026-11-11 | 407/407 of its added lines are in main once tools/native/mios-tamagotchi is mapped to mios-mons (renamed in f037beabd) |
| `mios-mons-shaded-projection-wip` | `19239671eb5b` | 2026-11-11 | changes only generated files (ROADMAP, manifests, corpus ledger) that main re-renders |
| `mios-mons-shapes-wip` | `9ecb860b7eaa` | 2026-11-11 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-sprite-finish-wip` | `3ad51289e4e4` | 2026-11-11 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-subject-negative` | `d3a04bf5d509` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-voxel-overlay-r4-wip` | `a5dc1205c5de` | 2026-11-08 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-world-camera-wip` | `050ebd489e17` | 2026-11-11 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-mons-world-edge-control` | `7581cc2bdfa2` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-world-inverse-control` | `590b2c286d37` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-world-lattice-control` | `76df75ff8f57` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-world-normal-edge-control` | `94ee961abd54` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-world-normal-extent-control` | `5d8189b05188` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-world-normal-inverse-control` | `0214e491f480` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-world-normal-tangent-control` | `2ae8d2e75638` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-world-surface` | `006bcfea4033` | 2026-11-07 | merging it into main changes nothing (content already in main) |
| `mios-mons-world-voxel-wip` | `83c108482ed5` | 2026-11-11 | 771/786 of its added lines are in main once tools/native/mios-tamagotchi is mapped to mios-mons (renamed in f037beabd) |
| `mios-mons-yaw-hints-negative` | `12cab17c062c` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-mons-yaw-negative` | `0e3c1ff3f766` | 2026-11-06 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-native-build-monitor` | `ea6a08f71641` | 2026-11-04 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-nested-controller-return` | `995d883e6915` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-portal-array-control` | `769efe653ab9` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-array-guard-control` | `147030ffbbd4` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-array-safety` | `758a38c3048a` | 2026-11-07 | 0.99 of its added lines are already in main (integrated by other commits) |
| `mios-portal-delta-control` | `d63dc12afaee` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-diagnostic-control` | `3f79b7fd18d3` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-error-control` | `56ae6acd1874` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-integrated-review` | `aa4f2e0ca6f0` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-portal-marker-safety` | `e068d73c5fa1` | 2026-11-06 | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-portal-marker-safety-wip` | `c06097385bb2` | 2026-11-11 | 0.98 of its added lines are already in main (integrated by other commits) |
| `mios-portal-native-array-control` | `1c665b7c31b2` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-delta-control` | `3b54a24df918` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-diagnostic-control` | `962c923c1df4` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-mode-control` | `982662f7cb55` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-native-review` | `3c9afa08e2c7` | 2026-11-07 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-portal-native-temporary-control` | `86470b819a25` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-opaque-type-control` | `05dde5bb1f45` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-portal-type-control` | `032b4bab71f3` | 2026-11-07 | verification plant/control branch (deliberate defect or control run); never port |
| `mios-rdp-refinement-src-wip` | `27cd9f5b9cca` | 2026-11-11 | 0.95 of its added lines are already in main (integrated by other commits) |
| `mios-remount-umask-guard` | `eb092287c3cb` | 2026-11-01 | 0.96 of its added lines are already in main (integrated by other commits) |
| `mios-room-capture-render` | `3d8d390040e4` | 2026-11-01 | 0.95 of its added lines are already in main (integrated by other commits) |
| `mios-session-continuity` | `f57e9f452079` | 2026-10-21 | 0.95 of its added lines are already in main (integrated by other commits) |
| `mios-session-repair` | `3cde9cd84bfe` | 2026-10-26 | 0.95 of its added lines are already in main (integrated by other commits) |
| `mios-tamagotchi-characters-wip` | `3f0e94e3bcc9` | 2026-11-11 | 290/295 of its added lines are in main once tools/native/mios-tamagotchi is mapped to mios-mons (renamed in f037beabd) |
| `mios-tamagotchi-controller-wip` | `c571650a5fc2` | 2026-11-11 | 0.99 of its missing lines are in paths main has since removed or renamed |
| `mios-tamagotchi-popups-wip` | `1afeb18100c8` | 2026-11-11 | 839/900 of its added lines are in main once tools/native/mios-tamagotchi is mapped to mios-mons (renamed in f037beabd) |
| `mios-tamagotchi-sprites-wip` | `f1aa68201b12` | 2026-11-11 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-tamagotchi-voxels-wip` | `c18df1184b3f` | 2026-11-11 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `mios-terminal-pointer-rows-wip` | `15077c1c2a44` | 2026-11-11 | 0.99 of its added lines are already in main (integrated by other commits) |
| `mios-ui-margin-unify` | `663c87a21ebe` | 2026-10-31 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-unit-projection-drift` | `958bd58cba0f` | 2026-11-04 | 1.00 of its added lines are already in main (integrated by other commits) |
| `mios-vo-perf-base-wip` | `5e23f5db2398` | 2026-11-11 | 1.00 of its missing lines are in paths main has since removed or renamed |
| `recover/agy-desktop-profiles-blade` | `ab758b869a45` | 2026-10-22 | 1.00 of its added lines are already in main (integrated by other commits) |

## (a) Already in main

| branch | head | ahead | reason |
|---|---|---:|---|
| `agy/T-1132` | `3dea2c80543b` | 0 | tip is an ancestor of main |
| `agy/T-1188` | `9f601c058d27` | 0 | tip is an ancestor of main |
| `agy/T-1189` | `c518cb9307c7` | 0 | tip is an ancestor of main |
| `agy/T-1190` | `311c89399c3f` | 0 | tip is an ancestor of main |
| `agy/T-1191` | `d6aed1025ef1` | 0 | tip is an ancestor of main |
| `claude/admiring-mayer-t23cok` | `cd0e60cffc89` | 0 | tip is an ancestor of main |
| `claude/artifact-layer-scan` | `6498d0183e60` | 0 | tip is an ancestor of main |
| `claude/bold-turing-tw92iq` | `ba247f05f41a` | 0 | tip is an ancestor of main |
| `claude/cat-field-paths-20260926` | `52e3dc5cde8c` | 0 | tip is an ancestor of main |
| `claude/ci-master-integrated-54-42` | `6d6813f66b84` | 0 | tip is an ancestor of main |
| `claude/code-server-ext-dirs` | `8307c9f67510` | 0 | tip is an ancestor of main |
| `claude/confident-hawking-k69fv5` | `cc5f0b19f7ba` | 0 | tip is an ancestor of main |
| `claude/dazzling-lovelace-u7edfb` | `5728d29a46a3` | 0 | tip is an ancestor of main |
| `claude/dev-loop-iv4399` | `b1a32e1e91b1` | 0 | tip is an ancestor of main |
| `claude/ecstatic-noether-gss1co` | `c5f6b2d94f5e` | 0 | tip is an ancestor of main |
| `claude/fervent-gates-jp5d5z` | `1e19a29b4951` | 0 | tip is an ancestor of main |
| `claude/focused-hopper-szdjvm` | `ce7df72afb88` | 0 | tip is an ancestor of main |
| `claude/metadata-json-gate` | `cab9445bba95` | 0 | tip is an ancestor of main |
| `claude/mios-dev-loop-startup-4elr0n` | `944f49ecd216` | 0 | tip is an ancestor of main |
| `claude/modest-darwin-1pdedn` | `8b4a2ac241e3` | 0 | tip is an ancestor of main |
| `claude/nice-dijkstra-3w7uj0` | `969497e774d8` | 0 | tip is an ancestor of main |
| `claude/nice-hypatia-e71e7r` | `de074edb2300` | 0 | tip is an ancestor of main |
| `claude/prompts-harvest-20260926` | `ff7fef41cc24` | 0 | tip is an ancestor of main |
| `claude/roadmap-parked-tasks` | `eb7cc19cf824` | 0 | tip is an ancestor of main |
| `claude/single-owner-files-20260926` | `9c4db2060ea9` | 0 | tip is an ancestor of main |
| `claude/sleepy-bardeen-4631cg` | `84eefe6a07ea` | 0 | tip is an ancestor of main |
| `claude/worker-core-image-profile` | `2d082aa81607` | 0 | tip is an ancestor of main |
| `claude/worker-core-profile-ssot` | `c5fad1a5d940` | 0 | tip is an ancestor of main |
| `claude/worker-devcontainer-native` | `5d72ddc08f65` | 0 | tip is an ancestor of main |
| `claude/worker-global-task-store` | `32c2c9d6eeca` | 0 | tip is an ancestor of main |
| `claude/worker-profile-build` | `b51d90e874ce` | 0 | tip is an ancestor of main |
| `claude/worker-unit-tier-green` | `92267debb4c5` | 0 | tip is an ancestor of main |
| `cloud-core-image-profile` | `abf30f205b01` | 0 | tip is an ancestor of main |
| `codespace-fluffy-trout-p7rwx5jj9r55f67qr` | `bf2c1ec3dbbd` | 0 | tip is an ancestor of main |
| `codex/uncommitted-mcp-ux` | `a7e84bf29d39` | 0 | tip is an ancestor of main |
| `design/k3s-fleet-conversion` | `ed97a6e549ac` | 0 | tip is an ancestor of main |
| `design/k3s-record-decisions` | `83203b73d294` | 0 | tip is an ancestor of main |
| `devloop/wf5-identity` | `ae2fe728257c` | 0 | tip is an ancestor of main |
| `devloop/wf6-doctor` | `185539e0a9be` | 0 | tip is an ancestor of main |
| `feat/gce-fedora-coreos-bootc` | `fd75bffcc55e` | 0 | tip is an ancestor of main |
| `feat/task-ids` | `372e1c709504` | 0 | tip is an ancestor of main |
| `fix-bake-user-unit-ceiling` | `487dab3ccc37` | 0 | tip is an ancestor of main |
| `fix/bake-github-api-and-user-unit-ratchet` | `38958284b5c5` | 0 | tip is an ancestor of main |
| `fix/forge-firstboot-adopts-ssot-password` | `9f66c9532a2f` | 0 | tip is an ancestor of main |
| `fix/main-red-unit-suites-py315` | `c5045062cbc9` | 0 | tip is an ancestor of main |
| `fix/main-unit-suites` | `b9fd86abf2b5` | 0 | tip is an ancestor of main |
| `fix/mios-plugins-0572` | `615d1354bcf0` | 0 | tip is an ancestor of main |
| `fix/py315-load-ai-tag` | `f1aba5499535` | 0 | tip is an ancestor of main |
| `fix/rdp-ironrdp-usb-announce` | `974780f7ab19` | 0 | tip is an ancestor of main |
| `fix/relay-placement-witness` | `4a7134021209` | 0 | tip is an ancestor of main |
| `fix/stale-tests-embed-drift-pester` | `59d50d77e707` | 0 | tip is an ancestor of main |
| `fix/sync-vendor-only-render` | `5ef41d2ec124` | 0 | tip is an ancestor of main |
| `fix/tui-attachment-poll-timeout` | `7261da38a7cf` | 0 | tip is an ancestor of main |
| `fix/web-entry-ascii` | `a7e635a99465` | 0 | tip is an ancestor of main |
| `hermes-browser-no-doc-portal` | `1137f2b66775` | 0 | tip is an ancestor of main |
| `hermes-browser-role-gate` | `8295af880524` | 0 | tip is an ancestor of main |
| `jules-lg-qemu-fallback-7100310126528528307` | `7c46a2454303` | 0 | tip is an ancestor of main |
| `main` | `ac3ccbbddf7b` | 0 | tip is an ancestor of main |
| `mios-ai-firstboot-loop` | `53fce5fa3cc2` | 0 | tip is an ancestor of main |
| `mios-bootstrap-host-security-trial` | `1f7aee42135c` | 0 | tip is an ancestor of main |
| `mios-camera-continuation` | `8e0cafe328a6` | 5 | every commit is patch-equivalent to one in main |
| `mios-chat-stream-keepalive` | `e19284e4e3e1` | 0 | tip is an ancestor of main |
| `mios-checkpoint-manifest` | `c9d39b500d33` | 1 | every commit is patch-equivalent to one in main |
| `mios-cloud-recovery` | `a3d0c241c76f` | 0 | tip is an ancestor of main |
| `mios-codespace-startup` | `cbe46888aeb4` | 4 | every commit is patch-equivalent to one in main |
| `mios-controller-navigation` | `d35985334ab2` | 0 | tip is an ancestor of main |
| `mios-controller-return-runtime-wip` | `314c9658cdda` | 1 | every commit is patch-equivalent to one in main |
| `mios-handoff-continuation` | `814b3ad6d288` | 0 | tip is an ancestor of main |
| `mios-hud-continuation` | `73515f072fae` | 2 | every commit is patch-equivalent to one in main |
| `mios-inputd-integration-projection-wip` | `13a08c3da768` | 1 | every commit is patch-equivalent to one in main |
| `mios-integration` | `c928b96bcba9` | 0 | tip is an ancestor of main |
| `mios-lan-portproxy-phase4-entry` | `645d845c091a` | 0 | tip is an ancestor of main |
| `mios-model-map-picks` | `b97a405cf152` | 0 | tip is an ancestor of main |
| `mios-mons-console-hud-wip` | `008378b9ddee` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-controller-ui-projection-wip` | `c96a5ff6bd39` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-format-wip` | `fc2728e74dcc` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-hud-format-wip` | `3c555012ff92` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-hud-projection-wip` | `506267f0baad` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-hud-review-format-wip` | `c6ca743ab71b` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-preview-format-wip` | `325477eb7e27` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-render-projection-wip` | `02319655d246` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-subject-format-wip` | `1ca690c10e50` | 1 | every commit is patch-equivalent to one in main |
| `mios-mons-yaw-format-wip` | `6e56f4d3e856` | 1 | every commit is patch-equivalent to one in main |
| `mios-opencode-snapshot-off` | `9c7cff73c639` | 0 | tip is an ancestor of main |
| `mios-recovery-ci` | `0f8d44e1b86d` | 1 | every commit is patch-equivalent to one in main |
| `mios-wsl-service-port-firewall` | `0707a19ba1f9` | 0 | tip is an ancestor of main |
| `ps5-blade-image-gaps` | `f2af0d22b9a5` | 0 | tip is an ancestor of main |
| `ps5-llm-lane-tiering` | `0d78d7d14685` | 0 | tip is an ancestor of main |
| `ps5-storage-power-mce` | `501b7f69ff8d` | 0 | tip is an ancestor of main |
| `recover/agy-desktop-profiles` | `9e601a9235cd` | 0 | tip is an ancestor of main |
| `ssh-ca-cloud-client` | `b83a887091cd` | 0 | tip is an ancestor of main |
| `ssh-ca-signer` | `1669287f74a9` | 0 | tip is an ancestor of main |
| `test` | `e75ca5ea4f22` | 0 | tip is an ancestor of main |
| `update-20261013-133443` | `11a381de259a` | 0 | tip is an ancestor of main |
| `usb-storage-autosuspend` | `591162181fb6` | 0 | tip is an ancestor of main |

