<!-- AI-hint: The optional private image of graphical agent apps: selection, local build, dock catalog, storage, canaries and what is proven so far. -->
<!-- AI-related: Justfile, src/mios-rs/miosd/src/agent_apps.rs, usr/share/mios/mios.toml [agent_cli.desktop_apps] -->
# Optional graphical agent apps image (local private build)

Explicit extra: `just agent-apps-plan all`, or a comma-separated ID list such
as `just agent-apps-plan cursor,opencode`. It is **not** a default Core,
devcontainer or Full dependency, does not change the native CLI selector, and
never autostarts. The local OCI image reuses one minimal Debian 13
`trixie-slim` platform digest; it is not a desktop distribution. Install only
selected app packages and signed Debian dependencies. The build recipe is
`just build-agent-apps <selection> <local-verified-artifacts-directory>`.
An unresolved/unsupported selected app, invalid hash, base without a verified
digest or package identity mismatch fails closed: no partial or latest
promotion. Rootless private build only, without host credentials, DE, init,
compositor, privileged containers or host device access.

Native app activation is a distinct gate: the host must provide a dedicated
per-app mediated Wayland surface (nested compositor or broker), isolated
persistent app state and explicit file/audio mediation. No direct host display,
session D-Bus, PulseAudio, SSH agent, whole home, Docker socket or host-wide
filesystem mount. XWayland fallback requires a separate isolated display.
Only launch on explicit request, retain native app sandbox, never use
`--no-sandbox`. Keep local vendor authentication isolated by app/account and
never bake secrets. Do not advertise graphical or file/audio functionality
until real canaries pass. The builder produces an immutable recipe-tagged
candidate, not a running app. Every step is an action of `miosd agent-apps` (`--help` lists them); a checkout runs its own build of it through `tools/lib/native.sh miosd agent-apps ...`. `miosd agent-apps launch` refuses every app until its graphical canary was reviewed. The host nested-compositor adapter remains canary-only until each real app and sandbox configuration is reviewed. Antigravity has passed the scoped no-network frame and renderer test below.

## Vendor inventory and admission status (December 2026)

