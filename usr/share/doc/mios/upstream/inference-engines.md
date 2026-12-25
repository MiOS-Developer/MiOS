<!-- AI-hint: Upstream reference for the inference engines behind the MiOS lanes — llama.cpp (mios-llm-light primary via llama-swap, and the default "auto" / "llamacpp" / "llamacpp-vulkan" engines of mios-llm-heavy), plus optional vLLM and SGLang engines for mios-llm-heavy ([ai].heavy_engine) — covering official images, registries, version/CVE tracking policy, and mios.toml SSOT keys.
     AI-related: mios-llm-light, mios-llm-heavy, mios-llm-worker@, mios-cpu-node, usr/share/mios/llamacpp/mios-llm-light.yaml, usr/share/mios/mios.toml, usr/libexec/mios/mios-resolve-latest -->

# Inference engines — llama.cpp/llama-swap, vLLM, SGLang

> Used by MiOS for: every local inference lane. `mios-llm-light` (llama.cpp
> behind the llama-swap proxy) is the always-on primary lane serving chat,
> embeddings and the coder model; `mios-llm-heavy` is the one gated dGPU lane
> (port key `llm_heavy`, `8520`, serving `mios-heavy`). `[ai].heavy_engine`
> selects its engine: `"auto"` (the vendor default) uses `llama.cpp`, detecting
> CUDA or Vulkan at start; `"llamacpp"`, `"llamacpp-vulkan"`, `"vllm"`, and
> `"sglang"` are options. There is no `mios-llm-heavy-alt` container. All lanes
> speak the OpenAI-compatible API behind `MIOS_AI_ENDPOINT` (Law 5).
> Source: `usr/share/mios/mios.toml` §[ai] + §[image.sidecars] + §[containers.mios-llm-*],
> `usr/share/containers/systemd/mios-llm-*.container`,
> `usr/share/doc/mios/reference/api.md` §Lanes.

## Why this matters to MiOS

MiOS is one thing built two ways at once: an immutable, bootc/OCI-shaped Fedora
workstation that is *also* a local, self-hosted, agentic AI operating system.
The engines documented here are the second half's muscle — they are consumed as
**container images, never pip installs**, so the same bootc discipline that
versions the OS versions the inference stack. Which engine serves a request is
an implementation detail behind one OpenAI-compatible surface; lanes are named
by *function* (`light`/`heavy`), not by upstream tool.

## Projects

- llama.cpp — <https://github.com/ggml-org/llama.cpp> (MIT). GGUF-native
  CPU/CUDA/Vulkan inference server (`llama-server`).
- llama-swap — <https://github.com/mostlygeek/llama-swap> (MIT). Single-binary
  proxy that model-swaps multiple `llama-server` instances behind one endpoint.
  Releases are `vNNN`; image tags pair proxy and llama.cpp build as
  `vNNN-cuda-bXXXXX`, with `cuda` as the moving tag MiOS consumes.
- vLLM — <https://github.com/vllm-project/vllm> (Apache-2.0). PagedAttention
  serving engine; official image `docker.io/vllm/vllm-openai`. Optional engine
  for `mios-llm-heavy` (`[ai].heavy_engine = "vllm"`).
- SGLang — <https://github.com/sgl-project/sglang> (Apache-2.0).
  RadixAttention serving engine; official image `docker.io/lmsysorg/sglang`.
  Optional engine for `mios-llm-heavy` (`[ai].heavy_engine = "sglang"`).
  There is **no public `ghcr.io/sgl-project/sglang`** — external documents that
  cite one are wrong.

## Engine → lane mapping

| Lane (Quadlet) | Engine | Image (SSOT key) | Port (`[ports]` key) | Default state |
|---|---|---|---|---|
| `mios-llm-light.container` | llama.cpp via llama-swap | `ghcr.io/mostlygeek/llama-swap:cuda` (`cuda`, `llm_light`) | `llm_light` = 8500 | on, gated by `llamacpp/models/.ready` |
| `mios-llm-heavy.container` | `[ai].heavy_engine` (`"auto"` default = `llama.cpp` CUDA/Vulkan; `"llamacpp"`, `"llamacpp-vulkan"`, `"vllm"`, `"sglang"` options) | per engine overlay under `[containers.mios-llm-heavy.engine.*]` | `llm_heavy` = 8520 | **off** (gated on weights + blade capabilities) |
| `mios-cpu-node.container` / `mios-llm-worker@.container` | llama.cpp (`llama-server`) | `ghcr.io/mostlygeek/llama-swap:cuda` (`cuda`) | `cpu_node` = 8510 / per-instance | worker fan-out |

All lane Quadlets join `mios-ai.pod` (`Network=host`), so ports bind through
`Exec=` arguments, not `PublishPort=`. The light lane's model map is
`usr/share/mios/llamacpp/mios-llm-light.yaml` (hand-maintained; its comments
carry the llama.cpp build caveats that matter). `8530` is `llm_distributed`
(proof-gated llama.cpp RPC sharding), not a second heavy lane.

## Version & CVE policy

- **Float-latest, SBOM-pinned** (ADR-0012, WS-SBOM / WS-DEDUP-GUP56): the vLLM and SGLang
  refs deliberately float on `:latest`; the build resolves each floating ref to
  a digest and records it (`usr/share/mios/artifacts/sbom/bound-images.tsv`,
  `usr/libexec/mios/mios-resolve-latest`). Hand-pinning an exact engine version
  in the SSOT is a Law-7 violation caught by `check_no_hardcode_version` —
  CVE response for these lanes is "rebuild so `:latest` re-resolves", not a pin.
- `mios-llm-heavy` ships **gated off** and the optional `vllm`/`sglang` images
  are only used when `[ai].heavy_engine` selects them — exposure to an optional
  engine CVE requires the operator to have selected and enabled it.
- Known-good floor as of the 2026-08 verification pass: vLLM ≥ 0.26.0
  (CVE-2026-71486, CVSS 4.3) and SGLang ≥ 0.5.10 (pickle-deserialization RCEs
  CVE-2026-3059/-3060, CVSS 9.8, and CVE-2026-3989) — `:latest` on both
  registries is far past both floors. Details:
  `usr/share/doc/mios/reference/upstream-gaps-2026-08.md` §CVE matrix.

## Cross-refs

- `usr/share/doc/mios/reference/upstream-gaps-2026-08.md` — verified versions/CVEs and the reconciliation record.
- `usr/share/doc/mios/reference/upstream-gaps-2026-07.md` §inference-lanes — feature gaps (FP8 KV, spec decode, CUDA graph).
- `usr/share/doc/mios/upstream/pgvector.md` — the memory-store peer of these lanes.
- `usr/share/doc/mios/upstream/nvidia.md` + `cdi.md` — how the lanes see the GPU.
- `ROADMAP.md` §WS-UPSTREAM — open upstream-tracking tasks.
