<!-- AI-hint: Desktop frame-rate policy: tiers, VRR cap, extended-vblank display modes (DP-3 90 Hz) and the confirm-or-revert guard; plus how Hypr3D windows open at Retina size. -->
<!-- AI-related: usr/share/mios/mios.toml [desktop.framerate], src/mios-rs/miosd/src/framerate.rs, src/mios-rs/miosd/src/framerate/plan.rs, tools/native/mios-resolver/src/framerate.rs, tools/native/mios-resolver/src/edid_timing.rs, tools/native/mios-gen/src/hypr3d_spawn.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/framerate.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/framerate.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/spawn.rs -->
# Desktop frame rate and Retina window opening

## Frame-rate tiers

`miosd framerate serve` (the user unit `mios-framerate.service`) picks one tier. It sets the rates of the 2D
compositor, Hypr3D, the glass and the wallpaper. The first match wins:

| Tier | When | Desktop D | Glass G | Wallpaper W |
|---|---|---|---|---|
| unlocked | `miosd framerate set-unlocked on` ("at risk") | the output maximum, no cap | D/2 | D |
| gaming | a GameMode client is registered | 120 | 60 | 60 |
| battery | UPower `OnBattery` | 60 | 20 | 30 |
| performance | power profile `performance` | 90 | 30 | 45 |
| balanced, power-saver | the power profile | 60 | 20 | 30 |

- **G** sets the Hyprglass re-sampling rate and the Hypr3D refraction and reflection rate.
- **W** bounds the native wallpaper and the Hypr3D live dome.
- The numbers are in `[desktop.framerate.tiers]`. The configurator lists them under Displays.
- `miosd framerate status` shows the running tier.

## Living wallpaper

The Adaptive Rendering Fabric budgets background motion independently of output resolution, scene scale,
glass and input. The table gives ceilings. Once `miosd` takes over from the login projection, a native moving
mesh asks for one sample per authored phase step. The shader also advects the field in wall time. For
slow motion the request keeps at least one sample per six authored steps to limit color drift. In whole
frames per second, the request is `ceil(max(reference × speed, reference / 6))`. The reference comes from
`theme.wallpaper.framerate` and speed from `theme.wallpaper.motion.speed`. The default 30 and 0.40 request
12 FPS. Live W takes the lower of this request and the existing ceiling. A 5 FPS coverage cap still wins.
Unlocked skips the motion request. Explicit background ceilings still apply. Web and non-native renderers keep their original policy.

- The optional `desktop.framerate.covered_wallpaper_fps` limits W while a focused, mapped window
  is maximized or fullscreen on a local, active display and during the gaming signal and its exit hold.
  `desktop.framerate.gaming_glass_fps` limits G only during that gaming interval. Both are global
  ceilings. A hidden window or one on an excluded display cannot trigger coverage. When coverage
  clears, the planner starts from the current tier and motion settings again. For example, a 5 FPS
  ceiling over the default motion yields 12 FPS visible, 5 FPS covered and 12 FPS visible again.
- Set `theme.wallpaper.motion.speed` to zero to hold the settled image after the initial color spill. A new
  output, geometry or scale change, or a recreated HDR surface initializes its own field again. The rate
  watcher sleeps when the last image settles and reads the latest state on wake. Setting W
  to zero in the compositor would remove throttling, so the native producer handles the hold.
- Use `desktop.framerate.tiers.<tier>.wallpaper_divisor` for the tier budget. The device-class ceiling
  and each remote output's `theme.wallpaper.native.remote_fps` remain in force. A remote still stays still
  even when the same session also has a physical display. The host matches existing layers by output name
  as displays connect or disconnect. A surviving output keeps its own simulation and geometry even when
  Qt renumbers the screen list. Qt can still repaint a held image during a display change.
- The producer allows one outstanding field update per output and drops missed deadlines. It uses elapsed
  time for advection when callbacks arrive more slowly. A failed callback hook falls back to a timer on that
  output. Qt can issue an extra commit after a timer-driven recursive texture update.
- The launcher allows one second for the slowest positive callback rate plus Qt's 100 ms grace. This keeps
  Qt from treating a deliberately delayed callback as a hidden window. It honors an explicit
  `QT_WAYLAND_FRAME_CALLBACK_TIMEOUT` and leaves other applications and the web renderer alone.
- The ocean shader changes the whole visible field. The host limits damage by output and avoids a pixel
  readback. It preserves the simulation grid, reference kernel, aspect ratio, color transforms and HDR admission.
  The display mode, refresh and input path never change to regulate the effect.

