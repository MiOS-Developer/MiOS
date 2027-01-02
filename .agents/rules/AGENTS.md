<!-- AI-hint: Workspace project rules for MiOS development pipelines, CI/CD cycles, and artifacting.
     AI-related: /usr/share/mios/ai/system.md, /etc/mios/ai/system-prompt.md, AGENTS.md, GEMINI.md, usr/share/mios/mios.toml, tools/sync-generated.sh -->
# MiOS Workspace Development & CI/CD Rules

Canonical workspace rules for any agent CLI and its subagents operating within MiOS development, CI/CD pipelines, and artifacting cycles.

## 1. Operating Substrate & Architectural Invariants

Every agent and subagent operating on this repository operates under the singular system contract:
- **`.git` IS `/` and Dual-Structure**: The repository root is the deployed system root overlay. It is structured two ways at once: it is 100% **Linux FHS Compliant** (`usr/`, `etc/`, `var/`), while simultaneously formatted as an **AI Training Image Shape / Corpus Dataset**. Every file carries machine-readable AI hints/docs, feeding the local self-replication and fine-tuning pipelines.
- **Five Invariants**:
  1. `/var` Persists by Default on bootc/ostree systems.
  2. Bootloader and kernel signing is Unified Kernel Image (`shim -> systemd-boot -> signed UKI`) with kargs baked into the UKI, distinct from MOK out-of-tree module signing.
  3. `venus` VirtIO GPU is graphics/Vulkan transport only; CUDA execution requires whole-device VFIO hardware passthrough.
  4. GPU fractioning (`mdevctl`/SR-IOV) is impossible without host-side PF driver; driver-free host uses whole-device `vfio-pci`.
  5. The Blade owns hardware; the MiOS image is an obfuscated guest. Fleet is 2-6 Blades, each its own AP forming one mesh Wi-Fi and HCI mesh VPN cluster. No hosted node is ever an access point.

## 2. Universal Endpoint Contract (Architectural Law 5)

Every agent and subagent communicates strictly over OpenAI-API-compatible interfaces:
- **Endpoint**: `$MIOS_AI_ENDPOINT`, projected from layered MiOS SSOT. Do not substitute hardcoded ports or vendor endpoints.
- **No Cloud-AI URLs**: Never hardcode vendor-cloud endpoints.
- **OpenAI Standard Verbs**: `/v1/chat/completions`, `/v1/models`, `/v1/embeddings`, function-calling, and structured outputs only.

## 3. Rust Static Binaries Safety Net & Native Secret Storage

- **Rust Static Binaries**: MiOS runs from a refined, canned codebase compiled to static Rust binaries in `tools/native/`. New generators, verification gates, verb backends, and daemons must be implemented as Rust binaries or hardened templates.
- **Native Keyrings**: Secrets, passphrases, and private tokens must never be written as plaintext literals or environment leaks. They are queried and unlocked through Linux native keyrings (`gnome-keyring`, `dbus`, `secret-tool`, or kernel keyrings).

## 4. CI/CD & Pipeline Cycle Standards

When executing in CI/CD pipeline cycles or automated dev-loops:
1. **Definition of Done First**: Establish explicit acceptance criteria and two-sided verification controls (both positive and negative controls) prior to code modifications.
2. **SSOT Primacy (`usr/share/mios/mios.toml`)**: `mios.toml` is the singular source of truth. Any tunable configuration must be lifted to TOML.
3. **Standing Gate Compliance**: All commits must pass the standing verification gates before push:
   - `src/mios-rs/target/debug/mios-gate phase-registry --root /workspaces/MiOS`
   - `src/mios-rs/target/debug/mios-gate ratchet-direction --root /workspaces/MiOS`
   - `src/mios-rs/target/debug/mios-gate credential-literals --root /workspaces/MiOS`
   - `src/mios-rs/target/debug/mios-gate version-literals-ssot --root /workspaces/MiOS`
   - `src/mios-rs/target/debug/mios-gate signature-policy --root /workspaces/MiOS`
   - `bash tools/lib/native.sh mios-gate ci-suites.py --check`
4. **Projection Synchronization**: Run `bash ./tools/sync-generated.sh` whenever FHS targets, ports, units, or tools are modified. The git index must be clean with 0 unprojected diffs.
5. **Lossless Merge & Preservation**: Never delete, clobber, or drop code without verifying migration and preservation.

## 5. Universal Harness Neutrality & Native MiOS-MCP + tmux-mcp Everywhere

- **Zero Hardcoded Master/Worker/Monitor Roles**: No agent harness is permanently hardcoded as Master, Orchestrator, Worker, or Monitor. Absolutely **ANY AGENT** can be dynamically promoted to Orchestrator or Monitor based on whichever Agent CLI is invoked.
- **Session Leases**: Each running participant registers its own session, keeps its lease private and refreshes it through receive calls. Acknowledgements certify reading only. Automatic role arbitration and conversation transfer are not implemented; follow [the coordination contract](../COORDINATION.md).
- **Native MiOS-MCP + tmux-mcp Everywhere**: Use the combined server's terminal tools and `mios_tmux_nested_workflow` for worker execution, and `mios_agent_send/receive/ack` for addressed messages. A native CLI head binds to its verified human pane; unbound automation uses private headless sessions. Observation does not consume inboxes.

- **Promoted dev-loop manager**: load `.agents/skills/dev-loop/SKILL.md` (or `/dev-loop`). A promoted manager may spawn nested CLI lanes through the dev-loop adapters (`.agents/skills/dev-loop/reference/adapters.py`, detached via `job.py spawn`), use a harness's parallel fleet or autopilot agent modes where it offers them, manage interactive sessions in tmux and delegate to team workflows. For `/goal`, follow `.agents/workflows/goal.md` (`GOALS.md` stopping conditions). A task that starts with `lanes:` makes the agent the L0 host: run `sh .agents/skills/dev-loop/reference/devloop.sh --config <lanes.json>` and report each lane's result; every lane writes its Definition of Done first, runs both controls before claiming done, stages explicit paths only and ends with a machine-readable report. A pipeline run (`.agents/skills/pipeline/SKILL.md`) also packages SBOMs, container manifests and UKI cmdline drop-ins.

## 6. Native MiOS MCP

The native user configuration owns the single `mios-control` transport. For
an AGY Head, read `/usr/share/mios/ai/head-orchestrator.md` and the
`mios-workspace-head` skill on the operator's first turn. Use the live
`mios_tmux_worker_context` to verify the generation and Head ID. When a tool
is lazy, read its advertised schema and use `call_mcp_tool` with
`ServerName="mios-control"`, exact `ToolName` and matching `Arguments`.
Check registration, inbox, agent list and workspace slots on that connection.
Report a missing live capability before dispatching any work.

## 7. Agent definitions

The specialist roles are hand-written in `.agents/agents/<role>.md`. `tools/lib/native.sh mios-gen render-mios-workspace-agent.py`
projects them (with `usr/share/mios/ai/mios-workspace-agent.md`) into `.agents/subagents.json`,
`.claude/agents/<role>.md` and each CLI's `mios-workspace` agent; edit the sources, then re-run it.
