<!-- AI-hint: ADR-0032 (accepted): how MiOS becomes highly available -- one native K3s cluster that grows from one machine to three voters, Headlamp in Cockpit instead of Pacemaker, kube-vip, KubeVirt for VMs, Patroni with etcd for the shared PostgreSQL -- which services stay on their machine and why, and the contract of the four builders (cluster, vms, db, names). -->
<!-- AI-related: usr/share/mios/mios.toml [k3s], [k3s.headlamp], [k3s.vip], [k3s.vms], [shared_login], [pgvector], [tailscale.services], [blade.placement], [blade.cluster], [blade.fencing], [blade.planes.ha], [packages.ha], [packages.k3s], [ports], [versions], [image.sidecars], usr/share/doc/mios/adr/0016-blade-node-topology.md, usr/share/doc/mios/adr/0017-blade-workload-mobility.md, usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md, usr/lib/systemd/system/mios-k3s.service, usr/libexec/mios/mios-k3s, usr/share/mios/postgres/login-db.sh -->
---
adr: 0032
title: "High availability on one K3s cluster that grows from one machine to three voters"
status: accepted
date: 2026-12-04
deciders: [operator, ai-pair]
tags: [ha, k3s, etcd, kube-vip, headlamp, kubevirt, patroni, postgres, tailscale, failover]
laws: [3, 6, 7, 8, 11, 12]
ssot_keys: [k3s, k3s.headlamp, k3s.vip, k3s.vms, shared_login, pgvector, tailscale.services, blade.placement, blade.cluster, blade.fencing, blade.planes, packages.ha, packages.k3s, ports, versions, image.sidecars]
related_ws: [WS-BLADE]
supersedes: [0031]
superseded_by: []
---

# ADR-0032: High availability on one K3s cluster that grows from one machine to three voters

## Status

**Accepted** on 4 December 2026. At 21:40 the owner answered "Yes(!)" to building K3s, Headlamp,
kube-vip and PostgreSQL failover with Patroni and etcd into MiOS, and to replacing the Pacemaker page
in Cockpit with Headlamp. In the owner's words: "not everything is HA/k3s/kubernetes/HA VMs too /
services apps arent served across the mesh with tailscale service(s) address(es)".

This ADR replaces, and marks as superseded in their own text:

- ADR-0016 §12.1 (SBD self-fencing), §12.2 (one control plane), §14.4 (three logical hosts on one
  box), §14.5 (the HA packages), §15.1 (`ha` as a Pacemaker plane) and §15.2 (three etcd members on one box);
- ADR-0017 §1 (VMs belong to Pacemaker, no KubeVirt);
- ADR-0031 as a whole. Its service classes and its waves for moving services into K3s are carried over below where they still hold.

Implementation: **planned.** Nothing here is live. The order of the live steps, and who approves
each, is in "Live order" at the end.

## Context

Measured on 4 December 2026 between 21:30 and 22:15 (EST), read-only on the machines, and with
throwaway tests that ran unprivileged in their own network namespace:

