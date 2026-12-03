<!-- AI-hint: Native one-model network inference producer, fleet admission, and evidence contract. -->
<!-- AI-related: tools/native/mios-gen/src/distributed_inference.rs, usr/share/mios/mios.toml [llamacpp.distributed] -->
# Native distributed inference

MiOS supports two distinct operations: independent models infer concurrently and
their results enter refinement; a native llama.cpp RPC server can also split one
model's layers and KV across machines. RPC is internal engine traffic. The
distributed model exposes OpenAI `/v1` on loopback `[ports].llm_distributed` and
joins the ordinary health-gated model catalog only when that service is healthy.

The initial distributed producer supports **CPU RPC devices**. CUDA distribution
remains unsupported by this producer until matching native CUDA artifacts,
physical-device admission and a real multi-machine GPU proof exist. Existing
local CUDA/Vulkan llama.cpp lanes continue serving their admitted devices.
Venus/VirtIO does not provide CUDA.

`[ai.engine_policy]` keeps llama.cpp primary on every node. SGLang can only be
supplementary after at least two independently proven compatible GPUs exist on
one physical Blade. GPUs on remote mesh nodes do not qualify. There is no vLLM
fallback in this path. `capabilities` accepts fresh provisioner capability facts
and preserves each device's physical identity. Without those facts it reports
only its verified CPU producer. The schema can represent proven native CUDA,
Vulkan, HIP, Metal, SYCL, CANN, Hexagon and OpenVINO backends; a schema entry is not
an implementation or a successful hardware probe. Unknown NPU/TPU devices stay
explicitly unsupported while CPU remains an accurately labelled fallback.

## Producer and installation

`[llamacpp.distributed]` selects an exact official llama.cpp source commit. The
producer builds **both** `llama-server` and `ggml-rpc-server` with `GGML_RPC=ON`,
without CUDA/Vulkan or RDMA, and runs upstream RPC multi-server and unreachable
tests. `GGML_NATIVE=OFF` and disabled AVX-512/AMX prevent a Zen 5 builder from
requiring those instructions on Zen 2/3 workers. The x86-64 artifact declares
AVX/AVX2/F16C/FMA requirements. Its manifest records architecture, required CPU
features, source identity and both executable SHA-256 hashes; workers verify them
before executing the engine.
The native service-image build exports the bundle to
`/usr/libexec/mios/llamacpp-native` and records it in the image SBOM. The bound
image catalog retains its producer. Thus bootc and installer images inherit the
same artifacts; current installed engines are not overwritten.

Build only inside the admitted `podman-MiOS-DEV` builder or normal image bake,
after the unchanged system memory admission succeeds. Producer arguments come
from `mios-gen distributed-inference build-inputs`; never substitute a moving
source branch or mix arbitrary ggml shared libraries. The pre-existing upstream
llama-swap images can display `--rpc` in help while rejecting actual use because
the backend is absent. Always test actual device discovery.

`mios-gen distributed-inference verify-artifact` verifies the installed pair.
The unprivileged `llama-rpc-server.service` admits host memory before launching
the real native `ggml-rpc-server`, exposing only `CPU`, on its own online Tailscale
IPv4 and `[ports].rpc_igpu`. If no online mesh identity can be observed, it binds
loopback. It never binds all interfaces. The worker has a hard cgroup memory cap,
an explicit CPU thread budget, a persistent tensor cache and no RDMA. Existing
firewall/VPN authorization is preserved. RPC has no application authentication;
do not expose it publicly or to untrusted mesh clients.

## Discovery and facts

`mios-gen distributed-inference discover` discovers online Tailscale IPv4 peers,
performs bounded concurrent TCP probes, and asks the native engine to enumerate
reachable RPC devices. Missing artifacts report `unsupported`. Discovery reports
`discovered_unverified` until provisioner evidence establishes remote source
provenance and memory reservations. An online machine is not automatically an
admitted tensor worker.

The fleet provisioner supplies a fresh facts file using this schema:

```json
{
  "captured_unix_s": 0,
  "model": "/usr/share/mios/llamacpp/models/lfm2-700m.gguf",
  "devices": [
    {
      "machine": "unique-physical-machine-id",
      "endpoint": "100.64.0.1:8550",
      "device": "RPC0",
      "source_commit": "713fee7fb05ceb2d5850dece2233019254da2055",
      "available_bytes": 4294967296,
      "admitted_bytes": 4294967296,
      "backend": "cpu",
      "session_id": "<fresh 64-digit nonce from native worker startup>",
      "session_started_unix_s": 0
    }
  ]
}
```

