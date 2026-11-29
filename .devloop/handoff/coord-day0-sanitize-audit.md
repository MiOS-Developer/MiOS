# Day-0 sanitize audit: host and person residue blocking a clean Day-0

Audit and plan only. No fixes are in this branch; they land after the combined merge.

- **Commits audited:** MiOS `main` at `ac3ccbbdd`; mios-bootstrap `main` at `bf7b1ba`.
- **Method:** five read-only audits, one per residue class, run in parallel. The highest-severity rows were then re-checked by hand against the tree.
- **How to read the tables:** line numbers are as of the commits above. `B:` marks a path in mios-bootstrap. **Both** marks a surface that mios.git mirrors into mios-bootstrap (`[bootstrap.sync]`), so its fix must land in mios.git and then be synced (Law 15).
- **Secrets:** a scan for real tokens, private keys and Wi-Fi PSKs in tracked files found none. Personal data below is named, not reproduced: email local-parts are redacted, and no values are copied.

## Summary

The defect that blocks a new operator most is an identity split. `[identity].username` defaults to `"user"`, and `automation/11-user.sh` creates that account and **deletes** `mios` whenever the login is not `mios`. About 45 shipped files still hard-code the login `mios` or `/var/home/mios`. For any operator not named `mios`, that includes:
- system units (`User=mios`), which fail with `217/USER`;
- the home skeleton, which seeds a home nobody owns;
- the coderun sandbox and its fapolicyd rule, which point at a missing directory;
- reset, backup, doctor and restart, which act on the wrong account.

Second is the repository/registry org split. `mios-dev`, `mios-developer`/`MiOS-Developer` and `MiOS-DEV` are all in use, and the SSOT itself disagrees with itself. A new install can therefore pull its image or repo from a different org than CI publishes to.

Third is real personal and fleet data:
- the previous operator's Windows tailnet IP, shipped as a vendor default;
- the previous operator's phone and exit-node names and IPs, the real tailnet suffix, and their first name in shipped tests;
- in mios-bootstrap, committed RAG archives full of their name, GitHub handle and home paths;
- an exported AMD driver store and Xbox answer-file values from one machine.

## A. Critical blockers in shipped code: fix first

