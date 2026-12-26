<!-- AI-hint: ADR-0032 declares the cutover order for porting build phases and libexec tools to native miosd, and the per-phase MIOS_NATIVE toggle that runs native and bash side by side. -->
<!-- AI-related: automation/lib/common.sh, usr/share/mios/mios.toml, usr/share/doc/mios/adr/0021-native-tier-consolidation.md -->
---
adr: 0032
title: Strangler-fig cutover order and the per-phase MIOS_NATIVE toggle
status: proposed
date: 2026-12-17
deciders: [operator, ai-pair]
tags: [native, rust, migration]
laws: [14, 15]
ssot_keys: [migration.native]
related_ws: [WS-LANG-AUTO]
supersedes: []
superseded_by: []
---

# ADR-0032: Strangler-fig cutover order and the per-phase MIOS_NATIVE toggle

## Status

Proposed, 2026-12-17.

## Context

Phase ports to native code have no agreed order and no A/B switch, so a regression is diagnosed only by reverting the commit.

## Decision

1. **Toggle.** A shimmed phase calls `mios_native_phase <phase>` (`automation/lib/common.sh`). `MIOS_NATIVE_<PHASE>` wins, then `MIOS_NATIVE`, then `0`. `1` execs the miosd subcommand; anything else runs the legacy bash body. Both must yield byte-identical output.
2. **Order** (`[migration.native].order`): error model, config resolver, shared libs, host-tool sandbox, renderers, postcheck, orchestrator. A port lands only after every earlier stage has landed.
3. **Tracking.** The table below is the tracker; the ROADMAP row points here.

| Stage | Depends on | State |
|---|---|---|
| error-model | none | queued |
| config-resolver | error-model | queued |
| shared-libs | config-resolver | queued |
| host-tool-sandbox | shared-libs | queued |
| renderers | host-tool-sandbox | queued |
| postcheck | renderers | queued |
| orchestrator | postcheck | queued |

## Rationale

The toggle is the A/B switch the Context says is missing: a regression is diagnosed by running the same phase both ways, not by reverting the commit. The fixed order means a port never lands on a stage that is not there yet.

## Consequences

Law 15: the same ADR is mirrored in mios-bootstrap.git. ADR-0013 is taken (deploy surface), hence 0032.
