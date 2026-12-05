<!-- AI-hint: How K3s runs on a MiOS machine (ADR-0032): the native unit mios-k3s.service and its program, the roles from [k3s].machines (one server, or three voters and agents, never two voters), the parts K3s runs (Headlamp, kube-vip, KubeVirt), the commands check, alone, rejoin and token, the volume of its own, and the steps that move the B550 from the old K3s container to native K3s, each with its undo. -->

# K3s on MiOS

K3s runs **natively** as `mios-k3s.service`. The unit starts `/usr/libexec/mios/mios-k3s start`, which
prepares the machine and then becomes `k3s server` or `k3s agent`. The unit uses the upstream K3s
settings, among them `KillMode=process`: when K3s stops, restarts or loses its data store, the pods and
VMs on the machine keep running. The old Podman container `mios-k3s` and the native `k3s.service`
are gone. Every setting is in `mios.toml` under `[k3s]`.

**A service runs under Podman or under K3s, never both.** Podman keeps every service in
`[containers.*]` of `mios.toml`. K3s runs its own parts (CoreDNS, metrics-server, local-path) and the
MiOS parts in this folder.

## What `mios-k3s start` does

1. It reads this machine's tailnet name and IPv4 from Tailscale. The name is the node name (for
   example `mios-b550`); the address is the node address unless `[k3s].node_ip` sets one.
2. It works out the role from `[k3s].machines` (see below) and writes `/etc/rancher/k3s/config.yaml`
   (mode 0600). Do not edit that file: it is written again at every start.
3. It fills the firewalld ipset `mios-cluster` with the tailnet addresses of the machines in the list,
   and opens the K3s ports to that ipset only: the API (`[ports].k3s_api`) and etcd 2379-2380 on
   servers, VXLAN 8472/udp and the kubelet 10250 on every node. It also puts the pods' and Services'
   ranges (`[k3s].cluster_cidr`, `service_cidr`) in the firewalld zone `[k3s].pod_zone`: K3s runs on the
   host now, so without that the host's firewall drops what pods send to the API, the kubelet and each
   other. A workload in K3s (a KubeVirt VM too) therefore reaches this machine's ports as a local
   program would.
4. It hands the images of the switched-on parts from the bound Podman store to K3s
   (`/var/lib/rancher/k3s/agent/images`). Nothing is downloaded when the machine starts.
5. On a server, it writes the manifests of the switched-on parts to
   `/var/lib/rancher/k3s/server/manifests/mios-<part>-<file>.yaml`. A part that is switched off has its
   files taken away, and its objects are deleted once K3s is ready (K3s does not delete them itself).
6. Once K3s is ready, it deletes the old node `mios-system` of the container and its dead pods in
   `default`, once, and only while that node is NotReady.

The join secret is `K3S_TOKEN` in `/etc/mios/secrets/k3s.env`. Every machine in the list needs the
same value there.

## Roles

`[k3s].machines` is one list of tailnet names, in the order the machines joined. Put the same list in
`/etc/mios/mios.toml` on every machine.

| Machines in the list | Servers (voters) | The others |
|---|---|---|
| none (the default) | this machine, on SQLite | - |
| 1 or 2 | the first, on SQLite | agents |
| 3 or more | the first three, on etcd (the first starts it with `--cluster-init`) | agents |

There are never two voters: with two, losing either one stops the cluster, which is worse than one.
The third machine is the moment the first machine moves its data into etcd; K3s keeps the data.

Each machine is labelled `mios.dev/voter`, `mios.dev/kvm=true` when it has `/dev/kvm`, and
`mios.dev/lan=<network>-<prefix>` (the home network it sits in).

## Parts

| Folder | Switched on by | What |
|---|---|---|
| `headlamp/` | `[k3s.headlamp].enabled` | Headlamp on every server, on `[network].loopback:[ports].headlamp`. Cockpit shows it on the page **Cluster**. |
| `kube-vip/` | `[k3s.vip].address` not empty | One address in the home network for the API and LoadBalancer Services (ARP mode, `[k3s.vip].interface`). |
| `kubevirt/` | `[k3s.vms].enabled` | Virtual machines (ADR-0032 D3). |

`[k3s.parts]` names the switch of each folder. Placeholders `${MIOS_*}` in the files are filled from
`/etc/mios/install.env` and the `[k3s]` values. A file `images.list` in a folder names more images to
hand to K3s, one per line.

`[k3s.programs]` names a program that adds to a switched-on part. On a server, mios-k3s runs
`<program> render --out <folder>` and writes what it renders next to the part's own files; on every
machine it hands the images `<program> images` names to K3s. KubeVirt uses
`/usr/libexec/mios/mios-vm-rescue`, which writes one file per VM of `[k3s.vms]`.

