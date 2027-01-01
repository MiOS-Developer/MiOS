<!-- AI-hint: Implemented MiOS desktop, terminal and agent interaction boundaries, derived from SSOT. -->
<!-- AI-related: usr/share/mios/mios.toml [keybindings], [theme]; usr/libexec/mios/mios-terminal; .agents/COORDINATION.md -->
# MiOS desktop and terminal interaction

The layered `mios.toml` defines the installed keyboard map and theme. Build-time
projection ships native defaults; terminal startup projects current vendor,
host and user settings into caller-owned runtime files. The repository README
publishes the current [global keyboard map](../../README.md#global-mios-keybindings).

## Implemented global actions

| Action | Desktop | tmux and mobile SSH | Editor outside its terminal |
| --- | --- | --- | --- |
| Terminal | Ctrl+Alt+Shift+T | Ctrl+B, then T | Ctrl+B, then T |
| MiOS AI | Ctrl+Alt+Shift+A | Ctrl+B, then A | Ctrl+B, then A |
| Agent activity | Ctrl+Alt+Shift+G | Ctrl+B, then G | Ctrl+B, then G |
| System monitor | Ctrl+Alt+Shift+M | Ctrl+B, then M | Ctrl+B, then M |

Ctrl+B is a tmux prefix. Press and release it before the next key. H/J/K/L
select panes, S/V split vertically/horizontally, N/P switch windows, W opens
the window tree, Z zooms, Y enters copy mode and D detaches. Ctrl+B then Tab
sends Shift+Tab to the application. Ctrl+B then B sends the prefix through.
These actions derive from `[keybindings]`; do not add a second competing map.

Editor chords apply outside the integrated terminal. In the terminal, Ctrl+B
passes to tmux. Desktop actions use a separate modifier set. Generation rejects
duplicate MiOS action keys; third-party and operator-installed shortcuts need
their own conflict checks.

## Session entry and shared state

With `[terminal.sessions].selector = true`, an ordinary local terminal opens
**MiOS Session Selector** before creating a desktop. Interactive SSH follows the
trusted remote-login policy first; its post-authentication command opens the
same selector. `[terminal.sessions].program` selects the native entry binary.
Explicit `--session`, `--new`, `--bare`, `--app` and `--desktop` requests retain
their meanings. Noninteractive shell and file-transfer channels never enter
the interactive profile hook.

The selector starts on systems and sessions inside a private MiOS-Tmux view.
It projects the shared theme and Oh My Posh configuration, presents pending or
unavailable peers, and cleans up only its own view when closed. Existing native
desktops are discovered from owned receipts and verified process/socket
identities. Their labels include login and view identifiers, so equal display
names remain distinguishable. Attaching refreshes the SSOT projection without
replacing the session, its panes or running applications.

Optional `[[terminal.sessions.peers]]` entries describe explicit endpoints.
`node` identifies the peer; `label` distinguishes multiple endpoints on one
machine. `address`, `ssh_user`, `ssh_port`, `identity_file`, `known_hosts_file`
and `inventory_program` override only that endpoint. SSH retains strict host
key checking. The default `native` backend lists and attaches native Linux
sessions. `native-windows` uses the configured Windows executable and socket
over native SSH/ConPTY; executable symlinks are resolved on the remote host.
`windows-interop` can expose Windows inventory through a Linux endpoint but
marks attachment unavailable because a Linux PTY is not a Windows console.
Deploy host identities and endpoint addresses through host/operator SSOT,
never through vendor defaults or executable code.

Environment projection excludes the `env` table from recursive key walking
while preserving its explicit exports verbatim. Repeated projections therefore
keep the same canonical values and export count. Profile startup removes
obsolete inherited `MIOS_ENV_MIOS_*` aliases before starting subprocesses.
A freshly rendered terminal exports `MIOS_THEME_PROJECTED=1` so its pane shell
uses the existing theme rather than rendering it again.

Regression coverage includes the native session, desktop and remote-login
unit tests; the terminal routing tests in `src/mios-rs/mios-tests/src/terminal_tmux/tmux_os.rs`; the profile guard
and environment migration tests; and the resolver's repeated-projection test
with a negative control that recreates recursive aliases.

## Human-observable agent work

Run `mios`, then `mios agent NAME`. The combined MiOS-MCP connection of a native
head verifies its desktop session and creates tmux-mcp helpers beside that head.
Unbound automation retains private headless servers. The **MiOS Agents** window
shows relay participation, queued/received receipts and pane identities without
exposing leases, message bodies or terminal contents.

The CLI must consume its MCP tools. The workflow wrapper's exit receipt does not
prove messaging, provider authentication or task completion. Follow the
[session messaging protocol](../../.agents/COORDINATION.md) to register each
participant, send addressed tasks, read/acknowledge them and exchange replies.

## Application input boundaries

The active shell or CLI owns editing, cancellation and slash commands. MiOS
does not rewrite every harness into a common composer. In a normal POSIX shell,
Ctrl+C interrupts the foreground process group, Ctrl+Z suspends it, and Ctrl+D
on empty input signals EOF. Ctrl+S may pause output through XOFF; it is not
a MiOS stash action. Ctrl+Q resumes that output when flow control is enabled.

Use the selected harness's help for planning, model selection, permissions,
conversation resume and rewind. Double Ctrl+C, double Escape, global worker
termination chords, universal sigils and conversation transfer are not global
MiOS guarantees. They require separate implementation and verification before
being added to the installed SSOT map.

## Future interaction design

A shared composer, automatic coordinator takeover and unified conversation
transfer are possible future work. They are not part of the current relay or
the installed keybinding projection. New actions must first define scope,
permissions, cancellation and positive/negative controls, then update SSOT and
its generators together.


### Fleet generator integration: runtime configuration roots

MiOS-Tmux runtime callbacks pass `tmux-os --root /` so a pane's current directory
cannot silently redirect installed desktop configuration. Explicit CLI and environment
roots still win for build/test commands; a checkout containing the vendor SSOT remains
the implicit development root. Generated menu key tables retain the same tmux version
gates as their source bindings, including floating panes.

Editor projections use Podman directly and inherit the login-selected socket instead
of pinning UID 1000. Existing settings migration removes only that former shipped
socket value and preserves custom engine endpoints and unrelated environment keys.

Validation in the isolated fleet lane: 33 native tmux generator tests, three root
selection tests, the controller's exact-client desktop callback test, and 27 custom
CSS installation tests passed. Dotfile projection check passed after regeneration.
The initial callback test used an unsupported `desktop menu` fixture; the corrected
fixture exercises the real `desktop center` action. No running host binaries or
sessions were replaced by this source-only integration.


### Fleet application environment boundary

Login projection now retains the complete resolved SSOT as shell variables while
exporting the generated referenced-name catalog, explicit `[env]` declarations,
and `[desktop.hyprland].session_env_keep`. It clears inherited export flags for
the remaining generated values. A script explicitly sourcing `userenv.sh` keeps
the complete export projection by default; profile startup requests `login` scope.
The native resolver remains available for configuration reads on demand.

`mios-gen application-exec` and native desktop dispatch share that runtime policy.
They remove only unchanged generated configuration values and preserve non-MiOS
variables, custom application variables, caller overrides, display/bus context and
explicit API settings. Native dispatch consumes its private execution-target receipt
without passing it to the application. Existing Flatpak launch adapters, WSL
reentry, agent-facing launch, preflight and browser helpers use this same boundary.

Validation used 7,000 generated fields with real native binaries: six controls
passed, including login/full userenv scopes, inherited export flags, custom/API
preservation, adapter execution, and missing/invalid catalog controls. Private
native desktop tests passed 31 checks with five opt-in document-portal checks
skipped. A real Flatpak sandbox in MiOS-DEV reproduced the 9,000-argument failure
with full exports and succeeded with both raw `flatpak run` after login projection
and native `application-exec`, under a private home. The vendor configuration had
517 runtime exports and 7,278 unexported variables. No existing login session or
installed executable was changed by these tests.
