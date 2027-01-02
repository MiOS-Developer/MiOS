<!-- AI-hint: Index of every shipped MiOS tool, generated from the AI-hint header each one already carries. -->

# Tool index

<!-- MIOS-GEN:boilerplate:what-mios-is -->
MiOS is one thing built two ways at once: an immutable, `bootc`/OCI-shaped
Fedora workstation -- the whole OS is a single container image, so `bootc
upgrade` behaves like a `git pull` and `bootc rollback` like a Ctrl-Z -- that
is *also* a local, self-hosted, agentic AI operating system.

<!-- derived from usr/share/mios/mios.toml [docs.boilerplate].what-mios-is -->
<!-- /MIOS-GEN:boilerplate:what-mios-is -->

Every file in the tree carries an `AI-hint:` header saying, in one line, what it
is for. Those headers are written next to the code and kept honest by
`check_hint_coverage`, so this page is not a hand-kept list that rots: it is
those same headers, read back out.

That is the whole point of the arrangement. A description lives in exactly one
place — beside the thing it describes — and every index, manual chapter and
overview is a projection of it. Correcting a description means editing the
header, never the pages that quote it.

## Executables (`usr/libexec/mios`)

The tools the system runs: firstboot sequences, health probes, resolvers,
generators and the agent-facing CLIs.