| # | file:line | what | why it blocks Day-0 | SSOT-correct fix |
|---|---|---|---|---|
| A1 | `usr/share/mios/mios.toml:2618` (+ generated `automation/lib/globals.sh:4263`, `globals.ps1:4049`, `usr/share/mios/reference/env-baseline.txt:3848`; mirrored key in `B:mios.toml:314`) **Both** | `[network].win_tailscale_ip` = the previous operator's real tailnet IP | It is exported to every host as `MIOS_NETWORK_WIN_TAILSCALE_IP`. Once the LAN port-proxy consumes it (task_2095), every new install proxies to someone else's node. | Set the vendor default to `""`. Detect the address at runtime (`tailscale ip -4` / the Tailscale interface) and fail closed when it is empty. A real value belongs only in the host overlay `/etc/mios/mios.d/`. Regenerate the globals and env-baseline, then sync-bootstrap. |
| A2 | `usr/lib/sysusers.d/50-mios.conf:17-40` (`g mios 1000`, `u mios 1000:mios … /var/home/mios`, `m mios …`); `automation/11-user.sh:41-44` | Static `mios` login at uid 1000 | It conflicts with `[identity].username="user"`, so the build has to sed it out and `userdel` it. The cleanup is `rm … \|\| true` followed by a sed loop, so if that path is skipped, two accounts claim uid 1000. | Drop the static account from the vendor sysusers file. Render the identity user (and its group memberships) from `[identity].username` in every case, as `15-mios-custom.conf` already does for the non-`mios` path. |
| A3 | `usr/lib/tmpfiles.d/50-mios.conf:700,722-723` | `C /var/home/mios … /etc/skel`, Bibata icons, Geist fonts | The operator's real home gets no skeleton, icons or fonts. | Render a per-identity tmpfiles fragment at user-creation time (`/var/home/${username}`), or move these to `user-tmpfiles.d` with `%h`. |
| A4 | `usr/lib/systemd/system/llama-rpc-server.service:18`; `mios-finetune-serve.service:13,15`; `mios-ttyd-bash.service:21`; `mios-ttyd-powershell.service:22`; `mios.toml:1742` (`HF_HOME=/var/home/mios/...`) | `User=mios` and a fixed home in units | The units fail with `217/USER` once `mios` is deleted. | Use templated `@%i` units instantiated with `[identity].username`, or a drop-in rendered from it. Use `HF_HOME=%h/.cache/huggingface`. |
| A5 | `usr/lib/systemd/system/mios-wsl-runtime-dir.service:27-28`; `automation/34-render-quadlets.sh:16-18` | `getent passwd mios … \|\| exit 0`, `id -u mios` | On WSL it silently creates no `/run/user/1000`, and code-server picks the wrong uid. | Resolve the login via `MIOS_IDENTITY_USERNAME`, or look up uid 1000. |
| A6 | `mios.toml:12106-12107` → `globals.sh:993,996`, `globals.ps1:901,903`; `automation/lib/ws7-uki-fapolicyd-build.sh:69-78`; `usr/lib/fapolicyd/rules.d/80-mios-agent-codegen.rules:59-60`; `usr/lib/mios/agent-pipe/mios_isolation.py:615`; `usr/libexec/mios/mios-coderun-codemode:80`; `mios-coderun-session:46,60`; `usr/share/containers/systemd/users/mios-coderun-sandbox@.container:115` | `coderun_workspace_root = "/var/home/mios/coderuns"` | The sandbox bind root, the fapolicyd exec allow rule and the isolation path check all point at a nonexistent home. The sandbox fails, or execution is denied. | Derive `[paths]` from `/var/home/${identity.username}` through the overlay renderer. Use `%h/coderuns/%i` in the user quadlet. Make the fapolicyd rule a template that ws7 renders. `mios_isolation.py` should read `[paths]`. |
| A7 | `automation/overlay-builder.sh:90-95,116`; `build-mios.ps1:3195-3200,4173-4176,8301,8552-8555` **Both** | `install -d -o mios …`, `chown -R mios:mios`, `sudo -u mios podman info` | The build and WSL seed reconcile the wrong account, the operator's home is never seeded, and the podman probe fails. | Use `$MIOS_IDENTITY_USERNAME` / the resolved `[identity].username`. |
| A8 | `usr/libexec/mios/mios-day0-reset:36-38,74`; `mios-ai-reset:88,176`; `mios-cache-clear:63,190`; `mios-restart:64-65,90-91,122`; `mios-doctor:299-300,324`; `usr/bin/mios-backup:12-14` | Fixed `/var/home/mios` / `/home/mios` and `mios:mios` | **Day-0 reset itself** misses the real operator's state. Backup backs up nothing, and restart chowns to a missing user. | Resolve the identity user's home (`getent passwd "$user" \| cut -d: -f6`) and `user:group` from `[identity]`. |
| A9 | Org split inside the SSOT: `mios.toml` `[image]` `:9087-9110` and `[urls]` `:11758-11759` use `mios-developer`; `[bootstrap]` `:12830-12831` and unit `Documentation=` lines use `mios-dev`; `[[security.sigstore.scopes]]` lists both orgs (`:3114`, `:3122`) | Three spellings of one identity | Image, repo and signature scopes disagree, so a new install can pull from or verify against the wrong org. | Add one key (e.g. `[identity].github_org` / `[image].registry_namespace`) and derive every URL from it. Add a drift check that rejects any other spelling. |
| A10 | Org-split literals in the installers. MiOS: `installation/mios-install.sh:124,320,330-331,1372`; `installation/mios-common.sh:85,89,506,512`; `mios-common.ps1:196-197,885,893`; `build-mios.ps1:288,507-508,2793,8782`; `Justfile:17`; `Containerfile:61`; `.devcontainer/Containerfile:5`; `.github/workflows/mios-ci.yml:47`; `src/mios-portal/configs/common/mozconfig:14`. B: `Get-MiOS.ps1:9,58,87,247-248,474,524,2020-2021,3867,6507`; `bootstrap.ps1:68`; `bootstrap.sh:33`; `install.ps1:12`; `install.sh:12`; `field/lib/Get-MiOS-Backend.ps1:60,250,261,482,555,1341`; `field/autounattend/*` (Invoke-/Build-/MiOS-Provision*.ps1); `.github/workflows/build-iso.yml:191`; `.devcontainer/devcontainer.json:271`. **Both** | `ghcr.io/mios-dev/mios`, `github.com/mios-dev/...`, `raw.githubusercontent.com/mios-dev/...` as literals or `-Default` fallbacks | These entry points resolve to an org that disagrees with `[image]`/`[urls]`. | Resolve through `[urls]`, `[bootstrap]` and `[image]`. Where a pre-TOML bootstrap literal is unavoidable (the irm\|iex one-liner), keep exactly one, generated from the SSOT and drift-checked. |
| A11 | `B:var/lib/mios/artifacts/MiOSv0.3.0/*.tar.{gz,xz}` (5 files) and `B:var/lib/mios/snapshots/MiOSv0.3.0/{manifest,repo-rag-snapshot}.json.xz`; whitelisted by `B:.gitignore:96-97` (`!var/` `!var/**`) | Committed RAG/context archives | They are full of the previous operator's personal name, GitHub handle, home paths and Windows profile, ship to every operator, and are ingested as AI context. | Untrack them (and consider purging them from history). Generate at build or first boot. Narrow the whitelist to `.gitkeep`. |
| A12 | `B:mios.toml:233-235`; `B:.env.mios:10-11` (**Both**); `B:etc/mios/profile.toml:20-22`; `B:usr/share/mios/user-preferences.md:46-48` | `[identity]` pre-filled in the overlay (`user` / `User` / `mios` / `MiOS User`) | The overlay shadows the vendor values and suppresses the Day-0 identity capture. The three copies also disagree with each other. | Leave `[identity]` blank in the overlay so the installer prompts. Keep one vendor default in mios.git, generate `.env.mios` from it, and retire or generate `profile.toml`. |
| A13 | `B:mios.toml:1549-1553` (`[[autounattend.accounts]] password = "user"`); `B:mios.toml:1812` (`wipe_passphrase = "mios"`) | A plaintext default credential and a known passphrase on a destructive GRUB entry | Every new install ships a known login and wipe passphrase (Law 11). | Set both to `""` and resolve via `[identity].default_password`, an interactive prompt, or a value generated at flash time. |

