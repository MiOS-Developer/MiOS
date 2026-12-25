<!-- AI-hint: Canonical L0-L3 architecture design specification for MiOS as a distributed Linux resource fabric (local, localhost, remote), covering CephFS vs fenced RBD locality, gateway vs OSD locality, K3s rescheduling vs Pacemaker VM/session migration, Q12 local-compute + storage-toward-session placement, pressure-aware remote I/O offload, per-account graftable sessions, ADR-0017/0018/0031/0033 reconciliations, and phased 3-blade to 5-blade adoption. -->
<!-- AI-related: docs/design/mios-field-hypervisor.md, usr/share/doc/mios/manual/sovereign-hypervisor.md, usr/share/doc/mios/adr/0016-blade-node-topology.md, usr/share/doc/mios/adr/0017-blade-workload-mobility.md, usr/share/doc/mios/adr/0018-shutdown-diff-snapshotting-and-boot-cycle-accrual.md, usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md, usr/share/doc/mios/adr/0033-one-password-second-factor-and-trusted-keys.md, usr/share/doc/mios/manual/ch24-cephfs-local-storage-cluster.md, usr/share/doc/mios/manual/ch66-v5-authority-inversion-and-cephfs-tiering.md, usr/share/doc/mios/manual/ch73-cephfs-user-subvolumes.md, usr/share/doc/mios/concepts/aios-engineering-blueprint.md, usr/share/doc/mios/concepts/architecture.md, ROADMAP.md -->

# MiOS Distributed Resource Fabric & Graftable Sessions (L0–L3 Design Specification)

- **Status:** Proposed design specification (source-only; no live cluster or host changes implied).
- **Scope:** Extends and reconciles [mios-field-hypervisor.md](mios-field-hypervisor.md), [sovereign-hypervisor.md](../../usr/share/doc/mios/manual/sovereign-hypervisor.md), [ADR-0016](../../usr/share/doc/mios/adr/0016-blade-node-topology.md), [ADR-0017](../../usr/share/doc/mios/adr/0017-blade-workload-mobility.md), [ADR-0018](../../usr/share/doc/mios/adr/0018-shutdown-diff-snapshotting-and-boot-cycle-accrual.md), [ADR-0031](../../usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md), [ADR-0033](../../usr/share/doc/mios/adr/0033-one-password-second-factor-and-trusted-keys.md), and Manual Chapters [24](../../usr/share/doc/mios/manual/ch24-cephfs-local-storage-cluster.md), [66](../../usr/share/doc/mios/manual/ch66-v5-authority-inversion-and-cephfs-tiering.md), and [73](../../usr/share/doc/mios/manual/ch73-cephfs-user-subvolumes.md).
- **Non-claim rule:** This document strictly distinguishes **currently deployed** capabilities from **target design** phases. Nothing in this specification asserts that unbuilt placement, migration, or grafting features are live on current nodes.

---

## 1. Core Thesis & Canonical Layer Model (L0–L3)

**MiOS is a Linux distribution for utilizing other machines — whether local, localhost, or remote — through one uniform, immutable, SSOT-driven operating surface.**

The four canonical layers from [mios-field-hypervisor.md](mios-field-hypervisor.md) remain unchanged:

| Layer | Role | Owns | Must Never Claim |
|---|---|---|---|
| **L0 (Hardware / Blade)** | Bare-metal Blade: access point, router, mesh member, storage/GPU host, resource fabric. | NICs, radios, TPM, signed UKI boot chain, dGPUs, NVMe/OSD block devices, WireGuard/Tailscale mesh. | Hosted guest workloads never own L0 radios or AP roles (Invariant 5). |
| **L1 (Admin Hypervisor)** | MiOS-Metal (deployed by MiOS-Field / SystemRescue). | IOMMU/VFIO, NUMA, libvirt/KVM, `swtpm`, IVSHMEM (`/dev/kvmfr0`), admin tmux TUI. | No interactive user desktop sessions. |
| **L2 (Sibling VMs & Nested Containers)** | Graphical seat VM (`mios`), Windows gaming VM (`mios-xbox`), nested systemd MiOS containers. | User Wayland/Hyprland seat, Looking Glass client, local/remote app surfaces, CDI GPU sharing. | Direct host PF driver fractioning (`mdevctl`/SR-IOV without opt-in). |
| **L3 (Workloads & Services)** | K-class K3s Deployments/Services (ADR-0031), B-class per-Blade units, S-class elected singletons, Quadlets. | Stateless APIs, AI inference lanes, Portal, Forgejo, pgvector, Tailscale Services (`svc:`). | Dual-running the same service as both Quadlet and K3s workload on one node. |

