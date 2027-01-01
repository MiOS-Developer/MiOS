<!-- AI-hint: Operator guide to the ShaderGlass overlay pane (miosd shaderglass): keys, the baked image tree and its GPL source vs host updates, per-app profiles across 2D/Hypr3D/PiP/nested sessions, the WineCap command channel, resume, the follower, verifying. -->
<!-- AI-related: src/mios-rs/miosd/src/shaderglass.rs, src/mios-rs/miosd/src/shaderglass/release.rs, src/mios-rs/miosd/src/shaderglass/state.rs, src/mios-rs/miosd/src/shaderglass/follow.rs, usr/share/mios/shaderglass/patches/winecap-mios-portal.patch, usr/bin/mios-shaderglass, usr/share/mios/mios.toml, automation/65-bake-hyprland.sh, tests/test-shaderglass.py, tests/test-shaderglass-state.py -->

# ShaderGlass overlay

MiOS runs [ShaderGlass](https://github.com/mausimus/ShaderGlass) (Windows build,
under Wine + DXVK) as a *pane*: a borderless, click-through window that captures
one target window through the patched WineCap PipeWire bridge and sits exactly
over it. `miosd shaderglass serve` is the supervisor; `mios-shaderglass` is the
key/drawer glue. Everything is configured in `[desktop.shaderglass]` of the SSOT
(`usr/share/mios/mios.toml`, configurator section "ShaderGlass overlay").

## Keys

| Key | 2D desktop | Hypr3D room |
|---|---|---|
| Super+G | pane on the active window on/off | room CRT on/off |
| Super+Shift+G | next shader in the pane (saved for that app) | room CRT cycle |
| Super+Alt+G | setup: ShaderGlass' menu, focusable pane / back to overlay (saved on exit) | room CRT picker |

Controller LB/RB call the same `cycle` / `toggle`.

## What is kept, and when

ShaderGlass keeps its live state (shader, parameters, pixel size, output scale,
aspect ratio, frame skip, flips) only in memory. miosd keeps it **per target
window class** under `$XDG_STATE_HOME/mios/shaderglass/`
(`state.json` + `profiles/<class>.sgp`, 0700/0600):

* **Saved** when a pane leaves setup mode, after every `cycle`, on
  `mios-shaderglass save`, and when a pane closes (detach, Super+G, the target
  closing, `stop`).
* **Restored** whenever a pane starts for a window of that class: the profile is
  ShaderGlass' last command-line argument, which it loads after its own default.
  A class without a profile starts from a snapshot of your default, taken while
  no save in any session has it swapped out (a shared hold on `save.lock`), so a
  save in another session can never leave a starting pane without it.

The store is shared by every session of the user (the primary desktop and any
nested MiOS session use the same `$XDG_STATE_HOME`). Every write is a
reload-modify-write under `<file>.lock` -- `state.json` and the restore-token
store alike -- so one supervisor never writes a stale copy back over another's
save. The class profiles are common; the attached-pane record is **per session**
(`sessions.<unit instance>` in `state.json`: `overlay` for the primary,
`overlay-<hash>` for a nested session), so a `stop` in one session never clears
what another session's supervisor would resume. A nested session whose runtime
directory is gone is pruned on the next write.

The save uses ShaderGlass' own *Processing > Set as default* through the WineCap
command channel, with the operator's real default profile
(`%LOCALAPPDATA%\ShaderGlassDefault.sgp`) backed up and put back around it, under a
lock. A save interrupted by a crash is undone on the next supervisor start, so
your own default is never replaced. The capture-source keys
(`state.strip_keys`: CaptureWindow, CaptureDesktop, CaptureDevice, CaptureFormat,
InputArea, CroppedArea) are never kept, because miosd always chooses the target.

Anything you pick inside ShaderGlass during setup is kept on exit: a shader from
the menu or the browser, ShaderGlass' own keys (`n`, `p`, ...), parameters,
*File > Load profile*, or a pixel size. *Set as default* in that menu still sets
your own default for new apps.

### The setup menu

Setup mode shows ShaderGlass' menu bar and overlay mode hides it, through the
WineCap command channel (`menu-on` / `menu-off`): WineCap reads the window's
real menu state and toggles only when it differs, then answers with the state
ShaderGlass ended in (`status` shows it as `menu`). The menu and setup mode can
therefore not drift apart, which a relative key toggle allowed (a key that did
not reach Wine left the menu shown in overlay mode, or hidden in setup).

### Across modes and sessions

| Change | Pane process | Shader |
|---|---|---|
| maximize, fullscreen, PiP (small + pinned), another workspace | same | same |
| Hypr3D room / Theatre (`hide_in_hypr3d`) | same, hidden while the room shows | same |
| detach / re-attach, Super+G off/on | new | class profile |
| ShaderGlass crashes, OOM, killed Wine | relaunched up to `state.restart_limit` | class profile |
| supervisor crashed | the unit restarts it (`Restart=on-failure`, at most 3 starts in 120 s, only while `state.resume`) and it re-attaches | class profile |
| supervisor killed or stopped by a signal (logout, upgrade) | re-attached on next start (`resume`, same native window only) | class profile |
| nested MiOS session | its own supervisor unit (`app-mios-org.mios.ShaderGlass@overlay-<hash>`) | shared class profiles |