**B550** (this host, native Fedora 45, the owner's desktop)
- K3s v1.34.1 runs as the privileged Podman container `mios-k3s`, on SQLite, as one node named
  `mios-system` (the name of the Podman pod) with node address 10.103.40.100, which is the NanoKVM's USB link.
- The node reports `DiskPressure=True`, and the kubelet has tried to reclaim space 1451 times in 4 hours.
  The root volume is 95 % full, while the volume group `fedora` has 701 GB that no volume uses.
  K3s logs single SQLite writes of up to 7 seconds.
- 30 GB of memory with about 4 GB available and the swap full. The disk is a SATA SSD with
  I/O pressure around 30 to 47 %. Small synchronous writes took 12.6 ms on average.
- `/usr/bin/k3s` from the image is **v1.30.2**, four minor versions older than the data it would start on.
- Kubernetes 1.34 reached its end of life on 27 October 2026.
- Pacemaker 3.0.3, Corosync 3.2.0, pcs and `cockpit-ha-cluster` are installed. Corosync and Pacemaker
  are off, and `pcsd` is on. There is no `/dev/kvm`, because virtualization is switched off in the BIOS.
- The shared login database (`mios-login-db`) is not running yet. `[shared_login].machines` is empty.
- The machine's own PostgreSQL (`mios-pgvector`) holds 257 MB.

**X570**: Windows, with MiOS in WSL2 (NAT networking, 16 GB for the guest with about 5 GB available,
14 processors, `/dev/kvm` present). Tailscale runs only on the Windows side; the guest's own
`tailscaled` is installed but stopped. The machine is on Wi-Fi.

**X870E**: off until its memory test.

**Tests on the B550** (removed afterwards; about 2 GB written in total):
1. A K3s server on SQLite with one object, restarted with `--cluster-init` on v1.34.13, kept the object.
   K3s renamed `state.db` to `state.db.migrated` and wrote it into etcd. Then v1.35.11 and v1.36.7 each started on that data and kept it.
2. Three K3s servers on this one disk: etcd reported synchronous writes of 2.2 to 4.5 seconds.
   When the second server had become a voter, the first one ended with "leaderelection lost". The
   second then ended with "leaderelection lost for k3s-etcd", and the third could not join any more.

So: **a K3s process ends when it loses its data store.** **Two voters fail more often than one.**
**The B550's disk, under its current load, cannot carry etcd yet.**

Upstream facts this design relies on (checked on 4 December 2026):

| Part | Version | Licence | What matters here |
|---|---|---|---|
| K3s | v1.36.7+k3s1 (channel `v1.36`); latest v1.37.3 | Apache-2.0 | `--cluster-init` turns SQLite into etcd ([docs](https://docs.k3s.io/datastore/ha-embedded), and the source of v1.34.13 `pkg/etcd/etcd.go`). Joining servers start as etcd learners and are promoted. Datastore flags are ignored once etcd data exists. A removed member leaves a `tombstone`, and with `--server` K3s moves the old data aside and joins again. Upgrades must not skip a minor version ([docs](https://docs.k3s.io/upgrades/manual)). Ports: 6443 (here `[ports].k3s_api`), 2379 to 2380 between servers, 8472/udp for VXLAN, 10250 ([docs](https://docs.k3s.io/installation/requirements)). A server needs 2 cores and 2 GB. Embedded etcd is "not supported" when the servers reach each other only over public addresses; all servers must reach each other at their own address ([docs](https://docs.k3s.io/networking/distributed-multicloud)). |
| Kubernetes | 1.36 supported until 2027-06-28 | | [endoflife.date](https://endoflife.date/kubernetes) |
| etcd | 3.6.17 | Apache-2.0 | Election timeout at least 10 times the round trip, at most 50 s ([tuning](https://etcd.io/docs/v3.6/tuning/)). K3s already uses 500 ms heartbeats and a 5000 ms election timeout. At least 50 sequential write operations per second ([hardware](https://etcd.io/docs/v3.6/op-guide/hardware/)). |
| kube-vip | v1.3.2 | Apache-2.0 | ARP mode elects a leader that holds the address in one layer-2 network. With its own load balancer for Services, K3s must run with `--disable servicelb`, and `--tls-san` must name the address ([docs](https://kube-vip.io/docs/usage/k3s/)). |
| Headlamp | v0.46.0 | Apache-2.0 | `-in-cluster`, `-base-url`, `-listen-addr`, `-port`, token or OIDC login (`backend/pkg/config/config.go`). |
| KubeVirt | v1.9.1 (supports Kubernetes 1.34 to 1.36); v1.10.0 is out, but no support table lists it yet | Apache-2.0 | Needs `/dev/kvm`; CPU emulation is a developer option. On a dead node, its VMs come back only after the pods there are force-deleted ([unresponsive nodes](https://kubevirt.io/user-guide/cluster_admin/unresponsive_nodes/)). Live migration needs ReadWriteMany volumes. `containerDisk` VMs need no shared storage. The v1.10 operator manifest must be applied server-side. |
| Patroni | 4.1.5 (in the PGDG apt repository that the PostgreSQL image uses) | MIT | Converts an existing PostgreSQL ([docs](https://patroni.readthedocs.io/en/latest/existing_data.html)). On Kubernetes it must run inside pods. `failsafe_mode` keeps a primary only while it reaches *all* known members. |
| Tailscale Services | GA | | Hosts must be tagged. TCP only. At most 10 services on every plan ([announcement](https://tailscale.com/blog/services-ga)). Tailscale advises against running Tailscale in Windows and in its WSL2 guest at the same time ([docs](https://tailscale.com/docs/install/windows/wsl2)). |
| Longhorn | v1.13.0 | Apache-2.0 | Rejected below. |

## Decision

### D1. One cluster, K3s run natively, grown from one server to three

1. **K3s runs as the native unit `mios-k3s.service`** (`/usr/bin/k3s`, upstream unit settings with
   `KillMode=process`). The Podman container goes away. Reason: K3s ends when it loses its store
   (test 2). In a container, that ends every pod and VM on the machine. Natively, they keep running.
   The same unit name keeps every `Wants=mios-k3s.service` and `[services].k3s` working.
2. **Membership is one list:** `[k3s].machines`, set the same on every machine in its host file. It
   holds the machines' tailnet names in the order they joined. Empty means this machine alone, which is
   the default on every machine.
   - **One or two machines:** the first is the only server, on **SQLite as today**. The second is an
     **agent**, never a voter. A second voter would make the cluster less available (test 2).
   - **Three machines:** the first is restarted once with `--cluster-init`, which keeps its data
     (test 1). The second and third join as servers in the same session. The second's agent data stays.
     From the fourth machine on, the others are agents.
3. **A machine becomes a voter only when its disk passes a check:** `mios-k3s check` measures
   synchronous writes. The 99th percentile must be under `[k3s].fsync_p99_ms` (10 ms, the figure of
   the fio article that the etcd hardware guide links). **The B550 fails today** (12.6 ms on average,
   seconds at peak). It needs less memory pressure or a disk of its own first. Agents need no check.
4. **Names and addresses:** node name = the machine's tailnet name (`mios-b550`). Node address = its
   tailnet IPv4 (`[k3s].node_ip` overrides it). Flannel uses VXLAN on `tailscale0` (`--flannel-iface`).
   Every K3s port is open only to the tailnet addresses of `[k3s].machines`. All machines sit in one
   home and reach each other at those addresses, which is the condition the K3s documentation sets for
   embedded etcd. Running it over Tailscale is not described in that documentation, which is why the
   voter check exists.
5. **Data is kept:** the data folder stays `/var/lib/rancher/k3s`, the token stays, and the old node
   `mios-system` and its three dead pods are deleted after the first native start. A host may put
   `/var/lib/rancher` and `/var/lib/kubelet` on their own LVM volume (`[k3s].volume`). That ends the
   disk pressure that now evicts pods.
6. **Version:** `[versions].k3s` holds a minor channel (`v1.36`), and the patch floats (ADR-0012
   allows a pin that "an explicit upstream breaking-change gate" requires; the Kubernetes version-skew
   policy is one). The B550 goes 1.34.1 → 1.34.13 → 1.35.11 → 1.36.7, one start each (test 1). The
   stale v1.30.2 binary leaves the tree.
7. **Images come from the bound image store and are never pulled at boot** (Laws 3 and 12): `mios-k3s`
   imports the images of the enabled parts from Podman's store into K3s before it starts.
8. **When two voters are off,** running pods and VMs go on and the API waits. Only by command,
   `mios-k3s alone` makes the remaining server a cluster of one (`--cluster-reset`). After that, each
   other machine runs `mios-k3s rejoin`. Nothing does this by itself: one machine cannot tell "the
   others are off" from "the cable is out".

### D2. What runs in K3s, and what stays on its machine

The rule: **what a machine needs to work alone stays on that machine** (a pod cannot start after a
restart without a vote). **What exists once for all machines goes into K3s.** A shared name
(Tailscale Service, D7) gives failover to services that run on several machines.

| Service | Where | Why |
|---|---|---|
| GPU lanes (`mios-llm-heavy`, `mios-llm-worker@`, iGPU, `llama-rpc-server`) | Own machine | Each lane is that machine's graphics card. MiOS AI is one engine over llama.cpp RPC, with a worker on every machine. |
| `mios-llm-light`, `mios-cpu-node` | Own machine | Model files and memory budgets are per machine, and MiOS AI must answer on a machine that is alone. |
| Agent pipe and Portal, Hermes, MCP, agents, daemon, arbiter | Own machine; shared names `portal`, `ai` | The front door of each machine. They sign in to the local database through the kernel (`peer`), and most are host programs with no image yet. |
| `mios-pgvector` | Own machine; a copy in the shared database (D4) | Its programs live on the same machine and must write while it is alone. |
| Desktop and sessions: compositor, Sunshine, RDP, VNC, GDM remote, ttyd, Guacamole, Hermes browser | Own machine; shared names where they exist | They reach this machine's display, input and sockets. |
| Tailscale, firewall, AdGuard, power, thermal and USB guards, Cockpit | Own machine | Hardware or the network itself. DNS must answer before any cluster does. |
| `mios-pxe-hub` | Own machine | DHCP and TFTP for its own LAN segment. |
| Ceph daemons (once they exist) | Own machine | They own its disks (ADR-0016 §14.2 stands). |
| libvirt VMs with a GPU or USB device passed through | Own machine | The device is in that machine. |
| SearXNG, crawl4ai, Firecrawl, Valkey, Whisper, Piper, OpenTelemetry collector | Own machine, on every machine with memory for it | They hold no data and the AI needs them when the machine is alone. Copies on several machines plus a shared name are the failover. Moving them needs a local fallback first (a later ADR). |
| Open WebUI, Forge, code-server | Own machine now (`data = "per-host"`, one answers at a time) | Their files need shared storage (D5). Open WebUI and Forge move into K3s as one copy with failover once that exists and their databases are in the shared PostgreSQL. |
| Forgejo runner, local registry | Own machine | Builds need privileged containers; the registry is a local cache. |
| Shared login database | Every machine holds a copy; Patroni elects one (D4) | It must start without the K3s vote and keep a readable copy. |
| Headlamp, kube-vip, KubeVirt and its VMs, CoreDNS, metrics-server, local-path | **K3s** | One for all machines. |

### D3. Virtual machines: KubeVirt

- **KubeVirt v1.9.1** (the release that supports Kubernetes 1.36). It is installed only when
  `[k3s.vms].enabled` is true and at least one node has `/dev/kvm`. Its own parts run once
  (`spec.infra.replicas: 1`) and only on nodes labelled `mios.dev/kvm=true`, so a machine without KVM
  carries no KubeVirt memory. CPU emulation stays off, because it is too slow to be useful.
- **Three kinds of VMs,** declared in `[k3s.vms.<name>]`:
  1. **image** (`containerDisk`, for example a MiOS image as a VM): no disk to keep. It restarts on any
     KVM node by itself, with `runStrategy: Always`.
  2. **disk** (a `local-path` volume): it restarts only on its own machine until D5's shared storage
     exists. Then it can also live-migrate.
  3. **device** (GPU or USB passed through): stays a libvirt domain on its machine.
- **A lost machine:** a timer (`mios-vm-rescue`) on the servers force-deletes the VM pods of kind
  **image** on a node that has been unreachable for `[k3s].lost_after_s`. A partitioned twin of such a
  VM has nothing to corrupt, and the kubelet ends it when the node comes back. Kind **disk** waits
  until a person confirms that the machine is off.
- **Today no machine can run them:** the B550 needs virtualization switched on in its BIOS, and the
  X570 has KVM but little memory.

### D4. PostgreSQL: Patroni and etcd for the shared database; each machine's own database stays

1. **The shared login database (`mios-login-db`)** gets Patroni 4.1.5 in its image
   (`localhost/mios-login-db`, built FROM the pgvector image, with `patroni` from the PGDG repository).
   It is not live yet, so nothing has to be moved.
   - **One or two machines:** `login-db.sh` as tested today (47 of 47): one machine in charge, the
     others hold a copy, takeover by command.
   - **Three machines** (`[k3s].machines` has three, and all three are in `[shared_login].machines`):
     the same container starts `patroni` instead, on the **same data folder**. Patroni's documented
     conversion of an existing primary means no copy and no new database. The vote is a **separate
     three-member etcd 3.6** (`mios-login-vote`) with the machines' existing certificates.
   - **It does not use K3s's etcd,** because that needs the cluster's root key in the database
     container. **It does not use Kubernetes as the store,** because Patroni then has to run in pods
     that cannot start without the K3s vote.
   - These rules from `SHARED-LOGIN.md` stay: `synchronous_mode: on`, `synchronous_mode_strict: on`,
     `synchronous_node_count: 1`, and no `failsafe_mode`. Automatic takeover is
     `[shared_login].takeover = "automatic"`. Until the owner sets that, `nofailover` stays on the
     copies, as decided.
2. **Each machine's own database (`mios-pgvector`) does not move.** Its programs sign in through the
   kernel and must write while the machine is alone. Failing it over to another machine would serve
   none of them. Instead, after the existing nightly dump, `mios-pgvector-copy` stores the dump in the
   shared database (table `machine_copy`: machine, time, dump; the last `[pgvector].copies` per
   machine). From there Patroni keeps it on every machine. A machine that was lost is restored on
   another one with one command. The running database is only read, so its data is never at risk.
   Moving MiOS AI's memory itself into the shared database is a later decision.

### D5. Storage several machines share

- **Now:** K3s's `local-path`. Data that must survive a lost machine is copied by its application
  (D4), or it has no data at all (D3, kind image).
- **Shared:** Ceph through ceph-csi (Apache-2.0), as the StorageClass `mios-shared`: RBD block volumes
  for VM disks (ReadWriteMany, so they can live-migrate) and CephFS for files. This starts after the
  X870E repair (owner decision of 4 December). The Ceph daemons stay on the machines (ADR-0016 §14.2).
- **Rejected:** Longhorn (four cores and 4 GB per node in its own guide, three nodes minimum, iSCSI on
  the host), Rook (Ceph inside the cluster it serves), and NFS from one machine (one point of failure).

### D6. What replaces Pacemaker, Corosync, pcs, SBD and Cockpit's HA page

| Before | After |
|---|---|
| Corosync membership and quorum | etcd inside K3s (three voters) |
| Pacemaker placing VMs, `VirtualDomain` | KubeVirt (D3) |
| Pacemaker for anything else | K3s Deployments and DaemonSets |
| SBD self-fencing | No machine reboots itself. Lost nodes: D3 timer, `node.kubernetes.io/out-of-service` by command, and Patroni's own leader lease for the database |
| `pcs`, `pcsd`, `cockpit-ha-cluster`, `pcs-web-ui` | **Headlamp v0.46.0** as a page in Cockpit (`mios-cluster`), plus `kubectl` |
| `mios-ha-bootstrap`, `mios-ha-node.target`, greenboot `50-mios-ha-cluster.sh` | `mios-k3s`, `mios-k3s-master.target`, greenboot `60-k3s.sh` |
| `[packages.ha]` | **Marked for removal** (owner, 5 December): Pacemaker, Corosync, pcs and Cockpit's HA page stay installed, and `high-availability` stays open on the tailnet, until K3s HA and Headlamp are tested live; nothing bootstraps or places anything with them. Then they go. `[packages.k3s]` keeps `container-selinux`; the K3s SELinux module stays built in the image |

**Headlamp** runs as a DaemonSet on the K3s servers, with host networking, at
`[network].loopback:[ports].headlamp`. It has no rights of its own: a person signs in with a token. The
Cockpit page makes a short-lived one for the person logged in to Cockpit (`kubectl create token`,
superuser) and opens Headlamp in a frame. From another machine, Headlamp is the second port of the
shared name `cockpit` (D7), and it keeps its own sign-in.

### D7. Names on the tailnet

- At most 10 Tailscale Services, as now. No Tailscale Kubernetes operator: it needs an OAuth client
  that can write devices and keys, it adds a device per proxy, and `mios-tailscale-sync` already
  advertises a name on every tagged machine whose upstream answers.
- **The contract with K3s:** a K3s workload behind a name listens with host networking on its node's
  `[network].loopback` at its `[ports]` key. Then a name follows the pod by itself, because only the
  nodes that run it answer.
- Headlamp becomes the route `headlamp` of the name `cockpit` (its own port). No new name is needed.
- Every name needs a sign-in (owner, 21:50). The policy that `mios-tailscale-sync --policy` prints also
  grants the cluster ports between the MiOS tags.
- The X570's WSL guest needs its own tailnet address to be a node. It runs its own `tailscaled` under
  the name `<Windows name>-wsl` (for example `mios-x570-wsl`). This needs the owner's approval, because
  Tailscale advises against it.

### D8. kube-vip

kube-vip v1.3.2 in ARP mode gives the API and `LoadBalancer` Services one address in the **home
network**, for devices without Tailscale. It is off while `[k3s.vip].address` is empty, and it runs
only on servers that are in that network. K3s starts with `--disable servicelb` and `--tls-san` set to the
address. On the tailnet, the address that fails over is the Tailscale Service. The B550 (192.168.1.x)
and the X570 (192.168.2.x, another router) are in different layer-2 networks today, so the address
can fail over only between machines of one of them.

## Rationale

- **Native K3s** because the process ends on store loss, and only a native unit keeps the workloads.
- **One or three voters** because test 2 showed what K3s and etcd documentation say: two voters fail
  more often than one.
- **SQLite until the third machine** because one server does not need etcd, and etcd on today's B550
  disk failed in test 2. The conversion is one restart that keeps the data (test 1).
- **Machine-local where alone-work matters** because a pod needs the vote to start after a restart.
  Shared names already give failover between copies on several machines.
- **Patroni with its own small etcd** because the database must stay out of K3s's failure modes and
  key, and that etcd is static: three known members from the start, never grown.
- **KubeVirt** because it is the Kubernetes way to run VMs, it shows in Headlamp, and it replaces a
  second cluster manager. The memory cost lands only on KVM nodes.

## Alternatives considered

- **Keep the K3s container:** a quorum loss or an upgrade ends every pod and VM. Rejected.
- **Pacemaker for VMs beside K3s (ADR-0017 §1):** two membership systems and two fencing models on three
  machines. The owner chose to replace it.
- **Two voters with a tie-breaker:** etcd has no witness member. Rejected.
- **Shrink etcd automatically when machines shut down:** removing a member needs the vote, so a crash
  cannot use it, and a wrong guess loses writes. By command only (D1.8).
- **`--vpn-auth` (the K3s Tailscale integration):** experimental, and it starts a second Tailscale per machine.
- **Patroni on Kubernetes or on K3s's etcd:** see D4.
- **Each machine's database failed over by Patroni:** its clients are on the same machine. See D4.2.
- **CloudNativePG:** PostgreSQL only inside the cluster. The owner chose Patroni.
- **Longhorn, Rook, NFS:** see D5.
- **Tailscale Kubernetes operator:** see D7.

## Consequences

- `[blades.hazards]`: `k3s-multi-server` ends because `[k3s].machines` decides the one server.
  `pacemaker-unfenced` ends because Pacemaker leaves the image. Their detectors must stop reproducing them.
- `[blade.placement].vms` becomes `"kubevirt"`. `[blade.cluster]` (`localhost_hosts`, `k3s_servers`)
  and `[blade.fencing]` are retired. `[blade.planes.ha]` is removed, and the orchestrator plane is
  `owner = "mini"` (K3s runs on the bare machine).
- With three voters, any two machines off stops the cluster API until one returns. Each machine still
  works alone (D2). The B550 holds the cluster alone until the third machine exists.
- The X570 as a voter means Windows restarts count as a lost member. That is acceptable with three
  voters; revisit it with a fourth machine.
- Done when: the B550 runs native K3s 1.36 with its old objects and a new node name; Headlamp opens from
  Cockpit; the X570 joins as an agent; a VM of kind image restarts on another node by itself; the login
  database goes from script mode to Patroni on the third machine without a new copy; a machine's
  database copy restores on another machine; and no MiOS file names Pacemaker, Corosync, pcs or SBD.

## Implementation

Four builders, branched from `mios-wf-chatpin`. Each touches only what it owns.

**Shared contract**
- Names: unit `mios-k3s.service` (native); program `/usr/libexec/mios/mios-k3s` (`start`, `check`,
  `alone`, `rejoin`, `token`); namespace `mios` for MiOS objects, `kubevirt` for KubeVirt; node labels
  `mios.dev/kvm`, `mios.dev/voter`, `mios.dev/lan`; StorageClass `local-path` now, `mios-shared` later.
- Manifests: each part keeps templates under `usr/share/mios/k3s/<part>/`. `mios-k3s start` fills in
  `${MIOS_*}` from `/etc/mios/install.env` and writes them on servers to
  `server/manifests/mios-<part>-*.yaml`. A part that is switched off has its file removed, and
  `mios-k3s` deletes its objects (K3s does not delete them by itself).
- Firewall: `mios-k3s` keeps the firewalld ipset `mios-cluster` (the tailnet IPv4 addresses of
  `[k3s].machines`). Every cluster or database port opens on `tailscale0` from that ipset only.
- Ports: `[ports].headlamp` (cluster category, 8480). `login_db_api`, `login_db_vote` and
  `login_db_vote_peer` in a new category, because the data category's next slot, 8640, is a retired
  number. K3s's fixed ports are `pinned` in the cluster category: `k3s_etcd` 2379, `k3s_etcd_peer`
  2380, `k3s_vxlan` 8472 and `k3s_kubelet` 10250.
- No live change by any builder. Tests run unprivileged.

| Builder | Owns |
|---|---|
| cluster | `[k3s]` except `[k3s.vms]`, `[k3s.headlamp]`, `[k3s.vip]`, `[containers.mios-k3s]` (removed), `[units."mios-k3s.service"]`, `[units."k3s.service"]` (removed), `mios-k3s-*` and `mios-ha-*` units, `[packages.ha]`, `[packages.k3s]`, `[blade.placement]`, `[blade.cluster]`, `[blade.fencing]`, `[blade.planes.ha]`, `[blade.planes.orchestrator]`, `[blades.hazards]`, `[versions].k3s`, `[image.sidecars]` k3s, headlamp and kube_vip, `[ports]` headlamp and the cluster pins; `usr/libexec/mios/mios-k3s`, `usr/share/mios/k3s/{headlamp,kube-vip}/`, `usr/share/cockpit/mios-cluster/`, the fapolicyd template rule for `/var/lib/rancher/k3s/data/`, `automation/36-ceph-k3s.sh`, `usr/share/mios/vendored/k3s/`, greenboot checks, `tests/test-blade-port-wiring.py`, `tools/check-ssot.py` fleet hazards |
| vms | `[k3s.vms]`, `[k3s.vms.*]`, `[versions].kubevirt`, `[image.sidecars]` KubeVirt images; `usr/share/mios/k3s/kubevirt/`, `mios-vm-rescue.{service,timer}`, its tests |
| db | `[shared_login]`, `[containers.mios-login-db]`, `[containers.mios-login-vote]`, `[pgvector].copies`, `[ports]` login_db_* keys and their category, `[image.sidecars]` login_db and etcd; `usr/share/mios/postgres/login-db.sh`, `usr/libexec/mios/db/mios-login-db.py`, the login-db image build file, `mios-pgvector-copy` and its units, its tests |
| names | `[tailscale]`, `[tailscale.*]` (the route `headlamp`, the service `cockpit`, the policy grants for cluster ports, the WSL guest name), `usr/libexec/mios/mios-tailscale-sync`, `usr/libexec/mios/test_mios_tailscale_sync.py` |

### The owner's answers of 4 and 5 December

- **The mesh is Tailscale** (5 December, 16:05: "uses tailscale for mesh"). Every link of the cluster uses the
  machines' tailnet addresses: the node address, the API a joiner dials (the server's tailnet IPv4, not its name),
  etcd's peers and clients, the kubelet and the pods' VXLAN (`[k3s].flannel_iface` empty = the interface that holds
  the tailnet address). Machines on one LAN still get LAN speed: Tailscale connects them directly over it (the B550
  and the X570 do, under 1 ms). No LAN port is opened on any firewall; the cluster's ports open on the tailnet to the
  other cluster machines alone ([k3s].ipset).
- **The X570 is the third voter**, in MiOS-Dev, without a tailscaled of its own: WSL's mirrored networking gives the
  guest its Windows host's tailnet address (`[tailscale.status].wsl_source = "windows-host"`), and mios-k3s reads the
  name and address from the host's `tailscale.exe`. Windows lets the tailnet into the guest (Tailscale's own
  `Tailscale-In`, merged into the Hyper-V firewall) and keeps the LAN out, so it needs no rule of MiOS. With two
  machines the X570 is an agent; it votes once the X870E makes three.
- **Pods** reach of their host only the API, the kubelet and DNS (`[k3s].pod_zone` = `mios-pods`, `[k3s].pod_ports`),
  not the trusted zone. `mios-pods-out` lets them reach each other and the other networks.
- **etcd on the B550** gets a volume of its own on the SSD (`[k3s].volume`, measured again before it votes).
- **VMs on the B550** need SVM. Until the owner switches it on, the B550 has no `/dev/kvm`, gets no KVM label, and
  KubeVirt places nothing there by itself.
- **Pacemaker** is removed only after K3s HA is tested live (D6).
- Shared names on the tailnet stay off until the tailnet policy has been read.

## Live order

Each step needs the owner's yes before it runs. Undo is given with each step at the time.

1. Install the release with these branches on the B550. `pcsd` keeps running (marked for removal). K3s is not started yet.
2. B550: stop the container, back up `server/` (stopped), and move the `/etc` Quadlet aside. If
   approved, create a K3s volume first. Then start native K3s v1.34.13, then v1.35.11, then v1.36.7,
   on SQLite. Delete the node `mios-system` and its dead pods. Headlamp appears in Cockpit.
3. X570: join MiOS-Dev as an agent over the Windows host's tailnet address (no tailscaled of its own). KubeVirt on
   the X570 if its memory allows it.
4. The shared login database on the B550 and X570, in script mode (decided on 4 December).
5. X870E after its memory test: join it. Once the B550 passes `mios-k3s check`, restart it with
   `--cluster-init`, and join the X570 and X870E as servers in the same session. Then the login
   database switches to Patroni.
6. Tailscale admin steps for the names and ports (owner only).
7. CephFS after the X870E repair, then `mios-shared`, live migration, and Forge and Open WebUI into K3s.

## References

- K3s: <https://docs.k3s.io/datastore/ha-embedded>, <https://docs.k3s.io/installation/requirements>, <https://docs.k3s.io/networking/distributed-multicloud>, <https://docs.k3s.io/upgrades/manual>, <https://docs.k3s.io/installation/packaged-components>, source `pkg/etcd/etcd.go` and `pkg/etcd/member_controller.go` at v1.34.13+k3s1
- etcd: <https://etcd.io/docs/v3.6/op-guide/hardware/>, <https://etcd.io/docs/v3.6/tuning/>
- kube-vip: <https://kube-vip.io/docs/usage/k3s/>, <https://kube-vip.io/docs/modes/arp/>
- Headlamp: <https://github.com/kubernetes-sigs/headlamp> (v0.46.0)
- KubeVirt: <https://kubevirt.io/user-guide/cluster_admin/installation/>, <https://kubevirt.io/user-guide/cluster_admin/unresponsive_nodes/>, <https://kubevirt.io/user-guide/compute/live_migration/>, <https://github.com/kubevirt/sig-release/blob/main/releases/k8s-support-matrix.md>
- Kubernetes non-graceful node shutdown: <https://kubernetes.io/docs/concepts/cluster-administration/node-shutdown/>
- Patroni: <https://patroni.readthedocs.io/en/latest/existing_data.html>, <https://patroni.readthedocs.io/en/latest/dcs_failsafe_mode.html>, <https://patroni.readthedocs.io/en/latest/kubernetes.html>, release notes 4.1.5
- Tailscale: <https://tailscale.com/docs/features/tailscale-services>, <https://tailscale.com/blog/services-ga>, <https://tailscale.com/docs/install/windows/wsl2>
- MiOS: `~/mios-coordination/SHARED-LOGIN.md`, `HA-PLAN.md`, `POSTGRES-LOGIN-RESEARCH.md`, `ws5/OWNER-DECISIONS-20261204.md`