For verification, compare the wallpaper process's DRM engine-time deltas with an inactive interval at the
same output settings. Deduplicate descriptors by device and DRM client ID. Report the compositor and overall
GPU separately. `hyprctl mios-pacing status` shows frame callbacks and the compositor's render meter.
Neither measures physical scanout. `MIOS_WALLPAPER_SOFTWARE_TEST=1 python3 tests/test-wallpaper-per-output.py`
checks stills, motion and the identity of surviving wallpaper windows using Qt, Xvfb and software rendering.

## Power profiles

Choose one in the power menu of the top bar, or in Settings > Power, which lists the first three.

| Profile | TuneD profile | What it does |
|---|---|---|
| MiOS Power Saver | `mios-host-powersave` | no CPU boost; NVIDIA GPUs get 55 % of their default power limit |
| MiOS Balanced | `mios-host` | the CPU idles and boosts as needed |
| MiOS Performance | `mios-host-performance` | full CPU clocks and short idle states; on an AMD X3D CPU, the large-cache cores first |
| MiOS Gaming | `mios-host-performance` | the same, plus GameMode and its frame-rate tier |

The profiles are in `[host.tuning.profiles]`, their names in `[desktop.topbar] power_profiles`. `tuned-adm active` shows the running one.

## How D is held on an output

| Output | Mechanism |
|---|---|
| VRR active and `mios-pacing` loaded (the default on DP-3) | The plugin caps commits at D. There is no modeset and the change is instant. |
| No VRR, or the output is listed in `mode_outputs` | The daemon switches the display mode. |
| `HEADLESS-*` (RDP/VNC) | Never capped or re-moded. These outputs keep their own pacing (`[remote.rdp]`). |

When the daemon switches a display mode, it picks the mode like this:

1. An advertised (EDID) mode within `mode_tolerance_hz` (0.5) of D is used as it is.
2. Otherwise, with `modes = "extended-vblank"`, the daemon derives a timing from the panel's own EDID. It takes the
   fastest detailed timing at the output's size and adds blank lines to the vertical front porch until the rate is
   D. The horizontal timing stays the same, so the panel sees its native timing with longer frames. This is also what
   VRR does on every frame.
   - The pixel clock is truncated to whole MHz first. Hyprland 0.56 reads a modeline's clock as a float into the
     `uint32_t` `drmModeModeInfo.clock`, then multiplies by 1000 (`config/shared/monitor/Parser.cpp`). A fraction of
     a MHz is therefore dropped. The daemon derives the timing from the clock Hyprland really programs, so the rate
     it plans, verifies and reports is the rate on the wire.
   - The line rate drops by less than 1 MHz / htotal. On DP-3 that is 161.566 to 161.479 kHz, or 0.05 %.
3. Otherwise, the nearest advertised mode is used.

DP-3 (LG 24GL600F) advertises 144, 120, 100, 75, 60 and 50 Hz, but no 90 Hz mode. Its range limits are 48-144 Hz.
For 90 Hz the daemon derives this timing:

    modeline 332 1920 1944 1976 2056 1080 1755 1760 1794 +hsync +vsync    # 90.010 Hz, 161.479 kHz

The earlier derivation kept the 144 Hz clock, `modeline 332.18 ... 1795`, which claims 90.009 Hz. Hyprland programs
332 MHz from it, so the panel would really get 89.960 Hz. The unit tests keep that string as a negative control.

`miosd framerate modeline DP-3 --hz 90` prints this timing without changing anything. The command refuses in these
cases:

- the rate is outside the EDID range limits, for example 40 Hz;
- the rate is above the base timing, for example 165 Hz;
- no EDID timing exists at the output's size;
- the input is not an EDID.

With `modes = "advertised"` (the vendor value), 90 Hz becomes 99.93 Hz on the mode path. Binaries built before
extended-vblank refuse the other value, so a host or user tier opts in.

## Every display-mode change can be undone

- A switch is verified within `revert_timeout_ms` (5 s): the output must show the mode with DPMS on. If it does not,
  the daemon reverts the switch and blocklists that mode for this panel.
- A verified mode that this panel has not confirmed before is restored after `mode_confirm_s` (15 s), unless
  `miosd framerate confirm-mode` keeps it. After a missed confirmation, the panel gets no more automatic modesets
  until you run `miosd framerate confirm-mode --reset`.
