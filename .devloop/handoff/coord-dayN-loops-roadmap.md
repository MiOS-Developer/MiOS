# Day-N loops roadmap (draft)

Status: draft for the ADR-0029 lease holder ("Local browser handoff"). This is a roadmap/ADR draft; the operator's answers to its four questions are recorded under Operator decisions.
Base: MiOS main `ac3ccbbdd`. Every path below is repo-relative to that commit and was read to confirm it.
Scope: the loops MiOS runs after Day-0 (first build, install, image): keeping images, packages, models, agent CLIs and the source tree current, checked and coordinated across the fleet.

Fleet rules these loops must respect, as the operator stated them:
- always pull latest;
- the tool-safe quantisation floor: q8_0 or better KV cache, Q4_K_M or better weights, Q8_0 for models under 4B parameters;
- never stop a compute node;
- ask the operator before any install, reboot or restart;
- ACLs and security settings are the operator's.

Merging to `main`, publishing `:latest` and booting VMs stay operator-gated (ADR-0029, `usr/share/doc/mios/adr/0029-agent-succession-and-interop.md:58`).

## 1. Image update cadence: build → sign → publish → bootc upgrade, with per-node operator OK

### Existing
- `[image]` (`usr/share/mios/mios.toml:9086-9111`): `ref = "ghcr.io/mios-developer/mios:latest"`, `core_ref` `:core`, `base = ucore-hci:stable-nvidia`. `[build.images]` (`:2282-2303`) sets the build order.
- **Build and publish.**
  - `.github/workflows/mios-ci.yml` runs on push to main, `v*` tags, PRs and dispatch (`:6-12`), with `PUBLISH: 'true'` (`:22`).
  - It tags `:latest`, `:version` and `:image_tag` and pushes them (`:452-486`).
  - The Forgejo pipeline mirrors to GHCR (`.forgejo/workflows/build-mios.yml:181-193`).
  - `Justfile:401-406` `publish` runs `podman push`.
- **Sign.**
  - CI signs keyless with OIDC and by tag: `cosign sign --yes "$tag"` (`mios-ci.yml:488-508`; core job at `:660-676`).
  - `automation/49-cosign-policy.sh` renders `[security.sigstore]` (`mios.toml:3091-3125`) into `policy.json`. It scopes `ghcr.io/mios-dev` and `ghcr.io/mios-developer` as `sigstoreSigned` with `key_paths` (`usr/share/pki/containers/mios-cosign{,-backup}.pub`).
- **Upgrade on a host.**
  - `uupd.timer` is enabled (`automation/50-uupd-installer.sh:564-597`). Its config sets `"bootc_args":["--download-only"]` (`:599`), so it stages updates and never applies them.
  - `usr/bin/mios-update` wraps `bootc upgrade --check`, `--apply` and `rollback`.
  - `mios-bootc-switch.path` → `usr/libexec/mios/bootc-switch-from-build.sh` covers the local-build switch. It refuses any non-localhost ref unless `MIOS_BOOTC_ALLOW_REMOTE=1`.
- **Rollback.** greenboot `MAX_BOOT_ATTEMPTS=3` (`usr/lib/greenboot/greenboot.conf:3`), and `usr/libexec/mios/sec/greenboot_gate.py:220-245` calls `bootc rollback`.

### Gaps
- **The published images would not verify against MiOS's own policy.** CI signs keyless (`mios-ci.yml:493-507`), but `policy.json` accepts only the two key files (`mios.toml:3108-3125`). CI also signs by tag, while 49-cosign-policy.sh's own error text requires digest signing.
- The Forgejo mirror and `just publish` push unsigned images. `usr/libexec/mios/mios-cosign-publish` (key-based signing) is called by no workflow or recipe.
- **Upgrades are not forced through the policy.** Task 2140 (pending) records that there is no `--enforce-container-sigpolicy` yet.
- **No fleet upgrade loop.** There is no rolling or canary order and no per-node operator-OK gate. Task 3559 (pending, fleet staged rollout with a disruption budget) expects a `[fleet.rollout]` table that does not exist. Task 3214 (HITL approval) is planned only.
- **No scheduled rebuild.** The only cron workflows are `machine-os-mirror` and `url-probe`, so the image goes stale between pushes to main.
- **Contradictions:**
  - `usr/libexec/mios-verify:76` expects `bootc-fetch-apply-updates.timer`, which the preset disables in favour of uupd.
  - `ROADMAP.md:1039` says `PUBLISH: 'false'`, while the workflow says `'true'`.

