<!-- AI-hint: Portability contract for the MiOS devcontainer harness: one Containerfile image, its lifecycle scripts, and how Codespaces and cloud shells bring the MiOS, mios-bootstrap and -dev-loop workspace up. -->
# MiOS devcontainer harness — portability contract

The committed `devcontainer.json` is the portable MiOS development baseline.
It provisions the MiOS, mios-bootstrap, -dev-loop, and mios-micro workspace layout and initializes
the development core for the published-image profile. GitHub Codespaces can
also select the Fedora source profile below.

## Canonical published-image profile

`Containerfile` layers only account and container wiring on `[image].ref`.
Packages, toolchains and application payloads belong to the OS pipeline.
mios-bootstrap and -dev-loop carry byte-identical copies of this Containerfile;
edit this source and synchronize its mirrors.

The checkout's `[identity].username` projects
`build.args.MIOS_IDENTITY_USERNAME`. Neither published-image profile names a
`remoteUser`: the Containerfile ends with `USER ${MIOS_IDENTITY_USERNAME:-1000}`,
and the Dev Containers CLI attaches as that image user, so a container only
ever attaches as an account its own image created. If the checkout's identity
changes after the build, `boot-mios-systems.sh` stops `create` and `start`
with a rebuild instruction instead of running as the old account.
`mios-gen sync-dotfiles --check` reports a literal `remoteUser` as drift.
The build materializes sysusers before
requiring the account, preserves UID 1000, initializes its home and workspace,
and validates noninteractive development sudo policy. A known image identity can be
renamed to the selected checkout identity while keeping its UID and group
membership. Subordinate UID/GID mappings follow that account for rootless
container builds. An unrelated account occupying UID 1000 fails the build.
The development session runs as that account, never as root.

The wrapper requires the base image to provide executable
`/usr/libexec/mios/mios-toml-get` and
`/usr/libexec/mios/mios-subuid-alloc` before any account changes. Missing
helpers require a current full MiOS image from the OS pipeline. Rebuilding
the thin wrapper cannot add the missing OS payload. During a registry
migration, `[image].name` identifies the publication target while
`[image].ref` remains the released consumer reference until the new image
is published and verified; source account tests do not prove that a retained
registry image provides these helpers.

Both image publishers run the wrapper's exact account instruction in the
newly built MiOS image, then attach as the configured user and check UID 1000,
the home, workspace access and noninteractive sudo. The gate also compares
`/usr/share/mios/source-revision`, written from the build context's Git
commit, with the publishing checkout. An inherited OCI revision label is not
the source proof. Publication requires a clean tracked checkout and an image
`source-state` of `clean` from the copied tracked build inputs. A local build
with tracked changes remains possible and records `dirty`; that image cannot
pass publication. The smoke creates its private container before installing
cleanup and starting it, so a failed start removes only that created ID.
A failed smoke blocks publication; it does not start sidecars or update a
running Codespace.

## Fedora source overlay in GitHub Codespaces

When the released MiOS image is unavailable, select the **MiOS Fedora Codespace
(source overlay)** devcontainer configuration. The normal
`.devcontainer/devcontainer.json` and its published-image account contract are
unchanged. For a new Codespace, use the configuration picker or:

```sh
gh codespace create --repo MiOS-Developer/MiOS --branch "$MIOS_PROFILE_BRANCH" \
  --devcontainer-path .devcontainer/codespaces/devcontainer.json
```

This profile runs on Fedora and applies the checked-out MiOS root overlay on
each start, builds the matching native TmuxOS programs, and installs OpenCode.
Open `/workspaces/MiOS/mios.code-workspace` for the existing MiOS multi-root
IDE. The hook restores missing sibling checkouts only and never updates or
duplicates an existing one. It reports an inaccessible sibling instead of
overwriting the workspace. The integrated terminal starts a fresh IDE client
of MiOS TmuxOS; the Python extension defaults to Fedora's Python 3.13. For an
existing editor session that saved an invalid interpreter, use **Python:
Select Interpreter** and choose `/usr/bin/python3.13` once.

