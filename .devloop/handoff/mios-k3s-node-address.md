<!-- AI-hint: Handoff: explicit K3s node address and the guarded recovery, with the owned files and what was not touched. -->
# K3s explicit node address and guarded recovery

Owned source: `usr/share/mios/mios.toml` (`[k3s]` only),
`tools/native/mios-gen/src/pod_quadlets.rs` (`apply_k3s_node_ip`, its call,
and its tests), the exact upstream flag fixture, and their whitelist entries.
No running service, Kubernetes API object, image, container, role or data was
changed in this lane. Publication and activation belong to the coordinator.

## Cause and source correction

The lead's observed server is **v1.34.1+k3s1**, image ID
`7a78342ef2af99cb40e3339b22dbd04a43d1be4dac5939204313c1f1711e3d2e`.
`K3S_NODE_IP` reached the actual server's environment, but this version's
`NodeIPFlag` has no environment binding. The exact upstream declaration is
retained in `tests/fixtures/k3s/node-ip-flag.go`; live `server --help` agrees.
The server therefore selected the LAN address despite that OCI environment.

Read-only API evidence found the **same existing Node `mios-system`** with
status InternalIP `192.0.2.10`, while the host/container interface was
`192.0.2.20`. The Node's `k3s.io/internal-ip` and Flannel public-IP
annotations had already advanced to `.20`; the kubelet started with `.20`.
About 3.3 seconds later network policy initialization fatally failed to find
an interface for the stale Node status address. This is an inherited restart
loop, not a result of source convergence. PodCIDR was `10.42.0.0/24`.

The optional layered **`[k3s].node_ip`** now projects a validated literal into
the **actual `k3s server --node-ip=...` command**. Empty retains upstream
detection and the vendor Exec unchanged. A host may set one address or an
IPv4/IPv6 pair; conflicting existing CLI flags fail closed. There is no build
host address lookup and no baked fleet address. The existing layered resolver
supplies the setting. An OCI `K3S_NODE_IP` alone remains ineffective.

**Remaining integration gap:** empty is deliberately not automatic Tailscale
selection. Installation must set the host overlay from that node's verified
mesh identity, or an operator must configure it. This change does not invent
a mesh enrollment/address-selection policy.

## Held runtime plan (not executed)

The lead's previously witnessed mesh address was `100.64.0.1` on
`tailscale0`. Fresh SSH from B550 subsequently timed out after eight seconds;
the operator then confirmed that this node was restarting. Do not poll it or
apply a pre-reboot status plan. Re-read the new boot's startup state first;
if its address naturally converges, no status repair is needed.
Consequently fresh **Node UID/resourceVersion**, effective-argv and exact
inert-environment file provenance remain mandatory pending witnesses.
Do not substitute old values or infer them from a Node name.

1. Reconnect to the verified lead. Read fresh Tailscale Self identity and
   `ip -j address`; require the intended mesh IP on the actual container's
   host-network interface. Require the same cached image ID/version and
   existing PodCIDR/data mounts. Do not pull or upgrade the image.
2. Privately back up the exact current host overlay, Quadlet and its drop-ins,
   preserving mode/owner/xattrs, plus hashes and `systemctl show` metadata.
   Identify the exact file supplying only `K3S_NODE_IP` without dumping other
   environment or secret values. Stop on unknown drift.
3. Prepare a host-only `[k3s].node_ip` override from that freshly verified
   mesh address. Generate the candidate Quadlet in a private root with the
   reviewed generator; compare the complete unit. The intended command delta
   is only `--node-ip=<mesh-IP>`. Retire only the proven inert `K3S_NODE_IP`
   entry. Preserve every other environment key, option and mount.
4. **Coordinator review is required before any activation.** A separately
   authorized scoped reload/container replacement must retain datastore,
   PodCIDR, Node identity, image ID and all unrelated services/sessions.
   Confirm the real server process argv contains exactly the intended
   `--node-ip`, and the corresponding interface still carries that address.
5. If the same inherited stale status still prevents startup, perform a new
   bounded read-only GET of that existing Node (at most eight one-second
   attempts). Save its complete JSON privately with mode0600; emit only
   name/UID/resourceVersion/addresses/PodCIDR metadata for review. Capture a
   second immediate GET before applying; require the reviewed UID, name,
   PodCIDR, old InternalIP and all other addresses unchanged. Require an
   independently witnessed effective server argv and interface match from
   step4. Stop if any precondition differs.
6. Prepare **one JSON Patch to the `status` subresource**. Test the fresh UID,
   resourceVersion, entire addresses list, PodCIDR, and PodCIDRs when present;
   replace only the existing InternalIP entry's `address`. The recipe below
   creates the patch but performs no API write. Review the patch and fresh
   witnesses before separately authorizing its application. A test conflict
   requires a new read/review, never a blind retry.