### Proposed loop
1. **Fix signing first,** because nothing downstream is safe without it. Sign by digest with the operator-held key through `mios-cosign-publish`, from every publish path (GitHub, Forgejo, `just publish`). Do not add the keyless identity to `policy.json` (decided: operator key only); replace the keyless steps in `mios-ci.yml`. A gate fails any publish path that pushes without signing.
2. **Enforce the policy on upgrade** (task 2140): `bootc upgrade` and `bootc switch` verify against `policy.json`.
3. **A scheduled rebuild.** The build slot holder (section 6) rebuilds from fresh `main` and fresh upstream daily, plus on every push to main. Each build is published with a digest, a version tag and an SBOM.
4. **Fleet rollout with per-node operator OK** (task 3559), driven by a `[fleet.rollout]` SSOT table that lists the nodes in order (canary first) and a disruption budget.
   - On each node, uupd keeps `--download-only` to stage the update.
   - The Portal and `mios update --fleet` show every node's staged digest.
   - The operator approves node by node; only then does that node run `bootc upgrade --apply` and reboot or soft-reboot.
   - The next node waits until greenboot passes on the previous one.
   - Compute nodes are never stopped without that OK.
5. **Fix the two contradictions** (`mios-verify:76` and `ROADMAP.md:1039`).

## 2. "Always pull latest" for images, packages and models, with the tool-safe floor

### Existing
- **Container images.** `podman-auto-update.timer` is enabled (preset `:37`), and most Quadlet `Image=` values are `:latest` or `:main`. `AutoUpdate = "registry"`, however, is set on only 5 units (`mios.toml:16180`, `16293`, `16439`, `16870`, `17191`). Bound images are linked in `usr/lib/bootc/bound-images.d/`.
- **Build inputs.** These float to newest, checksum-verified:
  - `automation/lib/upstream-latest.sh`;
  - `tools/native/mios-bake-plan/src/latest.rs` with `[build.float]` (`mios.toml:12334-12344`, `pinned_refs = []`) and `[build.bake_refs]`.
  
  `[build.pins.*]` is a fallback only.
- **Models.** `[[ai.firstboot_models]]` (`mios.toml:20061+`) pulls from Hugging Face `resolve/main`. `usr/libexec/mios/mios-models-firstboot` resolves the current commit and verifies each file's LFS sha256.
- **The tool-safe floor exists and is gated.**
  - `[llamacpp.tool_safe]` (`mios.toml:8159-8182`) sets `chat_kv = ["q8_0","f16"]`, `large_floor_rank = 4` (Q4_K_M), `small_floor_rank = 8` (Q8_0) and `large_min_params_b = 4.0`.
  - It is enforced by `tools/native/mios-gen/src/light_tiers.rs:273-305` and `:1172-1287` (`mios-gen tool-safe --check`, unit tests at `:1352-1416`), which `automation/98-drift-checks.sh:3785-3795` calls.
  - The llama.cpp KV cache is set to q8_0 at `mios.toml:8035`, `:8074` and in the tier rows, and all three model maps use `--cache-type-k/v q8_0`.

### Gaps
- **Small reasoning models (decided: Q8_0 for every model under 4B).** The floor gives a model under 4B Q8_0 only when it is not a reasoning model (`light_tiers.rs:280`: `if small && !f.reasoning`), as documented in the `[llamacpp.tool_safe]` comment. The operator chose Q8_0 for every model under 4B, so the exception goes (see Operator decisions).
- **The heavy lanes are outside the floor check.** vLLM `kv_cache_dtype = "fp8"` (`:9302`) and SGLang `"fp8_e5m2"` (`:9318`) are not judged by `tool-safe`.
- **Quant is self-declared.** The `[llamacpp.gguf.*]` rows are trusted; no gate reads the GGUF header's `file_type`, so a mislabelled file passes.
- **Only one model map is checked.** `tool-safe` judges `[llamacpp].config` (`mios-llm-light.yaml`) but not `llama-swap.yaml`, which happens to be byte-identical today.
- **Models are never re-pulled.** `ConditionPathExists = "!/var/lib/mios/.models-firstboot-done"` (`mios.toml:1194`) stops the fetch after its first success, and there is no refresh timer.
- **Pinned images go against "always latest":** tetragon `v1.8.0` (`:16297`), forgejo `17.0.1` (`:16357`), firecrawl `v1.0.0` (`:17127`) and pgvector `pg18` (`:16968`). Some may be held for a reason; none states one.
- **Old namespace.** `ghcr.io/mios-dev/mios-node` and `mios-micro` remain (`:16848`, `:16034`).
- **Nothing enforces "latest".** No gate requires `AutoUpdate=registry` or a floating tag.