**Binding plane boundaries carried forward without change:**
- **Two non-routed meshes (`mios-field-hypervisor.md` §3):** Admin Mesh (`[management_mesh]` `wg-ipkvm`, L1 hosts + IP-KVMs + admin workstations only) and Blade Mesh (L2 VMs, services, user devices over Headscale/Tailscale) are never routed to each other.
- **L3 cutover rule (`ADR-0031` §7 & `mios-field-hypervisor.md` §1 item 7):** Once cut over, K-class stateless services run as multi-replica (`>=2`) K3s Deployments with their host Quadlet disabled; only B-class, S-class, and pre-cutover Quadlets remain single-live-instance across L2/fleet. No service runs as both Quadlet and K3s workload on one node.
- **Host-plane Ceph (`ADR-0031` Rationale & `ch24`):** Ceph MON/OSD/MDS daemons are L0/B-class Blade services (`ceph.target` / `cephadm`, `task_933`), never guest-plane Rook-Ceph inside K3s (Invariant 5).

---

## 2. Storage Locality: CephFS vs Fenced RBD & Gateway vs Data Locality

### 2.1 Explicit Distinction: Gateway Relocation vs Actual OSD/Data Locality
- **Gateway relocation** (moving a Tailscale `svc:` ProxyGroup pod, K3s Service endpoint, or reverse proxy from Blade A to Blade B) changes only the network ingress hop. **It does NOT move Ceph placement groups (PGs), primary OSDs, or underlying data blocks.**
- **Actual OSD/data locality** is governed by Ceph CRUSH rules, PG primary affinity, and local NVMe tiering (`ch66`). Any scheduler or operator UI must report `gateway_node` and `primary_data_node` separately and never claim that moving a gateway makes data local.

### 2.2 Storage Primitives by Workload Class
| Workload | Required Primitive | Fencing & Concurrency | Prohibited Pattern |
|---|---|---|---|
| Shared user homes, XDG dirs, AI model pools, shared workspace artifacts | **CephFS** (per-user `fscrypt` subvolumes via `mios-user-cephfs`, `ch73`; `ceph.quota.max_bytes`) | POSIX multi-client via Ceph MDS caps & client eviction | Unencrypted shared mounts for multi-tenant UIDs `< 1000` |
| VM root/data disks (`mios`, `mios-xbox`) & single-writer databases | **Exclusive / fenced RBD** (`rbd` exclusive-lock + Ceph CSI blocklist fencing) | Single active writer; stale client blocklisted before re-attach | **Multi-writer iSCSI or unclustered block filesystems (ext4/XFS/NTFS mounted RW on 2+ hosts)** |
| High-IOPS transient scratch (`/var/tmp/mios`, inference KV/slots) | **Local NVMe fast tier** (`ch66`) | Node-local ephemeral; never assumed durable across Blades | Putting high-churn scratch on network RAID or `/` root |

---

## 3. Compute Placement, Pressure Offload & Migration Semantics

### 3.1 Explicit Distinction: Kubernetes Rescheduling vs Verified VM/Session Migration
- **Kubernetes Pod rescheduling** (K-class stateless Deployments under K3s, ADR-0031) terminates a Pod on a pressured/failed node and starts a replacement Pod on a healthy node using soft hostname spread, PDBs, and non-preempting `PriorityClass` (`value: 0`, `preemptionPolicy: Never`). It does **not** preserve in-memory process state.
  - **Voluntary eviction / PDB vs kubelet node-pressure eviction:** PodDisruptionBudgets (PDBs) protect **only** against voluntary disruptions (drains, upgrades, voluntary evictions). **PDBs do NOT protect against kubelet node-pressure eviction** (`MemoryPressure`, `DiskPressure`, `PIDPressure`).
- **Verified VM/session live migration** (L2 libvirt domains owned by `Pacemaker + Corosync` `VirtualDomain allow-migrate` per [ADR-0017 §1](../../usr/share/doc/mios/adr/0017-blade-workload-mobility.md); KubeVirt was explicitly rejected by ADR-0017 §1 and is not a target scheduler unless a future accepted ADR amends ADR-0017) requires compatible CPU feature sets, shared fenced RBD storage, pre-copy/post-copy memory transfer over the mesh, and post-migration health verification. It is **never** conflated with Pod rescheduling.

