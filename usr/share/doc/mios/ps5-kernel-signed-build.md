<!-- AI-hint: Reproducible signed replacement plan for the PS5 7.3.3 kernel: official source pins, CONFIG_NETFILTER_XT_MATCH_NFACCT=m, MiOS RPM signer only, HOLD until independent compute exists, and the separate VXLAN/firewall path. -->
<!-- AI-related: usr/share/doc/mios/ps5.md, usr/share/mios/mios.toml, tests/test-ps5-kernel-provenance.py, usr/libexec/mios/ps5/mios-ps5, Containerfile.ps5 -->

# PS5 signed kernel replacement (HOLD)

The live PS5 kernel is the unsigned 7.3.3 provider. It cannot restore K3s
`KUBE-FORWARD` rules because `CONFIG_NETFILTER_XT_MATCH_NFACCT` is unset and
`xt_nfacct` is absent. Overlay `flannel.1` RX 0 is a separate packet-path
fault. This document is the rebuild plan. It does not flash, reboot, or
install a kernel.

## Live provider (re-verified)

| Fact | Value |
|---|---|
| Host | `mios-ps5` (`user@100.65.90.63`) |
| `uname` | `7.3.3 #1 SMP PREEMPT_DYNAMIC Wed Dec 16 03:05:15 UTC 2026` |
| RPMs | `kernel-ps5{,-core,-modules}-7.3.3-255.ga7646687`, `ps5-platform-7.3.3-255.ga7646687` |
| RPM signature | `(none)` |
| Config | `# CONFIG_NETFILTER_XT_MATCH_NFACCT is not set`, `CONFIG_NETFILTER_NETLINK_ACCT=m`, `# CONFIG_MODULE_SIG is not set` |
| Modules | `nfnetlink_acct.ko` present; `xt_nfacct.ko` absent; `modinfo xt_nfacct` fails |
| bootc | `localhost/mios-ps5:0.3.1-nobound` digest `sha256:2c57703990acbeeb62878a8bd652b214d8ed8ad0101ad89ff0d44030ebbf7363` |
| kube-proxy | `Extension nfacct revision 0 not supported` / `RULE_APPEND failed` on `KUBE-FORWARD` |

`[ps5].kernel_image` remains `ghcr.io/psboot-dev/ps5-kernel:7.3.3` at digest
`sha256:74af8783afd26b0dc3eb5fc3548012d7f25276f15d7272ca91c3d5faa9ab482b`.
That digest is the inspected unsigned provider. It is a provenance pin, not a
release kernel.

## Exact official source

Rebuild from these pins only. Do not substitute another unsigned provider.

| Pin | Value |
|---|---|
| Image source | `https://github.com/psboot-dev/images` |
| `[ps5].kernel_source_revision` | `7c88fd94d052c3736b816c3573df01686bdbed15` |
| `build/ps5/psboot-ps5.rev` | `https://github.com/psboot-dev/psboot-ps5` `1059b15f6b53ab4b91ee1a835a9d34160771b034` sha256 `ccf0bb15762c39b8082f66eb08e76f598055c13d990890ae4c1debe7ede5f818` |
| Linux | `v7.3.3` `d50d994bffa3c7c6db2d8bc4c5f0c55e3f46b0cd` |
| Patches | `kernel-7.3.3-768f934` `768f934b42dad9319cfcd14a4a8c25599d9e7488` |
| Official `.config` | `CONFIG_NETFILTER_NETLINK_ACCT=m` and `# CONFIG_NETFILTER_XT_MATCH_NFACCT is not set` |
| ABI to keep | `7.3.3` / `kernel-uname-r = 7.3.3` until a signed replacement is published |

`kernel/bootc.config` at that revision does not enable the nfacct match.
`kernel/rpm.sh` builds unsigned RPMs. The replacement therefore:

1. Checks out `psboot-dev/images` at `7c88fd94d052c3736b816c3573df01686bdbed15`.
2. Adds `CONFIG_NETFILTER_XT_MATCH_NFACCT=m` to `kernel/bootc.config` (keep
   `CONFIG_NETFILTER_NETLINK_ACCT=m`).
3. Runs the official `kernel/build.sh` so `merge_config.sh` and `olddefconfig`
   keep the new option; fail if `olddefconfig` drops it.
4. Confirms the staged config has `CONFIG_NETFILTER_XT_MATCH_NFACCT=m` and that
   `xt_nfacct.ko` and `nfnetlink_acct.ko` are packaged for `7.3.3`.
5. Signs the four RPMs (`kernel-ps5`, `kernel-ps5-core`, `kernel-ps5-modules`,
   `ps5-platform`) with the already-provisioned MiOS RPM signer only:
   `[build.rpm_artifacts]` authority `MiOS Local RPM Signing`, fingerprint
   `844025365BF3724240DAC2D623B0B6F5892063CF`, public key
   `/usr/share/mios/pki/mios-local-fleet-rpm.asc`, Podman secret
   `mios_rpm_signing_key`.
6. Publishes a new OCI image, records its digest, then updates
   `[ps5].kernel_image` and `[ps5].kernel_digest`. Leave
   `kernel_require_signature = true`.
7. Activates only through a verified bootc deployment. Do not copy a module
   into the running 7.3.3 kernel.

Never transplant the private signing key into the worktree, home directory, or
a new trust root. Never self-enroll a MOK or RPM key for this rebuild. Never
consume an unrelated unsigned provider.