### Proposed loop
1. **A "latest" gate,** `check_pull_latest`. Every Quadlet image either floats (`:latest` or a channel tag, with `AutoUpdate=registry`) or carries a stated hold reason in SSOT, for example `[images.holds.<name>].reason`. The gate's negative control plants an unexplained pin.
2. **A model refresh loop,** `mios-models-refresh.timer`, which checks and reports.
   - It compares each `[[ai.firstboot_models]]` entry's upstream commit with the installed one.
   - It stages newer files to `/var` and verifies their sha256.
   - It runs `tool-safe --check` against the staged GGUF header (read from the file, not the declared row).
   - It swaps them in only after the operator OKs a restart of the serving lane, and never stops a compute node.
3. **Harden the floor.**
   - Read the quant from the GGUF header.
   - Add the vLLM and SGLang KV types and every model map to the check.
   - Apply `small_floor_rank` to reasoning models under 4B (decided).
4. **Package and build inputs** already float. Add a scheduled rebuild (section 1) so "latest" actually reaches the image.

## 3. mios-pull: the source/root sync loop

### Existing
- `usr/bin/mios-pull` (144 lines):
  - runs `git -C / fetch --depth=1 origin <branch>`, then `reset --hard FETCH_HEAD`;
  - refreshes `/var/lib/mios/mios-bootstrap` and runs `seed-merge.sh`;
  - runs `automation/56-fonts.sh` and `62-oh-my-posh.sh`;
  - then runs sysusers, tmpfiles and daemon-reload, through nsenter when systemd is nested.
  
  `--check` only reports the diffstat.
- `etc/profile.d/50-mios.sh:927-933` defines `mios pull`, which resets `/mnt/m` to origin/main. `usr/libexec/mios/forge-firstboot.sh:105-126` repoints the `/` origin at the local Forgejo, so a push triggers the runner, then the sentinel, then the `mios-bootc-switch` loop.

### Gaps
- **The flag in AGENTS.md doesn't exist.** `AGENTS.md:194` tells agents to run `mios-pull --hard`, but the script exits 2 on any unknown flag (`usr/bin/mios-pull:42`).
- **It writes `/` directly.** It runs `reset --hard` on `/` of an immutable bootc root, and `forge-firstboot.sh:122` itself warns about a read-only `/`. On a real bootc host only the `/etc` and `/var` parts can change; `/usr` changes only through an image.
- **`MIOS_REPO_URL` is printed but never used.** It defaults to the old `github.com/mios-dev/MiOS.git` namespace, while the fetch goes to `origin`, which may be Forgejo after forge-firstboot.
- **No checks.** There is no commit or signature check, no timer and no approval gate.
- **The verbs don't line up.** The `pull` verb is declared `surface = "windows"` with no `cmd` (`mios.toml:2780`), and `update` goes to bootc.

### Proposed loop
1. **Split the meaning.**
   - `mios pull` syncs the source checkout (a dev tree such as `/mnt/m` or the forge repo).
   - `mios update` is the only way `/usr` changes, through a signed image (section 1).
   - `mios-pull` on a bootc host refuses to touch `/usr` and applies only the `/etc` overlay, the `/var` seeds and the re-runnable automation.
2. **Fix the documented contract.** Either implement `--hard` as documented, or correct `AGENTS.md:194`. Make the script fetch `MIOS_REPO_URL` (the SSOT `[urls].repo`), and verify the fetched head against the expected remote.
3. **A check-only timer,** `mios-pull-check.timer`, that reports how far behind `origin/main` a host is (always pull latest, made visible). Applying stays an operator-run action.