### 3.2 Local-First Compute, Storage-Toward-Session Locality & Hybrid Remote-to-Local Placement
1. **Prefer local compute and move storage toward the active session (Q12 — supersedes earlier "compute follows data"):** Dynamic capacity/latency placement keeps interactive compute local to the active seat by default and relocates storage locality toward the active session when proven seamless (space, latency, physical I/O queue pressure, auth, fencing, rollback; Q32–Q33). Remote compute is fallback or explicit operator choice, and gateway relocation alone never satisfies data locality (§2.1).
2. **Remote I/O offload under pressure:** When a Blade exceeds safe memory, disk (`DiskPressure`), or I/O latency thresholds (enforced via systemd/cgroup v2 `io.weight`/`io.max` and `MemoryHigh`/`MemoryMax`), new or spillable workloads offload to a peer Blade over the WireGuard/Tailscale mesh while reading shared CephFS/RBD data remotely.
   - **Filesystem free bytes/inodes vs physical backend I/O queue:** Kubelet `DiskPressure` tracks free bytes and inodes on the **actual kubelet root/imagefs filesystem** (`/` or `/var`), which is distinct from **physical backend I/O queue depth and latency** (for example, an X570 iSCSI/network target backed by `mios-b550` still loads `mios-b550`'s physical disk/I/O queue even when the client node's own filesystem has ample free space).
3. **Hybrid remote-to-local migration & asymmetric anti-flap (`ADR-0017` §§3–4):** Failover retries local-first; once local pressure clears and local storage/cache warms, workloads may migrate back locally only on explicit policy or operator consent, using asymmetric dwell thresholds (fast absorb, slow release) so noisy metrics never trigger thrashing.
4. **Fail-closed telemetry:** Stale or missing node/OSD/pressure metrics freeze automatic migration/offload (`no blind placement`).

---

## 4. Per-Account Graftable Sessions & Location-Indifferent UX

### 4.1 Identity, Dock & HUD Continuity
- Every authenticated user (`UID >= 1000`, native Linux keyring + Tailscale/SSH/OIDC identity — **never shared password tokens**) owns a per-account session registry, dock/pin layout, app inventory, and top-bar HUD state stored in their encrypted CephFS subvolume / SSOT user layer.
- Signing into any Blade restores the user's dock, pins, HUD, and active session inventory across the fleet.

### 4.2 Remote App Discovery, Grafting & Anti-Duplication
- **Discovery & attachment:** If an app instance (e.g., Discord) is already running under the user's account on Blade A when the user signs in on Blade B, the session registry discovers the live instance and attaches to it remotely rather than spawning a duplicate instance.
- **Explicit distinction — App Window Stream vs Live Process Migration:**
  - **App window stream (default):** The process stays on Blade A while its window/audio/input stream to Blade B via Wayland/PipeWire/FreeRDP/Looking Glass, integrated seamlessly into Blade B's tiling, fullscreen, dock, and HUD.
  - **Local relaunch / live migration (explicit consent only):** Closing on Blade A and relaunching locally on Blade B (or live-migrating a VM) happens **only** on explicit user action/consent.
- **Location-indifferent surface with optional diagnostics:** Local, localhost, and remote windows behave identically in Hyprland tiling, fullscreen, dock, and HUD; an optional HUD indicator exposes host name, transport, and RTT latency on demand.

---

## 5. Admission, Fairness, Fencing, Security & Recovery

- **Admission & Fairness:** Global slot/memory/IOPS/network admission enforces per-tenant quotas (`ceph.quota.max_bytes`, cgroup v2 `io.max`, `MemoryMax`) so one heavy build or backup cannot starve `k3s` etcd (`p99 WAL fsync < 10 ms`, ADR-0031) or interactive desktop frames.
- **Quorum & Fencing:** Embedded etcd requires 1 or 3+ odd servers across distinct physical Blades (never a 2-server resting state); Ceph MON/OSD quorum and RBD client blocklisting prevent split-brain writes on partition or crash.
- **Security Boundaries:** No shared credentials, no raw ADB/socket exposure, no `fapolicyd`/SELinux/USBGuard bypasses, root-owned `0644`/`0755` `O_NOFOLLOW` control-plane manifests.
- **Recovery:** Stale claims without receipts route to authenticated recovery (`claim_without_receipt`), never blind replay.

