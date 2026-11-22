<!-- AI-hint: Reviewed host Open Terminal installation, native shell adapter, limits, and reproduction evidence. -->
<!-- AI-related: etc/mios/mios.d/58-open-terminal.toml, etc/systemd/system/mios-open-terminal.service, tools/native/mios-open-terminal-shell.rs, .devloop/handoff/mios-open-terminal-native.json -->

# Open Terminal host integration

The host runs official Open Terminal 0.17.21 in the isolated
`/usr/lib/mios/open-terminal/.venv`, bound to loopback port 8330. Open WebUI's
admin-only `mios-open-terminal` connection provides its genuine interactive
terminal panel through the existing authenticated HTTP/WebSocket proxy.
The terminal runs as the native operator with that account's supplementary
groups. It has ordinary operator file and command access; it is not a sandbox.

This commit preserves the exact reviewed host override and projected unit,
adapter source and package pins. It does not enable a service merely by being
checked out. Credentials, installed dependencies, binaries, database contents
and enable symlinks are not tracked. The image's general native build catalog
and package installer do not yet include this optional host feature: do not
claim that a fresh image build reproduces the activated host automatically.

## Configuration and native projection

`etc/mios/mios.d/58-open-terminal.toml` is the native host SSOT input.
`etc/systemd/system/mios-open-terminal.service` is its reviewed derived output
for this host. On another host, resolve the native operator, port bindings and
existing desktop port category before projecting; do not copy the resolved
`User=user` blindly. Its original header mentions `mios-gen`; the plain service
projector used and verified here is **mios-unit-gen**.

Native `mios-resolver --root <private-tier-root> --emit json` merges the vendor
and host tiers. The reviewed projection changes only `open_terminal`,
`ports.open_terminal`, `ports.categories.desktop.members`, and the one new
`units.mios-open-terminal.service` table. The private renderer input selects
that resolved unit plus its supported identity, loopback and port bindings.
`mios-unit-gen --root <private-render-root> --render mios-open-terminal.service`
produces the tracked unit; `systemd-analyze --generators=no verify` passed.
The resolver/compiler hashes and exact output hashes are in the handoff receipt.

The adapter's generated constants come from the existing
`terminal.tuis[id=terminal-shell].argv` and `open_terminal.shell` settings.
The native shell is Bash with `--noprofile --rcfile
/usr/share/mios/tmux/mios-bashrc -i`. `MIOS_TMUX_HELPER=1` selects the existing
fast native prompt branch; `MIOS_SESSION_BARE=1` prevents automatic attachment
to an existing human session. The upstream backend accepts one `SHELL`
executable, so the adapter uses `exec` to enter that exact shell, retaining
the PTY and process identity without a supervisor process.

## Bounded standalone native build

The Rust source was scaffolded from MiOS's canonical Rust template. It uses
only the standard library and can be compiled without Cargo or network access.
Keep the generated constants beside the main source. The tested compiler was
rustc 1.100.0 with the installed `x86_64-unknown-linux-musl` standard library.

Run the following **inside MiOS-DEV**, within an approved 256 MiB/one-CPU scope,
with a 45-second deadline and sufficient host memory. `$stage` must name a
private build directory containing both tracked source files.

```sh
SOURCE_DATE_EPOCH=0 rustc --edition=2021 --crate-name mios_open_terminal_shell \
  --target x86_64-unknown-linux-musl -C opt-level=z -C panic=abort \
  -C codegen-units=1 -C debuginfo=0 -C strip=symbols \
  -C target-feature=+crt-static -C linker=/usr/bin/musl-gcc \
  --remap-path-prefix="$stage=/usr/share/mios/source/mios-open-terminal-shell" \
  "$stage/mios-open-terminal-shell.rs" -o "$stage/mios-open-terminal-shell"
readelf -l "$stage/mios-open-terminal-shell"
readelf -d "$stage/mios-open-terminal-shell"
```

Reject any ELF `INTERP` segment or `NEEDED` dynamic library. The accepted build
took 1.85 seconds and used 102096 KiB maximum child RSS. Its static binary hash
is recorded in the handoff receipt. This path does not run a workspace build.

## Package and resource profile

The tracked artifact lock pins the official wheel and all 48 runtime packages.
The seven pure-Python source distributions were built using the two pinned
build tools; installation used no dependency resolution or new container image.
The installed venv occupies 94,803,928 bytes. Do not install the backend into a
shared agent or operating-system Python environment.

The unit has MemoryHigh 256 MiB, MemoryMax 512 MiB, CPUQuota 100%, TasksMax 64,
and two terminal sessions. These limits include shell/execute children, so
ordinary Python or Node workloads may exceed them. Restart is disabled to
avoid resource restart loops. The successful temporary backend proof measured
57.6 MiB idle RSS after PTY use. Browser, desktop and notebook features are
disabled; no tunnel or setup script is configured. All 13 optional bundled
agent command discovery hooks are disabled using upstream-supported overrides.

## Activation and rollback

Generate a new bearer key privately into `/etc/mios/open-terminal/api.key`,
root-owned mode 0600 inside a 0700 directory. The unit reads it with
`LoadCredential`, using `OPEN_TERMINAL_API_KEY_FILE=%d/api-key`; never put the
key in argv, logs, source control or a world-readable environment file.
The connection template contains a placeholder, not a working credential.

The reviewed recovery controller checks hashes, modes, native projection and
the successful PTY receipt, privately backs up terminal connections, installs
the four files atomically, and starts only the new service. It appends one
connection through Open WebUI's supported admin API, preserving concurrent
settings by comparing its exact before-state. Empty access grants make this
connection private to administrators in the installed Open WebUI version.
No compute or Open WebUI restart is required. A daemon reload is a separately
approved action; the controller never silently falls back to one.

For rollback, first compare all installed file hashes and the exact saved
connection. Remove only that unchanged connection through the admin API,
stop and disable only `mios-open-terminal.service`, and remove only its four
recorded files and empty dedicated credential directory. Preserve terminal
state/logs, private backups and the isolated venv unless their removal is
separately reviewed. Do not recursively delete a shared MiOS directory.

## Acceptance and remaining integration

The actual production native adapter passed a real Open WebUI-proxied PTY
session: binary input/output, UID 1000, resize to 37 rows by 101 columns,
expected native shell argv, and HTTP/WebSocket invalid-auth rejection.
The owned session was deleted without creating a chat. Compute and terminal
service identities were unchanged during that proof.

Future image integration should register the standalone adapter in the native
build catalog, add a native projection for its constants, and incorporate the
pinned optional package install into the image pipeline. Keep host credentials
and the admin connection outside image artifacts. These broader changes were
not necessary for the reviewed host recovery and have not been built or tested.

Primary references: [official source](https://github.com/open-webui/open-terminal/tree/v0.17.21),
[Open WebUI connection guide](https://docs.openwebui.com/features/open-terminal/setup/connecting/),
[systemd credentials](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html).