The patch builder's inputs are a private fresh Node snapshot, the explicitly
reviewed UID/resourceVersion/old IP/new IP/PodCIDR, and a private output path.
Values are command arguments only for this non-secret network metadata:

```python
import ipaddress, json, os, pathlib, sys
snapshot, uid, rv, old_ip, new_ip, pod_cidr, output = sys.argv[1:]
n = json.loads(pathlib.Path(snapshot).read_text())
assert n['metadata']['name'] == 'mios-system'
assert n['metadata']['uid'] == uid and n['metadata']['resourceVersion'] == rv
assert n['spec']['podCIDR'] == pod_cidr
ipaddress.ip_address(new_ip)
a = n['status']['addresses']
indices = [i for i, x in enumerate(a) if x['type'] == 'InternalIP']
assert len(indices) == 1 and a[indices[0]]['address'] == old_ip
assert old_ip != new_ip
patch = [
    {'op': 'test', 'path': '/metadata/uid', 'value': uid},
    {'op': 'test', 'path': '/metadata/resourceVersion', 'value': rv},
    {'op': 'test', 'path': '/spec/podCIDR', 'value': pod_cidr},
    {'op': 'test', 'path': '/status/addresses', 'value': a},
]
if 'podCIDRs' in n['spec']:
    patch.append({'op': 'test', 'path': '/spec/podCIDRs',
                  'value': n['spec']['podCIDRs']})
patch.append({'op': 'replace',
              'path': f'/status/addresses/{indices[0]}/address', 'value': new_ip})
fd = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
with os.fdopen(fd, 'w') as f:
    json.dump(patch, f, indent=2)
    f.write('\n')
```

After separate approval only, the concrete API invocation is:

```sh
podman exec -i mios-k3s kubectl --kubeconfig=/etc/rancher/k3s/k3s.yaml \
  patch node mios-system --subresource=status --type=json \
  --patch-file=/dev/stdin --request-timeout=2s < "$private_reviewed_patch"
```

The reviewed private patch enters only this command's stdin; no mount or
credential transfer is needed. Kubernetes credentials stay on the node.
This patches the existing object, preserving Hostname/other addresses,
all annotations/labels/conditions/capacity, Node UID, PodCIDR and datastore.
Do not delete/recreate the Node, replace the whole status, alter the DB, clear
the datastore, disable network policy, change security enforcement or upgrade
the image as part of this repair.

After an approved patch, read back and compare UID/PodCIDR/other addresses and
unrelated status fields; observe normal controller updates separately. Require
the explicit server node-IP and Node InternalIP to agree with the interface,
network-policy fatal to stop, and the same container instance to survive
several prior restart intervals. Report additional failures independently.

## Verification and provenance

Focused Rust tests cover layered host precedence and actual rendered argv,
dual stack, idempotence, absent/empty settings with an inert OCI env control,
the actual upstream flag contract, address/typing/injection rejection, and
conflicting or duplicate long/short flags. Run in the admitted MiOS-DEV builder:
`cargo test --locked -p mios-gen k3s_node_ip`. This also runs the native
integration test, which invokes `tests/fixtures/k3s/node_ip_check.py` with
`env!("CARGO_BIN_EXE_mios-gen")`; the helper is not a standalone Python suite.
To run only that actual CLI control, use
`cargo test --locked -p mios-gen --test k3s_node_ip`.

Native verification now passes in the real admitted MiOS-DEV container,
UID1000, with an isolated source worktree and Cargo target. The resource-only
entrypoint recorded30909MiB host availability against the unchanged12288MiB
floor and the16GiB container limit; it used no custom build lock. Rustfmt ran
on the owned file. All three focused Rust tests pass, and the actual compiled
CLI integration passes layered host projection, absent/empty/inert-env and
invalid/conflicting controls. A functioning unpatched generator successfully
runs the same fixture but omits the required flag, proving the negative
consumer control. No host build or live K3s action was run.

The first native test run correctly rejected an incomplete render fixture
under Law6. The fixture now declares the same root User/Group and explicit
privileged roster as the actual K3s spec; the security guard was preserved.
Both the final native test and real CLI fixture use that valid declaration.

Actual receipts: `/var/tmp/mios-native-builder/receipts/mios-k3s-node-address-fixture`
on the lead, and `mios-x870e-startup-parallel-observe.json` under the cloud
recovery scratch root. The final formatted Rust source SHA256 is
`27ac5ae2253e0695cf0080586ecfdc3c9a12b9a4dd3e5de7fe51ec8d29f49368`;
the CLI fixture SHA256 is
`2f09cb9ce4ad663e12520c90bf8792a49ebc30bd9f716bb86d9cbacc89678756`.
The pre-format source checkpoint db772f109 remains reachable through the
private `refs/mios/build-k3s-node-address` ref; preserve that worktree/ref and
its artifact target during later fleet convergence.