---

## 6. Phased Adoption: Current 3-Node Fleet vs Aspirational 5-Blade L0 Mesh

| Phase | Topology | Concrete Scope & Verification Gate |
|---|---|---|
| **Phase 0 (Current Deployed)** | 3 active nodes (`mios-b550` desktop/voter, `mios-ps5` voter/KVM, `mios-x570` WSL2 builder; `mios-x870e`/`mios-cloud` offline) | K3s cluster active; pressure-aware K-class placement in source review; CephFS/RBD/grafting **not yet deployed** fleet-wide. |
| **Phase 1 (Near-Term 3-Node)** | Same 3 nodes, stabilizing storage & K-class failover | Land pressure-aware K3s placement & multi-run fleet launcher; verify stateless K-class failover, cgroup v2 I/O bounds, and read-only session registry discovery. |
| **Phase 2 (3-Blade L0 Quorum)** | 3 bare-metal L0 Blades with NVMe OSDs | Full 3-MON/3-OSD Ceph cluster (CephFS + fenced RBD), 3-server embedded etcd across 3 physical Blades, per-user encrypted CephFS subvolumes (`ch73`), Wayland/PipeWire/FreeRDP app window streaming. |
| **Phase 3 (Aspirational 5-Blade L0 Mesh)** | 5 bare-metal L0 Blades (each an AP + mesh router + resource fabric) | Full hybrid remote-to-local migratory placement, data-local compute scheduling, verified L2 VM live migration over fenced RBD, and location-indifferent per-account graftable sessions across all 5 Blades. |

---

## 7. Primary Upstream References & Reviewed Canonical Docs

- **MiOS Canonical Docs Reviewed:** `docs/design/mios-field-hypervisor.md`, `usr/share/doc/mios/manual/sovereign-hypervisor.md`, `usr/share/doc/mios/adr/0016-blade-node-topology.md`, `usr/share/doc/mios/adr/0017-blade-workload-mobility.md`, `usr/share/doc/mios/adr/0018-shutdown-diff-snapshotting-and-boot-cycle-accrual.md`, `usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md`, `usr/share/doc/mios/adr/0033-one-password-second-factor-and-trusted-keys.md`, `usr/share/doc/mios/manual/ch24-cephfs-local-storage-cluster.md`, `usr/share/doc/mios/manual/ch66-v5-authority-inversion-and-cephfs-tiering.md`, `usr/share/doc/mios/manual/ch73-cephfs-user-subvolumes.md`, `usr/share/doc/mios/concepts/aios-engineering-blueprint.md`, `usr/share/doc/mios/concepts/architecture.md`, `ROADMAP.md`.
- **Upstream Open-Source Standards Referenced:** Ceph (CephFS MDS/subvolumes/quotas, CRUSH placement, RBD exclusive-lock & blocklisting; host-plane `cephadm` per `ch24`/`ADR-0031`), Kubernetes / K3s (embedded etcd, TopologySpreadConstraints, PriorityClass `preemptionPolicy: Never`, CSI), libvirt + Pacemaker/Corosync (`VirtualDomain allow-migrate` per `ADR-0017` §1; KubeVirt cited in §8.6 as external prior art only), Linux systemd / cgroup v2 (`io.weight`, `io.max`, `MemoryHigh`/`MemoryMax`), Wayland / PipeWire / FreeRDP / Looking Glass.

---

## 8. Consolidated Owner Interview Decisions (25 December 2026 — Q1–Q50)

> Provenance (ephemeral review-host transcript, not a tracked repo path): `/var/tmp/mios-fabric-review.G0pj6Wx1/requirements.md` (SHA-256 `2d87f9d59e3d31c3616c42069cd1c86f690c2a3b9e704fe5f09a299feb9b1731`). Review-only draft until operator approves the merged specification.