## B. Fleet- and machine-specific residue (blocks or misleads a new machine)

| # | file:line | what | why | fix |
|---|---|---|---|---|
| B1 | `B:field/autounattend/MiOS-Xbox.xml:1577-1600+`; `presets/mios-xbox.xml:~692`; `MiOS-Xbox-Merged.xml:~692` (77 `<File>` lines) | One AMD X3D board's exported driver store, including per-machine hash directories | On any other host the files are missing, or the wrong drivers get injected. | Ship an empty `<Drivers>` template filled at build time by `Export-MiOSDrivers.ps1` / `New-MiOSAutounattend.ps1`. Untrack the generated `MiOS-Xbox-Merged.xml`. |
| B2 | `B:presets/mios-xbox.xml:21,570,598,670`; `MiOS-Xbox-Merged.xml` (same lines); `MiOS-Xbox.xml:15,547,1499,1571,560` | Time zone, `ComputerName`, an `AutoIsoFile` under a Desktop path and under `M:\`, the authoring host's build string, and the display name | Values from one machine and one person. `[locale].timezone` is `UTC`. | Render them from `[locale]`, `[identity]` and the install root using New-MiOSAutounattend's existing mapping. Put placeholders in the tracked template. |
| B3 | B: about 360 `M:\` literals: `Get-MiOS.ps1` (36), `build-mios.ps1` (68), `field/lib/Get-MiOS-Backend.ps1` (199), `installation/mios-common.ps1` (11), `src/install-host-tools.ps1` (11), `field/autounattend/*` (32), `installation/MiOS-Field.bat` (7); `B:mios.toml:1756,1791` **Both** | The previous operator's data-disk drive letter | `[bootstrap.host_storage].drive_letter = "C"`. A new machine has no M:, or an unrelated M: volume that gets probed and written to. | Derive every path from `Get-MiosWindowsInstallRoot` / `drive_letter`, and delete the extra M: probes. |
| B4 | `usr/libexec/mios/mios-model-router:75` | `MIOS_ROUTER_GW` fallback = one machine's WSL vEthernet gateway | If discovery fails, the iGPU lane targets an old host's address. | No literal fallback. Add a new `[network].wsl_gateway = ""` (auto), and drop the lane when it is empty. |
| B5 | `mios.toml:10877,19680` (+ `globals.sh:2194,2404`, `globals.ps1:2043,2253`) | `heavy_lock = "/home/mios/mios-desktop-work-1/heavy.lock"` | A developer worktree path from one machine, shipped as the vendor default. | `${MIOS_RUN_DIR}/heavy.lock` (or `$XDG_RUNTIME_DIR`). |
| B6 | `mios.toml:12128` | `/mnt/c/Users/mios/AppData/Local/Programs/Everything/es.exe` | A fixed Windows profile name. | Resolve `%LOCALAPPDATA%` via `wslvar` + `wslpath`, or let the installer write the host tier. |
| B7 | `usr/libexec/mios/mios-headscale-firstboot:108`; `usr/share/mios/mini/headscale-policy.hujson:6,42` | `100.64.0.1` MagicDNS server and coordinator, and `100.64.0.0/10` route approval, as literals. The policy file claims to be "projected from [metal.mesh]" but is static. | A custom `[metal.mesh].vnet_cidr` breaks DNS and route approval. | Derive the first host of `vnet_cidr`, or add a `[metal.mesh].coordinator_ip`. Render the hujson with `mios-gen` and add a regenerate-and-diff check (Law 8). |
| B8 | `tools/native/mios-gen/src/main.rs:1289-1290` → `usr/share/mios/security/egress.nft:9-10` | Tailnet and WSL ranges hardcoded as always-allow | A custom mesh prefix is blocked, and the WSL /12 is opened on bare metal. | Read them from a `[security.egress].always_allow` list seeded from `vnet_cidr`. Emit the WSL range only on WSL. |
| B9 | `usr/share/mios/windows/mios-ai-node.ps1:421,438`; `usr/libexec/mios/win/xbox/answer.py:889` | Literal firewall `RemoteAddress` scopes | The operator's `[firewall.windows]` / `[ssh.windows]` settings are ignored. | Use the existing keys (`mios.toml:92`, `:18179`, `[remote.rdp].tailscale_cidrs`). |
| B10 | `usr/libexec/mios/mios-metal-mesh-gen:9` | Fallback `10.42.0.0/16`, while the SSOT default is `100.64.0.0/10` | If the key fails to resolve, a different mesh comes up. | Fail closed, or use the resolver-emitted default. |
| B11 | `usr/share/mios/blink/ssh_config:21`; `tools/mios-portal-app/app/src/main/res/values/strings.xml:5` (+ README, MainActivity) | The mobile profile points at a podman bridge gateway, and the app at a placeholder tailnet host | Neither works for a new operator without a hand edit. | Generate the SSH profile from `[portal].public_host` or the tailscale hostname. Inject the app URL at build time (Gradle `resValue`). |
| B12 | `usr/lib/mios/mios_mcp_federation.py:103`; `usr/lib/mios/agent-pipe/server.py:3264,3276-3277` | Trust and SSRF allow-list fixed to Tailscale SaaS | Headscale meshes get their upstreams rejected. | Build the set from `[metal.mesh].vnet_cidr` and `headscale_domain`, keeping the Tailscale values as the vendor default. |

## C. Committed state that should be generated or absent

| # | path | what | fix |
|---|---|---|---|
| C1 | `.gitignore:859-860` (`!/var/lib/mios/`, `!/var/lib/mios/**`) | Root cause: everything a dev box writes under `/var/lib/mios` is committable. This is how C2-C4 got in. | Drop the whitelist. Declare every `/var/lib/mios` path in `usr/lib/tmpfiles.d` (Law 2), and ship seed data under `/usr/share/mios`. |
| C2 | `var/lib/mios/cpu-topology.json` (written by `automation/24-cpu-affinity.sh:97`); `var/lib/mios/shadow/metrics.json` (11 shadow runs, with a PASS verdict) | One host's CPU topology and run history | Untrack them and declare their directories in tmpfiles.d. They are produced at runtime. |
| C3 | `var/lib/mios/training/{sft,dpo}.jsonl` | Seed data placed in `/var`, which `bootc upgrade` never updates (Law 2) | Move to `usr/share/mios/training/` and seed with `C /var/lib/mios/training - - - - /usr/share/mios/training`. |
| C4 | `var/lib/flatpak/overrides/global` | Rendered by `mios-gen` but committed under `/var` | Render to `/usr/share/mios/flatpak/overrides/global`, then tmpfiles `C`/`L` into `/var`. |
| C5 | `.devloop/handoff/*.bundle` and `*.patch.gz` (about 15 MB, whitelisted at `.gitignore:1173-1254`); `.archive/` (a nested bare git repo, 8.2 MB, `.gitignore:169-176`); `.devloop/goal_state.json`, `.devloop/lanes.stale-refs.json`, `.devloop/handoff/*.json` | Per-session recovery dumps and orchestrator state. The `Containerfile`'s `COPY .git` carries them into the build context. | Untrack them and publish as release assets or a separate repo. Keep only the durable ledger. |
| C6 | `SKILLS/mios-global-skills.tar.gz` + `SKILLS/MANIFEST.json` (`generated_at`); `usr/share/doc/mios/sbom.json` (`created` timestamp, from `automation/92-export-sbom.sh`) | Build outputs with no generator registration or drift check | Generate at bake time. Either register them with a regenerate-and-diff check, or untrack them. |
| C7 | `usr/share/mios/kb/manifest.json` | Hand-shaped. Stale version (v0.2.4 against VERSION v0.3.0), retired ports 8642 and 11450 (`[docs].retired_ports`), hardcoded models | Generate it from `[ai]`/`[ports]` with a check. |
| C8 | `.env.mios` (**Both**) | Hand-written defaults: AI endpoint on retired port 8642, image `ghcr.io/mios-dev/mios` (disagrees with `[image].name`), identity defaults | Render it with `mios-gen` from mios.toml with a drift check, or delete it in favour of `globals.sh`. |
| C9 | `llms.txt` (format-checked only); `etc/skel/.config/mios/{mios,profile}.toml` (`localhost:8700` copy of `[ports].agent_pipe`); `etc/mios/kb.conf.toml:6,51`; `usr/share/mios/reference/value-dup-report.tsv`; `etc/mios/clevis-luks.env` (drift-checked but unregistered) | Derived surfaces with no generator, or no registration | Register a generator plus a diff check for each, or drop the duplicated keys so the vendor layer resolves them. |
| C10 | `B:usr/share/mios/memory/v1.jsonl`; `B:usr/share/mios/knowledge/{mios-knowledge-graph,script-inventory,upstream-gaps}.json`; `B:.devloop/handoff/mios-bootstrap-port-parity.md` | An agent's episodic memory, a stale knowledge snapshot (old org) and a session receipt with build-host paths, shipped as vendor data | Untrack them. Generate the knowledge graph from the SSOT. |
| C11 | `usr/share/mios/vendored/` (about 570 MB of tars, wheels, fonts, k3s) | Probably deliberate under Law 12 (BAKE-NOT-FETCH), but there is no generated hash manifest or check | **Owner decision:** keep it as-is with a hash manifest and check, or move it to Git LFS or OCI artifacts. |

## D. SSOT-law literals in shipped code (Law 7; Law 5 where retired ports appear)

| # | file:line | fix |
|---|---|---|
| D1 | 79 loopback port literals in 52 shipped files. Examples: `usr/libexec/mios/sec/greenboot_gate.py:35` (8700, a **boot health gate**); `mios-finetune-dataset:314,412`; `win/ps_policy_config.py:40,226`; `a2a/attestation.py:216`; `node/capabilities.py:65`; `mios-daemon:2676`; `mios-hermes-firstboot:79,82`; the portal `policies.json:30,57`, `mios-autoconfig.cfg:5` and `mios-portal.js:9`; `etc/skel/.config/aichat/config.yaml:20`; `automation/99-postcheck.sh:575` (8649, which has no `[ports]` key) | Resolve each from `[ports].<key>` through `mios_toml`/globals. Render the static JSON and JS from `[ports]`. |
| D2 | `usr/libexec/mios/mios-micro-llm:26`, `mios-pc-vision:30` and `mios-cu-verify:18` all use 8450, which is `[ports].k3s_api` | This is probably a wrong-port bug as well as a literal. Assign the right `[ports]` key. |
| D3 | Retired port 8640: `automation/support/smoke-mcp-server.sh:7,17`, `deploy-agent-pipe.sh:40`. Retired 8642/8640 in `B:build-mios.ps1:6332,6344,6400` (**Both**), `B:field/autounattend/MiOS-Daemon.ps1:41`, `MiOS-Provision.ps1:306`, `Test-MiOSXbox.ps1:69` | Law 5 violation. Use `[ports]` / `[ai].endpoint`. |
| D4 | Model literals: `installation/mios-install.sh:327-328,417-419,719-721,735` (**Both**); `B:build-mios.ps1:6730`; `etc/mios/opencode/opencode.json`; `B:etc/mios/profile.toml:66-67` | Resolve from `[ai].model` / `[ai.host_thresholds]`, or generate the files. |
| D5 | `Justfile:19,22,23,432` (version, local tag, BIB `:latest`, `anchore/syft:latest`) | Read `[image].*` (the keys already exist) through `mios-resolver`, and pin a version for syft. |
| D6 | `usr/libexec/mios/sec/uki_enroll.py:44`, `fido2_manager.py:152`, `spiffe_identity.py:176` | Mock "PRIVATE KEY" placeholders in shipped security code paths. These are not secrets. Gate them behind a test-only flag. |
| D7 | `installation/mios-common.sh:565` (**Both**): `date … \|\| echo "2026-…"` | A fixed date as the fallback timestamp. Fall back to empty or `unknown`. |

## E. Person and fleet names in tests and docs (privacy; not blocking)

| # | file:line | fix |
|---|---|---|
| E1 | `usr/libexec/mios/test_mios_tailscale_sync.py:193,204-205,212,217,229-231,445-459,496,513-515,1052,1060`: the previous operator's real exit-node and phone device names and their real tailnet IPs, **shipped under /usr** | Use `node-a`/`node-b` and `100.64.0.10`/`.11`. |
| E2 | `usr/lib/mios/agent-pipe/test_mios_config.py:331,349,357,359,367,379` and `test_mios_a2a.py:329`: the operator's real first name as a fixture user | Use `operator`/`testuser`. |
| E3 | `docs/design/mios-desktop-continuation-handoff.md:397` (a phone IP and location); `.devloop/LEDGER.md:3438,3773,3839,4947` and `docs/design/doc-k3s-fleet-conversion.md:112` (the real tailnet suffix, hostnames and an SSH endpoint) | Use `<host>.<tailnet>.ts.net` and `<host-ip>`. |
| E4 | `docs/research/tech-eval-oci-ai-artifacts-and-pipelines.md:80`: a proton.me address that matches a git author identity | Use a project alias. The owner should confirm whether it is meant as a public contact. |
| E5 | Fleet names in comments, test names and sizing tables: `tools/native/mios-gen/src/gpu_topology.rs:3200,3208`; `light_tiers.rs:1441-1442,1563,1623`; `src/mios-rs/mios-build/src/unit_exec.rs:488`; `tests/test-postcheck-unit-execs.sh:53-56`; `tests/test-cpu-node-memory.py:87`; `tests/test-journald-kmsg.py:59`; `usr/lib/systemd/journald.conf.d/10-mios-noaudit.conf:9`; `mios.toml:8040,8296,8368`; `usr/lib/systemd/system/mios-gpu-nvidia.service:16`; the manual's `ch10-…md:293,374-391,425,437-446`; `docs/design/doc-k3s-fleet-conversion.md` (several); `usr/share/doc/mios/adr/0031-…md:30`. In B: `tests/test_build_checkout_staging.ps1:60` and `test_getmios_podman_client.ps1:119` | Use hardware classes instead of names ("14 GB CPU-only Blade", "Renoir APU host", "32 GB WSL dev VM"). Keep the measurements. Behaviour is already keyed on class, and the `ps5_fan` hwmon match is a legitimate hardware match. |
| E6 | Fixed home in comments, usage text and docs: `usr/share/mios/hyprland/plugins/mios-wobbly/lamp.hpp:4`, `lampmath.hpp:8`, `quickshell/DockLamp.qml:11`, `Sidebar.qml:12` (all pointing to a private worktree file); `usr/share/doc/mios/**`; `usr/share/doc/mios/manual/powershell.md:12`. B: the CLAUDE/AGENTS/README/guide docs presenting `M:\` as canonical | Point to in-repo docs. Use `~`, `%USERPROFILE%` and `<drive_letter>:\`. |
| E7 | Concrete LAN and tailnet addresses in B tests: `tests/test_getmios_wsl_service_ports.ps1:255-265,492,557-561,744-751,981`; `Get-MiOS.ps1:6146` and `build-mios.ps1:4743` (**Both**) | Use RFC 5737 / 3849 documentation ranges and `100.64.0.x`. |
| E8 | `B:LICENSE:3` (**Both**): `MiOS-DEV`, a third spelling of the org | Use the canonical org name from A9. |
| E9 | `B:tests/test_getmios_web_entry.ps1:65` (**Both**): a personal feature-branch URL under a second org | Build the URLs from `[bootstrap].oneliner_url`. |

## F. Law 7: dates and baked operator choices in shipped comments

- **Totals:** about 1,765 date-bearing lines, of which about 1,290 are docs, ADRs and dev records (allowed), 129 are tests, 48 are in `mios.toml` (about 32 provenance), about 183 are provenance in shipped code (about 96 files), and about 115 are legitimate data.
- **Operator-choice annotations:** "operator decision/directive/choice/ruling", "(operator, DATE)", "measured DATE" and "install-robustness DATE" appear on 268 lines in 138 files. 56 of those are dated. 41 are in `mios.toml` alone.
- **Worst shipped files:**
  - `usr/share/mios/mios.toml` (32 dates, 41 annotations)
  - `usr/share/mios/ai/refusal-patterns.txt` (18 dated section headers)
  - `usr/lib/tmpfiles.d/50-mios.conf` and `usr/lib/sysusers.d/50-mios.conf` (9 and 8)
  - `usr/libexec/mios/mios-daemon`, `mios-web-search`
  - `mios-hermes-browser.service`, `mios-agent-pipe.service`, `90-mios.preset`
  - `usr/share/mios/owui/pipes/mios_agent_pipe.py` (11 annotations)
  - `usr/libexec/mios/mios-owui-install-tools`, `automation/support/audit-hermes-skills.py`
  - the runtime `warn!` string at `src/mios-rdp-server/crates/mios-rdp-server/src/config.rs:429`
- **Leaks via SSOT projection:** `mios.toml:18908,18910` (ceiling reasons) are copied into `globals.sh:2671-2672`, `globals.ps1:2519-2520` and `env-baseline.txt:2345-2346`. `mios.toml:1582` (`comment3`) is rendered into `usr/lib/systemd/system/mios-mcp.service:34`.
- **mios-bootstrap:** `B:mios.toml:51-53,176,350` (a verbatim operator quote plus port history, in the mirrored `[ports]` table: **Both**), and `:526,532,537,540,545,757,1240,1405,1590`. Also `B:Get-MiOS.ps1:3202`, `B:build-mios.ps1:529` (**Both**), and `B:field/lib/Get-MiOS-Backend.ps1`, about 14 lines including one that names the operator's CPU (`:4246`). References to private memory files appear in comments.
- **Gate status:** the only enforcer is `check_no_hardcode` (`automation/98-drift-checks.sh:533`, using the `tools/native/mios-hardcode-lint` binary). It is pass/fail with no ratchet. It selects files by extension only, so it **misses**:
  - 163 extensionless Python and shell scripts in `usr/libexec`/`usr/bin`;
  - all units and `.conf` files (dates are explicitly skipped);
  - `.rs .cpp .sql .json .txt .patch .preset .flags .tmpl` and `Containerfile`.

  Because `.toml` is in scope and `mios.toml` has about 29 dated `#` comments, the gate is probably already red unless it runs with `MIOS_HARDCODE_LINT_SOFT=1`. **This was not confirmed**: building the lint binary would have written files.

## Phased fix plan

Every phase lands after the combined merge, as its own PR. Each fix:
- comes with a positive and a negative control;
- fixes mirrored surfaces in mios.git first, then runs `tools/sync-bootstrap.py` (Law 15);
- runs `tools/sync-generated.sh` + `mios-task migrate` after the edit.

No ratchet is raised and no exemption is added.

**Phase 0: privacy and credentials** (small, urgent; history purge is an operator decision)
- A1: blank `win_tailscale_ip`.
- A11: untrack the B: RAG archives and narrow the whitelist.
- A13: blank the default password and wipe passphrase.
- E1-E4: genericise the real names, IPs and tailnet suffix.
- Decide with the operator whether to rewrite history to purge A11/E1-E4 from both repos. That would be a force-push across many collaborators, so it is the operator's call.

**Phase 1: one identity** (A2-A8, A12, B5, B6)
- Pick the contract: the login is `[identity].username`, rendered everywhere. Remove the static `mios` account.
- Render sysusers and tmpfiles fragments from `[identity]`.
- Template the units (`@%i` or drop-ins), and use `%h` in user units and quadlets.
- Make scripts resolve the identity home.
- **Controls:**
  - positive: build or overlay with `username=alice`, then `systemd-analyze verify` plus a sysusers/tmpfiles dry run under `--root`. No `mios` references resolve, and the units start.
  - negative: plant `User=mios` and a gate names it.
- **New gate:** `check_identity_literals`, which fails on `/var/home/mios`, `/home/mios` and `User=mios` in shipped trees.

**Phase 2: one org** (A9, A10, E8, E9, C8)
- Add one `[identity].github_org` / `[image].registry_namespace` key and derive `[image]`, `[urls]`, `[bootstrap]`, sigstore scopes, labels, Justfile, CI and Containerfiles from it.
- Regenerate `.env.mios`.
- New drift check: any other org spelling in shipped code is red.
- **Operator decision needed:** which org is canonical (`mios-dev` or `MiOS-Developer`).

**Phase 3: fleet and machine values out of the vendor tier** (B1-B4, B7-B12)
- Move each into a host-overlay key with an auto-detected default.
- Generate the Xbox answer-file driver and identity blocks at build time.
- Remove the `M:\` literals in favour of `drive_letter`.
- Render the headscale policy and egress lists from `[metal.mesh]`.

**Phase 4: committed state** (C1-C10; C11 pending an owner decision)
- Remove the `.gitignore` `/var` whitelist, untrack runtime state, and declare it in tmpfiles.
- Move seed data under `/usr/share`.
- Register generators plus diff checks, or untrack, for the per-build outputs.
- Move the session dumps and `.archive` out of the tree.

**Phase 5: SSOT literals** (D1-D7)
- Resolve ports and models through `[ports]`/`[ai]`. Fix the 8450 wrong-port bug first (D2), because it is a behaviour defect.
- Remove the retired ports (Law 5).

**Phase 6: Law-7 date and choice sweep, then lock** (section F, E5-E7)
- Strip dated provenance from `mios.toml` first, then regenerate (it propagates). Next the hand-written comments; keep the *why*, drop the *who/when*, and move history to git or ADRs.
- Widen `mios-hardcode-lint`: detect type by shebang; scan units and `.conf`; add the `//`, `/* */` and `--` comment forms; add an `operator (decision|directive|…) DATE` pattern.
- If the phase lands in stages, use a shrink-only ceiling held by `check_ratchet_direction` and not listed in `[drift.generated_ceilings]`. It ends at 0, and the drift gate never runs with `MIOS_HARDCODE_LINT_SOFT`.
- **Keep allowed:**
  - protocol and spec versions (MCP `protocol_version`, the GitHub API version);
  - `[templates.placeholders].date`;
  - parsing test data and `#[cfg(test)]` blocks;
  - state and generated snapshots;
  - files with a date in their name;
  - certificate validity dates;
  - everything under docs, ADRs, `*.md`, `.devloop/` and `CHANGELOG`.

