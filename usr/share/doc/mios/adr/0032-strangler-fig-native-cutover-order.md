<!-- AI-hint: ADR-0032 declaring the strangler-fig control plane (per-phase MIOS_NATIVE toggle) and the dependency-ordered cutover sequence for porting build phases from bash to static Rust binaries.
     AI-related: automation/lib/common.sh, automation/build.sh, src/mios-rs/mios-tests/src/image_build/core_image.rs, usr/share/doc/mios/adr/0021-rust-static-binary-consolidation.md -->
---
adr: 0032
title: Strangler-Fig Native Cutover Control Plane & Order
status: accepted
date: 2026-12-25
deciders: [operator, ai-pair]
tags: [rust, strangler-fig, build-phases, cutover]
laws: [14]
ssot_keys: []
related_ws: []
supersedes: []
superseded_by: []
---
# ADR-0032: Strangler-Fig Native Cutover Control Plane & Order

## Status

accepted -- 2026-12-25 (`task_1641`).

## Context

`automation/build.sh` and the numbered `automation/NN-*.sh` phases are being
ported incrementally to static Rust binaries (`tools/native/`, `src/mios-rs/`).

## Decision

1. **Per-Phase Strangler Toggle (`automation/lib/common.sh`):**
   Every shimmed phase queries `mios_native_enabled <phase>`, which resolves:
   ```bash
   ${MIOS_NATIVE_<PHASE>:-${MIOS_NATIVE:-0}}
   ```
   - `MIOS_NATIVE=0` (default): runs the legacy bash body.
   - `MIOS_NATIVE=1`: runs every ported phase natively via `mios_native_exec`.
   - `MIOS_NATIVE_<PHASE>=0|1`: overrides the global toggle for a single phase.
   - Fail-closed: if native mode is enabled for a phase whose binary is missing
     or non-executable, `mios_native_exec` exits `127` with a diagnostic rather
     than silently falling back.

2. **Cutover Dependency Order:**
   Ports must land strictly in dependency order:
   `error model -> config resolver -> shared libs -> host-tool sandbox -> renderers -> postcheck -> orchestrator`.

## Rationale

Without a per-phase toggle a regression during cutover forces a full commit
revert. Without an order, a port can land before the shared parts it needs.

## Consequences

Each phase keeps its bash body until its port has replaced it, so both are
maintained for that time. A missing binary stops the build instead of hiding
behind the bash body.

## Cutover Tracking Table

| Stage | Scope | Native Crate / Binary | Toggle Example | Status |
|---|---|---|---|---|
| 1. Error model | Typed exit codes & diagnostics | `mios-resolver` / `mios-service-core` | `MIOS_NATIVE_ERROR_MODEL` | Active |
| 2. Config resolver | Layered `mios.toml` + `mios.d` | `mios-resolver` | `MIOS_NATIVE_RESOLVER` | Active |
| 3. Shared libs | SSOT walk & projection helpers | `mios-ssot-walk`, `mios-gen` | `MIOS_NATIVE_SHARED_LIBS` | Active |
| 4. Host-tool sandbox | Safe argv execution & probes | `mios-gate` | `MIOS_NATIVE_SANDBOX` | Active |
| 5. Renderers | Quadlets, units, dotfiles, portals | `mios-unit-gen`, `mios-gen` | `MIOS_NATIVE_34_RENDER_QUADLETS` | Active |
| 6. Postcheck | Image & drift verification | `miosd` / `mios-gate` | `MIOS_NATIVE_99_POSTCHECK` | Planned |
| 7. Orchestrator | Full `build.sh` phase driver | `miosd build` | `MIOS_NATIVE_BUILD` | Planned |