## 4. Agent CLI updates

The B550 symptom: the coding-agent CLI's self-update fails because `/usr/lib/mios/agent-cli/npm` is read-only. That is by design. `/usr` is the immutable image, so a self-update there can never succeed.

### Existing
- `usr/share/mios/mios.toml:4437` `[agent_cli]`: `linux_prefix = "/usr/lib/mios/agent-cli"`, `node_min_major = 22`, and a `tools` list. The npm entries are claude, codex, gemini, copilot and opencode; agy is native, aider is a Python tool.
- `usr/libexec/mios/mios-mcp-server:2303-2334` `_install_agent_clis()`. It runs `npm install --global --prefix <prefix>/npm` with the package names only, no `@version` (`:2314`). It then installs aider with `uv tool install` and agy with its `install.sh`, and runs `chmod -R a+rX`. It requires root (`:2305`).
- `mios-mcp-server:2147-2166` writes the `/usr/bin/<name>` wrappers, which exec `mios-mcp-server --launch-agent <name>`. The real binary is resolved at `:2905`. `mios agents --install` reaches this through `usr/bin/mios:647-653`.
- It is baked at image build in `usr/share/mios/base/Containerfile:61-72` and `automation/72-hermes-agent.sh:450-459`.
- Writable places that already exist: `/var/usrlocal` (`usr/lib/tmpfiles.d/50-mios.conf:281`), `/var/lib/mios/agents` (uid 1000, `:34`), and systemd-sysext (enabled in `usr/lib/systemd/system-preset/90-mios.preset:89`; packed by `tools/mios-sysext-pack.sh`).
- Update hooks that already exist: `uupd.timer` (`automation/50-uupd-installer.sh:575-581`) and `mios update` → `usr/bin/mios-update` (bootc).

### Gaps
- No version pins. The npm packages are unpinned, and agy comes from an unpinned `install.sh` (`mios.toml:4450`). An image therefore bakes whatever was newest at build time, and nothing records which version that was.
- Nothing turns off the CLIs' own self-updaters. A search of `etc/`, `usr/` and `automation/` finds no `DISABLE_AUTOUPDATER`, `NO_UPDATE_NOTIFIER` or managed setting. Every launch tries a write into read-only `/usr` and fails.
- No agent-CLI update path between image builds. `mios-mcp-server:2908-2910` already reports one result of a root-run self-update: a 0700 binary that ordinary users cannot run.
- `usr/libexec/mios/install-ai-clis.sh` is a legacy path, called only from `build-mios.ps1:8536`. It reads the nonexistent `[packages.ai].npm_globals`, falls back to hardcoded names (`:46-47`) and installs into `/usr/local`, so it contradicts `[agent_cli]`.

### Proposed loop
1. **Pin and record.** The image bake resolves each CLI's newest version (always pull latest) and writes the resolved versions to a build manifest next to the SBOM. Every image then states exactly what it carries.
2. **Turn off the self-updaters** from SSOT, for example `[agent_cli].self_update = false` projected into the launch environment by `--launch-agent`. A CLI then never tries to write to `/usr`.
3. **A MiOS-managed update between image builds.** Install newer CLIs into a writable prefix declared through tmpfiles, for example `/var/lib/mios/agent-cli`, which follows Law 2 (NO-MKDIR-IN-VAR). The update runs as a dedicated non-root user, verifies each package's npm integrity hash, then switches a `current` symlink atomically. The `--launch-agent` resolver prefers that prefix when its version is newer than the baked one, and falls back to `/usr`. (Decided: the writable /var prefix. The sysext alternative is dropped.)
4. **Operator OK.** Updating is a timer that checks and reports only. Applying runs as `mios agents --update`, an operator-approved verb, with no automatic install.
5. **Remove `install-ai-clis.sh`,** or rewrite it to read `[agent_cli]`.

## 5. Drift gates and checks as scheduled loops