This is a schema example, not usable evidence: time zero is stale and at least two
distinct physical machines/endpoints are required. The provisioner verifies each
worker's manifest, source commit, cgroup budget and **current** available memory.
Device entries follow the exact endpoint/device enumeration order. The current
CPU worker exposes one device per endpoint, named `RPC0`, `RPC1`, etc. by the
client. Local CPU memory is deliberately excluded from automatic tensor ratios.

`mios-gen distributed-inference plan --facts FILE` validates facts, GGUF metadata,
model path/hash and context limits. It reserves file-sized weights, a conservative
dense f16 K+V upper bound for every block/embedding dimension/slot, per-device
workspace and a whole-layer rounding reserve. Supported GGUF architectures are
explicit; unknown geometry fails. It clamps each reservation to both observed
availability and the worker cap. It emits ordered `--rpc`, `--device`,
`--tensor-split`, native `--split-mode layer`, admitted context/slots and q8 caches.
Automatic fitting is disabled so admission cannot silently change the split.

Budgets concern available memory, not total physical RAM or advertised VRAM.
They are not speed estimates. A slower peer or network can increase latency.

## Runtime proof and activation

Keep the current model-serving lanes intact. Start a separate candidate using the
planned argv only after checking the declared OpenAI port is vacant. Do not kill
foreign listeners. Enable worker debug logs with `GGML_RPC_DEBUG=1` and preserve
the complete per-machine logs. Run a real completion, disconnect an in-progress
stream and verify its work/allocations are released, then verify a missing peer
refuses or fails the request rather than silently serving on one machine. Retain
raw requests, responses and negative-control observations with the logs.

The provisioner writes a receipt:

```json
{
  "captured_unix_s": 0,
  "plan_sha256": "<exact plan hash>",
  "source_commit": "713fee7fb05ceb2d5850dece2233019254da2055",
  "completion": {"path":"/var/lib/mios/distributed-inference/completion.json","sha256":"<hash>"},
  "cancel_before": {"path":"/var/lib/mios/distributed-inference/slots-before.json","sha256":"<hash>"},
  "cancel_after": {"path":"/var/lib/mios/distributed-inference/slots-after.json","sha256":"<hash>"},
  "cancel_transport": {"path":"/var/lib/mios/distributed-inference/cancel.log","sha256":"<hash>"},
  "missing_peer": {"path":"/var/lib/mios/distributed-inference/missing-peer.log","sha256":"<hash>"},
  "peers": [{
    "endpoint": "100.64.0.1:8550",
    "log": "/var/lib/mios/distributed-inference/worker.log",
    "log_sha256": "<preserved worker log SHA-256>"
  }]
}
```

Again this is a schema example, not a passing receipt. Each admitted machine must
have a unique entry with nonzero native allocation and graph computation. The
validator checks source/plan identity, timestamps, preserved log hashes, startup
session nonces and actual native allocation/graph records after the matching
startup header. It derives completion tokens from the raw OpenAI response and
cancellation from native `/slots` busy-to-idle snapshots plus an interrupted SSE
transport log. The missing-peer witness must preserve a real native connection
failure. Caller-supplied boolean flags or allocation counters are rejected.
Evidence files are provisioner-owned raw observations, never fixture receipts.

Provision facts, proof and logs in the declared state directory using the service
operator's ownership; systemd `StateDirectory` also reconciles its ownership.
Run `apply --facts FILE --proof FILE` to write the admitted route JSON, then place
the evidence at the SSOT-declared paths and start the conditional
`mios-llm-distributed.service`. `serve` repeats admission and actual native device
enumeration immediately before exec. A missing/changed peer, stale facts, changed
model/artifact or invalid proof refuses startup. Restart requires fresh facts.
No route is activated by the image build itself.

Current primary-source references (checked 2026-12-03):

- [Pinned native RPC backend](https://github.com/ggml-org/llama.cpp/blob/713fee7fb05ceb2d5850dece2233019254da2055/tools/rpc/README.md)
- [Native server slots, batching and streaming](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md)
- [vLLM native distributed serving](https://docs.vllm.ai/en/stable/serving/parallelism_scaling/)
- [llama-swap capacity and queues](https://llama-swap.ai/docs/guides/routing/capacity-and-queues)
