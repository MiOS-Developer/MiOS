<!-- AI-hint: Process and architectural design proposals directory notice. -->
# Design Documentation (`docs/design/`)

This directory holds internal design proposals, build specifications and
process notes — the working documents a decision is argued in *before* it
becomes an ADR.

- **User & Operator Manual**: authored chapters and reference manuals live in `usr/share/doc/mios/`.
- **Decision records**: accepted decisions live in `usr/share/doc/mios/adr/`, where the ADR template, the ADR index and `check_template_conformance` all reach them.
- **Process & History**: the documents here are process artifacts retained for reference and lineage.

## Index

Derived from each document's AI-hint header by `mios-manual render`, and held
current by `check_manual_generated`. A document here with no AI-hint fails that
gate instead of dropping out of the list.

<!-- MIOS-GEN:index-strict:docs/design/*.md -->
| File | What it is |
|---|---|
| `docs/design/README.md` | Process and architectural design proposals directory notice. |
| `docs/design/agentic-dev-scaffolding.md` | Researched recommendation for the agent-facing files and formats MiOS needs so autonomous development stays on track: one machine-selectable task queue, honest gates, context tiering, and the... |
| `docs/design/agy-audit-followups.md` | AGY Work-Audit follow-ups (11 workstreams, 70 findings, verdicts {'needs-refinement': 11}). 1. Fix task_1121: replace globals.sh:101-113 _has_registry_creds if/else with non-clobbering `:... |
| `docs/design/audits/gate-heredocs-2391.md` | Mutation audit of the drift gate heredocs (task 2391): which checks turn red under a deliberate edit, and the follow-up for the remaining check_* subcommands. |
| `docs/design/dedup-campaign.md` | Full De-duplication Campaign Tracking & Architecture (task_1591..task_1598). The **Full De-duplication Campaign** ("one value, one name, everywhere") enforces single-sourcing across the entire MiOS... |
| `docs/design/doc-container-runtime.md` | Redirector pointer to canonical shipped document usr/share/doc/mios/concepts/container-os-runtime.md. |
| `docs/design/doc-desktop-terminal-interaction.md` | Implemented MiOS desktop, terminal and agent interaction boundaries, derived from SSOT. |
| `docs/design/doc-foss-upstream.md` | Redirector pointer to canonical shipped document usr/share/doc/mios/concepts/foss-upstream-map.md. |
| `docs/design/doc-generative-documentation.md` | Build specification for MiOS's generative documentation system -- extends mios-ai-tag as the comment-corpus SSOT, adds the mios-manual CLI and a content-hash landing ledger so a comment can only be... |
| `docs/design/doc-git-root-unification.md` | Git = $ROOT: one overlay mechanism, one installer. title: "Git = $ROOT — Unify CI/CD bake ≡ bare-metal/dev deploy + fold the installers" status: planned created: 2026-07-25 |
| `docs/design/doc-install-family.md` | MiOS Installer Script Family Disambiguation (task_1207). This document defines the roles and scope of each `install.sh` script in the MiOS repository to prevent dangerous confusion between... |
| `docs/design/doc-k3s-fleet-conversion.md` | Design (docs only, nothing implemented) for converting every non-hardware MiOS service to k3s across 2-6 Blades with failover, and publishing each as a MagicDNS-named service on the tailnet.... |
| `docs/design/doc-mios-metal-blade.md` | MiOS-Metal: Blade Substrate Implementation Design. |
| `docs/design/doc-mios-metal.md` | Pointer to the canonical shipped document usr/share/doc/mios/concepts/mios-metal-architecture.md; this file holds no architecture text and must stay short. |
| `docs/design/doc-peer-os-landscape.md` | Minimal/Immutable Container-Host + AI-OS Peer Landscape for MiOS. |
| `docs/design/doc-postgresos-accounts.md` | DB-Driven Cross-Platform Account Architecture for MiOS ("PostgresOS"). |
| `docs/design/doc-rust-static-port.md` | doc-rust-static-port.md — The engineering plan that implements ADR-0021: converting the entire script corpus (bash / PowerShell / Python) into static Rust binaries, per role and function, in verified... |
| `docs/design/doc-service-families.md` | Design for minimal Fedora service families: isolated units, auth, and versioned OCI/RPM sources. Not a single privileged mega-container. |
| `docs/design/doc-tmux-os-integration.md` | Tmux-as-OS: the dual-tier tmux topology, 'mios ai' dispatch as it actually runs, and milestone M8 -- one ratatui tmux desktop, a miosd applet, in every MiOS image, replacing today's monitors and TUIs. |
| `docs/design/doc-unified-pipeline.md` | doc-unified-pipeline.md — The Unified MiOS Pipeline (ADR-0012). git=$ROOT unification (doc-git-root-unification.md) · **North star:** one number, one pipeline, curated shared templates, terse logs,... |
| `docs/design/doc-worker-remote-control.md` | How a MiOS owner opts supported new workspace workers into the provider's Remote Control from the host mios.toml override, and what the workspace still owns. |
| `docs/design/impl-db-accounts.md` | DESIGN. |
| `docs/design/impl-mios-cat-live-boot.md` | MiOS-Cat: Flash-Tonight Deliverables. All findings confirmed on disk. Synthesis below. |
| `docs/design/mios-desktop-continuation-handoff.md` | Operator-requested engineering handoff for live desktop ownership, HUD/session resilience, remote delivery and Controls/Tmux work. Read current state before repeating a deployment. |
| `docs/design/mios-distributed-resource-fabric.md` | Canonical L0-L3 architecture design specification for MiOS as a distributed Linux resource fabric (local, localhost, remote), covering CephFS vs fenced RBD locality, gateway vs OSD locality, K3s... |
| `docs/design/mios-field-hypervisor.md` | MiOS-Field hypervisor and blade architecture (milestone M7): one L1 flow from the Field deployment environment to the installed MiOS-Metal admin plane, sibling L2 VMs, GPU arbitration, and L3... |
| `docs/design/mios-finalization-plan.md` | MiOS Finalization Master Plan. Synthesized from six domain task-lists (runtime wiring, agent-pipe/config resolver, templates/conformance, registry/CI, verbosity/docs/coordination, MiOS-Metal design,... |
| `docs/design/mios-global-bindings-final.md` | Final global controller + keyboard binding spec: 20 controller inputs x 10 contexts (tap/hold), keyboard map, ownership-contract integration and the staged implementation plan by owner (S0, I1, I2,... |
| `docs/design/mios-global-bindings-tests.md` | Two-sided tests (positive and negative control) for every step of the global bindings spec. |
| `docs/design/mios-lead-handoff.md` | Lead-agent handoff for the MiOS desktop/RDP/roadmap lanes: live state of main, every lane's branch and gate status, the integration procedure, safety rules learned from incidents, and the operator's... |
| `docs/design/miosd-renderer-parity-audit.md` | Adversarially verified audit of the fourteen unconverted miosd renderers against the bash/python fallbacks they are meant to replace -- ranked defects, the conversion order they imply, and the stages... |
| `docs/design/operating-agreement.md` | The standing operating agreement between the operator and the agents working on MiOS -- what is decided, what is delegated, how autonomy is bounded, and the ground truth an agent cannot read from the... |
| `docs/design/tmux-client-focus-successor.md` | Source and provenance notes for the guarded client-focus successor to the sealed R7 MiOS-Tmux backend: patch hashes, focus metadata, atomic zoom, and what was not yet built or verified natively. |
| `docs/design/w10-live-boot/_artifacts.md` | W10 live-chat design session artifacts that are text, not files to ship: edit snippets, superseded alternates and grounding excerpts, folded from docs/agy/w10-live-boot/. |
| `docs/design/w10-live-boot/_design.md` | W10 Design — MiOS-Cat Live-USB-to-AI-Chat (bootc-live-squashfs). Grounded against: `C:\MiOS\docs\agy\impl-mios-cat-live-boot.md` (prior WinPE-stopgap research), `C:\mios-bootstrap\cat\MiOS-Cat.bat`... |
| `docs/design/w10-live-boot/_landing.md` | W10 — MiOS-Cat Live-Chat: Flash-Tonight Landing Plan. |

<!-- derived from the AI-hint headers of 36 file(s) matching docs/design/*.md -->
<!-- /MIOS-GEN:index-strict:docs/design/*.md -->

> Renamed from `docs/agy/`. The old name was an agent's name, and Law 5
> (UNIFIED-AI-REDIRECTS) admits no vendor-specific agent or product names in
> code or docs. The `AGY-####` identifiers inside these documents are
> historical task IDs and are left alone: rewriting them would break the
> lineage the directory exists to preserve.
