# mios-bootstrap branch census

For the ADR-0029 lease holder's combined merge. Produced by cloud session session_01LbqTYTnLHfJzAY3et5LFtk.

## How each branch was classified

- Baseline: `MiOS-Developer/mios-bootstrap` main at `bf7b1bae0` (#33).
- Comparison: PR #34 (`mios-integrate-all`), whose head `refs/pull/34/head` is `bf1871739`.
- Classes:
  - **in main**: 0 commits not in main.
  - **covered by #34**: the branch head is an ancestor of #34's head, or every commit not in main is patch-equal (`git cherry`) to one in #34.
  - **superseded**: every commit not in main is patch-equal to one already in main.
  - **needs porting**: anything else. For those, each commit was also tried as a reverse apply and a forward apply onto main's tree.

| branch | head | commits not in main | class | last commit |
|---|---|---:|---|---|
| `agy/T-1132` | `f2e540f19` | 0 | in main | 2026-10-04 Mirror hermetic Windows wallpaper cross-build inside MiOS-DEV (T-1132) |
| `agy/T-1188` | `36b3fdfbb` | 0 | in main | 2026-10-04 Remove dead PowerShell functions from bootstrap scripts (T-1188) |
| `claude/cat-field-paths-20260926` | `350db8ee7` | 0 | in main | 2026-09-26 fix: repoint remaining stale cat/ paths to field/ |
| `claude/code-session-lryqdr` | `664a2038b` | 1 | **needs operator decision**: 1 WIP commit (664a2038b) not in main or #34; it changes .devcontainer/Containerfile `MIOS_IMAGE_REF` from `ghcr.io/mios-developer/mios:latest` back to `ghcr.io/mios-dev/mios:latest`, which runs against the canonical lowercase `mios-developer` org (check_github_slug_casing, MiOS #118). Earlier notes record `ghcr.io/mios-developer/mios` answering 403 to anonymous pulls, so the WIP may be a pull-access workaround rather than a rename. Port only if the operator wants the old org ref; otherwise drop | 2026-11-29 WIP: mirror MiOS devcontainer base image ref (see MiOS .devloop/handoff/mios-co |
| `claude/design-sync-mios-app-vadzra` | `6e00595fe` | 0 | in main | 2026-07-01 Add MiOS App scaffold: future local-deploy / cluster-VPN client |
| `claude/devcontainer-agy-4core` | `948853c98` | 0 | in main | 2026-09-19 devcontainer: bake agy into the image, 4-core host |
| `claude/devcontainer-rust-toolchain` | `8076bcf27` | 0 | in main | 2026-10-01 Mirror the dev image native toolchain step from MiOS |
| `claude/drain-mios-bootstrap-20260926` | `75195352a` | 0 | in main | 2026-09-26 chore: stop tracking mios.git's generated names registry |
| `claude/drain-mios-bootstrap-20260926b` | `91d06b0d5` | 0 | in main | 2026-09-26 feat(field): pin the MediCat archive hash in mios.toml, drop stale manifest |
| `claude/fedora-linux-cloud-env-nmi443` | `0b96effaa` | 0 | in main | 2026-09-19 devcontainer: agent CLIs available by default |
| `claude/field-download-ignores` | `a9ea0fe5d` | 0 | in main | 2026-09-26 chore(gitignore): ignore field/ downloaded binaries, keep field/bin/7z.dll |
| `claude/focused-hopper-szdjvm` | `50d0fa449` | 0 | in main | 2026-11-13 Attach the devcontainer as the account its image built |
| `claude/mios-dev-loop-startup-4elr0n` | `2cd807d78` | 0 | in main | 2026-09-25 docs(artifacts): delete the artifact prompt pointer |
| `claude/modest-darwin-1pdedn` | `51d071fd9` | 0 | in main | 2026-11-27 Get-MiOS: drop the explanatory comment from the elevation guard |
| `claude/nice-dijkstra-3w7uj0` | `b4b5a6727` | 0 | in main | 2026-10-03 CI: tell a validator failure apart from llms.txt violations |
| `claude/single-owner-files-20260926` | `abad4a4ba` | 0 | in main | 2026-09-26 chore: single owner for files tracked in both repos (Law 15) |
| `claude/single-owner-round2` | `2389184bf` | 0 | in main | 2026-09-26 chore: single owner round 2 -- skel/AI config to mios.git, stop overlaying agen |
| `claude/single-owner-round3` | `85a4f0452` | 0 | in main | 2026-09-27 fix(version): re-mirror the folded VERSION lookup from mios.git |
| `claude/xbox-merged-regen-check` | `d2114a83b` | 0 | in main | 2026-09-26 ci: keep MiOS-Xbox-Merged.xml identical to presets/mios-xbox.xml |
| `fix/canonical-builder-distro-name` | `5f86c1a3c` | 0 | in main | 2026-11-20 Hand the dev machine name to the overlay as MIOS_BUILDER_DISTRO |
| `fix/web-entry-ascii` | `2694057c9` | 0 | in main | 2026-11-14 test(installer): gate raw web entry and resume parsing |
| `fix/windows-toml-boundary-recovery` | `a2d8d7d94` | 0 | in main | 2026-11-14 Merge reviewed Windows recovery and publication preservation fixes |
| `main` | `bf7b1bae0` | 0 | in main | 2026-11-29 Merge pull request #33 from MiOS-Developer/claude/modest-darwin-1pdedn |
| `mios-bootstrap-host-security-trial` | `db33af05d` | 0 | in main | 2026-11-13 Integrate Windows ACL replacement and private handoff fixes |
| `mios-bootstrap-integration` | `f4cf13933` | 0 | in main | 2026-10-11 sync(ports): mirror devpod_agent port into bootstrap SSOT (Law 15) |
| `mios-bootstrap-parity` | `b7b558229` | 0 | in main | 2026-10-09 fix(installer): select monitor layout from resolved SSOT mode |
| `mios-dev-fix-task-store-parity` | `18ccde89d` | 0 | in main | 2026-09-26 fix(config): update task-store reference |
| `mios-integrate-all` | `bf1871739` | 4 | covered by #34 | 2026-11-28 Port the AppData clone's four unmerged fixes onto current main |
| `wsl-service-port-firewall` | `6fc585bff` | 0 | in main | 2026-11-20 Keep the portproxy forwards on the MiOS-DEV VM address between builds |
| `x570/mios-boot-boundary-recovery` | `ca50cf281` | 1 | **likely superseded, owner to confirm**: 1 commit (ca50cf281, 2026-11-14, Get-MiOS.ps1 machine-root/publication) not in main or #34, and it conflicts with main. Main carries the reviewed rework of the same area from the same day (a2d8d7d9 "Merge reviewed Windows recovery and publication preservation fixes": adccd89 restrict publication to selected drives, 953dc76 one admitted root snapshot). Confirm nothing in its "no exit from the elevated worker on storage failure" change is lost before deleting | 2026-11-14 One explicit machine root for recovery and publication; lossless storage failur |

**Totals:** 1 covered by #34, 27 in main, 2 needs porting (30 branches, `main` included).

Of the two that are neither in main nor covered by #34, neither is a clean port. One goes against the canonical org slug, and the other conflicts with a reviewed rework already on main. Both need an owner's call, not a mechanical merge. Every other branch is already in main, and no branch needs deleting to merge losslessly.

## MiOS step-16 burndown PRs (frozen heads)

These are on MiOS-Developer/MiOS and are being merged into the combined PR at these heads. Do not move them.

| PR | branch | head |
|---|---|---|
| #115 | `claude/mios-gate-bound-images` | `6824283a3` |
| #116 | `claude/mios-gate-script-safety` | `acb3e5758` |
| #117 | `claude/mios-gate-units-hints` | `e181ffd8f` |
| #118 | `claude/mios-gate-org-slug` | `f9a75d70e` |
| #119 | `claude/mios-gate-task-store` | `ee2f87193` |
| #120 | `claude/mios-gate-registries` | `94d2190e3` |
| #121 | `claude/mios-gate-module-length` | `90353b3e9` |
| #122 | `claude/mios-gate-legibility-rebaseline` | `966025e04` |
| #123 | `claude/mios-gate-value-dup` | `50f1d4e43` |
| #124 | `claude/mios-gate-negative-coverage` | `ba86c19fa` |
| #125 | `claude/mios-gate-port-placeholders` | `19c984b96` |
| #126 | `claude/mios-gate-windows-restore` | `c0384fde4` |
| #127 | `claude/mios-gate-rust-owners` (stacked on #126) | `2ab4b83c5` |
| #128 | `claude/mios-gate-cpp-plugins` | `9fdd51364` |

After the combined merge:
- Re-run vendor-only `mios-gen sync` and `mios-gen archive`, because the PRs share generated projections.
- Re-measure #122 (legibility floors) and #123 (value-dup ledger) on the merged tree.
- Merge order: #118's slug check needs #119, and #127 sits on #126.
