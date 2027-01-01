<!-- AI-hint: Portable Open Terminal image wiring, native shell adapter, and separate host provisioning. -->
<!-- AI-related: usr/share/mios/mios.toml [open_terminal], automation/59-tools.sh, tools/native/mios-open-terminal-shell.rs, .devloop/handoff/mios-open-terminal-native.json -->

# Open Terminal image and host integration

MiOS provides the official Open Terminal backend for Open WebUI's authenticated
interactive terminal panel. It runs as the configured native operator, with
that account's supplementary groups and ordinary file/command access. It is
not a sandbox.

## Image pipeline

The existing native build catalog installs `mios-open-terminal-shell` into
`/usr/libexec/mios`. It is an additional target in the existing `mios-gen`
Cargo package and uses `mios-resolver`; no separate crate or lock change is
needed. The adapter resolves layered `open_terminal.shell` and the selected
`terminal.tuis` entry each time a PTY starts. It validates configuration,
preserves each argv element and uses Unix `exec`, retaining the PTY and process
identity. An invalid or absent selection fails closed; it never constructs a
shell command from configuration text.

The existing `automation/59-tools.sh` stage installs the optional backend into
its dedicated `/usr/lib/mios/open-terminal/.venv`. It reads
`open_terminal.install.enable`, interpreter, architecture and lock paths from
vendor SSOT. The existing core package set supplies CPython 3.13. The reviewed
0.17.21 lock contains 48 runtime packages, including CPython 3.13 x86_64 wheels;
other architectures explicitly omit the backend until their own reviewed lock
is available. The interpreter check fails before installation on another
Python version. Version and artifact pins are deliberately retained from the
accepted host closure, pending a separately reviewed upgrade.

Both build tools and runtime packages require exact artifact hashes, with
pip's isolated mode, no dependency resolution and no package cache. The seven
pure-Python source distributions use the pinned build tools without build
isolation. A failed package install, dependency check or backend-version check
fails the stage. An existing destination is never overwritten. No shared agent
or operating-system Python environment is modified.

`mios-unit-gen` projects the vendor `units.mios-open-terminal.service` table.
The tools stage explicitly renders only this unit from its build input before
package selection; it does not rewrite unrelated services. The tracked vendor
unit is the same derived artifact, with no active `/etc` override.
It resolves the native username and ports, binds to loopback, and requires the
backend executable, adapter and host credential before it can start. The unit
retains MemoryHigh 256 MiB, MemoryMax 512 MiB, CPUQuota 100%, TasksMax 64, two
terminal sessions and no automatic restart. Limits include terminal children.
Browser, desktop, notebook, tunnel and setup automation remain disabled; the
upstream optional agent-discovery hooks are disabled. Native MiOS MCP tools
and explicitly entered shell commands remain independent capabilities.

Image baking does not create credentials, enable/start services, or edit Open
WebUI's database. The backend's immutable install path and credential path are
fixed FHS contracts. Operators tune the image/shell settings in the existing
configurator, and resource limits through the native unit override mechanism.

## Host provisioning

Generate a unique bearer key privately in `/etc/mios/open-terminal/api.key`,
root-owned mode 0600 inside a 0700 directory. The unit uses `LoadCredential`
and `OPEN_TERMINAL_API_KEY_FILE=%d/api-key`; never embed this key in source,
argv, logs or image layers. Project the host's merged unit, then perform the
explicitly reviewed service activation. Preserve any existing host override;
new vendor defaults do not silently replace operator `/etc` state.

Add the backend through Open WebUI's supported admin Terminal connection API,
using the configured loopback port, the dedicated bearer credential and
administrator-only access. `connection.template.json` is a shape reference
with a placeholder, not an installable working credential. Preserve existing
connections and verify the actual authenticated HTTP/WebSocket proxy with a
short PTY session, resize and invalid-auth rejection. No compute restart is
part of terminal provisioning.

For rollback, remove only the unchanged owned connection, stop/disable only
the terminal service and restore its recorded prior host files. Preserve
terminal state, logs, private backups and the isolated venv unless their
removal is separately reviewed.

## Source validation and historical host proof

`src/mios-rs/mios-tests/src/image_build/machines.rs` runs the extracted installer with shell
stubs: it performs no download, package installation, service operation or
network access. It also checks native catalog ownership, complete hash-locked
package names and portable configuration. Rust `shell_plan` tests cover argv
preservation, operator overrides and invalid configuration. The native image
build, Rust compilation and real fresh-image package installation remain
separate validation requirements; offline tests do not certify those paths.

The original recovery host installation at commit `d2880a39` passed an actual
Open WebUI-proxied PTY: binary input/output, UID 1000, resize to 37x101, native
argv and invalid-auth rejection. Its exact host configuration, derived unit
and generated shell constants are retained under
`usr/share/doc/mios/examples/open-terminal/`, outside the active `/etc` image
overlay. The historical binary/venv measurements and provenance remain in
`.devloop/handoff/mios-open-terminal-native.json`. That binary was built from
the original standalone adapter, not the new resolver-backed source; its
runtime proof does not qualify this new source artifact.

Primary references: [official source](https://github.com/open-webui/open-terminal/tree/v0.17.21),
[Open WebUI connection guide](https://docs.openwebui.com/features/open-terminal/setup/connecting/),
[systemd credentials](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html).
