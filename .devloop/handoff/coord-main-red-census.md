# Census of red suites, checks and tests on MiOS main (12-10 re-run)

- **Base:** `main` at `32ff81905` (Merge #163). The 12-10 task named `8bdb5a6ce`, but `main` moved during the run, so this census is of the newer head.
- **Since then:** `main` moved to `d86c8dc28` (#165–#180). Those merges fix none of the reds below: the 3 suites are still untiered, the projections are stale again in 6 files (#178 updated), and the miosd self-test is unchanged.
- **Compared against:** the 11-29 census on `claude/coord-main-red-census-20261129`, `main` `ac3ccbbdd`.
- **Purpose:** every red step, marked *still red*, *now green* or *newly red* against 11-29, with the PR that fixes it or the question that blocks it.

## Operator questions (answer these first)

1. **Legibility ratchet re-baseline.** `check_legibility_ratchet` is above its floors and keeps growing: tracked files were 4397 against a floor of 3250 on 11-29, and are 4681 now. The options:
   - re-baseline the floors to today's counts;
   - keep the floors and open a reduction plan;
   - choose an approval mechanism for raising a floor, which is what `check_ratchet_direction` waits on.

   This was #122's open ruling on 11-29, and nothing has been decided since.
2. **Hermes and Python 3.15** (seen on `8bdb5a6ce`, re-checked in §2). `test-code-server-bake` fails because the baked Hermes requires Python < 3.14, while CI's machine-os 6.2 image ships 3.15.2. The options:
   - pin the Hermes venv to a 3.13 interpreter that is baked into the image;
   - wait for a Hermes release that supports 3.15;
   - exempt the suite until then, with a dated reason.
3. **miosd tool resolution vs test fixtures.** `drift::selftest::negative_test_coverage_maps_native_exit_both_ways`, added by #163, fails under CI's `cargo test --workspace`. `audit::native` tries the test binary's own checkout before the fixture root, and that workspace build includes the real `mios-gate`, so the fixture stand-in is never run. The fix is a design choice for the #163 author:
   - **A:** inject the tool through `DriftCtx`, as a test-only override;
   - **B:** look in the checked tree's own build before the caller's checkout. This changes which `mios-gate` a host drift check runs.

   Setting `MIOS_GATE_BIN` in the test races with the version and hardcode tests, which resolve the same tool.
4. **CI is still billing-locked.** Every job on every PR, and on `main`, fails within seconds with `runner_id 0` and no steps. Until that is fixed, every PR below is proved only by this replica, and the Integrator has no CI signal to land on.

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
| Gate tier | red (39 checks + negatives harness) | see §3 | see §3 |

## Open PRs from this census (all drafts; the Integrator lands them)

| PR | Fixes | Proof (local CI replica) |
|---|---|---|
| #142 | `mios-gen` clippy 1.100 (native build, native clippy) | clippy `-D warnings` green; `mios-gen` 709/0; planted lint fails |
| #143 | `drift-gate-negatives.sh` restores file mode; two cases restore under every exit | planted mode change caught; tree restored |
| #144 | `test-agent-pipe-scheduling` budget is relative to `ast.parse`, not wall-clock | 10/10 pass vs 0/10; planted superlinear check fails at 4.61x |
| #145 | `cargo fmt` in both workspaces (rebuilt on `32ff81905`) | both `--check` green; planted misformat named |
| #160 | `selinux-rdp.sh` shebang + SC2034 | lint-shell green; `test-selinux-rdp` 8/8 |
| #162 | `test_sync-bootstrap` expects the 4 identity mirror keys | 6/6; dropping a key from the SSOT fails it |
| #164 | `test-blade-port-wiring` expects the port placeholder in templates | 12/12; planted literal fails |
| #168 | `test-searxng-endpoint-ssot`: templates hold `${MIOS_PORTS_SEARXNG:-N}`, and literals are asserted on bake output (systemd v258/v262 and Quadlet v6.2.1 never expand `:-`) | 74/74 vs 3 failing; 3 plants fail |
| #176 | registers the 3 untiered suites | check green (661 suites); removing one is named |
| #177 + bootstrap#35 | Law 15: 7 drifted mirror surfaces; `[identity]` takes bootstrap's neutral values (operator ruling) | `bootstrap-sync --check` green only as a pair (16 files, 2 tables, 11 keys) |
| #178 | stale projections (merged with `d86c8dc28`) | CI generated step clean on the branch; 6 files drift on `main` |
| #181 | `test-audio-tts-piper`: same template/bake split as #168 | 45/45 vs 3 failing; 3 plants fail |

**Merge order:** #142 first (it unblocks the native build). Then #145 and #176. #168, #176, #177 and #178 all carry corpus rows: whichever lands later needs a corpus-only re-sync.

## 2. Unit tier (in progress)

The unit tier cannot start on `main` (§1, `ci-suites --check`), so it is being measured on `main` + #176. Two earlier attempts were thrown away because their environment was wrong: the native catalogue was not installed where `55-native-build` puts it (`/usr/libexec/mios/mios-gen`, `miosd`, the canonical symlinks). That produced dozens of false "required native artifact missing" reds.

The valid run installs the catalogue with CI's own `55-native-build.sh` (from `main` + #142 + #145) and is still running. This section will list each red as real, environment-only or replica-limited, with its PR or plan.

Confirmed real so far:
- **`test-blade-port-wiring`:** #164.
- **`test-searxng-endpoint-ssot`:** #168.
- **`test-audio-tts-piper`:** #181.
- **`test-bootstrap-sync-parity` and `test_sync-bootstrap`:** #177 + bootstrap#35 and #162.

## 3. Gate tier (pending)

Measured after the unit tier, on the same tree. For comparison, `8bdb5a6ce` with an incomplete native install showed 175 drift violations. That count includes environment artefacts (for example `check_no_hardcode`: native `mios-hardcode-lint` missing) and is not a baseline.

Already known:
- **`check_bootstrap_sync`:** 7 surfaces. #177 + bootstrap#35 make it green as a pair.
- **`check_legibility_ratchet`:** operator question 1.