| Native app | Linux architecture and packaging | Admission |
|---|---|---|
| [ChatGPT](https://learn.chatgpt.com/docs/linux/linux-app) | amd64/arm64 DEB; Linux Work/Codex | Signed apt receipt pinned; Linux Computer Use not supported. |
| [Claude Desktop](https://code.claude.com/docs/en/desktop-linux) | amd64/arm64 Debian/Ubuntu DEB | Vendor detached Release + Release.gpg verified, exact package pins; vendor InRelease failed and is not accepted. Linux Computer Use unavailable. Cowork KVM separate explicit opt-in, never part of standard app extra. |
| [Antigravity App](https://antigravity.google/docs/getting-started/) | amd64/arm64 DEB | Signed repository and exact package receipt pinned. |
| [Antigravity IDE](https://antigravity.google/download/?os=linux) | amd64/arm64 standalone vendor archive | Official 2.10.0 archive SHA256 pinned; path/link validation before extraction, actual executable must be inspected. |
| [Grok Build](https://grok.com/news/cursor-is-now-grok-build) | amd64/arm64 DEB/RPM/AppImage; [signed apt route](https://docs.grok.com/build/agents-window/get-started/quickstart) | Cursor and Grok Build are one canonical package; exact signed receipt pinned. |
| [Grok Bot](https://docs.grok.com/grok-bot/deployment) | amd64/arm64 DEB/RPM/AppImage | Separate package; exact signed repository receipt pinned. |
| [Mistral Vibe Desktop](https://docs.mistral.ai/vibe/code/desktop/linux) | amd64 DEB/AppImage only | Verified candidate publisher updater SHA512 but direct updater endpoint inaccessible; quarantined, arm64 explicitly unsupported. |
| [GitHub Copilot](https://docs.github.com/en/copilot/concepts/copilot-surfaces/github-copilot-app) | amd64/arm64 DEB/RPM/AppImage; [v1.8.0](https://github.com/github/app/releases/expanded_assets/v1.8.0) | Vendor checksum pinned and amd64 actual package identity verified; [local-only license](https://github.com/github/app/blob/main/License.md) required. Limited Wayland integration. gh-agent-task maps to Copilot, not another app. |
| [OpenCode Desktop](https://opencode.ai/desktop) | amd64/arm64 DEB; [release procedure](https://github.com/anomalyco/opencode/blob/dev/packages/desktop/docs/releasing.md) | MIT; v2.6.7 vendor SHA256 pinned; no independent release signature, verify actual DEB identity. Host CLI unaffected. |
| [ZCode](https://zcode.z.ai/en/docs/install) | amd64/arm64 native | Official versioned URL staged, external checksum absent and updater metadata nonproduction; quarantined; Linux Computer Use excluded. |
| [Hermes Desktop](https://github.com/NousResearch/hermes-agent/releases/tag/v1.0.8) | amd64/arm64 AppImage; publisher SHA512/size in [amd64](https://hermes-assets.nousresearch.com/releases/linux/stable/stable-linux.yml) and [arm64](https://hermes-assets.nousresearch.com/releases/linux/stable/stable-linux-arm64.yml) metadata | Exact SHA512 and size pinned; extract only verified package without FUSE, Linux canary required. |

Other harnesses: [Aider browser](https://aider.chat/docs/usage/browser.html) is
first-party but not a native desktop. Debian 13 stock Python 3.13 is incompatible
with Aider 0.86.2; its latest release is affected by
[PYSEC-2026-2335](https://osv.dev/vulnerability/PYSEC-2026-2335) and
[PYSEC-2026-2336](https://osv.dev/vulnerability/PYSEC-2026-2336), no fixed release;
do not expose/install active browser service. [Gemini CLI transition](https://developers.googleblog.com/an-important-update-transitioning-gemini-cli-to-antigravity-cli/)
does not create an independent Gemini Desktop. [Jules sunset](https://jules.google/docs/changelog/2026-10-29)
is cloud-only/retiring, not a desktop package.

Proprietary vendor packages are not licensed for general redistribution just
because a download is public. Never publish proprietary images, mirror them
across machines or bake credentials; the manifest and source can be reviewed,
and each authorized local device materializes its private vendor artifacts.

## Current B550 validation

A private four-app OCI candidate was built and inspected locally. Its digest and
package receipts stay with the operator's private release evidence.
Read-only no-network container ran as UID/GID1000, cap-drop all,
verified exact installed DEBs: ChatGPT26.1218.51550, Claude19.56994.1,
Antigravity App2.43.0, Grok Build (Cursor)3.36.4-1797985397. The default command
is /usr/bin/false. This is a built image, not a running native app.

A dedicated host Cage nested Wayland compositor uses a separate socket from the
desktop's raw display. No host home or session bus was mounted. Antigravity,
ChatGPT and Claude no-network disposable GUI canaries failed in Chromium zygote
startup before a real frame. Default confinement allows combined clone and
clone3 of user/PID/network namespaces, but its seccomp chroot rule depends on a
configured OCI capability that the app correctly does not have. Chromium
[requires its filesystem sandbox chroot](https://chromium.googlesource.com/chromium/src/+/refs/heads/main/sandbox/linux/services/credentials.cc)
inside a newly created namespace. Local confined nested chroot reproduces
EPERM while the nested user namespace has effective capabilities; ordinary app
sandbox must not be disabled. Proposed per-app, narrowly reviewed seccomp
derivative would allow only that syscall through the filter while maintaining
kernel's namespace-specific capability check; it needs negative outer namespace
and positive inner namespace tests plus real GUI proof before normal launch.
No global policy or launcher activation has been changed.

The disposable developer canary allowed only the one chroot syscall through a
copy of the installed seccomp filter, leaving every other rule and kernel
capability check unchanged. Outer process chroot without capability was still
EPERM; nested userns chroot succeeded; root filesystem remained read-only,
CapEff=0, NoNewPrivs=1, seccomp=2; host home, raw display socket and Podman
socket absent. Nested compositor socket relabel initially solved only the
file-label denial; SELinux still rejected direct peer connect. Instead, host
launcher connects only to its verified direct-parent Cage compositor and hands
the connected descriptor to the rootless app using standard libwayland
`WAYLAND_SOCKET=3` and Podman preserve-fds. No display socket path is mounted.

Actual Antigravity 2.43.0 GUI emitted xdg_toplevel title "Antigravity", committed
real display buffers, and renderer had nested PID namespace, CapEff=0,
NoNewPrivs=1, seccomp mode2 with two filters vs browser's one. No disabled-sandbox
flags, no network, read-only image, only the private temporary runtime/home
binds. ChatGPT advanced beyond its zygote and connected the Wayland registry,
but its bundled Qt shim needs Debian's `qt6-wayland` platform plugin;
this one signed dependency is selected for ChatGPT by canonical build policy.
No vendor package executable has been modified or sandbox disabled.

**Cursor parity:** use exact resolved MiOS `appearance.cursor_theme` and
`appearance.cursor_size` (same Gen/Sync keys as Flatpak, default
Bibata-Modern-Classic, logical 24). Cage receives the same logical size and
theme; the client receives a private verified copy of only the theme's cursor
assets/read-only, including contained relative aliases. No whole host icons
mount or relabel. Let Wayland output scale drive buffer scaling, never multiply
logical size independently. A local tested canonical theme contained 56 regular Xcursor assets, and real
Antigravity wl_pointer.set_cursor messages were confirmed. Scoped screenshot capture failed; visual screenshot is unverified.
If canonical theme is missing or invalid, fail closed rather than use Debian
default cursor.


Native source projection: `miosd agent-apps catalog --select all` resolves
canonical aliases, stable desktop IDs, architecture and payload-admission
status through the existing MiOS resolver. `miosd agent-apps broker-plan
--app antigravity-app --image-id sha256:<exact-local-id>` emits the gated
connected-FD, cursor and sandbox contract; it never opens a compositor
or executes an app. Native integration tests must pass when the compiler
resource window permits, and actual production launch remains blocked.
The native source also includes a disposable `miosd agent-apps canary` broker: it validates private rootless image membership/recipe labels, requires a direct Cage parent, passes a single connected FD, creates private temporary home/runtime/cursor assets, supports only exact reviewed chroot filter derivative, and bounds execution to 45 seconds. It is not built, installed or verified yet; the Antigravity frame proof came from its Python predecessor.

### Nine-app private candidate and no-copy canary

A later B550 private candidate successfully registered all nine admitted members:
Claude, ChatGPT, Antigravity App, Grok Build, Grok Bot, Copilot, OpenCode,
Hermes Desktop and Antigravity IDE. Read-only package inspection confirmed the
seven exact Debian package versions and signed Qt 6 Wayland dependency;
the Antigravity IDE 2.10.0 product metadata/executable and Hermes AppRun were
present. This is not nine successful launches. Vibe and ZCode remain
quarantined and are not in this candidate.

The previous keep-id launch remapped the image storage and caused a large
recursive ownership walk. The disposable proof now reuses the existing
*rootless* Podman namespace (rootless mode verified first), runs application
UID/GID1000 with no capabilities, and creates bounded tmpfs home and runtime
with mode0700 and nonrecursive tmpfs ownership. The operator's original home,
runtime and raw display socket are never mounted. Only staged nonsecret
cursor data in the owner-private outer directory is read-only mounted.
The exact Debian base canary verified UID map, capabilities, seccomp, writable
private tmpfs, and absent host home and raw display path. An offscreen nine-app
ChatGPT launch using this mapping started without another storage ownership
walk and reached Chromium's Wayland registry with Qt Wayland plugins present,
but Qt still could not initialize its platform and the app exited. Native
broker changes have not yet been compiled. This is a failed GUI proof, not
normal graphical admission.

### Cold graphical session storage setup

The relocated, persistent XFS graph and its immutable image remain unchanged
across logout/reboot. Its deterministic private `runroot` in `/run/user/1000`
is session tmpfs and must be initialized again after the previous session is
removed. An explicitly requested apply-only sidecar build or already-admitted
launcher/canary revalidates the configured storage, graph mount and existing
SELinux identity first, and initializes only that exact owner-private 0700
child. It does not create the graph, copy the image, change labels, or use a
fallback store. Existing wrong-owner, symlink, permissive or separately
mounted children fail closed rather than being repaired.

For an early read-only dock catalog immediately after login, first run the
standalone setup as the graphical operator, using the exact configured relocated
storage path:

```sh
miosd agent-apps init-runtime --storage-config /srv/VAULT-0/.mios-agent-apps-store-1000/storage.conf
```

`miosd agent-apps storage-plan` prints how an existing store would move to such
a mount; it creates and copies nothing. `miosd agent-apps dock-catalog
--vendor-icons --write-runtime` writes the dock's catalog and the official
icons of the apps to the session runtime.

This setup retains the existing graphical operator UID1000 admission boundary;
it does not provision stores for arbitrary accounts or imply fleet-wide
per-account sidecar deployment. No new boot autostart is introduced. Dock
catalog validation stays read-only, including when the child is
missing, and fails closed until setup completes. Image identity and member
receipts must still pass their existing checks after re-entry. This does not
admit ordinary graphical launch or prove the secondary-client transport.

### Multi-client broker admission

A single preconnected libwayland descriptor does not support multiple
independent or successive connections: the upstream
[Waypipe man page](https://manpages.debian.org/trixie/waypipe/waypipe.1.en.html)
explicitly describes that limitation of its oneshot mode. The desired future
multi-client broker must own a new private socket inside the disposable app
runtime, and expose only the matching dedicated Cage, not the host compositor.
Prefer a reviewed Waypipe transport; its normal server creates a fake Wayland
compositor socket and forwards multiple clients. Waypipe itself is not a
screen-capture or protocol-security boundary; the dedicated compositor and
app trust boundary remain essential.

Do not bypass SELinux to make a socket path connectable. A candidate transport
may use a preconnected scoped control channel and request additional verified
Cage connections; any FD passing must remain subject to kernel and SELinux
checks. Before admission, verify successive and concurrent connections,
SCM_RIGHTS buffer forwarding, exact peer identity and bounded resource use.
Negative cases must reject wrong app/peer, display identity and host socket
paths; attempts to access another app's private state, host home, host
compositor, raw devices or unrelated descriptors must fail. No blanket bind,
policy relaxation, cross-app socket or reusable token is acceptable.
Require actual XDG toplevel/buffer frames, renderer sandbox proof, and no
host desktop focus changes for offscreen canaries. The current single-FD
broker remains fail-closed for normal launch.

A synthetic connected transport proof subsequently crossed the actual B550
rootless container boundary: the private control socket received credentials
of the mapped subordinate UID100999 and the fixture received one connected
stream descriptor over SCM_RIGHTS, then exchanged ping/pong with the exact
private synthetic endpoint. The transfer restores blocking mode after the
bounded connect, preventing EAGAIN in the peer. No Waypipe executable,
compositor, network, credentials or SELinux policy modification was involved.
The proof establishes the channel mechanism, not full Waypipe integration.
`miosd agent-apps transport-canary` repeats it with a static build of
`tests/agent-apps-waypipe-fd-canary.c`.

Additional nine-image offscreen canaries: Grok Bot and Antigravity App
committed repeated buffers for the bounded test and each had confirmed nested
renderer PID namespaces, capability set zero, NoNewPrivs=1 and seccomp mode2
with two filters. Antigravity IDE rendered repeated buffers but its renderer
security capture remained incomplete and Electron reported a shutdown failure
during the bounded timeout. Claude rendered before its secondary GTK display
connection failed. ChatGPT's Qt plugin was found but could not initialize a
secondary display connection. Grok Build rendered repeatedly; its renderer
security capture remained incomplete. The cluster readiness guard halted
further tests before Hermes, Copilot or OpenCode. No normal launch admission
is implied by these individual offscreen results.
