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
the later live proof described below.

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

## Live native proof, 2026-12-03

The matched CPU pair was promoted into a new protected candidate directory on
B550 and X870E. Only its two manifest-verified executables were added through
the official fapolicyd CLI to a dedicated trust file; policy and daemon PIDs
remained unchanged. Both hosts passed actual unprivileged source/version/help
checks. The regular installed model engines were preserved.

A canonical isolated LFM2-700M Q8_0 file was downloaded and verified:
791,565,248 bytes, SHA256
`0967d902ed270d07cb374a1972bb5da4338d2a303b565cf4eb7948b958e751ab`.
The older Q4_K_M file under the public micro alias remained untouched and is
correctly rejected by actual-quantization admission.

Real native layer splitting then succeeded across two physical machines:

- B550: one block, native model buffer 43,898,880 bytes, hybrid state 12,288
  bytes, compute 22,417,536 bytes. Its hard cgroup was 640 MiB; actual peak was
  93,982,720 bytes. The finite proof reserved 4 GiB host memory and kept a
  PID-bound monitor that could stop only this owned worker.
- X870E: other blocks/output, model buffer 745,282,560 bytes, context
  214,216,704 bytes, compute 48,900,352 bytes.
- The source713 coordinator enumerated both RPC endpoints, used native layer
  splitting at context 32768 with q8 K/V and generated answer `42` (two tokens).
  Raw response SHA256:
  `93de7d956e5b1eaf4b640496a8de3a27187785ed8b0826e44002b64412effdb8`.
- Disconnecting a live stream produced curl28 with 7,123 SSE bytes, and the
  same native slot0 changed from busy to idle.
- Stopping only the owned B550 worker made a real reconnect fail and the next
  coordinator request fail closed (curl52, native SIGABRT6, core limit0).
- B550 preserved 16 positive GRAPH_COMPUTE records (12/29 nodes) and positive
  buffers; its log SHA256 is
  `4b1e6d2d359477423c7b2c595727165663b34d2aca67203a888a1ad63502cbd3`.
  Lead log SHA256:
  `9373c2fbffe90499284251222a52b5eec954e7c4380d2ba953f1b96a287d8381`.

The small B550 budget was a finite, model-specific proof after source/allocation
inspection; canonical defaults and the 12 GiB build-admission floor did not
change. The one-layer bound included tensor cache pages, a bounded incoming
copy, hybrid state, and 256 MiB workspace. This is not an arbitrary production
workspace reduction or proof that every model fits that worker.

B550 initially rejected the RPC connection through firewalld. Root approved
only a 900-second runtime rich rule for the one lead source and existing RPC
port; no VPN ACL, broad reconciliation or public coordinator exposure changed.
The exact rule was removed after proof and verified absent from permanent
configuration. At 20:42:24 UTC all owned diagnostic workers/coordinator/monitor
were reaped and neither host retained a diagnostic RPC/OpenAI listener.
Root-owned evidence remains under `/var/tmp/mios-native-cpu-proof` on both nodes.

## Current source and remaining work

The corrected v5 candidate passed 21/21 native tests and static musl build in
the actual admitted SDK. It uses actual `--fit off`, no prompt-cache RAM, actual
GGUF tool-safe quantization, per-layer GQA/tensor placement, CPU cache-page
accounting, and per-peer host reserve. Evidence requires privileged ownership,
protected canonical paths and positive graph nodes; no caller-written flags or
matching hashes alone can activate the route. Ordinary availability changes do
not change an otherwise identical reservation digest.

The resource-only SDK guard now permits concurrent jobs in private source/output
roots. Only custom global build flock calls were removed; canonical 12,288 MiB
physical admission, actual builder/image identity, cgroup and disk checks remain.
Historic lock state and another job's running flock were never deleted/killed.

The exact official CUDA713/b12888 image was pulled by immutable digest and
physically enumerated RTX4090, with GPU memory unchanged after the isolated
probe. Actual RPC use is absent in that stock image. A matching source713 dynamic
RPC plugin and worker compiled; initial ABI loading correctly failed because
Fedora GCC16 emitted GLIBC_ABI_GNU2_TLS unavailable in Ubuntu2.39. A separate
explicit GNU-TLS-dialect compiler cohort is being tested. Neither plugin cohort
has been installed in a production image or service, and no GPU-RPC compute is
claimed yet.

