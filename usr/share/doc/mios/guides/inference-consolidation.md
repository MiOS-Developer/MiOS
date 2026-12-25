<!-- AI-hint: MiOS architectural documentation: Inference consolidation (WS-CONV-07).
     AI-related: mios-llm-heavy, mios-llm-light, mios-sync-env, mios-llm-heavy.service -->

# Inference consolidation (WS-CONV-07)

This guide documents the single heavy inference lane under the converged-resource architecture.

## Single Heavy Lane (`mios-llm-heavy`)

MiOS runs **one** heavy GPU lane, `mios-llm-heavy` (`mios-llm-heavy.service`, port key
`llm_heavy`, `8520`), rather than two concurrent heavy processes. There is no
`mios-llm-heavy-alt` container or service.

The engine for `mios-llm-heavy` is selected by `[ai].heavy_engine` in `mios.toml`:
- `"auto"` (vendor default): `llama.cpp`, detecting CUDA or Vulkan at start
- `"llamacpp"` / `"llamacpp-vulkan"`: pinned `llama.cpp` backend on CUDA or Vulkan
- `"vllm"` / `"sglang"`: optional engines for images built with them

When `[ai].heavy_engine = "vllm"`, `mios-llm-heavy` can also serve task-specific
LoRA adapters on top of a shared base model without running a second heavy process.

## VRAM Budget

| Lane | Typical VRAM | Notes |
|---|---|---|
| `mios-llm-light` (`llama-swap`, co-resident models) | ~6.7 GB | Primary always-on lane (`llm_light`, `8500`) |
| `mios-llm-heavy` (single selected engine) | ~12 GB+ | One process at a time (`llm_heavy`, `8520`) |
| Retired second heavy lane (`mios-llm-heavy-alt`) | **0 GB** | Removed; no unit, port, or route |

## Enabling Runtime Multi-LoRA (vLLM Engine)

Runtime multi-LoRA is available only when `[ai].heavy_engine = "vllm"` (`check_converge_ssot`
fails `vllm_allow_runtime_lora = true` under any other engine):

1. Set the engine and LoRA option in `mios.toml`:
   ```toml
   [ai]
   heavy_engine = "vllm"

   [converge.inference]
   vllm_allow_runtime_lora = true
   ```
2. Regenerate projections (`mios-gen sync --root .`) and restart `mios-llm-heavy.service`:
   ```bash
   systemctl restart mios-llm-heavy.service
   ```
3. Verify the active adapters endpoint:
   ```bash
   curl http://localhost:${MIOS_PORTS_AGENT_PIPE}/v1/inference/lora/list
   ```

## Returning to the Default Engine

1. Update `mios.toml`:
   ```toml
   [ai]
   heavy_engine = "auto"

   [converge.inference]
   vllm_allow_runtime_lora = false
   ```
2. Regenerate projections (`mios-gen sync --root .`) and restart `mios-llm-heavy.service`.

## Operator Note on Adapter Placement

LoRA adapter directories inside the container are mapped to the host directory defined in `[converge.inference].vllm_lora_adapters_dir` (defaulting to `/var/lib/mios/lora-adapters/`).
Operators must manually place or symlink safetensors adapter weights inside `/var/lib/mios/lora-adapters/{coding,reasoning,vision}/` subdirectories on the host to make them available for dynamic loading under `vllm`.