**Day-N follow-on:** after Phase 6, add one standing `day0-clean` gate that bundles the identity, org, fleet-name, tailnet and date checks. A fresh-operator smoke test then runs a `just build` with a synthetic `[identity]` (`alice`, an unknown host, no `M:`) and asserts that nothing from the old operator survives.

## Owner decisions (answered by the operator)

1. **Canonical org: `MiOS-Developer`** (`github.com/MiOS-Developer`, `ghcr.io/mios-developer`). Phase 2 rewrites every `mios-dev` and `MiOS-DEV` reference to it and adds a drift check that rejects any other spelling.
2. **History purge: untrack only.** Phase 0 removes the personal data from the current tree. Git history is not rewritten, so no force-push is needed.
3. **Vendored payloads: move them out** to Git LFS or OCI artifacts that the build pulls by digest (C11, Phase 4).
4. **Default login: change it to `mios`.** Phase 1 sets `[identity].username = "mios"` as the vendor default, which most shipped files already assume. It still renders every account, home and unit reference from `[identity].username`, so a Day-0 operator who picks another login works too. A2's static `mios` sysusers account becomes the rendered default instead of a second, conflicting copy. The fresh-operator smoke test still runs with a non-`mios` login.

## Not verified

- Whether `check_no_hardcode` is currently red on `ac3ccbbdd` (the lint binary was not built).
- Runtime behaviour of the identity split, beyond reading `11-user.sh`. No image was built or booted in this audit.
- The full mirrored-file diff between the two repos: three mirrored files (`Get-MiOS.ps1`, `build-mios.ps1`, `installation/mios-install.sh`) already differ at these commits.
