<!-- AI-hint: Census of the red suites, checks and tests on main, with the fix or question for each. -->
# Census of red suites, checks and tests on MiOS main (12-10 re-run)

- **Base:** `main` at `32ff81905` (Merge #163). The 12-10 task named `8bdb5a6ce`, but `main` moved during the run, so this census is of the newer head.
- **Since then:** `main` moved to `d86c8dc28` (#165–#180). Those merges fix none of the reds below: the 3 suites are still untiered, the projections are stale again in 6 files (#178 updated), and the miosd self-test is unchanged.
- **Compared against:** the 11-29 census on `claude/coord-main-red-census-20261129`, `main` `ac3ccbbdd`.
- **Purpose:** every red step, marked *still red*, *now green* or *newly red* against 11-29, with the PR that fixes it or the question that blocks it.

## Operator decisions (12-11, in session)

1. **Legibility ratchet:** re-baseline the ceilings to today's counts. A follow-up ruling reclassifies the 11 bounded domain budgets as itemised ceilings. **#199**
2. **Hermes and Python 3.15:** exempt `test-code-server-bake` in `[ci]` with a dated reason until Hermes supports 3.15. **#198**
3. **miosd tool resolution:** inject a test-only tool override through `DriftCtx`. Host resolution is unchanged. **#200**
4. **Bootstrap repo address:** both repos use `MIOS_URLS_BOOTSTRAP_REPO`, and `install.sh` still accepts `MIOS_BOOTSTRAP_REPO_URL` as a deprecated input (paired PRs). `[urls].repo` gets the same treatment. **#201 + bootstrap#41**
5. **CI billing:** Actions is still locked. Operator ruling: **land on local proof**. The Integrator may land the PRs on the local CI-replica evidence in each PR body, with GitHub CI unverified. #176 is superseded by `main` (#197) and should be closed rather than landed.

## Operator questions (as asked)

1. **Legibility ratchet re-baseline.** `check_legibility_ratchet` is above its floors and keeps growing: tracked files were 4397 against a floor of 3250 on 11-29, and are 4681 now. The options:
   - re-baseline the floors to today's counts;
   - keep the floors and open a reduction plan;
   - choose an approval mechanism for raising a floor, which is what `check_ratchet_direction` waits on.

   This was #122's open ruling on 11-29, and nothing has been decided since.
2. **Hermes and Python 3.15** (confirmed on `main` + #176, §2). `test-code-server-bake` fails because the baked Hermes requires Python < 3.14, while CI's machine-os 6.2 image ships 3.15.2. The options:
   - pin the Hermes venv to a 3.13 interpreter that is baked into the image;
   - wait for a Hermes release that supports 3.15;
   - exempt the suite until then, with a dated reason.
3. **miosd tool resolution vs test fixtures.** `drift::selftest::negative_test_coverage_maps_native_exit_both_ways`, added by #163, fails under CI's `cargo test --workspace`. `audit::native` tries the test binary's own checkout before the fixture root, and that workspace build includes the real `mios-gate`, so the fixture stand-in is never run. The fix is a design choice for the #163 author:
   - **A:** inject the tool through `DriftCtx`, as a test-only override;
   - **B:** look in the checked tree's own build before the caller's checkout. This changes which `mios-gate` a host drift check runs.

   Setting `MIOS_GATE_BIN` in the test races with the version and hardcode tests, which resolve the same tool.
4. **The bootstrap repo address has two names.** `test-offload-overlay` fails: `[urls].bootstrap_repo` is read as both `MIOS_URLS_BOOTSTRAP_REPO` (canonical; `miosd` `workspace.rs`, the settings page) and the alias `MIOS_BOOTSTRAP_REPO_URL`. The alias is read by `usr/bin/mios-pull` (whose fallback still names the retired `mios-dev` org) and set in `.env.mios`, a Law 15 mirrored file. mios-bootstrap's `install.sh` also reads the alias, before any MiOS resolver exists. Renaming changes the installer's environment contract in both repos, so the operator must decide whether the installer keeps honouring the old name. The options:
   - **A:** canonical name everywhere, with `install.sh` still reading the alias as a deprecated input;
   - **B:** a clean break;
   - **C:** declare the alias the installer-facing name and exempt it in the test.
5. **CI is still billing-locked.** Every job on every PR, and on `main`, fails within seconds with `runner_id 0` and no steps. Until that is fixed, every PR below is proved only by this replica, and the Integrator has no CI signal to land on.

## How this was measured

- **Image:** `quay.io/podman/machine-os:6.2`, provisioned by CI's own SSOT steps (`tools/ci-suites.py --dnf-*`, `[ci.powershell.modules]`): Python 3.15.2, pwsh 7.7.0, Fedora Rust 1.100.
- **Steps:** every step of `mios-ci.yml` `drift-gate`, in order, each run to completion.
- **Bootstrap:** `MIOS_BOOTSTRAP_ROOT` was mios-bootstrap `main` `e59869e`.
- **Native tools after the build fails:** `main`'s own native build fails (§1, clippy). Later steps used tools built from `main` + #142 + #145, which change only lint and layout.
- **Lint, unit, gate:** these cannot start on `main` (§1), so they were measured on `main` + #176, the tier registration fix, and nothing else.
- **Replica limits** (not code defects):
  - the proxy blocks the GitHub API for `tmux/tmux`, so `tmux-desktop.sh` has no source;
  - Fedora's cargo has no musl std, and `tools/native` tests target musl, so `native-test` cannot run here;
  - `MIOS_NATIVE_BIN_DIR` shadows the miosd fixture tests, so `rs-test` was re-run without it.

## 1. Steps vs 11-29

| Step | 11-29 (`ac3ccbbdd`) | 12-10 (`32ff81905`) | Fixed by |
|---|---|---|---|
| Native build | green | **newly red**: clippy 1.100, 9 lints in `mios-gen` (`native_backends`, `native_sharing`, `distributed_inference`) | **#142** |
| Base image freshness | green | green | - |
| Generated artifacts match the SSOT | green | **newly red**: ROADMAP counts, both manifests, AI-hint metadata, names registry, corpus stale after #131–#163 | **#178** |
| `ci-suites --check` (start of every tier) | green | **newly red**: `test-codespaces-profile.py`, `test-mios-compact-owui.py`, `test-portal-terminal-init.py` in no tier, so lint, unit and gate stop before any suite runs | **#176** |
| Lint tier | green, 6/6 | **newly red**: `lint-shell` SC2148 on `usr/lib/mios/selinux-rdp.sh` (no shebang) | **#160** |
| Unit tier | 4 red of 584 | see §2 | see §2 |
| `src/mios-rs` fmt | green | **newly red**: `miosd/src/{main,sessions}.rs`, `mios-gate/src/negative_coverage.rs` | **#145** |
| `src/mios-rs` clippy | green | green | - |
| `src/mios-rs` test | green | **newly red**: 1 test (operator question 3) | question 3 |
| `tools/native` fmt | green | **newly red**: 10 files | **#145** |
| `tools/native` clippy | green | **newly red**: the same 9 lints plus `items_after_test_module` | **#142** |
| `tools/native` test | green | not measurable in the replica (musl std) | - |
| Gate tier | red (39 checks + negatives harness) | still red: 40 checks + negatives cascade (§3) | see §3 |

## 12-12 update (`main` `3119cea52`)

- **#142 is superseded.** `main`'s #214 landed the same clippy 1.100 fixes. `automation/55-native-build.sh` (clippy on every native tool) passes on `3119cea52` with Fedora Rust 1.100. Close #142 rather than land it.
- **Newly red:** `tools/ci-suites.py --check` fails on `3119cea52` because 108d08d89 added `tests/test-hypr3d-glass-snapshot-scope.py` without a tier, so no tier runner starts. **#228** registers it in `unit` (check green; the suite passes 6/6; removing the line is named).
- **#199 re-baselined again** to the counts measured on `3119cea52`. `main`'s drain (#204) lowered dependency, harness, docs and misc to their counts; the other eight domains and the four line/verb ceilings are set to the measured counts (0 floors exceeded vs 12 on `main`; 2 plants fail).
- **Conflicts:** #143, #162, #177, #178, #192, #198 and #199 conflicted with `main` after #204–#226. Each has `main` merged in, with its generated files re-derived against synced `main` (vendor-only sync, fixpoint). Each PR's own positive control was re-run on the merged tree and holds.
- **#178** now carries `main`'s full projection drift at `3119cea52` (14 files).
- **Three more census items fixed** (each proved both ways on `main` `7935a27be`):
  - **#229** `check_agentpipe_mypy`: `pg.py` converts the untyped `mios_db_login` results (`dict()`, `str()`); mypy clean, the bare return re-planted is named.
  - **#230** `check_redact_coverage`: `portal_client`, `portal_code` and `portal_session` (digests, ids, URIs, times) classified `exempt`; removing one is named.
  - **#231** `test-document-portal-isolation`: the keyring test names `dbus-run-session` through `shutil.which()`, as its peers do; the guard passes, the old tuple re-planted is named.

## Open PRs from this census (all drafts; the Integrator lands them)

| PR | Fixes | Proof (local CI replica) |
|---|---|---|
| #142 | `mios-gen` clippy 1.100 (native build, native clippy) | superseded by `main` #214 (12-12); close |
| #143 | `drift-gate-negatives.sh` restores file mode; two cases restore under every exit | planted mode change caught; tree restored |
| #144 | `test-agent-pipe-scheduling` budget is relative to `ast.parse`, not wall-clock | 10/10 pass vs 0/10; planted superlinear check fails at 4.61x |
| #145 | `cargo fmt` in both workspaces (rebuilt on `32ff81905`) | both `--check` green; planted misformat named |
| #160 | `selinux-rdp.sh` shebang + SC2034 | lint-shell green; `test-selinux-rdp` 8/8 |
| #162 | `test_sync-bootstrap` expects the 4 identity mirror keys | 6/6; dropping a key from the SSOT fails it |
| #164 | `test-blade-port-wiring` expects the port placeholder in templates | 12/12; planted literal fails |
| #168 | `test-searxng-endpoint-ssot`: templates hold `${MIOS_PORTS_SEARXNG:-N}`, and literals are asserted on bake output (systemd v258/v262 and Quadlet v6.2.1 never expand `:-`) | 74/74 vs 3 failing; 3 plants fail |
| #176 | registers the 3 untiered suites | superseded by `main` #197; close |
| #177 + bootstrap#35 | Law 15: 7 drifted mirror surfaces; `[identity]` takes bootstrap's neutral values (operator ruling) | `bootstrap-sync --check` green only as a pair (16 files, 2 tables, 11 keys) |
| #178 | stale projections (merged with `d86c8dc28`) | CI generated step clean on the branch; 6 files drift on `main` |
| #181 | `test-audio-tts-piper`: same template/bake split as #168 | 45/45 vs 3 failing; 3 plants fail |
| #186 | `mios-gen env-snapshot` drops `[security.secret_keys]` names (Law 11) | parity 4/4 vs failing at baseline line 1044; planted filter removal fails the new unit test |
| #190 | `test-resolver-dropin-parity` compares the twins' shell view | 17/17 vs 1 failing; planted one-twin export fails |
| #192 | `k3s-agent` classified (service-plane); its role targets are `soft_ok` | `check-ssot`/seat suites clear of `k3s-agent`; 2 plants fail |
| #193 | Codespaces clone uses the canonical lowercase org slug | slug check clean (3906 files) vs `main` naming line 69 |
| #194 | preset decision for `mios-k3s-cluster-config` | finding gone vs `main` naming it |

**Merge order:** #145 and #228 first (#142 and #176 are superseded by `main`; close them). #168, #176, #177 and #178 all carry corpus rows: whichever lands later needs a corpus-only re-sync.

## 2. Unit tier on `main` + #176: 43 red of 653 (11-29: 4 of 584)

Measured with the native catalogue installed by CI's own `55-native-build.sh`. Each red is classified as follows.

### Real, with a PR

| Suite | Root cause | PR |
|---|---|---|
| `test-audio-tts-piper` (.py and .sh) | the template holds `${MIOS_PORTS_PIPER:-N}`, but the test read literals | #181 |
| `test-blade-port-wiring` | same template/bake split | #164 |
| `test-searxng-endpoint-ssot` | same split, plus the settings-page seed read as a consumer | #168 |
| `test-bootstrap-sync-parity`, `tools/test_sync-bootstrap.py`, `test_native_static_hardening_e2e` f9_01 | Law 15: 7 drifted mirror surfaces; the test predates the 4 identity keys | #177 + bootstrap#35, #162 |
| `test-env-snapshot-native-parity` | `mios-gen env-snapshot` skipped the `[security.secret_keys]` filter (Law 11) | #186 |
| `test-resolver-dropin-parity` | the test compared the shell view with unfiltered Python exports | #190 |

### Needs the operator (questions above)

| Suite | Question |
|---|---|
| `test-m4-root-git-substrate` (ADR-0030 file-budget ratchet, 4397 > 3250) | 1 |
| `test-code-server-bake` (Hermes needs Python < 3.14) | 2 |
| `test-offload-overlay` (`bootstrap_repo` under two names) | 4 |

### Real, no PR yet (operator-free; plans)

| Suite | Root cause | Plan |
|---|---|---|
| `test-seat-activates-nothing`, `tools/test_check-ssot.py` | `k3s-agent` (#147/#165 k3s agent role) has no seat/long-running classification, so "k3s-agent is classified nowhere" | classify it in the SSOT; per CLAUDE.md k3s is guest-plane |
| `tools/test_native_generator_dispatch.py` | `generate-pod-quadlets` cannot resolve group `mios-ai` for `mios-open-webui` `GroupAdd` from the fixture's `sysusers.d` | ship the group in the fixture or the vendor `sysusers.d` |
| `test_native_static_hardening_e2e` f10_04 | `tools/patches/guacamole/README.md:14` hardcodes version `0.9.15` | float it or allow-list it with a reason |
| `test-shaderglass` | the projected Hyprland Lua differs from the expectation (`window_rule` vs `hyprbars.add_button` ordering) | re-derive from the SSOT; triage pending |
| `test-nested-multiuse` | expects "signature missing", but the tool now reports "parent Wayland display missing" first | align the fail-closed order or the expectation |
| `test-document-portal-isolation` | `tests/test-keyring-autounlock.py:7` names `dbus-run-session` on an inherited environment | guard that test like its peers |
| `test-credential-ssot` (`show_source`) | the layered-source view withholds whole layers instead of marking `default_password` | triage pending; may move with #177 |
| `test-owui-canonical-skills` (symlink/fifo swap) | the swap is not denied when run as uid 0 | confirm on a non-root runner before changing code |
| `test-install-fhs`, `test-profile-packages`, `test-template-conform-sparse-bound` | `build-mios.sh` redirector assertion; compositor source-lifetime fixture; `mios-ai-tag` absent under `--root` | triage pending |

### Environment-only in this replica (not code defects)

- **No system users or real host:**
  - `test-database-signin`: no `mios-pgvector` user;
  - `test_mios_sunshine_cdi`: no uid 1000;
  - `test_mios_tailscale_sync`: refuses uid 0 by design;
  - `test-cosign-trust-anchor`: needs a non-container host;
  - `test-mios-portal-build`: needs a memory-capped cgroup;
  - `test-unit-boot-order`: `rpm -ql systemd`;
  - `test-greenboot-rollback`: composefs.
- **Desktop and runtime pieces missing:**
  - `test-remote-session-catalogue`, `test-session-selector-controller`: the desktop tmux (`tmux-desktop.sh`) cannot fetch upstream behind the proxy;
  - `test-desktop-session-features`: bwrap with a read-only `/var/lib/alternatives`;
  - `test-flatpak-bake`, `test-flatpak-run-env-strip`: no `flatpak`;
  - `test-mios-inputd`: EAGAIN on the input device;
  - `test-power-profiles`, `test-profile-gateway-model`: no job control or tty;
  - `test-recovery-unit-guards`: the Hermes dashboard SPA is built only in MiOS-DEV;
  - `test_mios_mcp_aio`: `mios-terminal --action ai` without a session;
  - `doc-production-evidence.sh`: its Pester legs pass 206/0, and the failing leg is host evidence.
- **Toolchain and checkout:**
  - `test-bake-user-unit-check`: no musl std for Fedora cargo;
  - `test-upstream-latest`: a worktree `.git` file, where CI uses a full clone.

## 3. Gate tier on `main` + #176: `98-drift-checks.sh`, 40 checks red (11-29: 39)

189 violation lines across 40 checks. The 11-29 table is on `claude/coord-main-red-census-20261129`; some checks recur (ratchets, archive, doc refs, var closure, module length, static linkage), and others are new.

### Fixed by an open PR

| Check | PR |
|---|---|
| `check_bootstrap_sync` (7 surfaces) | #177 + bootstrap#35 |
| `check_names_registry`, `check_manual_ledger`, `check_ai_manifests_fresh`, `check_ai_metadata_fresh` (stale projections) | #178 |
| `check_blade_coverage` (`k3s-agent` unclassified) | #192 |
| `check_shellcheck` (`selinux-rdp.sh`) | #160 |
| `check_native_lint` (`tools/native` cargo check) | #142, #145; the replica also lacks musl std |
| `check_edge_status` (`can't find crate for std`) | replica only (musl std) |

### Operator

| Check | Question |
|---|---|
| `check_legibility_ratchet` (tracked_files 4681/4397, ps_lines 34895/33043, shell_lines 65347/62131, …) | 1 |
| `check_docs_ratchet` (713 unmigrated narrative blocks > ceiling 0) | 1, same mechanism |
| `check_no_duplicate_value_key` (drift from `value-dup-baseline.tsv`) | 1, re-baseline |
| `check_static_linkage` (`wayvnc` dynamically linked) | as on 11-29: rebuild static or a justified exemption |
| `check_rust_categories` (ownership audit) | as on 11-29: review of the owner table |

### Real, operator-free, no PR yet

| Check | Finding | Plan |
|---|---|---|
| `check_ports_bound` | `rpc_igpu` is allocated, but nothing binds `MIOS_PORT_RPC_IGPU` | bind it in its consumer, or drop the allocation |
| `check_preset_roster_complete` | `mios-k3s-cluster-config.service` has no preset decision (**#194**). Still open: `mios-mesh-lanes`, `mios-primary-inference-proof`, `mios-shared-inference-proof.{service,timer}` (boot policy is a product call) and the orphan `enable pcsd.service` | decide boot policy for the rest |
| `check_unit_dependency_closure` | `mios-pgvector-major-upgrade.service` `Requires=` the missing `mios-shared-data@pgvector.service` | ship the template or drop the dependency |
| `check_var_closure` | `MIOS_CEPH_ETC` and others are referenced but not emitted | emit from the SSOT or stop referencing |
| `check_github_slug_casing` | `.devcontainer/codespaces/startup.sh:69` uses `MiOS-Developer` (from #134) | **#193** |
| `check_agentpipe_mypy` | `mios_pipe/memory/pg.py:71` returns `Any` | type the return |
| `check_module_length` | `routing/agent_call.py` 1126 > 1093 (and others) | split, as on 11-29 |
| `check_redact_coverage` | schema table `portal_client` is in neither redact nor exempt (#175) | classify it |
| `check_doc_refs_resolve` | 38 stale references | fix the references |
| `check_legacy_archive` | `.devloop/handoff/mios-*.bundle*` exclude matches nothing | drop the entry, then regenerate the archive once |
| `check_version_ssot`, `check_toml_projection`, `check_roadmap_index`, `check_task_store`, `check_coordination_hygiene`, `check_projection_coverage`, `check_build_tool_dispatch`, `check_hint_coverage`, `check_no_hardcode`, `check_no_hardcode_version`, `check_target_languages`, `check_template_self_conformance`, `check_test_hermeticity`, `check_negatives_are_effective`, `check_resolver_twin_equivalence`, `check_resolver_shell_equivalence` | one finding each; see `98-drift-checks` output | triage; the resolver-twin pair may share #186/#190's secret-filter cause, so re-run after those land |

**`tests/drift-gate-negatives.sh`:** red (699 s), again as a cascade, as on 11-29. It refuses to probe checks that are already red on the clean tree (for example `check_no_hardcode is red before the probe`; `mios-hardcode-lint` reports 57 violations), so it clears as the checks above do. Its harness bug, a mutation left behind when it is stopped, is #143; this run reproduced it (`mios-stage-oci-archive` left at 0644).

**Gate tier:** 0 passed, 2 failed (`98-drift-checks.sh`, `drift-gate-negatives.sh`).
