<!-- AI-hint: Durable native distributed inference implementation and verification handoff. -->
<!-- AI-related: tools/native/mios-gen/src/distributed_inference.rs, usr/share/mios/llamacpp/native/README.md -->
# Native distributed inference handoff

Base: `1512a6ae84a5e301be1278d89e5895a89ed1154f`.
Owned source: branch/worktree `mios-native-distributed`.

The implementation provides an exact-source CPU/RPC producer, typed native
discovery/admission, ordered device/split planning, conservative GGUF KV/workspace
admission, session/log-bound proof validation, conditional native worker and
OpenAI server units, image bake/artifact catalog integration, and actual primary
engine policy/provenance checks. It does not activate an unproved route.

Canonical policy is llama.cpp primary everywhere. SGLang is supplementary only
with independent proof of at least two compatible physical GPUs on one Blade;
remote GPUs do not count. Legacy primary profiles are retained as migration data.
Unsupported NPU/TPU/backends are reported honestly with the original identity.

## Verified source and native build

All compilation ran inside the actual admitted `podman-MiOS-DEV` container on
X870E, through its guarded native toolchain, UID 1000, two Cargo/CMake jobs,
4 CPU / 16 GiB / 512 PIDs. Canonical available-memory admission remained
12,288 MiB; no lower host override was used. Source/compiler caches and artifacts
persist beneath `/var/tmp/mios-native-builder` on that machine.

The v3 source overlay passed 33 focused native tests: 15 native admission/proof/
engine-policy tests, 14 existing heavy GPU/engine tests, two generic engine overlay
tests, one unit budget projection test, one retired-image catalog test. The three
Rust binaries `mios-gen`, `mios-unit-gen`, `mios-bake-plan` built successfully.
Logs: `mios-native-v3-checks.log` in the builder workspace.

The actual native CPU/RPC engine pair built from:
`713fee7fb05ceb2d5850dece2233019254da2055`.
Both upstream RPC multi-server and unreachable tests passed (2/2).
Artifacts: `build/llamacpp-native-cpu-artifact/` beneath the builder workspace.
Its manifest reported:

| Executable | SHA-256 |
| --- | --- |
| llama-server | `4a25d8859ff0b8bb5fa6f6e96af0f39da930520e9190157d2245beaf865a4068` |
| ggml-rpc-server | `2f918fc2b2650d2d692514fd6ff515adefdd89ae7797452327e1655155806735` |

`build-provenance.json` records actual compiler, CMake flags, executable CLI
checks, ELF build IDs, dependencies and symbols. It must be retrieved and checked
against B550 before loading a model there. These are native build results, not
evidence of a live two-machine model completion.

Portable CPU flags disable native/AVX-512/AMX code generation and declare
AVX/AVX2/F16C/FMA requirements. The OCI producer holds Fedora 44 as the oldest
deployed fleet ABI. The separately tested SDK build used GCC 16 on Fedora 45,
so its actual dependency audit and B550 first CLI check remain mandatory.

## CUDA facts and limits

An isolated cached CUDA image actually enumerated the physical RTX 4090 and
reported build 12033 / source `785322d17f2d51e5185cf996a1f4e46d87640841`.
GPU free memory was unchanged before/after; the candidate container was removed.
That old image rejects actual RPC use. It cannot receive an arbitrary source713
plugin. The primary native process receipt binds each actual executable/version
to its own official OCI source provenance; independent primary engines need not
pretend they are the source713 distributed pair.

The matching official source713 CUDA image is available by immutable amd64 digest:
`ghcr.io/ggml-org/llama.cpp@sha256:35081a3ee58d64e6880d3594acc7cedf8a3ae2afe66affbc852caf54ee150e34`.
Registry/source metadata does not prove its runtime RPC capability. Source713's
dynamic loader supports an RPC plugin; the official CUDA Dockerfile omits RPC.
A matched Ubuntu/GCC plugin+worker candidate may reuse only the unchanged matching
CUDA/ggml libraries after actual loader/ABI/device tests. No such candidate has
been built or installed yet. Its conservative incremental disk budget is 22 GB,
retaining at least 20 GiB headroom. Root deferred it behind urgent desktop health.

Local evidence receipts are in `/workspace/scratch/mios-fleet-recovery/`:
`mios-native-cuda-probe.json`, `mios-native-cuda-rpc-negative.json`,
`mios-native-cuda-matched-registry-metadata.json`,
`mios-native-cuda-layer-abi-metadata.json`.

## Current pending verification and rollout

Local v4 changes following the tested v3 snapshot are not yet compiled:
actual primary OCI/source provenance matching; a regression for that match;
and the correct native option `--fit off` (source713 has no `--no-fit` alias).
The CLI now checks actual engine help before returning/applying a plan. Do not
activate a v3 generated route. Re-run the native tests/build after these changes.

Tracked unit/ports/globals/bake-plan projections and canonical scaffold receipts
must run in the admitted builder after source review; do not generate them on
the Cloud host. The OCI producer itself has not yet been built as an image.
Shell syntax, TOML parse and `git diff --check` passed on the candidate source.

The operator rebooted X870E after the native CPU build completed. Root confirmed
a new healthy boot at 18:46:48 UTC on 2026-12-03 and the SDK owner restarted the
same preserved builder at 18:50:42 UTC after fresh identity/caps/memory checks.
No pre-reboot PID/session is current proof. The native owner is recovering the
finished artifacts/logs, then releases the builder to desktop plugins, dashboard
SPA and K3s checks. Do not recreate the builder or repeat finished mutations.

Next actions:

1. Retrieve/hash the finished bundle and logs; validate ABI and first native CLI
   on B550 before a model load. Preserve all installed engines.
2. Rebuild v4 Rust after the urgent queue; render owned units/ports/catalog and
   check the actual native option set. Scaffold new applicable file types using
   the canonical native templates before sealing projections.
3. Check ports 8550 and 8530 are vacant; never stop a foreign listener. Start
   isolated fresh-session CPU workers on two physical machines with admitted
   budgets. Run a real native split model completion and retain each worker's
   positive allocations and graph computations, raw completion, cancellation
   slot/SSE witnesses and missing-peer failure. Only then activate the route.
4. Close the global consumption gap: the current `nodes.local-distributed`
   health-gated endpoint is local-only on each node. Other nodes do not yet
   consume a proven lead route. Add reviewed fresh remote route provenance and
   explicit admission, preferably through the existing OpenAI llama-swap mesh
   front door, rather than exposing new public RPC ports or trusting aliases.
5. After urgent health work, prove the matched CUDA candidate, native GPU RPC
   graph placement and hardware/resource admission; then integrate that producer
   into all image/install paths. Do not label current CPU-only RPC code as GPU.

No live native engine install, native model route activation, two-machine model
completion, fleet rollout, GPU-RPC proof or full image build has been claimed.
