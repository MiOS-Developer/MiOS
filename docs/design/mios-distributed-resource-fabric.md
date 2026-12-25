<!-- AI-hint: Canonical L0-L3 architecture design specification for MiOS as a distributed Linux resource fabric (local, localhost, remote), covering CephFS vs fenced RBD locality, gateway vs OSD locality, K3s rescheduling vs VM/session migration, pressure-aware remote I/O offload, per-account graftable sessions, and phased 3-blade to 5-blade adoption. -->
<!-- AI-related: docs/design/mios-field-hypervisor.md, usr/share/doc/mios/manual/sovereign-hypervisor.md, usr/share/doc/mios/adr/0016-blade-node-topology.md, usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md, usr/share/doc/mios/manual/ch24-cephfs-local-storage-cluster.md, usr/share/doc/mios/manual/ch66-v5-authority-inversion-and-cephfs-tiering.md, usr/share/doc/mios/manual/ch73-cephfs-user-subvolumes.md, ROADMAP.md -->

# MiOS Distributed Resource Fabric & Graftable Sessions (L0–L3 Design Specification)

- **Status:** Proposed design specification (source-only; no live cluster or host changes implied).
- **Scope:** Extends and reconciles [mios-field-hypervisor.md](mios-field-hypervisor.md), [sovereign-hypervisor.md](../../usr/share/doc/mios/manual/sovereign-hypervisor.md), [ADR-0016](../../usr/share/doc/mios/adr/0016-blade-node-topology.md), [ADR-0031](../../usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md), and Manual Chapters [24](../../usr/share/doc/mios/manual/ch24-cephfs-local-storage-cluster.md), [66](../../usr/share/doc/mios/manual/ch66-v5-authority-inversion-and-cephfs-tiering.md), and [73](../../usr/share/doc/mios/manual/ch73-cephfs-user-subvolumes.md).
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
- **Verified VM/session live migration** (L2 libvirt/KubeVirt domains) requires compatible CPU feature sets, shared fenced RBD storage, pre-copy/post-copy memory transfer over the mesh, and post-migration health verification. It is **never** conflated with Pod rescheduling.

### 3.2 Data-Local Compute & Hybrid Remote-to-Local Migratory Placement
1. **Prefer data-local compute:** Schedule stateful or I/O-heavy workloads on the Blade holding the primary OSD / local NVMe cache when CPU/RAM/IOPS headroom permits.
2. **Remote I/O offload under pressure:** When a Blade exceeds safe memory, disk (`DiskPressure`), or I/O latency thresholds (enforced via systemd/cgroup v2 `io.weight`/`io.max` and `MemoryHigh`/`MemoryMax`), new or spillable workloads offload to a peer Blade over the WireGuard/Tailscale mesh while reading shared CephFS/RBD data remotely.
   - **Filesystem free bytes/inodes vs physical backend I/O queue:** Kubelet `DiskPressure` tracks free bytes and inodes on the **actual kubelet root/imagefs filesystem** (`/` or `/var`), which is distinct from **physical backend I/O queue depth and latency** (for example, an X570 iSCSI/network target backed by `mios-b550` still loads `mios-b550`'s physical disk/I/O queue even when the client node's own filesystem has ample free space).
3. **Hybrid remote-to-local migration:** Once local pressure clears and local data/cache warms, workloads may migrate back locally only on explicit policy or operator consent — never thrashing on noisy metrics.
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

- **MiOS Canonical Docs Reviewed:** `docs/design/mios-field-hypervisor.md`, `usr/share/doc/mios/manual/sovereign-hypervisor.md`, `usr/share/doc/mios/adr/0016-blade-node-topology.md`, `usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md`, `usr/share/doc/mios/manual/ch24-cephfs-local-storage-cluster.md`, `usr/share/doc/mios/manual/ch66-v5-authority-inversion-and-cephfs-tiering.md`, `usr/share/doc/mios/manual/ch73-cephfs-user-subvolumes.md`, `ROADMAP.md` (note: `concepts/aios-engineering-blueprint.md` and `concepts/architecture.md` are absent on `c081fd23dc`).
- **Upstream Open-Source Standards Referenced:** Ceph (CephFS MDS/subvolumes/quotas, CRUSH placement, RBD exclusive-lock & blocklisting), Kubernetes / K3s (embedded etcd, TopologySpreadConstraints, PriorityClass `preemptionPolicy: Never`, CSI), libvirt / KubeVirt (live migration & fenced block storage), Linux systemd / cgroup v2 (`io.weight`, `io.max`, `MemoryHigh`/`MemoryMax`), Wayland / PipeWire / FreeRDP / Looking Glass.