- A mode pinned in `[desktop.hyprland.monitors.<name>].mode` is never changed.
- Stopping the daemon restores every mode it changed.
- The way back is never a mode the output does not advertise. The daemon names the mode an output shows (its baseline,
  and the snapshot for every revert) in this order:
  1. the exact string it set itself (an advertised mode or its own modeline), while the output still shows it;
  2. the advertised mode the output shows;
  3. the shown mode, for an output that advertises nothing (a virtual or nested output);
  4. otherwise the configured monitor rule's advertised mode: "preferred" is the EDID's first timing, "highrr" the
     fastest. This covers a modeline set by someone else, for example a one-off trial.

  The fourth case is logged. Going back to it is a real change, so it is not exempt from the confirmation. A
  `WxH@Hz` string of an unadvertised rate is never used. Hyprland would turn it into a custom CVT timing without
  reduced blanking, which is not in the EDID.
- A config reload re-applies the mode the daemon set. This includes a modeline. Only a `WxH@Hz` string or a
  well-formed modeline from the state file is replayed.

### Holding DP-3 at a real 90 Hz

The daemon does this natively once a host or user tier opts in:

    [desktop.framerate]
    modes = "extended-vblank"
    mode_outputs = ["DP-3"]

After a SIGHUP (or the next start) the daemon holds every tier on DP-3 with a display mode instead of the VRR cap.
A mode pinned in `[desktop.hyprland.monitors.DP-3].mode` takes precedence: a pinned `mode_outputs` output keeps the
VRR cap when it has one.
Each new mode goes through the guards above: verified within 5 s, restored after 15 s unless
`miosd framerate confirm-mode` keeps it. Remove the fragment to go back to the VRR cap.

`miosd framerate modeline DP-3 --hz 90` prints the timing and the `hl.monitor` Lua that applies and restores it,
without changing anything. A one-off trial outside the daemon (arm a 15 s revert timer first, switch, verify, confirm
or let it revert) is a lead/operator integration step and is not shipped in the image. Its rules:

- Only the operator confirms, after looking at the panel. `hyprctl` reports the new mode even when the panel shows
  no signal, so a script cannot tell. The same holds for `miosd framerate confirm-mode`.
- Before the trial is made persistent (the `[desktop.framerate]` fragment above), the panel goes back to its
  advertised mode. The daemon's baseline is then that mode, and its own guarded switch brings 90 Hz back.

## Hypr3D windows open at Retina size

With `[desktop.hyprland.hypr3d.spawn] criterion = "retina"`, a window that enters the 3D room opens at magnification
M = 1. One window texel covers one output pixel at the window's centre, and text appears at the flat desktop's size.

`mios-gen` computes the spawn distance and scale per output from these inputs:

- the mode, scale and transform (landscape, portrait, flipped);
- the reserved bars;
- the mobile flag;
- the text size (`text_size_source`).

Windows larger than the work area are handled in two steps:

1. They are resized to fit (`fit = "resize"`, `fit_margin_px`).
2. A client that refuses the smaller size is pushed back instead, down to the `min_text_px` legibility floor. Nothing
   is cropped.

The configurator shows the criterion, reading distance, fit, legibility floor, cascade and pixel snap.
`mios-gen hyprland-3d-spawn` prints the plan for each output. `src/mios-rs/mios-tests/src/hyprland_and_3d/live/spawn.rs`
measures M on screen in a nested room.

## Verifying in a nested session

`MIOS_LIVE_NESTED=1 cargo test -p mios-tests hyprland_and_3d_live`, run from `src/mios-rs` inside a MiOS desktop session, runs
every check in a nested PiP session of its own (`mios-gen nested-session --layout pip`). In `live/framerate.rs` the
daemon uses a private bus with stand-in power-profile, UPower and GameMode services, and private SSOT tiers. Without a
desktop, the daemon's part runs against a stand-in compositor. The tests check the following:

- each tier's cap, pre-render meter, glass rate and wallpaper callbacks;
- the Hypr3D room's rates;
- the extended-vblank plan and its revert path;
- the Retina numbers of the plugin and of `mios-gen hyprland-3d-toggle` (`live/spawn.rs`).

A nested session has these limits:

- **The tiers are scaled.** The nested window gets frame callbacks at the primary's own cap, so the test uses tiers
  of 18, 24, 30 and 36 Hz instead of the real ones.
- **A modeline cannot be verified.** Hyprland takes a modeline only on a DRM output, so a nested output cannot show
  one. The test covers the planned modeline and the revert-and-blocklist path. The verified path, where a mode is
  kept only after `confirm-mode`, needs the real panel.
- **The PiP window sets the viewport.** The primary owns the PiP window's size and orientation. A mode, scale or
  transform requested from inside the nested session shows in `hyprctl`, but the output keeps the size the parent
  gave it. Headless outputs do not work in a nested session: they get no swapchain. So rotated and phone outputs
  (1170x2532 at scale 3, mobile) are covered by the plans that `src/mios-rs/mios-tests/src/hyprland_and_3d/room.rs`
checks without a desktop.