## HOLD: do not start the compile now

Independent compute and root-disk headroom are not available:

- X570 MiOS-DEV is still running the full image build
  `localhost/mios:a458cabc-full` (`MIOS_SOURCE_REVISION=a458cabcadec4a934ca60e36bb69ef517ae76f11`).
- B550 root has about 55 GiB free and load average above 25; a kernel compile
  would compete with the live control plane.
- `/srv/VAULT-0` has 3.5 TiB free and may hold the checkout later; it is not a
  reason to start the compile while X570 is occupied.

Do not flash or reboot the PS5.

Exact next command, after `a458cabc` has finished and a builder with the
existing `mios_rpm_signing_key` secret is idle:

```sh
install -d -m 0755 /srv/VAULT-0/mios-ps5-kernel-nfacct
git clone https://github.com/psboot-dev/images.git /srv/VAULT-0/mios-ps5-kernel-nfacct/images
git -C /srv/VAULT-0/mios-ps5-kernel-nfacct/images checkout --detach 7c88fd94d052c3736b816c3573df01686bdbed15
# append CONFIG_NETFILTER_XT_MATCH_NFACCT=m to kernel/bootc.config, then:
KERNEL_IMAGE=localhost/mios-ps5-kernel bash /srv/VAULT-0/mios-ps5-kernel-nfacct/images/kernel/build.sh /srv/VAULT-0/mios-ps5-kernel-nfacct/work
```

Sign the resulting RPMs with the existing MiOS signer on that builder. Do not
copy the private key to start the job.

## VXLAN RX 0 is a separate path

Kernel nfacct does not explain overlay RX 0. Observed counters:

| Node | `flannel.1` RX | `flannel.1` TX |
|---|---|---|
| PS5 `100.65.90.63` | 0 packets | >1.06e6 packets |
| X570 WSL `100.125.31.103` | 0 packets | 10 packets |
| B550 `100.118.113.43` | 8 packets / 672 bytes | >9.18e5 packets |

PS5 VXLAN is `vxlan id 1 local 100.65.90.63 dev tailscale0 dstport 8472`.
FDB lists B550 and X570. A B550 `tailscale0` capture of UDP/8472 involving
`100.65.90.63` recorded 0 packets while PS5 TX continued to rise. B550
captures of UDP/8472 showed only B550→X570 kubelet probes.

Firewall observations (read-only; no ACL change):

- X570 Windows host `MIOS` rule `MiOS k3s VXLAN (Tailscale peer)`: inbound
  allow UDP/8472, remote `{100.118.113.43, 100.70.5.7}`.
- X570 Hyper-V/WSL rule `MiOS-DEV-K3s-Tailnet-VXLAN`: inbound allow UDP/8472,
  remote `{100.118.113.43, 100.70.5.7}`.
- Both omit current PS5 `100.65.90.63`. `100.70.5.7` is the offline
  `mios-etcd-3-old` peer.
- B550 nft set `mios-cluster` is `{100.70.5.7, 100.118.113.43, 100.125.31.103}`
  and UDP/8472 is accepted only from that set. PS5 is omitted.
- X570 nft set `mios-cluster` is `{100.118.113.43, 100.125.31.103}` and also
  omits PS5.

Do not broaden these ACLs to a subnet or `Any`. Do not change B550 nft
without scoped authorization.

Windows firewall replacement of the stale Hyper-V/WSL peer set requires a
normal UAC elevation. Exact operator step on the X570 Windows host `MIOS`:

1. Open **Windows PowerShell** with **Run as administrator** and accept the
   UAC prompt.
2. Replace only the remote addresses on the existing scoped rules (keep
   UDP/8472 and the current B550 address; put the current PS5 address in place
   of the offline `100.70.5.7` peer):

```powershell
Set-NetFirewallRule -DisplayName "MiOS k3s VXLAN (Tailscale peer)" -RemoteAddress 100.118.113.43,100.65.90.63
Get-NetFirewallHyperVRule -Name "MiOS-DEV-K3s-Tailnet-VXLAN" | Set-NetFirewallHyperVRule -RemoteAddresses 100.118.113.43,100.65.90.63
```

3. Re-read both rules and confirm the remote set is exactly those two
   addresses.

The matching TCP peer rules currently use the same stale remote set. Replace
them in the same elevated session only if kubelet/etcd TCP from PS5 is also
required; do not add unrelated ports.

## B550 staged RPM receipt (not installed)

| Field | Value |
|---|---|
| Host | `mios-4ae60` (B550, `100.118.113.43`) |
| Directory | `/var/tmp/mios-b550-signed-updates` |
| Count | 163 RPMs |
| Bytes | 726668916 |
| Directory mtime | 2026-12-23 18:14:53 -0500 |
| Name+size listing sha256 | `154e7441fe8c3f693ecde31cc6a8c57dd599b890b596ab7520accf50ab35f157` |
| `rpmkeys --checksig` | 163 OK, 0 fail |
| Signers observed | Fedora `655a4b02f577861e` and other already-imported vendor keys |
| Install transaction | none. Latest dnf history ID 74 is unrelated (`cursor-3.35.11`). |
| Running B550 kernel | `7.3.8-300.fc45.x86_64` |
| Staged Fedora kernel | `7.3.10-300.fc45` (B550 host packages, not PS5) |

PS5 updates through bootc, not `dnf`. Do not install these RPMs on the PS5
and do not reboot B550 from this lane.
