# Census of red suites, checks and tests on MiOS main

- **Base:** `main` at `ac3ccbbdd` (Merge #112).
- **Purpose:** a census and fix plan, not fixes. Fixes land after the combined merge.
- **In-flight PRs mapped:** the drift-gate lanes #115–#128, at their heads on 2026-11-29.

## How this was measured

- **Image:** `quay.io/podman/machine-os:6.2`, the public base of CI's `ghcr.io/mios-developer/machine-os:6.2`.
- **Provisioning:** CI's own steps:
  - `tools/ci-suites.py --dnf-repos/--dnf-options/--dnf-packages/--python-packages`;
  - `[ci.powershell.modules]`;
  - Python 3.15.2, pwsh 7.7.0, Rust 1.100 (Fedora).
- **Steps run:** every step of `mios-ci.yml` `drift-gate`, in order, each run to completion rather than stopping at the first red:
  - native build;
  - image freshness;
  - generated-artifact check (with the host-tier leak probe);
  - lint, unit;
  - `cargo fmt`/`clippy`/`test` for `src/mios-rs` and `tools/native`;
  - gate.
- **Bootstrap:** `MIOS_BOOTSTRAP_ROOT` was mios-bootstrap `main` at `bf7b1ba`.

| Step | Result |
|---|---|
| Native build (55-native-build, mios-gate, miosd, tmux-desktop) | green |
| Base image freshness | green |
| Generated artifacts match the SSOT | green |
| Static analysis tier (lint, incl. `lint-ps-analyzer`) | green, 6/6 |
| Behavioural suite tier (unit) | **4 red of 584** (3 environment-only, 1 timing) |
| `src/mios-rs`: fmt, clippy -D warnings, test | green |
| `tools/native`: fmt, clippy -D warnings, test | green |
| Drift-gate tier | **red**: `98-drift-checks.sh` (39 checks) and `drift-gate-negatives.sh` |

## 0. Main has no CI signal

**Real, infrastructure.** Run 3092 on `ac3ccbbdd` has 11 attempts.
- In every attempt, `machine-os-mirror / mirror` and `artifact-plan` fail within 2–3 s, with `runner_id 0`, no steps and no log (404). The jobs are never scheduled onto a runner.
- `drift-gate` runs on a push only when `needs.machine-os-mirror.result == 'success'`, so it is skipped on every main push.
- Pull requests are unaffected, because the mirror is skipped there.

**Fix plan:** the cause is outside the tree: GitHub Actions account or billing, or runner availability for `ubuntu-24.04`. The operator should check Settings → Billing and the Actions usage limits. Nothing in the repo changes this.

## 1. The local baseline vs this replica

The coordinator's local baseline reported these as red. All of them are green in the CI replica, so they are **environment-only on the local host**. Likely causes, unverified there:

| Local red | Replica | Likely local cause |
|---|---|---|
| test-rs: 3 failed | green | toolchain or fixture setup that CI provides |
| test-native: 2 failed, plus the `mios-agent-relay` bin and `mios-gen --test ssot` targets | green | `mios-gen` tests need a Lua interpreter; #125 reports 32 `mios-gen` tests fail locally without one. The relay bin test needs the shipped desktop tmux that CI installs with `automation/lib/tmux-desktop.sh . /` before the tests. |
| lint-ps-analyzer | green | the pinned PSScriptAnalyzer from `[ci.powershell.modules]` is not installed locally |

Run the local suites after CI's provisioning steps before treating these as code bugs.

## 2. Unit tier: 4 red of 584

| Suite | Failure | Class | Fix plan |
|---|---|---|---|
| `tests/test-cosign-trust-anchor.sh` | "this test needs a non-container host for the host case" | env-only | It keys on `/run/.containerenv`, which podman sets and the GitHub (docker) job container does not. It passed in CI on 2026-11-27. Optional hardening: let the test fake the container probe instead of reading the host's. |
| `tests/test-mios-portal-build.sh` | `[mios-portal-build] ERROR: not inside a memory-capped cgroup` in the 4 wrapper cases | env-dependent | The wrapper refuses to run outside a memory-capped cgroup, and the replica's container has no cap. It passed in CI on 2026-11-27. Plan: have the wrapper test inject the cgroup probe, as it already injects the uid, so the suite is hermetic. |
| `tests/test-upstream-latest.sh` | `fatal: gitfile does not point to a valid repository` then "tag shape resolution" | env-only | The checkout was a git worktree whose `.git` file pointed outside the test's namespace. CI uses a full clone. No change needed. |
| `tests/test-agent-pipe-scheduling.py` | `test_server_ast_use_before_definition`: 65.7 ms > 50 ms budget | **real (test design)** | A wall-clock budget on a shared runner is flaky by construction. Plan: measure CPU time (`time.process_time`) or take the budget from the SSOT with headroom, and keep the assertion. It passed in CI on 2026-11-27. |

## 3. Drift-gate tier

### 3a. `tests/drift-gate-negatives.sh`

- **Cascade, not separate bugs.** Most of its errors are "failed on the unmutated tree" or "failed after restoration" for checks that are already red on main (§3b), so they clear when those checks do.
- **Real harness bugs:**
  - **Timeout:** the suite hits the tier's 900 s timeout. When killed mid-case it leaves a mutation behind: the replica's tree was left with `usr/libexec/mios/mios-stage-oci-archive` at mode 0644. The plan is to give the suite a budget that fits its case count (or split it) and to restore every mutation from a trap that also runs on timeout.
  - **Leftover mutations:** two cases leave mutations the harness restores afterwards, `Justfile` and `usr/lib/bootc/install/00-mios.toml`. The plan is to make those two cases restore their own files.
  - **Stale register:** `check_build_tool_dispatch` "rejected a registered unreachable gate" because `/usr` is now on PATH at bake time (see `check_build_tool_dispatch` below).

### 3b. `automation/98-drift-checks.sh`: 39 checks red

Every one is a **real tree defect**: none is environment-only in the replica. The PR column comes from each PR's own body and commits; "none" means no in-flight lane claims it.

| # | Check | Root cause on main | Fixed by |
|---|---|---|---|
| 1 | `check_legibility_ratchet` | counts above their floors: tracked_files 4397/3250, shell_lines 62131/54941, ps_lines 33043/27878, tooling_python_lines 103348/80483, bootstrap_files 224/201 | **#122**, operator decision (re-baseline); `check_ratchet_direction` keeps one finding until an approval mechanism is chosen |
| 2 | `check_github_slug_casing` | `MiOS-Developer` in `.devloop/handoff/*.json`, fixtures and twins | **#118**, plus the mios-bootstrap mirror line `tests/test_getmios_web_entry.ps1:65` |
| 3 | `check_resolver_twin_equivalence` | `userenv.sh` and `mios_toml.py` differ on the org slug | **#118** |
| 4 | `check_resolver_shell_equivalence` | `MIOS_BOOTSTRAP_REPO_URL`/`MIOS_REPO_URL`: TOML resolves `mios-dev`, bash `mios-developer` | **#118** (same root cause; not named in its body, so verify after it merges) |
| 5 | `check_cli_eval_safety` | `eval` in `usr/bin/mios-shaderglass` and others (14 findings) | **#116** |
| 6 | `check_no_mkdir_in_var` | `mkdir -p /var/lib/mios-build/rdp-native` in `automation/71-bake-rdp-server.sh` | **#116** |
| 7 | `check_unpinned_runtime_fetches` | `mios-looking-glass-idd.ps1` downloads without a SHA-256 check | **#116** |
| 8 | `check_unit_security` | `mios-fhs-sync.service` lacks sandboxing; exposure 9.4 > 9.2 | **#117** |
| 9 | `check_preset_roster_complete` | `mios-light-backend.service` and others have no preset decision | **#117** |
| 10 | `check_template_conformance` | units that don't follow `[templates.systemd-unit]` | **#117** (install_exemptions ruling) |
| 11 | `check_usr_over_etc` | tracked `/etc` files duplicate `/usr` (steam bridge unit, usbguard conf) | **#117** |
| 12 | `check_task_store` | `tasks.jsonl` / `TASKS.md` fail `mios-task check` (32 old ids) | **#119** |
| 13 | `check_task_ids` | purged task ids back in the tree | **#119** |
| 14 | `check_ai_manifest` | `ai/v1/tools.generated.json` stale against `[verbs.*]` | **#120** |
| 15 | `check_kargs_projection` | `kargs.d` drifted from `[kargs]` | **#120** |
| 16 | `check_agent_pipe_budgets` | `client_tools_passthrough` registered as unconsumed but now has a consumer | **#120** |
| 17 | `check_module_test_coverage` | `usr/libexec/mios/gpu_arbiter.py` has no test | **#120** (adds `test_gpu_arbiter.py`) |
| 18 | `check_verb_stub_backends` | verb `virtual_controller` backend `usr/libexec/mios/mios-inputd` missing | **#120** |
| 19 | `check_db_seed_coverage` | an SSOT section unseeded | **#120** |
| 20 | `check_negative_coverage` | 3 checks lack negative cases (keybind collisions, memory-poisoning scan, portal product) | **#124** |
| 21 | `check_container_ports` | port literals in 23 Quadlets | **#125** |
| 22 | `check_test_hermeticity` | unguarded live-resource calls in tests | **#126** |
| 23 | `check_install_uninstall_symmetry` | `Uninstall-MiOS.ps1` missing | **#126** |
| 24 | `check_ps_redirectors` | redirector `mios-build-local.ps1` missing | **#126** |
| 25 | `check_legacy_archive` | archive misses `usr/share/mios/windows/Setup-MiOSLanPortProxy.ps1` | **#115 / #126 / #128**: each regenerates `.archive` differently; regenerate it once after they merge |
| 26 | `check_rust_categories` | `[rust.categories]` ownership audit fails | **#127**, operator review of the owner table (stacked on #126) |
| 27 | `check_target_languages` | new `.cpp` under `usr/share/mios/hyprland/plugins/mios-wobbly/tests/` | **#128** |
| 28 | `check_no_duplicate_value_key` | resolved `MIOS_*` drifted from `value-dup-baseline.tsv` | **#123**, operator decision; note the value `mios` is shared by 27 keys, several of them `*_PASSWORD` |
| 29 | `check_module_length` | `routing/agent_call` 1128/1093, `chat` 2036/1611, `dag_exec` 1137/1127, `native_loop` 1389/1143, `refine` 1103/1071; `vision.py` 801 > 800 | **#121** fixes `vision.py` (and three non-flagged modules); the five `routing/*` modules stay red. **Plan:** split them; `chat.py` needs a `tools/test_routing_security.py` change |
| 30 | `check_quadlet_privilege` | `mios-microvm-krun@.container` runs as root without a `[security.privileged_quadlets].root` entry and lacks `Delegate=yes` | **none claimed**; #119 edits that file, so re-check after it. **Plan:** add `Delegate=yes`, and either register root with a justification (operator) or drop root |
| 31 | `check_no_hardcode` | `mios-hardcode-lint`: 86 violations (dates in comments/docstrings, ports/IPs in units, e.g. `mios-node.service:15` `127.0.0.1:8700`) | **partly #125** (port hits 32→6). **Plan:** strip the 46+8 dates; 3 unit hits need an operator decision (`mios-unit-gen` can't emit them) |
| 32 | `check_no_hardcode_version` | two hand-pinned version URLs in `mios.toml` | **none**. **Plan:** float them and record resolved versions in the SBOM, or allow-list with a reason |
| 33 | `check_doc_refs_resolve` | 25 tracked files unreadable: the bake-generated symlinks in `usr/lib/bootc/bound-images.d/*.container` dangle in a checkout | **#115** untracks them, after which 19 genuinely stale references remain. **Plan:** fix those 19 refs |
| 34 | `check_docs_ratchet` | could not measure (same dangling symlinks) | **#115** makes it measurable; it then reports narrative 384 > 0 and overlong hints 252 > 0. **Plan:** shorten the hints, or re-baseline (operator) |
| 35 | `check_hint_coverage` | 174 taggable files without an AI-hint header (ceiling 1) | **none**. **Plan:** run `mios-ai-tag`, and settle `SKILLS/definitions` taggability (noted in #117) |
| 36 | `check_projection_coverage` | a generator is missing from `[laws.projection_registry].surfaces` | **none** (#120 left it). **Plan:** register or exempt with a reason |
| 37 | `check_build_tool_dispatch` | the unreachable-gate register is stale, because `/usr` is now on PATH at bake time; #120 traces a bug in `src/mios-rs/mios-gate/src/dispatch.rs` | **none**. **Plan:** fix `dispatch.rs`, then re-measure and shrink the register |
| 38 | `check_var_closure` | `MIOS_PORT_GUACAMOLE_WEB` in `usr/share/mios/k3s/generated/{mios-ai,mios-webtools}.yaml` (host captures, stale against `[ports]`); 402 against an exact ceiling of 401 | **none**. **Plan:** recapture those k3s files on a booted host (operator: host action), after which the count returns to 401 |
| 39 | `check_static_linkage` | tracked binary `usr/libexec/mios/wayvnc/wayvnc` is dynamically linked (PT_INTERP, needs libm, libpixman, libgbm…) | **none**. **Plan:** rebuild it static per `build.json`, or record a justified exemption (operator) |

**Summary:**
- Lanes #115–#128 claim 28 of the 39 checks (rows 1–28), five of them needing an operator decision or review: #122, #123, #127, plus the open rulings in #117 and #125.
- 11 checks have no lane or only a partial one (rows 29–39). Three of those need the operator: `check_var_closure` (a host recapture), and `check_static_linkage` and `check_quadlet_privilege` (exemptions).

## 4. Merge-order notes for the combined merge

- **Legacy archive:** #115, #126 and #128 each rewrite `.archive` to a different pack. Take any one, then regenerate the archive once on the merged tree.
- **Shared files:**
  - `tests/drift-gate-negatives.sh`: #119, #124.
  - `tools/drift-checks.py`: #120, #123, #126.
  - `usr/share/mios/mios.toml`: most lanes.
- **Projections:** after every merge, run a vendor-only `mios-gen sync` (projections, corpus, manifests); a second sync must change nothing.
- **Stacking:** #127 is stacked on #126.
- **Re-run order:** once the lanes are in, re-run `98-drift-checks.sh` first. `drift-gate-negatives.sh` cannot pass while any check it exercises is red on the clean tree, and its 900 s timeout (§3a) needs fixing regardless.
