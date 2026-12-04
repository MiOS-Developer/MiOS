# Native heterogeneous inference continuation

Owner: mesh-inference. Worktree `/workspace/mios-native-heterogeneous`, based on
combined81a5a8e8e08d387f4c3f38b67bc053e67be59828. Sealed51ed remains clean and
retained as CPU transport provenance. This follow-up has verified SOURCE; no live
GPU/remote-worker/production-shared qualification is claimed.

Owned files: native_backends.rs, distributed_inference.rs, native_sharing.rs,
native README, this checkpoint and its .gitignore whitelist. No main.rs, SSOT
default, unit, preset or unrelated-owner source changed. Per-worker contracts are
protected provisioner evidence constrained by existing SSOT floors. Unknown or
incomplete backends never become CPU fallback.

Implemented existing native plan/worker/worker-session/serve/prepare, immutable
source/artifact/model certification and qualification, producer and SSHSIG
verifier paths for schema2 CPU/CUDA. Contracts bind per-worker artifact hashes,
immutable OCI/source/API and protected real GNU-TLS ABI receipt, physical GPU
UUID/driver, service/cgroup, split/cache mode and separate host RAM/VRAM budgets.
Current kernel PID/start/boot, service invocation, container and netns are checked.
Native CUDA free memory comes through actual RPC GET_DEVICE_MEMORY using the
pinned CPU controller (source713 common/arg.cpp1190 independently read); no extra
CUDA probe context or podman-exec helper is created. Driver memory independently
binds current PID to the exact physical UUID. Only current owned allocations are
added back; host RAM and VRAM cannot substitute for each other. GPU tensor-file
cache stays off, with Q8 KV enabled. Source713 exact f32 whole-layer placement
handles untied Granite input/output; unknown placement and unaligned cache rows
fail closed. Legacy CPU transport omits the optional schema2 fields.

The privileged ExecStartPre validates actual workers and writes fresh protected
facts. Unprivileged serve validates their stable cohort and consumes those facts;
it does not borrow root's SSH credentials or Podman context. The root producer
independently refreshes actual workers before/after its own two-token probe, and
requires each current worker's positive allocation and advanced native GRAPH
cursor. Container logs bind current container/boot/start, CPU logs PID/boot/unit
invocation. Local RPC requires the coordinator machine/boot/netns. Schema2 session
nonces are independently recomputed from signed kernel/container identity. Fresh
legitimate sessions survive restarts without repinning stable trust; changed
model/plan/artifact/OCI/resource reservations invalidate the old cohort.

Primary qualification requires configured parallel>=2, two completed overlapping
requests and a protected actual /slots capture showing at least2 distinct
simultaneously processing slots during that overlap, each preserving declared
per-slot context. Queued overlap/parallel1 cannot qualify native parallel compute.
Schema2 additionally requires an actual completed near-limit context request,
native context logs and nonce-bound OpenAI tool call.65536per-slot at parallel2
means131072total and doubled KV; single-slot caps cannot be reused or context
silently halved. route_primary=false remains vendor default.

Actual MiOS-DEV verification: real container2ab60dfce1173ee39c5855b5fe6eeb425b750482b8b2acfe2eeb80d99d4b1fb3,
UID1000, existing canonical guard, private source/target, two jobs and no custom
lock. Canonical12288MiB host RAM and25GB disk floors passed before each phase.
Final V3 actual rustfmt PASS,44 focused native tests PASS,605 full mios-gen tests
PASS with3 existing explicit controller/RPM ignores, static musl build PASS with
no warnings. Tests cover old CPU behavior, observed Granite geometry, extra CPU
layer/doubled context refusal, native-vs-driver memory, RAM/VRAM separation,
unsupported backend/API/artifact, current container/kernel/journal, historical
certificate/new-session lifecycle, old nonce/new container rejection, actual
SSHSIG test-key restart/tamper controls, simultaneous slots vsqueue/half-context,
unprivileged prepared-facts and native RPC memory parsing. Tests are not live proof.

Final binary16359304bytes SHA256
1e98c2a133872d34e6016c586406822ee1eec14bf800dafb874e1e50ec8e6f6b,
ELF64LE x86_64, no PT_INTERP. Focused proof artifact only: never overwrite a newer
canonical generator from this81-based lineage. Parent must integrate and build
from the final combined source with every other owner's hooks.

Host source `/var/tmp/mios-native-builder/source/mios-native-heterogeneous`;
target `/var/tmp/mios-native-builder/build/mios-native-heterogeneous-target`.
Final job `/var/tmp/mios-native-builder/build/mios-native-heterogeneous-v3-job.json`,
PID3166859 finished; V1 PID2835025 and V2 PID3019715 also finished before successive
updates. V1/V2 artifact copies and every job/log are retained; no job is pending.
Final export `/var/tmp/mios-native-builder/build/mios-native-heterogeneous-v3-export.tar.gz`,
5926495bytes SHA256
e2e9e9bd2b26726c1774d2f5473592926f9da0854306dfcc77b5c613dfd77178,
also retrieved under `/workspace/scratch/mios-fleet-recovery/`. It includes exact
formatted source, final artifact, all final phase logs, job/receipt and historical
geometry only. Original input archive SHA1d0f3205363514eabeb5e86a7e332d6b09d26817ef12f3a9987606c3ceae6660;
final corrective input SHAa57a43a94cedf3742a94be64b06578586b42ba486ff0058f16ac2b095d6d2cb6.

Runtime plan `/workspace/scratch/mios-fleet-recovery/mios-native-gpu-bounded-plan.md`
is a separately reviewed INITIAL TRANSPORT plan, not launch permission or parallel
qualification. Captured model/hash/geometry are recorded; pre94 resource and
latency observations are historical only. New10GiB host caps plus4GiB floor and
remaining active SDK16GiB growth need fresh JOINT admission, as does
min(nativeCUDAfree,NVMLfree)>=11776+1024MiB. No primary drain is approved.
Initial65536per-slot/parallel1 split1,40 assigns B550 CPU block0 and lead CUDA
remaining39blocks/output. CPU required753.65625MiB under768MiB cap; CUDA required
11595.4375MiB under monitored11776MiB VRAM budget, host cap2048MiB. These are
conservative bounded inputs, not measured runtime success. Real CUDA child cgroup,
normal enforcing CDI/mount metadata, producer oneshot sandbox and readable
protected historical evidence must pass actual runtime acceptance; do not relax
policy or fabricate metadata if a predicate fails.

No canonical binary, primary service, RPC worker/coordinator, firewall, model,
frontdoor route, shared timer/consumer or human session was changed by this lane.
No current production RPC pool or signed live-worker admission is qualified. All real
SSHSIG positives here use disposable TEST keys inside MiOS-DEV. The earlier real
700M two-machine CPU proof remains historical and separate. X570 has no owned
pending jobs/capabilities and stays consumer-only; Windows owns its mesh identity.
No lead calls occurred during the earlier role/shields incident hold. Never run
live root Python fixture tests; actual SDK UID1000 isolation remains mandatory.

Next: parent integrate the sealed source into current combined main, run normal
publication/standing gates and reviewed installation. Keep shared/primary routing
disabled until the separate actual native GPU+remote/model/context/parallel
certification and current root-signed producer→all3-consumer acceptance pass.
