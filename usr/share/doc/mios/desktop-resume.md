<!-- AI-hint: Operator guide for the desktop resume: after a logout or a restart, what was open opens again on its workspace, floating or tiled, at its size, without asking -- the Portal with its tabs, pinned panel and conversation, Flatpak and native apps ([desktop.resume], mios-session-resume.service, `miosd resume`). -->
<!-- AI-related: usr/share/mios/mios.toml, src/mios-rs/miosd/src/resume.rs, usr/lib/systemd/user/mios-session-resume.service, usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl -->

# What was open opens again

After a logout or a restart, the desktop opens again what was open, without
asking. Each window goes back to its workspace, floating or tiled, at its size
and place. A window that was pinned, in full screen or minimized is so again.

## The Portal

The Portal brings back its own windows and tabs. Each window also gets back:

- the panels that were pinned;
- the assistant's page that its side panel showed;
- the conversation its chat showed. A new chat that was still empty stays
  empty; the conversation before it is in the chat's history.

This also holds after the Portal was killed.

## Other apps

`mios-session-resume.service` (`miosd resume serve`) keeps a list of the open
windows in `$XDG_STATE_HOME/mios/session.json` (0600). At the next start of the
desktop it opens each app once, the way it was started:

| Started from | Opened again with |
|---|---|
| the dock, the app menu, the search or an agent (a desktop entry) | `mios-desktop-launch` and the same desktop entry |
| a Flatpak | `flatpak run <app>` (`[desktop.resume].flatpak`) |
| a key or a terminal | its command line, in a scope of its own (`[desktop.resume].command`) |

An app with several windows opens once. Apps that keep their own windows (the
Portal, most browsers and editors) bring them back themselves, and each window
that appears goes back to the place of one of its records. Programs that a
service of the user manager runs (the shell, the IDE, the prompts) come back
with their service and are not opened twice.

A logout closes every window before the desktop ends. A change of which windows
are open is therefore kept only after the desktop was still for `settle_ms`. The
list from before the logout stays. Places and sizes of windows that stay open
are kept every `refresh_s`.

The list is opened once per desktop: a restart of the service in the same
desktop opens nothing.

The service runs for as long as the desktop runs: `mios-desktop.target` upholds
it (`Upholds=`), so systemd starts it whenever it is not running while the
desktop is up -- also right after it is installed into a desktop that is
already running (at the next `systemctl --user daemon-reload`), not only at the
next login. Otherwise the desktop that runs when the update arrives would keep
no list, and the first logout after the update would open nothing again. When
it ends by itself (`enabled = false`, the desktop ending) it stays "active
(exited)" and is not started again.

A command line opens again exactly as it was started: a terminal started as
`alacritty -e htop` runs `htop` again. The list keeps command lines as they were
written; it is readable only by you. A program of another account, and the
window of a nested desktop (it runs with a runtime folder of its own), never
open again by their command line: a nested desktop opened from the app menu
opens again through its menu entry, with its own memory check and sandbox.

## Turning it off

- For yourself: `[desktop.resume] enabled = false` in `~/.config/mios/mios.toml`,
  or `systemctl --user mask mios-session-resume.service`
  (`systemctl --user unmask mios-session-resume.service` turns it on again).
  `systemctl --user stop` does not turn it off: the desktop starts it again.
- To forget the kept list: delete `~/.local/state/mios/session.json`.

## Checking it

```sh
miosd resume now     # the list the open desktop would be kept as
miosd resume show    # the kept list and how each app would be opened
journalctl --user -u mios-session-resume
```

## Keys

| Key | Meaning |
|---|---|
| `[desktop.resume].enabled` | keep and open the list at all |
| `state` | the list, under `$XDG_STATE_HOME` |
| `settle_ms`, `refresh_s` | when a change is kept |
| `start_delay_ms`, `launch_gap_ms`, `open_timeout_s` | how the apps are opened |
| `desktop_launcher`, `flatpak`, `command` | the programs that open them |