Remaining work is operational and concrete:

1. Complete final native projections/scaffold/check receipts and seal reviewed
   source for parent integration. Do not deploy the older v3 binary.
2. Prove a matched CUDA RPC plugin/worker in its exact immutable image before
   image catalog/producer integration or actual GPU distribution.
3. Install the reviewed canonical artifacts/units through all image/install
   paths and collect fresh current-session proof before enabling a durable route.
   The completed finite proof was reaped; its old PIDs are not a current lease.
4. Close the global consumption gap: all nodes need the same admitted lead route,
   not independent coordinators that oversubscribe workers. Root proposed raw
   receipt bytes signed with the existing SSH host key (never export/read private
   key), public key pinned through trusted provisioning, TTL/process/model/plan/
   node bindings, and an existing `/v1/cluster/health` metadata field. That data
   signature is distinct from HTTP authentication; it is not implemented yet.
5. X570 has equal priority but its current WSL/Windows resource and native
   accelerator facts must be independently admitted; no GPU proof is inferred
   from the node name or other hosts' receipts.

The OCI CPU producer image itself has not yet been built. Full images, global
route rollout, durable signed receipt transport and GPU-RPC proof remain pending.

## Signed sharing takeover, 2026-12-03

New source is unsealed in this same worktree. It adds native SSHSIG verification,
a protected stable cohort binding, fresh dynamic process/session leases, a
non-secret existing cluster-health carrier, and a failclosed Python consumer.
`native_sharing.rs` is a child of `distributed_inference.rs`; main.rs is untouched.
The UI owner confirmed disjoint ownership of the lane resolver and cluster health.

The isolated source/target are now
`/var/tmp/mios-native-builder/source/mios-native-sharing` and
`/var/tmp/mios-native-builder/build/mios-native-sharing-target`, inside the real
MiOS-DEV UID1000 SDK. V2 passed 24/24 native tests, including actual ssh-keygen
positive/tamper controls, and built static musl mios-gen, mios-unit-gen and
mios-bake-plan. Receipt: `build/mios-native-sharing-v2-build.log`. Five Python
transport/failclosed/oversize/cache and scheduler-TOML-capacity tests pass locally.
The latter fixes the observed idle lane falsely reporting seven active requests
when its TOML capacity was three and the general agent capacity was ten.

V2 still had the bootstrap/session proof conflation and MUST NOT be deployed.
Later local source separates protected historical failclosed cohort certification
from current process evidence. It adds lifecycle tests for a reaped historical
session followed by new admitted sessions, preserved approved plan configuration,
changed artifact/plan/model/signer/unsigned process controls, expired leases, and
required advancing current graph witnesses. It also adds root pre-start worker
fact refresh so legitimate service restarts do not require stale facts or manual
repinning on all consumers. These later Rust changes have NOT yet passed the real
SDK and are not sealed.

The attempted V3 upload/inspection hit real lead transport timeouts. Root imposed
a hold on new lead probes/uploads/retries. Preserve any existing remote archive,
job and log before resuming. The local V3 archive predates the latest restart and
pre-start fixes; do not mistake it for the final local source. No new production
worker, listener, firewall rule, shared lease or inference route has been created.

The existing GNU TLS-dialect CUDA cohort passed actual pinned713 image ldd-r,
RPC loader, RPC option, RTX4090 enumeration and worker help. Receipt:
`/var/tmp/mios-native-builder/build/rpc-plugin713-gnu-abi.json`. That is ABI/loader
proof only. No CUDA-plus-remote compute is claimed.

The native relay participant is `mesh-inference`, slot4. Both the original
peer's message and root's joint coordination snapshot were read/ACKed, and direct
ownership/status was replied to the peer. Root retains coordinator/publication.
Independently observed after the peer's label repair: lead heavy PID1455473 and
CPU PID1455408 active with zero restarts, models directory `container_ro_file_t`,
and the two exact local rules for the directory and top-level `[^/]+\.gguf`.
Those independent engines are not the admitted shared pool.

Resume after root releases the transport hold: inspect existing V3 log/job/archive
without duplicating, stage the final local source into this isolated SDK source,
run rustfmt and the lifecycle native suite plus Python transport tests, build and
project all native outputs, retrieve exact formatted source/artifacts, and submit
an exact bounded three-frontdoor runtime plan. Keep consumers disabled until the
actual signed lease/current-worker proof and all three frontdoors are verified.