An explicit `mios-shaderglass stop` forgets the attached panes, so there is
nothing to resume after it. A clean *File > Exit* in ShaderGlass is your choice
and is not relaunched.

## Steam compatibility boundary

[Valve Proton](https://github.com/ValveSoftware/Proton) and its matching
[Steam Linux Runtime](https://github.com/ValveSoftware/steam-runtime) are
selected and updated by Steam for the **captured game**. The desktop pane can
capture a Steam game regardless of that game's runtime selection. The optional
[Gamescope](https://github.com/ValveSoftware/gamescope) compositor is not a
Wine runtime.

ShaderGlass runs separately in its own host Wine prefix. Its native WineCap
module is built against the Fedora Wine, PipeWire and GLib stack. Copying
Proton binaries into the ShaderGlass prefix or setting its Wine path to
Proton does not provide a matched WineCap build. ShaderGlass clears inherited
game runtime loader and prefix routing overrides when it starts its own
Wine processes. It does not change Steam's game, compatibility tool, or prefix.

## Installed trees and updates

A runnable tree is `ShaderGlass.exe` and `WineCap.dll` side by side with the
`INSTALLED.json` record that names the release. Two places can hold one:

| `[desktop.shaderglass]` | Path | Written by |
|---|---|---|
| `install_dir` | `/usr/lib/mios/shaderglass` | the image build (`miosd shaderglass bake`); read-only `/usr` on a deployed bootc host |
| `update_dir` | `/usr/local/lib/mios/shaderglass` | `mios-shaderglass install` (alias `update`) on the host; on bootc `/usr/local` is `/var/usrlocal`, kept across upgrades |

Panes run the update unless the image's tree carries a newer release (by the
release tag's version; a tag without one never supersedes an update). An image
upgrade that brings a newer release therefore supersedes a stale update by
itself. `miosd shaderglass status` names the tree in use (`active`: `dir`,
`origin` image or update, `tag`) and shows `update.superseded_by_image`.

`install` resolves the newest release of `channel`, accepts the zip only
against GitHub's sha256 digest, builds WineCap with rootless podman, stages the
tree and installs it into `update_dir`. It never writes the image's tree: a
destination on a read-only filesystem is refused before anything is
downloaded. When the desktop user cannot write the destination it prints the
root step (`sudo miosd shaderglass install --from-stage <tree>`, with the same
`--dest` when one was given), which re-verifies every staged file against its
record. A release that the tree in use already carries is not installed again
(`--force` reinstalls).

### The image's tree

Every full-profile image bakes ShaderGlass (`[desktop.shaderglass.bake]`,
`enabled = true`; the core profile never runs the phase). Phase 65
(`automation/65-bake-hyprland.sh`) installs Wine, then:

1. fetches the `[build.pins.shaderglass]` release asset for the build's
   architecture and proves it by the pinned sha256 (no GitHub API call);
   upstream ships x86-64 Windows builds only, so other architectures carry no
   ShaderGlass and say so;
2. installs `[desktop.shaderglass.winecap.builder].packages` (winegcc and the
   PipeWire/GLib headers) for this step only; there is no podman in an image
   build;
3. runs `miosd shaderglass bake --root / --archive <asset>`, which checks the
   asset's name and sha256 against the pin again, clones the tag and checks its
   commit against what upstream advertises, archives that commit
   (`git archive`, before any patch), applies the MiOS WineCap patches (a patch
   that no longer applies stops the build), runs `make -C WineCap all`, checks
   the result is a Winelib x86-64 object, and writes the tree and its
   `INSTALLED.json` (`resolved_by`, `pin`, `source_commit`, toolchain);
4. removes the builder packages again and records the release in the version
   manifest and SBOM.

The GPL-3 section 6 Corresponding Source lands in `bake.source_dir`
(`/usr/share/mios/sources/shaderglass`) before the binaries do:
`ShaderGlass-<tag>.tar.gz` (the tagged source), `patches/` (the MiOS patches, in
the order applied) and `SOURCE.json` (commit, archive sha256, and how each
binary comes from them). `ShaderGlass.exe` is upstream's own release build of
that tag. `miosd shaderglass status` shows the directory as
`corresponding_source`. Nothing under the image root changes unless every step
passed, and a failed bake fails the image build.

The pin is a reviewed release the patches apply to: moving it means a new
`version` and `sha256` in `[build.pins.shaderglass]` (`just refresh-pins`).
Hosts take newer releases with `mios-shaderglass install`, into `update_dir`.

## Commands

```
mios-shaderglass toggle | setup | cycle | save | stop | status
mios-shaderglass install        # newest verified release into update_dir (alias: update)
miosd shaderglass bake --root <image root> --archive <pinned asset>
                                # the image build's step (automation/65-bake-hyprland.sh)
miosd shaderglass resume        # start the supervisor and re-attach what a dead one left
miosd shaderglass status        # JSON: panes (profile, restarts, command_channel, menu, last save, placement_gave_up),
                                # hypr3d_room, and the state store
```

## Geometry

Hyprland emits no geometry events, so the supervisor polls the target and puts
the pane on it. hyprctl reports integer logical geometry, and the pane must
match it exactly: a pane one pixel off (wider, narrower, shifted) is drift and
is re-placed. A target rectangle the pane cannot land on (a fractional output
scale that cannot represent it, a client that snaps its size) is re-sent at most
three times. A new target rectangle starts a new budget, and so does a pane
that moves away from where it kept landing (pushed off by Wine or the operator),
so a large drift after a give-up is still corrected and the follower never
loops.

Earlier builds compared with a 1 px tolerance. A pane that ended one pixel wider
than its target, or a target resized by one pixel, was then treated as
"already there" and never corrected.

## Requirements and limits

* The command channel needs the WineCap built from the current patch
  (`mios-shaderglass install --force` rebuilds it). With an older WineCap,
  `cycle` falls back to ShaderGlass' `n` key and setup to its `m` key (a
  relative toggle), and nothing is saved (`status` shows
  `command_channel: false`).
* Each session keeps its 2D/3D hand-over files under its own
  `$XDG_RUNTIME_DIR` (`state.runtime_state`, `state.room_requests`; the primary's
  is `/run/user/<uid>`), never in the shared `/tmp`. A nested session runs its own
  supervisor unit and never touches the user manager: no
  `systemctl --user import-environment`, no xdg-desktop-portal-hyprland restart
  (that compositor is not the one the user manager's portal serves).
* In a nested session the keys ask that session's own compositor whether its
  Hypr3D room is up (`hl.plugin.hypr3d.active`), so Super+G / Super+Shift+G /
  Super+Alt+G reach the nested room's CRT presets and never follow the
  primary's room. The plugin still writes `/tmp/hypr3d-status.txt`; the nested
  sandbox gives each session its own copy (`[desktop.nested].private_files`,
  `private_tmp`).
* On a mobile output the `[desktop.mobile]` tile rule never matches the pane's
  class (`negative:` + `[desktop.shaderglass.window].class`): the rule is made
  after the static ones and its `tile` would otherwise override the pane's float
  and pin. Should a pane still map tiled, the supervisor floats and pins it, at
  most three times (paced by `follow.settle_ms`) until it reports both.
* A key's failure becomes a desktop notification that waits at most
  `notify_timeout_s` (2 s) for the notification server; the error is in the
  journal either way, and a server that never answers no longer holds the key
  for D-Bus' 25 s ("Failed to show notification: Timeout was reached").
* Profiles are per window class, not per window: two windows of one app share
  their shader.
* `state.persist = false` turns saving and restoring off. Every pane then starts
  from the default profile.

## Verifying

```
MIOS_SHADERGLASS_MIOSD=<candidate> python3 tests/test-shaderglass.py   # SSOT/source, install, update, image bake
python3 tests/test-shaderglass-state.py                       # SSOT/source + glue (positive and negative)
MIOS_SHADERGLASS_MIOSD=<candidate> MIOS_SHADERGLASS_OLD_MIOSD=/usr/bin/miosd \
  MIOS_SHADERGLASS_BASE_MIOSD=<previous build> \
  python3 tests/test-shaderglass-state.py Binary              # real binary, hermetic homes and sandboxed /tmp, /run/user/<uid>
MIOS_LIVE_NESTED=1 MIOS_SHADERGLASS_MIOSD=<candidate> MIOS_SHADERGLASS_INSTALL_DIR=<private install> \
  MIOS_SHADERGLASS_PRIVATE_TMP=<dir> bwrap --dev-bind / / --bind <dir> /tmp -- \
  python3 tests/test-shaderglass-state.py LiveNested          # real ShaderGlass in an owned nested PiP session
MIOS_LIVE_NESTED=1 MIOS_NESTED_LAUNCHER=<candidate mios-gen> \
  python3 tests/test-shaderglass-state.py LiveMobile          # the pane rule against the mobile tile rule
```

Without `MIOS_SHADERGLASS_PRIVATE_TMP` (and the matching private `/tmp`) the live
test skips the Hypr3D room / Theatre steps. The installed miosd, the negative
control, always runs with a private `/tmp` of its own: it writes the primary's
hand-over files whatever compositor it serves.

The live test never touches the primary compositor, your prefix, state or
portal. It runs its own nested session, D-Bus, portal stack and Wine prefix, and
uses the installed miosd + WineCap as its negative control (the choice is lost
there).

See the [adaptive compositor engineering guide](framerate.md#adaptive-rendering) for the proposed cross-session behavior, measured limits and linked implementation tasks.