The Fedora source profile is a userspace development environment, not a boot
of a signed MiOS image. It does not promise host systemd, hardware services,
or cluster sidecars.

### Reuse the shared service base

GitHub Codespaces uses `ghcr.io/mios-developer/mios-base:latest` for this
profile. Rebuild to pick up changes. The repository needs package read access.
For a reproducible build, override `MIOS_CODESPACES_BASE` with a verified digest.
A standalone Containerfile build without that argument starts from Fedora 45.
For a local image check, use

```sh
podman build --build-arg "MIOS_CODESPACES_BASE=${MIOS_BASE_REF:?set the verified image reference}" \
  -f .devcontainer/codespaces/Containerfile .devcontainer/codespaces
```

The parent must identify as Fedora, provide DNF 5 and leave the developer
name and UID 1000 free. The shared image must also provide the MCP server,
its Python runtime and the native tmux-mcp executable. The profile clears a service entrypoint, installs its
development tools and exercises the unprivileged account before editor
attachment. The existing Codespaces startup still builds the native tools
and checks Tmux OS from the mounted checkout. A successful image build
alone does not qualify that runtime. Keep the full published MiOS image
for the primary profile and artifact builder.

## Recovering a missing-account startup

An error such as `unable to find user user: no matching entries in passwd file`
occurs before post-create commands can run. Creating an account in
`postCreateCommand` cannot repair that attach path. The recovery container is a
separate fallback environment; its account list does not describe the failed
MiOS image. A container created while `devcontainer.json` still named a
`remoteUser` keeps that name in its stored metadata, so it needs one full
rebuild; containers created after that attach as their image's own user.