## Source qualification sealed for integration (supersedes unbuilt notes above)

The final isolated sharing V7 candidate passed 28/28 native distributed tests,
including real SSHSIG newly signed restart admission and unsigned tampering,
wrong signer/model/plan/session, stale/future/overlong lease, reaped historical
cohort versus new current sessions, dead/unchanged graph evidence, old boot and
reused PID/service-invocation journal replay, and actual model tool/context/
concurrent-response qualification controls. Seven Python consumer/scheduler
controls passed in the same real UID1000 MiOS-DEV SDK. The unchanged typed unit
projection controls passed2/2 and tailnet firewall controls15/15 in V4.

All three candidates built as static musl ELF executables with no interpreter.
The source remains based on1512/db3, so these are FOCUSED CANDIDATES ONLY. The
canonical generator must be built from the final published combined integration
source; installing this candidate as canonical would discard newer native hooks.

| Candidate | SHA256 | Bytes |
| --- | --- | --- |
| mios-gen | `9ee5ef647338896a227dad447597933a2c538c8d04f1bfcaf4009a0f64ef3d53` |19024576|
| mios-unit-gen | `898a031bbc75fe390a1b868b0f6b0570be3458a984b529db523d31706149dbe4` |2990208|
| mios-bake-plan | `b3af28540c946378afae8a2ea0e2c74edd0ac2036e52f16f54b55d8b4483a4c6` |5871400|

Artifacts remain beneath the owned SDK private target named above. Final source,
source-file hashes, generated units/globals/bake outputs and build receipts are in
`/var/tmp/mios-native-builder/build/mios-native-sharing-v7-export.tar.gz`, SHA256
`bccd75190c0482219f89e22834d8044d81a2140d3cb10498fa1d584c3ab6d542`.
The earlier V6 export also contains the focused projection receipts and honest
failed full-sync attempt. Native ports/globals checks pass, all290/290 shipped
systemd units are faithful with zero drift, and bake generation/check passes.
The bake check exposed obsolete active firstboot tokens for retired primary
engines and the unbound first-start IDE; the narrow SSOT fix removes only those
active tokens while preserving legacy configuration and its explanations.

Full `tools/sync-generated.sh` stopped correctly at preflight because the private
focused target lacks unrelated catalog tool `mios-size-ceiling`. The SDK source is
a real non-Git source snapshot, so `tools/ci-suites.py --check` cannot enumerate
tracked files there; it passes in the actual worktree after registering the new
files. The full combined-source generation/standing gates remain the publisher's
required pre-push gate, not a claimed result of this focused SDK build.

`route_primary=false` is the vendor default. The700M cohort can qualify durable
INTERNAL explicit shared-engine transport; it cannot replace the public
`mios-ai` tool brain based on hello evidence. Automatic primary routing requires a
protected qualification hash pinned in both the exact model cohort certificate
and stable binding. The native parser requires the correct model's generated
OpenAI tool call with nonce, actual context-slot log, and overlapping successfully
completed requests. Consumers also enforce qualification when a cached transport
lease encounters a primary flag change. Explicit shared-engine failures never
pick an independent model alternative.

No production native worker, coordinator, firewall rule, shared lease, model
forwarding entry, primary-route change or canonical native-binary installation
was made in this takeover. The earlier real B550+lead CPU proof remains historical
certification only. Current signed2worker production admission is NOT yet proven
on live hosts. GPU+remote compute, canonical Granite4.1:8b tool qualification and
fully featured global primary routing remain the next gated milestone. The
matched CUDA713 GNU-TLS loader/ABI proof remains separate; do not mix it with an
unrelated primary CUDA image or claim native GPU distribution from it.

X570 has since restarted. All earlier guest boot/PID/session/memory facts are
invalid. Use `/workspace/scratch/mios-fleet-recovery/mios-x570-fresh-native-inventory.json`
for the newly collected baseline and independently recheck before admission.
It remains consumer-only; its Windows-owned tailnet is not another Linux peer.
Root owns publication, combined-source native build and exact live review.
The concrete draft is `/workspace/scratch/mios-fleet-recovery/mios-native-production-plan.md`.