### Existing
- The source-tree gates:
  - `automation/98-drift-checks.sh` and `automation/99-postcheck.sh`;
  - `tests/run-suites.sh` with the tiers `lint`, `unit` and `gate` from `[ci.tiers]` (`mios.toml:20214`);
  - the suite registry `tools/ci-suites.py`;
  - `just drift-gate` (`Justfile:116-189`), plus a native twin, `miosd drift-check` (`src/mios-rs/miosd/src/main.rs:714`).
- On-host checks:
  - two that run at boot only: `mios-verify-root.service` and the fs-verity check `mios-verify.service`;
  - greenboot checks under `usr/lib/greenboot/check/{required,wanted}.d/`;
  - one on a schedule: `mios-ras-check.timer` (hourly hardware errors).

### Gaps
- No live-host drift or conformance timer. The 25 shipped timers (`usr/lib/systemd/system/*.timer`) cover backups, GC, embeddings, credentials, tailscale and RAS, and none of them checks drift.
- `[drift_monitor]` (`mios.toml:3717`, `enable = false`) measures drift in agent verdicts, not in the OS. `[drift]` (`:3814`) configures the source linter.
- The gates run only in CI or by hand, against a source tree, never against a deployed `/`.
- The `just drift-gate` suite list differs from `[ci.tiers]` and skips the cargo golden test when cargo is absent (`Justfile:136-143`).
- `[tests].max_checks_without_negative = 44` (`mios.toml:20137`) admits that 44 checks have no negative control. Task 974 (HOLLOW-01, in progress) records that 55 of 76 drift checks are a constant pass.