### 8.1 Dock as Suitcase, Desktop as Canvas & Session Lifecycle (Q1–Q11)
1. **Minimized state preserved (Q1):** Account-owned dock acts as a portable suitcase (tools, apps, sessions, HUD). Apps minimized on Blade A remain minimized in the dock on Blade B until explicitly unminimized/grafted.
2. **Visible windows follow as remote views by default (Q2):** Signing into another Blade surfaces visible apps as remote views with prior layout while processes remain on their original host; no silent process migration or kill.
3. **Offline host recovery (Q3):** Retains a reconnectable dock placeholder and offers explicit local relaunch without claiming the remote process stopped or silently duplicating single-writer apps.
4. **Concurrent shared views & ordered input (Q4–Q5):** One running app may project to multiple canvases with equal state and simultaneous authorized keyboard/pointer input using deterministic ordered event handling and per-view device identity (not yet implemented in current desktop stack). HUD lists active logins with remote logout controls.
5. **Account isolation & invited nested sessions (Q6):** Same authenticated account only by default. Invited local/nested users authenticate with their own distinct credentials against the shared account auth DB (PiP or side-by-side tile); no owner credential sharing.
6. **Remote logout & headless background lifetime (Q7–Q9):** Remote logout detaches the canvas and revokes its input/auth lease while minimizing its apps into the dock; apps remain headlessly available until explicitly closed, with **per-account idle suspension** (not a global all-user toggle).
7. **Explicit relocation & background exceptions (Q10–Q11):** UI exposes both validated live migration and graceful remote-close/local-reopen by capability. Active downloads continue when detached; active calls hang up on no-canvas/logout (not on mere minimization while attached).

### 8.2 Storage Locality, Snapshots, Private Containers & Interim VAULT-0 (Q12–Q20, Q32–Q43)
- **Placement preference (Q12 — supersedes earlier "compute follows data"):** Dynamic capacity/latency placement that **prefers moving storage toward the active session and keeping compute local by default**; remote compute is fallback or explicit choice. Gateway relocation alone never satisfies locality.
- **Writable per-account snapshot/overlay & checkpoints (Q13–Q17):** Account-scoped writable overlay separated from immutable OS; clean shutdown diff + periodic `miosd` checkpoints. Git-equals-root applies to immutable system provenance, while automatic merge conflicts preserve **both versions** for explicit owner merge commit (never silent last-writer-wins; aligns with [ADR-0017 §5](../../usr/share/doc/mios/adr/0017-blade-workload-mobility.md) `config_kv` conflict-as-error). Reconciles with [ADR-0018](../../usr/share/doc/mios/adr/0018-shutdown-diff-snapshotting-and-boot-cycle-accrual.md) (`WS-DIFFCYCLE`): `mios-diff-snapshot` keeps its `<=3s` pre-poweroff metadata/git diff bound, separate from the `<30s` full account-overlay/session checkpoint SLO (Q25).
- **Encrypted portable private container & ARM/mobile target (Q18–Q20):** Private account data lives in an encrypted container separate from system Git, carried/bound with the user's mobile/ARM device (distinguishing native/VM-capable devices vs iOS/Android remote clients).
- **Relocation consent & degraded visibility (Q32–Q33):** Auto-relocate storage only when proven seamless (space, latency, queue pressure, auth, fencing, rollback); otherwise keep running over remote storage, visibly mark degraded service, and offer explicit migration.
- **CPU & disk I/O isolation (Q34–Q36):** Graphical desktop lives on isolated CPU cores per user, scaling by hardware topology; protected desktop disk I/O budget enforced now (physical queue accounting, per-workload QoS, voter latency monitoring).
- **Roadmap continuity & interim `VAULT-0` phasing (Q38–Q43):** Supplement existing tasks rather than creating a parallel roadmap. Use existing `VAULT-0` (RAID0 — **non-redundant**, risk explicitly surfaced; future distributed storage requires redundant user containers) to offload blade root disks safely. Per-blade single-writer volume with isolated worker worktrees + shared immutable artifact cache remains **provisional** pending review.

