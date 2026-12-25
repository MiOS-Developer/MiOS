<!-- AI-hint: The ONE IDE (mios-ide): code-server serving the MiOS core devcontainer image, rootless as the operator on every Blade, node and MiOS-DEV whose role grants it -- the image, the unit, the login and its retrieval, persistence, cgroup bounds, the mios-agents split, and how to check it. -->
# The MiOS IDE (`mios-ide`)

The IDE is code-server running **inside the MiOS core devcontainer image** (the core
profile, `[profiles.core]`, TmuxOS included), so its terminal is a current MiOS userland, opened on every
MiOS repository at once. It is configured in `mios.toml [ide]`.

## What runs

| Piece | Source |
|---|---|
| Image `[ide].image` | the devcontainer (`.devcontainer/Containerfile`, the `[build.images.devcontainer]` recipe) FROM the core image, tagged `[ide].devcontainer_tag`, plus the IDE layer `/usr/share/mios/ide/Containerfile` |
| Base | `[ide].base_local_key` (`[image].core_local_tag`, made by `just build-core` on MiOS-DEV) when the local store has it, else `[ide].base_ref_key` (`[image].core_ref`, published by CI); a newer local core rebuilds both layers |
| code-server | the `[image.sidecars].code_server` pin with both `[theme.edge]` workbench bake patches: kept from the base when it is that release and verifies, else laid in from the pinned upstream release and patched; the build fails if the patches do not verify |
| Unit | the user Quadlet `mios-ide` (`[containers.mios-ide]`, `[quadlets.scope].user`), in the operator's user manager (the operator lingers, so it starts at boot) |
| Who and where | `miosd ide allowed` (its ExecCondition): `[ide].enabled`, the operator's own account (`[identity].username`), and the capability `[blade.requires].mios-ide` names (`service-plane`: every Blade and node archetype except a seat, and MiOS-DEV) |
| Network | a private socket in `[ide].web_dir` only. The Portal's process serves `[network].loopback:[ports].code_server` (`mios-ide-web.socket`), asks for the MiOS sign-in and passes the request on; the tailnet reaches it through `[tailscale.serve.routes.code_server]` (on MiOS-DEV, the Windows host's forward of `code_server`) |
| Privilege | rootless, `UserNS=keep-id`: the image's passwordless sudo is root of the operator's user namespace, never of the host |
| cgroup | `[ide].memory_high`, `memory_max`, `cpu_weight`, `io_weight` and the IDE service's `CPUQuota` keep the AI lanes and cluster services responsive |

`[containers.mios-ide.Service].CPUQuota` defaults to four logical CPUs' worth of time (`400%`),
shared by the IDE and its child processes, including extension searches,
integrated terminals, and the initial image build. The quota is a ceiling;
`cpu_weight` still governs relative priority under contention. Extensions
that run their own file walkers may ignore editor search exclusions, so
narrow their workspace when possible. The quota protects the rest of the
host even when an extension ignores those exclusions.

## Refreshing the IDE to the current source

On MiOS-DEV, build the core image from the checkout and restart the unit; `miosd build-if-missing
ide` sees the newer local base and rebuilds the devcontainer and IDE layers:

```sh
just build-core                       # tags [image].core_local_tag
systemctl --user restart mios-ide
```

If the registry refuses `[image].core_ref` (HTTP 403 on the bearer token: the package is private
or unpublished), the IDE still builds from the local core image; without either, the unit fails
naming the ref.

## Persistence and the workspace

Everything the IDE keeps is under `[paths].var_ide_dir` (tmpfiles.d, the operator's):

- `.local/share/code-server/` -- settings, keybindings, snippets, global state and extensions;
- `[ide].workspaces_dir` -- the `[workspace].repos` checkouts, mounted at `[workspace].root`.

Every one of them, `[workspace].primary` included, is the operator's own clone, so files save and git
works. The deployed root is mounted read-only beside them at `[ide].system_root`. code-server opens
`[ide].open`, the canonical multi-root workspace beside the checkouts. Core and devcontainer images carry the generated workspace definition; it does not embed private checkout content or credentials. The runtime preparation seeds the same workspace in the persistent mount (without replacing an existing operator file), and clones missing repos from [workspace].repos. A fresh bare image carries the definition until the normal IDE/devcontainer lifecycle hydrates the checkouts. At every start
`miosd ide prepare` merges the SSOT code-server settings (`.dotfiles/code-server/settings.json`,
or its byte copy in the image's skel) into the IDE's settings -- only keys the IDE lacks, never
replacing the operator's -- and clones any missing checkout; a failed clone only warns.

## Start page and mobile keyboard

The MiOS Workspace extension is seeded in the IDE's actual extension directory.
The default opens **MiOS Home**, not a maximized terminal. Set `mios.startInTerminal`
to true if you prefer to start directly in TmuxOS.

With Blink Code on iOS, connect to the MiOS mesh and run `code <IDE HTTPS URL>`
in Blink's local shell. Use the editor shortcuts projected from `[keybindings]`:
Ctrl+Alt+H (home), T (terminal), N (new terminal), A (AI), G (agents), M (monitor),
P (command palette), O (quick open), F (search), E (Explorer), S (source control).
The desktop's Ctrl+Alt+Shift+T/A/G/M aliases invoke the same system actions.
Ctrl+B remains the TmuxOS prefix while a terminal has focus. If an iOS/Blink
shortcut intercepts a combination, reassign that app shortcut in Blink's
Config > Keyboard > Blink Shortcuts; the server cannot change a local app's settings.
Existing custom editor bindings are retained when missing global shortcuts are seeded.

## Sending changes upstream
In the IDE's terminal, after `gh auth login` once:
```sh
mios sync --dry-run                  # what would be sent, for every checkout
mios sync "Fix the dock sign-in"     # commits to mios-fix-the-dock-sign-in and opens a draft pull request
mios sync --from-system --dry-run    # edits made on the running system that upstream lacks
```
It never pushes to the default branch. `[workspace.push]` sets the branch prefix and the paths that
are never sent; a line that looks like a credential stops it. `--from-system` merges the system's
own edits under `/usr` onto the checkout; `/etc` and the rendered units are the host's and stay.

## Podman in the IDE
Rootless podman cannot nest in the IDE's container, so `podman` and the Containers view drive the
operator's own podman through its user socket (`podman.socket`, mounted at `[ide].podman_dir`) --
never root's. Whoever can open the IDE can therefore act as the operator on that host.

## The login

The IDE is behind the MiOS sign-in: the same account as on the Portal, administrators only, because
whoever opens the IDE acts as the operator. Signing out, or losing the administrator role, closes an
open IDE within seconds. An address asks once per browser, since the sign-in belongs to one address.

code-server asks for nothing itself and listens on no port. Its socket is in `[ide].web_dir`, the
operator's directory with the group `mios-agent-pipe`, which only the Portal's process is in.
`miosd ide prepare` refuses to start code-server while that directory is open to anyone else.

## mios-agents

`mios-agents` keeps the A2O war room (tmux, the agent CLIs, `mios-a2o`) and serves no
editor. Its former code-server state is imported once, copy-only, at the IDE's first start
(`[ide].migrate_from`); see `/usr/share/mios/agents/ACTIVATION.md`.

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