Keep source changes and required files under `/workspaces`, update the checkout
to the repaired configuration, then perform a full container rebuild. A
reconnect or start of an existing container keeps its old passwd database and
image metadata. GitHub documents that a rebuild preserves the workspace; state
outside that workspace needs to be saved separately.
[Codespaces rebuild documentation](https://docs.github.com/en/codespaces/developing-in-a-codespace/rebuilding-the-container-in-a-codespace)

From an authenticated operator terminal, a full rebuild can also be requested
for the selected codespace:

```sh
gh codespace rebuild --codespace <codespace-name> --full
```

The cloud-shell launcher checks the selected image and account before running
lifecycle commands. It refuses an existing container made from an older image
and leaves that container intact. Preserve its non-workspace state before
recreating it from the rebuilt image; the source checkout remains in its bind
mount.

## Applying the source recovery on main

PR #65 repairs the missing post-start harness probe and the native tool
installation/selection path. After that PR is merged, use `main` as the source
for an existing Codespace. Save unpublished changes and required state under
`/workspaces` before changing its checkout; inspect `git status` first. With a
clean checkout and a local `main` that can fast-forward:

```sh
git fetch origin main
git switch main
git merge --ff-only origin/main
```

If the checkout is dirty or main has diverged, preserve that work and reconcile
it in a separate worktree rather than resetting it. From an authenticated
operator terminal, rebuild the selected Codespace after its checkout is updated:

```sh
gh codespace rebuild --codespace fluffy-trout-p7rwx5jj9r55f67qr --full
```

A rebuild uses the selected released MiOS base image plus the checkout's
lifecycle scripts. If the log reports missing base-image account helpers or
payloads, the OS image publication must succeed first; the thin wrapper cannot
supply them. Rebuilt catalog executables install under `/opt/mios/bin`. Both
profiles prepend that path for editor processes and select it through
`MIOS_NATIVE_BIN_DIR`; the lifecycle does the same after installation succeeds.

A managed cloud executor's outbound proxy policy is a separate environment
setting. Committing this repository or merging the PR does not change that
policy. A CONNECT denial for `api.github.com` occurs before GitHub authentication;
enable that domain through the environment configuration before using the
Codespaces API from such an executor. Do not disable the proxy or TLS checks.

## Development-safe MiOS core

The image includes rootless Podman/Quadlet networking dependencies and the
agent-pipe runtime at `/usr/lib/mios/agents/.venv`, matching the MiOS service
contract. Post-create applies the complete MiOS root overlay, initializes the
developer's MiOS state directories, and builds both upstream native Rust
workspaces. Their release binaries are available from `/opt/mios/bin`, while
the in-tree release targets remain available to the normal `just` preflight
checks.

Every Dev Container start runs `boot-mios-systems.sh start`, which reapplies the
root overlay, incrementally rebuilds the source-matched native components, and
records the active platform contract before the verification gate runs. This
keeps resumed workspaces aligned with the checked-out MiOS system source rather
than relying on one-time creation state. The same boot step re-projects the
`.dotfiles` SSOT into the live editor `Machine/settings.json` so theme and
layout settings never drift, but the edge-to-edge terminal CSS itself
(`vscode_custom_css.imports`) is applied by the `be5invis.vscode-custom-css`
extension, which can only patch a real local workbench install. It is pinned
to run on the connecting client via `remote.extensionKind: {"be5invis.vscode-custom-css": ["ui"]}`;
after every client-side VS Code update, its own upstream docs require
re-running "Enable Custom CSS and JS" once and reloading the window — see
`docs/research/spike-vscode-edge-to-edge-terminal.md` for the full root-cause
trace. This is not automatable from inside the container.

Run `miosd --help` to inspect the native control-plane interface. Run
`mios-agent-pipe-dev` explicitly when developing the API gateway; it uses the
service-compatible runtime and checked-out source. Podman
sidecars, pgvector, inference lanes, systemd units, hardware services, and
host-security services are deliberately not started automatically. They need
host-specific privileges, devices, credentials, or persistent state and remain
explicit developer actions.

## Repo overlay workspace

`[workspace]` in the SSOT names every MiOS repo: MiOS, mios-bootstrap,
-dev-loop and mios-micro. Each `url` is exactly one `${MIOS_URLS_*}` reference
to the `[urls]` key that owns the remote, never a literal, so a remote moves in
one place. `miosd workspace` reads the resolved six-tier table (vendor < host <
user), so a repo or an identity in the operator tier applies too. The lifecycle
builds that `miosd` from this checkout first (`mios_core`), so the image's older
copy is never the one that runs.

| Command (inside the container) | What it does |
|---|---|
| `miosd workspace --root /workspaces/MiOS plan [--json]` | The resolved repos, code-workspace path, git policy and overlay layers. Changes nothing. |
| `miosd workspace --root /workspaces/MiOS sync [--offline] [--json]` | Runs on post-create and every start: clones, updates, writes git config and the code-workspace. |
| `miosd workspace --root /workspaces/MiOS code-workspace [--stdout\|--check]` | Writes, prints or checks `[workspace].root/[workspace].code_workspace`. |
| `sudo miosd workspace --root /workspaces/MiOS overlay apply\|refresh\|watch\|status [--json]\|reset` | Controls the repo overlay. |

### Checkouts

`sync` puts each repo at `[workspace].root/<name>`, which is
`/workspaces/<name>` on the workspace volume.

- **Missing repo:** cloned. The clone checks out the remote's default branch.
- **Existing checkout:** fetched, and `origin/HEAD` is re-read so a renamed
  default branch is followed. A clean checkout of that branch fast-forwards
  (`fast-forwarded` or `up-to-date`).
- **Other checkouts are only fetched and left as they are.** That covers local
  changes (`kept`), local commits that are not on the remote (`diverged`),
  another branch or a detached HEAD (`kept`), and a remote with no default
  branch (`fetched`).
- **A directory that exists but is not a checkout** is left alone (`failed`).
- **An `origin` that differs from the SSOT url** is reported, never rewritten.
  A fork stays a fork.

The local default branch always tracks `origin/<default>`.

`sync` also writes `<root>/mios.code-workspace`. It is a multi-root file with one
folder per repo, in table order, labelled from the table. The file follows the
resolved tiers, which is why it is written at run time beside the tracked
`MiOS/mios.code-workspace` projection. Open it in code-server for the whole set.

### Git identity and signing

Each checkout gets repo-local git config, so a commit made in the IDE carries the
SSOT identity whatever `~/.gitconfig` says:

- `user.name` and `user.email` come from `[identity].fullname` and
  `[identity].email`. The vendor values are neutral placeholders, and an
  operator sets their own in the user tier.
- `commit.gpgsign`, `gpg.format` and `user.signingkey` come from
  `[workspace.git]`. An empty `signing_key` unsets the key.
- `sign_commits = true` with no key is refused, because git cannot sign without
  one.

The key itself stays in the operator's agent or keyring. The SSOT carries only
its path or public half.

### What is overlaid

MiOS's repo root is the deployed FHS root, as on MiOS-DEV where `/` is a
checkout. Inside the container, `overlay apply` mounts each `[workspace.overlay]`
tree as overlayfs, top layer first:

```
/usr = scratch  /run/mios/workspace-overlay/usr/upper  tmpfs; every container write lands here
     > repo     /workspaces/MiOS/usr                   read through, never written
     > own      the container's own /usr               image plus its writable layer
/etc = the same stack, with etc/
```

- **In-place edits show at once.** An edit to a repo file that rewrites it in
  place appears at its FHS path immediately, because overlayfs reads the repo
  file itself. For example, `/workspaces/MiOS/usr/share/mios/mios.toml` is
  `/usr/share/mios/mios.toml`.
- **New files usually show at once.** The exception is a path that was looked up
  while it did not exist, because overlayfs caches the miss.
- **Replacements show after a remount.** A file replaced by rename shows only
  after the next remount. Atomic editor saves, `git checkout` and `git pull` all
  replace files this way. The lifecycle starts `overlay watch`, which remounts
  after any create, delete or rename under the trees, debounced by
  `[workspace.overlay].watch_debounce_ms`. `overlay refresh` remounts by hand.
  Both keep scratch.
- **Deletions don't propagate.** A file the repo deleted still shows from the
  container's own tree, because a lower layer cannot express a deletion. The
  exception is an `opaque` directory, where the repo's listing wins.
  `usr/lib/mios/mios.d` is opaque, so a vendor drop-in the repo removed stops
  applying (Law 13). Tier-major precedence is unchanged: the overlay changes
  what a tier holds, never which tier a file is in.
- **The overlay shows sources, not bake output.** The image's bake steps are not
  re-run. A Quadlet's `${MIOS_*}` placeholders, for example, show unrendered from
  the repo. Test rendered output with an image build.
- **Ownership comes from the checkout.** Repo files show with the checkout's
  owner (the developer account). That is why sudo policy is excluded: sudo
  refuses files that a non-root user owns.

### What is not overlaid

- **State and runtime trees:** `/var`, `/srv`, `/home`, `/root`, `/run`,
  `/tmp` and `/opt`. `trees` accepts only `usr` and `etc` (Law 1).
- **`exclude` paths,** where the container's own copy is bound back over the
  path: account databases (`passwd`, `shadow`, `group`, `gshadow`, `subuid`,
  `subgid`), `sudoers` and `sudoers.d`, `machine-id`, `etc/ssh` and
  `etc/mios/secrets.env`. Writes to them go to the container's own files, as
  they would without the overlay. If the container lacks a path and the repo
  has it, the repo's copy is hidden.
- **The runtime's own mounts** below a tree (`resolv.conf`, `hosts`,
  `hostname`), which are bound back on top after every mount.