### 8.3 Physical Authority Key, Panic Mode, Transit Security & Peripheral Permissions (Q21–Q31, Q44–Q49)
- **Mobile + USB-C Field bootstrap & physical key removal (Q21–Q26, Q28 — reconciles [ADR-0033](../../usr/share/doc/mios/adr/0033-one-password-second-factor-and-trusted-keys.md) D4–D8):** Phone + USB-C key act as Field bootstrap and per-user local authority. **ADR-0033 D5 amendment:** key removal shuts down the host **only** on a verified single-user node; on shared/multi-user L0 blades it locks only the affected user's sessions/data everywhere across the mesh via an authenticated revocation epoch (shared L0/other users continue). Snapshot SLO `<30s`; **Panic Mode** (off by default, explicitly tested) reverts to last durable state if the 30s countdown expires, whereas ordinary shutdown completes graceful snapshot/migration. All [ADR-0033 D6](../../usr/share/doc/mios/adr/0033-one-password-second-factor-and-trusted-keys.md) lockout-safety invariants remain binding (`mode = "off"` vendor default, dry-run first, D6.6 NanoKVM/SSH always open, D6.7 shutdown guard fails open).
- **Shared-blade multi-seat & transit encryption (Q23, Q27, Q29):** One user may hold local KVM/terminal authority while others use remote sessions/casting/RDP or separately assigned GPUs. Private user data stays **encrypted in transit** even on approved local links; fastest approved local transport applies only to authenticated, digest/signature-verified non-sensitive artifacts.
- **Offline HUD liveness (Q31):** Always render last-known dock/HUD state while retrying; grey out unavailable items (with accessible non-color status + staleness timestamp) and show confirmed live items in color.
- **Mesh-wide peripheral permissions & audit (Q44–Q49):** Remote apps may access current-blade or approved mesh-wide mic/camera/controller/USB peripherals gated by **per-user, per-app, per-device** permissions. Managed via a HUD quick-settings tile opening a full settings page with **full timestamped grant/revoke/access history** and separate owner vs audited administrator views (never capturing private content/secrets).

### 8.4 Explicit Open Points (Deferred — Do Not Silently Decide)
- Multiple physical authority keys per account, rotation/revocation epoch, and mobile-loss recovery (Q20, Q21, Q30).
- Periodic checkpoint cadence, retention, and conflict policy details (Q15).
- Media playback and active build idle-suspension exceptions (Q11).
- Network-overlay QoS policy (interactive vs bulk/storage/image traffic) (Q37).
- Final VAULT volume granularity (per-blade single-writer volume vs selective per-workload PVC) (Q43).
- Peripheral grant retention / remembered-grant expiry and admin Panic Mode enforcement (Q26, Q45, Q48).

### 8.5 Three Parallel Acceptance Gates & Task Anchors (Q50)
1. **Build Collisions (`#3530`, `#3557`, `#3524`, `#3547`, `#3544`, `#3554`):** Candidate patch (ephemeral review-host path, not a tracked repo file: `/tmp/mios-build-collision-review.PVORPzxU/build-workspace-admission.patch`, SHA-256 `efa42d9f36d4b0d3b110e470162fe9dcb32c4ba4f882d7e18ef57679b541c4d5`, base `c081fd23`, `11/11` tests, not landed) covers local workspace lock + private context; follow-up requires shared tags, atomic CAS publication, global array writer lease, and resource gate.
2. **Safe Blade Disk Reclamation (`WS-DURA` / `WS-MINI` `task_933`; historical storage refs `#88` [`in_progress`, `STRG-05` CephFS cache/readahead tuning] & `#90` [`completed`, `STRG-07` `mios-xdg-cephfs.sh`] — track live B550 reclamation under a dedicated storage-reclamation task rather than overloading completed `#90`):** B550 root `97%` (`26 GiB` free), VAULT `3.3 TiB` free (shared with X570 iSCSI and live IDE). Archive only verified inactive candidates (e.g., `/var/tmp/container_images_storage3117317250/1`, `/var/tmp/container_images_oci2056189124`) after sustained PSI `full avg10<2 avg60<5` and both voters/transport healthy, using bounded staged copy + digest/readback before deletion. Target `<90%` root and `>75 GiB` free.
3. **Portable Sessions (`#2736`, `#2737`):** `7/7` synthetic contract tests exist; fix `restore_windows` no-op (`usr/libexec/mios/user/session_migrate.py:172`) and cross-node `migrate_session` missing destination receipt (`usr/libexec/mios/user/session_migrate.py:305`) in source first, then run a 2-blade isolated canary proving real authenticated transport, frames, dual input, live original app, explicit relaunch/migration, revocation, and restore.

