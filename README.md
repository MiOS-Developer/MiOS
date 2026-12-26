<!-- AI-hint: Product overview and documentation entry point for the MiOS system repository. AI-related: /usr/share/mios/mios.toml, /usr/share/doc/mios/manual/thesis.md, /usr/share/mios/ai/INDEX.md, mios-bootstrap. -->
# MiOS

[![Packaged with KitOps](https://img.shields.io/badge/Packaged%20with-KitOps-FFAF52?labelColor=363636)](https://kitops.org)

**Your machines. Your operating system. Your AI.**

MiOS (pronounced **MyOS**, short for *My Operating System*) is a rebuildable Fedora-based Linux operating system and local agentic AI platform. It brings the desktop, development tools, virtualization, machine management and local intelligence together in one image-managed system.

## What makes MiOS different

- **One desktop and portal.** MiOS provides a graphical desktop and a Portal for accessing local and remote machines, services, consoles and desktops.
- **Local intelligence.** MiOS AI brings inference, tool use, agent memory and coordinated workspaces together behind an OpenAI-compatible API. Its local runtime can operate without a hosted model account.
- **Rebuildable by design.** The system is defined as a bootc/OCI image, with transactional upgrades and rollback. The repository mirrors the system's root filesystem and contains the source needed to rebuild it.
- **One configuration source.** A layered [`mios.toml`](usr/share/mios/mios.toml) defines packages, services, identity, resources and appearance. The [configurator](usr/share/mios/configurator/mios.html) provides an operator-facing interface.
- **Compute and connectivity.** The platform integrates container workloads, virtualization, GPU acceleration and remote access. Available functionality depends on hardware and configuration.

MiOS is an Apache-2.0 research project. Its VM and WSL2 environments, wider bare-metal and fleet architecture, and deployment scope are described in the [core thesis](usr/share/doc/mios/manual/thesis.md).

## Explore MiOS

- [Installation and deployment](usr/share/doc/mios/manual/ch02-installation-and-deployment.md)
- [System architecture](usr/share/doc/mios/concepts/architecture.md)
- [MiOS-Metal architecture](usr/share/doc/mios/concepts/mios-metal-architecture.md)
- [MiOS AI and its API](usr/share/mios/ai/INDEX.md) · [API reference](usr/share/doc/mios/reference/api.md)
- [Agent skills](.agents/skills/) · [Hermes skills](usr/share/mios/hermes/skills/) · [Mobile SSH and shortcuts](usr/share/doc/mios/guides/mobile-keybindings.md)

## Get started

This repository provides the MiOS system image and filesystem source. [mios-bootstrap](https://github.com/MiOS-Developer/mios-bootstrap) provides the interactive installer, operator configurations and MiOS-Field installation media.

**Windows** — read the [installation guide](usr/share/doc/mios/manual/ch02-installation-and-deployment.md) first; the installer can repartition the selected data disk.

```powershell
powershell -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/MiOS-Developer/mios-bootstrap/main/Get-MiOS.ps1 | iex"
```

**Linux development** — on a suitable builder with the [documented prerequisites](usr/share/doc/mios/guides/self-build.md):

```bash
git clone https://github.com/MiOS-Developer/MiOS.git
cd MiOS
just preflight
just build
```

**Cloud development** — [devcontainer](.devcontainer/devcontainer.json) · [cloud setup guide](.devcontainer/cloud-shell/README.md) · [Codex Cloud setup](.devcontainer/cloud-shell/codex-cloud.sh) · [Claude Code Cloud setup](.devcontainer/cloud-shell/claude-code-cloud.sh)

[Contributing](CONTRIBUTING.md) · [Agreements](AGREEMENTS.md) · [Component licenses](usr/share/doc/mios/reference/licenses.md) · [Upstream credits](usr/share/doc/mios/reference/credits.md) · [Version](VERSION)
