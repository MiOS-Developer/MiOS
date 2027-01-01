# Graphical agent apps container (local private build)

One minimal Debian 13 container holds the desktop apps of the AI agents. One copy per machine serves every account:
each app opens as an ordinary window in the session of the person who starts it, with that person's own sign-in and data.

## Install

```sh
just install-agent-apps             # every admitted app
just install-agent-apps claude,chatgpt
```

Run it as the operator on each machine. It downloads the vendor files pinned in `mios.toml [agent_cli.desktop_apps]`,
checks them, builds the image rootless, copies it to the system's image store as `localhost/mios-agent-apps:installed`
and restarts `mios-agent-apps.service`. The image is private to the machine: it is never published, and it is not part
of a Core or Full MiOS image. `just agent-apps-plan <apps>` shows what a selection would build.

## How an app opens

1. `mios-agent-apps.service` (`miosd agent-apps attach`, root, at boot) checks the image's labels against the SSOT,
   mounts it read-only, nosuid and nodev at `/run/mios-agent-apps/rootfs`, and writes one desktop entry per app to
   `/usr/local/share/applications`, the vendor icons to `/run/mios-agent-apps/icons` and the Dock's catalog to
   `/run/mios-agent-apps/catalog.json`. Without the image it does nothing.
2. The Dock, or any other launcher, starts `miosd agent-apps launch <app>` as the person. The launcher refuses root.
3. A second start of a running app hands its link over to the running one, as the vendor's own package does.

What an app gets:

| | |
|---|---|
| Files | Its own home, kept in `~/.local/share/mios/agent-apps/<app>` (mode 0700), and the folders in `share_dirs` (`~/Projects`). Nothing else of the person's home. |
| Screen | A Wayland socket made with `wp_security_context_v1`: the compositor hides screen capture, input injection, clipboard managers and layers from its clients. A desktop without that protocol gives the app its normal socket, as Flatpak does. |
| Session bus | `xdg-dbus-proxy`: the portal's OpenURI, FileChooser, Notification and Settings calls, notifications and the tray. No keyring, no systemd. |
| Network | Its own network namespace through `pasta`. The internet works; this machine's loopback services (MiOS-MCP, agent-pipe, databases) are out of reach. A port the app opens for a browser sign-in appears on this machine's 127.0.0.1 only, and reaches the app on its own 127.0.0.1, where sign-in listeners wait. |
| Processes | Its own user, PID and IPC namespaces (`bwrap`), no capabilities, no new privileges. The vendor's own browser sandbox stays on; `--no-sandbox` is never used. |

**Audio is off by default.** Opening an app from the desktop shows the host's MiOS audio permission dialog. **Allow once**
shares this account's PulseAudio session until that launch ends: microphone, playback, recording other apps' playback,
the mixer, and loading modules into the sound server, so an app with audio is no longer held by the sandbox alone. **Deny**,
closing the dialog, its 60 s timeout, a missing dialog or socket, and browser link handoffs leave a new launch without audio.

Limits: no GPU, so drawing is in software. A repository in a shared folder is writable with its `.git`, including hooks
and settings that Git outside the sandbox would use. There is no extra system
call filter around the app beyond the browser sandbox's own. Without the keyring, a browser-based app keeps its sign-in
in its private folder with Chromium's `basic` password store, so protect the home itself (disk encryption). A file picker
can show other folders, but the app can only open what is in `share_dirs`.

Sign-in: the app opens the person's own browser, which returns through a link such as `claude://` (the desktop entry
declares the vendor's schemes, never http or https) or through the forwarded port.

An app that is also installed on the machine itself (`native_aliases`) keeps its own single tile in the Dock.

## Work in the MiOS IDE's repositories

On a machine with the [MiOS IDE](ide.md), the operator's apps are connected to it (`[agent_cli.desktop_apps.ide]`).
Other accounts' apps are not: the launcher applies the IDE's own rule for who it belongs to.

For ChatGPT conversations that began outside the container, the operator can set
`[agent_cli.desktop_apps.ide.chatgpt_legacy_paths]` in their own `mios.toml`: a canonical `git_common` path inside a shared
folder and a short list of worktree `roots`. Without the table nothing is added. Only account-owned worktrees registered
both ways with that repository are mounted, at their old paths and writable. The old home path leads to the app's private
home, never to the real one. In a missing worktree `mios-ide` stops instead of running in another checkout.