### 8.6 Upstream & Industry Research References
- Git linked worktrees: `https://git-scm.com/docs/git-worktree` · BuildKit cache export scopes: `https://docs.docker.com/build/cache/backends` · OCI descriptor digest identity: `https://github.com/opencontainers/image-spec/blob/main/descriptor.md`
- Coder per-workspace CSI pattern & DekaBank case: `https://coder.com/docs/install/plan/sizing`, `https://registry.coder.com/templates/coder/kubernetes`, `https://coder.com/success-stories/dekabank`
- CephFS I/O path, quotas, RBD exclusive locks/live migration, msgr2 encryption, and upstream Ceph-CSI snapshot semantics (Rook cited as CSI/snapshot reference only — host-plane `cephadm` remains mandatory per `ADR-0031` Rationale & `ch24`): `https://docs.ceph.com/en/latest/cephfs/cephfs-io-path/`, `https://docs.ceph.com/en/latest/cephfs/quota/`, `https://docs.ceph.com/en/latest/rbd/rbd-exclusive-locks/`, `https://docs.ceph.com/en/latest/rbd/rbd-live-migration/`, `https://docs.ceph.com/en/latest/rados/configuration/msgr2/`, `https://www.rook.io/docs/rook/latest/Getting-Started/storage-architecture/`, `https://rook.io/docs/rook/latest/Storage-Configuration/Ceph-CSI/ceph-csi-snapshot/`
- Kubernetes RWO/RWOP, CSI topology, external KubeVirt live/volume migration prior art (`ADR-0017` §1 retains Pacemaker+Corosync for MiOS L2 VMs), Linux cgroup v2 PSI/`io.max`/`io.weight`, Tailscale DERP: `https://kubernetes.io/docs/concepts/storage/persistent-volumes/`, `https://kubernetes.io/docs/concepts/storage/storage-classes/`, `https://kubevirt.io/user-guide/compute/live_migration/`, `https://kubevirt.io/user-guide/storage/volume_migration/`, `https://docs.kernel.org/6.12/admin-guide/cgroup-v2.html`, `https://tailscale.com/docs/reference/derp-servers`
- Remote desktop & streaming: Apache Guacamole (`https://guacamole.apache.org/doc/gug/guacamole-architecture.html`), XDG RemoteDesktop (`https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html`), Wayland FAQ (`https://wayland.freedesktop.org/faq`), Azure RemoteApp (`https://learn.microsoft.com/en-us/azure/virtual-desktop/publish-applications-stream-remoteapp`), CERN/Selectel partial analogues (`https://ceph.io/en/news/blog/2018/evaluating-ceph-deployments-with-rook/`, `https://ceph.io/en/news/blog/2022/ceph-use-case-survey-2022/`).

### 8.7 Supplement Mapping to `ROADMAP.md` & `tasks.jsonl` (Q1–Q50)

| Decisions | Canonical Workstreams / ADRs | Task Anchors Supplemented |
|---|---|---|
| **Q1–Q11, Q31** (Dock suitcase, remote views, concurrent multi-canvas input, invited nested sessions, remote logout/idle, offline HUD) | `WS-MINI`, `WS-DOTFILES`, `ADR-0017`, `ADR-0033` D1 | `task_2736`, `task_2737` (Gate #3 canary after fixing `session_migrate.py:172,305`) |
| **Q12, Q32–Q37** (Local compute + storage-toward-session, seamless relocation consent, CPU/disk I/O isolation, voter WAL `<10ms`) | `WS-MINI`, `WS-SCHED`, `ADR-0017`, `ADR-0031` | `task_933`, `task_934` |
| **Q13–Q20, Q38–Q43** (Writable per-account overlay, `<=3s` shutdown diff vs `<30s` user checkpoint, preserve-both conflicts, encrypted portable container, interim non-redundant `VAULT-0`) | `WS-DIFFCYCLE`, `WS-DURA`, `WS-NODE-ANDROID`, `ADR-0018`, `ADR-0028`, `ch73` | `task_3211`–`task_3215`, `task_3238`, `task_933` (Gate #2 dedicated reclamation anchor; do not reuse completed `task_90`) |
| **Q21–Q30, Q44–Q49** (Physical authority key, `ADR-0033` D5 single-user vs shared-blade revocation, Panic Mode opt-in, multi-seat, transit encryption, mesh peripheral permissions & audit) | `ADR-0033` D4–D8, `WS-BLADE`, `WS-VFIO` | `task_2736`, `task_3246`, `task_475` |
| **Q50** (Three parallel acceptance gates) | `WS-BUILD` / `WS-CI` / `WS-DEPLOY`, `WS-DURA` / `WS-MINI`, `WS-USER` | Gate 1: `task_3524`, `task_3530`, `task_3544`, `task_3547`, `task_3554`, `task_3557`; Gate 2: `WS-DURA`/`task_933`; Gate 3: `task_2736`, `task_2737` |
