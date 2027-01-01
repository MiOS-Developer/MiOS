<!-- AI-hint: What K3s runs on a MiOS machine and what Podman keeps, and how to clean a machine whose K3s was handed second copies of the services. -->

# K3s on MiOS

**A service runs under Podman or under K3s, never both.**

| Runs under | What |
|---|---|
| Podman | Every MiOS service in `[containers.*]` of `mios.toml`: Open WebUI, the models, PostgreSQL, AdGuard, web tools and the rest |
| K3s | Its own parts (CoreDNS, metrics-server, local-path-provisioner) and what you start in it yourself |

K3s itself is the container `mios-k3s`. The native `k3s.service` is off and stops the container when it starts.

K3s starts every `.yaml`, `.yml` and `.json` file in its `server/manifests` folder. MiOS puts none there.
Files for K3s will be generated from `mios.toml` when the first service moves (ADR-0031). That service's Podman unit goes off first.

Keep this folder free of such files: `/usr/share/mios/k3s-manifests` points here, and an older `mios-k3s.container` in `/etc` still gives it to K3s.

## Preview the shared service image

From the repository root, inspect the build and the command for one service.

```bash
usr/libexec/mios/mios-venv-images check --root .
usr/libexec/mios/mios-venv-images build --root . --dry-run
usr/libexec/mios/mios-venv-images run --root . --service agent-pipe --dry-run
```

The build uses the local core image named by `[image].core_local_tag` and
requires its installed runtimes. Run the build in MiOS-DEV. The shared image
has no default command. Each service uses its own host unit's argument list,
account and working directory. The historical `prefilter` key selects the
model router, and `daemon-agent` runs inside the existing daemon.

Even a single-service request checks the entire roster in
`[k3s.venv_images].required_services`. Before switching a workload, compare
the host and container on distinct, reachable endpoints with
`verify-v1 --service NAME --host-url HOST --image-url IMAGE`. The default
probe is `/v1/models`. The policy arbiter and MCP use their own health paths.
Dry runs do not start services or establish runtime parity.

## Clean a machine that has the second copies

They are the pods `mios-ai`, `mios-node` and `mios-system`. They ended and stay down. Keep this order:
K3s starts them again if they are deleted while it still has their files.

Run as root, one block at a time, in the same shell. This keeps volumes, secrets, the Podman services and everything else in K3s.

1. Save, with K3s stopped:

   ```bash
   umask 077; F=/etc/containers/systemd/mios-k3s.container; B=/var/backups/mios-k3s
   podman exec mios-k3s kubectl get pods,pv,pvc -A
   mkdir "$B" && cp -a "$F" "$B/" && systemctl stop mios-k3s &&
     tar -C /var/lib/rancher/k3s --selinux --xattrs -czf "$B/server.tgz" server && echo saved
   ```

   Go on only after `saved`. Without it, run `systemctl start mios-k3s` and stop here.

2. Take the files away from K3s and start it:

   ```bash
   sed -i '\#/usr/share/mios/k3s-manifests#d' "$F"; restorecon "$F"; systemctl daemon-reload; systemctl start mios-k3s
   timeout 300 sh -c 'until podman exec mios-k3s kubectl get --raw /readyz; do sleep 5; done'
   podman exec mios-k3s ls /var/lib/rancher/k3s/server/manifests
   ```

   The list must not show a file whose name starts with `mios-`. If it does, stop here.

3. Delete the ended pods and the notes K3s kept about their files:

   ```bash
   podman exec mios-k3s kubectl delete pod -n default --ignore-not-found --timeout=60s mios-ai mios-node mios-system
   podman exec mios-k3s kubectl delete addons.k3s.cattle.io -n kube-system --ignore-not-found --timeout=60s mios-ai mios-node mios-system mios-webtools
   ```

4. Restart K3s and look again after two minutes. Only `kube-system` pods and your own may be there:

   ```bash
   systemctl restart mios-k3s; sleep 120; podman exec mios-k3s kubectl get pods -A
   ```

**Go back:** put the old file and the old data back together. The old file alone starts the second copies.

```bash
systemctl stop mios-k3s; mv /var/lib/rancher/k3s/server /var/lib/rancher/k3s/server.new
tar -C /var/lib/rancher/k3s --selinux --xattrs -xzf /var/backups/mios-k3s/server.tgz
cp -a /var/backups/mios-k3s/mios-k3s.container /etc/containers/systemd/; systemctl daemon-reload; systemctl start mios-k3s
```

## Use the MiOS file again instead of a local one

Do this when `/usr/share/containers/systemd/mios-k3s.container` has `Exec=server`, and also `--node-ip` if this machine sets `[k3s].node_ip`.
To go back, move the file back and repeat the last line.

```bash
mkdir -p -m 0700 /var/backups/mios-k3s; systemctl restart mios-secret-init
mv /etc/containers/systemd/mios-k3s.container /var/backups/mios-k3s/local.container
systemctl daemon-reload; systemctl restart mios-k3s
```

## Game-offload / RomM audit CLI (`mios-gen`)

`mios-gen romm-preview` (alias: `mios-gen game-offload-audit`) provides a preview-only, fail-closed audit surface backed by `tools/native/mios-gen/src/k3s.rs`. It never emits K3s workloads, mutates runtime state, or exposes secrets.

```bash
# Validate [services.romm] policy from the layered SSOT root
mios-gen game-offload-audit --root / --action validate

# Verify fail-closed image digest guard
mios-gen game-offload-audit --root / --action verify-digest

# Preview per-account save-path isolation or launch descriptor
mios-gen game-offload-audit --root / --action resolve-save --account-id <acct> --game-id <game> --kind save
mios-gen game-offload-audit --root / --action descriptor --mode <mode> --account-id <acct> --game-id <game>

# Validate a bounded JSON policy object from stdin (mutually exclusive with --root)
mios-gen game-offload-audit --stdin-json --action validate < policy.json
```