| | |
|---|---|
| Repositories | The IDE's checkouts and worktrees at the same path, `/workspaces`. |
| Tools | `mios-ide <command>` runs a command in the current folder with the IDE image's tools; `mios-ide` alone opens a shell. An app with its own SSH feature uses the host name `mios-ide`. |

The tools run in a second container of the operator, `mios-ide-apps`, made from the IDE image. The IDE's own container
holds the machine's root (read-only) and the operator's podman; this one has neither, and the home folders and
`~/.ssh` of the machine stay out of reach. It starts with the first connected app and stays up. Each app reaches it
through a socket only its own sandbox has, with a key made for this purpose.

From a change to a machine:

1. `mios-ide git -C /workspaces/MiOS worktree add -b <branch> /workspaces/<name>`, then edit and test there.
2. `mios-ide git commit` and `mios-ide git push`. Sign in once with `mios-ide gh auth login`; the sign-in is kept in the
   volume `mios-ide-apps-home`, apart from the operator's own.
3. Merge to main as the repository's rules say.
4. On the machine, as the operator: bring its checkout to main and install the overlay with `mios-install mutable`, which
   plans, backs up, applies and can roll back ([deploy model](../concepts/deploy-model.md)). An app cannot do this step:
   nothing in the sandbox can write the machine's root.

Limit: the IDE and the apps share the checkouts, so a git hook or build script that an app writes runs in the IDE when
the operator uses it there. Review an agent's changes before running them in the IDE.

### Checked on January 1, 2027

All nine admitted apps drew their window for two accounts (uid 1000 and 2000) at once, on Fedora 45 with a headless
wlroots compositor that supports security contexts: ChatGPT, Claude Desktop, Antigravity App, Antigravity IDE, Grok
Build, Grok Bot, GitHub Copilot, OpenCode and Hermes. From inside a sandbox: `~/.ssh` was absent, a loopback service of the
machine was unreachable, the image was read-only, ScreenCast and systemd calls were refused, and `xdg-open` reached the
portal. Not checked there: an account sign-in, SELinux, fapolicyd, and Hyprland.

The IDE connection was checked on the same desktop with a stand-in for the IDE image: from inside OpenCode, `mios-ide`
made a worktree, committed and pushed to a local test repository; sftp worked; the second account's apps had no
`/workspaces` content and no socket. Not checked: the real IDE image, a push to GitHub, and a VS Code style remote session.

On b550 (Hyprland, SELinux and fapolicyd enforcing) the image was attached and eight of the nine apps opened a window from
their menu entry, GitHub Copilot not yet tried. In the real IDE image's tools container the repositories, `git`, `just` and
a worktree worked. Not checked yet: `mios-ide` from inside an app there, and an account sign-in end to end. In a test
container, a browser request to a sign-in listener on an app's own 127.0.0.1 failed before `--host-lo-to-ns-lo` and
arrived with it.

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
| [Hermes Desktop](https://github.com/NousResearch/hermes-agent/releases/tag/v1.0.8) | amd64/arm64 AppImage; publisher SHA512/size in [amd64](https://hermes-assets.nousresearch.com/releases/linux/stable/stable-linux.yml) and [arm64](https://hermes-assets.nousresearch.com/releases/linux/stable/stable-linux-arm64.yml) metadata | Exact SHA512 and size pinned; extract only verified package without FUSE, starts in the container. |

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

## Developer canaries

`tools/mios-agent-apps-launch.py`, `tools/mios-agent-apps-waypipe-transport.py`, `tools/mios-agent-apps-dock-catalog.py`
and `miosd agent-apps canary` are the earlier no-network proofs in a nested Cage compositor. They open one connected
descriptor only, which ends apps that open a second display connection (ChatGPT, Claude Desktop). Nothing in the image
uses them.

A rootless build may use its own image store. `miosd agent-apps init-runtime --storage-config <file>` prepares that
store's session folder after a new login, and `tools/mios-agent-apps-build.py --storage-config <file>` builds in it.