### Proposed loop
1. **One suite list.** `just drift-gate` becomes a thin call to `tests/run-suites.sh gate`. A gate fails if the two lists ever differ.
2. **A host conformance timer,** `mios-conformance.timer`, read-only, for example daily. It runs the checks that apply to a deployed `/`: the root-as-git state, the tmpfiles and sysusers conformance, the bound-image presence, the SSOT resolver closure, and the greenboot required set. It writes the result to pgvector events and to the Portal, and never fixes anything by itself (security and ACLs are the operator's).
3. **A source-tree loop on the coordinator.** The build slot (section 6) runs `lint`, `unit` and `gate` against fresh `main` on a schedule and on every push, using the CI fallback (section 7). This is not limited to PR time.
4. **Ratchet the hollow checks.** Drive `max_checks_without_negative` down to 0, tied to task 974.

## 6. ADR-0029 coordinator lease and fleet build slots

### Existing
- ADR-0029 (`status: proposed`) specifies an `agent.lease` with holder, duration, renew, successors, state and handoff (`:55-96`).
  - Only the holder pushes the PR branch, commits on the integration branches and assigns lanes.
  - Holding the lease grants no operator authority (`:58`).
- Phase 1 is implemented in `tools/native/mios-agent-relay/src/main.rs:668-1330`: the acquire, renew and release handler at `:1081-1182`, the verdict probe from `:1262`, and tests with planted negatives at `:4813-5379`. The MCP `lease` tool is at `usr/libexec/mios/mios-mcp-server:1634`.
- SSOT: `[mcp.agents.succession]` (`mios.toml:4425-4435`) sets the timings (5400 s / 1800 s / 600 s), but `preferred_holder = ""` and `successors = []`.
- Build serialisation is a host-local flock: `usr/lib/mios/heavy-lock.sh`. Its callers are `mios-portal-build`, `win/xbox/build.py`, `tools/lib/ci-runtime.sh` and miosd shaderglass.
- `[bootstrap.dev_vm]` (`mios.toml:12848-12860`) names MiOS-DEV as "the builder". `automation/mios-build-builder.ps1:254-255` is the only remote-podman use.

### Gaps
- The lease is convention only. No git hook, no `.claude` hook, no CI step and no gate refuses a push or commit by a non-holder. `.claude/settings.json` only denies the merge tools.
- No succession is configured: there is no preferred holder and no successors. ADR-0029 is not accepted, and no task in `tasks.jsonl` covers it.
- Build slots:
  - There is no cross-host build lock, build queue, build-host registry or `podman farm`.
  - The heavy lock has three different paths in SSOT (`mios.toml:10877`, `:15174`, `:19680`), so two builders on one host can still overlap.
  - There is no `[fleet]` table, although pending task 3559 expects `[fleet.rollout]`.
- B550 and MiOS-DEV now both build, and nothing stops them from building the same lane at the same time or publishing over each other.

### Proposed loop
1. **ADR-0029 is accepted** (operator decision, 2026-11-29). `preferred_holder` is the current lease holder; the holder proposes `successors` for operator OK. The operator flips the ADR status.
2. **Enforce the lease where pushes happen.** Add a pre-push check, a shipped git hook plus the same check in the Forgejo pipeline. It refuses a push to the integration branch or the bootstrap integration branch unless the relay says the pusher holds the lease. Pushes to `main` stay operator-only.
3. **One heavy-lock key.** Collapse the three heavy-lock paths into one SSOT key for each host.
4. **A fleet build-slot table** `[fleet.build_slots]`: which hosts build (MiOS-DEV, B550), what each may build (lanes and image profiles), and how many slots each has. A slot is taken through the relay (the same mechanism as the lease, with `exclusive` per lane), so one image tag is built and published by one slot at a time.
5. **Publish only from the slot holder,** and only after the operator OKs `:latest`.

## 7. CI fallback when GitHub Actions is unavailable

GitHub Actions is billing-locked on the MiOS-Developer organisation (since about 05:44Z on 2026-11-29), so no GitHub CI runs.

### Existing
- `.github/workflows/mios-ci.yml` runs these jobs:
  - machine-os-mirror;
  - drift-gate (`lint`, `unit`, `gate` and cargo fmt/clippy/test, `:220-240`);
  - portal-artifact;
  - build (OCI build, rechunk, push, cosign);
  - build-core;
  - smoke-test;
  - artifact-plan and artifact-boot (QEMU and Secure Boot boot test).
- Also on GitHub: `machine-os-mirror.yml` (daily) and `url-probe.yml` (weekly).
- The self-hosted pipeline, `.forgejo/workflows/build-mios.yml`, runs on `runs-on: mios-self-hosted` on pushes to main.
  - It runs the same three tiers, builds the image, records `/var/lib/mios/forge-runner/last-build.txt` and mirrors to GHCR.
  - It is served by `mios-forgejo-runner.container` and `[services.forge]` (`mios.toml:11867`).
- Local equivalents: `tests/run-suites.sh lint|unit|gate`, `just build`, `just lint`, `just cicd` and `usr/bin/mios-build`.

### Gaps
- The Forgejo pipeline has no cargo fmt, clippy or test step: `cargo` appears 0 times in `build-mios.yml`.
- It also lacks rechunk, cosign signing, build-core, the smoke test, the QEMU and Secure Boot boot test, and the machine-os mirror. A green Forgejo run therefore proves less than a green GitHub run.
- `.forgejo/workflows/url-probe.yml:11` asks for `runs-on: ubuntu-latest`, which the runner does not advertise, so that job never runs.
- The runner image `code.forgejo.org/forgejo/runner:latest` is unpinned and runs `--privileged`. That is a security setting for the operator to review.
- There is no single "run all of CI locally" target.

### Proposed loop
1. **Parity:** one CI definition. The Forgejo pipeline calls the same steps as `mios-ci.yml`, generated from one SSOT list (`[ci.tiers]` plus a `[ci.jobs]` table), with a drift check that fails when the two workflows' job sets differ. The cargo, rechunk, cosign, smoke and boot-test steps come first.
2. **`just ci`:** one local target that runs everything the Forgejo pipeline runs, so a build slot can run CI with no forge at all.
3. **Fallback order:** GitHub Actions, then the Forgejo runner on a build slot, then `just ci` on the coordinator's slot. A run records which path produced it, and a merge needs a green run from at least one complete path.
4. **Fix `url-probe.yml`'s label;** pinning the runner image is the operator's decision.

## Roadmap order

The order follows dependencies: a loop that publishes or applies changes needs the trust and coordination loops under it first. "Operator" marks a step that is the operator's decision, not an agent's.

| # | Task | Loop | Depends on | Existing task |
|---|---|---|---|---|
| D1 | Fix the CI fallback so a green run exists while GitHub Actions is locked: Forgejo parity for cargo, plus a `just ci` target, plus the `url-probe` label | 7 | none | 1020, 3554 |
| D2 | Enforce the coordinator lease at push time (pre-push hook and the same check in Forgejo); record ADR-0029 as accepted with the current holder as preferred holder; successors proposed for operator OK | 6 | operator | none, new |
| D3 | `[fleet.build_slots]` plus one heavy-lock key per host; slots taken through the relay; publish only from the slot holder | 6 | D2 | 3143, 3619 |
| D4 | Sign by digest with the operator key on every publish path, plus a gate that refuses unsigned publishes; replace the keyless CI signing (decided: operator key only) | 1 | D1 | 3536, 2604 |
| D5 | Enforce the signature policy on `bootc upgrade` and `bootc switch` | 1 | D4 | 2140 |
| D6 | Scheduled image rebuild on the slot holder (daily plus on push), with digest, version and SBOM | 1, 2 | D3, D4 | 3359 |
| D7 | `[fleet.rollout]` with per-node operator OK, canary first, greenboot-gated and compute-node-safe; `mios update --fleet` plus a Portal view | 1 | D5, D6 | 3559, 3214 |
| D8 | `check_pull_latest` gate plus `[images.holds]` reasons; retire the old-namespace refs | 2 | none | none, new |
| D9 | Harden the tool-safe floor: read the GGUF header quant, cover the vLLM/SGLang KV and every model map, apply Q8_0 to every model under 4B, reasoning included (decided) | 2 | none | none, new |
| D10 | `mios-models-refresh.timer` (check, stage, verify, swap on operator OK) | 2 | D9 | none, new |
| D11 | Agent-CLI loop: record the resolved versions at bake, turn off self-update from SSOT, a writable `/var/lib/mios/agent-cli` (decided) with `mios agents --update` on operator OK; retire `install-ai-clis.sh` | 4 | D6 for the bake record | none, new |
| D12 | `mios-pull`: split pull from update, fix `--hard` and `MIOS_REPO_URL`, add `mios-pull-check.timer` | 3 | D5 | none, new |
| D13 | Drift loops: one suite list, `mios-conformance.timer` (read-only, reported to pgvector and the Portal), the source gate on a schedule on the slot holder | 5 | D1, D3 | 974, 2796, 2797 |
| D14 | Drive `max_checks_without_negative` to 0 | 5 | D13 | 974 |

Fix now, independent of the loops:
- `usr/libexec/mios-verify:76` checks a timer the preset disables;
- `ROADMAP.md:1039` says `PUBLISH 'false'` where the workflow says `'true'`;
- `AGENTS.md:194` documents a `mios-pull --hard` flag that doesn't exist.

Each roadmap task above should be added to `tasks.jsonl` through `mios-task add`, with its acceptance criterion and both controls, once the lease holder accepts this draft. This draft adds no task records itself.

## Operator decisions (2026-11-29, about 19:52Z)

The operator answered the four questions this draft asked. They were relayed through the Monitor session and confirmed by the operator in this session.

1. **Signing identity: operator key only.**
   - Every publish is signed by digest with the operator key through `mios-cosign-publish`, from the build-slot holder only, after the operator OKs it.
   - CI's keyless identity is not added to `policy.json`. The keyless `cosign sign` steps in `mios-ci.yml` are therefore replaced, not kept beside the key.
2. **Small models: Q8_0 for every model under 4B.**
   - The reasoning exception at `tools/native/mios-gen/src/light_tiers.rs:280` (`if small && !f.reasoning`) is removed, so `small_floor_rank` applies to reasoning models too.
   - The `[llamacpp.tool_safe]` comment in `mios.toml` changes to match.
   - Any under-4B reasoning model now at Q4_K_M must move to Q8_0, or the gate fails.
3. **Agent-CLI updates: a writable /var prefix.**
   - The prefix is `/var/lib/mios/agent-cli`, declared through tmpfiles.
   - Updates are installed by a dedicated non-root user, with npm integrity checks and an atomic `current` symlink.
   - The `--launch-agent` resolver falls back to the baked copy in `/usr`. The sysext alternative is dropped.
4. **ADR-0029: accept; the current coordinator holds.**
   - `preferred_holder` is the current lease holder ("Local browser handoff").
   - The holder proposes `successors` for operator OK.
   - Flipping the ADR's `status` to accepted is the operator's edit (ADR-0029 `:25`: "An agent never flips this record to accepted").
