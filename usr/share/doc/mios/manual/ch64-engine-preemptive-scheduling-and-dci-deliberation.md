<!-- AI-hint: Chapter 64: AIOS Engine Preemptive Scheduling, Priority Gating & DCI Structured Deliberation. -->
# <a name="64_engine_preemptive_scheduling_and_dci_deliberation"></a>Chapter 64: AIOS Engine Preemptive Scheduling, Priority Gating & DCI Structured Deliberation

> Part II: The Agentic AI Stack of the [MiOS manual](../manual.md).
> Path Reference: `/usr/share/doc/mios/manual.md#64_engine_preemptive_scheduling_and_dci_deliberation`

#### Overview

Local AI operating systems must balance concurrent demands: real-time user-interactive chat, high-throughput IDE code completions, continuous background log analysis, and deep multi-agent deliberation.

Governed by ADR-0019, `WS-SCHED`, and `WS-ORCH`, MiOS implements **Engine-Level Priority Scheduling**, **Token-Boundary Preemption**, and **Consequentiality-Gated Deliberation**.

#### <a name="64_priority_scheduling_preemption"></a>64.1 Priority Tiers & Token-Boundary Preemption

`agent-pipe` admits model calls through a bounded priority gate (`mios_pipe/scheduler/sched.py`): the waiter with the highest priority is served first, and the earliest one among equals. Priorities come from `mios.toml`:
* **Interactive turns** get at least `[slo].interactive_priority`.
* **Unclassified turns** get `[slo].default_priority`.
* **Autonomous work** gets `[dispatch.autonomy].autonomous_priority`.

On a llama.cpp lane, a plain completion that is part of a fan-out runs in bounded slices (`mios_pipe/scheduler/preempt.py`):
* After each slice, the task gives up the lane only when its quantum is used up, a higher-priority waiter exists, and its state can be saved.
* The conversation's KV cache is saved to disk and restored through the lane's `/slots/<id>` API (`mios_pipe/routing/agent_call.py`), so decoding resumes without a new prefill. The lane keeps the files under `/var/lib/mios/llamacpp/slots/`.
* Saving and restoring is best-effort: if it fails, the lane reads the prompt again.

#### <a name="64_consequentiality_gated_dci"></a>64.2 Consequentiality-Gated Deliberative Collective Intelligence (DCI)

Heavyweight multi-agent deliberation consumes $\sim 62	imes$ tokens compared to single-agent execution and degrades simple queries. MiOS implements model-driven consequentiality gating:
* **High-Impact Mutations**: System configuration changes, security policies, partition resizing, and large codebase refactors trigger 4-archetype DCI debate:
  * **Framer**: Establishes boundaries, problem statements, and constraints.
  * **Explorer**: Proposes architectural solutions and candidate implementations.
  * **Challenger**: Attacks proposals, uncovers failure modes, and asserts security invariants.
  * **Integrator**: Synthesizes consensus and generates the final **Decision Packet** (action plan, residual caveats, minority report).
* **Routine / Read-Only Queries**: Bypass deliberation entirely and route directly to single-agent execution with greedy decoding.

#### <a name="64_progressive_retrieval_loo"></a>64.3 Progressive Disclosure & Peer Reputation

* **Manifest-Guided Retrieval**: Large codebase trees are organized into hierarchical manifests (`mios_manifest_rag.py`), complementing flat vector similarity search.
* **Peer Reputation**: Each remote peer's calls update a reliability score (`mios_pipe/identity/reputation.py`), which the agent-pipe saves to PostgreSQL and restores at start.