- **The user tier** (`~/.config/mios`), the repo's `.git`, and every repo other
  than `[workspace.overlay].repo`.
- **Secrets.** No write goes through to the repo, so a container write such as
  a password change or a host key never becomes a repo file.
- **The host.** The mounts live only in the container's mount namespace.
  `overlay` refuses to run outside a container, which it detects from
  `/run/.containerenv`, `/.dockerenv` or `$container`.

### Reset

- `sudo miosd workspace --root /workspaces/MiOS overlay reset` unmounts every
  tree and discards scratch. The container then sees its own `/usr` and `/etc`
  again, and a running `watch` exits on its next event.
- A container restart has the same effect, and `start` mounts the overlay
  afresh with empty scratch.
- The repo needs no reset, because it is never written through the overlay.
  `git status` shows only your own edits.

### Requirements

Mounting needs `CAP_SYS_ADMIN`, so `devcontainer.json` adds it with `capAdd`.
Under rootless Podman the capability is confined to the container's user
namespace. Some hosts also need a local, uncommitted run argument, added the
same way as the hardware passthrough below:

- **Docker with AppArmor's default profile:** `--security-opt apparmor=unconfined`.
- **An SELinux-enforcing Podman host:** `--security-opt label=disable`.

Without mount permission, `overlay apply` fails with that hint and the
`install-root-overlay.sh` link merge covers `usr/` and `etc/` as before.
`tests/test-workspace-overlay-dryrun.sh` runs the whole contract in a throwaway
container: an edit at its FHS path, writes kept out of the repo, excluded and
runtime paths, and reset.

