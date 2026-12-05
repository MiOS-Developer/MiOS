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

## What makes it fast or slow

Every word needs one round trip to each worker. Three things made it far worse:

- The **output layer on a worker** sends the scores of the whole vocabulary (0.3 to
  1 MB) back for every word. `host_tensors` keeps it on the machine that answers.
- Layers **split between the coordinator's processor and a worker** make llama.cpp copy
  the KV cache of the layer at the border for every word and switch flash attention
  off. All layers belong to RPC workers; the coordinator's own share runs in its own
  worker.
- A pattern like `output.*` also matches every `attn_output` and costs a round trip for
  every layer.

Mixture-of-experts models suit RPC best: a small part of the weights is computed for
each word, and what crosses the network stays the same. A network cable (0.3 ms) instead
of Wi-Fi (6 to 14 ms) helps every model.

The worker has no sign-in and no encryption. It binds the tailnet address, its unit
starts with `IPAddressDeny=any`, and `mios-gen distributed-inference worker-peers --apply`
then opens it for the other machines of the same Tailscale login that are `[nodes.*]`.

`[ai.engine_policy]` keeps llama.cpp primary on every node. SGLang can only be
supplementary after at least two independently proven compatible GPUs exist on
one physical Blade. GPUs on remote mesh nodes do not qualify. There is no vLLM
fallback in this path. `capabilities` accepts fresh provisioner capability facts
and preserves each device's physical identity. Without those facts it reports
only its verified CPU producer. The schema can represent proven native CUDA,
Vulkan, HIP, Metal, SYCL, CANN, Hexagon and OpenVINO backends; a schema entry is not
an implementation or a successful hardware probe. Unknown NPU/TPU devices stay
explicitly unsupported while CPU remains an accurately labelled fallback.

`/usr/libexec/mios/ai/compute_devices.py` lists the devices a machine really has:
driver, usable APIs, total memory, and whether that memory is its own. The facts come
from the kernel and the GPU's driver, never from an engine, because OpenVINO and
Hexagon call an NPU a GPU. `--check FILE` refuses saved entries that are false, old or
listed twice. It is a manual command: no service runs it and no lane reads it yet.

## One question, all machines

The strongest engine of the mesh speaks and checks, whichever machine was asked: the engine that computes on all
machines (RPC) while it serves, else the strongest graphics card of any machine, else a processor. It reads the request
and can split a long answer into sections (`write_sections`); then all live `[nodes.*]` lanes write one each, at the
same time. The same engine checks the sections against each other before the first one goes out, and the person sees
how far they are. When a machine stops in the middle, another lane goes on. A ready result waits at most
`[dispatch].own_words_start_s` for a busy engine to begin.

While this engine serves, the processor lanes give way to it (`[llamacpp.distributed].give_way_lanes`): MiOS AI gives
them no work, and `mios-llm-distributed` and `llama-rpc-server` stop `mios-cpu-node` when they start. LFM2.5-8B-A1B
needs that memory. `mios-cpu-node` starts again only when it ran (or was starting) before, and only after the last of
these units on that machine stops for good: an automatic restart after a fault does not bring it back, so a worker that
keeps failing does not start and stop it every few seconds. `/run/mios/cpu-node-gave-way` remembers that it gave way.
When such a unit is stopped while it waits for an automatic restart, start the lane by hand:
`sudo systemctl start mios-cpu-node.service`.

Another machine's card may only read the request with proof of the engine that runs there:

1. `mios-primary-inference-proof` on that machine checks its running heavy lane as before
   and signs the receipt with the machine's SSH host key.
2. The heavy lane serves the signed receipt at `/primary.json`. This needs no other port
   and no other rule than the lane itself.
