<!-- AI-hint: Product overview and documentation entry point for the MiOS system FHS overlay, declarative SSOT, local AI runtime, deployment shapes, and supported entrypoints. AI-related: /usr/share/mios/mios.toml, /usr/share/doc/mios/manual/thesis.md, /usr/share/mios/ai/INDEX.md, mios-bootstrap. -->
# MiOS

[![Packaged with KitOps](https://img.shields.io/badge/Packaged%20with-KitOps-FFAF52?labelColor=363636)](https://kitops.org)

**Your machines. Your operating system. Your AI.**

MiOS (pronounced **MyOS**, short for *My Operating System*) is a rebuildable Fedora-based Linux workstation and local agentic AI platform. It brings together a graphical desktop, development tools, virtualization, computer and service management, and a self-hosted AI runtime behind one configurable system.

MiOS is an open research project and a proof of concept, not a commercial distribution or certified production platform. Its source is a self-contained blueprint for rebuilding the operating system. See the [architectural thesis](usr/share/doc/mios/manual/thesis.md) for the distinction between observed and designed deployment targets.

## Explore the system

| Component | What it provides |
| --- | --- |
| **MiOS desktop** | A graphical workstation with a shared visual theme, application launching, terminal, local system controls, and hardware-aware session selection. |
| **MiOS Portal** | A browser and web front door for AI chat, settings, local and remote service access, consoles, and desktops. |
| **MiOS AI** | Local model inference, agent orchestration, tools, and persistent memory through a unified OpenAI-compatible interface. |
| **MiOS Terminal** | Native tmux sessions and consistent desktop, editor and SSH shortcuts; coordinated workspaces for multiple agent CLIs. |
| **MiOS-DEV** | The Fedora development environment for source work, image builds and development tools, including the portable devcontainer. |
| **MiOS-Field** | Live and installation-media staging, owned by [mios-bootstrap](https://github.com/MiOS-Developer/mios-bootstrap). |
| **Compute and connectivity** | Container workloads, KVM/QEMU virtualization, GPU acceleration, storage and networking capabilities, depending on the chosen profile and machine. |
| **MiOS-Metal** | A split-plane Blade/guest design for assigning storage, networking and hardware to the operating system image. See its architecture and scope below. |

## System architecture

The system repository mirrors the destination filesystem rather than treating the OS as a collection of independent package installers:

```text
mios-bootstrap + operator configuration
                │
                ▼
MiOS system repository / FHS overlay
                │
                ▼
       MiOS-DEV builder
  Containerfile + automation stages
                │
                ▼
     Fedora bootc / OCI image
                │
    ┌───────────┼───────────┐
    ▼           ▼           ▼
 workstation   VM      installation media
 / bootc host   / WSL2  / disk artifacts
```

The OCI image is the unit of delivery, upgrade and rollback. On a bootc-managed host, static system files belong in `/usr`, persistent state in `/var`, and host-specific overrides in `/etc`. The [Containerfile](Containerfile), [automation stages](automation/) and [build recipes](Justfile) define how the source becomes a system artifact.

MiOS uses a common [SSOT](usr/share/mios/mios.toml) and source pipeline across the full, core and development profiles. The profiles differ in what they include: the core is the native system and agent foundation; development adds the development userspace; full selects the enabled system sections, including optional desktop, compute and bound-image capabilities. Resource-constrained cloud environments may select core rather than full. The profiles are not independent products and should not be assumed to provide identical enabled services.

### Deployment shapes

| Shape | Intended use |
| --- | --- |
| **Bootc installation / OCI image** | Image-managed Fedora system with atomic upgrades and rollback. |
| **MiOS-DEV, development VM, WSL2** | Build and development environments on Linux and Windows. |
| **RAW / ISO / QCOW2 / VHDX / WSL2 artifacts** | Disk, installer and VM forms derived from the system image. |
| **MiOS-Field** | Staging and validation for installation media and offline delivery. |
| **Blade / edge deployment** | A research architecture for physical nodes, mesh connectivity, and distributed compute and services. |

MiOS's [deployment guide](usr/share/doc/mios/guides/deploy.md) documents the corresponding artifact recipes and activation methods. A declared format or successfully built file is not evidence of a successful boot on every target. The [thesis](usr/share/doc/mios/manual/thesis.md) identifies WSL2 and development VM runs as observed environments; wider bare-metal and fleet automation remain research scope.

### MiOS-Metal and hardware

The [MiOS-Metal architecture](usr/share/doc/mios/concepts/mios-metal-architecture.md) separates a small, hardware-owning Blade from the full MiOS guest. The Blade manages the boot chain, TPM, networking, radios and hardware routing; the guest runs the OS and applications. Whole-device VFIO passthrough is the driver-free host GPU path. Sharing a GPU across guests requires supported hardware and a host driver, not an assumed universal capability.

The system stack includes Podman, virtualization and GPU plumbing, with configuration for federated services and container orchestration. The exact hardware acceleration, networking and security controls depend on the deployment profile. See [architecture](usr/share/doc/mios/concepts/architecture.md) and [security](usr/share/doc/mios/guides/security.md) for details.

### Desktop, Portal and remote access

The Portal provides an authenticated front door to MiOS. It brings together the local AI interface, settings, service tiles and session launch options. Desktop availability is negotiated per host and session type rather than assuming every machine runs the same graphical session. The [remote desktop guide](usr/share/doc/mios/remote-desktop.md) describes the native RDP, VNC, browser and terminal paths, including dedicated remote sessions and access to the live physical desktop.

The [Android Portal project](tools/mios-portal-app/README.md) provides a standalone WebView client and an installable web-app option, plus a separate browser-oriented Android TV package. Its remote access depends on a reachable MiOS Portal, appropriate authentication and the device's actual supported transport.

### Shared configuration

[**`usr/share/mios/mios.toml`**](usr/share/mios/mios.toml) defines the vendor configuration for packages, repositories, services, images, ports, identity, resource policy, launch options and appearance. Host and user layers override vendor defaults; the vendor file is not a separate set of runtime values. The [HTML configurator](usr/share/mios/configurator/mios.html) provides a settings surface before or on a running system.

The same resolver and native projection tools serve Linux, Windows, terminal and editor configuration. Theme, colors, fonts, application shortcuts, terminal layouts and remote-client behavior are expressed in the same system configuration. A higher nonempty setting takes precedence; conflicting inputs must not silently override a canonical value. The projected environment follows `MIOS_SECTION_KEY` naming.

For a source checkout with the native tools available:

```bash
mios-gen names --root .
mios-gen sync --root . --plan
mios-gen sync --root .
```

The [root control-plane guide](.mios/README.md) explains how workflow dotfolders differ from the deployable FHS overlay. Generated files are projections, not independent configuration sources.

## Local AI

MiOS AI exposes a common OpenAI-compatible interface through `MIOS_AI_ENDPOINT`, `MIOS_AI_MODEL` and the approved credential configuration, including `MIOS_AI_KEY` when required. Client-facing shapes include chat completions, responses, embeddings, models and tool calls. The actual available endpoints and models depend on the running configuration. The [API reference](usr/share/doc/mios/reference/api.md) documents compatibility and the [AI contract](usr/share/mios/ai/INDEX.md) maps the service boundaries.

```text
Desktop / Portal / IDE / CLI / API clients
                      │
                      ▼
                MiOS AI endpoint
                      │
             agent-pipe / gateway
                 ┌────┴────┐
                 ▼         ▼
         local inference   agent orchestration
         light / heavy     tools / peer agents
                 │         │
                 └────┬────┘
                      ▼
             persistent agent memory
               PostgreSQL + pgvector
```

- **Local inference:** `mios-llm-light` supplies the primary inference and embeddings path; the [model map](usr/share/mios/llamacpp/llama-swap.yaml) describes model selection.
- **Accelerated inference:** `mios-llm-heavy` is a gated heavy GPU path. The configured engine and available acceleration depend on hardware and operator settings.
- **Agent orchestration:** agent-pipe and the local gateway coordinate tool work, model routing, and agent workflows. MCP exposes tools and A2A provides agent interoperability.
- **Memory and continuity:** PostgreSQL with pgvector stores durable agent memory. Native relay and terminal interfaces expose sessions and delivery receipts independently from model output.
- **Provider choice:** local model execution does not require a hosted model account when weights and applicable services are provisioned. Hosted CLIs and remote services may require their own authorized accounts, credentials and network access.

## MiOS Terminal and agent workspace

### Global MiOS keybindings

The vendor [`[keybindings]` table](usr/share/mios/mios.toml) defines one action map for MiOS systems, MiOS-DEV, Windows hosts, editors and SSH. `mios-unit-gen keybindings` projects it at build time; native terminal startup resolves the layered SSOT again at runtime. Terminal colors, Oh My Posh separators and fonts come from `[colors]` and `[theme]` in that same SSOT.

| Action | Windows / Hyprland / Sway / GNOME desktop | VS Code / code-server, outside terminal | tmux / mobile SSH |
| --- | --- | --- | --- |
| Open terminal | Ctrl+Alt+Shift+T | Ctrl+B, then T | Ctrl+B, then T |
| Open MiOS AI | Ctrl+Alt+Shift+A | Ctrl+B, then A | Ctrl+B, then A |
| View active agents | Ctrl+Alt+Shift+G | Ctrl+B, then G | Ctrl+B, then G |
| Open system monitor | Ctrl+Alt+Shift+M | Ctrl+B, then M | Ctrl+B, then M |
| Summon MiOS window | Ctrl+Alt+Shift+Space on Windows | — | — |

Press and release **Ctrl+B**, then press one key:

| Key | tmux action |
| --- | --- |
| H / J / K / L | Select pane left / down / up / right |
| S / V | Split into top and bottom / left and right panes |
| N / P | Next / previous window |
| O | Cycle the AI workspace's head and workers; select next pane elsewhere |
| F | Toggle compact / automatic workspace layout |
| W | Choose windows and panes; expand a window with the arrow keys |
| Z | Zoom / restore the active pane |
| Y | Enter copy mode |
| D | Detach; running agents keep their session |
| Tab | Send Shift+Tab to the focused agent |
| B, or Ctrl+B again | Send Ctrl+B through to the application |

The editor actions apply only when its terminal is unfocused. When a terminal is focused, Ctrl+B reaches tmux: chord interception is disabled and the editor sidebar binding passes through. The desktop chords use a separate modifier set, so the compositor does not intercept terminal sequences. Generation rejects duplicate action and utility keys; Windows installation checks existing shortcut registrations before assigning its global hotkeys. Operator extensions and third-party hotkeys still require their own conflict checks.

From an SSH connection with a PTY, run `mios` or `mios terminal` to attach to the native session. In Windows CMD, `mios` enters MiOS; `mios agent NAME` opens a globally installed agent with the combined MiOS-MCP/tmux-mcp configuration. `mios agents` lists the installed catalog. Use `mios ssh user@host` to enter a remote MiOS system. Termius and Blink users need Ctrl, Esc and Tab on their keyboard bar; no function keys or Super key are required. Client fonts control glyph rendering; `[theme.tmux].remote_glyph_mode` and `[theme.prompt].remote_glyph_mode` allow an explicit ASCII projection while retaining the SSOT palette.

See the [mobile SSH and shortcut guide](usr/share/doc/mios/guides/mobile-keybindings.md) and [native terminal / MCP contract](usr/share/doc/mios/mcp-tmux.md) for session separation, message receipts and projection details.

Press **Ctrl+B, then G** to focus the **MiOS Agents** view. Inside an AI workspace it uses the existing monitor pane; it does not add a tab. Run `mios agents --watch` to render the view in the current pane. Compact displays show short labels, distinct identity references, pending counts and pane roles; `mios agents --observe` returns full sanitized identities as JSON, also available through `mios_agent_observe`. Registered relay participants and detected panes are shown separately. A running pane does not prove that its harness reads messages. The view omits credentials, message bodies and terminal contents, and reports a queued message as received only after the recipient acknowledges it.

### Live agent workspaces

```bash
mios ai                     # choose a head CLI in the native workspace
mios ai --compact           # monitor beside/above one active agent, by orientation
mios ai codex               # open a named head directly
mios agents --watch         # live participants, panes and message receipts
```

`mios ai` opens a client chooser with a wrapped introduction, installed-client status and navigation hints. Enter a client number or name; `n`/`p` page the list in a small pane, and `q` returns to the themed shell. The default launch uses a compact workspace: landscape places the head or active worker on the left and the live agent monitor on the right; portrait places the monitor above the active agent. Other workers keep running in a separate managed session, outside the human tab list. Repeated launches reuse the same head, including while it is parked. **Ctrl+B, then O** cycles the active head/worker; **Ctrl+B, then F** toggles compact/automatic layout. A sufficiently large viewport shows the head on the left and four worker reservations in a grid on the right. Resizing preserves pane identities and processes. Layout thresholds, pane proportions and menu text resolve from `[mcp.tmux.workspace]` at runtime; image builds install the same native implementation.

Windows native launches use `[terminal]` (80 columns × 20 rows in the vendor SSOT), including AI workspaces. Run `mios-launch.exe MiOS-DEV --action ai` for the centered default window. `--compact` keeps the compact workspace when the viewport grows; it does not change the launch size. Actual monitor work area and DPI determine centering and size limits; fullscreen remains available through Windows Terminal. An SSH client supplies its own viewport and window placement; MiOS adapts the layout to its rows and columns.

Inside this workspace, the head's combined `mios-control` MCP connection binds to its verified desktop pane and claims the four reserved workers. Further workers get visible sub-panes, and nested heads receive separate local slot numbers. Plain CLI commands installed by MiOS use the same native launcher. Outside a native human session, MCP uses private headless servers. Closing a head's MCP connection returns its reservations to empty panes and preserves the human session and other heads' workers. Attached clients share the tmux window's layout; the most recently resized client sets its geometry.

Give the head a task with this coordination contract:

```text
Use the combined mios-control MCP tools for this workload. Register this live
session with mios_agent_register and keep its lease private. Launch the selected
worker CLI in a visible helper pane using mios_tmux_start_and_watch or
mios_tmux_nested_workflow. For ongoing work, use an isolated Git worktree.
Have the worker register, receive its task through mios_agent_send, acknowledge
reading it, and send its findings back through the relay. Read and acknowledge
the reply. Report observed process exits and message receipts separately.
Do not claim delivery or completion from a queued message or a quiet pane.
```

**Ctrl+B, then G** opens the live receipt view; **Ctrl+B, then W** selects the head or worker window. CLI installation and MCP availability do not supply provider login, model inference, or tool permission grants. Each selected harness must support and consume MCP, and its configured model must be reachable. The local inference endpoint and runtime theme are resolved from the layered SSOT.

### Install MiOS skills

The skills below are plain `SKILL.md` folders in this repository. Install them into a compatible agent
that accepts `owner/repo`, a folder link, a `SKILL.md` link or an archive (for example, a client that supports the `npx skills add` convention). Install the
**folder**, never the whole repository — the repo is large:

- Agent skills — `https://github.com/MiOS-Developer/MiOS/tree/main/.agents/skills/<name>`
  with `<name>` one of `dev-loop`, `agents`, `artifacting`, `pipeline`, `mios-workspace`
  (or point at [`.../tree/main/.agents/skills`](https://github.com/MiOS-Developer/MiOS/tree/main/.agents/skills) and pick).
- Hermes skills — `https://github.com/MiOS-Developer/MiOS/tree/main/usr/share/mios/hermes/skills/<name>`
  with `<name>` one of `mios-environment`, `find-and-launch`, `desktop-control`,
  `mios-skill-catalog`, `opencode-delegation`, `package-management`, `parallel-fanout`,
  `self-improvement`
  (folder root: [`.../tree/main/usr/share/mios/hermes/skills`](https://github.com/MiOS-Developer/MiOS/tree/main/usr/share/mios/hermes/skills)).

## Get started: build and installation

### Windows entry

The documented bootstrap entry is:

```text
powershell -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/MiOS-Developer/mios-bootstrap/main/Get-MiOS.ps1 | iex"
```

The installer performs Windows provisioning, fetches the current repositories and full system TOML, and hands the build to MiOS-DEV. It is an interactive system installer that can repartition the selected data disk. Read the [bootstrap installation guide](https://github.com/MiOS-Developer/mios-bootstrap/blob/main/usr/share/doc/mios-bootstrap/guides/bootstrap_install.md) for the current phase model, acknowledgement gate, TOML edit and import flow, monitor, and deployment artifacts.

The bootstrap repository's `field/` component owns live and USB media staging through `MiOS-Field`. Its shared staging implementation validates real OCI manifests, blobs, and filesystem layers before marking large media ready.

### Fedora installation

For a suitable Fedora host, review the [deployment guide](usr/share/doc/mios/guides/deploy.md) and the current [mios-bootstrap installer](https://github.com/MiOS-Developer/mios-bootstrap/blob/main/install.sh). The installer is interactive; review its requirements and selected destination before proceeding.

```bash
sudo bash -c "$(curl -fsSL https://raw.githubusercontent.com/MiOS-Developer/mios-bootstrap/main/install.sh)"
```

### Linux development build

From a checkout on a suitable Linux builder:

```bash
git clone https://github.com/MiOS-Developer/MiOS.git
cd MiOS
just preflight
just build
```

[`Justfile`](Justfile) also defines `iso`, `raw`, `qcow2`, `vhdx`, and `wsl2` artifact targets. MiOS-DEV is the canonical environment for build operations in the Windows bootstrap path. `just --list` shows the local targets; [self-build](usr/share/doc/mios/guides/self-build.md) describes their dependencies and outputs.

### Dependencies for self-development

The package SSOT declares the shared compiler and linker tools in `[packages.build-toolchain]`, the image, repository and verification tools in `[packages.self-build]`, and service dependencies in their runtime groups. `requires_sections` composes these groups through the existing package resolver; the development image consumes the same dependency closure. Shared agent Python dependencies remain in the requirements file consumed by its isolated environment.

The default `[packages.self-build].retain_toolchain = true` preserves the tools in the final image. Disabling retention deliberately produces a deployment that needs a separate builder.

For an existing bootc-compatible installation, [deployment guidance](usr/share/doc/mios/guides/deploy.md) covers image selection, `bootc switch`, upgrades, and rollback. Do not treat a design target as a verified artifact: check the build log and postchecks for the selected image.

## Cloud Integration

MiOS offers several development paths from the same source and SSOT. A host that runs a Fedora MiOS devcontainer is different from a booted MiOS workstation; a source-only hosted sandbox cannot be assumed to provide the full operating system, desktop or GPU services.

### GitHub Codespaces and devcontainers

Open the repository in a Codespace or reopen it with a compatible local devcontainer tool. The repository contains the [portable configuration](.devcontainer/devcontainer.json), a [Codespaces source-overlay profile](.devcontainer/codespaces/devcontainer.json), and a separate [privileged artifact-builder profile](.devcontainer/artifact-builder/devcontainer.json) for trusted hosts that support its runtime and storage requirements.

MiOS projects the workspace from `[workspace].repos`. The public workspace catalog includes:

- [MiOS](https://github.com/MiOS-Developer/MiOS) — system source and image
- [mios-bootstrap](https://github.com/MiOS-Developer/mios-bootstrap) — installation and operator configuration
- [-dev-loop](https://github.com/MiOS-Developer/-dev-loop) — project-agnostic agentic engineering toolkit
- [mios-micro](https://github.com/MiOS-Developer/mios-micro) — compact language-model research

The [local editor workspace](mios.code-workspace) opens the same sibling repositories from a checkout. The container workspace root is `/workspaces`; the primary source is `/workspaces/MiOS`. A provider must grant the runtime, storage and network capabilities needed by the selected profile.

### Claude Code cloud environment

For a Claude Code cloud session, the [versioned setup script](.devcontainer/cloud-shell/claude-code-cloud.sh) provisions the host integration, installs the Dev Loop toolkit and uses the MiOS cloud bootstrap. The bootstrap selects full or core according to its SSOT and available storage; it pulls the selected image in the background. `mios-dev` enters the development environment with the selected checkouts mounted.

In the environment editor, select the public workspace repositories you need and set network access appropriate for the dependency downloads. The documented setup script is:

```bash
#!/bin/bash
curl -fsSL https://raw.githubusercontent.com/MiOS-Developer/MiOS/main/.devcontainer/cloud-shell/claude-code-cloud.sh -o /tmp/mios-claude-code-cloud.sh && bash /tmp/mios-claude-code-cloud.sh
exit 0
```

Environment variable:

```text
CLAUDE_CODE_PLUGIN_DIRS=/opt/dev-loop
```

The setup script returns to the provider even if provisioning does not complete within its budget. Inspect the actual result using:

```bash
mios-dev status
mios-dev cat /etc/os-release
mios-dev mios agents
```

Enter with `mios-dev` or execute commands through `mios-dev <command>`. The setup log and `mios-dev status` explain incomplete pulls or storage failures. See [cloud setup details](.devcontainer/cloud-shell/README.md#claude-code-cloud-environment) for profile selection, diagnostics, network enrollment and fallback environments.

### Codex Cloud environment

The [Codex Cloud installer](.devcontainer/cloud-shell/codex-cloud.sh) applies the checked-in devcontainer through Podman. It requires a cloud host that permits the runtime. It does not replace the provider's host kernel with the MiOS bootc system. The following blocks are the corresponding environment-editor entries.

**Environment name**

```text
MiOS
```

**Repositories**

```text
MiOS-Developer/MiOS
MiOS-Developer/mios-bootstrap
MiOS-Developer/-dev-loop
MiOS-Developer/mios-micro
```

Select only the repositories needed by the environment. Attach private registry or provider credentials separately, using their authorized secret mechanisms.

**Install script**

Use the checked-out version when present, otherwise the published main installer. Leave failures visible.

```bash
#!/usr/bin/env bash
set -euo pipefail
repo="$(git rev-parse --show-toplevel 2>/dev/null || true)"
if [[ -n "$repo" && -f "$repo/.devcontainer/cloud-shell/codex-cloud.sh" ]]; then
    export MIOS_ROOT="$repo"
    bash "$repo/.devcontainer/cloud-shell/codex-cloud.sh" install
else
    curl -fsSL https://raw.githubusercontent.com/MiOS-Developer/MiOS/main/.devcontainer/cloud-shell/codex-cloud.sh -o /tmp/mios-codex-cloud.sh
    bash /tmp/mios-codex-cloud.sh install
fi
```

The installer uses the current repository's shared bootstrap, configuration and create/start lifecycle. MiOS development tools, terminal configuration and agent CLI availability resolve from the profile and layered SSOT. Installing an agent CLI does not sign in to its provider.

**Start skill**

Use the environment's Start skill to enter the actual Fedora development environment rather than assuming the provider host already runs MiOS.

```text
Start this task in the MiOS Fedora development environment.

1. Locate the MiOS system checkout (it contains usr/share/mios/mios.toml). Set MIOS_ROOT to the absolute host checkout path if discovery needs it. Run /usr/local/libexec/mios-codex-cloud start, then /usr/local/libexec/mios-codex-cloud check. If either fails, report the actual failure; do not continue on the cloud host as though it were MiOS.
2. Execute MiOS commands through mios-dev <command>, which uses the devcontainer user. Verify mios-dev id, mios-dev cat /etc/os-release, and mios-dev mios agents. Selected public sibling repositories mount beneath /workspaces.
3. For a terminal use mios-dev mios terminal. For a configured agent use mios-dev mios agent NAME. Use its native authenticated MCP connection and the supported session tools. Keep credentials in authorized private credential stores.
4. Follow the repository instructions and layered SSOT inside the MiOS environment. Confirm actual service and tool availability before using it; do not treat a saved environment or a running pane as proof of runtime readiness.
```

**Internet access**

Enable the dependency network access required by the selected profile. The documented public build domains include GitHub source and registries, Fedora mirrors, Rust package sources, npm and Python package sources. Example additional allowed destinations:

```text
github.com
api.github.com
raw.githubusercontent.com
objects.githubusercontent.com
release-assets.githubusercontent.com
codeload.github.com
ghcr.io
pkg-containers.githubusercontent.com
quay.io
cdn.quay.io
registry.fedoraproject.org
mirrors.fedoraproject.org
download.fedoraproject.org
dl.fedoraproject.org
static.rust-lang.org
sh.rustup.rs
crates.io
index.crates.io
static.crates.io
registry.npmjs.org
pypi.org
files.pythonhosted.org
astral.sh
antigravity.google
```

Provider inference destinations, private network access and dependency redirects may require separate authorized configuration. Use the actual required destinations; do not broadly bypass network restrictions.

**Environment variables**

```text
PYTHONUNBUFFERED=1
```

Set `MIOS_ROOT` only if checkout discovery needs an explicit path. Keep actual port, service and theme settings in TOML.

**Network secrets and environment access:** leave secrets empty for public dependencies. Attach only scoped credentials required by the selected task. Do not put API keys, tokens or private key contents in the install block, ordinary chat, source tree or image. No VPN or OIDC setup is necessary for public builds; enable only an authorized route or identity for the required private service. Restrict environment sharing to the intended users.

**Validation:** run the installer and Start skill, checking actual Fedora userspace, configured CLIs, the runtime and its tool capabilities. A README configuration example does not create or publish a running environment. See the [cloud-shell guide](.devcontainer/cloud-shell/README.md#codex-cloud-environment) for the complete operational contract.

### Other cloud environments

For a compatible Google Cloud Shell or Oracle Cloud Shell checkout, install the existing portable launcher and start it in a new shell:

```bash
bash .devcontainer/cloud-shell/bootstrap.sh install
mios-cloud-shell up
```

The launcher uses the provider's supported container runtime; it does not guarantee the privileges necessary for disk artifact builds. Hosted agent sandboxes without a container runtime can use the [source-only environment](.agents/environment.json) and its [installer](.devcontainer/cloud-shell/agent-environment.sh):

```bash
bash .devcontainer/cloud-shell/agent-environment.sh install
bash .devcontainer/cloud-shell/agent-environment.sh check
```

This path prepares source tooling, not a booted MiOS image. The [cloud-shell guide](.devcontainer/cloud-shell/README.md) documents the available alternatives and their limitations.

## Documentation

| Start here | Purpose |
| --- | --- |
| [Thesis](usr/share/doc/mios/manual/thesis.md) | MiOS pillars and research scope |
| [Architecture](usr/share/doc/mios/concepts/architecture.md) | System layout, image lifecycle and component boundaries |
| [MiOS-Metal](usr/share/doc/mios/concepts/mios-metal-architecture.md) | Split-plane and hardware architecture |
| [Installation and deployment](usr/share/doc/mios/manual/ch02-installation-and-deployment.md) | Day-0 and first-boot overview |
| [Self-build](usr/share/doc/mios/guides/self-build.md) | Build prerequisites, recipes and outputs |
| [Deployment](usr/share/doc/mios/guides/deploy.md) | Image selection, bootc lifecycle and rollback |
| [Security](usr/share/doc/mios/guides/security.md) | Trust boundaries and system hardening |
| [Remote desktops](usr/share/doc/mios/remote-desktop.md) | Desktop session and connection transports |
| [Portal Android client](tools/mios-portal-app/README.md) | Native mobile browser, web app and TV package |
| [AI interface](usr/share/mios/ai/INDEX.md) · [API reference](usr/share/doc/mios/reference/api.md) | Local agent and endpoint contracts |
| [Mobile SSH and shortcuts](usr/share/doc/mios/guides/mobile-keybindings.md) · [terminal/MCP](usr/share/doc/mios/mcp-tmux.md) | Native sessions, tools and interaction |
| [Cloud setup](.devcontainer/cloud-shell/README.md) | Supported cloud development environments |
| [Contributing](CONTRIBUTING.md) · [Agreements](AGREEMENTS.md) | Contribution conventions, usage and component attribution |

The current version is recorded in [`VERSION`](VERSION). Read [`LICENSE`](LICENSE), [`AGREEMENTS.md`](AGREEMENTS.md) and the [component license catalog](usr/share/doc/mios/reference/licenses.md) for the project and bundled components. Upstream credits are recorded in the [attribution registry](usr/share/doc/mios/reference/credits.md).
