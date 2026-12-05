<!-- AI-hint: Virtual machines in the MiOS K3s cluster (KubeVirt, ADR-0032 D3): the three kinds, what each does when a machine dies, how to switch them on, and that the B550 needs SVM switched on in its BIOS. -->

# Virtual machines in K3s

MiOS can run virtual machines in its K3s cluster with KubeVirt. It is off until you switch it on.
Everything is set in `mios.toml` under `[k3s.vms]`.

## The three kinds

| Kind | Disk | When its machine dies |
|---|---|---|
| `image` | None to keep: it starts from a container image | It starts again on another machine with KVM, by itself, after `[k3s].lost_after_s` seconds |
| `disk` | Its own disk on its machine (`local-path`) | It waits for its machine. Nothing is lost, but it does not move |
| `device` | Whatever it has | Not in K3s at all: a graphics card or USB device passed through stays a libvirt VM on its machine (`[vm.*]`, virt-manager, Cockpit) |

**Why a `disk` VM does not move:** its disk exists only on that one machine. When shared storage
(`mios-shared`, Ceph) exists, such VMs can move as well, even while they run.

**What happens to an `image` VM:** every minute, `mios-vm-rescue.timer` on the servers looks for
machines that have not answered for `[k3s].lost_after_s` seconds. It removes their `image` VMs
from them, and K3s starts them on another machine with KVM. If the lost machine was only cut off
and comes back, K3s stops the old copy there. An `image` VM keeps nothing, so two copies for a
short time do no harm.

**What happens to a `disk` VM:** the timer only writes to the log, once, which VM waits and on which
machine. If you know that machine is really off and will stay off, tell K3s:

```bash
kubectl taint node <machine> node.kubernetes.io/out-of-service=nodeshutdown:NoExecute
```

Remove the mark when the machine is back:
`kubectl taint node <machine> node.kubernetes.io/out-of-service-`.

The timer does nothing while the cluster has lost its vote (fewer than two of three servers).
VMs that run go on running; only nothing new starts.

## Switch it on

Put this into `/etc/mios/mios.toml` (an example, not a recommendation):

```toml
[k3s.vms]
enabled = true

[k3s.vms.test]
kind   = "image"                     # image, disk or device
image  = "<registry>/<name>:<tag>"     # a container disk: an image that holds a disk
cpu    = 2
memory = "2Gi"
run    = "always"                    # always: keeps running; manual: you start it (virtctl start test)
# node = "mios-x570-wsl"             # optional: only on this machine

[k3s.vms.files]
kind   = "disk"
size   = "40Gi"
cpu    = 2
memory = "4Gi"
image  = "..."                       # optional: an installer, used while the disk is still empty
```

A VM entry with `enabled = false` is kept but not started. Nothing at all is installed while
`[k3s.vms].enabled` is false.

KubeVirt runs only on machines with KVM (`/dev/kvm`). Those machines carry the label
`mios.dev/kvm=true`, and only they run VMs and KubeVirt's own parts. One small part, the
KubeVirt operator, runs on a K3s server, as KubeVirt requires, also when that server has no KVM.
It does not start VMs itself.

## The machines today

- **B550:** virtualization is switched off in its BIOS, so it has no `/dev/kvm` and runs no VM.
  To change that: restart, open the BIOS setup, and switch on **SVM Mode** (AMD's name for it,
  under Advanced, CPU Configuration on most boards). Save and restart. Then `ls /dev/kvm` shows it.
- **X570:** has KVM, but little free memory.
- **X870E:** off until its memory test has passed.

## Versions and images

`[versions].kubevirt` names the line (`v1.9`, which supports Kubernetes 1.34 to 1.36). The image
build fetches that release's operator file, checks its sha256 (`[build.pins.kubevirt]`), and keeps
it as `10-operator.yaml` here. It warns when a newer `v1.9` release exists. The five KubeVirt images
are in `[image.sidecars]` (`virt_*`) and are listed in `[k3s.vms].images`. Nothing is downloaded when
the machine starts.

Programs: `/usr/libexec/mios/mios-vm-rescue` (`render`, `images`, `rescue`). mios-k3s runs its
`render` and `images` at every start through `[k3s.programs].kubevirt`; the VMs live in the namespace
`[k3s].namespace` and carry the labels of `[k3s.labels]`.

The five KubeVirt images are not baked into the MiOS image yet (about 1.1 GB compressed). Until they
are, switching `[k3s.vms]` on leaves KubeVirt's parts waiting for images that are not there.
