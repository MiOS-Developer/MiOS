<!-- AI-hint: ADR-0032 records the compiled continuation of the 6-phase lossless-gated GUP: which four pieces are load-bearing and why the [migration] toggles are the rollback contract. -->
<!-- AI-related: usr/share/doc/mios/adr/0023-unified-native-resolver.md, usr/share/doc/mios/adr/0021-rust-static-binary-consolidation.md, usr/share/mios/mios.toml, tools/native/mios-resolver, tests/golden, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs -->
---
adr: 0032
title: The compiled resolver continues the lossless-gated GUP, and [migration] is its rollback contract
status: accepted
date: 2026-12-18
deciders: [operator, ai-pair]
tags: [resolver, migration, rollback, golden, ssot-projection]
laws: [7, 8, 13, 14]
ssot_keys: [migration.use_rust_resolver_shell, migration.use_rust_resolver_powershell, migration.use_rust_resolver_python, migration.use_rust_resolver_install_env]
related_ws: [WS-GUP, WS-DEDUP-STRUCTURAL, WS-DEDUP-SIGNOFF]
supersedes: []
superseded_by: []
---

# ADR-0032: The compiled resolver continues the lossless-gated GUP, and [migration] is its rollback contract

## Status

accepted -- 2026-12-18. Continues ADR-0023 (superseded by ADR-0021 §5, which kept the resolver crate as the shared library) and records what the later slices (task_1530..task_1582 lineage) made load-bearing, so the next agent can tell which resolver is authoritative and why.

## Context

The six-phase GUP (discover, collapse, derive, project, gate, sign off) is lossless-gated: no phase lands unless its output is provably identical to what it replaced. The compiled continuation moves each resolver surface from bash, PowerShell and Python to one Rust crate (`tools/native/mios-resolver`). ADR-0023 named the idea; it did not record the pieces that make the move reversible, and an untested rollback path is an assumption, not a contract.

## Decision

Four pieces are load-bearing. Removing any one makes the migration unverifiable.

1. **Derivation-graph SSOT (`alias-derivation.tsv`).** Every alias, mirror and derived key is one row (derived key, source key, transform). The resolvers, the names registry and the dedup scanner read the graph; none hand-codes an alias. The table is the authority for "which key derives from which"; a derived value appearing as an independent literal is a drift violation. (Status at this ADR: the table is specified here and still to be landed as a file; the current alias set lives in the resolver sources and `usr/share/mios/names.generated.txt`.)
2. **Typed figment resolver.** `mios-resolver` loads the vendor, host and user layers (and `.d` drop-ins) through `figment` into typed structs. A key of the wrong type is a build-time or load-time error with a span, never a silently coerced string. Empty user values never override non-empty lower layers (AGENTS.md §3).
3. **Golden, insta, trycmd and proptest gates.** Each emitter is pinned by a persisted golden (`tests/golden/`), `insta` snapshots and `trycmd` CLI transcripts, and a differential `proptest` asserts `crate == python == bash` on generated layer stacks. A gate must fail against a hand-edited golden (negative control in `src/mios-rs/mios-tests/src/repo_checks/faults/`).
4. **The `[migration]` toggle is the rollback contract.** Each compiled surface has one boolean in `[migration]` (`use_rust_resolver_shell`, `_powershell`, `_python`, `_install_env`; `use_compiled_*` for service surfaces). `true` selects the compiled path, `false` selects the legacy path, with no rebuild and no revert commit. The contract: **with every `[migration]` toggle OFF, the resolver, version and names path is byte-identical to the pre-migration bash behaviour recorded in the golden.** Flipping a toggle is the only supported rollback; deleting a legacy path is allowed only after its toggle has been `true` through a full drift-gate run in both states.

## Rationale

Equivalence gates prove the new path matches the old; the toggle proves the old path is still reachable. Both are needed: gates alone let the legacy path rot while it is the only way back, and a toggle alone has no definition of "correct". Keeping the graph in data (piece 1) and the types in the crate (piece 2) means a divergence is found by a gate (piece 3), not by an operator.

## Consequences

- The drift gate runs in both toggle states; a toggles-all-off negative case compares the legacy output with the golden byte for byte.
- A new migrated surface adds its toggle, golden and negative case in the same change, or it is not migrated.
- Known gap when this ADR was written: no script reads the `use_rust_resolver_*` keys yet (they are declared in `mios.toml` and the configurator only), so the toggles-all-off equivalence test in `src/mios-rs/mios-tests/src/repo_checks/faults/` is follow-up work; it must land before any legacy resolver is deleted.
- Law 15: the same ADR is mirrored into `mios-bootstrap.git` (other repository; not done from this tree).
