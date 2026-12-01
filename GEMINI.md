<!-- AI-hint: Thin redirector entry stub for mios.git — the system FHS overlay and OCI/bootc image source of MiOS. Defers all agent identity and system rules to AGENTS.md -> /usr/share/mios/ai/system.md and binds every agent to MIOS_AI_ENDPOINT per Architectural Law 5.
     AI-related: AGENTS.md, /usr/share/mios/ai/system.md, /etc/mios/ai/system-prompt.md, ~/.config/mios/system-prompt.md, MIOS_AI_ENDPOINT, usr/share/mios/llamacpp/mios-llm-light.yaml, mios-llm-light, mios-agent-pipe, mios-pgvector -->
# GEMINI.md

> Canonical agent entry point: [`AGENTS.md`](AGENTS.md) → `/usr/share/mios/ai/system.md`.
> This stub defers all runtime identity, architecture, and workflow policy to `AGENTS.md` and records only the layered prompt loading order and `MIOS_AI_ENDPOINT` binding.

## Loading order

Identity resolves through the three-layer SSOT (highest layer wins):

1. Load `/usr/share/mios/ai/system.md` (vendor canonical, shipped in the image).
2. Apply `/etc/mios/ai/system-prompt.md` if present (host/admin override, deployed by bootstrap).
3. Apply `~/.config/mios/system-prompt.md` if present (per-user override, seeded from `etc/skel/` on first login).

## Endpoint binding (Architectural Law 5)

Every agent on the host binds strictly to **`MIOS_AI_ENDPOINT`** per **Architectural Law 5 (UNIFIED-AI-REDIRECTS)**: no hardcoded vendor URLs or retired ports, no vendor-cloud endpoints, and no proprietary protocols. Function-calling, structured outputs, and tool loops operate exclusively over the OpenAI-API-compatible surface backed by the local MiOS inference lanes (`mios-llm-light`, gated heavy GPU lanes `mios-llm-heavy` / `mios-llm-heavy-alt`), `agent-pipe` / MiOS-Hermes orchestration, and `mios-pgvector` memory.