## Mobile portrait workbench

The Dev Container and its two workspace files default to Dark Modern with a
top Activity Bar, one primary side bar, a full-width bottom panel, horizontal
editor splits, word wrap, and larger editor and terminal text. This preserves
usable vertical space and touch targets in portrait remote sessions. VS Code
does not detect or rotate its layout for device orientation; users can still
override these defaults from the layout controls or their user settings.

## Platform-aware connection bootstrap

`.devcontainer/boot-mios-systems.sh create` records the detected platform and
portable profile in `~/.config/mios/devcontainer.env` during post-create.
The same lifecycle entrypoint runs ordered startup checks with `start`;
`platform` remains available as a focused setup mode.
GitHub Codespaces runs the Dev Container lifecycle automatically. Google Cloud
Shell can run a persistent `$HOME/.customize_environment` bootstrap at VM
start, while Oracle Cloud Shell retains standard shell initialization in its
persistent home; neither cloud shell automatically applies a repository's
Dev Container configuration by itself.

`.devcontainer/cloud-shell/bootstrap.sh install` installs the portable
Dev Containers launcher once under persistent `$HOME/.local`; use
`mios-cloud-shell up` from a later shell connection to create or update the
portable development environment. See
[Cloud Shell bootstrap](cloud-shell/README.md) for the provider-specific
details.

## Privileged artifact-builder profile

Use `.devcontainer/artifact-builder/devcontainer.json` on a trusted,
self-managed Podman/Docker host to run `just raw`, `just iso`, `just qcow2`,
or `just vhdx`. The profile enables privileged nested Podman and persistent
container storage for `bootc-image-builder`. The portable default supports
development, validation, and OCI workflows but does not claim that restricted
cloud platforms can locally produce privileged disk artifacts.

The privileged profile does not hardcode GPU, KVM, or host-specific device
mappings. Hardware-dependent checks remain conditional, and artifact builds
that need a particular device must request it explicitly.

## Adding local hardware passthrough (not committed)

If you are running this devcontainer on a MiOS-Metal Blade or another host
with KVM/NVIDIA passthrough available, add the extra `runArgs` in your local,
uncommitted Dev Containers configuration (for example your editor's
per-user `devcontainer.json` override, or a Podman CLI wrapper you keep outside
the repository). Do not add unconditional hardware-specific device mappings to
the committed configuration.
