<!-- AI-hint: The ONE IDE (mios-ide): code-server serving the full MiOS devcontainer image, rootless as the operator on every Blade, node and MiOS-DEV whose role grants it -- the image, the unit, the login and its retrieval, persistence, cgroup bounds, the mios-agents split, and how to check it. -->
# The MiOS IDE (`mios-ide`)

The IDE is code-server running **inside the full MiOS devcontainer image**, so its
terminal is a MiOS userland with every toolchain the image bakes, opened on every
MiOS repository at once. It is configured in `mios.toml [ide]`.

## What runs

| Piece | Source |
|---|---|
| Image `[ide].image` | on a small disk the compact base (below); otherwise the devcontainer (`[build.images.devcontainer]`: `.devcontainer/Containerfile` FROM `[image].ref`, tagged `[image].dev_local_tag`) plus the IDE layer `/usr/share/mios/ide/Containerfile` |
| code-server | the `[image.sidecars].code_server` pin with both `[theme.edge]` workbench bake patches: kept from the full image when it is that release and verifies, else laid in from the pinned upstream release and patched; the build fails if the patches do not verify |
| Unit | the user Quadlet `mios-ide` (`[containers.mios-ide]`, `[quadlets.scope].user`), in the operator's user manager (the operator lingers, so it starts at boot) |
| Who and where | `miosd ide allowed` (its ExecCondition): `[ide].enabled`, the operator's own account (`[identity].username`), and the capability `[blade.requires].mios-ide` names (`service-plane`: every Blade and node archetype except a seat, and MiOS-DEV) |
| Network | `[network].loopback:[ports].code_server` only; the tailnet reaches it through `[tailscale.serve.routes.code_server]` (on MiOS-DEV, the Windows host's forward of `code_server`) |
| Privilege | rootless, `UserNS=keep-id`: the image's passwordless sudo is root of the operator's user namespace, never of the host |
| cgroup | `[ide].memory_high`, `memory_max`, `cpu_weight`, `io_weight` on the unit, so the AI lanes keep serving |

## On a small disk

The full image needs about 23 GB of download and 49 GB unpacked. `[ide].flavor` decides which
image the IDE runs; `miosd build-if-missing ide` reads it at every start:

| `[ide].flavor` | Image |
|---|---|
| `auto` (default) | the full image when `[image].ref`, the devcontainer or a full IDE image is already in the store, or the store has `[deployment.cloud].min_free_gb` free; else the compact one. A compact IDE stays compact. |
| `full` / `compact` | always that one |

The compact IDE is `[ide.compact]`: Fedora (`base_image`) with `packages` (git, gh, Python, Node,
ripgrep, the C, C++ and Rust compilers, a podman client that talks to the operator's own podman
through its socket), built from `/usr/share/mios/ide/compact.Containerfile`, with the same
IDE layer, login, settings, data and mounts on top: about 2.7 GB. The MiOS tree is the host's,
mounted as for the full image. Each compact image carries the digest of what it is built from
(label `os.mios.ide.compact`); a start after an update that changed it rebuilds the compact
image, and never swaps it for the full pull.

No build begins that the disk cannot hold, measured right before each build (the compact base
and the IDE layer each check again): the log says how much is free and which key asks for more (`[ide.compact].min_free_gb`, or `[deployment.cloud].min_free_gb` for a full image whose
`[image].ref` is not in the store yet). When a newer image cannot be built, for lack of disk or
network, the IDE starts with the image it has.

## Containers

The IDE works with the person's own rootless podman on the host, in both images. The unit mounts the
podman socket of the user manager (`podman.socket`, started with the IDE) and sets `CONTAINER_HOST` to it,
so `podman` in the IDE terminal and the Container Tools extension (`ms-azuretools.vscode-containers`,
`[ide.extensions].tools`, from Open VSX) see the same containers, images and volumes as a terminal at the
screen. The settings choose podman as its client (`containers.containerClient`).

The image starts code-server through the agent hook (`mios-ide-agents start`), which installs the
`[ide.extensions]` into the IDE's extensions folder and refreshes them at each start. The hook reads the
SSOT and `mios-gen` of the host's deployed root, mounted at `MIOS_IDE_ROOT`, so the compact image needs
no copy of them.

A remote desktop has a runtime directory of its own; its programs reach the same podman through
`CONTAINER_HOST` too (`[desktop.nested.targets.headless.env]`).

## Persistence and the workspace

Everything the IDE keeps is under `[paths].var_ide_dir` (tmpfiles.d, the operator's):

- `.config/code-server/config.yaml` -- the login (written by `mios-credential apply code_server`);
- `.local/share/code-server/` -- settings, keybindings, snippets, global state and extensions;
- `[ide].workspaces_dir` -- the `[workspace].repos` checkouts, mounted at `[workspace].root`.

The deployed root is mounted at `<[workspace].root>/<[workspace].primary>`, and code-server
opens `[ide].open`, the multi-root workspace of all of them. At every start
`miosd ide prepare` merges the SSOT code-server settings (`.dotfiles/code-server/settings.json`,
or its byte copy in the image's skel) into the IDE's settings -- only keys the IDE lacks, never
replacing the operator's -- and clones any missing checkout; a failed clone only warns.

## The login

The `code_server` credential surface writes code-server's argon2 `hashed-password`. It is the
operator's mios.html login; while that is still the published vendor default, the IDE gets a
login generated once and kept 0600 root instead. Nothing prints it by default:

```sh
sudo mios ide credentials          # the login name and where the secret comes from
sudo mios ide credentials --show   # also prints a GENERATED login (never the operator's own)
```

`miosd ide prepare` refuses to start code-server until the login is applied, so code-server never
writes a plaintext password of its own.

## mios-agents

`mios-agents` keeps the A2O war room (tmux, the agent CLIs, `mios-a2o`) and serves no
editor. Its former code-server state is imported once, copy-only, at the IDE's first start
(`[ide].migrate_from`); see `/usr/share/mios/agents/ACTIVATION.md`.

## Open in an editor app

The Portal's "Open in IDE" (Remote desktops) offers two targets from `[portal.home.ide_open].targets`, each as a
`vscode://` and a `vscodium://` link:

- **This machine**: the editor's Remote-SSH connects to the machine's sshd (`[ports].ssh`) and opens
  `/mios.code-workspace` with the machine's own tools.
- **IDE container**: the editor connects to `[ports].ide_ssh` on the same MagicDNS name and opens `[ide].open` inside the
  container, with code-server's tools and its `/workspaces` folders.

VS Code's Remote-SSH and VSCodium's Open Remote - SSH take only a host, a user and a port from a link: a ProxyCommand
(for example `podman exec`) would have to sit in the device's own `~/.ssh/config`, and VS Code's attach-to-container
link exists only in VS Code with its container extension, not in VSCodium. So the container answers ssh itself
(`[ide.ssh]`): `mios-ide-ssh.socket` (the operator's user socket, loopback only, published on the tailnet by
`[tailscale.serve.routes.ide_ssh]`) starts, for every connection, `sshd -i` inside the running container as the operator
(`podman exec -i`, no root). It takes keys only: the keys in the operator's `~/.ssh/authorized_keys` on the host, copied
at each connection. The container's host key is made once in `[ide.ssh].state_dir`. Check it with
`systemctl --user status mios-ide-ssh.socket` and `/usr/libexec/mios/mios-ide-ssh args`.

The editor installs its server in the home it connects to (`~/.vscode-server`, `~/.vscodium-server`). fapolicyd lets the
owner's login run programs from those two folders only (`[security.fapolicyd_apps].editor_servers`); the rest of the
home stays blocked. On an iPhone or iPad the button copies the phone client's command and opens Blink Shell.

## Checking it

```sh
mios ide status                       # allowed here?, the login state, and the [remote.apps] "ide" row
systemctl --user status mios-ide      # as the operator
journalctl --user -u mios-ide
```

That row is the `apps` half of the availability report the session selector and the Portal
read (`[remote.apps]`, `tools/native/mios-service-core/src/remote_avail.rs`; the IDE is no
desktop session type, so it has no Guacamole connection): the Quadlet installed, the role's
capability marker, `[ide].enabled`, the Windows forward on a WSL guest, and -- probed on the
host -- whether anything listens on `[ports].code_server`.