<!-- MIOS-GEN:index:usr/libexec/mios/mios-* -->
| File | What it is |
|---|---|
| `usr/libexec/mios/mios-a2a-delegate` | Python shim for mid-run agent-to-agent delegation via the /v1/a2a/dispatch endpoint, allowing agents to offload sub-tasks to peers and inject responses into their reasoning loop as a live bus. |
| `usr/libexec/mios/mios-a2a-discover` | Scans and validates A2A peer nodes from mios.toml and CIDR ranges to populate /etc/mios/ai/v1/a2a-peers.json, ensuring the agent-pipe has a verified list of live, reachable peers for delegation. |
| `usr/libexec/mios/mios-a2a-mdns` | CLI wrapper for A2A avahi/mDNS advertise + browse; the implementation is the importable module mios_tools.a2a_mdns in usr/lib/mios/mios_tools. |
| `usr/libexec/mios/mios-a2a-test` | A2A federation loopback smoke test -- drives a Message -> Task -> Artifact round-trip against the local MiOS /a2a JSON-RPC surface (MiOS talking to itself as a peer) and confirms the event table... |
| `usr/libexec/mios/mios-account-sync` | Makes the Linux logins of this machine follow the people in PostgreSQL (mios_access), whom mios-people renders from mios.toml. It only reports until [accounts].apply names "logins" (and always with... |
| `usr/libexec/mios/mios-adguard-firstboot` | Generates the initial AdGuardHome.yaml config by merging mios.toml settings with live Tailscale network data (IPv4 and MagicDNS) to establish DNS binding and split-DNS rules during first boot. |
| `usr/libexec/mios/mios-agents-firstboot.sh` | Build-if-missing bootstrap for the mios-agents A2O war-room image (tmux war room + the agent CLIs + mios-a2o). It seeds no editor state: code-server is the IDE's (mios-ide, `miosd ide prepare`). |
| `usr/libexec/mios/mios-ai-capabilities-gen` | WS-2/WS-10 generator CLI -- regenerates (or --check verifies) the UNIFIED RBAC capability manifest ai/v1/capabilities.generated.json from the live mios.toml [verbs.*] + [recipes.*] SSOT, via the pure... |
| `usr/libexec/mios/mios-ai-clear` | Executes a Day-0 global reset of the MiOS AI stack by purging all transient runtime states, Hermes cron jobs, OWUI data, and pgvector agent caches while preserving core identities and configurations. |
| `usr/libexec/mios/mios-ai-firstboot` | Provisioning script that checks the baked hermes-agent Python venv and fetches llama.cpp GGUF models, vLLM weights and firstboot-tier images (unless [ai].firstboot_pulls is false), creating a... |
| `usr/libexec/mios/mios-ai-hint-coverage` | AI-hint coverage fitness-function -- reuses the mios-ai-tag taggability |
| `usr/libexec/mios/mios-ai-manifest-gen` | WS-A1 anti-drift generator CLI -- regenerates (or --check verifies) the ai/v1 verb-catalog manifest projection (ai/v1/tools.generated.json) from the live mios.toml [verbs.*] SSOT, via the pure... |
| `usr/libexec/mios/mios-ai-metadata.py` | Extracts, aggregates, and validates native MiOS AI header metadata (hint, related, functions, doc) across all tracked source files and units into strict OpenAI-compatible schemas. |
| `usr/libexec/mios/mios-ai-reset` | Wipes all non-persistent AI state (chat history, kanban, memory, and browser profiles) while preserving core configs and models to provide a clean slate for testing or new sessions. |
| `usr/libexec/mios/mios-ai-tag` | CLI wrapper for the codebase AI-header tagger; the implementation is the importable module mios_tools.ai_tag in usr/lib/mios/mios_tools. |
| `usr/libexec/mios/mios-ai-terminal` | Mobile text frontend for the existing MiOS AI CLI; reads prompts literally and delegates to mios without shell evaluation. |
| `usr/libexec/mios/mios-app-default` | Mutates /etc/mios/mios.toml to switch the default application for a given type. |
| `usr/libexec/mios/mios-app-search` | Provides semantic search over the mios-apps inventory via the agent-pipe endpoint to resolve ambiguous natural-language queries into specific app metadata for agent-driven actions. |
| `usr/libexec/mios/mios-app-type` | Resolves an abstract application type (e.g. browser, editor) into a concrete app name using the [[desktop.app_types]] SSOT in mios.toml. |
| `usr/libexec/mios/mios-apps` | Provides a unified inventory of all launchable entities (Flatpaks, RPMs, Windows apps, shims, and service URLs) across all environments, used by agents to discover and target specific applications... |
| `usr/libexec/mios/mios-as-operator` | Executes commands in a fresh WSL login session as the operator user to bootstrap the full WSLg environment (Wayland, user-bus, and interop) required for GUI applications and Flatpaks to function... |
| `usr/libexec/mios/mios-attest-server` | Automated RFC 9334 RATS remote TPM 2.0 quote verifier and zero-touch cluster onboarding daemon (task_474, task_2707). |
| `usr/libexec/mios/mios-audio-aec` | PipeWire virtual loopback manager and WebRTC AEC echo cancellation filter utility (task_730). |
| `usr/libexec/mios/mios-autocenter` | Executes a polling loop to identify and center newly mapped windows (WSLg/Flatpak) by comparing current HWNDs against a pre-launch snapshot via the os_control executor to ensure correct placement of... |
| `usr/libexec/mios/mios-bake-group` | MiOS configuration and runtime asset for mios-bake-group. |
| `usr/libexec/mios/mios-bench` | MiOS agentic-capability benchmark harness CLI. `score` (OFFLINE, pure): reads a trial-results JSON, prints the CLASSic rollup + pass@k / pass^k (tau-bench) via the tested mios_bench core. `run`... |
| `usr/libexec/mios/mios-blade` | The `mios blade` verb -- the day-2 face of the blade archetype (WS-BLADE). Writes the HOST tier (/etc/mios/role.conf) and re-runs role-apply, which detects the change and activates the new role... |
| `usr/libexec/mios/mios-blade-enroll` | Declarative SSOT blade pre-enrollment registry and TPM EK fingerprint parser (task_473, task_2706). |
| `usr/libexec/mios/mios-bluetooth` | Bluetooth radio status and enable/disable for MiOS Hyprland. Uses the kernel rfkill device when it exists; a host without a radio is reported unsupported and is never treated as having Bluetooth.... |
| `usr/libexec/mios/mios-boot-chain-verify` | Measures each boot trust boundary on the running host (Secure Boot, UKI, composefs mode, commit signature, fs-verity digest); --enforce fails on a required boundary that does not hold (task_3245). |
| `usr/libexec/mios/mios-boot-checks` | The start-up health checks, run by greenboot-healthcheck.service. greenboot reboots on a failed required check so the boot loader can fall back to the previous image, so it runs only when there is... |
| `usr/libexec/mios/mios-bound-images-firstboot` | First-boot bound-image provisioner. Resolve the layered fleet and pull only missing images; publish completion only when every configured image is available. Incomplete runs leave the next boot or... |
| `usr/libexec/mios/mios-build-deps` | Preflight for `mios build`: every host tool the self-rebuild needs must exist, else fail naming the package and the SSOT key. |
| `usr/libexec/mios/mios-build-driver` | Entry point for the MiOS-DEV build pipeline; executes the full multi-format build process (OCI, WSL, QEMU, etc.) and renders the interactive dashboard within a Windows-hosted terminal session. |
| `usr/libexec/mios/mios-build-journal` | Follows a selected local image build and mirrors sanitized text to the configured workspace only. |
| `usr/libexec/mios/mios-cache-clear` | Executes a safe, selective purge of non-essential OWUI, Hermes, and system cache data while preserving critical auth, config, and model assets to reset state without causing user lockouts or data... |
| `usr/libexec/mios/mios-cdi-detect` | Detects GPU hardware (NVIDIA, AMD, Intel) and generates corresponding CDI specification files in /run/cdi/ to enable containerized GPU access before the nvidia-cdi-refresh service. |
| `usr/libexec/mios/mios-cdi-gen` | Generate CDI only for currently host-bound character devices; NVIDIA specs come intact from its official toolkit. |
| `usr/libexec/mios/mios-cdp-fetch` | Fetches rendered text and title from a URL via the Chrome DevTools Protocol (CDP) on port 9222 to provide the agent with grounded, non-hallucinated DOM content instead of predicted text. |
| `usr/libexec/mios/mios-ceph-configure` | Automated client cache configuration utility for CephFS, rendering performance options into /etc/ceph/ceph.conf. |
| `usr/libexec/mios/mios-ceph-snap` | Atomic CephFS subvolume snapshot scheduler and instant rollback daemon (task_738). |
| `usr/libexec/mios/mios-cephfs-provision` | Automated provisioning utility for CephFS user home subvolumes and path-scoped CephX keyrings. |
| `usr/libexec/mios/mios-chain-verify` | SEC-03 CLI that verifies the tamper-evident SHA-256 hash chain over the agent-plane `event` table. Reads every chained row (WHERE chain_hash IS NOT NULL) in chain_seq order via mios-pg-query's... |
| `usr/libexec/mios/mios-chrony-ptp-dropin` | Writes /etc/chrony.d/10-ptp.conf with a PHC refclock only when a /sys/class/ptp/ptpN clock is a hypervisor's (Hyper-V/WSL2 "hyperv", KVM "KVM virtual PTP") and /dev/ptpN exists, naming that device;... |
| `usr/libexec/mios/mios-clevis-luks-gen` | Generates clevis LUKS TPM2 binding configuration from mios.toml [security.luks] SSOT. |
| `usr/libexec/mios/mios-codebase-index` | Comprehensive codebase discovery index -- harvests the AI-hint/header |
| `usr/libexec/mios/mios-codemode-api.py` | mios_tools -- the in-sandbox Code Mode tool API (WS-2). This module is the LOCAL Python API the model's generated code imports INSIDE the coderun-sandbox. |
| `usr/libexec/mios/mios-coderun` | Executes agent-provided bash or python snippets within a restricted bubblewrap sandbox, providing a safe, ephemeral execution environment with controlled network access and a private scratch... |
| `usr/libexec/mios/mios-coderun-broker` | Lightweight per-session Code Mode Unix socket broker listening on %t/mios-coderun-%i.sock and forwarding tool RPC requests to the host-side agent-pipe (/v1/dispatch) HTTP endpoint. |
| `usr/libexec/mios/mios-coderun-codemode` | Executes agent-supplied code snippets within a hardened, persistent Podman container sandbox to provide a "Code Mode" tool interface that reduces context window usage by replacing numerous function... |
| `usr/libexec/mios/mios-coderun-session` | Orchestrates the lifecycle of agent-specific coderun sandboxes by managing systemd user units, btrfs snapshots, and git stashes for project isolation and state recovery based on a unique session ID. |
| `usr/libexec/mios/mios-compact` | Compacts recent agent interactions, launch failures, and system logs into a timestamped markdown digest in /var/lib/mios/compacted/ to be ingested as an OWUI knowledge artifact for RAG. |
| `usr/libexec/mios/mios-composefs-validator` | Atomic composefs image descriptor validator and fs-verity digest verifier (task_471, task_2704). |
| `usr/libexec/mios/mios-computer-use` | Executes Linux/Wayland desktop interactions via RemoteDesktop portal, uinput, or WSL-delegated Windows control, providing a unified `cu_*` verb interface for remote/local UI automation and vision... |
| `usr/libexec/mios/mios-computer-use-server` | Provides a dual-protocol (MCP/A2A) and REST-compliant FastAPI server that exposes local desktop automation tools, window management, and input injection as a federated capability for the central... |
| `usr/libexec/mios/mios-configurator-launch` | Opens the unified MiOS Settings surface. PRIMARY target is the configurator embedded in the MiOS Portal at /configure on the `agent_pipe` port (probed with curl); only when the Portal is unreachable... |
| `usr/libexec/mios/mios-core-sched` | Manages Linux core scheduling cookies (PR_SCHED_CORE via prctl) for hardware SMT sibling isolation across multi-tenant workloads, with graceful fallback. |
| `usr/libexec/mios/mios-cosign-publish` | Local Cosign image signing and fail-closed signature validation gate (task_454). |
| `usr/libexec/mios/mios-cpu-gemm` | Hardware-calibrated CPU vectorized GEMM auto-tuner and SIMD kernel dispatcher (task_728). |
| `usr/libexec/mios/mios-crash-parse` | Crash diagnostic parser and pre-panic timeline reconstruction (task_460). |
| `usr/libexec/mios/mios-crawl` | Python script providing a thin client to the local crawl4ai service to fetch and convert web pages into LLM-ready markdown, used by agents to ground responses in actual content rather than search... |
| `usr/libexec/mios/mios-credential` | CLI over usr/lib/mios/mios_credentials.py -- account name, sha512 hash, the 0600 Windows MIOS_RESOLVED_JSON, and `apply`, which reconciles every admin surface to the mios.html credential. Fails... |
| `usr/libexec/mios/mios-cron-director` | A cron-task scheduler that parses system and user rules from TOML files, executing commands via bash while optionally gating execution through a local LLM's YES/NO decision based on system state. |
| `usr/libexec/mios/mios-cron-schedule` | CLI tool for managing cron-director rules by translating human-readable intervals into cron expressions, storing prompt text in /var/lib/mios/cron-director/prompts, and updating... |
| `usr/libexec/mios/mios-cu-verify` | Visual Definition-of-Done tool for PC-CONTROL. Takes a screenshot and asks the vision model if a specified condition (e.g., "is the terminal open?") is met on screen. Returns {ok: bool, reasoning:... |
| `usr/libexec/mios/mios-cursor-apply` | Sets the X11 root-window default cursor via XDefineCursor to ensure consistent cursor themes across GTK4/Xwayland windows where explicit cursor names are missing, using settings from mios.toml. |
| `usr/libexec/mios/mios-cursor-ensure` | Ensures the global system cursor theme (Bibata) is correctly installed and linked in /usr/share/icons or ~/.local/share/icons based on available privileges to guarantee consistent cursor rendering... |
| `usr/libexec/mios/mios-daemon` | Consolidated MiOS core daemon that unifies log classification, refusal detection, and cron task evaluation into a single llama.cpp /v1-backed process, outputting a unified state.json for the OWUI... |
| `usr/libexec/mios/mios-dashboard` | Canonical dashboard compatibility entry: native SSOT snapshots and the existing interactive monitor; no embedded service roster. |
| `usr/libexec/mios/mios-dashboard-render-issue.sh` | bash Composites the MiOS dashboard into /etc/issue.d/30-mios.issue so it AI-related: /usr/libexec/mios/mios-dashboard-render-issu... |
| `usr/libexec/mios/mios-day0-reset` | Purges volatile runtime data (sessions, tool_calls, knowledge, logs) from the pgvector agent DB (via parameterized mios-db --pg) plus OWUI's sqlite chats and filesystem caches, while preserving core... |
| `usr/libexec/mios/mios-db` | Unified MiOS shared-state CLI fronting the agent backends: PostgreSQL/pgvector for cross-cutting state (--pg), Open WebUI's SQLite webui.db (--owui), and local OpenAI-compat embeddings on... |
| `usr/libexec/mios/mios-db-export` | Materialize CLI for the DB-SSOT export contract (task_225): turns config_kv rows (PostgreSQL, or a JSON fixture file) into the stamped mios.toml export, or checks a file against the rows and exits... |
| `usr/libexec/mios/mios-desktop-launch` | Native desktop dispatch adapter. Return the requested app's executable-start receipt; never wait for a GUI lifetime or repeat an unknown dispatch. |
| `usr/libexec/mios/mios-dev-agents` | Provisions the agent catalog inside the development container only. |
| `usr/libexec/mios/mios-diff-audit` | The operator-facing `mios diff audit` verb backend (ADR-0018, task_3213): review, approve or reject the boot-cycle diffs accrued by mios-diff-accrue and stage the approved ones for the image bake.... |
| `usr/libexec/mios/mios-diff-bake` | Autonomous image rolling backend (ADR-0018, task_3214): commits operator-approved boot-cycle diffs to the local git root, triggers low-priority OCI synthesis, and stages the image via bootc switch... |
| `usr/libexec/mios/mios-diff-snapshot` | Pre-shutdown/reboot hook that captures redacted, bounded configuration and git diff snapshots into /var/lib/mios/snapshots/boot-diffs (0700/0600, atomic publish, rotation, fail-open). |
| `usr/libexec/mios/mios-directory-lookup` | Provides high-speed (<100ms) retrieval of the pgvector-cached directory map (parameterized pg via mios-db --pg-json) to allow agents to perform rapid file/directory lookups and navigation instead of... |
| `usr/libexec/mios/mios-discord-send` | Python script for sending deterministic Discord messages or DMs to specific users/channels, providing the orchestrator with real-time success/failure JSON results instead of hallucinated outcomes. |
| `usr/libexec/mios/mios-discord-status` | Diagnostic script for the Hermes-Agent Discord integration that validates token validity, API connectivity, and configuration completeness to help agents and operators troubleshoot Discord... |
| `usr/libexec/mios/mios-disk-encrypt` | In-place LUKS2 encryption, run by hand only: read-only plan per disk, backup-check, and apply for one disk at a time after the owner's yes and a fresh verified backup. apply is refused unless... |
| `usr/libexec/mios/mios-doc-distill` | Day-N+1 runner -- distils source comments into the manual and re-renders every derived section, refusing to touch a read-only tree so a booted immutable host no-ops instead of failing. |
| `usr/libexec/mios/mios-docgen` | A headless document generation engine using Pandoc and LibreOffice to convert markdown/text into office binaries (docx, pptx, xlsx, pdf) or perform format conversions, gated by the... |
| `usr/libexec/mios/mios-dock-app-inventory` | Read-only XDG desktop inventory joined to MiOS image/SSOT provenance; emits metadata only. |
| `usr/libexec/mios/mios-docs-index` | Generates a unified index of all system documentation (.md files) across MiOS directories to allow agents to discover and selectively load specific documentation into context via grep or direct path... |
| `usr/libexec/mios/mios-doctor` | Compatibility entry point for workstation diagnostics. |
| `usr/libexec/mios/mios-dotfiles` | Compatibility command for the authoritative `miosd dotfiles` dispatcher; Python projector selection is governed by [migration].use_rust_projector/[migration].rust_surfaces. |
| `usr/libexec/mios/mios-dotfiles-render` | Python transition backend for the authoritative miosd dotfiles projector; [migration].use_rust_projector routes every surface and [migration].rust_surfaces routes named surface-only calls, with... |
| `usr/libexec/mios/mios-egpu-hotplug` | Dynamic Thunderbolt/USB4 eGPU and PCIe accelerator hotplug handler and CDI refresher (task_439). |
| `usr/libexec/mios/mios-env-probe` | Captures and formats the system's hardware, service status, and configuration facts into brief, full, or machine-readable formats to provide the Hermes agent with deterministic environmental context. |
| `usr/libexec/mios/mios-env-snapshot` | Thin glue for the env-baseline projection: prints the sealed snapshot of the resolved MIOS_* environment (one escaped KEY=value per line) by exec'ing the native `mios-gen env-snapshot`, which owns... |
| `usr/libexec/mios/mios-env-snapshot.ps1` | PowerShell twin of mios-env-snapshot: dot-sources automation/lib/globals.ps1 and prints every $script:MIOS_* it defines as one escaped KEY=value per line, byte-sorted, in the exact format of... |
| `usr/libexec/mios/mios-everything` | A high-speed wrapper for the Voidtools Everything CLI that provides agents with sub-100ms access to the full Windows NTFS index for file discovery across all mounted drives. |
| `usr/libexec/mios/mios-find` | Provides high-speed fuzzy lookup against the cached environment inventory to resolve "launch <app>" requests into executable commands in <100ms, bypassing slow filesystem crawls. |
| `usr/libexec/mios/mios-finetune` | Python script for hardware-agnostic LoRA/SFT fine-tuning of the MiOS model; detects CUDA/ROCm/MPS/CPU to train a local adapter from the mios-finetune-dataset and exports it as a GGUF LoRA adapter for... |
| `usr/libexec/mios/mios-finetune-dataset` | A script to generate a supervised fine-tuning (SFT) JSONL dataset by distilling a teacher model's responses to live system verbs and intent schemas into a training corpus for the MiOS role model. |
| `usr/libexec/mios/mios-finetune-serve` | A Python server providing OpenAI-compatible and MiOS-native chat endpoints for fine-tuned LoRA adapters, used by the agent-pipe refiner to serve specialized models on any hardware via the... |
| `usr/libexec/mios/mios-firecrawl` | Python script to scrape web pages via the local Firecrawl API (port 3002) to produce clean, LLM-ready markdown, providing a high-quality alternative to crawl4ai for rendering news and article content. |
| `usr/libexec/mios/mios-first-password` | A person's first password, typed by the person themselves at the owner's unlocked desktop: once per person, only for someone mios.toml declares, never shown, logged or passed in an argument; only its... |
| `usr/libexec/mios/mios-flatpak` | Agent-facing JSON-wrapped CLI for managing flatpak packages (search, install, upgrade, run) providing structured output for automated lifecycle management and non-interactive installation. |
| `usr/libexec/mios/mios-flatpak-icon-sanitize` | Renames .svg files containing non-SVG data (e.g., PNGs) to .disabled-not-svg to prevent the WSLg weston compositor from crashing during RemoteApp list generation. |
| `usr/libexec/mios/mios-flatpak-init` | Initializes system-wide flatpak overrides at first boot to grant all flatpaks read/write access to standard XDG user directories and shared themes, ensuring persistent data access in bootc-compatible... |
| `usr/libexec/mios/mios-flatpak-install` | Non-interactive wrapper for `flatpak install` that forces `--noninteractive` and `--from` flags to prevent agent hangs, while ensuring new apps inherit MiOS system-wide XDG override policies. |
| `usr/libexec/mios/mios-flatpak-lockdown` | Flatpak permission lockdown profile validator and manager (task_433). |
| `usr/libexec/mios/mios-flatpak-overrides-apply` | Executes `flatpak override` to apply global theme, portal, and cursor settings from `mios.toml` to all flatpak applications, ensuring consistent UI styling across the system. |
| `usr/libexec/mios/mios-flatpak-preflight` | Validates if a flatpak app can successfully bootstrap its sandbox by running a probe command and checking for specific stderr signatures (GPU, portal, or D-Bus errors) to provide a synchronous... |
| `usr/libexec/mios/mios-flatpak-run` | Runs a Flatpak app with the shared SSOT runtime environment and with safe standard streams. Scopes generated configuration exports to stay well within bwrap's 9000-argument limit, and guards standard... |
| `usr/libexec/mios/mios-forgejo-runner-firstboot.sh` | bash Run `forgejo-runner register` once so /srv/mios/forge-runner/.runner AI-related: /usr/libexec/mios/mios-forgejo-runner-fir... |
| `usr/libexec/mios/mios-freeipa-enroll.sh` | bash Bash oneshot run by mios-freeipa-enroll.service that joins the host to a FreeIPA domain via ipa-client-install; gated on /etc/mios/i... |
| `usr/libexec/mios/mios-game-catalogue` | Game-centric one-entry-per-title catalogue & native launcher with verified ROM serials, SSOT trusted cores, and SMB/NFS->CephFS storage abstraction (task_01MB3SWFEKJKDX2V3B9V4N0JC1). |
| `usr/libexec/mios/mios-gamemode` | GameMode [custom] start/end hook; delegates to root helper via systemd units allowed by 50-mios-gamemode.rules. |
| `usr/libexec/mios/mios-gamemode-helper` | Root helper for GameMode gameplay sessions: probes peer offload endpoints (only writes 2xx endpoints to 98-gamemode-offload.toml), quiesces non-protected heavy system units idempotently, tunes... |
| `usr/libexec/mios/mios-gamemode-watch` | User-session daemon watching for Steam app scopes (app-steam-app*.scope), gamescope, and Hyprland steam_app_* windows; registers games with GameMode D-Bus and refreshes game OOM protection via... |
| `usr/libexec/mios/mios-gamepad-hypr3d` | Universal USB/Bluetooth controller daemon for Hypr3D (L3+R3 toggle chord, dual-stick movement & camera, RT grab & LT resize). |
| `usr/libexec/mios/mios-gen-role-system` | Generates unified, SSOT-driven SYSTEM prompts for MiOS agent roles by merging mios.toml configs, live verb/skill catalogs, and A2A peer surfaces into a single source for Modelfile and agent-pipe... |
| `usr/libexec/mios/mios-generate-icons` | Generates the MiOS XDG icon theme index.theme and SVG icon stubs from mios-sync-theme's shared-resolver palette projection. |
| `usr/libexec/mios/mios-git-pre-commit` | Git pre-commit hook. Runs the [git_pre_commit.tools.*] linters/formatters from mios.toml (ruff, taplo, cargo clippy, shellcheck) concurrently over the staged files, re-stages fixer output, blocks the... |
| `usr/libexec/mios/mios-gpu-numa` | Multi-GPU PCIe/NVLink topology discovery and NUMA node affinity generator (task_463). |
| `usr/libexec/mios/mios-gpu-passthrough` | Syncs Quadlet configs with live CDI specs in /run/cdi/, mapping the GPU vendors declared in mios.toml [gpu.cdi] onto the background AI service Quadlets (mios-llm-light, the vLLM/SGLang heavy lane)... |
| `usr/libexec/mios/mios-gpu-roles` | Classify the host's GPUs into iGPU (desktop) and dGPU (reserved for VMs and containers), put the graphical desktop on the iGPU through a mutter udev tag, and stage or arm whole-device vfio-pci... |
| `usr/libexec/mios/mios-greeter-session` | greetd greeter launcher for the MiOS glass greeter. Runs Quickshell (usr/share/mios/greeter) |
| `usr/libexec/mios/mios-gui` | A wrapper script that resolves and launches flatpak applications via shims, exact IDs, or fuzzy matches, then BOUNDED-polls the OS-control executor for a newly-mapped window to honestly confirm the... |
| `usr/libexec/mios/mios-gui-launch` | A wrapper script that launches Linux GUI applications via WSLg by enforcing required environment variables (WAYLAND_DISPLAY, XDG_CURRENT_DESKTOP, XDG_SESSION_TYPE), detaching the process, and logging... |
| `usr/libexec/mios/mios-handoff` | Migrates active session state, tool outputs, and context from a large model to a smaller/local model by serializing the A2A-context blackboard and dispatching a TAKE-OVER frame to a target peer or... |
| `usr/libexec/mios/mios-hardware-fallback` | Automated network and audio fallback manager with operator desktop alert daemon (task_476, task_2709). |
| `usr/libexec/mios/mios-hardware-profile` | MiOS Hardware Target Matrix Classifier & Dynamic Inference Profiler. |
| `usr/libexec/mios/mios-headscale-firstboot` | Generates the initial Headscale config.yaml by reading mios.toml [headscale], [metal.mesh] and [ports] SSOT, ensuring state directories and database paths exist before the container starts. |
| `usr/libexec/mios/mios-hermes-browser` | Launches and manages the ChromeDev flatpak instance on port 9222, providing a dedicated, isolated profile for the Hermes-Agent to perform CDP-based browser actions like navigation and screenshots. |
| `usr/libexec/mios/mios-hermes-dashboard-auth-stub` | A shim script that injects a minimal Python stub for the missing `hermes_cli.dashboard_auth` package to prevent `hermes-dashboard.service` from crash-looping due to a broken upstream import in the... |
| `usr/libexec/mios/mios-hermes-discord-reactions-patch` | Python script that patches gateway/platforms/discord.py to inject a multi-stage emoji progression (📡, 🧠, 🛠️, ⏳) into Discord messages to provide operators with visual feedback on the agent's... |
| `usr/libexec/mios/mios-hermes-firstboot` | Initializes the Hermes gateway and web-ui components by generating /etc/mios/hermes/api.env and seeding /var/lib/mios/hermes/config.yaml based on mios.toml configurations during first boot. |
| `usr/libexec/mios/mios-hermes-init-hook` | Python hook that executes mios-env-probe on the first turn of a session to inject a system environment snapshot into the LLM context, providing the agent with initial awareness of the host... |
| `usr/libexec/mios/mios-hermes-soul-sync` | Syncs the core hermes-soul.md identity file from system shares to the gateway-service home AND every interactive operator ~/.hermes home, so the agent's persona stays consistent across both the... |
| `usr/libexec/mios/mios-hermes-surface.py` | Projects the MiOS face of a Hermes home from mios.toml: renders skins/mios.yaml (the [branding].logo_ascii art over [branding].tagline as the banner hero, [colors] as the palette, [mios].name with... |
| `usr/libexec/mios/mios-hermes-tail` | Tailer script that parses hermes-agent.service logs to extract tool-calls and sub-agent tasks into /var/lib/mios/hermes-tail/latest.json, providing the real-time status bridge for the OWUI... |
| `usr/libexec/mios/mios-host-launch` | Wraps host GUI binaries (e.g., gnome-software) to inject the operator's session environment (DISPLAY, WAYLAND_DISPLAY, DBUS_SESSION_BUS_ADDRESS) via systemd-run when invoked by service-level agents. |
| `usr/libexec/mios/mios-html` | A shim script that resolves and opens the mios.html configurator in the operator's default browser via a WSL UNC path, mapping "configurator" and "settings" commands to the UI for editing mios.toml. |
| `usr/libexec/mios/mios-ide-agents` | The IDE's one agent hook. `mios-ide-agents start -- CMD...` prepares the [ide.agents] CLIs, sign-in |
| `usr/libexec/mios/mios-ide-native-preflight` | Fail closed when a MiOS IDE base lacks SSOT native CLI assets; validate without signing in. |
| `usr/libexec/mios/mios-ide-ssh` | ssh into the IDE container ([ide.ssh], off by default: [ide.ssh].enabled and the user socket): one connection of the operator's mios-ide-ssh.socket (stdin and stdout are the socket) becomes sshd in... |
| `usr/libexec/mios/mios-ingest` | Python script for offline ingestion of local files (md, txt, rst, org) into the Postgres+pgvector knowledge table via parameterized mios-pg-query (extended-protocol bound params), utilizing... |
| `usr/libexec/mios/mios-install-provenance` | Install-provenance record and check. `record` stores the digest of the media an install actually came from (read from the local media, never the registry); `verify` compares the running image digest... |
| `usr/libexec/mios/mios-installer` | Unified cross-platform package manager entry point that abstracts winget, dnf, and flatpak into a single interface for installing, searching, and listing software across Windows and Linux... |
| `usr/libexec/mios/mios-ipkvm-manager` | Dedicated Out-of-Band IP-KVM management mesh and Redfish/PiKVM virtual media provisioner (task_468, task_2701). |
| `usr/libexec/mios/mios-k3s-agent-guard` | Preserves an existing native K3s agent when a server Quadlet shadows it. |
| `usr/libexec/mios/mios-k3s-cluster-config` | Projects SSOT [k3s.cluster] into a k3s config drop-in (/etc/rancher/k3s/config.yaml.d/50-mios-cluster.yaml) so every node either inits the one embedded-etcd cluster, joins it as a server, or joins it... |
| `usr/libexec/mios/mios-k3s-tailscale-frontdoors` | Projects SSOT [k3s.tailscale_operator] into k3s auto-deploy manifests (the Tailscale Kubernetes operator HelmChart, one HA ingress ProxyGroup, one Ingress or LoadBalancer Service per svc: name) under... |
| `usr/libexec/mios/mios-kdump` | Kdump status manager and automated zstd crash dump extractor (task_459). |
| `usr/libexec/mios/mios-keyring-autounlock` | A dual-mode helper that unlocks the gnome-keyring-daemon using credentials from mios.toml, supporting both proactive systemd startup and D-Bus activation to provide libsecret and xdg-desktop-portal... |
| `usr/libexec/mios/mios-keys` | Trusted USB keys (ADR-0033 D4-D9): enrol, the key watch service (lock on removal, power off after grace, 48-hour mesh rule from signed records), status, cancel, records. Off by default... |
| `usr/libexec/mios/mios-kg` | CLI for the PostgreSQL/pgvector Personal Knowledge Graph (PKG) that resolves ambiguous user phrases into concrete app targets via the kg_lookup() helper in the agent-pipe. WS-A3: every read + write... |
| `usr/libexec/mios/mios-knowledge-add` | Registers markdown files or directories into the OWUI `file` table and links them to a named Knowledge collection to enable RAG capabilities for the MiOS-Agent model via meta.knowledge binding. |
| `usr/libexec/mios/mios-knowledge-search` | Python shim providing sub-agents with a tool to query OWUI RAG knowledge collections via the /api/v1/retrieval/process/query endpoint, with a fallback to local pgvector storage if the OWUI API is... |
| `usr/libexec/mios/mios-lan-status` | Checks and configures Windows-side port forwarding for MiOS services (e.g., Open WebUI, mios-llm-light) to ensure LAN/Wi-Fi accessibility from the host machine via a PowerShell helper script. |
| `usr/libexec/mios/mios-lane-view` | Live, read-only lane viewer for an Agents-pane tile -- follows the newest agent session transcript for a worktree (Claude Code and Codex JSONL) and renders thinking, text, tool calls and results,... |
| `usr/libexec/mios/mios-launch` | Universal launcher that resolves and executes applications across multiple environments (internal services, URLs, Windows binaries, MiOS shims, Linux GUI apps, and PATH binaries) based on a... |
| `usr/libexec/mios/mios-launcher-daemon` | Broker service that provides a Unix socket for the mios-hermes agent to execute shell commands within the operator's user context, enabling GUI apps and Windows .exe interop via the operator's... |
| `usr/libexec/mios/mios-livepatch` | Cryptographic MOK livepatch signature gate and IMA measurement logger (task_726). |
| `usr/libexec/mios/mios-locate` | Linux-side filesystem search shim that provides a unified interface for agents to locate files/directories using plocate, locate, or find, supporting filtering by count, extension, type, and specific... |
| `usr/libexec/mios/mios-login-account` | Resolves the DB-driven LOGIN account the dashboards advertise -- the globally-controlled account SSOT (pgvector), NOT the operator DISPLAY name ([user].name). Shared by the Linux dashboard and the... |
| `usr/libexec/mios/mios-luks-enroll` | Idempotent layered-SSOT LUKS2 enrollment; secrets stay on the operator terminal. |
| `usr/libexec/mios/mios-manual` | The generative documentation CLI: builds the comment corpus ledger that makes "this comment's knowledge landed in a doc" machine-checkable and reports the census behind the documentation ratchet.... |
| `usr/libexec/mios/mios-map` | A shim script that constructs and opens Google Maps URLs for locations or directions, providing a single-call interface for agents to bypass complex URL construction and browser-launch logic. |
| `usr/libexec/mios/mios-matugen-render` | Render the Linux desktop palette with matugen using the layered MiOS SSOT accent. |
| `usr/libexec/mios/mios-mcp-gateway` | The signed-in way from the tailnet to this machine's MCP servers: it asks the MiOS Portal about every request, then forwards /mcp to MiOS-MCP and /mcp/computer to the desktop control server. |
| `usr/libexec/mios/mios-mcp-server` | Provides a Model Context Protocol (MCP) server that exposes MiOS verbs and resources through the upstream dual-era FOSS SDK. |
| `usr/libexec/mios/mios-md` | A CLI shim that launches a local browser-based markdown editor and live previewer, converting local files or inline strings into a URL-encoded state for the standalone viewer at... |
| `usr/libexec/mios/mios-mesh-lanes` | Gives this machine the AI lanes of the owner's other MiOS machines: it finds them on the tailnet and writes them as [nodes.*] into the host tier. |
| `usr/libexec/mios/mios-metal-mesh-gen` | Generates Headscale/Tailscale mesh configuration from mios.toml [metal.mesh] SSOT. |
| `usr/libexec/mios/mios-metal-vfio-gen` | Projects mios.toml [metal] into vfio-pci env; with --driverctl DIR resolves [metal.gpu] class selectors against the PCI bus and writes DIR/<pci-address> = vfio-pci (/etc/driverctl.d). Exits non-zero... |
| `usr/libexec/mios/mios-micro-llm` | Thin client for the resident qwen3:1.7b model on the mios-llm-light /v1 lane, providing low-latency (<500ms) classification for mios-log-watcher, mios-cron-director, and other system agents. |
| `usr/libexec/mios/mios-model-router` | Acts as the primary OpenAI-compatible entry point and load balancer for MiOS, routing requests to specific hardware lanes (dGPU, iGPU, CPU) based on performance profiles and managing the 17K-token... |
| `usr/libexec/mios/mios-models` | FBM CLI. `mios models list` prints the DECLARED set from the layered [ai].firstboot_models SSOT joined against what is on disk (it used to glob the filesystem and never open the TOML at all, so it... |
| `usr/libexec/mios/mios-models-firstboot` | FBM first-boot large-model provisioner. Reads [ai].firstboot_models from the layered mios.toml; a Hugging Face `resolve/<rev>` source floats: the revision is resolved to its current commit and the... |
| `usr/libexec/mios/mios-mon.py` | MiOS Unified TUI App -- The single cross-platform shared surface. |
| `usr/libexec/mios/mios-nanokvm-render` | Renders the NanoKVM AI Mode panel's config (/etc/mios/nanokvm-ai.json on the device) from the layered mios.toml [nanokvm] / [nanokvm.ai_mode] SSOT plus the tailnet view (tailscale status --json):... |
| `usr/libexec/mios/mios-netflowd` | In-kernel eBPF network flow collector daemon and summary stream processor (task_455). |
| `usr/libexec/mios/mios-new` | Command-line utility to scaffold new MiOS files from canonical templates, interpolating names, dates, and settings. |
| `usr/libexec/mios/mios-numa-alloc` | MiOS Heterogeneous NUMA Weight Buffer Interleaver and Local Core Affinity Pinner. |
| `usr/libexec/mios/mios-oci-delta-apply` | Rebuilds an OCI layout from the previous one and a delta bundle, and only from a bundle whose manifest carries a valid Ed25519 signature: the manifest pins every block by hash, so the signature... |
| `usr/libexec/mios/mios-oci-delta-service.sh` | Applies a signed image delta bundle and stages the rebuilt image with bootc. Off unless [converge.image].rechunk_enable is true; without the public key ([converge.image].delta_public_key) it refuses... |
| `usr/libexec/mios/mios-open-url` | Resolves and launches a URL in the MiOS-defined default browser or a specified override by resolving mios.toml entries and dispatching via mios-gui to the operator's WSLg desktop session. |
| `usr/libexec/mios/mios-os-control` | The primary entrypoint for MiOS OS-control, providing an OpenAI-compliant tool schema, verb catalog, and skill discovery system derived from mios.toml to allow LLMs to execute system operations... |
| `usr/libexec/mios/mios-os-recipe` | Executes allowlisted, shell-escaped OS-specific commands defined in mios.toml, handling cross-platform path conversion and security-hardened parameter filtering for MiOS system operations. |
| `usr/libexec/mios/mios-oscap-gate` | Thin shim for the BOOT-02 compliance verdict: execs the compiled tools/native/mios-oscap-gate (severity-gated ARF/XCCDF fail count; exit 0 clean, 1 gating fails, 2 unparseable). No parsing here; with... |
| `usr/libexec/mios/mios-oscontrol-health` | Probes the SSOT Windows OS-control executor and the WSL shell interop plane. |
| `usr/libexec/mios/mios-owner-password` | Gives the owner's login (UID 1000) its password at runtime, because an image bakes none: on the first join it takes the owner's hash from the shared login database; a machine with no login database... |
| `usr/libexec/mios/mios-owui-accounts` | Makes Open WebUI's accounts follow the MiOS accounts on this machine: the people in PostgreSQL and the owner, each <name>@[owui.accounts].email_domain, admin only when MiOS says so; the owner's... |
| `usr/libexec/mios/mios-owui-apply-knowledge` | Registers the authoritative MiOS knowledge corpus from FHS paths into the Open WebUI database, linking specific files and their content to the MiOS-Agent model row for RAG-enabled context. |
| `usr/libexec/mios/mios-owui-apply-suggestions` | Clears hardcoded prompt_suggestions from the Open WebUI database to ensure the system defaults to dynamic, LLM-generated suggestions based on the current session's context and locale. |
| `usr/libexec/mios/mios-owui-apply-system-prompt` | Creates or updates the native MiOS Open WebUI workspace model through its authenticated API, preserving legacy models, existing chats, and operator-customized prompts. |
| `usr/libexec/mios/mios-owui-apply-websearch` | Configures Open WebUI web search through its authenticated admin API, deriving the SearXNG URL from native SSOT and preserving custom settings. |
| `usr/libexec/mios/mios-owui-bootstrap-admin` | Bootstraps the first Open WebUI admin in its SQLite database, resolving the ONE SSOT login (the mios.html value) through mios_credentials.surface_password, so first boot never locks it out. |
| `usr/libexec/mios/mios-owui-install-computer-use` | Registers the MiOS Computer Use tool into webui.db to provide the LLM with direct desktop control, vision grounding, and doc-gen capabilities via typed tool_calls instead of generic shell commands. |
| `usr/libexec/mios/mios-owui-install-pipe` | Compatibility firstboot entry point for the canonical native MiOS workspace; delegates to the authenticated, idempotent identity reconciler without creating a second pipe/model or altering installed... |
| `usr/libexec/mios/mios-owui-install-skills` | Import the SSOT-selected canonical SKILL.md packages through maintained Open WebUI skills APIs, preserving operator skills, grants and activation choices. Export is portable and apply is explicit; no... |
| `usr/libexec/mios/mios-owui-install-tools` | Registers the MiOS Verbs toolset into webui.db with a spec list DERIVED from mios.toml [ai.tool_catalogue] + [owui.verbs_tool] (never kept by hand), so Open WebUI's native tool_calls match every... |
| `usr/libexec/mios/mios-owui-signin` | Open WebUI's front door on [ports].open_webui: passes everything on to Open WebUI on [ports].open_webui_app, and signs a person in through Open WebUI's trusted header only when MiOS knows who it is... |
| `usr/libexec/mios/mios-passport` | CLI tool for managing Ed25519 identity keys for MiOS agents, used to provision, rotate, and verify signed passport envelopes for authenticated agent-DB operations like tool calls and skill... |
| `usr/libexec/mios/mios-pc-control` | Provides a Windows-host computer-use interface for MiOS-Agent via PowerShell scripts to perform screen capture, mouse/keyboard input, and window management on WSL2-hosted systems. |
| `usr/libexec/mios/mios-pc-vision` | Provides vision-based grounding for the PC-CONTROL agent by processing screenshots and natural language queries via a local VLM to return precise JSON coordinates for UI element interaction. |
| `usr/libexec/mios/mios-people` | Makes the login database (the account table) of this machine follow the people mios.toml declares ([users.<name>], [accounts.people]): adds, updates and switches off rows, never deletes one, never... |
| `usr/libexec/mios/mios-pg-query` | A standalone Python-based PostgreSQL wire-protocol client used by the MiOS agent plane to execute SQL directly over a loopback TCP socket when psql or podman access is restricted. Two modes: legacy... |
| `usr/libexec/mios/mios-pgvector-major-upgrade` | Boot-time guard that lets the pgvector image float across PostgreSQL MAJORS without stranding the agent datastore -- detects a PG_VERSION/image-tag major mismatch, logical-dumps the old cluster with... |
| `usr/libexec/mios/mios-policy-arbiter` | WS-9 out-of-process HITL policy-arbiter SERVICE. A tiny stdlib HTTP service (no deps, loopback) that answers the agent-pipe's HITL arbiter client (_hitl_arbiter_verdict): POST / with {verb,tier,args}... |
| `usr/libexec/mios/mios-portal-build` | Off-image MiOS-Portal builder: under the heavy-build lock and a systemd-run scope (MemoryMax, no swap) builds localhost/mios-portal-build and runs Surfer + mach in it; output is... |
| `usr/libexec/mios/mios-portal-icons` | Writes (or with --check verifies) the baked MiOS Portal app icons usr/share/mios/portal/icon-192.png and icon-512.png from portal_assets.icon_png, the PNG twin of the Portal's SVG mark in the vendor... |
| `usr/libexec/mios/mios-portal-probe` | MiOS-Portal live probe: launches an isolated headless MiOS-Portal (temporary profile, its own memory-capped user scope, Marionette) and checks (layout) the sketch layout against... |
| `usr/libexec/mios/mios-portal-repair-xdg` | Repair only the current user's active GLib-created Portal browser alias |
| `usr/libexec/mios/mios-portal-tree` | MiOS-Portal build-copy stager and artifact verifier: copies the SSOT-rendered product tree (src/mios-portal) into a Surfer project, fills the @BUILD:<key>@ version sentinels, selects the lane... |
| `usr/libexec/mios/mios-portal-winpack` | MiOS-Portal Windows repack lane: Mozilla's compiled Windows release of the latest Firefox (complete MAR, checked against the release SHA256SUMS) laid out as an app folder, the SAME rendered... |
| `usr/libexec/mios/mios-power-sampler` | Root CPU-package power sampler. It reads the RAPL package zone's energy_uj, which stays root-only (0400): that |
| `usr/libexec/mios/mios-powershell` | Executes PowerShell scripts on Windows via pwsh.exe or powershell.exe, providing a first-class `powershell_run` verb for agents to interact with Windows cmdlets, registry, and COM objects with... |
| `usr/libexec/mios/mios-ps` | Displays a list of all MiOS containers by reading the root-owned podman-ps.json snapshot, allowing non-root users to view container status and images without direct podman socket access. |
| `usr/libexec/mios/mios-pstore` | Persistent pstore ramoops kernel crash buffer manager and post-mortem extractor (task_734). |
| `usr/libexec/mios/mios-rag` | Python tool for RAG retrieval that embeds MiOS documentation into Postgres+pgvector (table mios_rag) via nomic-embed-text to provide context to agents during the agent-pipe enrich stage. WS-A3: the... |
| `usr/libexec/mios/mios-rdp` | [remote.rdp] consumer -- RDP (Windows App / mstsc / FreeRDP) into the operator's LIVE Hyprland session. `render` writes xrdp.ini + sesman.ini to /run/mios/rdp and creates the TLS host cert once;... |
| `usr/libexec/mios/mios-rdp-bind` | Resolves the one interface and the exact addresses the native RDP server may listen on ([remote.rdp] on stdin; metal, WSL mirrored through the Windows tailnet CLI, WSL NAT), and with --classify... |
| `usr/libexec/mios/mios-rdp-rfb-bridge` | [remote.rdp] RFB bridge + remote-display manager between xrdp's libvnc (RFB 3.3, server-chosen security) and wayvnc/neatvnc (RFB 3.8). Per RDP attach it starts a wayvnc child; mode "virtual" first... |
| `usr/libexec/mios/mios-registry` | WS-A17 read-mostly local package-registry CLI. `list` prints the materialized package index, `verify` checks the committed registry.json is in sync with the live SSOT (exit 1 on drift, used by the... |
| `usr/libexec/mios/mios-registry-config` | Renders [registry] from mios.toml and install-time mirror/auth env into containers registries.conf.d mirrors and containers.conf.d pull retries, and wraps service pulls and registry probes with... |
| `usr/libexec/mios/mios-remember` | Active-memory write interface for agents to store/update/delete durable facts in the Postgres+pgvector agent_memory table, scoped global/agent:<name>/conversation:<id>. WS-A3: every write is... |
| `usr/libexec/mios/mios-remote` | Executes the local agent CLI with remote-control mode enabled to allow mobile-to-host session syncing, providing a persistent mobile-driven development loop for MiOS. |
| `usr/libexec/mios/mios-resolve-latest` | Always-latest container image resolver. Reads the sidecar image refs from the mios.toml [image.sidecars] SSOT (never a hand-mirrored list), resolves each to its registry digest, and appends the... |
| `usr/libexec/mios/mios-restart` | Executes smart restarts for MiOS services, handling specific logic for Podman Quadlets (systemctl-based), standard systemd units, and hermes-agent soft restarts to clear in-process skill caches. |
| `usr/libexec/mios/mios-sandbox-exec` | Executes agent-generated code within a bubblewrap-based userspace sandbox, enforcing filesystem isolation, resource limits (cgroups), network restrictions and (task_210) a SECCOMP syscall filter... |
| `usr/libexec/mios/mios-scheduled-research` | Executes scheduled research tasks by processing prompts through the agent-pipe with a bounded research path to prevent resource exhaustion, then reporting results to Discord via mios-discord-send. |
| `usr/libexec/mios/mios-screen-stream` | Hardware-accelerated PipeWire WebRTC desktop video streamer (task_732). |
| `usr/libexec/mios/mios-screenshot` | Screenshot entry point behind the screenshot/snap/prtscr aliases: in a Linux Wayland session it hands off to the native /usr/bin/mios-shot (mios-shot modes and flags pass through; the legacy... |
| `usr/libexec/mios/mios-seccomp-filter` | Emits the compiled seccomp cBPF program that mios-sandbox-exec hands bwrap on --seccomp FD. Reads the denylist and action from mios.toml [sandbox] through the layered resolver, builds the program... |
| `usr/libexec/mios/mios-settings-names` | Gives the power modes in GNOME Settings the names of the MiOS power profiles. Settings takes its texts from gettext; no package ships an en_US catalog for it, and every text that this one lacks comes... |
| `usr/libexec/mios/mios-shaderglass` | ShaderGlass overlay launcher (keybinds, drawer, operator): thin glue for `miosd shaderglass` -- attach/detach/toggle a ShaderGlass pane on a window, setup mode, next shader (cycle, saved per app),... |
| `usr/libexec/mios/mios-shadow-test` | Shadow dual-process candidate daemon validator and query mirroring harness (task_485, task_2718). |
| `usr/libexec/mios/mios-share-picker` | xdg-desktop-portal-hyprland custom picker ([desktop.hyprland.xdph].custom_picker_binary): `miosd shaderglass pick` answers the ShaderGlass supervisor's one-shot request with its target window (no... |
| `usr/libexec/mios/mios-shared-data` | Puts a service's data folder on CephFS when [storage.shared].services names it, lets only one machine run that service, and copies the data there. Run by mios-shared-data@<service>.service. |
| `usr/libexec/mios/mios-shell-ready` | Non-blocking ExecCondition for mios-shell.service; checks that WAYLAND_DISPLAY socket exists and this user's Hyprland process is alive without calling blocking hyprctl IPC. |
| `usr/libexec/mios/mios-shell-session` | SHELL-01 runner for the persistent PTY substrate. Drives tmux with the pure protocol in mios_pipe.routing.pty: `exec` sends one nonce-framed command into the chat's session (creating it under the... |
| `usr/libexec/mios/mios-show-image` | Executes a SearXNG image search and opens the top result's URL in the system's default browser, optionally moving the resulting window to a specified screen position. |
| `usr/libexec/mios/mios-sign-in-helper` | ADR-0033 D2/D3, the owner's choice of 5 December 04:50: the small root helper for sign-ins that run as the person (hyprlock, wayvnc). pam_mios_approve.so asks it on mios-sign-in-helper.socket; it... |
| `usr/libexec/mios/mios-sigpolicy-firstboot` | First-boot signature-policy enforcement bootstrap. When [security.sigstore] opts in (policy_mode = sigstoreSigned or enforce_on_disk = true) run the one-time `bootc switch... |
| `usr/libexec/mios/mios-skill-clone` | Copies system-provided Hermes skills from /usr/share/mios/hermes/skills/ to the agent's writable home directory to allow local modification and overriding of system-wide skill definitions. |
| `usr/libexec/mios/mios-skills` | CLI tool for mining repetitive tool_call sequences into typed-verb DAGs in parameterized Postgres/pgvector, providing a unified skill catalog for mios-agent-pipe, Hermes, and OpenCode to share... |
| `usr/libexec/mios/mios-smart-resize` | Performs 3-constraint spatial normalization for VLM input image resizing and records output dimensions. |
| `usr/libexec/mios/mios-snapshot-restore` | Zero-Knowledge untrusted remote snapshot offline recovery validator (task_466, task_2699). |
| `usr/libexec/mios/mios-snapshot-transport` | Zero-Knowledge untrusted remote snapshot transport protocol client (task_466, task_2699). |
| `usr/libexec/mios/mios-socket-swap` | Zero-downtime systemd socket handoff daemon swapper for agent-pipe (task_486, task_2719). |
| `usr/libexec/mios/mios-sriov-init` | Initializes SR-IOV Virtual Functions on Physical Functions (PFs) by parsing /etc/mios/sriov.conf and writing to /sys/bus/pci/devices/ paths during early boot to enable multi-device networking. |
| `usr/libexec/mios/mios-ssh-dev-cmd` | Prints the LIVE, copy-pasteable "SSH from your host into the code-server dev container at the MiOS root tree" command. Single source of truth shared by the Linux dashboard (mios-dashboard.sh) and the... |
| `usr/libexec/mios/mios-ssot-regen` | One-command regeneration of every mios.toml-derived SSOT projection the drift-gate verifies; runs every generator, names each failure and exits non-zero if any failed (no swallowed exit codes) |
| `usr/libexec/mios/mios-stage-oci-archive` | Stages the built mios oci-archive tarball into the MiOS-Data volume at [field.data_partition].image_archive, where tools/install.sh reads it first (task_1203) |
| `usr/libexec/mios/mios-steam-notify-bridge` | Daemon bridging raw Steam XWayland toast windows to native MiOS Glass notifications. |
| `usr/libexec/mios/mios-steamcmd` | A wrapper for Valve's SteamCMD providing a unified interface for game installation, updates, and status checks via both GUI-based URI dispatching and headless SteamCMD commands for server hosting. |
| `usr/libexec/mios/mios-storage-segregate` | Multi-domain independent LUKS2/fscrypt partition segregater and inert snapshot export tool (task_465, task_2698). |
| `usr/libexec/mios/mios-stresstest` | A developer tool to stress-test the agent-pipe chat endpoint via a Python harness, used to validate system stability, concurrency limits, and latency under load. |
| `usr/libexec/mios/mios-subuid-alloc` | Deterministic /etc/subuid and /etc/subgid subordinate UID/GID allocator (task_421). |
| `usr/libexec/mios/mios-suggestion-refresh` | Refreshes OWUI's ui.prompt_suggestions by analyzing MiOS state (kanban, daemon nudges, recent intents) via a refine model to generate 5-28 context-aware starter chips for the operator. |
| `usr/libexec/mios/mios-summarize` | Provides tiered summarization (L0/L1/L2) via a local LLM on the CPU-bound light lane to generate concise abstracts and structured overviews for efficient document indexing and navigation. |
| `usr/libexec/mios/mios-swarm-pack-firstboot` | Arms declared dedicated CUDA nodes from the resolved SSOT, validates model containment and aggregate VRAM, and publishes per-instance environment only for ready OpenAI model identities. CPU/light and... |
| `usr/libexec/mios/mios-sync-theme` | Legacy theme refresh helper; miosd dotfiles is authoritative for system dotfiles, with [migration].use_rust_projector/[migration].rust_surfaces selecting Rust projection. This helper still refreshes... |
| `usr/libexec/mios/mios-sync-to-root` | Applies the code-server / war-room workspace (an ext4 replica of the MiOS |
| `usr/libexec/mios/mios-sync-toml` | Projects the canonical-owned, drift-prone sections of mios.toml into the two |
| `usr/libexec/mios/mios-sys-env` | Provides a shared, persistent snapshot of hardware, services, and app inventory in pgvector, allowing agents to query current system state via the `sys_env` table instead of performing live probes. |
| `usr/libexec/mios/mios-sys-sync` | Dynamic kernel sysctl/sysfs parameter synchronizer and udev reload daemon (task_766). |
| `usr/libexec/mios/mios-sysmon-line` | Shared status-line emitter for MiOS-Tmux (mios-theme.tmux.conf) and the status island (Sysmon.qml). |
| `usr/libexec/mios/mios-system-status` | Provides a single JSON blob of hardware (CPU, GPU, RAM, Disk), service status, and model data (via the mios-llm-light API) to the `system_status` verb to prevent the LLM from hallucinating system... |
| `usr/libexec/mios/mios-sysview` | Provides a unified system inspection tool for agents to query journalctl, process lists, and podman containers by abstracting complex command construction and flag validation into a single interface. |
| `usr/libexec/mios/mios-tailscale-sync` | Enrolls a logged-out node, syncs Tailscale to SSOT [tailscale]/[headscale], keeps an exit node only while it beats the uplink, applies the [tailscale.serve.routes.*] proxies and the... |
| `usr/libexec/mios/mios-terminal` | Human tmux entrypoint for local terminals and SSH, using the shared MiOS keybinding profile and a socket separate from automation; inside tmux it hands MiOS-Tmux helpers (menus, apps, floats, session... |
| `usr/libexec/mios/mios-tether-android` | Android USB tether link: status classifies attached handsets as NCM (ok) or RNDIS-only (degraded); setup_host addresses the NCM interface; every id, name and address comes from [edge.android_tether]. |
| `usr/libexec/mios/mios-text-edit` | Provides a robust, filesystem-direct text editing primitive for agents to view, create, and mutate files via atomic str_replace or line-based insertion, bypassing unreliable UI-driven keystroke... |
| `usr/libexec/mios/mios-theme-broadcast` | Theme event emitter synchronizing GNOME settings and living wallpaper via DBus and Unix domain sockets (task_444). |
| `usr/libexec/mios/mios-theme-render` | Multi-surface live theme renderer with ANSI OSC 4/10/11 PTY injector and GTK/QT CSS generator (task_443). |
| `usr/libexec/mios/mios-thermald` | Proactive PID thermal daemon and dynamic CPU/GPU power cap modulator (task_487, task_2720). |
| `usr/libexec/mios/mios-thp-tune` | Transparent Huge Pages (THP madvise) and proactive memory compaction tuner (task_744). |
| `usr/libexec/mios/mios-toml-get` | Thin shell-facing CLI over the shared usr/lib/mios/mios_toml.py resolver, with native tools/native/mios-toml-get dispatch. |
| `usr/libexec/mios/mios-tool-clone` | Copies a system-shipped MiOS shim from /usr/libexec/mios/ to /usr/local/bin/ to create a mutable version that overrides the default on PATH, allowing agents to iteratively modify and improve existing... |
| `usr/libexec/mios/mios-tool-search` | A thin client for the agent-pipe tool-search endpoint that performs RAG-based retrieval of the verb catalog to resolve ambiguous intents via semantic similarity scoring. |
| `usr/libexec/mios/mios-tpm-seal` | TPM 2.0 PCR 7/11 automated secret sealing and enrollment manager (task_437). |
| `usr/libexec/mios/mios-ttyd-launch` | Builds the ttyd argv for the bash or powershell web terminal from MIOS_TTYD_* and mios.toml (the bash terminal opens the remote logon, `miosd remote-login web`, unless [ttyd].bash_shell is set or... |
| `usr/libexec/mios/mios-unit-presets` | Applies the MiOS unit preset roster to an installed host, once per unit: mios-install runs it after the root merge, and role-apply at every boot and after mios-pull, so units an update adds are... |
| `usr/libexec/mios/mios-usbguard` | Declarative USBGuard device authorization daemon and read-only storage mounter (task_742). |
| `usr/libexec/mios/mios-user-cephfs` | Global per-user encrypted CephFS subvolume manager with remote snapshot replication (task_472, task_2705). |
| `usr/libexec/mios/mios-userdb-render` | Renders the people of the login database (account table) as systemd-userdb records in /etc/userdb/<name>.user, so getent passwd <name> and id <name> resolve them through nss-systemd without touching... |
| `usr/libexec/mios/mios-v2v-import` | Virt-V2V guest import wrapper resolving storage pool, network, and output format from mios.toml [virt.v2v] SSOT. |
| `usr/libexec/mios/mios-vendor-refresh` | One-command offline asset vendor refresh tool. Re-pulls vendored k3s, cursors, fonts, and wheels at LATEST tag resolution. |
| `usr/libexec/mios/mios-venv-images` | K3S-02 (task 3811, ADR-0031) validates/builds the shared OCI image for [k3s.venv_images.services.*]. Every service keeps its host ExecStart as its container command; configuration, targets, runtimes... |
| `usr/libexec/mios/mios-verify-launch` | Synchronously queries the mios-daemon-agent to verify if an app actually launched via a live window/process probe and historical failure logs, preventing agents from reporting false successes. |
| `usr/libexec/mios/mios-version-lint` | NO-HARDCODE-VERSION law enforcement (Law 7 / ADR-0003). Scans the source tree for hand-pinned version literals in URLs, pip/npm pins, and @sha256 image digests. |
| `usr/libexec/mios/mios-video-encoder-probe` | Multi-vendor hardware video encoder discovery and DMA-BUF capture bridge (task_479, task_2712). |
| `usr/libexec/mios/mios-viking` | Provides a tiered, read-only virtual filesystem (viking://) for agents to navigate local skills, knowledge, and memory via L0 (abstract), L1 (overview), and L2 (raw) levels to manage context window... |
| `usr/libexec/mios/mios-vscode-custom-css` | MiOS VS Code and code-server Custom CSS extension installer and workbench patcher. |
| `usr/libexec/mios/mios-wallpaper` | Unified CLI entry point and execution wrapper for the MiOS Living Wallpaper daemon (WBRAND-05 / task_722). |
| `usr/libexec/mios/mios-web-extract` | Fetch readable source text while retaining explicit article/publication metadata for dated evidence; publication, modification, retrieval and event dates remain distinct. |
| `usr/libexec/mios/mios-web-search` | Python backend for the web_search verb that queries a local SearXNG instance using concurrent fan-out (RAG-Fusion) to provide agents with real-time, grounded data for facts, weather, and news. |
| `usr/libexec/mios/mios-webtools-firstboot.sh` | Build-if-missing bootstrap for the mios-webtools container images |
| `usr/libexec/mios/mios-win-scan` | Wine-free native enumerator of the REAL Windows host's installed apps + games, read straight off the drvfs /mnt mount (NO .exe execution) so the inventory is correct even when WSL-interop is hijacked... |
| `usr/libexec/mios/mios-window` | A title-pattern-driven wrapper for mios-pc-control that allows agents to perform window operations (center, focus, move, resize) using human-readable titles instead of raw handles. |
| `usr/libexec/mios/mios-window-active` | Provides a JSON-formatted status of a specific application's window state, used by MiOS Agents to verify if a process is actually visible and presented to the operator rather than just running in the... |
| `usr/libexec/mios/mios-windows` | Provides a bridge for the agent to execute Windows-side commands, launch GUI applications, or run elevated PowerShell scripts via WSL interop or Tailscale SSH from within the WSL2 environment. |
| `usr/libexec/mios/mios-winget` | Wraps winget.exe via WSL interop to provide a unified JSON-structured interface for MiOS agents to search, install, upgrade, and manage Windows-side packages from the Linux-side agent stack. |
| `usr/libexec/mios/mios-wol-proxy` | Signed Proxy WoL with SecureON payload and peer wake daemon (task_467, task_2700). |
| `usr/libexec/mios/mios-workspace-dispatch` | MiOS AI Workspace local delivery and task journal. Never forward raw journal or pane text. |
| `usr/libexec/mios/mios-workspace-guard` | Pre-tool workspace-only execution guard, native CLI harness capability inventory, and read-only live pane classifier for MiOS AI Workspace supervision. |
| `usr/libexec/mios/mios-workspace-peer` | Exchanges explicitly addressed workspace notes over one authenticated SSH pipe. |
| `usr/libexec/mios/mios-wsl-export` | The one WSL exporter: turns an exported rootfs tar into mios.wsl (gzip tar) with /etc/wsl-distribution.conf rendered from [wsl2.distribution], and gates an archive (no kernel, no resolv.conf, [oobe]... |
| `usr/libexec/mios/mios-wsl-flatpak-export-sync.sh` | Mirror flatpak's `.desktop` + icon exports into the system XDG dirs so |
| `usr/libexec/mios/mios-wsl-flatpak-heal` | Ensures the flatpak-portal and xdg-desktop-portal services are active and responsive on the user bus to prevent sandbox credential failures in WSL2 environments. |
| `usr/libexec/mios/mios-wsl-sshd-ports` | Writes the sshd port arguments of a WSL guest before sshd starts (sshd.service ExecStartPre). Off unless [remote.transports.ssh].wsl_mirrored_drop_admin is true. Then, under WSL mirrored networking... |
| `usr/libexec/mios/mios-wslg-env-import` | Injects WSLg display, Wayland, and PulseAudio environment variables into the systemd --user manager and D-Bus activation environment to ensure GUI applications and Flatpaks can reach the WSLg... |
| `usr/libexec/mios/mios-xdp` | Native eBPF XDP network fastpath and WireGuard packet router manager (task_746). |

<!-- derived from the AI-hint headers of 311 file(s) matching usr/libexec/mios/mios-* -->
<!-- /MIOS-GEN:index:usr/libexec/mios/mios-* -->

## Generators and repo tooling (`tools/`)

Everything that projects the SSOT into a derived surface. If a file in the tree
is generated, its generator is here.

<!-- MIOS-GEN:index:tools/*.py -->
| File | What it is |
|---|---|
| `tools/audit-image-provisioning.py` | Post-build image-audit validator asserting provisioning status (AGY / task_3332). |
| `tools/check-alias-parity.py` | alias-derivation parity -- mios_toml.get_aliases vs the alias column of names.generated.txt. |
| `tools/check-bake-registry.py` | Opt-in gate: resolve every registry image of [build.bake].core to a digest, record them in the SBOM. |
| `tools/check-ci-workflow-parity.py` | Fails when the GitHub and Forgejo workflows do not carry the same named gate steps ([ci.parity] in the SSOT). |
| `tools/check-cross-repo-equivalence.py` | Law 15 cross-repo equivalence gate: hashes the [dotfiles.registry] section and the theme templates/fixtures trees in mios.git and the sibling mios-bootstrap checkout; fails on any divergence. |
| `tools/check-doc-metrics.py` | TD-8 gate. Re-derives line-count claims ("~26k", "8,961 lines", "9k-ln") written next to a tracked file path in docs and fails when they deviate from the real line count beyond... |
| `tools/check-docs.py` | Documentation-plane drift gates in one module: ratchet monotonicity, manual links, comment-lexer equivalence, header comment syntax, generated prose in resolvers, redaction coverage. The subcommand... |
| `tools/check-plane-boundary.py` | gate for the Blade/guest plane boundary (task_3162). Every capability an archetype grants has a declared role shape; a guest-plane archetype never grants a Blade-plane capability. |
| `tools/check-projector-coverage.py` | Gate check_projector_coverage: every projected artifact is claimed by a [dotfiles.registry.*] surface and every demoted producer hands off to the engine. |
| `tools/check-registrations.py` | Commit-time and tree-time assertion that no gate registration was silently dropped: every tools/check-* is called from somewhere, every check_ function is dispatched, no dispatch or negative-test... |
| `tools/check-release-readiness.py` | Read-only release admission for the exact upstream MiOS build, separate from CI/preview preflight. |
| `tools/check-rollout-preflight.py` | Read-only rollout receipt/preflight for the existing MiOS provisioning workflow. Maps install type to the build-generated manifest and refuses unsafe activation. Does not deploy, reboot, or change... |
| `tools/check-runtime.py` | Runtime and unit gates in one module: container names, privileged Quadlets, service URLs, daemon governor coverage, firstboot degrade-open, firstboot provisioners, artifact verification, resolver... |
| `tools/check-ssot.py` | SSOT-plane drift gates in one module: mios.toml integrity, consumer keys, unit projection, port fallbacks and binding, variant registry, deploy formats, role SSOT, node pool, blade coverage and fleet... |
| `tools/check-tasks.py` | Task-plane drift gates in one module: the retired TASKS.md table-vs-section parity, AGY task schema, and task id/dependency resolution, over the frozen lists tasks.jsonl keeps (ADR-0028). |
| `tools/check-testhygiene.py` | Test-and-fixture hygiene gates in one module: leaked fixtures, temp fixture cleanup, negative-test registration, Rust test coverage, schema consumers, tracked-file readability and module length. The... |
| `tools/ci-suites.py` | Resolves the [ci] suite registry for the runners and fails when a tracked suite is neither registered in a tier nor exempted. |
| `tools/compile-dashboard-binary.py` | MiOS dashboard binary compiler |
| `tools/dev/journal-sync.py` | Parses legacy Markdown-based memory logs and synchronizes them into structured JSONL format for the MiOS memory system, extracting timestamps, agent IDs, thoughts, and actions. |
| `tools/dev/refresh-env.py` | Syncs .ai-environment.json with .vscode/settings.json to synchronize editor font preferences and update the environment's last_refresh timestamp for consistent UI/UX across tools. |
| `tools/drift-checks.py` | The three largest drift checks, lifted out of their shell heredocs so they can be imported, linted and tested. |
| `tools/lib/generate-build-scripts.py` | Generates a consolidated markdown reference of all build scripts in execution order, used by agents to map the MiOS build pipeline, i... |
| `tools/lib/generate-sbom.py` | Parses mios.toml to generate MiOS-SBOM.csv, aggregating package metadata, Quadlet image references, and environment defaults to provide a comp... |
| `tools/lib/qemu_greenboot_runner.py` | Headless QEMU microVM boot + Greenboot health-receipt verifier (task_445). Fail-closed; pure functions, injectable process runner. |
| `tools/mios-agent-apps-build.py` | Opt-in private graphical agent app image, canonical agent_cli.desktop_apps. |
| `tools/mios-agent-apps-launch.py` | Opt-in private graphical agent app image, canonical agent_cli.desktop_apps. |
| `tools/mios-agent-apps-plan.py` | Opt-in private graphical agent app image, canonical agent_cli.desktop_apps. |
| `tools/mios-agent-apps-transport-canary.py` | Verify descriptor transfer to a rootless fixture over one private synthetic transport channel. |
| `tools/mios-artifact-ingest.py` | the ingest validator for the daily out-of-loop artifact bundle. It alone may print ACCEPTED ([artifacts.daily].ingest_validator). |
| `tools/mios-fleet-plan.py` | Resolve numbered task overrides to immutable task IDs before assigning workstreams to heads. |
| `tools/mios-owui-migration/plan.py` | Pure, fail-closed manifest planner for Open WebUI consolidation. |
| `tools/mios-owui-migration/sqlite_inventory.py` | Read-only Open WebUI SQLite inventory for consolidation planning; opens the DB read-only and the CLI emits aggregate counts, never records or credentials. |
| `tools/mios-owui-migration/test_plan.py` | Synthetic checks for fail-closed Open WebUI consolidation planning. |
| `tools/mios-owui-migration/test_sqlite_inventory.py` | Synthetic SQLite fixtures checking the read-only Open WebUI inventory: stale grant principals rejected, counts only. |
| `tools/mios-repro-compare.py` | Compares two rootfs trees from one commit and names the FIRST divergent path (reproducibility gate, task_1606). |
| `tools/mios-unit-oracle.py` | Python reference renderer for [units.*]; the oracle the Rust mios-unit-gen differential suite diffs against. |
| `tools/mios-unit-ref.py` | Python reference renderer for [units.*]; the rollback twin of the compiled mios-unit-gen projection (project_units / write_projection), selected per unit family by automation/33-generate-quadlets.sh... |
| `tools/mios_port_keys.py` | The one derivation of the numeric [ports] keys that the service-url gate (tools/check-runtime.py) and the port-binding gate (tools/check-ssot.py) both count. |
| `tools/mios_tracked.py` | Lists tracked files or walks filesystem trees under one explicit enumeration contract (git-index vs filesystem-walk with canonical skip rules). |
| `tools/namespace-bijection.py` | Fails when one MIOS_* env name is derived from two distinct SSOT dotted paths, unless allowlisted. |
| `tools/patches/portal/phone_mode.py` | Reference tooling (never applied by the build): plans a capped, aspect-matched, even-sized private desktop mode from a measured phone CSS viewport and device pixel ratio, budgeted by orientation and... |
| `tools/patches/portal/private_output_apply.py` | Reference tooling (source-only, no CLI or production hook): guard that applies a phone_mode plan to the owner's private HEADLESS-MIOS output only after verifying the owner's sockets, a private... |
| `tools/patches/portal/test_phone_mode.py` | Unit tests for the reference phone_mode planner: aspect, pixel budget, even sizes, no upsampling and input validation. |
| `tools/patches/portal/test_private_output_apply.py` | Unit tests for the reference private-output guard against a fake output: refusals for changed sockets, another UID, non-private layouts, ambiguous status and live clients, and rollback only to a... |
| `tools/pipe-parity-check.py` | Drift check helper for verifying surface parity and one-way imports. |
| `tools/projection_consumers.py` | Law 8 consumer leg -- runs the validator each [laws.projection_registry] row names on that row's rendered output; driven only by the SSOT tables. |
| `tools/provision-agent-mtls.py` | Provision the MiOS agent mTLS PKI (#54 zero-trust federation): self-signed CA + agent cert/key. |
| `tools/read-ssot-key.py` | Prints one dotted SSOT key, exiting non-zero when it is absent so a shell caller cannot silently default it. |
| `tools/render-android-portal-themes.py` | Generate Android MiOS Portal day/night theme, glass physics, brand strings, and launcher icons from mios.toml SSOT. |
| `tools/render-android-terminal-themes.py` | Export both Android Terminal color themes from MiOS's vendor palette. |
| `tools/render-ios-portal-themes.py` | Generate iOS MiOS Portal SSOT theme, glass physics, brand constants, Asset Catalog colorsets, and AppIcon from mios.toml via the shared Android resolver. |
| `tools/resolver-differential-oracle.py` | Differential oracle for one mios.toml: resolves it with mios-resolver --emit=json, mios_toml.py and userenv.sh and prints every disagreement. |
| `tools/sync-bootstrap.py` | Compatibility CLI for native mios-gen bootstrap-sync; no Python mirror or silent fallback. |
| `tools/templates-parity.py` | Cross-repo parity gate (Law 15): [templates.*] keys and usr/share/mios/templates/ bytes must match mios-bootstrap, or be declared in [templates_parity]. |
| `tools/test_audit_version_literals.py` | Black-box controls for the native version gate replacing the retired Python scanner. |
| `tools/test_check-docs.py` | Sibling unit tests for tools/check-docs.py -- one suite per subcommand, each owning its counters and returning its own verdict. |
| `tools/test_check-runtime.py` | Sibling unit tests for tools/check-runtime.py -- one suite per subcommand; the unittest suites run under one discovery pass, the script-style suites return their own verdict. |
| `tools/test_check-ssot.py` | Sibling unit tests for tools/check-ssot.py -- one suite per subcommand. Class names are prefixed because five TestCase names collide across the merged sources. |
| `tools/test_check-tasks.py` | Sibling unit tests for tools/check-tasks.py -- one suite per subcommand (status-parity, schema, agy), each with its own failure counter. |
| `tools/test_check-testhygiene.py` | Sibling unit tests for tools/check-testhygiene.py -- one suite per subcommand; the unittest suites run under one discovery pass, the two script-style suites return their own verdict. |
| `tools/test_ci-suites.py` | Registry rejection and bounded producer controls for the shared CI workflow helpers. |
| `tools/test_configurator_security.py` | The Portal's status and goals card: runs the served /portal/status.js and the Portal's own mount in node against hostile labels, old payloads and failed answers. The settings page has its own tests. |
| `tools/test_conformance_golden.py` | Golden CLI fixture and template conformance test runner against committed independent golden.snap without auto-regeneration. |
| `tools/test_drift-checks.py` | Sibling test for tools/drift-checks.py; asserts each extracted check is importable, dispatchable and agrees with the shell gate. |
| `tools/test_generate-gate-index.py` | Sibling test for tools/generate-gate-index.py; proves a row never carries a description belonging to another check. |
| `tools/test_generator_check_agrees_with_write.py` | Asserts a generator's --check mode compares what its write mode produces; the pairs are read from the gate's own projection-evidence emitter, not listed here. |
| `tools/test_mios_access_shared.py` | Tests that the people (account rows) come from the shared login database when the machines share one, this machine's own copy first, and from the local pgvector otherwise. |
| `tools/test_mios_tracked.py` | Fixtures for mios_tracked.py -- proves a dead git and an empty listing both raise instead of reading as a clean, empty tree. |
| `tools/test_monitor_ports.py` | mios-mon service dots read the procfs LISTEN table instead of connecting to every [ports] service each refresh (a connect probe made xrdp fork and log a failed handshake every 3 s). |
| `tools/test_monitor_runtime.py` | Verify actual monitor lifecycle restores caller signal handlers before launching another terminal client, including real Linux Textual stale-handler failure. |
| `tools/test_native_generator_dispatch.py` | Exercise real native management/generator dispatch without retired Python scripts. |
| `tools/test_pipefail_discipline.py` | Deterministic static and behavioral two-sided regression tests for shell pipefail masking (task_2436 / task_00000002C3S8RMCX4ZK46NW30V): ensures fixed automation/test pipelines propagate upstream... |
| `tools/test_rdp_priv_unit.py` | mios-rdp-priv@.service must keep CAP_SYS_PTRACE in its bounding set (TLS-KEY reads the caller's /proc/<pid>/exe, owned by the operator) while ptrace(2) stays outside its syscall filter. |
| `tools/test_read-ssot-key.py` | Sibling test for tools/read-ssot-key.py; proves an absent key exits non-zero instead of printing a default. |
| `tools/test_render-mios-workspace-agent.py` | Sibling unit tests for tools/render-mios-workspace-agent.py: per-CLI agent schemas (Vibe keys, Codex fields, Claude role frontmatter), subagents.json projection, single-source routing injection and... |
| `tools/test_routing_security.py` | Execute actual relay handler bodies with faulting clients to prove exception details remain server-side while success responses remain intact; pin the model router's advertised context to SSOT... |
| `tools/test_sync-bootstrap.py` | Real native bootstrap-sync CLI fixtures prove read-only checks, convergence, confinement and fail-closed dispatch. |
| `tools/test_sync-dotfiles.py` | Hermetic fixtures for `mios-gen sync-dotfiles`: ADR-0024 prune and --check both ways, surface modes, empty partition fails loud, forwardPorts/containerEnv from [ports] keys and resolved MIOS_* names,... |
| `tools/test_templates_golden.py` | Golden fixture test runner for mios-new template generator across all 20 template types. |
| `tools/test_verify-images.py` | Sibling test for tools/verify-images.py; proves an empty build tree and a zero-filled artifact are both rejected. |
| `tools/verb-template-check.py` | Validates verb command templates against declared verb arguments and synonyms at build time. |
| `tools/verify-images.py` | Verifies the built deployment artifacts against the SSOT format matrix; an empty or partial build tree is a failure that names the formats that produced nothing. |

<!-- derived from the AI-hint headers of 82 file(s) matching tools/*.py -->
<!-- /MIOS-GEN:index:tools/*.py -->

## Libraries (`usr/lib/mios`)

<!-- MIOS-GEN:index:usr/lib/mios/*.py -->
| File | What it is |
|---|---|
| `usr/lib/mios/agent-pipe/bench_mios_mcp_transport.py` | Measure warm MCP adapter latency or compare read-only Python and Rust stdio replies. |
| `usr/lib/mios/agent-pipe/context_compactor.py` | Hierarchical semantic context compactor and invariant pinning manager in agent-pipe (task_619, task_620). |
| `usr/lib/mios/agent-pipe/council.py` | Multi-agent 3-peer council swarm and weighted Byzantine consensus engine in agent-pipe (task_599, task_600). |
| `usr/lib/mios/agent-pipe/macaroon_auth.py` | Ephemeral HMAC Macaroon minter and attenuated caveat verifier in agent-pipe (task_667, task_668). |
| `usr/lib/mios/agent-pipe/mios_a2a.py` | Re-export shim for mios_pipe.federation.a2a |
| `usr/lib/mios/agent-pipe/mios_a2a_client.py` | Re-export shim for mios_pipe.federation.a2a_client |
| `usr/lib/mios/agent-pipe/mios_a2a_delegation.py` | MiOS system and orchestration module providing mios a2a delegation capabilities. |
| `usr/lib/mios/agent-pipe/mios_a2a_principal.py` | Re-export shim for mios_pipe.identity.principal |
| `usr/lib/mios/agent-pipe/mios_aci.py` | Re-export shim for mios_pipe.routing.aci |
| `usr/lib/mios/agent-pipe/mios_agent_call.py` | Re-export shim for mios_pipe.routing.agent_call |
| `usr/lib/mios/agent-pipe/mios_agentreg.py` | Re-export shim for mios_pipe.routing.agentreg |
| `usr/lib/mios/agent-pipe/mios_arbiter.py` | Re-export shim for mios_pipe.access.arbiter |
| `usr/lib/mios/agent-pipe/mios_argval.py` | Verb argument validation and synonym mapping helper (WS-DEBT / TD-5 / task_251). Extracted from mios_dispatch.py. Pure helper, must NOT import server.py or... |
| `usr/lib/mios/agent-pipe/mios_ast_diff.py` | Tree-Sitter & Structural AST diff engine and 2-peer review merge gating for agent-pipe. |
| `usr/lib/mios/agent-pipe/mios_audio_stream.py` | Low-latency WebRTC streaming audio ingress and streaming Whisper STT bridge (task_477, task_2710). |
| `usr/lib/mios/agent-pipe/mios_audio_tts.py` | Concurrent streaming Piper TTS audio synthesis and PipeWire buffer feeder (task_478, task_2711). |
| `usr/lib/mios/agent-pipe/mios_audit.py` | Re-export shim for mios_pipe.observability.audit |
| `usr/lib/mios/agent-pipe/mios_batch.py` | Re-export shim for mios_pipe.scheduler.batch |
| `usr/lib/mios/agent-pipe/mios_bench.py` | Re-export shim for mios_pipe.scheduler.bench |
| `usr/lib/mios/agent-pipe/mios_blades.py` | Re-export shim for mios_pipe.scheduler.blades |
| `usr/lib/mios/agent-pipe/mios_capreg.py` | Re-export shim for mios_pipe.lifecycle.capreg |
| `usr/lib/mios/agent-pipe/mios_chat.py` | Re-export shim for mios_pipe.routing.chat |
| `usr/lib/mios/agent-pipe/mios_classify.py` | Re-export shim for mios_pipe.routing.classify |
| `usr/lib/mios/agent-pipe/mios_clusterhealth.py` | Re-export shim for mios_pipe.kernel.clusterhealth |
| `usr/lib/mios/agent-pipe/mios_codemode.py` | Re-export shim for mios_pipe.routing.codemode |
| `usr/lib/mios/agent-pipe/mios_cold_evict.py` | Re-export shim for mios_pipe.scheduler.cold_evict |
| `usr/lib/mios/agent-pipe/mios_compact.py` | Re-export shim for mios_pipe.context.compact |
| `usr/lib/mios/agent-pipe/mios_config.py` | Re-export shim for mios_pipe.kernel.config |
| `usr/lib/mios/agent-pipe/mios_cost.py` | Re-export shim for mios_pipe.observability.cost |
| `usr/lib/mios/agent-pipe/mios_council_diversity.py` | Re-export shim for mios_pipe.routing.council_diversity |
| `usr/lib/mios/agent-pipe/mios_crl.py` | Re-export shim for mios_pipe.identity.crl |
| `usr/lib/mios/agent-pipe/mios_ctxpack.py` | Re-export shim for mios_pipe.context.ctxpack |
| `usr/lib/mios/agent-pipe/mios_cua.py` | Re-export shim for mios_pipe.routing.cua |
| `usr/lib/mios/agent-pipe/mios_daemons.py` | Re-export shim for mios_pipe.kernel.daemons |
| `usr/lib/mios/agent-pipe/mios_dag_exec.py` | Re-export shim for mios_pipe.routing.dag_exec |
| `usr/lib/mios/agent-pipe/mios_dci.py` | Re-export shim for mios_pipe.routing.dci |
| `usr/lib/mios/agent-pipe/mios_deliberate.py` | MiOS system and orchestration module providing mios deliberate capabilities, MAO-02 model-gated deliberation, and persisted Decision Packet validation. |
| `usr/lib/mios/agent-pipe/mios_dispatch.py` | Verb->bash DISPATCH chokepoint extracted VERBATIM from server.py (refactor R7 wave). |
| `usr/lib/mios/agent-pipe/mios_dispatcher.py` | Re-export shim for mios_pipe.routing.dispatcher |
| `usr/lib/mios/agent-pipe/mios_drain_handler.py` | Graceful worker shutdown and SIGTERM drain handler in server.py. |
| `usr/lib/mios/agent-pipe/mios_embed_backfill.py` | Re-export shim for mios_pipe.memory.embed_backfill |
| `usr/lib/mios/agent-pipe/mios_endpoints.py` | Re-export shim for mios_pipe.routing.endpoints |
| `usr/lib/mios/agent-pipe/mios_events.py` | Authenticated WebSocket real-time agent execution token stream hub (task_462). |
| `usr/lib/mios/agent-pipe/mios_evict.py` | Re-export shim for mios_pipe.scheduler.evict |
| `usr/lib/mios/agent-pipe/mios_fanout.py` | Re-export shim for mios_pipe.routing.fanout |
| `usr/lib/mios/agent-pipe/mios_firewall.py` | Re-export shim for mios_pipe.access.firewall |
| `usr/lib/mios/agent-pipe/mios_gateway_queue.py` | Re-export shim for mios_pipe.routing.gateway_queue |
| `usr/lib/mios/agent-pipe/mios_gossip.py` | Re-export shim for mios_pipe.kernel.gossip |
| `usr/lib/mios/agent-pipe/mios_grounding.py` | Re-export shim for mios_pipe.context.grounding |
| `usr/lib/mios/agent-pipe/mios_hitl.py` | Re-export shim for mios_pipe.access.hitl |
| `usr/lib/mios/agent-pipe/mios_hitlflow.py` | Re-export shim for mios_pipe.access.hitlflow |
| `usr/lib/mios/agent-pipe/mios_hopbudget.py` | Re-export shim for mios_pipe.routing.hopbudget |
| `usr/lib/mios/agent-pipe/mios_http_caps.py` | Re-export shim for mios_pipe.federation.http_caps |
| `usr/lib/mios/agent-pipe/mios_httpx.py` | Async HTTPX transport client pool and stream decoder for MiOS agent-pipe. |
| `usr/lib/mios/agent-pipe/mios_interop.py` | Re-export shim for mios_pipe.routing.interop |
| `usr/lib/mios/agent-pipe/mios_isolation.py` | 4-Tier Sandbox Execution Ladder, Tetragon eBPF Enforcement Plane & Law 5 Cryptographic Audit Engine (WS-SEC / Milestone M4). |
| `usr/lib/mios/agent-pipe/mios_jsonsalvage.py` | Re-export shim for mios_pipe.routing.jsonsalvage |
| `usr/lib/mios/agent-pipe/mios_kernel.py` | Re-export shim for mios_pipe.kernel.kernel |
| `usr/lib/mios/agent-pipe/mios_knowledge.py` | Re-export shim for mios_pipe.memory.knowledge |
| `usr/lib/mios/agent-pipe/mios_kv_compact.py` | Semantic KV-cache context compaction engine and episodic summary generator for agent-pipe. |
| `usr/lib/mios/agent-pipe/mios_kvfork.py` | task_284 task_3218 Turn-boundary preemption & snapshot-suspend-resume via llama.cpp KV-cache slot save/restore API (/slots endpoint). Suspended conversations are checkpointed to... |
| `usr/lib/mios/agent-pipe/mios_kvgc.py` | Re-export shim for mios_pipe.context.kvgc |
| `usr/lib/mios/agent-pipe/mios_lanes.py` | Re-export shim for mios_pipe.routing.lanes |
| `usr/lib/mios/agent-pipe/mios_lanes_resolver.py` | Re-export shim for mios_pipe.routing.lanes_resolver |
| `usr/lib/mios/agent-pipe/mios_manifest.py` | Re-export shim for mios_pipe.lifecycle.manifest |
| `usr/lib/mios/agent-pipe/mios_manifest_rag.py` | Manifest-guided tree retrieval: prune node summaries top-down, then rank surviving leaves by vector similarity. |
| `usr/lib/mios/agent-pipe/mios_mcp.py` | Re-export shim for mios_pipe.transport.mcp_gateway |
| `usr/lib/mios/agent-pipe/mios_mcp_manifest.py` | Re-export shim for mios_pipe.transport.mcp_manifest |
| `usr/lib/mios/agent-pipe/mios_mcp_schema.py` | Re-export shim for mios_pipe.transport.mcp_schema |
| `usr/lib/mios/agent-pipe/mios_mcp_transport.py` | Re-export shim for mios_pipe.transport.mcp_transport |
| `usr/lib/mios/agent-pipe/mios_memguard.py` | Re-export shim for mios_pipe.access.memguard |
| `usr/lib/mios/agent-pipe/mios_memory.py` | Re-export shim for mios_pipe.memory.memory |
| `usr/lib/mios/agent-pipe/mios_memory_distill.py` | task_719 deterministic memory distillation + non-blocking vector reindex contract. |
| `usr/lib/mios/agent-pipe/mios_mesh_distributor.py` | Multi-node dynamic AI workload partitioner and capability-aware task router (task_481, task_2714). |
| `usr/lib/mios/agent-pipe/mios_native_loop.py` | Re-export shim for mios_pipe.routing.native_loop |
| `usr/lib/mios/agent-pipe/mios_native_sharing.py` | Consume only the native SSHSIG shared-pool lease carried on existing cluster health. Never infer routing authority from HTTP metadata alone. |
| `usr/lib/mios/agent-pipe/mios_net_anomaly.py` | Jensen-Shannon divergence network anomaly detector and PostgreSQL threat_events vector sink (task_456). |
| `usr/lib/mios/agent-pipe/mios_ocr_mask.py` | Lightweight on-device OCR regex credential masking pipeline for vision frames (task_484, task_2717). |
| `usr/lib/mios/agent-pipe/mios_oscontrol.py` | Re-export shim for mios_pipe.routing.oscontrol |
| `usr/lib/mios/agent-pipe/mios_owui.py` | Re-export shim for mios_pipe.routing.owui |
| `usr/lib/mios/agent-pipe/mios_pdp.py` | Re-export shim for mios_pipe.access.pdp |
| `usr/lib/mios/agent-pipe/mios_persona.py` | Dynamic agent persona synthesis based on task domain classification. |
| `usr/lib/mios/agent-pipe/mios_pg.py` | Re-export shim for mios_pipe.memory.pg |
| `usr/lib/mios/agent-pipe/mios_pg_events.py` | PostgreSQL LISTEN/NOTIFY reactive event bus with channel allowlist validation, secret-free payload parsing, bounded reconnect backoff, and fail-open polling fallback for background daemons (task_286,... |
| `usr/lib/mios/agent-pipe/mios_pipe/__init__.py` | root of mios_pipe package. Sanitizes empty MIOS_* env vars on import so |
| `usr/lib/mios/agent-pipe/mios_pipe/access/__init__.py` | access manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/access/arbiter.py` | WS-9 out-of-process policy-arbiter DECISION core. Pure-stdlib verdict logic the mios-policy-arbiter service uses to answer the agent-pipe's... |
| `usr/lib/mios/agent-pipe/mios_pipe/access/authn.py` | Authentication / caller-key helpers extracted from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/access/firewall.py` | Provenance-taint + Semantic Firewall plane extracted verbatim from server.py (refactor R7 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/access/hitl.py` | Provides deterministic logic for the WS-6 HITL approval gate, determining if actions should proceed or be blocked/logged based on verb scope and mode. |
| `usr/lib/mios/agent-pipe/mios_pipe/access/hitlflow.py` | HITL ask-to-run + runtime approval-gate flow extracted verbatim from server.py (refactor R7 security wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/access/memguard.py` | WS-MEM-VALIDATE write-time memory-poisoning guard (OWASP ASI08). |
| `usr/lib/mios/agent-pipe/mios_pipe/access/pdp.py` | WS-A9 Policy Decision Point (PDP) -- the pure capability/risk decision core shared by the agent-pipe's RBAC SURFACE filters (_agent_rbac_filter... |
| `usr/lib/mios/agent-pipe/mios_pipe/access/policy.py` | RBAC/PDP/quota + human-in-the-loop POLICY plane extracted verbatim from server.py (refactor R7 security wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/access/quarantine.py` | CaMeL dual-context QUARANTINE boundary -- the deeper half of the F2/task_33 prompt-injection defense (Debenedetti et al., "Defeating Promp... |
| `usr/lib/mios/agent-pipe/mios_pipe/access/quota.py` | WS-6 per-user quota + rate-limit core. Pure-stdlib tracker modelled on the LiteLLM per-key budget + RPM pattern: each user gets a sliding-win... |
| `usr/lib/mios/agent-pipe/mios_pipe/access/sandbox.py` | WS-A13 risk-tier dispatch-sandbox profile resolver. Pure-stdlib core that maps a verb's permission tier (read|write|interactive) to a Sandb... |
| `usr/lib/mios/agent-pipe/mios_pipe/access/seccomp.py` | task_210 seccomp filter builder for the risk-tier dispatch sandbox. |
| `usr/lib/mios/agent-pipe/mios_pipe/access/secset.py` | WS-A14 SSOT-derived security sets. Pure-stdlib resolver that derives the agent-pipe's high-privilege verb set (the taint-firewall + HITL gat... |
| `usr/lib/mios/agent-pipe/mios_pipe/account_identity.py` | Versioned account identity from the shared login database. The kernel names the caller; a local cache is never the authority. |
| `usr/lib/mios/agent-pipe/mios_pipe/agent_apps_launch.py` | Optional GUI sidecar launcher catalog. Reads [agent_cli.desktop_apps] when present; never builds an image or opens a display. |
| `usr/lib/mios/agent-pipe/mios_pipe/approvals.py` | ADR-0033 D2/D3 in the Portal: approval requests of sign-ins (opened by pam_mios_approve.so or the Portal's own second step, shown on the person's unlocked MiOS desktops by ApprovalPrompt.qml,... |
| `usr/lib/mios/agent-pipe/mios_pipe/auth.py` | Extracted module for auth.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/context/__init__.py` | context manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/context/compact.py` | WS-A5 rolling-summary compaction planner for the agent-pipe. When a conversation's message history exceeds a token budget, plan_compaction... |
| `usr/lib/mios/agent-pipe/mios_pipe/context/ctxpack.py` | WS-A5 priority token-budget context packer for the agent-pipe. |
| `usr/lib/mios/agent-pipe/mios_pipe/context/grounding.py` | Per-turn ENV-GROUNDING subsystem extracted verbatim from server.py (refactor R2 leaf wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/context/kvgc.py` | WS-A4 KV-cache file garbage-collection PLANNER. Pure-stdlib decision core for reclaiming the on-disk KV slot-save files the agent-pipe writes... |
| `usr/lib/mios/agent-pipe/mios_pipe/context/models.py` | typed pydantic models (KvForkSpec, KvGcPolicy, CtxPack) over the pure KV-fork / KV-GC / token-budget cores in this package |
| `usr/lib/mios/agent-pipe/mios_pipe/context/promptfmt.py` | Pure prompt text-block formatters lifted verbatim from server.py AI-related: server.py, mios_fanout.py, mios_swarm.py, mios_daemons.py A... |
| `usr/lib/mios/agent-pipe/mios_pipe/context/promptver.py` | WS-LIFECYCLE-VER prompt-version registry (the PURE half). The ~12 agent-pipe hop prompts (router/refine/synthesis/polish/swarm/native-lo... |
| `usr/lib/mios/agent-pipe/mios_pipe/context/scratchpad.py` | Agent scratchpad blackboard extracted from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/context/template.py` | Renders an SSOT verb command template into the broker bash line. |
| `usr/lib/mios/agent-pipe/mios_pipe/context/time_window.py` | Requested publication window (news freshness intent) for the refiner: the prompt and JSON schema the classifier fills, validation of the model's bounds, and the narrow today/yesterday/tomorrow... |
| `usr/lib/mios/agent-pipe/mios_pipe/context/tokenize.py` | WS-A5 tokenizer seam for the agent-pipe. Centralizes the scattered "len // 4" token estimate behind ONE pluggable interface -- count_text... |
| `usr/lib/mios/agent-pipe/mios_pipe/db.py` | Extracted module for db.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/dbwrite.py` | Database writer layer extracted from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/devices.py` | Signs a phone or computer in to the Portal without a password: it shows a number, and the person enters that number where they are already signed in, or on the MiOS machine itself. Their list of... |
| `usr/lib/mios/agent-pipe/mios_pipe/dock_catalog.py` | Account-gated discovery of remotely hosted cluster services and [remote.apps] from the canonical SSOT catalog. |
| `usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py` | The dock's pinned apps, one ordered list per person in the login database the machines share, so every machine's dock shows the same ones. GET and PUT /portal/dock-pins for the desktop session on... |
| `usr/lib/mios/agent-pipe/mios_pipe/errors.py` | Typed exception tree + spanned operator diagnostics for SSOT config failures (task_1749). |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/__init__.py` | federation manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py` | A2A FEDERATION publish/server surface extracted VERBATIM from server.py (refactor R11 federation wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_client.py` | A2A PEER-CLIENT consumer half extracted VERBATIM from server.py (refactor R11 federation follow-up). |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_crl.py` | Principal/cert revocation-list (CRL) helpers, extracted from federation/a2a.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_msg.py` | Pure A2A v1.0 constants, Message/Task helpers and JSON-RPC error builders, extracted from federation/a2a.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_rpc.py` | A2A v1.0 JSON-RPC method dispatcher, extracted from federation/a2a.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard.py` | A2A v1.0 AgentCard schema (pydantic) and pure builder, extracted from federation/a2a.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard_sign.py` | Pure A2A AgentCard JWS/JCS signing and verification module. |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/http_caps.py` | ADVERTISED-SURFACE / capability + read-only admin route-handler LOGIC extracted VERBATIM from server.py (refactor R-CAPS wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/lake_spice.py` | H6 LAKE federated pgvector Spice.ai Rust engine SSOT contract validator and OpenAI-compatible query router (task_77). |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/mcp.py` | Compatibility import for the canonical MCP federation router and SDK transports. |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/passport.py` | Open Agent Passport and AGNTCY/OASF manifest builders, extracted from federation/a2a.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/federation/payload_negotiation.py` | Pure A2A payload negotiation -- reasoning-profile AgentCard metadata and the compact semantic-frame delegation payload, with text fallback for legacy peers. |
| `usr/lib/mios/agent-pipe/mios_pipe/host_guard.py` | DNS-rebinding guard for agent-pipe: refuse a Host or Origin outside the SSOT allowlist (task_3562). |
| `usr/lib/mios/agent-pipe/mios_pipe/identity/__init__.py` | identity manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/identity/crl.py` | WS-A10 certificate/token revocation list (CRL). Pure-stdlib revocation set: load revoked token-ids / principal-ids from a list (or a caller-t... |
| `usr/lib/mios/agent-pipe/mios_pipe/identity/errors.py` | typed identity errors; fail-closed trust decisions for revoked, expired and unknown principals. |
| `usr/lib/mios/agent-pipe/mios_pipe/identity/models.py` | pydantic models Principal / CRLEntry / ReputationScore plus the fail-closed require_trusted gate. |
| `usr/lib/mios/agent-pipe/mios_pipe/identity/principal.py` | Pure A2A signed-delegation-principal helpers (#60 WS-6). Builds + verifies. |
| `usr/lib/mios/agent-pipe/mios_pipe/identity/reputation.py` | Pure in-memory per-peer reliability tracker (#54 zero-trust federation): AI-related: server.py, mios_a2a_principal, mios_lanes AI-func... |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/__init__.py` | kernel manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/clusterhealth.py` | CLUSTER/SCHEDULER/HEALTH route-handler LOGIC extracted VERBATIM from server.py (refactor ROUTE-SURFACE wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py` | Pure config-constant + SSOT-reader layer extracted from server.py (refactor WS R1). |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/daemons.py` | BACKGROUND async daemon-loop bodies extracted VERBATIM from server.py AI-related: ./server.py, ./mios_config.py, ./mios_gossip.py, ./mios_p... |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/gossip.py` | WS-A18 federated agent discovery -- the PURE epidemic-gossip + SWIM-style anti-entropy core (the transport-free half; mios_reputation alread... |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/httpclient.py` | Shared HTTP client factory for outbound inference and isolated direct HTTPS discovery. |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/kernel.py` | WS-A11/WS-3 server.py decomposition -- Stage 1b: the pure Kernel facade. |
| `usr/lib/mios/agent-pipe/mios_pipe/kernel/outbound.py` | One-shot JSON POST that rides the shared pooled client from httpclient._get_client, degrading open to a per-call client only when the pool is unset. |
| `usr/lib/mios/agent-pipe/mios_pipe/lifecycle/__init__.py` | lifecycle manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/lifecycle/capreg.py` | WS-2 unified capability registry projection -- the PURE half: merge the [verbs.*] catalog, the [recipes.*] OS-command templates, AND the ... |
| `usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py` | WS-A1 anti-drift manifest projection -- the PURE core that projects the live verb catalog (mios.toml [verbs.*]) into a deterministic ai... |
| `usr/lib/mios/agent-pipe/mios_pipe/lifecycle/registry.py` | WS-A17 versioned agent/tool package format + local registry projection. |
| `usr/lib/mios/agent-pipe/mios_pipe/lifecycle/selfimprove.py` | Pure self-improvement ANALYZER (#64) -- improvement signals from local outcome data. |
| `usr/lib/mios/agent-pipe/mios_pipe/lifecycle/selfimprove_act.py` | Pure self-improvement ACT-half decision core (task_64 ACT + task_66 proof-of-utility). |
| `usr/lib/mios/agent-pipe/mios_pipe/lifecycle/verity.py` | Anti-fabrication POLISH/VERITY cluster extracted verbatim from server.py (refactor R6 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/memory/__init__.py` | memory manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py` | WS-A2 embedding-version hygiene -- the pure decision core for an off-hot-path re-embed (backfill) job. |
| `usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py` | Tiered pgvector KNOWLEDGE memory subsystem extracted verbatim from server.py (refactor R6 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/memory/memory.py` | WS-A15 MemoryProvider seam plus the STD26-04 MemoryBlock abstraction for typed pgvector-backed memory. |
| `usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py` | Provides a PostgreSQL and pgvector client for the agent plane (WS-9), offering a standalone, SQL-injection-safe datastore client using parameter... |
| `usr/lib/mios/agent-pipe/mios_pipe/memory/worker_tools.py` | BM25/RRF/MMR tool reranker + tool-priority ranking helpers extracted verbatim from server.py (refactor R4 worker-tools wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/mockname.py` | Mock helper module for agent-pipe testing and drift verification. |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/__init__.py` | observability manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/audit.py` | SEC-03 tamper-evident SHA-256 hash chain over the agent-plane `event` stream. |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/cost.py` | WS-RES-GOV cost/energy accounting core (the PURE half, CLASSic "Cost" axis). |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/drift_monitor.py` | Pure Jensen-Shannon divergence monitor over agent-plane verdict/intent/score histograms (CONS-02). |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/events.py` | pydantic models for the audit / trace / cost-ledger records; model_dump() == the stored JSON shape. |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/run_history.py` | Durable, ordered event history for swarm and DAG runs, stored in the PostgreSQL event ledger. |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/session_events.py` | Session-event emitter + tool-text sanitizer extracted from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/observability/trace.py` | WS-A8 per-request trace/span observability primitive for the agent-pipe. |
| `usr/lib/mios/agent-pipe/mios_pipe/portal_spec.py` | Root writer of the Portal status view's spec.json (bootc deployments, work-tree dirt; git runs as the throwaway account) and the [portal.status] validation portal_status imports. |
| `usr/lib/mios/agent-pipe/mios_pipe/portal_status.py` | Read-only MiOS status & goals view: GET /portal/status (json_schema mios_portal_status) + /portal/status.js from producer snapshots, the SSOT, /.git, the goal record and the task ledger; never runs a... |
| `usr/lib/mios/agent-pipe/mios_pipe/redact.py` | Redaction utilities for secrets and PII. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/__init__.py` | routing manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/aci.py` | Normalizes raw tool/terminal output into a context-safe format by preserving the head and tail while eliding the middle with a specific marker... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/agent_call.py` | Shared sub-agent COMPLETION-call primitive extracted verbatim from server.py (refactor R3 dispatch-substrate wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/agentreg.py` | Agent/node REGISTRY builders extracted verbatim from server.py (refactor R3/mios_agentreg wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/applet_webresearch.py` | Web-research SSE applet -- app-ifies the "Discovery / resolution" verb cluster (web_search/web_extract/crawl) as an HTML-over-S... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/audio.py` | OpenAI-compatible local audio bridge (/v1/audio/speech -> local Piper TTS, /v1/audio/transcriptions -> local Whisper STT) resolving endpoints strictly from SSOT mios.toml [ports]/[network]. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py` | The agent-pipe CHAT-COMPLETIONS router-brain, extracted VERBATIM from AI-related: ./server.py, ./mios_vision.py, ./mios_oscontrol.py, ./mios_... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/chat_history.py` | Chat CONVERSATION HISTORY -- the gateway session-replay store (Postgres gateway_sessions), the stale tool-result TTL drop and the evicted-turn summarizer, split out of chat.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/classify.py` | Layer-1 micro-LLM CLASSIFIER cluster, extracted verbatim from server.py |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/codemode.py` | Pure Code Mode logic (session ids, sandbox-only exec argv, degrade-closed gate, no-eval lint, result envelope); the host runner mios-coderun-codemode executes via podman exec only. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/conductor.py` | MiOS system and orchestration module providing constrained conductor capabilities. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/consensus.py` | Pure consensus math for multi-judge Definition-of-Done verdicts. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/council_diversity.py` | Council input-diversity gate + confidence-aware aggregation bypass (task_47 RouteMoA GAP-1 / task_48 MOSAIC GAP-2). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/cua.py` | WS-8 computer-use perceive->act->verify loop core (the PURE half). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/dag_exec.py` | DAG EXECUTION entrypoints extracted VERBATIM from server.py (refactor R8 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/dag_plan.py` | Research-claim parsing split out of dag_exec.py; no module state, re-imported there as parse_research_claims. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/dag_validate.py` | Pure pre-execution validator and Kahn topological classifier for runtime agent DAGs. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/dci.py` | Deliberative Collective Intelligence (DCI) subsystem extracted verbatim from server.py (refactor R6 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py` | Verb -> bash COMMAND BUILDER, extracted VERBATIM from mios_dispatch.py (task_251). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/dispatcher.py` | WS-A11/WS-3 server.py decomposition -- Stage 1c: the pure Dispatcher. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/embedgate.py` | Embedding gate -- caps in-flight /v1/embeddings on the shared light lane and lets live chat turns go first. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/endpoints.py` | Pure endpoint capability detection extracted verbatim from server.py (strangler-fig refactor R-wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/fanout.py` | Council/swarm fan-out SELECTION (refactor R3 wave; de-hardcoded per operator "the scoring IS a hardcode in and of itself"). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/fanout_guards.py` | Council temporal grounding, identity/date scrubbers, duplicate-failed-call guard, and streaming web_search rewriter. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/gateway_context.py` | Typed injected context for the gateway queue seam (replaces server.py-set module globals). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/gateway_queue.py` | In-process asyncio.Queue gateway producer-consumer seam (CONV-02). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/hopbudget.py` | WS-4 orchestrator-worker hop-budget + effort-scaling pure core. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/interop.py` | WS-11 layered-interop 3-projection core. Pure-stdlib projector that renders ONE MiOS capability (a verb, a recipe, or a promoted skill) in... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/jsonsalvage.py` | Provides a dependency-free, regex-based JSON parser to recover malformed JSON objects from small-model outputs by repairing common syntax errors like trailing commas, comments, and empty values. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/lanes.py` | Unified inference-lane resolver (WS-1) -- the ONE place the agent-pipe chooses a model lane. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/lanes_resolver.py` | INFERENCE LANE-RESOLVER cluster extracted VERBATIM from server.py AI-related: ./server.py, ./mios_config.py, ./mios_lanes.py, ./tes... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/mesh_answer.py` | One question, all machines: the fastest lane writes the answer at once, every other lane thinks about the same question and adds what is missing. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop.py` | NATIVE single-agent tool-loop responders extracted VERBATIM from server.py AI-related: ./server.py, ./mios_config.py, ./mios_turn.py, ... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/native_loop_step.py` | Pure answer-guard helpers split out of native_loop.py (punt test, anti-fabrication grounding); no module state, re-imported there under the same names. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/oscontrol.py` | OS-CONTROL fast-path responder + window enum/verify helpers extracted VERBATIM from server.py (refactor R9 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/oscontrol_evidence.py` | OS-control evidence helpers: launch-receipt and execution-target reading, the window snapshot/diff and target matching, process-presence probes, and the registered desktop executor endpoints. Pure... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/owui.py` | Adapter for Open WebUI requests that identifies and strips OWUI-specific RAG/task templates to isolate the raw user query from downstream processing in the agent-pipe. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/participant_display.py` | Headings for models that think at the same time: one speaks live, the others follow in whole blocks. sse.disconnect_aware_response puts it around every chat stream. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/planner.py` | Planner / DAG-decomposition layer extracted verbatim from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py` | WEB PORTAL helper logic + PWA asset builders + the swarm-roster probe, extracted VERBATIM from server.py (refactor R10 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py` | GET /portal/desktop?c=<Guacamole client id>: the Portal's full-screen phone desktop. A signed-in page draws this machine's Guacamole stream (through the Portal proxy, same origin) edge to edge,... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py` | Portal STATIC ASSETS -- dashboard style, SVG/PNG icons in the [colors] palette (any, maskable, monochrome), the PWA web manifest from the SSOT ([portal.app] description/shortcuts, [colors].bg), the... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_config.py` | Portal config handlers -- GET/POST /portal/config and /portal/config/status, split out of portal.py (task 1771); writes are schema-validated and a bad edit returns 422 with {field, line, message}... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_edge.py` | Portal terminal edge CSS from mios.toml [theme.edge] plus the patched ttyd -I page baked from [ttyd].version; pure, imports only mios_toml |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_glass.py` | The Portal's one glass and style for every page agent-pipe draws: style_tokens(merged) resolves [theme.portal_style] (every key of the vendor table -- the installed mios.toml's, each key it lacks... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_guacamole.py` | Guacamole browser-desktop gating for the Portal home's desktop rows: which held roles a Windows peer may serve in the browser, the connection id/datasource bound in a client link, the secret-free... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py` | The MiOS Portal home's server side (the page itself is Bun/TS: usr/lib/mios/ts/portal -> usr/share/mios/portal/home.js). Serves the Cockpit-style shell at / when [portal.home].enabled, GET... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_person.py` | The per-person MiOS Portal ([desktop.portal.person]). A signed-in person who is not an administrator gets the whole Portal (apps, terminals, agents, settings) from a Portal process that runs as their... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_proxy.py` | Portal URL resolution, embed metadata, same-origin xterm terminal and local AI chat pages (both on the shared Portal glass, portal_glass.glass_head), and SSRF-safe HTTP/WebSocket proxy helpers for... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py` | What the Portal's Settings page reads: the settings in use without their secrets, with a mark by which a save notices that somebody else saved in between (ETag and If-Match of /portal/config); GET... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_term.py` | Resumable Portal web terminals ([portal.terminal]): a dropped browser connection (sleep, a network change, a backgrounded tab, an idle timer on the path) parks the signed-in ttyd session instead of... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/provider_translate.py` | Pure cross-provider wire-format adapter extracted from server.py (refactor WS R2 leaf wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/pty.py` | Pure PTY-session protocol for the persistent shell substrate (SHELL-01). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/quality_gate.py` | Pure deterministic quality gate producer for smartroute escalation decisions. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/refine.py` | REFINE intent-classifier extracted verbatim from server.py (refactor R5/mios_refine wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/reflect.py` | Reflection / self-assessment cluster extracted verbatim from server.py (strangler-fig wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/remote_adapter.py` | Remote multi-provider adapter module. Normalizes OpenAI Chat Completions requests for remote [nodes.*] bindings declaring api='anth... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/replay.py` | OAI-04/task_205 run-template REPLAY matcher -- the reuse half of the WS-6 capture path. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/router.py` | WS-A11/WS-3 server.py decomposition -- Stage 1: the pure Router. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/routing.py` | ROUTING layer extracted verbatim from server.py (refactor R2/mios_routing wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/ruleof2.py` | CaMeL-class architectural prompt-injection defense -- Meta's "Agents Rule of Two" composed as a DETERMINISTIC (not probabilistic) dispatch gate. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/run_template.py` | WS-6 run-template CAPTURE + the task_205 replay source, extracted out of dag_exec so the two halves of one feature live together. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/secondary_loop.py` | Sub-agent TOOL LOOP for the OpenAI /v1 surface (MiOS is /v1-only), extracted verbatim from server.py (refactor R4 + a later move-home wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/skills.py` | Type-checked skill catalog projection and execution inside the routing package. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/smartroute.py` | WS-A16 cost/quality SmartRouting core, designed per researched best practice (LiteLLM router + adaptive/cascading routing): LOCAL-FIRST... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/sse.py` | OpenAI streaming SSE chunk + status-emit primitives extracted from server.py (refactor WS R2 leaf wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/swarm.py` | SWARM brain extracted VERBATIM from server.py (refactor R8 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/toolcatalogue.py` | The ONE MiOS tool catalogue every AI entry point exposes (SSOT [ai.tool_catalogue]): catalogue verbs and OpenAI tool specs, action-intent matching for routing, the shared capability grounding,... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/toolconflict.py` | WS-A7 per-verb conflict/parallel-limit serialization for the agent-pipe Tool Manager. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec.py` | Tool-call EXECUTION primitive extracted verbatim from server.py (refactor R4 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec_results.py` | Tool-result helpers of the tool-call execution primitive: the OpenAI-shaped error a failed verb returns to the model, the fetched-page text extraction, and the search-engine-result and... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/toolsearch.py` | Embedding TOOL/APP semantic-search core extracted verbatim from server.py (refactor R10 toolsearch wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/toolsurface.py` | Worker-tool surface assembly + child-tool selection extracted from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/topology_selector.py` | MAO-08 SSOT fan-out topology and debate protocol selector (task_162); resolves star/ring/mesh/tree topology and debate/critique rounds strictly from layered MiOS SSOT with fail-closed validation and... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/turn.py` | PER-TURN message-prep + agent-selection helpers extracted VERBATIM from AI-related: ./server.py, ./mios_config.py, ./test_mios_turn.py AI-fun... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/verbcatalog.py` | VERB/RECIPE CATALOG loader + 3-projection SSOT source, extracted verbatim from server.py (refactor R2 leaf wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py` | VISION + CLIENT-TOOLS responders extracted VERBATIM from server.py (refactor R9 wave). |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py` | Client-tools CONTEXT BUDGET -- tiered pruning that fits a caller's messages + tools[] into the tool backend's window (stale results, prior-turn tool collapse, compaction, schema budget, live n_ctx... |
| `usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py` | WEB-RESEARCH enrichment subsystem extracted verbatim from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/__init__.py` | scheduler manager package |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/admission.py` | Global priority-gate seam extracted from server.py; lane/endpoint semaphores and _admit live in mios_pipe/vram_scheduler.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/batch.py` | WS-A6 batch-coalescing core, designed per 2026 best practice (researched): vLLM/SGLang/llama.cpp already do SERVER-SIDE continuous batchin... |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/bench.py` | Pure, DB-free scoring core for the MiOS agentic-capability benchmark harness. |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/blades.py` | Pure-stdlib BLADE/topology model for the agent-pipe (V4 + V5 multi-blade AI-related: ./mios_config.py, ./mios_agentreg.py, ./server.py, .... |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/cold_evict.py` | Cold-export and zstd compression module for knowledge table eviction (CONV-09). |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/evict.py` | WS-A3 pure, DB-free logic for the knowledge-table eviction sweep -- now PARAMETERIZED POSTGRES (the cutover). |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/models.py` | typed pydantic models + pure VRAM-fit / preemption / pinned-evict math for the scheduler cluster (task 1786). |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/preempt.py` | WS-A12 round-robin preemption state machine + generation-snapshot contract, PLUS the task_19/task_19 TURN-boundary preemption seam AND th... |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/sched.py` | The MiOS agent-pipe scheduler module. Provides (1) PriorityGate, the WS-1 AI-related: server.py, mios_config.py, test_mios_sched.py AI-fun... |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/slo.py` | WS-SCHED-SLO deadline/SLO scheduling core (the PURE half). The MiOS admission gate is capacity-only (VRAM/host-load) and degrades OPEN -- it... |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/stress.py` | Stress test harness for the agent-pipe that validates the /v1/chat/completions path under load-aware concurrency, e... |
| `usr/lib/mios/agent-pipe/mios_pipe/scheduler/vram.py` | VRAM and model-residency manager extracted from server.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/schemas/__init__.py` | Pydantic v2 wire-schema models for the agent-pipe HTTP boundary (OpenAI-shaped, degrade-open). |
| `usr/lib/mios/agent-pipe/mios_pipe/schemas/wire.py` | OpenAI-compatible wire models: chat-completions, embeddings, /v1/dispatch envelope, /v1/agents directory, LoRA load. |
| `usr/lib/mios/agent-pipe/mios_pipe/shared_login.py` | Asks the login database that all MiOS machines share. An answer counts only when the server could still save after reading it. |
| `usr/lib/mios/agent-pipe/mios_pipe/streaming.py` | Extracted module for streaming.py. |
| `usr/lib/mios/agent-pipe/mios_pipe/transport/__init__.py` | transport plane package (MCP gateway, strict schema and SDK client transports) |
| `usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_gateway.py` | Declarative MCP server lifecycle manager and dynamic tool schema converter in agent-pipe. |
| `usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_manifest.py` | Typed pydantic wire models for a remote MCP tools/list manifest; malformed entries are rejected, not parsed. |
| `usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_schema.py` | Strict OpenAI tool schemas and caller-owned function/custom namespace projection. |
| `usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_transport.py` | Upstream FOSS MCP SDK v2 client transports for stdio, Streamable HTTP and legacy SSE. |
| `usr/lib/mios/agent-pipe/mios_pipe/vram_scheduler.py` | Extracted module for vram_scheduler.py. |
| `usr/lib/mios/agent-pipe/mios_planner.py` | Re-export shim for mios_pipe.routing.planner |
| `usr/lib/mios/agent-pipe/mios_policy.py` | Re-export shim for mios_pipe.access.policy |
| `usr/lib/mios/agent-pipe/mios_portal.py` | Re-export shim for mios_pipe.routing.portal |
| `usr/lib/mios/agent-pipe/mios_preempt.py` | Re-export shim for mios_pipe.scheduler.preempt |
| `usr/lib/mios/agent-pipe/mios_priority_sched.py` | MiOS system and orchestration module providing mios priority sched capabilities. |
| `usr/lib/mios/agent-pipe/mios_promptfmt.py` | Re-export shim for mios_pipe.context.promptfmt |
| `usr/lib/mios/agent-pipe/mios_promptver.py` | Re-export shim for mios_pipe.context.promptver |
| `usr/lib/mios/agent-pipe/mios_provider_translate.py` | Re-export shim for mios_pipe.routing.provider_translate |
| `usr/lib/mios/agent-pipe/mios_psi.py` | Continuous Linux PSI (Pressure Stall Information) sampler and throttling monitor (task_429). |
| `usr/lib/mios/agent-pipe/mios_quarantine.py` | Re-export shim for mios_pipe.access.quarantine |
| `usr/lib/mios/agent-pipe/mios_quota.py` | Re-export shim for mios_pipe.access.quota |
| `usr/lib/mios/agent-pipe/mios_refine.py` | Re-export shim for mios_pipe.routing.refine |
| `usr/lib/mios/agent-pipe/mios_reflect.py` | Re-export shim for mios_pipe.routing.reflect |
| `usr/lib/mios/agent-pipe/mios_registry.py` | Re-export shim for mios_pipe.lifecycle.registry |
| `usr/lib/mios/agent-pipe/mios_reputation.py` | MiOS system and orchestration module providing mios reputation capabilities. |
| `usr/lib/mios/agent-pipe/mios_rerank.py` | Vector similarity re-ranking using local cross-encoder model in RAG pipeline. |
| `usr/lib/mios/agent-pipe/mios_route_reload.py` | Hot-reload of model routing tables without dropping active streams. |
| `usr/lib/mios/agent-pipe/mios_router.py` | Re-export shim for mios_pipe.routing.router |
| `usr/lib/mios/agent-pipe/mios_routing.py` | Re-export shim for mios_pipe.routing.routing |
| `usr/lib/mios/agent-pipe/mios_ruleof2.py` | Re-export shim for mios_pipe.routing.ruleof2 |
| `usr/lib/mios/agent-pipe/mios_sample_tune.py` | Dynamic sampling hyperparameter scheduler based on task entropy estimation. |
| `usr/lib/mios/agent-pipe/mios_sandbox.py` | Re-export shim for mios_pipe.access.sandbox |
| `usr/lib/mios/agent-pipe/mios_sched.py` | Re-export shim for mios_pipe.scheduler.sched |
| `usr/lib/mios/agent-pipe/mios_scratchpad.py` | Re-export shim for mios_pipe.context.scratchpad |
| `usr/lib/mios/agent-pipe/mios_secondary_loop.py` | Re-export shim for mios_pipe.routing.secondary_loop |
| `usr/lib/mios/agent-pipe/mios_secset.py` | Re-export shim for mios_pipe.access.secset |
| `usr/lib/mios/agent-pipe/mios_selfimprove.py` | Re-export shim for mios_pipe.lifecycle.selfimprove |
| `usr/lib/mios/agent-pipe/mios_selfimprove_act.py` | Re-export shim for mios_pipe.lifecycle.selfimprove_act |
| `usr/lib/mios/agent-pipe/mios_shm_kv.py` | POSIX shared memory zero-copy KV-cache transfer between co-located worker processes. |
| `usr/lib/mios/agent-pipe/mios_skills.py` | Compatibility re-exports for the skill routing implementation. |
| `usr/lib/mios/agent-pipe/mios_slo.py` | Re-export shim for mios_pipe.scheduler.slo |
| `usr/lib/mios/agent-pipe/mios_smartroute.py` | Re-export shim for mios_pipe.routing.smartroute |
| `usr/lib/mios/agent-pipe/mios_sse.py` | Re-export shim for mios_pipe.routing.sse |
| `usr/lib/mios/agent-pipe/mios_stress.py` | Re-export shim for mios_pipe.scheduler.stress |
| `usr/lib/mios/agent-pipe/mios_subagent_sandbox.py` | Ephemeral Bubblewrap subagent isolation engine with scoped bind-mounts and systemd cgroups. |
| `usr/lib/mios/agent-pipe/mios_surface.py` | Pure stdlib (ast) extractor of the server.py PUBLIC SURFACE for the refactor parity gate (refactor WS R0). |
| `usr/lib/mios/agent-pipe/mios_swarm.py` | Re-export shim for mios_pipe.routing.swarm |
| `usr/lib/mios/agent-pipe/mios_task_failover.py` | Automated node failure detection and zero-loss dynamic task re-distribution engine (task_482, task_2715). |
| `usr/lib/mios/agent-pipe/mios_template.py` | Re-export shim for mios_pipe.context.template |
| `usr/lib/mios/agent-pipe/mios_temporal_decay.py` | Temporal decay scoring on memory retrieval vectors to prioritize recent state changes. |
| `usr/lib/mios/agent-pipe/mios_tension.py` | Tension-tracking ledger in DCI deliberation to quantify unresolved objections. |
| `usr/lib/mios/agent-pipe/mios_tokenize.py` | Re-export shim for mios_pipe.context.tokenize |
| `usr/lib/mios/agent-pipe/mios_tool_batch.py` | Asynchronous tool execution batching for non-dependent parallel tool invocations. |
| `usr/lib/mios/agent-pipe/mios_tool_timeout.py` | Tool-call latency profiling and dead-lock watchdog timeout in agent-pipe tool loop. |
| `usr/lib/mios/agent-pipe/mios_toolconflict.py` | Re-export shim for mios_pipe.routing.toolconflict |
| `usr/lib/mios/agent-pipe/mios_toolexec.py` | Re-export shim for mios_pipe.routing.toolexec |
| `usr/lib/mios/agent-pipe/mios_toolsearch.py` | Re-export shim for mios_pipe.routing.toolsearch |
| `usr/lib/mios/agent-pipe/mios_topology_selector.py` | Re-export shim for mios_pipe.routing.topology_selector (task_162 MAO-08). |
| `usr/lib/mios/agent-pipe/mios_trace.py` | Re-export shim for mios_pipe.observability.trace |
| `usr/lib/mios/agent-pipe/mios_turn.py` | Re-export shim for mios_pipe.routing.turn |
| `usr/lib/mios/agent-pipe/mios_verbcatalog.py` | Re-export shim for mios_pipe.routing.verbcatalog |
| `usr/lib/mios/agent-pipe/mios_verity.py` | Re-export shim for mios_pipe.lifecycle.verity |
| `usr/lib/mios/agent-pipe/mios_vision.py` | Re-export shim for mios_pipe.routing.vision |
| `usr/lib/mios/agent-pipe/mios_vision_redact.py` | ATSPI accessibility tree sensitive widget coordinate detector and Wayland frame blur filter (task_483, task_2716). |
| `usr/lib/mios/agent-pipe/mios_web_research.py` | Re-export shim for mios_pipe.routing.web_research |
| `usr/lib/mios/agent-pipe/mios_webhook.py` | HMAC-SHA256 authenticated webhook receiver and idempotent agent_inbox queue (task_461). |
| `usr/lib/mios/agent-pipe/mios_worker_tools.py` | Re-export shim for mios_pipe.memory.worker_tools |
| `usr/lib/mios/agent-pipe/mios_worktree.py` | Ephemeral subagent git worktree lifecycle manager and branch pruner for MiOS agent-pipe. |
| `usr/lib/mios/agent-pipe/multimodal_ws.py` | Duplex multi-modal WebSocket streaming pipeline (audio, vision, TTS, tools) in agent-pipe (task_615, task_616). |
| `usr/lib/mios/agent-pipe/overlay_workspace.py` | Ephemeral OverlayFS workspace provisioner and bubblewrap sandbox in agent-pipe (task_635, task_636). |
| `usr/lib/mios/agent-pipe/pss_regulator.py` | MiOS system and orchestration module providing pss regulator capabilities. |
| `usr/lib/mios/agent-pipe/reactive_loop.py` | Asyncio/epoll reactive event loop and PostgreSQL LISTEN/NOTIFY dispatcher in agent-pipe (task_597, task_598). |
| `usr/lib/mios/agent-pipe/run_tests.py` | Name-stable Agent Pipe test runner shim: pytest + coverage XML + coverage-floor gate; legacy assert-script loop when pytest is absent. |
| `usr/lib/mios/agent-pipe/server.py` | FastAPI gateway service on the `agent_pipe` port that routes, dispatches, and proxies chat/embedding requests from external interfaces (Discord, Slack) to th... |
| `usr/lib/mios/agent-pipe/sse_streamer.py` | MiOS system and orchestration module providing sse streamer capabilities. |
| `usr/lib/mios/agent-pipe/test_lora_endpoints.py` | Standalone assert-script unit test for LoRA list/load endpoints (CONV-06): enabled only when [ai].heavy_engine = vllm. |
| `usr/lib/mios/agent-pipe/test_mios_a2a.py` | Stdlib unit tests for mios_a2a (A2A federation publish surface). |
| `usr/lib/mios/agent-pipe/test_mios_a2a_client.py` | Stdlib unit test for the extracted A2A peer-client consumer half (mios_a2a_client). |
| `usr/lib/mios/agent-pipe/test_mios_a2a_delegation.py` | Unit test for mios_a2a_delegation.py |
| `usr/lib/mios/agent-pipe/test_mios_a2a_payload.py` | Stdlib unit test for A2A identity-aware delegation -- reasoning-profile AgentCard metadata, semantic-frame payload negotiation between capable peers, and text fallback on legacy endpoints. |
| `usr/lib/mios/agent-pipe/test_mios_a2a_principal.py` | Stdlib unit tests for mios_a2a_principal (signed A2A delegation principal helpers). |
| `usr/lib/mios/agent-pipe/test_mios_aci.py` | Stdlib unit tests for mios_aci.normalize_output (ACI truncation and labeling). |
| `usr/lib/mios/agent-pipe/test_mios_agent_call.py` | Offline unit tests for mios_agent_call (request assembly and response normalization). |
| `usr/lib/mios/agent-pipe/test_mios_agent_relay_dir.py` | The agent relay keeps its state in a writable directory. |
| `usr/lib/mios/agent-pipe/test_mios_agent_selector.py` | Selector routing checks using stand-in executables; no agent is started. |
| `usr/lib/mios/agent-pipe/test_mios_agent_tui.py` | Exercise the actual unified MiOS Monitor at compact, portrait and desktop sizes, including selection, resize and refresh failures. |
| `usr/lib/mios/agent-pipe/test_mios_agentreg.py` | Stdlib unit tests for mios_agentreg (R3 agent and node registry builders). |
| `usr/lib/mios/agent-pipe/test_mios_allowlist.py` | Offline regression test for the Agent Pipe security host allowlist parser and SSOT wiring. |
| `usr/lib/mios/agent-pipe/test_mios_arbiter.py` | Stdlib unit tests for mios_arbiter (WS-9 out-of-process policy-arbiter core). |
| `usr/lib/mios/agent-pipe/test_mios_argval.py` | Sibling unit test for the mios_argval python module, ensuring compliance with drift-check 11. |
| `usr/lib/mios/agent-pipe/test_mios_ast_diff.py` | Unit and regression test suite for Tree-Sitter & Structural AST diff engine and 2-peer review gating. |
| `usr/lib/mios/agent-pipe/test_mios_audio_tts.py` | Sibling unit test for the mios_audio_tts python module: the piper HTTP client must POST piper1-gpl's /synthesize request shape and decode the WAV it returns. |
| `usr/lib/mios/agent-pipe/test_mios_audit.py` | Unit tests for mios_audit (SEC-03 SHA-256 tamper-evident event-bus hash chain). |
| `usr/lib/mios/agent-pipe/test_mios_batch.py` | Stdlib asyncio unit tests for mios_batch (WS-A6 batch coalescing). |
| `usr/lib/mios/agent-pipe/test_mios_bench.py` | Stdlib unit tests for mios_bench (pass@k, pass^k, and CLASSic benchmark scoring). |
| `usr/lib/mios/agent-pipe/test_mios_blades.py` | Stdlib unit tests for mios_blades (V4/V5 blade topology and admission capacity). |
| `usr/lib/mios/agent-pipe/test_mios_capreg.py` | Stdlib unit tests for mios_capreg (WS-2 RBAC-filtered capability manifest). |
| `usr/lib/mios/agent-pipe/test_mios_chat.py` | Routing-precedence unit tests for mios_chat.chat_completions_logic (refactor R12). |
| `usr/lib/mios/agent-pipe/test_mios_classify.py` | Stdlib unit tests for mios_classify (layer-1 micro-LLM classifiers). |
| `usr/lib/mios/agent-pipe/test_mios_clusterhealth.py` | Stdlib unit test for mios_clusterhealth -- the cluster/scheduler/health route LOGIC extracted VERBATIM from server.py (refactor ROUTE-SURFACE wave). |
| `usr/lib/mios/agent-pipe/test_mios_codemode.py` | Stdlib unit tests for mios_codemode (language normalization and timeout clamping). |
| `usr/lib/mios/agent-pipe/test_mios_coderun_lifecycle.py` | Isolated coderun lifecycle checks for per-user paths, generated Quadlets, snapshots and broker socket contexts. |
| `usr/lib/mios/agent-pipe/test_mios_cold_evict.py` | Stdlib unit tests for mios_cold_evict (CONV-09 cold-eviction lifecycle). |
| `usr/lib/mios/agent-pipe/test_mios_compact.py` | Stdlib unit tests for mios_compact (WS-A5 rolling-summary compaction planner). |
| `usr/lib/mios/agent-pipe/test_mios_conductor.py` | Offline checks for typed, shell-free conductor steps. |
| `usr/lib/mios/agent-pipe/test_mios_config.py` | Standalone assert-script unit test for mios_config (refactor WS R1 config-constants extraction). Pure stdlib, no server.py/DB... |
| `usr/lib/mios/agent-pipe/test_mios_cost.py` | Stdlib unit tests for mios_cost (WS-RES-GOV cost and energy accounting). |
| `usr/lib/mios/agent-pipe/test_mios_council_diversity.py` | Stdlib unit tests for mios_council_diversity (diversity gate and aggregation). |
| `usr/lib/mios/agent-pipe/test_mios_crl.py` | Stdlib unit tests for mios_crl (WS-A10 token and certificate revocation list). |
| `usr/lib/mios/agent-pipe/test_mios_ctxpack.py` | Stdlib unit tests for mios_ctxpack (WS-A5 priority token-budget packer). |
| `usr/lib/mios/agent-pipe/test_mios_cua.py` | Stdlib unit tests for mios_cua (WS-8 perceive-act-verify computer-use core). |
| `usr/lib/mios/agent-pipe/test_mios_daemons.py` | Stdlib unit tests for mios_daemons (single-iteration background loop behaviour). |
| `usr/lib/mios/agent-pipe/test_mios_dag_exec.py` | Offline unit tests for mios_dag_exec (refactor R8 DAG execution wave). |
| `usr/lib/mios/agent-pipe/test_mios_dci.py` | Stdlib unit tests for mios_dci (refactor R6 DCI extraction). |
| `usr/lib/mios/agent-pipe/test_mios_deliberate.py` | Standalone unit test for mios_deliberate sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_devices.py` | Signing a device in to the Portal without a password, through the real server with the sign-in's tables on SQLite: who gets in, who may allow it, how a lost device is locked, and attacks on all of it... |
| `usr/lib/mios/agent-pipe/test_mios_dispatch.py` | Offline stdlib unit tests for mios_dispatch (verb-to-bash dispatch chokepoint). |
| `usr/lib/mios/agent-pipe/test_mios_dispatcher.py` | Stdlib unit tests for mios_dispatcher (WS-A11/WS-3 Stage 1c mode dispatcher). |
| `usr/lib/mios/agent-pipe/test_mios_dock_pins.py` | One person's dock pins on two machines that share a login database: order, versions, who may ask, and what an outage does. Runs on PostgreSQL where its programs are installed, with the tables of... |
| `usr/lib/mios/agent-pipe/test_mios_drain_handler.py` | Standalone unit test for mios_drain_handler sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_embed_backfill.py` | Standalone assert-script unit test for mios_embed_backfill (WS-A2 embedding-version hygiene). |
| `usr/lib/mios/agent-pipe/test_mios_embedgate.py` | Stdlib unit test for mios_pipe.routing.embedgate -- embedding concurrency cap and chat-first yielding. |
| `usr/lib/mios/agent-pipe/test_mios_endpoints.py` | Stdlib unit tests for mios_endpoints (refactor R-wave leaf extraction). |
| `usr/lib/mios/agent-pipe/test_mios_evict.py` | Stdlib unit tests for mios_evict (WS-A3 parameterized-pg eviction cutover). |
| `usr/lib/mios/agent-pipe/test_mios_fanout.py` | Stdlib unit tests for mios_fanout (model-driven council and swarm selection). |
| `usr/lib/mios/agent-pipe/test_mios_fed_consume_loopback.py` | Loopback round-trip self-test for FED-CONSUME A2A and MCP client halves (task_22). |
| `usr/lib/mios/agent-pipe/test_mios_firewall.py` | Stdlib unit tests for mios_firewall (provenance-taint and semantic firewall). |
| `usr/lib/mios/agent-pipe/test_mios_fleet_runtime.py` | Regression checks for fleet image runtime ownership, service recipes and the bounded Firecrawl ELF repair. |
| `usr/lib/mios/agent-pipe/test_mios_gateway_queue.py` | Stdlib unit tests for mios_gateway_queue (CONV-03 gateway queueing). |
| `usr/lib/mios/agent-pipe/test_mios_gossip.py` | Stdlib unit tests for mios_gossip (WS-A18 epidemic-gossip and SWIM discovery). |
| `usr/lib/mios/agent-pipe/test_mios_grounding.py` | Stdlib unit tests for mios_grounding (refactor R2 per-turn env grounding). |
| `usr/lib/mios/agent-pipe/test_mios_guac_backpressure.py` | Offline regression for the Guacamole tunnel backpressure counters in portal_proxy.bridge_ws (start_write/finish_write, payload units, slowest and pending write time), logged only when trace_desktop... |
| `usr/lib/mios/agent-pipe/test_mios_guac_mobile_fill.py` | Regression for the reference-only B550 mobile-fill viewer patch (tools/patches/portal/b550-installed-mobile-fill-20261208.patch): runs its coverFit geometry in node against portrait and landscape... |
| `usr/lib/mios/agent-pipe/test_mios_guac_relay_loopback.py` | Loopback regression for the Portal Guacamole WebSocket relay (portal_proxy.proxy_ws/bridge_ws): a real uvicorn ASGI server and a real upstream WebSocket carry 20 synthetic 64 KiB text packets per... |
| `usr/lib/mios/agent-pipe/test_mios_hitl.py` | Stdlib unit tests for mios_hitl (WS-6 HITL decision gating and scope parsing). |
| `usr/lib/mios/agent-pipe/test_mios_hitlflow.py` | Stdlib unit tests for mios_hitlflow (R7 security wave HITL approval flow). |
| `usr/lib/mios/agent-pipe/test_mios_hopbudget.py` | Stdlib unit tests for mios_hopbudget (WS-4 hop-budget guard and effort scaling). |
| `usr/lib/mios/agent-pipe/test_mios_http_caps.py` | Stdlib unit tests for mios_http_caps (R-CAPS advertised capability route logic). |
| `usr/lib/mios/agent-pipe/test_mios_httpx.py` | Unit test for mios_httpx.py |
| `usr/lib/mios/agent-pipe/test_mios_interop.py` | Stdlib unit tests for mios_interop (WS-11 A2A skill 3-projection helpers). |
| `usr/lib/mios/agent-pipe/test_mios_jsonsalvage.py` | Stdlib unit tests for mios_jsonsalvage.loads_lenient (lenient JSON salvage). |
| `usr/lib/mios/agent-pipe/test_mios_kernel.py` | Stdlib unit tests for mios_kernel (WS-A11/WS-3 Stage 1b kernel facade). |
| `usr/lib/mios/agent-pipe/test_mios_knowledge.py` | Standalone assert-script unit test for mios_knowledge (refactor R6 KNOWLEDGE-cluster extraction). Pure stdlib, no server.p... |
| `usr/lib/mios/agent-pipe/test_mios_kv_compact.py` | Unit test for mios_kv_compact.py |
| `usr/lib/mios/agent-pipe/test_mios_kvfork.py` | Standalone unit test for mios_kvfork to verify KV-cache fork primitives, ensuring filename sanitization, length capping, and fork validation logic ... |
| `usr/lib/mios/agent-pipe/test_mios_kvgc.py` | Standalone assert-script unit test for mios_kvgc (WS-A4 KV-file GC planner). Pure stdlib, no server.py/DB/podman/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_lanes.py` | Standalone unit test for mios_lanes (WS-1 unified lane resolver) -- verifies build_chain ordering, health-cached pick, per-lane cooldown failover, t... |
| `usr/lib/mios/agent-pipe/test_mios_lanes_resolver.py` | Stdlib unit tests for mios_lanes_resolver (strangler-fig lane-resolver |
| `usr/lib/mios/agent-pipe/test_mios_luks_enrollment.py` | Isolated enrollment tests; subprocess calls are mocked and no block device is written. |
| `usr/lib/mios/agent-pipe/test_mios_manifest.py` | Standalone assert-script unit test for mios_manifest (WS-A1 verb-catalog -> ai/v1 manifest projection; drift-check 8 depend... |
| `usr/lib/mios/agent-pipe/test_mios_manifest_rag.py` | Unit test for mios_manifest_rag.py |
| `usr/lib/mios/agent-pipe/test_mios_mcp.py` | Stdlib unit test for mios_mcp -- the external-MCP CONSUME client extracted from server.py (refactor R-MCP). |
| `usr/lib/mios/agent-pipe/test_mios_mcp_aio.py` | Two-sided native AIO MCP tests: real upstream process, private tmux sockets, protocol negotiation, exit receipts and negative controls. |
| `usr/lib/mios/agent-pipe/test_mios_mcp_schema.py` | Stdlib unit test for the strict OpenAI function-schema conversion of MCP tools (mios_mcp_schema). |
| `usr/lib/mios/agent-pipe/test_mios_mcp_transport.py` | Checks the SDK-backed MCP transport adapters and secret-safe header rendering. |
| `usr/lib/mios/agent-pipe/test_mios_memguard.py` | Standalone assert-script unit test for mios_memguard (WS-MEM-VALIDATE / OWASP ASI08 write-time memory-poisoning guard, de-h... |
| `usr/lib/mios/agent-pipe/test_mios_memory.py` | Standalone assert-script unit test for mios_memory (WS-A15 MemoryProvider seam). |
| `usr/lib/mios/agent-pipe/test_mios_mesh_answer.py` | Tests of mesh_answer: the fastest lane answers at once, the next one goes on when it fails, the others add what is missing. |
| `usr/lib/mios/agent-pipe/test_mios_mockname.py` | Unit test for mockname module ensuring compliance with drift-check 11. |
| `usr/lib/mios/agent-pipe/test_mios_native_loop.py` | stdlib assert-script for mios_native_loop -- exercises the NATIVE |
| `usr/lib/mios/agent-pipe/test_mios_native_sharing.py` | Native signed lease transport and failclosed route controls; signature cryptography/lifecycle is tested by the Rust native suite. |
| `usr/lib/mios/agent-pipe/test_mios_ocr_mask.py` | CI agent-pipe unit test runner for mios_ocr_mask (task_484, task_2717). |
| `usr/lib/mios/agent-pipe/test_mios_oscontrol.py` | Offline stdlib test for mios_oscontrol (refactor R9): stubs every sibling (fastapi.responses + mios_sse/mios_jsonsalvage/m... |
| `usr/lib/mios/agent-pipe/test_mios_owui.py` | Standalone assert-script unit test for mios_owui (OWUI RAG/task-template scaffold stripper). Pure stdlib, no server.py/DB/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_pdp.py` | Standalone assert-script unit test for mios_pdp (WS-A9 PDP capability gate). |
| `usr/lib/mios/agent-pipe/test_mios_people_rules.py` | Offline assert-script for the owner's answer of 5 December 02:00: per-person rules come from the MiOS accounts. The owner may do everything, a new person chat and search, a person with [users.<name>]... |
| `usr/lib/mios/agent-pipe/test_mios_persona.py` | Standalone unit test for mios_persona sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_pg.py` | Standalone unit test for mios_pg to verify pure-python PostgreSQL helper logic, including DSN construction, vector literal formatting, and SQL insert g... |
| `usr/lib/mios/agent-pipe/test_mios_pg_events.py` | Unit test for mios_pg_events.py |
| `usr/lib/mios/agent-pipe/test_mios_planner.py` | Stdlib assert-script for mios_planner. No network: the planner LLM call in decompose_intent is exercised only on the early short-prompt-skip / dis... |
| `usr/lib/mios/agent-pipe/test_mios_policy.py` | Stdlib assert-script for mios_policy (R7 security wave). Proves the |
| `usr/lib/mios/agent-pipe/test_mios_portal.py` | Standalone unit test for mios_portal, mios_pipe.portal_status and mios_pipe.portal_spec -- portal logic with stubs and no network/DB, plus the /portal/status aggregate against planted snapshots. |
| `usr/lib/mios/agent-pipe/test_mios_portal_app.py` | Sibling unit test for portal_app (GET /portal/desktop, the phone's full-screen Guacamole desktop) and portal_guacamole.portal_desktop_href: the stream address and its refusals, [portal.app]... |
| `usr/lib/mios/agent-pipe/test_mios_portal_edge.py` | Sibling unit test for portal_edge: term_css, the golden gate both ways, portal.py's --card-pad-* wiring, the patched ttyd page and its golden, and the bash web terminal's remote-logon shell. |
| `usr/lib/mios/agent-pipe/test_mios_portal_home.py` | Sibling unit test for the portal_home python module: GET /portal/home/stats (counts only; CORS with credentials for an https page of this tailnet's MagicDNS suffix or the public host and never... |
| `usr/lib/mios/agent-pipe/test_mios_portal_ios_viewer.py` | Regression for the B550 installed-iPhone viewer patch |
| `usr/lib/mios/agent-pipe/test_mios_portal_person.py` | Tests of the per-person MiOS Portal (mios_pipe/routing/portal_person.py, [desktop.portal.person]): which signed-in person gets a Portal of their own, that it runs as their own account and admits only... |
| `usr/lib/mios/agent-pipe/test_mios_portal_pwa.py` | Sibling unit test for the Portal as an installed web app (portal_assets): the manifest from the SSOT (name, short_name, id, start_url, scope, display + display_override, [colors].bg theme/background,... |
| `usr/lib/mios/agent-pipe/test_mios_preempt.py` | Standalone assert-script unit test for mios_preempt (WS-A12 RR-preemption state machine + snapshot contract, PLUS the task_19/... |
| `usr/lib/mios/agent-pipe/test_mios_priority_sched.py` | Unit test for mios_priority_sched.py |
| `usr/lib/mios/agent-pipe/test_mios_promptfmt.py` | Stdlib unit tests for mios_promptfmt (pure prompt text-block |
| `usr/lib/mios/agent-pipe/test_mios_promptver.py` | Standalone assert-script unit test for mios_promptver (WS-LIFECYCLE-VER prompt-version registry). Pure stdlib, no server.py/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_provider_translate.py` | Standalone assert-script unit test for mios_provider_translate (refactor WS R2 leaf extraction). Pure stdlib, no ... |
| `usr/lib/mios/agent-pipe/test_mios_psi.py` | Comprehensive unit test suite for mios_psi (task_429 PSI monitor). |
| `usr/lib/mios/agent-pipe/test_mios_quarantine.py` | Offline stdlib-assert test for the F2 CaMeL dual-context QUARANTINE gate (the deeper half of task_33, mios_quarantine). |
| `usr/lib/mios/agent-pipe/test_mios_quota.py` | Standalone assert-script unit test for mios_quota (WS-6 per-user quota + rate limit). Pure stdlib, no server.py/DB/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_refine.py` | Offline refine regressions using canned completions and real HTTPX streaming transports; no server process, database, network or pytest. |
| `usr/lib/mios/agent-pipe/test_mios_reflect.py` | Standalone assert-script unit test for mios_reflect (strangler-fig extraction). Pure stdlib, no server.py/DB/network/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_registry.py` | Standalone assert-script unit test for mios_registry (WS-A17 versioned package + registry projection). Pure stdlib, no serv... |
| `usr/lib/mios/agent-pipe/test_mios_reputation.py` | Standalone unit test for mios_reputation (#54 peer reputation): neutral-with-no-history, success-rate scoring, recent-failure penalty, and STAB... |
| `usr/lib/mios/agent-pipe/test_mios_rerank.py` | Standalone unit test for mios_rerank sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_route_reload.py` | Standalone unit test for mios_route_reload sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_router.py` | Standalone assert-script unit test for mios_router (WS-A11/WS-3 decomposition Stage 1: the pure Router). Pure stdlib, no serv... |
| `usr/lib/mios/agent-pipe/test_mios_router_parity.py` | Standalone assert-script unit test for mios_router Stage-2 parity. Pure stdlib, no server.py/DB/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_routing.py` | Standalone assert-script unit test for mios_routing (refactor R2 ROUTING-layer extraction). Pure stdlib, no server.py/DB/network/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_ruleof2.py` | Offline stdlib-assert test for the F2/task_33 Rule-of-Two architectural prompt-injection gate. |
| `usr/lib/mios/agent-pipe/test_mios_sample_tune.py` | Standalone unit test for mios_sample_tune sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_sandbox.py` | Standalone assert-script unit test for mios_sandbox (WS-A13 risk-tier dispatch sandbox). Pure stdlib, no server.py/bwrap/podman/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_sched.py` | Standalone unit test for mios_sched -- PriorityGate concurrency logic (permit capping, priority reordering, anti-starvation) plus the lane/schedulin... |
| `usr/lib/mios/agent-pipe/test_mios_scratchpad.py` | Unit tests for mios_pipe.context.scratchpad. |
| `usr/lib/mios/agent-pipe/test_mios_secondary_loop.py` | Stdlib assert-script for mios_secondary_loop (the /v1 sub-agent tool-loop + its |
| `usr/lib/mios/agent-pipe/test_mios_secset.py` | Standalone assert-script unit test for mios_secset (WS-A14 SSOT-derived security sets). Pure stdlib, no server.py/DB/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_selfimprove.py` | Standalone unit test for mios_selfimprove (#64 self-improve analysis): per-tool failure-rate + slow-tool + unreliable-peer findings, min-sampl... |
| `usr/lib/mios/agent-pipe/test_mios_selfimprove_act.py` | Standalone unit test for mios_selfimprove_act (task_64 ACT + task_66 proof-of-utility decision core): structural anti-reward-hacking isolation... |
| `usr/lib/mios/agent-pipe/test_mios_shared_login.py` | The decisions of the shared login with stand-in connections: what counts as an answer, and which server is asked next. No database. |
| `usr/lib/mios/agent-pipe/test_mios_shm_kv.py` | Standalone unit test for mios_shm_kv sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_skills.py` | Standalone assert-script unit test for mios_skills (refactor R7 SKILLS-cluster extraction). Pure stdlib, no server.py/DB/network/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_slo.py` | Standalone assert-script unit test for mios_slo (WS-SCHED-SLO deadline/SLO scheduling core). Pure stdlib, no server.py/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_smartroute.py` | Standalone assert-script unit test for mios_smartroute (WS-A16 cost/quality SmartRouting). Pure stdlib, no server.py/network/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_socket_activation.py` | Isolated socket-activation regression checks against the source server; TCP and UNIX peer credentials. |
| `usr/lib/mios/agent-pipe/test_mios_sse.py` | SSE primitive and real-ASGI deferred-stream tests; no live model or database. |
| `usr/lib/mios/agent-pipe/test_mios_stress.py` | Standalone unit test for mios_stress logic to verify percentile calculations, request aggregation, throttling logic, and concurrency ramping algori... |
| `usr/lib/mios/agent-pipe/test_mios_subagent_sandbox.py` | Unit tests for mios_subagent_sandbox.py including path/symlink escapes, cap-drop, FD_CLOEXEC vs pass_fds credential handoff, and env/log scrubbing (task_3418). |
| `usr/lib/mios/agent-pipe/test_mios_sunshine_cdi.py` | Isolated controls for user Sunshine CDI projection across GPU vendors. |
| `usr/lib/mios/agent-pipe/test_mios_surface.py` | Canonical AST surface, atomic projector CLI and declared native generation tests, plus real FastAPI route parity without application lifespan. |
| `usr/lib/mios/agent-pipe/test_mios_swarm.py` | stdlib assert-script gate for mios_swarm (the SWARM brain). Drives the |
| `usr/lib/mios/agent-pipe/test_mios_taint_rows.py` | Offline assert-script: every writer of a tainting tool_call row (MCP tool, DAG node, DCI dissent, /v1/dispatch) puts the row in its session for both stores, so the firewall finds the taint. |
| `usr/lib/mios/agent-pipe/test_mios_template.py` | stdlib unit test for mios_template. |
| `usr/lib/mios/agent-pipe/test_mios_temporal_decay.py` | Standalone unit test for mios_temporal_decay sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_tension.py` | Standalone unit test for mios_tension sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_test_zcode_bundle.py` | Sibling unit test for the mockname python module, ensuring compliance with drift-check 11. |
| `usr/lib/mios/agent-pipe/test_mios_tokenize.py` | Standalone assert-script unit test for mios_tokenize (WS-A5 tokenizer seam). Pure stdlib, no server.py/DB/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_tool_batch.py` | Standalone unit test for mios_tool_batch sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_tool_catalogue.py` | Regression suite for the ONE MiOS tool catalogue: every agent-pipe entry (native loop, Hermes TUI / Open WebUI client-tools turns) gets the full SSOT catalogue and the shared grounding,... |
| `usr/lib/mios/agent-pipe/test_mios_tool_timeout.py` | Standalone unit test for mios_tool_timeout sibling module. |
| `usr/lib/mios/agent-pipe/test_mios_toolconflict.py` | Standalone assert-script unit test for mios_toolconflict.ConflictGate (WS-A7). |
| `usr/lib/mios/agent-pipe/test_mios_toolexec.py` | Stdlib assert-script for mios_toolexec. Stubs every injected dep (no |
| `usr/lib/mios/agent-pipe/test_mios_toolsearch.py` | Stdlib unit test for mios_toolsearch -- the embedding tool/app semantic-search core extracted from server.py (refactor R10). |
| `usr/lib/mios/agent-pipe/test_mios_trace.py` | Standalone assert-script unit test for mios_trace (WS-A8 trace/span observability). |
| `usr/lib/mios/agent-pipe/test_mios_turn.py` | Stdlib unit tests for mios_turn (per-turn message-prep + agent-selection |
| `usr/lib/mios/agent-pipe/test_mios_verbcatalog.py` | Stdlib unit test for mios_verbcatalog -- the verb/recipe catalog loader + 3-projection SSOT source. |
| `usr/lib/mios/agent-pipe/test_mios_verity.py` | Standalone assert-script unit test for mios_verity (refactor R6 extraction). Pure stdlib, no server.py/DB/network/pytest. |
| `usr/lib/mios/agent-pipe/test_mios_vision.py` | Stdlib assert-script for mios_vision (refactor R9). Covers the two |
| `usr/lib/mios/agent-pipe/test_mios_web_research.py` | Stdlib assert-script for mios_web_research. No network. Drives |
| `usr/lib/mios/agent-pipe/test_mios_worker_tools.py` | Standalone assert-script unit test for mios_worker_tools (refactor R4 worker-tools reranker extraction). Pure stdlib, n... |
| `usr/lib/mios/agent-pipe/test_mios_worktree.py` | Unit test for mios_worktree.py |
| `usr/lib/mios/agent-pipe/test_server_import.py` | Near-runtime agent-pipe import, exact re-export identity and dependency-injection gate with substitution negative controls. |
| `usr/lib/mios/agent-pipe/tests/test_mios_health.py` | Unit tests for the real mios_pipe.kernel.clusterhealth.health_logic seam (task_1164). |
| `usr/lib/mios/agent-pipe/tests/test_mios_mcp_dispatch.py` | Unit tests for the real mios_pipe.transport.mcp_gateway.mcp_dispatch_logic seam (task_1165). |
| `usr/lib/mios/agents/opencode-gateway/server.py` | Provides an OpenAI-compatible HTTP shim for the opencode CLI, exposing /v1/models and /v1/chat/completions endpoints to in... |
| `usr/lib/mios/ai/cuda_graphs.py` | Static CUDA Graph capture manager and multi-batch hardware replay buffer (task_653, task_654). |
| `usr/lib/mios/ai/fp8_kv_quant.py` | MiOS system and orchestration module providing fp8 kv quant capabilities. |
| `usr/lib/mios/ai/grammar_decode.py` | Logit-level GBNF grammar constrained decoder and JSON schema compiler in llama-swap (task_629, task_630). |
| `usr/lib/mios/ai/intel_paged_attn.py` | MiOS system and orchestration module providing intel paged attn capabilities. |
| `usr/lib/mios/ai/kquants_slicer.py` | MiOS system and orchestration module providing kquants slicer capabilities. |
| `usr/lib/mios/ai/medusa_tree.py` | Medusa / EAGLE multi-head token tree speculative engine and Tree-Attention kernels (task_639, task_640). |
| `usr/lib/mios/ai/mxfp4_kv_quant.py` | MiOS system and orchestration module providing mxfp4 kv quant capabilities. |
| `usr/lib/mios/ai/pgvector_hnsw.py` | Quantized halfvec HNSW vector indexer and workspace table partitioner in pgvector (task_669, task_670). |
| `usr/lib/mios/ai/rocm_paged_attn.py` | ROCm / HIP PagedAttention virtual block manager and async stream compaction engine (task_675, task_676). |
| `usr/lib/mios/ai/speculative_prune.py` | MiOS system and orchestration module providing speculative prune capabilities. |
| `usr/lib/mios/ai/streaming_llm.py` | MiOS system and orchestration module providing streaming llm capabilities. |
| `usr/lib/mios/ai/tensor_pipeline.py` | MiOS system and orchestration module providing tensor pipeline capabilities. |
| `usr/lib/mios/ai/train_elastic.py` | Asynchronous non-blocking PyTorch checkpoint engine and TorchElastic preemption manager (task_613, task_614). |
| `usr/lib/mios/cli/__init__.py` | Package init for the MiOS CLI engine: exports the output formatter and plugin loader. |
| `usr/lib/mios/cli/formatter.py` | Dynamic TTY / Rich / JSON / YAML output formatter and adaptive CLI engine (task_457). |
| `usr/lib/mios/cli/plugin_loader.py` | Dynamic plugin loader and subcommand discovery for MiOS CLI (task_458). |
| `usr/lib/mios/crawl4ai/mios-crawl4ai-service.py` | FastAPI service providing a persistent crawl4ai/camoufox backend that converts URLs to LLM-ready markdown by maintaining w... |
| `usr/lib/mios/desktop_inventory.py` | Generative desktop inventory from XDG entries and source/RPM/Flatpak provenance. User-installed apps stay loose; system folders are categories, never a hardcoded app list. |
| `usr/lib/mios/gateway-agent/__init__.py` | MiOS system and orchestration module providing init capabilities. |
| `usr/lib/mios/gateway-agent/mcp_client.py` | MiOS system and orchestration module providing mcp client capabilities. |
| `usr/lib/mios/gateway-agent/server.py` | MiOS system and orchestration module providing server capabilities. |
| `usr/lib/mios/gateway-agent/session.py` | MiOS system and orchestration module providing session capabilities. |
| `usr/lib/mios/gateway-agent/skill_catalog.py` | MiOS system and orchestration module providing skill catalog capabilities. |
| `usr/lib/mios/gateway-agent/tool_registry.py` | MiOS system and orchestration module providing tool registry capabilities. |
| `usr/lib/mios/ipc/varlink_activator.py` | MiOS system and orchestration module providing varlink activator capabilities. |
| `usr/lib/mios/mios_access.py` | The people in PostgreSQL and what each of them may reach. mios-account-sync reads them and keeps a signed copy for the Tailscale rules, image builds and while PostgreSQL is down. |
| `usr/lib/mios/mios_agent_helpers.py` | The one copy of the helpers the libexec agent tools used to carry each their own: pgvector row fetch, OWUI admin user id, A2A artifact text, embedding call, finetune config. |
| `usr/lib/mios/mios_agent_tui.py` | Shared fixed-table widgets for the unified MiOS Monitor; presentation never consumes or acknowledges relay messages. |
| `usr/lib/mios/mios_callers.py` | The one check of who on this machine may use the MiOS tools: the kernel says which account owns the caller's socket, [security.local_callers] names the services and PostgreSQL the people. |
| `usr/lib/mios/mios_comments.py` | The MiOS comment lexer and classifier -- extracts comment blocks from any source file and decides, deterministically, whether each block ST... |
| `usr/lib/mios/mios_credentials.py` | The ONE fail-closed credential resolution over the layered mios.toml SSOT (vendor < host < user + mios.d) -- account names, passwords, service account and persistent AutoLogon for every MiOS image... |
| `usr/lib/mios/mios_db_config.py` | Peer of mios_toml.py resolving configuration settings from PostgreSQL config tables (WS-VECTOR V1 / task_222). |
| `usr/lib/mios/mios_db_login.py` | How a program on this machine signs in to PostgreSQL (mios-pgvector). Every MiOS program that connects takes its settings from here. |
| `usr/lib/mios/mios_db_ssot_export.py` | Pure DB-to-TOML projection contract for WS-VECTOR V5 (task_225) -- config_kv rows are the SSOT, mios.toml is a stamped, deterministic, drift-checkable generated export. |
| `usr/lib/mios/mios_env.py` | Shared environment helper for stripping empty MIOS_* environment variables. |
| `usr/lib/mios/mios_fleet_peers.py` | Shared declarative MiOS peer eligibility for AI lane discovery; never grants access or proves human ownership. |
| `usr/lib/mios/mios_mcp_federation.py` | Caller-owned MCP federation. An [mcp.servers.<id>] declared ONLY in the caller's own SSOT tier (~/.config/mios/mios.toml + its mios.d/) runs as the caller and is re-exported by the per-user MiOS MCP... |
| `usr/lib/mios/mios_mcp_wire.py` | Pure MCP 2026-07-28 wire helpers for mios-mcp-server: structured tool output, Server Cards, local registry, elicitation gate. |
| `usr/lib/mios/mios_oscontrol_client.py` | Shared layered SSOT endpoint and fail-closed HTTP verdict contract for Windows OS-control clients. |
| `usr/lib/mios/mios_owui_accounts.py` | Open WebUI's accounts are the MiOS accounts: who they are (the people in PostgreSQL and the owner), their address and role in Open WebUI, the plan that makes Open WebUI follow them, and Open WebUI's... |
| `usr/lib/mios/mios_people.py` | The people of MiOS as mios.toml declares them ([users.<name>], checked against [accounts.people]) and the plan that makes the login database (the account table) follow them on this machine. No... |
| `usr/lib/mios/mios_public_web.py` | Keeps the web readers (web_extract, crawl, web_scrape) on the public web: a page, a search result or a prompt can name an address inside this machine or its networks, and it is refused, also when a... |
| `usr/lib/mios/mios_sign_in.py` | ADR-0033 D2: the second factor of every MiOS sign-in, built from [security.sign_in]. It checks the settings, renders the PAM substack mios-second-factor and switches the listed services' stacks to it... |
| `usr/lib/mios/mios_theme_bridge.py` | bridge.* tokens for mios-dotfiles-render (registry surfaces theme-bridge-json, theme-bridge-css); the geometry is the |
| `usr/lib/mios/mios_toml.py` | The single shared Python resolver for the layered mios.toml SSOT -- the Python peer of tools/lib/userenv.sh. |
| `usr/lib/mios/mios_tools/__init__.py` | Package of MiOS Python tool implementations (the hyphenated CLIs under usr/libexec/mios are thin wrappers over these modules) and typed pydantic v2 views of the layered mios.toml SSOT. |
| `usr/lib/mios/mios_tools/a2a_mdns.py` | SSOT-driven avahi/mDNS side of A2A discovery. Renders the LAN-announce avahi service file from the /usr/lib template (port + service-type substituted from mios.toml, never hardcoded) when... |
| `usr/lib/mios/mios_tools/ai_tag.py` | Codebase tagger -- writes a rich, structured AI header on every file. |
| `usr/lib/mios/mios_tools/config.py` | config.load_typed() -- the typed accessor over the layered mios.toml; raw load_merged() stays the fallback. |
| `usr/lib/mios/mios_tools/models.py` | pydantic v2 models for the mios.toml sections tools consume; a renamed or mistyped key is an error, not a silent default. |
| `usr/lib/mios/mios_translate.py` | Pure Python translation engine for loop.v1 events, Responses items, and cross-harness frame normalization. |
| `usr/lib/mios/mios_tui_design.py` | Shared Tmux-OS design tokens for every MiOS TUI (monitor, agent views, launcher, selectors, dashboards): adaptive title bars, powerline separators, rounded borders, focus cues, review dots, spacing... |
| `usr/lib/mios/service_families.py` | Minimal Fedora service families: each daemon stays its own unit or Quadlet, with auth, fault isolation, and versioned OCI/RPM sources. |
| `usr/lib/mios/test_mios_callers.py` | Tests mios_callers: an account that is not allowed gets 401 from MiOS-MCP, the desktop control server and agent-pipe whatever it sends, an allowed one works, and a session stays with its account. The... |
| `usr/lib/mios/test_mios_comments.py` | Unit tests for the comment lexer and classifier -- one fixture per classifier rule so every rule is proven to fire, plus lexer tests f... |
| `usr/lib/mios/test_mios_owner_password.py` | Tests for mios-owner-password: a locked owner login takes the login database's hash, a set password is never changed, a missing or wrong owner row waits, the hash only travels on stdin; and the build... |
| `usr/lib/mios/test_mios_owui_accounts.py` | Tests that Open WebUI's accounts follow the MiOS accounts: the owner's account from before becomes user@localhost with all its chats, every person gets an account, admin only when MiOS says so,... |
| `usr/lib/mios/test_mios_people.py` | Tests that the people of MiOS come from mios.toml (SSOT ADDS USERS): [users.<name>] is checked against [accounts.people], the login database follows it (added, updated, switched off, never deleted,... |
| `usr/lib/mios/test_mios_userdb_render.py` | Tests that mios-userdb-render makes the people of the login database resolve through nss-systemd: records written only when [accounts].apply names "userdb", never the owner, a local name, a service... |

<!-- derived from the AI-hint headers of 565 file(s) matching usr/lib/mios/*.py -->
<!-- /MIOS-GEN:index:usr/lib/mios/*.py -->

## Cross-refs

- `usr/share/doc/mios/reference/build-pipeline.md` — the numbered build phases and the Law-6 root exceptions.
- `usr/share/doc/mios/reference/ports-and-laws.md` — port allocations and the law registry.
- `usr/libexec/mios/mios-ai-tag` — the tagger that writes and maintains the headers this page is built from.