3. The machine that asks accepts only host keys that an administrator wrote into
   `[llamacpp.sharing].ssh_known_hosts` (root's file, one `address keytype key` per line).
   The receipt must be fresh and name the same port and model.

A machine without that file, or a lane without a valid receipt, still writes sections.

## Split model or one machine

Measured on 4 December 2026 with the pinned engine on the processors of two busy machines
(Ryzen 5700G and 5800X). Wi-Fi is the real one (3 to
14 ms, 30 MB/s); the cable is a stand-in with 0.3 ms and 110 MB/s between two processes.

| Model, tokens/s | one machine | layers split as before | all layers on workers, `host_tensors` |
|---|---|---|---|
| LFM2 700M, Wi-Fi | 12 to 23 | 5.1 to 5.9 | 17 to 27 |
| LFM2 700M, cable | 12 | 16 | 25 (two workers: 19) |
| LFM2.5 8B A1B (5 GB), Wi-Fi | too large for the free memory | - | 8 to 13.5 |

The numbers move with the load of the machines. A model that fits on one machine gains
nothing. `LFM2.5-8B-A1B-Q8_0.gguf` (9 GB) is the model for RPC here: the catalog admits it
for tools, it fits only when the machines join, and it computes a small part of its
weights for each word. The first load sends the weights once (150 to 390 s over this
Wi-Fi); the workers then keep them on disk.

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
model path/hash, actual quantization against the tool-safe floor, and context limits.
It reserves weights plus CPU tensor-cache pages, actual per-layer GQA/hybrid f16
K+V upper bounds, shared weights on every peer, and per-device workspace. Tensor
offsets bound each block's weights; source713's exact f32 layer-placement algorithm
checks every individual reservation. Unsupported geometry fails. Admission keeps
the declared host reserve on every peer as well as its worker cap. It emits ordered `--rpc`, `--device`,
`--tensor-split`, native `--split-mode layer`, admitted context/slots and q8 caches.
Automatic fitting uses the verified native `--fit off` option, and prompt-cache
RAM is disabled. Actual executable help must advertise every emitted option.
Availability telemetry is re-admitted without changing the reservation digest.

Budgets concern available memory, not total physical RAM or advertised VRAM.
They are not speed estimates. A slower peer or network can increase latency.

## Runtime proof and activation

Keep the current model-serving lanes intact. Start a separate candidate using the
planned argv only after checking the declared OpenAI port is vacant. Do not kill
foreign listeners. Enable worker command logs with `GGML_RPC_DEBUG=2` and preserve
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
Evidence files are privileged-provisioner-owned raw observations, never fixture
receipts. Hash matches alone do not establish provenance: the reader rejects
unprotected owners/parents, symlinks, writable files, special files and oversize
files, opens without following links or blocking on FIFOs, and hashes exact bytes.
Native tensor names can contain non-UTF8 bytes; graph parsing preserves the raw
digest and reads only actual positive-node command telemetry.

Provision facts, proof and logs in the declared root-owned state directory, with
read-only access for the inference account. The unprivileged server does not own
or change evidence; its service deliberately does not chown that directory.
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

## One durable shared pool

The signed sharing implementation is disabled by default. A provisioner admits
one coordinator and its workers; all participating frontdoors consume that same
pool. A Windows-owned tailnet with a WSL guest remains one physical Blade. A
memory-constrained guest can consume the pool without being admitted as a worker.

Two kinds of evidence have different lifetimes:

- `cohort-certification.json` preserves the exact native source, server/worker
  hashes and model hash, plus the protected historical plan and real completion,
  stream cancellation, positive allocation/graph, and peer-loss evidence. The
  killed certification processes are historical evidence. `certify-cohort`
  validates this evidence and writes the certificate; it never revives its PIDs.
- `shared-native.json` is a fresh root SSHSIG lease. Its signed raw JSON binds
  current machine and boot identities, PID/start ticks, executable/model hashes,
  approved plan configuration and current plan, worker sessions, public tailnet
  endpoint/model, a nonce, and the actual probe response. It expires within 120
  seconds. The producer runs at 30-second intervals and deletes the current
  receipt when a check fails.

Provision the root-owned `shared-binding.json` and public host key through the
already trusted SSH channel. The pinned binding authorizes stable machine,
endpoint, source/executable/model, and plan configuration identity. Legitimate
process restarts receive newly signed boot/PID/start/session/plan bindings;
changes to stable policy require protected reprovisioning and exact cohort
certification. `plan --sharing` emits the plan and its configuration digest.
`shared-prepare --apply` independently observes the current workers through
strict-host-key SSH, refreshes protected admission facts, and runs before the
single coordinator starts. It does not enable consumers.

The producer checks the actual coordinator arguments and executable, live host
reserves and current worker sessions, then makes a real two-token request through
the existing public frontdoor. Every current worker must show positive native
allocation and a positive graph journal cursor that advances around that request.
A prior graph record cannot satisfy the live probe. Its signature uses the
existing root SSH Ed25519 host key and namespace `mios-native-inference-v1`;
private key bytes are never read or exported by the implementation.

Only the non-secret `{payload, signature}` envelope is added to the existing
`/v1/cluster/health` field `native_distributed`, bounded to 64 KiB. Consumers verify
the exact signed bytes and every stable/dynamic binding before routing. This
signature authenticates the metadata; it does not add HTTP authentication or
expose the unauthenticated MCP mesh. No additional public port is opened. The
native coordinator stays on loopback; the existing frontdoor forwards the one
admitted model. Internal `rpc_igpu` follows the existing tailnet-only firewall
policy.

Production activation requires a reviewed protected certificate and binding,
trusted bidirectional worker SSH, current resource admission, the exact frontdoor
forwarding configuration, an actually signed lease, and real requests through all
frontdoors. Enable `producer` before `enabled` so the producer can be verified
before any consumer changes its route. The GPU primary receipt remains separate.
The matched CUDA RPC plugin has passed a real pinned-image ABI/loader/device
probe, but GPU-plus-remote compute is not yet certified or enabled.

`route_primary=false` keeps transport qualification separate from automatic brain
selection. The qualified 700M transport model remains an internal explicit engine
request; it does not replace the public `mios-ai` tool model. Automatic primary
selection additionally requires a protected model qualification bound by hash in
both its exact cohort certificate and stable pin: a native OpenAI function call
with the requested nonce arguments, the actual native context-slot log, and
successfully completed overlapping requests for the same admitted model. A
capability claim or a successful short hello cannot satisfy those checks.

The next primary qualification is the canonical Granite4.1:8b GGUF, with its actual
quantization/hash and a genuinely computed RTX4090-plus-remote-CPU native cohort.
Its source/runtime certification stays separate from the 700M transport proof.
Only reviewed successful tool/context/concurrency/native-compute evidence can
permit `route_primary=true`; unproven accelerators and tool quality stay explicit.

Schema2 heterogeneous cohorts extend the same native commands; they do not add a
second routing service. Every `facts.devices` entry carries a typed `contract`
and separate current `observation`. Mixing typed and legacy worker facts is an
error. The contract binds the exact CPU executable or the immutable CUDA image,
matched worker/plugin hashes and independently preserved GNU-TLS ABI receipt,
backend API, physical GPU UUID/driver, service/cgroup, split weight, cache mode,
and independent host-RAM/VRAM budgets and reserves. Missing native CUDA memory
observations cannot be replaced by driver free-memory alone. Only current owned
PID/UUID allocations may be added back during readmission. Host RAM cannot be
borrowed from VRAM. The GPU tensor-file cache remains off in this initial typed
implementation; CPU cache copies are budgeted separately.

Schema2 input/output placement currently supports independently parsed untied
Granite geometry with source713's exact f32 whole-layer algorithm. Input tensors
stay on the coordinator CPU; so do the output tensors (`host_tensors`), which the
plan still reserves on the output layer's worker. Unknown/tied shared placement, unaligned Q8 cache rows and unproven native
backends fail closed. This is narrower than the capability discovery inventory;
a discovered accelerator name does not make it an admitted RPC worker.

The native worker launcher verifies protected files and the exact available OCI
image without pulling. A CUDA worker uses an owned foreground container, its
normal enforcing container label, a protected read-only plugin bind, no effective
capabilities, no-new-privileges, host networking on the approved internal bind,
and a cgroup nested under its owning service. The projected/runtime unit must
provide the exact approved MemoryMax, no swap and the necessary bounded cgroup
delegation; a legacy CPU unit cannot silently become a CUDA unit. CUDA VRAM is a
monitored budget, not a kernel-enforced GPU partition. The foreground owner checks
only its own kernel PID/start/UUID and can stop only its witnessed container if a
budget or independent reserve is breached. It never drains another model engine.

`worker-session` independently checks actual argv, executable/plugin, container,
image, loader environment, service invocation and network namespace, and obtains
native plus driver GPU memory. Native GPU memory comes from the worker's own
RPC GET_DEVICE_MEMORY path through the pinned CPU controller, so the producer
creates no extra CUDA context or container exec helper. `shared-prepare` performs
privileged inspection; the unprivileged server consumes its fresh protected facts
and checks the stable cohort before native discovery. Container GRAPH records are bound to the current
container ID/boot/start; CPU records retain PID/boot/invocation matching. Local
loopback RPC is admitted only for a worker on the coordinator's physical machine,
boot and network namespace. All remote RPC remains on the trusted mesh address.
Schema2 fields are included in the approved plan, historical certificate and
root-signed current lease. Legitimate worker/container restarts refresh ephemeral
identities; changed artifact, OCI, model, memory reservation or split requires a
new protected cohort. Legacy CPU transport JSON omits the new optional fields.

Primary model qualification requires at least two configured slots and a protected
actual `/slots` capture showing two distinct simultaneously processing slots,
each with the declared per-slot context, at a time when two completed requests
overlap. Queued overlapping HTTP requests with parallel1 qualify transport only.
Schema2 additionally requires an actual bounded near-limit context request,
native context-slot logs and the nonce-bound OpenAI tool response. Increasing
parallel to2 preserves the declared context per slot and increases total context,
KV and resource reservations; it cannot reuse a single-slot memory proof or
silently halve the context. `route_primary=false` remains the default until the
corresponding real model/native-compute/parallel-context certificate exists.