An object labelled `mios.dev/keep=true` (`[k3s.labels].keep`, a disk VM's disk) is never deleted
when its part or VM is switched off. Its add-on record stays too, because deleting the record could
take the object along. Delete both yourself when the data is no longer needed:
`kubectl delete pvc <name> -n mios` and `kubectl delete addons.k3s.cattle.io -n kube-system <file name without .yaml>`.

**Headlamp sign-in:** the Cockpit page makes a token that lasts `[k3s.headlamp].token_duration` for
the account `[k3s.headlamp].owner_account` (full rights). From a shell, as root: `mios-k3s token`.

## Commands

All of them run as root.

- `mios-k3s check` writes 300 small blocks into `/var/lib/rancher/k3s`, each made durable at once,
  and prints the times. It exits 1 when the 99th percentile is not under `[k3s].fsync_p99_ms`
  (10 ms). A machine must pass before it becomes one of three voters; `start` checks this itself before
  the first etcd start and refuses to vote otherwise.
- `mios-k3s alone` is for when two of three voters are lost for good. It refuses while another voter
  still answers. It stops K3s, runs `k3s server --cluster-reset` and starts K3s again as a cluster of
  one. Running pods and VMs keep running meanwhile. Nothing does this by itself: one machine cannot
  tell "the others are off" from "the cable is out".
- `mios-k3s rejoin` is run on each other voter after `alone`. It stops K3s, moves
  `/var/lib/rancher/k3s/server/db` aside as `db-old-<time>` and starts K3s, which joins again. On the
  first machine of the list, name the voter it joins: `mios-k3s rejoin --via <name>`.
  Undo: `systemctl stop mios-k3s`, move `db-old-<time>` back to `db`, `systemctl start mios-k3s`.
- `mios-k3s token` prints a Headlamp token.

## A volume of its own

Set `[k3s].volume = "vg/lv"` to mount that LVM volume at `/var/lib/rancher`; `/var/lib/kubelet` is
then bound from `/var/lib/rancher/kubelet`. The units are made at boot by
`/usr/lib/systemd/system-generators/mios-k3s-volume`. While the key is empty nothing is mounted.

## B550: from the container to native K3s

Run as root, one step at a time. K3s and everything in it is down from step 2 until step 4
(about 5 minutes per version). Podman services, the desktop, MiOS AI and the Portal are not touched.

1. **Install the release** that carries this change, and restart into it. Until step 4 K3s may stay
   down: if `/etc/containers/systemd/mios-k3s.container` exists, the old container still starts
   from it.
   - Undo: boot the previous image (`bootc rollback`, then restart).
2. **Save and stop the container.**

   ```bash
   umask 077; B=/var/backups/mios-k3s-native; mkdir -p "$B"
   systemctl stop mios-k3s.service
   [ -f /etc/containers/systemd/mios-k3s.container ] && mv /etc/containers/systemd/mios-k3s.container "$B/"
   tar -C /var/lib/rancher/k3s --selinux --xattrs -czf "$B/server.tgz" server && echo saved
   systemctl daemon-reload
   ```

   Go on only after `saved`.
   - Undo: `mv "$B/mios-k3s.container" /etc/containers/systemd/; systemctl daemon-reload; systemctl start mios-k3s.service`
     (on the previous image).
3. **Optional: a volume of its own** (ends the disk pressure). With K3s stopped:

   ```bash
   lvcreate -L 60G -n k3s fedora && mkfs.xfs /dev/fedora/k3s
   mount /dev/fedora/k3s /mnt && cp -a /var/lib/rancher/. /mnt/ && mkdir -p /mnt/kubelet && umount /mnt
   mv /var/lib/rancher /var/lib/rancher.root && mkdir /var/lib/rancher
   printf '[k3s]\nvolume = "fedora/k3s"\n' > /etc/mios/mios.d/60-k3s-volume.toml
   systemctl daemon-reload && restorecon -R /var/lib/rancher
   ```

   - Undo: `systemctl stop mios-k3s; rm /etc/mios/mios.d/60-k3s-volume.toml; systemctl daemon-reload;
     umount /var/lib/kubelet /var/lib/rancher; rmdir /var/lib/rancher; mv /var/lib/rancher.root /var/lib/rancher`;
     `lvremove fedora/k3s` only once nothing needs it.
4. **Step the versions, one start each.** K3s must not skip a minor version: the data was written by
   1.34.1, so start 1.34.13, then 1.35.11, then the image's 1.36. Put each upstream binary (checked
   against its `sha256sum-amd64.txt`) in `/var/lib/mios/k3s/step/k3s` and start it once through the
   same program:

   ```bash
   mount --bind /var/lib/mios/k3s/step/k3s /usr/bin/k3s   # 1.34.13, later 1.35.11
   systemctl start mios-k3s.service; k3s kubectl get nodes   # wait until Ready
   systemctl stop mios-k3s.service; umount /usr/bin/k3s
   ```

   Then `systemctl start mios-k3s.service` with the image's own K3s. The node is now `mios-b550`;
   once it is ready, `mios-system` and its dead pods are deleted. Headlamp appears in Cockpit.
   - Undo (any time in this step): `systemctl stop mios-k3s.service; umount /usr/bin/k3s 2>/dev/null;
     rm -rf /var/lib/rancher/k3s/server; tar -C /var/lib/rancher/k3s --selinux --xattrs -xzf "$B/server.tgz"`,
     then step 2's undo. A newer K3s writes data an older one cannot always read, so going back means
     going back to the saved copy.
5. **Later machines.** Add them to `[k3s].machines` on every machine. The X570 joins as an agent. When
   the third machine joins, the B550 must pass `mios-k3s check` first.
   - Undo: remove the name from the list on every machine, and on that machine `systemctl stop
     mios-k3s; rm -rf /var/lib/rancher/k3s/agent`; then on a server `k3s kubectl delete node <name>`.
