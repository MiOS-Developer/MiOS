<!-- AI-hint: Desktop frame-rate policy: tiers, VRR cap, extended-vblank display modes (DP-3 90 Hz) and the confirm-or-revert guard; plus how Hypr3D windows open at Retina size. -->
<!-- AI-related: usr/share/mios/mios.toml [desktop.framerate], src/mios-rs/miosd/src/framerate.rs, src/mios-rs/miosd/src/framerate/plan.rs, tools/native/mios-resolver/src/framerate.rs, tools/native/mios-resolver/src/render_view.rs, tools/native/mios-resolver/src/edid_timing.rs, tools/native/mios-gen/src/hypr3d_spawn.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/framerate.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/framerate.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/spawn.rs -->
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

## Render settings per view

`miosd framerate status` ends with one line per view. `--json` lists the same records under `views`. Each record belongs
to one account, compositor instance, view, output and generation. Two seats on one GPU therefore hold separate records.
A new size, rotation, format or transport starts a new generation, and an update meant for the old one is refused.

- **Viewport:** the output's mode after rotation, in physical pixels. The desktop scale does not change it, so a 1440p
  output is 2560x1440 at any desktop scale.
- **Scene scale:** `hypr3d_render_scale` of the running hardware profile, else
  `desktop.hyprland.hypr3d.config.render.scale`, else 1. No GPU tier supersamples on its own. The daemon and the room
  toggle resolve it the same way, so leaving a reduced scene returns to the operator's own value.
- **Multisampling:** `render.msaa`, one of 0, 2, 4, 8 or 16. Unset is off. Any other value is off, with the reason in the
  toggle's output and in the status. The toggle always sends a value, because the plugin's own default is 4 samples.
- **Applied:** what the renderer confirmed. Without the 3D room this is native output. With the room loaded it stays at
  the last confirmed value, or `unconfirmed`, because the plugin's status file is shared by the whole host.
- **Capabilities:** an unmeasured field is left out. Reconstruction needs the format, GPU timer, memory limit and shader
  probes, so a view without them renders at native resolution.
- **Requests:** `miosd framerate negotiate '{"version":2,"scale":1.0,"scope":{"scope":"canvas"}}' --output DP-1` prints
  what that view would get, with a reason for each field that differs. It changes nothing. A request without `version` is
  protocol 1 (`scale`, `msaa`). A window scope whose window is closed, or now belongs to another process, answers `off`.

While `[desktop.framerate.adaptive]` runs, a separate thread also reads GPU engine time and the CPU, memory and disk stall
counters every `sample_ms` (500 by default, 0 = never). Each value is a share of that interval. The latest reading is in
the state file under `adaptive.load` with its age at the last apply. `null` means unknown, never idle. GPU time covers the
clients of this account only. These readings only explain a late frame (see "stalled host" below). They never lower quality.

### Adaptive quality

`[desktop.framerate.adaptive]` is on by default. A governor watches every output. When an output's frames take longer on the
GPU than its refresh allows, the effects give way in steps. They come back once there is room.

- `mode = "auto"` applies the steps and logs each one with `adaptive:`.
- `mode = "shadow"` measures, reports and changes nothing. Each step it would take is logged with `shadow:`,
  `adaptive.steers` is false and `adaptive.band` stays 0.
- `mode = "native"` does neither.

The glass and the wallpaper have one rate for the whole desktop, so the output that needs the most relief decides. A remote
output decides only when no local one is on. In the state file, `adaptive.band` is the step in force and
`adaptive.governor` lists every output with its step and the reason. The unlocked tier never gives way.

- **Budget:** the time for one frame at the requested rate. A view paced at 90 on a 144 Hz display gets 11.11 ms, and the
  display keeps 144 Hz.
- **Evidence:** the GPU times and timeline of `hyprctl mios-pacing status`. A sample older than `observation_ms`, a
  repeated frame or a missing one decides nothing and restarts the wait for recovery.
- **Down:** after `fast_degrade_windows` observations in a row whose p95 GPU time exceeds the budget, or whose share of
  GPU-late frames reaches `miss_fraction`. Each observation covers the last two seconds. Late means behind the display's
  next refresh, so for a view paced below the refresh only the GPU time counts.
- **Up:** after `recover_hold_ms` with p95 below `gpu_budget_fraction` (0.8 by default) of the budget. A recovery that does
  not last doubles the next wait, up to eight times.
- **Order:** wallpaper rate (8 Hz), then glass at 20 Hz and half density, then glass at 10 Hz and a quarter of the density
  with the wallpaper at 5 Hz, then the 3D room down to `scene_min_scale` over the resolutions that DLSS, FSR and XeSS use:
  0.769, 0.667, 0.588, 0.5, 0.435 and 0.333 per axis (at 0.667 two steps: 59 %, then 44 % of the pixels). The room is a step
  only with `scene_min_scale` and `allow_subnative_scene`. The desktop rate, the shell, windows and the display mode are never
  reduced.
- **Stalled host:** late frames with cheap GPU work are reported as `host` with the most stalled resource, or `other`.
  They never cost quality.
- **`gpu_shares`:** live outputs keep their rate. Remote outputs and capture copies share what is left of
  `gpu_budget_fraction`, the cheapest first. With no local output on, the remote outputs are the live ones.

The record does not yet name the effect scope (off, one window or the whole canvas). ShaderGlass still owns that choice.

### Glass below full density and rate

`hyprglass-backdrop-reconstruction.patch` makes the reduced steps look better. It works only on the picture seen *through*
glass. Windows, text, the cursor and the glass edge are always drawn from the real frame at full density. Both parts are
settings of `[desktop.hyprland.hyprglass.config]`.

- **`backdrop_upscale`:** glass sampled at a quarter of the density is brought back to half density before it is drawn.
  `1` uses bicubic weights. `2`, the default, lets a small trained network (304 weights) correct them from the pattern of the
  16 nearest samples. Where the preset's blur is outside 0.85 to 2 native pixels, `2` falls back to bicubic. At full and
  half density neither runs.
- **`backdrop_generate`:** glass samples what is behind it at the glass rate, which is lower than the desktop rate. On the
  redraws between two samples of a moving backdrop, the pane shows generated steps: a mix of the last picture shown and the
  new sample. It is a cross-fade. It does not estimate motion. The new sample is complete one sample interval after the last
  full redraw before it, so a fast backdrop trails by less than that. A pane that moves or changes size, a backdrop redrawn
  no more often than it is sampled, and a pane redrawn only in part show the real sample at once. No redraw is added, except
  one to finish the last step when nothing else redraws the pane.

Below half density the sample is also taken in two halvings, so every pixel behind the glass counts and text does not shimmer.

**The network.** `cargo run --release -p xtask -- glass-scaler --root ../..` in `tools/native` trains it from pictures it
generates itself: lines, shapes, noise and letter-like cells, in linear light up to ten times white and in encoded SDR. No
other picture or weight is used. The same seed gives the same bits, `--check` proves that the committed weights came from this
code, `--score` prints the table below and `--glsl` prints the shader constants. The output is a weighted mean of nearby
samples with weights that sum to one, clamped to their range. Brightness above white, wide-gamut values and transparency
therefore pass through.

PSNR against native glass at the shipped blur (1.41 px), in dB. Higher is better. The letters were never trained on.

| Picture | bilinear | bicubic | network | sampled at half density |
|---|---|---|---|---|
| lines | 24.3 | 25.8 | 27.9 | 41.3 |
| shapes | 29.1 | 31.8 | 35.9 | 46.7 |
| fine noise | 46.1 | 48.2 | 47.6 | 68.9 |
| letter-like cells | 28.7 | 28.9 | 29.4 | 38.3 |
| letters, held out | 26.9 | 27.0 | 27.1 | 37.9 |

The network clearly helps on edges, hardly at all on text, and loses a little on fine noise. Half density stays far better,
which is why the quarter is the last step.

**Real and generated frames are counted apart.** In `hyprctl hyprglass stats`, `windowCacheMisses` and `layerCacheMisses` are
real samples. `backdropGenerated` counts generated pictures, and `backdropReconstructed` and `backdropLearned` count upscaled
ones. None of them is a displayed frame: those are in `hyprctl mios-pacing status`. With `debug = { timers = true }` the stages
`reconstruct_backdrop` and `generate_backdrop` give the GPU time for windows. A panel's share is inside `layer_sample` and
`layer_composite`.

## Windows at another resolution

A window's picture does not always have the size it is drawn at. An app that only knows whole scales draws at 200 % on a
125 % screen, a video has its own size, and a nested session, remote desktop or virtual machine brings a whole desktop. The
compositor used to read such a picture once per pixel with a bilinear filter: soft when it grows, and shimmering when it
shrinks below half, because most of the source is skipped. `hyprland-mios-resample.patch` filters it in the same draw.
`[desktop.hyprland.resample].mode` chooses how:

- **`learned`**, the default: a network of 352 weights moves the kernel along edges.
- **`spatial`**: the same kernels without the network. Catmull-Rom when the picture grows, area coverage when it shrinks.
- **`off`**: the one bilinear read.

A window whose picture fits its place on screen is drawn as before. So are windows that use `nearest_neighbor`, windows while
they are changing size, and external video textures. Colour management comes after the filter, and weights that sum to one keep HDR
values, wide gamut and transparency intact. If the packaged shader is missing or does not compile, windows use the bilinear read.

**Canvases.** `canvases` asks matching windows to draw at a multiple of the output's resolution, from 0.25 to 4, with the window
rule `render_scale`. At 1.5 a nested session, a remote desktop or a video draws 2.25 times the pixels and is filtered down:
supersampling for that window only, on a desktop that keeps its own resolution. Below 1 the window draws less and is rebuilt.
The app must follow Wayland's fractional scale protocol. X11 apps do not. Full-screen windows are excluded, so they keep the
output's resolution and can still be scanned out directly.

A nested session follows it through `aquamarine-mios-density.patch`. The library it draws with had no such support: on a 150 %
desktop every session was drawn at 100 % and enlarged, text included. It now draws the pixels its host asks for and is placed at
its logical size. The session reads the density from its output's physical size (1/96 inch per logical pixel), so a session with
`scale_mode = "native"` keeps its size and only gets finer. On a host without the two protocols nothing changes.

**Scale range.** The desktop and the HUD go from 33.3 % to 400 % in 1 % steps (`[desktop.scaling].session_min`, `session_max`,
`session_step`). A nested session takes the same steps around the size that fits its window, between `[desktop.nested].scale_min`
and `scale_max`. The Displays app offers the resolutions of DLSS, FSR and XeSS as presets below 100 %. Names differ between the
three, so MiOS uses the numbers:

| Per axis | Share of pixels | DLSS | FSR | XeSS |
|---|---|---|---|---|
| 0.769 | 59 % | | | Ultra Quality Plus |
| 0.667 | 44 % | Quality | Quality | Ultra Quality |
| 0.588 | 35 % | Balanced (0.58) | Balanced | Quality |
| 0.5 | 25 % | Performance | Performance | Balanced |
| 0.435 | 19 % | | | Performance |
| 0.333 | 11 % | Ultra Performance | Ultra Performance | Ultra Performance |

The desktop scale changes the size of things, never the sharpness: the screen keeps its own mode. This holds on old modes too, such
as 640x480 on a CRT, where a scale below 100 % makes room for a whole desktop.

**Text and cursors** are drawn at the output's resolution or above it:

- A Wayland app and the HUD draw at the exact scale. An app that only knows whole scales draws at the next one up, and the picture
  is filtered down. Canvases are above 1.
- The cursor is drawn for the output's scale and never goes through the network.
- Text in the 3D room goes below it only in the last quality steps, under load.
- X11 apps are the exception. They draw at 100 % on every screen, so above 100 % their text is enlarged by the network. With
  `[desktop.hyprland.config.xwayland].force_zero_scaling = true` they draw at the screen's resolution instead.
  `hyprland-xwayland-text-size.patch` then sets `Xft.dpi` to 96 times the largest scale, and window placement converts the sizes
  that games declare. Toolkits read that value when an app starts. Apps that ignore it get smaller. The setting is off until it
  has been tried on a scaled screen.

**The network.** `cargo run --release -p xtask -- resampler --root ../..` in `tools/native` trains it like the glass network: from
generated pictures only, with the same bits for the same seed. `--check` proves that the committed weights and shader came from
this code, `--score` prints the table below, and `--glsl` writes the shader again. It was trained for 0.33 to 2 source pixels per
drawn pixel. From 1.75 on only the area mean runs, which is already right there.

PSNR against a picture drawn at the output size, in dB: bilinear / kernels / network. Higher is better.

| Source pixels per pixel | lines | shapes | fine noise | letter-like cells | letters, held out |
|---|---|---|---|---|---|
| 0.5 (drawn twice as large) | 14.5 / 15.3 / 16.5 | 20.8 / 22.4 / 25.8 | 37.3 / 39.0 / 38.7 | 20.9 / 21.6 / 22.8 | 18.7 / 18.9 / 19.0 |
| 0.8 | 21.9 / 23.3 / 25.6 | 28.3 / 30.5 / 35.7 | 40.4 / 43.0 / 41.9 | 22.9 / 24.4 / 26.7 | 17.9 / 18.2 / 18.0 |
| 1.25 | 33.8 / 36.2 / 38.0 | 36.8 / 39.3 / 40.8 | 46.8 / 49.3 / 47.6 | 29.9 / 31.0 / 32.4 | 24.1 / 25.7 / 27.0 |
| 1.5 | 38.7 / 39.5 / 40.4 | 44.5 / 46.4 / 46.8 | 55.2 / 55.8 / 55.1 | 26.3 / 27.1 / 27.6 | 24.7 / 25.1 / 25.3 |
| 3 (drawn three times smaller) | 35.0 / 54.4 | 32.6 / 51.9 | 50.9 / 69.8 | 22.8 / 42.1 | 14.9 / 36.6 |

Edges gain most. Text gains little, and fine noise loses up to 2.3 dB against the plain kernels. The network sees one picture at a
time, so it cannot remove shimmer that an app has already drawn.

**The 3D room.** `hypr3d-mios-resample.patch` uses the same file. Below full resolution the room is drawn with at least
`subnative_msaa` samples per pixel, and the network rebuilds it at the output's size. `[desktop.hyprland.hypr3d.config.render]
.resample` takes the same three values. The samples are not optional: from one sample per pixel the network sharpens stair steps
and ends up below the bilinear read, so without multisampling the room uses that read. Above full resolution the box filter
stays, because it averages the detail inside textures, which multisampling does not cover.

The final draw was tested on a GeForce RTX 3060 Ti with a made-up room of thin bars, a line floor and text panes at 1280x720. PSNR in
dB against the mean of 64 shifted pictures:

| Room resolution per axis | Share of pixels | Samples | bilinear or box | kernels | network |
|---|---|---|---|---|---|
| 1 | 100 % | 1 (the default) | 30.5 | | |
| 1 | 100 % | 4 | 38.3 | | |
| 0.817 | 67 % | 4 | 32.9 | 33.9 | 34.3 |
| 0.667 | 44 % | 4 | 30.7 | 31.6 | 32.1 |
| 0.5 | 25 % | 4 | 28.0 | 28.8 | 29.5 |
| 0.667 | 44 % | 1 | 29.5 | 29.2 | 28.0 |
| 1.5 | 225 % | 1 | 36.4 | 33.8 | 33.7 |

So a room at two thirds of the resolution with 4 samples came closer to the reference than the full-resolution room without
multisampling. What the samples cost in GPU time on an integrated GPU has not been measured yet.

`hyprctl mios-resample` answers with the mode, whether the shader is loaded, how many window draws used it, the last pair of
sizes, and every window with a canvas: the size of its picture and its place on screen.

## HDR, depth and refresh on each output

Every output gets the best mode that is verified as a whole: resolution, refresh, bit depth, chroma, primaries and transfer
function on the same link at the same time. Two separate maxima never add up to a mode. There is no fixed MiOS ceiling, and no
monitor value is written into the source.

- **Target:** the deepest full-chroma picture, RGB or YCbCr 4:4:4, in BT.2020 with PQ or another negotiated color mode. Local,
  remote and virtual outputs follow the same rule. Reduced chroma is a compromise: it is reported and never chosen silently.
- **3D room:** windows keep the compositor's 16-bit float on every copy, also on a rotated output and for a window larger than
  the output. An 8-bit copy turned linear 3.0 into 1.0 and 0.0012 into 0 on b550.
- **Glass and room limits:** the compositor's linear HDR buffer counts 1.0 as 80 nits and holds colours outside sRGB as negative
  values. Glass and the 3D room limit light to the output's peak in that unit. Glass adds no light above its backdrop.
- **Output depth:** a monitor rule's `bitdepth` can be 8, 10, 12 or 16. Above 10 the compositor scans out from 16 bits per
  channel and lets the link go that deep. If the output refuses, it falls back to 10 bits, then 8. The Displays app and
  `mios-displays apply OUTPUT --bitdepth N` can ask for it, and the app offers only depths the link carries. Both go back
  on their own when the compositor does not reach it. Hyprland reports the buffer, so a 16-bit buffer reads back as 12-bit.
- **Profile:** one profile for each output holds refresh, depth, primaries, transfer function, reference white and peak
  luminance. It is worked out again on hotplug, on a mode change and when a window moves to another output. User
  preferences win.
- **Fallback:** when the wanted mode does not fit, the best stable mode that fits is used and each compromise is reported. An
  unsupported mode is never forced.
- **Handoffs:** native HDR passes through the Ship and 2Ship renderers, the 2D desktop, the 3D room, glass, ShaderGlass,
  extensions, HUD, wallpaper, neural scaling and frame generation. Processing is linear and high precision, with one
  conversion for each path. A gamma table, stretched SDR or a nested game compositor does not count as native HDR.
- **Evidence:** a 10-bit framebuffer, an FP16 buffer or an HDR badge on the monitor does not prove the depth on the cable.
  Report it as measured only when the driver or the display states the depth of the running signal.
- **Kept apart:** real and generated frame rate, GPU time, pacing and latency. Also mastering peak, panel peak, sustained
  brightness and reference white.

`mios-displays link [OUTPUT]` is the first check. For each output it reads the EDID, the connector and the link, and lists in
`options` the resolution, refresh and depth combinations that hold together at full chroma. `best` marks the real trade-offs:
no other option is at least as good in all three. The Displays app offers those as Best combinations. A lower resolution can free
bandwidth for more refresh or depth, so nothing is ranked by one maximum alone.

- **Between the listed rates:** `[desktop.displays].between_refresh_hz` names rates to offer at each listed size, when the
  display's refresh range allows them. MiOS runs the fastest listed timing at a slower clock. An extended-vblank mode keeps
  the fast clock and so leaves no room for depth. On the reference machine 2560x1440 at 90 Hz takes 372 MHz this way and
  carries 12 bits over HDMI 2.0; the extended-vblank one takes 593 MHz and carries 8. Such a mode is calculated, and the
  display may still refuse it, so it goes back on its own unless it is kept.
- **HDMI:** the source counts as HDMI 2.1 only when the kernel lists a mode that HDMI 2.0 cannot carry. A 4K mode at 120 Hz is no
  proof, because the kernel also lists it for 4:2:0 color on HDMI 2.0. Cables do not report their rating, so `cable.detected` is false.
- **DisplayPort and USB-C:** the link in use is read from the display's registers. It has trained through the source, the cable
  and the display, so it limits all three. Reading it needs root; without it the output reports an error and no options.

The result is calculated, so `measured_wire_depth` is null. Compression is not assumed. The driver picks the depth it sends, and
the compositor's own buffer can be shallower than the link allows.

On the reference machine this explains the missing 240 Hz mode: the display's 2560x1440 timing at 239.97 Hz needs
1056.75 MHz, and the HDMI 2.0 output stops at 600 MHz. At 143.99 Hz (593.75 MHz) only 8 bits fit in full chroma. The display's own
HDMI 2.1 input would carry 12 bits at 239.97 Hz.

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
Neither measures physical scanout. `MIOS_WALLPAPER_SOFTWARE_TEST=1 MIOS_CASE=wallpaper cargo test --manifest-path src/mios-rs/Cargo.toml -p mios-tests hyprland_and_3d`
checks stills, motion and the identity of surviving wallpaper windows using Qt, Xvfb and software rendering.

## GPU time per pass

`hyprctl mios-pacing status` also reports where the compositor's GPU time goes. For each output, `gpu.render` covers
its own frame and `gpu.export` the capture copies made after it for screen sharing and remote viewers.

| Pass | Work |
|---|---|
| `compose` | the compositor's own elements, without the 3D room |
| `convert` | color conversion, screen shader and the write to the output buffer |
| `mirror_copy` | the extra copy of the output that a mirror or a screen share needs |
| `export` | drawing one capture into a client's buffer |
| `room_capture`, `dome_capture` | the 3D room's window and wallpaper snapshots |
| `room_scene`, `room_resolve`, `room_composite` | the 3D scene, its MSAA resolve, and its reduction onto the output |
| `glass_copy`, `glass_blur`, `glass_refract` | backdrop copies, blur, and drawing the refracting panes |

- Each moment belongs to one pass, so the passes add up without double counting. A pass that was reused reports
  `runs` 0 and no time. `frame` identifies the sampled frame; `cpu_mean_ms` is the time spent submitting the work.
- The cost of a remote viewer is `export` plus the `mirror_copy` of the output it watches. Cursor-only captures
  are not timed.
- Results are read on later frames. When six frames of an output are still waiting, the next one goes untimed.
  GPU resets, clock changes and impossible intervals are discarded and counted in `gpu.timer`.
- Each pass and the whole frame (`total`) report p50, p95 and p99 over the last two seconds, with `age_ms` of the newest
  sample. `gpu.timer` counts the lost samples and the CPU time spent reading them. `poll_over_budget` is true when that
  reading averages more than 0.05 ms per frame.
- `timeline` joins each timed frame to its own presentation by commit ID and counts the last two seconds.
  `gpu_late` is a late frame whose GPU work alone is longer than the refresh interval. `other_late` had GPU time to
  spare. `not_demanded` was started a full interval after the last presentation (idle, or a frame cap), and
  `adaptive_sync`, `no_clock` and `unsampled` frames are not judged. Two commits that cannot be told apart are
  counted in `ambiguous` and not joined.
- A driver without `GL_EXT_disjoint_timer_query` reports `supported` false with the reason. The room's passes need
  both plugins. Nothing steers on these times yet. `gpu_timers = false` in `[desktop.hyprland.mios-pacing.config]`
  writes no queries.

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

<a id="adaptive-rendering"></a>

## MiOS adaptive neural compositor: engineering guide

**31 December 2026 · Review of candidate v14, not a deployment receipt**

Start with the native viewport. Measure which passes miss their budget before reducing visual quality. The goal is smooth interaction on integrated graphics without requiring a neural accelerator, a second daemon or a network round trip.

[Original audit, 24 pages](#adaptive-rendering-evidence-bundle) · [Engineering review and three diagrams](#adaptive-rendering-fabric) · [Task ledger](../../../../TASKS.md) · [Acceptance matrix](#adaptive-rendering-acceptance)

## Evidence and corrections

The audit evaluated v7. Candidate v14 (base 0fa2707a, patch SHA-256 deda0e091ea9cc8ed753dd3234b11452902636206c8e7e507491ba6c2a9fee71) adds presentation-based feedback, independent glass scaling, an optional bilinear scene resolve and a scoped CRT-Geom candidate. It is not a learned renderer. Keep the measured canary, candidate source and accepted release distinct.

| B550 observation | What it establishes | What it does not establish |
|---|---|---|
| 3840×2160 scene, 4× MSAA: 23.3 FPS | Historical supersampled baseline on a 1440p output | A mandated rendering resolution |
| 2560×1440, 4× MSAA: 25.8 FPS | Removing the 1.5× multiplier removes 55.6% of scene pixels | Proportional speedup or bandwidth savings |
| 2560×1440, MSAA off: 25.38 FPS median over 37 steady samples | New room module reported native resolve; roughly 39.4 ms per displayed frame | A controlled MSAA comparison or GPU execution time |
| 3.51 ms median reported render time; 68.14 glass refreshes/s, zero reuse in that sample | Instrumentation needs separate clocks, counts and denominators | Proof glass costs the remaining frame time |
| Hyprland blocked in fanotify, IPC backlog 11/10, then 0/10 with same service PID | Separate reliability gate: task 3875 | Proof of shader failure or a specific daemon defect |

At 90 FPS the budget is 11.11 ms; at 144 Hz the scan period is 6.94 ms. These are different targets. Do not subtract CPU submission timing from the frame period and label the difference GPU cost. Record the freeze separately and keep it visible in whole-session latency statistics. A recovered desktop is not a fix.

<a id="adaptive-rendering-acceptance"></a>

### Acceptance

| View | Window | Full canvas |
|---|---|---|
| Local | Select one surface, overlap another and close the target. No effect may escape. | Toggle off and restore. Verify edges, mixed DPI and an independent output. |
| Localhost | Address the child surface inside its own compositor. Reject parent IDs. | Resize a nested view, then enter PiP. Parent shell and sibling seats stay unchanged. |
| Remote | Stream one authorized surface tree. Revoke access during motion and check the next exported frame. | Attach two receivers with different HDR and refresh limits. Disconnect one without resetting the other. |

For each cell capture revision, loaded hashes, effective policy, scope generation, source and target pixels, format, transfer function, sample count, actual backend, fallback reason and dropped samples. Record p50/p95/p99 frame and input latency, peak resident memory, glass reuse, GPU clock and per-pass cost. Compare three matched 60-second runs after warmup, then a 30-minute soak. Reject disclosure, target leakage, changed hit testing, persistent memory growth or latency regression. Do not retain customer pixels in diagnostics.

## How to use the task map

Each entry links a ledger row at this revision to an audit page and a maintained MiOS reference. The ANR number is a navigation label; the opaque ID in tasks.jsonl controls dependencies. Line links describe this revision only. Proposed gates below are not benchmark results. The original PDF is preserved for attribution and does not override account policy, release rules or user settings.

## Resolve one policy

Start in mios.toml, then use Gen/Sync and the existing resolver. Map one account to independent session, output and view generations. Detect the active viewport rather than selecting by GPU model. Keep MSAA off for the B550 comparison: the audit’s suggested 2× is not a user override.

[Audit p. 14](#adaptive-audit-page-14) · [MiOS reference](#adaptive-rendering)

### ANR-001

**Define a rendering context key** · P0 · [task 3876](../../../../TASKS.md)

Key all decisions by account, session, view, output and generation. Two seats on one GPU cannot overwrite each other.

### ANR-002

**Resolve local, localhost and remote views** · P0 · [task 3877](../../../../TASKS.md)

Route physical, same-host nested and network clients through one resolver. Switching transport preserves the policy identity.

### ANR-003

**Make viewport pixels authoritative** · P0 · [task 3878](../../../../TASKS.md)

Read the destination framebuffer after scale and rotation. A 1440p view allocates 2560×1440, not 4K.

### ANR-004

**Remove implicit hardware supersampling** · P0 · [task 3879](../../../../TASKS.md)

Migrate GPU-tier defaults without erasing explicit user overrides. An unspecified scale resolves to 1× on every tier.

### ANR-005

**Unify multisampling controls** · P0 · [task 3880](../../../../TASKS.md)

Resolve supported sample counts from user policy. Off survives re-entry and restart; unsupported values produce a reason, not 4×.

### ANR-006

**Separate effect scope from session defaults** · P0 · [task 3881](../../../../TASKS.md)

Represent off, selected window and whole canvas explicitly. A deleted target cannot promote itself to canvas.

### ANR-007

**Publish a capability record per view** · P0 · [task 3882](../../../../TASKS.md)

Expose formats, timers, memory limits and shader support. Missing probes admit native output only.

### ANR-008

**Version renderer requests and replies** · P0 · [task 3883](../../../../TASKS.md)

Negotiate supported fields with older clients. An unknown reconstruction mode returns native plus a reason.

### ANR-009

**Apply policy atomically** · P0 · [task 3884](../../../../TASKS.md)

Stage complete changes at a frame boundary. A rejected update preserves the last valid frame and controls.

### ANR-010

**Expose effective settings in MiOS status** · P1 · [task 3885](../../../../TASKS.md)

Report requested and applied scope, scale, backend and downgrade reason independently for two simultaneous views.

## Measure actual work

Use nonblocking GPU queries when supported. Retire only available slots; reject disjoint spans and serialize overlapping passes. Join to presentation by frame ID, not by nearest timestamp alone. Collect DRM and PSI deltas off-thread. Flag polling above the proposed 0.05 ms CPU budget.

[Audit p. 10](#adaptive-audit-page-10) · [MiOS reference](desktop-gpu-routing.md)

### ANR-011

**Probe asynchronous GPU timers** · P0 · [task 3886](../../../../TASKS.md)

Check timer extension, counter width and context validity. Unsupported drivers never call missing functions.

### ANR-012

**Implement a six-slot query ring** · P0 · [task 3887](../../../../TASKS.md)

Poll availability on later frames. A full ring drops telemetry instead of blocking the render thread.

### ANR-013

**Reject invalid timing intervals** · P0 · [task 3888](../../../../TASKS.md)

Invalidate pending samples on disjoint events, context loss or counter reset. No invalid interval enters policy.

### ANR-014

**Measure room render and resolve separately** · P0 · [task 3889](../../../../TASKS.md)

Tag scene draw and reconstruction with frame IDs. Their costs remain distinguishable from CPU submission time.

### ANR-015

**Measure glass and dome work** · P0 · [task 3890](../../../../TASKS.md)

Attribute capture, blur, refraction and dome passes without overlapping elapsed queries. Reused passes report no new work.

### ANR-016

**Instrument final composition and export** · P0 · [task 3891](../../../../TASKS.md)

Split native composition, color conversion and capture copies. A remote attachment exposes its incremental GPU cost.

### ANR-017

**Sample Linux DRM engine counters** · P1 · [task 3892](../../../../TASKS.md)

Poll fdinfo outside rendering at a configurable 2 Hz starting rate. Deduplicate shared clients and reject counter resets.

### ANR-018

**Sample CPU, memory and I/O stalls** · P1 · [task 3893](../../../../TASKS.md)

Read PSI deltas off-thread. An unavailable file is unknown, not zero pressure.

### ANR-019

**Join presentation and GPU timelines** · P0 · [task 3894](../../../../TASKS.md)

Correlate by output and frame serial. Idle, VRR and occluded frames cannot masquerade as GPU overload.

### ANR-020

**Export bounded timing summaries** · P0 · [task 3895](../../../../TASKS.md)

Expose p50/p95/p99, sample age and losses. Compare instrumented versus disabled runs; flag polling over 0.05 ms CPU per frame.

## Control quality without competing writers

Keep miosd framerate authoritative. Require fresh pressure before stepping down and sustained headroom before stepping up. First shadow the current policy, compare decisions, and remove temporary writers only after readback. A five FPS covered wallpaper is never a visible camera or glass budget.

[Audit p. 16](#adaptive-audit-page-16) · [MiOS reference](manual/ch68-living-wallpaper-shaders-and-ssot-theme-engine.md)

### ANR-021

**Calculate a per-view frame budget** · P0 · [task 3896](../../../../TASKS.md)

Use measured refresh and requested pacing. A 90 FPS room gets 11.11 ms without lowering a 144 Hz display.

### ANR-022

**Gate decisions on fresh evidence** · P0 · [task 3897](../../../../TASKS.md)

Expire samples after the configured age. Missing or repeated serials cannot raise quality.

### ANR-023

**Add pressure hysteresis** · P0 · [task 3898](../../../../TASKS.md)

Require consecutive over-budget samples to step down and a longer healthy window to recover. Alternating load does not oscillate.

### ANR-024

**Prefer cheaper effects before scene scaling** · P0 · [task 3899](../../../../TASKS.md)

Reduce background work and glass resolution first. Trace each transition and preserve native UI.

### ANR-025

**Classify motion demand** · P0 · [task 3900](../../../../TASKS.md)

Use camera, drag, scroll and animation events. Active motion exits idle policy by the next scheduled frame.

### ANR-026

**Separate 3D glass from covered wallpaper** · P0 · [task 3901](../../../../TASKS.md)

Keep the room’s motion budget independent of the background cap. Covered wallpaper at 5 FPS never forces visible reflections to 5.

### ANR-027

**Unify manual and automatic GameMode** · P1 · [task 3902](../../../../TASKS.md)

Resolve both through the same service. Exiting manual mode restores the current automatic policy, not a stale preset.

### ANR-028

**Distinguish host stalls from GPU saturation** · P1 · [task 3903](../../../../TASKS.md)

If I/O stalls rise while GPU passes stay cheap, report host contention without reducing scene fidelity.

### ANR-029

**Arbitrate concurrent views on one iGPU** · P1 · [task 3904](../../../../TASKS.md)

Reserve interactive headroom before background exports. A slow second client cannot cap local refresh.

### ANR-030

**Retire competing frame-rate writers** · P0 · [task 3905](../../../../TASKS.md)

Transfer ownership only after native readback matches the saved policy. Login, reload and service restart produce no 60-to-5 reset loop.

## Reduce backdrop cost before cadence

Crop to damage expanded by the sampling radius. Reduce only intermediate backdrop dimensions to 0.75× then 0.5× under pressure. Keep masks, edges and motion at native presentation. Capture window content without baking in glass; purge caches at lock and seat changes.

[Audit p. 13](#adaptive-audit-page-13) · [MiOS reference](hyprglass-render-events.md)

### ANR-031

**Compute cropped backdrop bounds** · P0 · [task 3906](../../../../TASKS.md)

Transform visible corners into physical output coordinates. A partially clipped window never samples beyond its output.

### ANR-032

**Expand damage by filter support** · P0 · [task 3907](../../../../TASKS.md)

Include blur and refraction radius before clipping. Moving boundaries leave no stale halo.

### ANR-033

**Allocate tiered glass intermediates** · P0 · [task 3908](../../../../TASKS.md)

Support 1×, 0.75× and 0.5× backdrop targets. Downshift without resizing the window or cursor.

### ANR-034

**Keep masks and rims at native resolution** · P0 · [task 3909](../../../../TASKS.md)

Composite reduced backdrops through full-resolution coverage. Edge coordinates match native reference at fractional scale.

### ANR-035

**Refresh moving glass at presentation cadence** · P0 · [task 3910](../../../../TASKS.md)

Lower intermediate detail first. A continuous drag never inherits the covered wallpaper rate.

### ANR-036

**Cache stationary glass by damage generation** · P1 · [task 3911](../../../../TASKS.md)

Reuse an unchanged backdrop. Invalidate on intersecting damage below it, not unrelated activity above it.

### ANR-037

**Pool glass buffers within a memory ceiling** · P1 · [task 3912](../../../../TASKS.md)

Bound allocation by the shared GPU budget. Repeated window resizing stabilizes memory and recycles only completed buffers.

### ANR-038

**Carry snapshot scope into Hypr3D** · P0 · [task 3913](../../../../TASKS.md)

Exclude the glass layer from window-content snapshots. A translucent surface shows one backdrop in both 2D and 3D.

### ANR-039

**Order child and popup surfaces correctly** · P1 · [task 3914](../../../../TASKS.md)

Draw menus after parent effects. Tooltips stay sharp and a closed child leaves no orphaned effect.

### ANR-040

**Attribute glass refresh versus reuse** · P0 · [task 3915](../../../../TASKS.md)

Count per-view redraws, cache hits and invalidation causes. Explain apparent refresh rates above room FPS without double counting.

## Protect geometry and text

Render eligible scenes into bounded offscreen buffers. Resolve once before adding native windows, text and cursor. For a 1440p viewport a 0.75× scene is 1920×1080, not a monitor mode change. Keep the previous valid target until the replacement is complete.

[Audit p. 3](#adaptive-audit-page-3) · [MiOS reference](manual/ch89-glass-desktop-and-session-resilience.md)

### ANR-041

**Classify scalable render targets** · P0 · [task 3916](../../../../TASKS.md)

Allow only eligible 3D or workspace scene buffers. Exclude glyphs, credentials, cursor and shell surfaces by construction.

### ANR-042

**Split the native UI pass from scene resolve** · P0 · [task 3917](../../../../TASKS.md)

Composite dock, HUD, title bars and accessibility overlays after upscaling. Their pixel positions match the native baseline.

### ANR-043

**Implement discrete scene tiers** · P0 · [task 3918](../../../../TASKS.md)

Support 1, 0.75, 0.67 and 0.5 when enabled. Changing tiers never changes display mode or hit testing.

### ANR-044

**Implement transactional framebuffer replacement** · P0 · [task 3919](../../../../TASKS.md)

Allocate and validate before swapping. Simulated allocation failure retains a valid native frame.

### ANR-045

**Map scene damage through reconstruction** · P1 · [task 3920](../../../../TASKS.md)

Expand dirty tiles by kernel footprint and round outward. Partial updates match full redraws at tile edges.

### ANR-046

**Decouple dome capture from room motion** · P1 · [task 3921](../../../../TASKS.md)

Refresh when source content or projection changes. A static dome can reuse texture data while the camera moves.

### ANR-047

**Preserve live window textures in the room** · P1 · [task 3922](../../../../TASKS.md)

Keep application text independently sampled at native detail. Zooming a window does not upscale a cached low-resolution UI.

### ANR-048

**Preserve input geometry through transitions** · P0 · [task 3923](../../../../TASKS.md)

Use one logical-to-physical transform for pointer, touch and controller targeting. Nine reference points remain within one output pixel.

### ANR-049

**Expose scene timing and resolve mode** · P1 · [task 3924](../../../../TASKS.md)

Report actual scene dimensions, sample count, frame serial and backend. Native output cannot be labelled neural.

### ANR-050

**Add a repeatable 5700G comparison mode** · P0 · [task 3925](../../../../TASKS.md)

Record three matched 60-second runs per configuration after warmup. Hold viewport, motion, windows and clocks comparable; flag stalls separately.

## Admit learned reconstruction on evidence

LeRF-LUT and MuLUT are candidates, not shipped models. The audit models 1.50–2.02 ms at 1440p, versus 1.02–1.17 ms for spatial MWSR. Validate licenses, training rights, digests and weight signatures separately. Compare reduced render plus resolve, transfer and synchronization against matched native cost. Reject slower or visually unsafe paths. Report learned, spatial, bilinear and native distinctly.

[Audit p. 18](#adaptive-audit-page-18) · [MiOS reference](desktop-gpu-routing.md)

### ANR-051

**Define MiosReconstructionContract** · P0 · [task 3926](../../../../TASKS.md)

Describe input, destination, transfer function, alpha, damage, memory and completion fence. Reject incompatible frame formats before dispatch.

### ANR-052

**Register open backend capabilities** · P0 · [task 3927](../../../../TASKS.md)

Select by actual features rather than GPU brand. Unsupported machines keep native rendering without another daemon.

### ANR-053

**Record model and shader provenance** · P0 · [task 3928](../../../../TASKS.md)

Pin upstream revision, training and weight rights, redistribution terms and notices independently. Block unresolved artifacts from release.

### ANR-054

**Verify local weight manifests** · P0 · [task 3929](../../../../TASKS.md)

Check approved signature, digest, schema, dimensions and size before mapping. Tampered or oversized tables never reach GPU upload.

### ANR-055

**Build a reproducible learned-table exporter** · P1 · [task 3930](../../../../TASKS.md)

Evaluate LeRF-LUT and MuLUT candidates using authorized inputs. Record training lineage and deterministic export hashes; ship no unverified weights.

### ANR-056

**Implement a learned lookup shader** · P1 · [task 3931](../../../../TASKS.md)

Use bounded texture sampling and the verified quantization layout. Compare output against the exporter reference on edges and flat areas.

### ANR-057

**Implement the spatial fallback adapter** · P1 · [task 3932](../../../../TASKS.md)

Evaluate MWSR only after license review. Report spatial mode explicitly and retain native rendering when unsupported.

### ANR-058

**Gate backend selection on measured savings** · P0 · [task 3933](../../../../TASKS.md)

Include upload, resolve and synchronization cost. A slower candidate loses to native even when its shader alone is faster.

### ANR-059

**Enforce color-domain eligibility** · P0 · [task 3934](../../../../TASKS.md)

Reject incompatible HDR or premultiplied input before inference. Transparent edges remain free of color bleed and highlights are not clipped.

### ANR-060

**Connect backend selection to the governor** · P0 · [task 3935](../../../../TASKS.md)

Promote learned mode only with valid weights and repeatable net savings. Loss of eligibility returns to verified spatial or native without a blank frame.

## Separate user effects from reconstruction

The existing overlay guide describes the legacy path. The target is a native surface hook or explicit final canvas hook selected through the dock and InputD. Validate address, owner and lifetime on each action. CRT-Geom with mask 22 was demonstrated on canvas and then disabled; this does not validate the entire catalog or per-window HDR.

[Audit p. 9](#adaptive-audit-page-9) · [MiOS reference](shaderglass.md)

### ANR-061

**Expose independent dock targets** · P0 · [task 3936](../../../../TASKS.md)

Offer selected window, full session and off through the existing selector. Opening it changes no effect.

### ANR-062

**Bind window selection to a live surface** · P0 · [task 3937](../../../../TASKS.md)

Verify session generation, compositor identity and owner at apply time. Address reuse and window closure clear the target.

### ANR-063

**Bind canvas selection to the current session** · P0 · [task 3938](../../../../TASKS.md)

Apply only to the selected canvas and its intended outputs. A second user or nested desktop stays unchanged.

### ANR-064

**Index verified ShaderGlass presets** · P1 · [task 3939](../../../../TASKS.md)

Read compatible preset metadata from one catalog. Unsupported multipass assets report why rather than substituting CRT-Geom.

### ANR-065

**Generate parameter controls from preset metadata** · P1 · [task 3940](../../../../TASKS.md)

Apply values to the selected scope and preserve supported legacy settings including mask 22. Reject invalid types without partial changes.

### ANR-066

**Unify InputD and dock selection** · P0 · [task 3941](../../../../TASKS.md)

Route configured controls to the same scoped action in 2D and Hypr3D. Captured games retain their controls; a stale window never triggers canvas mode.

### ANR-067

**Apply window shaders in the surface pass** · P0 · [task 3942](../../../../TASKS.md)

Use the selected application texture only. Overlapping windows and shell elements remain unfiltered.

### ANR-068

**Apply canvas shaders at the final hook** · P0 · [task 3943](../../../../TASKS.md)

Respect existing shader ownership and restore previous state on failure. Off persists across reload without an unsolicited demonstration.

### ANR-069

**Align warped imagery and interaction** · P1 · [task 3944](../../../../TASKS.md)

Provide explicit mapping or disallow unsupported geometry for interactive views. Verify corner clicks and cursor visibility in both scopes.

### ANR-070

**Validate native SDR and HDR shader paths** · P0 · [task 3945](../../../../TASKS.md)

Process content in the declared domain exactly once. Reject unsupported conversions and verify bypass on lock and protected capture.

## Isolate nested desktops

Negotiate the child buffer size and synchronization fences independently. Never apply a parent scale twice. Map pointer coordinates through the displayed child generation. Retire textures only after consumers finish and discard all receipts at teardown.

[Audit p. 7](#adaptive-audit-page-7) · [MiOS reference](manual/ch89-glass-desktop-and-session-resilience.md)

### ANR-071

**Bind each localhost view to its actual backing buffer** · P0 · [task 3946](../../../../TASKS.md)

A 1280×720 nested canvas on a 4K host resolves to 1280×720, with no parent-scale multiplier.

### ANR-072

**Handle nested resize and orientation atomically** · P0 · [task 3947](../../../../TASKS.md)

Associate configure serials with frame resources. Late buffers cannot overwrite newer geometry.

### ANR-073

**Route localhost window effects by child identity** · P0 · [task 3948](../../../../TASKS.md)

A nested window selector cannot resolve a parent address even if the numeric IDs match.

### ANR-074

**Isolate nested full-session effects** · P0 · [task 3949](../../../../TASKS.md)

Apply the effect before inserting the child canvas into the parent. Parent dock and adjacent seats are unaffected.

### ANR-075

**Add a same-host texture-sharing path** · P1 · [task 3950](../../../../TASKS.md)

Negotiate compatible format, modifier and fence support. Unsupported pairs use a bounded copy rather than blocking the compositor.

### ANR-076

**Bound localhost frame queues** · P1 · [task 3951](../../../../TASKS.md)

Drop superseded frames safely and retain the newest completed frame. A paused consumer cannot block its host.

### ANR-077

**Transform local PiP and side-by-side input** · P0 · [task 3952](../../../../TASKS.md)

Map touch and pointer through letterboxing, scale and rotation. Ignore clicks outside content and verify corners after resize.

### ANR-078

**Throttle invisible child canvases** · P1 · [task 3953](../../../../TASKS.md)

Reduce work for truly hidden children. An attached remote viewer keeps the child active even if the local preview is minimized.

### ANR-079

**Clean up on nested session teardown** · P0 · [task 3954](../../../../TASKS.md)

Release textures, queries and target receipts on disconnect. Reusing a seat name never restores another account’s window.

### ANR-080

**Render a nested canvas inside Hypr3D** · P1 · [task 3955](../../../../TASKS.md)

Share the same child session between a room surface and a flat preview. Switching views neither clones the app nor applies reconstruction twice.

## Separate transport from scene pressure

Treat network jitter, decode backlog and host rendering as separate clocks. Export only authorized surfaces. Negotiate exactly one reconstruction owner; when capability data expires, retain native output or an approved stream fallback. Confirm SDR and HDR separately at the sink.

[Audit p. 8](#adaptive-audit-page-8) · [MiOS reference](remote-desktop.md)

### ANR-081

**Negotiate remote view capabilities** · P0 · [task 3956](../../../../TASKS.md)

Exchange viewport, orientation, refresh, HDR and decode limits per connection. Legacy clients get a working SDR path.

### ANR-082

**Bind remote rendering to authorized session views** · P0 · [task 3957](../../../../TASKS.md)

Validate account, attachment and target scope on every change. Revoke controls and textures when authorization ends.

### ANR-083

**Export an individual remote window** · P0 · [task 3958](../../../../TASKS.md)

Capture only the authorized surface tree. Overlapping private windows and unrelated desktop pixels never appear.

### ANR-084

**Export the selected session canvas** · P0 · [task 3959](../../../../TASKS.md)

Bind capture to the selected session, not the host’s current monitor. Lock or revocation replaces stale content immediately.

### ANR-085

**Negotiate a single reconstruction owner** · P1 · [task 3960](../../../../TASKS.md)

Choose host or client per view. Metadata prevents double upscaling and reports the effective backend.

### ANR-086

**Separate network delay from GPU cost** · P1 · [task 3961](../../../../TASKS.md)

Correlate encode, queue, transit, decode and display timestamps with clock uncertainty. Packet loss alone cannot downgrade local glass.

### ANR-087

**Adapt remote pacing independently** · P1 · [task 3962](../../../../TASKS.md)

Bound encoder queues and tune delivery to receiver capacity. A 30 Hz remote viewer does not reduce a 144 Hz local display.

### ANR-088

**Route remote input by displayed geometry** · P0 · [task 3963](../../../../TASKS.md)

Stamp transforms with frame generation. Reject stale input after rotation and preserve accurate edge clicks.

### ANR-089

**Restore policy on authenticated reconnect** · P0 · [task 3964](../../../../TASKS.md)

Revalidate the view, discard old GPU handles and renegotiate targets. Reconnection retains the app process without exposing stale pixels.

### ANR-090

**Map remote HDR and SDR independently** · P1 · [task 3965](../../../../TASKS.md)

Negotiate transfer metadata per receiver. An SDR phone and HDR monitor display the same scene with one conversion per path.

## Promote compatible units only

Record each component’s source, signer, digest, active process and rollback. Validate module-only changes in isolation; compositor ABI changes require a matched stack. Stop promotion on the file-policy stall, input regression or a failed scope. Require B550 acceptance before expansion. A compile, a queued request and a running service are different evidence.

[Audit p. 21](#adaptive-audit-page-21) · [MiOS reference](concepts/deploy-model.md)

### ANR-091

**Implement Linux iGPU backend selection** · P1 · [task 3966](../../../../TASKS.md)

Prefer the compositor’s existing device and measured eligible path. B550 must not require a discrete GPU or an inference daemon.

### ANR-092

**Map MiOS-Xbox rendering capabilities** · P1 · [task 3967](../../../../TASKS.md)

Report Windows device, surface format and timing support through the shared contract. Unsupported paths keep native windows and readable text.

### ANR-093

**Map Android client capabilities** · P1 · [task 3968](../../../../TASKS.md)

Handle rotation, thermal limits and memory pressure. A low-memory signal releases learned tables while controls remain native.

### ANR-094

**Implement Portal browser fallback** · P1 · [task 3969](../../../../TASKS.md)

Feature-detect accelerated rendering and context loss. A browser without GPU APIs remains usable through the ordinary stream.

### ANR-095

**Package reproducible reconstruction assets** · P0 · [task 3970](../../../../TASKS.md)

Bind source, licenses, tables and shader hashes to the signed build manifest. Missing or mismatched assets leave native output intact.

### ANR-096

**Record compositor stalls independently of GPU pressure** · P0 · [task 3971](../../../../TASKS.md)

Link task 3875 and distinguish blocked file decisions from slow frames. A blocked compositor pauses rollout and produces no quality promotion.

### ANR-097

**Implement modular activation receipts** · P0 · [task 3972](../../../../TASKS.md)

Record each independent module’s digest, loaded process and rollback path. Reject incompatible plugin and compositor pairs before live load.

### ANR-098

**Gate the matched B550 stack** · P0 · [task 3973](../../../../TASKS.md)

Verify signer, exact main revision, compositor exports, plugin compatibility and isolated startup. After activation verify loaded digests, controls and recovery; stop on a freeze.

### ANR-099

**Add the six-scope acceptance matrix** · P0 · [task 3974](../../../../TASKS.md)

Exercise canvas and window across local, localhost and remote views. Record p95/p99, input alignment, privacy, fallback and reconnect evidence for each cell.

### ANR-100

**Roll out by compatible device cohort** · P0 · [task 3975](../../../../TASKS.md)

Promote one verified cohort at a time with signed provenance and rollback. Report installed versus live per host; failed acceptance blocks expansion.


<a id="adaptive-rendering-fabric"></a>

> Historical design and v7 review. See the [v14 engineering guide](#adaptive-rendering) for current gaps and acceptance criteria.

## MiOS Adaptive Rendering Fabric
### Engineering dossier • 31 December 2026 • Revision 7 source review
**Native iGPU compositor • neural-first reconstruction • one portable policy**

Read this section first. It supersedes conflicting defaults in the complete 28 December research proposal reproduced below. This is an implementation specification and evidence record, not a statement of fleet deployment.

## Primary hardware requirement: native integrated graphics

Design the glass and desktop compositor for **native iGPU execution first**. A dedicated GPU, discrete VRAM, NPU, vendor-only model, cloud service or high-end accelerator is not required for the complete desktop experience. The Ryzen 7 5700G is the first reference machine, not a product-specific branch. Verify AMD, Intel and integrated mobile/SoC graphics separately. For hybrid systems, avoid automatic dGPU wakeups and cross-adapter copies; select the compositor's actual device and justify any transfers. For virtual and remote sessions identify where the work executes, which GPU owns the buffer, and which device displays it.

Budget shared DRAM bandwidth, cache reuse, texture format, resident and transient allocations, multisampling, alpha, GPU occupancy, power and thermals alongside present latency. Require full glass at interactive quality using bounded intermediate textures, cropped damage and valid cache reuse; reduce optional detail before input or motion. Measure neural inference on that same iGPU including the cost of moving textures, alongside a foreground client under contention. Native-quality glass may not depend on a neural model being available. Reject any mandatory discrete-GPU path disguised as a generic fallback.

## Governing decision • neural-first across MiOS

The product target is **open-source neural rendering and reconstruction**, not a bilinear desktop or a wallpaper throttle. Research and implement one shared rendering contract, with independent adapters for Linux Wayland/Hyprland, MiOS-Xbox Windows, Android, browser/Portal and remote or nested canvases. Include ARM64 and x86-64, discrete and integrated GPUs, limited or missing GPU acceleration, low-memory and offline installations. No device name, vendor extension, cloud connection, proprietary runtime, account or specific model may be a universal prerequisite. A platform that cannot run neural inference must still render correctly and report its fallback. Global functionality means a common outcome and policy, not identical hardware performance.

**Neural path is the first research and engineering requirement.** Compare upstream open implementations for single-frame spatial super-resolution and anti-aliasing, then temporal reconstruction on surfaces with trustworthy history, motion and disocclusion information. Evaluate compact learned filters, tiny residual CNNs and quantized models, using desktop-specific evidence. Separate inference, image reconstruction, supersampling/anti-aliasing and frame synthesis. Never invent intermediate interaction frames or synthesize text, UI state or private pixels. A still-image benchmark is not evidence of real-time desktop suitability.

**Backend contract.** Discover capabilities at session creation and on output, driver, power and topology changes. An adapter must report texture formats, import/export and fence support, supported precision, maximum dimensions, working-set limit, model identity, local availability, color domain, measured pass time and validity. Compare upstream Vulkan compute, native GL/GLES compute, WebGPU, DirectML through a portable execution provider, ONNX Runtime, ncnn and platform inference APIs as candidates, not assumed dependencies. Prefer upstream extensions over private forks. Identify which are actually open, supported and redistributable on each platform. Compare neural algorithms to native and classical FSR1/CAS baselines at matched quality and timing. Do not classify all FSR generations as neural or claim support from an algorithm name.

**Admission and failure.** Verify runtime, operator implementations, model weights, training-data provenance where known, patents, notices and redistribution rights separately. Require signed, versioned local artifacts and independent revocation. Unclear rights, untrusted assets, unsupported precision, excessive latency, driver failure or stale measurements prevent promotion. Default to a known-good native frame; use a validated open spatial fallback only for eligible reduced-resolution layers. Never send screen pixels to a remote inference provider. Prefer zero-copy, bounded asynchronous work; no inference, compilation, model loading, network or synchronous readback on the compositor's critical path. Reuse the native output when the optional result is late. Discard late results, reset history on resize, identity/visibility changes or discontinuities, and preserve protected content rules.

**Acceptance.** For every backend record measured end-to-end cost including conversion, copies, synchronization, inference, reconstruction and final composition. Compare against native rendering at the same physical viewport. Require stable glyphs, fine edges, no cursor lag, no ghost trails, accurate HDR luminance, preserved alpha, correct pointer mapping, and safe direct scanout. Demand net savings or a separately opted-in visual-quality gain. If inference costs more than it saves on a 5700G, keep the desktop usable without it and identify the smallest viable upstream model or kernel; do not label that fallback neural.

## Architecture and authority

The account defines intent in the layered MiOS configuration. The existing resolver validates that intent. The native frame-rate service owns the current transient decision. Compositor plugins consume the versioned decision and publish what actually happened. No independent policy daemon, per-frame process launches or repeated display reconfiguration. Do not confuse a timing setting with a measured presentation.

1. **Viewport:** Obtain physical dimensions from the current target framebuffer, with transform, crop and output identity. Use 1× as the global default, including integrated, discrete, virtual, local, remote and localhost paths. Re-evaluate on resize and output changes. Neither the physical host panel nor the largest attached monitor defines a different session's size. For mirrored clients distinguish the shared source buffer from a negotiated stream size. Do not rescale the source merely because a viewer connects.
2. **Input and client buffers:** Preserve logical geometry, focus, hit testing, native client sampling and pointer paths. Keep a reversible transform chain from client coordinates through the viewport to the remote client. Do not use UI zoom as a render-resolution control.
3. **Composition:** Partition eligible scene, glass and backdrop work. Skip redundant offscreen work. Invalidate cached pixels when transforms, damage, privacy, theme, camera or output identity change. Reconstruct at the native grid, then apply masks and composite protected and sharp surfaces in their proper stacking order.
4. **Output:** Preserve current HDR/SDR metadata and output depth. No neural enhancement of protected content. A capture must never sample an excluded surface, another user's texture or stale pixels. Keep direct scanout where feasible. A fallback must not change the kernel display mode.
5. **Control:** Observe asynchronously. Downshift expensive decoration before the eligible scene. Hold recovery until repeated valid, healthy observations. Unknown is neither zero cost nor permission to promote. Track requested, accepted, applied and measured quality separately. Firmware, credentials, private buffers and frame contents are not telemetry.

## Implementation snapshot and gaps

Reference main: `0fa2707a6236d3f8aafa40c1b7753c4c43c57aee`. Staged review patch v7 SHA-256: `ffca2c2a6259385e2dec1f83109b78805ee10223e9087c0298531e0f24b59c31`. Identical patch hashes verified on B550 and X570. Not merged; not a signed release. Build evidence below covers individual revisions, not one end-to-end installation of v7.

| Component | Evidence | Remaining requirement |
|---|---|---|
| Resolver / miosd | Native coverage and gaming caps, rate ceilings, stale-sample and recovery logic. Corrected frame-rate suite passed 25 checks. | Latest generator tests blocked by missing build inputs. Regenerate and verify the exact full revision. |
| mios-pacing | Built; existing pacing and capture checks passed. Aquamarine presentation timestamps, interval percentiles, freshness and serial in source. | Validate real presentation samples against the exact installed compositor. Add correlated GPU pass timings, real deadline and submission data. |
| HyprGlass | Built including 23 translation units. Independent intermediate scale, bounded redraw and native masks. | Verify visual quality, alpha, transformed outputs and cache freshness under motion. |
| Hypr3D | Linked; pinned upstream accepted 17 patches. Paired snapshot interface present in new binaries, absent from inspected live pair. | Confirm visibility in actual 3D windows. Opt-in subnative scene uses bilinear, not learned reconstruction. No FSR inference or neural model shipped. |
| Viewport | Native 1× accepted by running B550 plugin. Global and both local GPU keys resolve to 1×; candidate removes vendor GPU multipliers. | Measure a fresh session, resize, rotation, remote/nested target and independent outputs. Do not infer global deployment. |
| Platforms | Linux patches only. | Windows, Android, Web/Portal and alternate compositor adapters need independent implementation and acceptance. |

### Source map

- `usr/share/mios/mios.toml`: layered desktop, framerate, hardware, theme and plugin definitions. Explicit user overrides win.
- `tools/native/mios-resolver/src/framerate.rs`: candidate policy validation and tier ceilings.
- `src/mios-rs/miosd/src/framerate.rs` and `framerate/plan.rs`: timed observations, pressure transitions, state, rendering controls. `tools/native/mios-gen/src/render.rs`: startup and toggle parity.
- `usr/share/mios/hyprland/plugins/mios-pacing/`: frame statistics and wallpaper callbacks. `usr/share/mios/hyprland/patches/`: native glass, snapshot scope, 3D scene and reconstruction changes.
- `tools/native/mios-wallpaperd/src/main.rs`, `usr/share/mios/wallpaper/Host.qml`: wallpaper demand and per-output surface lifecycle.
- Existing checks: `src/mios-rs/mios-tests/src/hyprland_and_3d/framerate.rs`, `src/mios-rs/mios-tests/src/hyprland_and_3d/live/framerate.rs`, `src/mios-rs/mios-tests/src/hyprland_and_3d/room_effects.rs`, `src/mios-rs/mios-tests/src/hyprland_and_3d/wallpaper.rs`. Extend these; no parallel test product.

### Candidate behavior, not universal tuned constants

The first governor uses a conservative single-output fixed-refresh estimate from recent hardware presentation gaps. Reject stale, repeated, invalid, VRR, ambiguous multi-output, deliberately capped or mostly idle samples. The proposed canary samples every 500 ms; three pressure windows lower one band; recovery requires eight seconds and an allocation hold of at least two seconds. These windows can overlap. Excess refresh intervals are **not** proven missed submitted deadlines. Thresholds are experimental. The automatic mode and optional scene path must pass local qualification before activation. A future per-output governor needs independent histories, reset on topology changes, GPU-query validity and explicit acknowledgement.

The live temporary helper on B550 controls 2D background rates, not 3D reflections. Retire it only after proving the native service applies and retains the same user intent across reloads. The 5 Hz preference must not become a global motion or camera cap.

## Measurements and experimental design

B550: Ryzen 7 5700G integrated graphics, 2560×1440 at 143.991 Hz, compositor format XRGB2101010. Prior scene was 3840×2160 at 1.5× per dimension with 4× MSAA. Native resolution changes 8,294,400 scene pixels to 3,686,400, a 55.6% reduction before multisample, resolve, texture and fixed costs. This is not an FPS prediction.

| Observation | Earlier | Later | Interpretation |
|---|---:|---:|---|
| Overall GPU busy | 84% | 45.4% | Two approximately ten-second desktop windows; foreground changed. |
| Hyprland graphics engine | 70.94% | 43.49% | Per-client DRM time, not isolated glass cost. |
| Wallpaper graphics engine | 13.34% | 1.34% | Direct wallpaper renderer accounting. |
| Wallpaper CPU, one core | 9.86% | 1.39% | Desktop only; not a gaming benchmark. |

The prior 3D steady sample (51 status observations) had median 23.28 fps, update 0.318 ms, physics 0.086 ms, reported render 4.40 ms and about 23.33 glass refreshes/s with median zero reuse. CPU submission time is not GPU completion time. No reliable post-change 3D measurement yet. Keep glass quality visible in comparisons; do not claim gains by hiding the material.

**Next controlled run:** same camera, windows, lighting, HDR, clocks, input, display mode and workload; warm up, interleave A/B/A trials, retain raw timings and run at least three matched repetitions. First compare 1.5× and 1× with MSAA fixed. Then vary MSAA at 1×. Separately isolate damage, glass scale/cadence, wallpaper, mipmaps, readback and resolve. Repeat with motion, pause, video, 3D, local/remote resize and hybrid GPU. Record p50/p95/p99, late frames, sample validity, glass age, actual render dimensions, memory bandwidth, CPU, total GPU, power, latency, text legibility and artifacts. Report missing counters as unknown. Gate accelerated paths on net benefit and no functional or privacy regression.

## Release gates

1. Resolve ownership and integrate the exact reviewed source through MiOS's designated publisher. Validate generated files, operator overrides and rollback. Do not replace trusted files with unsigned scratch outputs.
2. Build matched compositor/plugins and native services. Verify signatures and binary compatibility, including the paired snapshot symbols. Check a disposable nested session before B550. Verify the actual shader and dimensions, not merely a settings file.
3. On B550, verify input, frame pacing, 3D transparency, HDR, lock/capture behavior and stable recovery. Preserve the prior matched set. Revert as a set on failure, never weaken enforcement. Only then roll out to other compatible targets one at a time.
4. Prove the same interface and behavior on non-Linux adapters before calling the Fabric global. Never present a bilinear sample as neural output. The diagrams below describe intent, not a deployment receipt.

---

## Historical design appendix • 28 December 2026
The following is the original proposal. The neural-first iGPU target, viewport rule and independent 3D motion policy above take precedence. The three original diagrams are supplied separately.

# MiOS Adaptive Rendering Fabric
## User-definable high-resolution desktops, adaptive glass and compositor-scale reconstruction

**Engineering proposal & research roadmap · 28 December 2026 · Review draft, not implemented or installed**

**Objective:** Maintain a sharp, responsive high-resolution MiOS canvas, regardless of GPU class. Use independently budgeted spatial reconstruction, supersampling, damage-driven glass resampling and display pacing. Optimize iGPU-bound sessions first; offer above-native supersampling when hardware genuinely has room. Do not make low-power desktops lose their defining glass appearance or make input wait for glass simulation.

### 1. Current baseline — what exists, and what remains proposed

Source anchors inspected read-only on B550 at local checkout **3b74cbc337**. This is an older local snapshot, not proof of current remote main, installed package hashes or runtime readiness. Reconcile exact main and deployed Hyprland/plugin ABIs before coding.

| Existing MiOS evidence | Proposed extension / gap |
|---|---|
| [desktop.framerate] in usr/share/mios/mios.toml; miosd framerate serve and mios-framerate.service choose unlocked/gaming/battery/performance/balanced/power-saver. D/G/W rates already differ. | Preserve tier semantics; measured, per-output render scale and effect cadence beneath tier ceiling. No second competing policy daemon. |
| usr/share/doc/mios/framerate.md: desktop/Hypr3D D; Hyprglass and Hypr3D reflection/refraction G; wallpaper/live dome W. Gaming D=120/G=60/W=60; balanced D=60/G=20/W=30; performance D=90/G=30/W=45. | Pressure-sensitive G, glass resolution and scene resolution; idle/damage suppression. Existing G/W are process-wide; migrate only after per-output capabilities proven. |
| usr/share/mios/hyprland/plugins/mios-pacing caps VRR commits; guarded mode selection/revert path; HEADLESS-* preserve remote pacing. | Never confuse effect cadence with monitor mode. Maintain VRR, pinned modes, remote outputs, confirm/revert. Do not use modesets to regulate effects. |
| [desktop.hyprland.hyprglass] ABI pairing documented (local Hyprland 0.57.2, Hyprglass 0.9.0); hyprglass-mios-glass.patch, hyprglass-fade-gamma.patch, layer/popup/subsurface live sampling and native edge pass. | Reuse glass assets and SSOT optical tokens. Budget backdrop/refraction intermediates, not native silhouette/edges, controls or text. |
| Hypr3D [desktop.hyprland.hypr3d.config.render]: MSAA 4, existing scale=2.0 (1–4, box-filtered resolve), mip chains, anisotropy, texel-sharp; iGPU profile override hypr3d_render_scale=1.5, dGPU 2.0. | Extend existing renderer for sub-native and adaptive scale, reuse above-native resolve rather than invent another engine. Existing performance anecdotes are not new measurements. |
| tools/native/mios-gen/src/hypr3d_spawn.rs and Retina criterion, output transform/scale/legibility floor. | Keep logical geometry, pixel snap, hit-test, reserved bars and text size constant when internal render resolution changes. |
| [desktop.hyprland.hardware_profiles]: iGPU and dGPU login sessions share desktop/Quickshell and require native DRM ownership. | Detect actual rendering device, capabilities, format/texture budgets and shared-memory pressure; not assume requested GPU is renderer, or that VFIO-owned dGPU is available. |
| usr/share/doc/mios/manual/ch89-glass-desktop-and-session-resilience.md: native windowshade, theme palette substitution, Hyprglass gamma, hyprbars pill and Quickshell. | Preserve one glass appearance across native desktop, greeter, dock and overlays; no change to theme identity or input routing. |

### 2. Render architecture

**Diagram: MiOS render pipeline** ([retained evidence bundle](#adaptive-rendering-evidence-bundle), `01-render-pipeline.png`).

**Companion figure: 01-render-pipeline.png** — Rendering fabric: logical canvas, client buffers, adaptive scene and glass, native shell/cursor, output

Maintain **five distinct coordinate/quality domains per output**:

- **L — logical desktop canvas:** layout, input, spatial relationships and stable window geometry. A 3840×2160 output at UI scale 2 has 1920×1080 logical units, not a 1920×1080 hardware display.
- **B — client buffers:** app-owned texture dimensions and scale. A Wayland client may render native, oversampled or cooperative reduced-size buffers. Existing clients may ignore preferred scaling; compositor processing alone cannot reduce their internal draw cost.
- **R — scene render target:** native, sub-native or above-native output dimensions, aligned to GPU constraints. Scene scale S is per dimension, not UI scale. For O=3840×2160 and S=0.5, R=1920×1080. At S=1.5, R=5760×3240, then downsample. A display cannot show more physical pixels than O.
- **G — glass/reflection/refraction intermediate:** independent scale and cadence; sample backdrop expanded region, downsample, blur/refract, reconstruct, apply native-resolution alpha mask, fillet, specular/rim, and composite. Maintain equivalent optical radius as target size changes.
- **O — physical output:** EDID mode, transform, color, refresh from existing display policy; final KMS scanout remains native unless user intentionally selects another display mode. Remote/headless O belongs to its session.

Pipeline as a starting hypothesis: acquire/crop client textures → damage/occlusion and scene render → glass backdrop ROI + independent lower-cost effect pass → resolve scene and effects → native overlay/text/cursor → color-managed present. Audit z-order: glass must sample correct backdrop, not itself or UI above it. HDR requires correct working/output domain conversion and metadata, potentially distinct shader variants. No global fullscreen sharpen shader masquerading as adaptive resolution. Preserve direct scanout for eligible fullscreen surfaces without effects.

| Layer | Policy |
|---|---|
| Wallpaper / background video | Separate damage/cadence and spatial scale; preserve aspect and color. |
| 2D app surfaces | Default native; selected graphical surfaces can opt in to low-res render or viewport scaling; arbitrary app text baked in cannot be split out. Never promise app-compute reduction without measurement. |
| Hypr3D scene | Existing supersample/mipmap resolve retained; below-native spatial reconstruction optional. Preserve Retina/window and depth/occlusion semantics. |
| Glass | Cheap cached low-pass backdrop, scaled blur/refraction and dynamic frequency, native edge masks and tint; avoid inventing high-frequency detail in low-pass effect. |
| Dock / HUD / OSK / greeter / controls | Native or bounded above-native antialiased rasterization where supported; native layout/hit-test, independent of effect cadence. |
| Pointer | Native hardware cursor plane where supported. Rasterize vector/HiDPI asset then resample to permissible plane size; software cursor stays at native-output cadence. Avoid forcing software cursor/full composition only to upscale it. |

A larger virtual canvas for remote capture or intentionally larger workspace is separate from internal render scale. Render-scale changes must not resize/reflow a user's desktop.

### 3. Candidate technologies & license policy

Prefer **permissive, source-buildable, vendor-independent shaders**. Pin exact research/benchmark revisions; production vendoring/packaging must follow approved MiOS build policy, record resolved commit, checksums, exact-file license, notice obligations and SBOM. A repository-level license is not proof for each generated shader, binary or model. No direct GPL code imports into permissive compositor modules without compatible review. LGPL tooling may be useful standalone comparisons, not automatically permissive vendoring.

| Candidate | Upstream license / input | Role |
|---|---|---|
| [MWSR / MoonlightWeb Super Resolution](https://github.com/linckosz/moonlight-web/tree/main/mwsr) | [MIT for MWSR subdirectory](https://github.com/linckosz/moonlight-web/blob/main/mwsr/LICENSE); [GLSL ES 3.00 up/downscale, WGSL/HLSL, optional quality sharpen](https://github.com/linckosz/moonlight-web/blob/main/mwsr/README.md) | **Recent 2026 benchmark candidate** for iGPU scene resolve, downsampling and remote video. Upstream Linux Vulkan notes limited; independently test Mesa GLES AMD/Intel, frame time, alpha and SDR/HDR. Do not take GPL parent application. |
| [Snapdragon GSR1](https://github.com/SnapdragonGameStudios/snapdragon-gsr/tree/main/sgsr/v1) | [BSD-3-Clause](https://github.com/SnapdragonGameStudios/snapdragon-gsr/blob/main/LICENSE); one current input texture/viewport, single-pass spatial upscale and sharpen | Lightweight alternative; historically optimized for Adreno, not proven faster on all GPUs. Validate output clamp, alpha, sharpness and color. |
| [AMD FSR1](https://github.com/GPUOpen-Effects/FidelityFX-FSR) | [MIT](https://github.com/GPUOpen-Effects/FidelityFX-FSR/blob/master/license.txt); EASU + optional RCAS, no motion history | Established general spatial reference. Two passes may cost more than savings on shared-memory iGPU. |
| [NVIDIA Image Scaling](https://github.com/NVIDIAGameWorks/NVIDIAImageScaling) | MIT; spatial scaling/adaptive sharpening, cross-vendor GLSL/HLSL | Independent non-proprietary reference, not DLSS. |
| [AMD CAS](https://github.com/GPUOpen-Effects/FidelityFX-CAS) | MIT; inexpensive adaptive sharpen with optional scaling | Compare with bilinear for small ratios; avoid sharpening low-pass glass/text unnecessarily. |
| [ArtCNN](https://github.com/Artoriuz/ArtCNN) / [Anime4K small CNN](https://github.com/bloc97/Anime4K/blob/master/glsl/Upscale/Anime4K_Upscale_CNN_x2_S.glsl) | [ArtCNN MIT](https://github.com/Artoriuz/ArtCNN/blob/main/LICENSE); Anime4K MIT shader file; verify exact embedded weights/training provenance | Experimental content-specific neural spatial reconstruction, after cost/visual gating only. Neither default for text, glass or low-power iGPU. |
| Native GPU filters | Existing renderer bilinear/box; clean-room area/tent bounded downsample with anti-ringing if needed | Safe baseline/fallback. Above-native supersampling uses downsampling, not FSR upscaling. |
| FSR2/3/4, SGSR2 and temporal game technologies | Need motion vectors/depth/jitter/history. [SGSR2 documented inputs](https://github.com/SnapdragonGameStudios/snapdragon-gsr/tree/main/sgsr/v2). [FSR4 requires signed distribution](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/main/Kits/FidelityFX/docs/techniques/super-resolution-ml.md); [SDK exceptions](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/main/Kits/FidelityFX/docs/license.md) | Not general 2D Wayland compositing backends. Future content-specific support only if actual data and source/license compliance exist; no generic frame generation or estimated vectors in interactive shell. |
| [Gamescope](https://github.com/ValveSoftware/gamescope) | Existing FSR1/NIS/SGSR filters; license audit exact copied files separately | Nested game/selected compatible app canary, not proof of native Hyprland support. |
| [libplacebo](https://github.com/haasn/libplacebo) / [CuNNy](https://github.com/funnyplanter/CuNNy) | LGPL-2.1-or-later / LGPL-3.0; CuNNy fixed 2× and artwork-oriented | Optional independent benchmark/reference, not default permissive-only implementation. |

Contemporary [Hyprland 0.57 config](https://wiki.hypr.land/0.57.0/configuring/core/config-options/#acrylic) already documents acrylic and other blur modes. Its [BSD-3-Clause license](https://github.com/hyprwm/Hyprland/blob/main/LICENSE) allows compatible source changes with retained notices; inspect version-specific [Renderer.cpp](https://github.com/hyprwm/Hyprland/blob/main/src/render/Renderer.cpp), [OpenGL.cpp](https://github.com/hyprwm/Hyprland/blob/main/src/render/OpenGL.cpp), scene resources, damage, passes and ABI. Do not assume upstream-native 2D adaptive resolution. If MiOS already contains equivalent feature, extend/consolidate rather than duplicate.

### 4. Closed-loop pressure policy

**Diagram: MiOS quality governor** ([retained evidence bundle](#adaptive-rendering-evidence-bundle), `02-quality-governor.png`).

**Companion figure: 02-quality-governor.png** — Adaptive pressure-control loop and illustrative quality bands

Extend miosd framerate and existing resolver. The render hot path consumes a small versioned plan, local observation and plugin controls: no shell spawn, external service/network call, or synchronous GPU wait per frame.

**Sensors:** asynchronous GPU pass timings where supported ([GL_EXT_disjoint_timer_query](https://registry.khronos.org/OpenGL/extensions/EXT/EXT_disjoint_timer_query.txt)); present/deadline observations at actual VRR/mode cadence; [DRM fdinfo engine and memory metrics](https://docs.kernel.org/gpu/drm-usage-stats.html) if available; device texture allocation/shared-memory pressure; [CPU/memory/IO PSI](https://docs.kernel.org/accounting/psi.html) as separate signals; thermal/power headroom where driver supports it; active graphical session priority and user profile. Missing/stale/disjoint data is unknown, not zero load. Native compositor observations primary; sample slower host telemetry outside render thread. Direct scanout may mean composition timings absent.

**Illustrative thresholds, not measured defaults:** aggregate deadline window 250–500 ms; downshift after 2–3 bad windows or immediate rejection/critical deadline threat; target p95 GPU+essential composition ≤0.8× frame interval; high pressure repeated deadline misses or GPU fraction >0.85; recovery only after 5–10 s healthy and <0.60; hold ≥2 s between optional reallocations; upgrade one band at a time. For 60/90/120 Hz budgets are 16.67/11.11/8.33 ms. Tune by hardware and evidence. Avoid aggregate GPU percent alone. Throttle decor first, then eligible scene, never input, lock or critical content.

| Band | Scene scale S | Glass scale / cadence | Intent |
|---|---:|---|---|
| Headroom (opt-in) | 1.25–1.5 (verified max) | 1.0×; existing G ceiling | Above-native SSAA only if time/memory budget survives; retain existing Hypr3D 2× where justified. |
| Normal | 1.0 | 0.75–1.0×, tier G | Native output and full scene. |
| Constrained | 0.75–1.0 opt-in | 0.5–0.75×, up to tier G | Degrade costly glass first, then eligible scene. |
| Critical | 0.5 eligible scene only | 0.25–0.5×; 10–15 Hz or safe simplified material | Keep critical shell/input responsive. No stale private backdrop. |

Cadences capped by existing G/W/D tier ceilings and actual callbacks. 15 Hz on 120 Hz output means an effect update approximately every eight display opportunities, not a screen refresh change. Use coherent per-output plan generations and avoid oscillation. If sensor/shader failure, stop promotion and select bounded known native/simplified material. Distinguish recoverable quality downgrade from device/session loss. Never conceal permission or lock UI.

**Math, not measured throughput:** work for affected scale s and cadence f relative to full-native effect at f₀ is approximately s²×f/f₀ for that internal pass. 0.5× @30 vs 120 Hz gives 0.0625=1/16 pass pixel-rate, not total GPU speedup. Upsampling and output blend still cost full-size work; bandwidth, overhead and client painting remain. One 3840×2160 RGBA16F target ≈63.3 MiB; 1.5× ≈142.4 MiB. Histories/resolve targets and supersampling multiply allocations. Existing 3D 768 MiB scene cap is not a blanket GPU allowance; enforce per-output + per-session cap, total shared GPU budget and bounded eviction.

### 5. Single source of truth and proposed contract

Extend, not duplicate, usr/share/mios/mios.toml vendor→host→account/user tiers. Add proposal to existing desktop policy/resolver. User-defined: automatic/manual, algorithm, min/max scales per surface class, glass max age/rate, supersampling opt-in, sharpness and native overlays, accessibility floor. Hardware profiles provide safe defaults/caps. Runtime pressure decisions transient, not Git-root diffs; user setting changes persist account-owned. System-wide shader/package addition requires admin approval for root/image diff. Gen/Sync renders validated controls/schema into existing compositor/shaders and Quickshell/Portal. Unknown keys, unsupported shader versions fail visibly to baseline. Manual native disables dynamic render scale without changing mode/theme.

**Proposed TOML keys (example; not currently accepted):**

    [desktop.framerate.adaptive]
    enabled = false              # initial isolated canary opt-in
    mode = "auto"                # auto | native | manual
    scene_min_scale = 0.5
    scene_max_scale = 1.5
    supersample_opt_in = false
    upscaler = "auto"            # native | bilinear | mwsr | sgsr1 | fsr1 | nis
    downscaler = "area"
    gpu_budget_fraction = 0.8
    fast_degrade_windows = 3
    recover_hold_ms = 8000
    allocation_hold_ms = 2000
    preserve_native_shell = true
    direct_scanout = "preserve"

    [desktop.framerate.adaptive.glass]
    enabled = true
    min_scale = 0.25
    max_scale = 1.0
    minimum_hz = 10
    use_tier_ceiling = true
    max_cache_age_ms = 100
    max_bytes_per_output = 67108864
    stale_fallback = "simplified-material"

Reuse desktop.hyprland.hardware_profiles.igpu/dgpu overrides. Per-output/surface rules need exact schema/precedence review.

**Proposed runtime state receipt (all values illustrative):**

    schema: 1
    generation: 27
    session: active-session-id
    output: DP-3
    gpu: { vendor_device: actual-id, render_node: actual-node-id }
    logical: { width: 1920, height: 1080, scale: 2.0, transform: normal }
    output_mode: { width: 3840, height: 2160, hz: 60, vrr: true }
    tier_ceiling: { desktop_hz: 60, glass_hz: 20, wallpaper_hz: 30 }
    desired: { scene_scale: 0.75, glass_scale: 0.5, glass_hz: 15, algorithm: sgsr1 }
    applied: { scene_scale: 0.75, glass_scale: 0.5, glass_hz: 15, algorithm: sgsr1 }
    observation: { gpu_ms_p95: null, deadline_miss_fraction: null,
                   sensor_validity: unknown, sample_age_ms: null }
    capabilities: { scene_resolve: true, glass_scale: true, hdr_safe: false }
    reason: illustrative
    fallback: null

Use monotonic timestamps, generation fencing, distinct desired/applied. No raw windows, framebuffers, credentials or private pixels in telemetry. HUD/Portal shows current actual tier, output/renderer, scale, algorithm, glass cadence and reason for downgrade/recovery, with plain-language Native/Auto/Performance/Quality and manual override. Existing private runtime state plus authenticated read APIs only; no new privileged remote mutation path.

### 6. Integration boundaries / security / quality

1. **GL and ABI:** Native renderer resource-aware implementation (GLES shader path). Validate FBO format/completeness, texture limits, compile, sync fences and context lifetime; bounded pool. Match Hyprland/plugin revisions and existing build contracts. Rust resolver/daemon for policy and observation; C++/GL for native ABI/render hooks, no new long-lived Python daemon or IPC storm.
2. **Damage/caching:** Key by output, surface identity, session, source generation, geometry/scissor, transform/color space, blur/material config and scale. Inflate damage by transformed filter/refraction reach; cache valid partial regions. Evict on lock/user switch/protected surface/capture-policy transition, topology/color/render reset and size change. Moving/occluding overlap or stale source uses current cheaper material, never frozen secrets. Native edges and alpha remain correct; avoid double blur/sampler aliasing.
3. **Color/alpha:** Validate premultiplied-alpha reconstruction, clamp alpha, zero transparent color when appropriate; no leaks/halo/gamma error. Correct linear/PQ/scRGB path; metadata applied exactly once, ICC and tone mapping preserved. Unsupported HDR scaler selects known-safe path, doesn't silently clip or convert. No indiscriminate sharpening.
4. **Input/accessibility:** Unchanged layout, transform, Retina legibility, fractional positions, focus, text input, constraints, controller/OSK, layers/popups/greeter. Independent cursor and client updates. Native UI responsive if effect fails. Client opt-in through available [fractional-scale](https://wayland.app/protocols/fractional-scale-v1) and [viewporter](https://wayland.app/protocols/viewporter) semantics or compatible nested sessions; not guaranteed app compute savings.
5. **Capture/remote:** Final screenshots, portal screen share, recorder and remote graphical attachments retain existing capture authority/color/geometry. Explicitly define whether capture sees final effect or client source, no stale backdrop leak. Physical/virtual modes independent; remote quality opt-in. Preserve direct scanout when eligible.
6. **Safety:** No force modeset, daemon VFIO handoff, or live compositor reload on user's primary session before authorized isolated canary. Fallback native, simplified safe material; known good package rollback. GPU reset/OOM/suspend/hotplug invalidate cache and recheck. Preserve account settings and security boundaries.

### 7. Delivery roadmap and observable gates

**Diagram: MiOS roadmap** ([retained evidence bundle](#adaptive-rendering-evidence-bundle), `03-roadmap.png`).

**Companion figure: 03-roadmap.png** — Milestones from baseline to verified live canary, image and Field

| Phase | Existing-ledger production work | Exit evidence |
|---|---|---|
| M0 — Baseline/design | Reconcile main/installed version, actual GPU and existing glass/3D/pacing/Gen/Sync. Inventory ownership, source licenses, workloads, capability and capture paths. | Reproducible pinned baseline and loaded renderer proof; single scoped owner. |
| M1 — Observability | Asynchronous pass timing, validity, typed resolver/status, desired/applied plan and presentation observation. | Actual native measures at 1440p/4K; low overhead, no blocking; unknown telemetry never promotes. |
| M2 — Adaptive glass | Independent G-scale/cadence inside existing plugin; ROI and damage, native edge masks/invariant optical radius, safe fallback. | Glass on moving wallpaper/video/windows at target; no lock/capture artifacts; measured net savings vs current tier-only baseline. |
| M3 — Scene resolve | Extend existing 3D SSAA and 2D paths; native/area/bilinear then benchmark MWSR/SGSR1/FSR1/NIS/CAS; selective low-res scene opt-in. | Compare output, input mapping, timings and client cost separately; text/cursor/HDR/direct scanout survive. |
| M4 — SSOT/automatic | Integrate user controls, resolver/hysteresis and truthful readback, pressure triggers and fallback. | No thrashing, bounded caches, valid negotiated capabilities and state generation. |
| M5 — Real-device canary | Exact verified build on capable host; isolated nested then authorized B550 physical iGPU and eligible dGPU; existing gates, real user interaction. | Loaded artifact/digest, physical scanout observed, user/system acceptance, rollback; normal main integration. |
| M6 — Fleet/image | Serial deployment only after real canary; preserve graphical sessions, signed provenance/Greenboot; Field exact authorized target and supported flash flow. | Signed image, preflight, readback, boot/runtime acceptance, not merely source/build. |
| M7 — Optional research | Content-specific neural backend, cooperative client buffers and remote scaling if benefit/licensing justify; temporal game integration only with depth/motion. | Per-technique licensing, benchmark wins and quality gates; opt-in. |

### 8. Benchmark matrix and provisional go/no-go

Use focused existing gates before adding new fixtures; fold coverage into current consolidated suites. Current paths: src/mios-rs/mios-tests/src/hyprland_and_3d/framerate.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/room.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/framerate.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/glass.rs and native pacing tests. Nested tests have parent-capped frame callbacks and cannot establish physical mode or headless behavior. Test real hardware for those. A passing test or build is not real acceptance.

| Dimension | Evidence |
|---|---|
| Hardware | B550 actual AMD iGPU, eligible dGPU, representative Intel iGPU; ARM only where actual supported renderer. Record driver/ABI/device and VRAM/shared-memory. |
| Output | 1440p/4K where supported, 60/90/120 Hz, actual VRR/non-VRR presentation; fractional scale, rotation, multi-monitor, HDR/SDR, remote headless and nested. |
| Workloads | Static desktop, living wallpaper, video behind glass, moving/resizing windows, 2D/3D, input, dock/OSK/greeter, game/remote portal, background contention, suspend/hotplug. |
| Algorithm & visual | Native, existing tier/Kawase/Hyprglass, bilinear/area, MWSR/SGSR1/FSR1/NIS/CAS. Optional neural content-specific only. Compare thin lines, halos, alpha, glyph/cursor sharpness, moving edges, tint/optics, no recolor. |
| Runtime | p50/p95/p99 pass and full GPU/render/present interval, missed deadline fraction, effect updates/latency, actual input-to-photon; CPU/GPU/bandwidth if available, shared memory/VRAM, power/thermal, cache churn and reset. Matched repeated workloads. |
| Recovery | 10–30 min stress and recovery, GPU reset/unsupported shader, invalid samples, generation changes, safe native/cheap material fallback, no flashes/input regression; lock, multi-user and capture consent. |

Provisional go/no-go: p95 relevant compositor time ≤80% measured output frame budget, no meaningful input-to-photon regression, demonstrated net cost reduction under comparable visuals (e.g. ≥20% for constrained glass-heavy workload as research target alone), no unacceptable artifacts/policy violation; no unbounded allocation or repeated oscillation. Native baseline wins if advanced scaler costs more. Calibrate ratios, quality and resource ceilings on actual hardware. Report unavailable metrics, invalid observations and negative outcomes.

### 9. Source anchors & next research

- MiOS anchors verified in inspected tree: usr/share/doc/mios/framerate.md; usr/share/doc/mios/manual/ch89-glass-desktop-and-session-resilience.md; usr/share/mios/mios.toml; src/mios-rs/miosd/src/framerate.rs; src/mios-rs/miosd/src/framerate/plan.rs; tools/native/mios-resolver/src/framerate.rs; tools/native/mios-resolver/src/edid_timing.rs; tools/native/mios-gen/src/render.rs; tools/native/mios-gen/src/hypr3d_spawn.rs; tools/native/mios-gen/src/hyprland_build.rs; usr/share/mios/hyprland/plugins/mios-pacing/; usr/share/mios/hyprland/patches/; usr/share/mios/hyprland/shaders/.
- [Hyprland renderer](https://github.com/hyprwm/Hyprland/blob/main/src/render/Renderer.cpp), [OpenGL](https://github.com/hyprwm/Hyprland/blob/main/src/render/OpenGL.cpp), [configuration](https://wiki.hypr.land/configuring/core/config-options/).
- [Wayland geometry](https://wayland.app/protocols/viewporter), [fractional scale](https://wayland.app/protocols/fractional-scale-v1), [background effect](https://wayland.app/protocols/ext-background-effect-v1). Compare canonical XML/version on installed system; direct upstream GitLab was challenged.
- [Linux PSI](https://docs.kernel.org/accounting/psi.html), [DRM client usage](https://docs.kernel.org/gpu/drm-usage-stats.html), [Khronos timer query](https://registry.khronos.org/OpenGL/extensions/EXT/EXT_disjoint_timer_query.txt).

**Status:** source-backed design draft and theoretical budgets only. No compositor changes, runtime deployments, hardware benchmarks or imported source.


<a id="adaptive-rendering-evidence-bundle"></a>

### Retained evidence bundle and provenance

Original source review bundle retained from `cc73a65a0d1910151f74d2daf84b92351053f604`, with task ledger finalization `0799c5c6fe`. Manifest below identifies the original files byte-for-byte; markdown is reproduced here, while the PDF and three PNG diagrams stay in the verified X570 review bundle to respect the shrink-only tracked-file budget. Do not infer live acceptance from these artifacts.

| Original file | Bytes | SHA-256 |
|---|---:|---|
| `01-render-pipeline.png` | 153109 | `b17cf9d12298c58bcc9f05617507139122c81274bf5017d291d9957c0767c98f` |
| `02-quality-governor.png` | 137308 | `bab7434f0aebec9d77289877fe2ea8578d23817a29ab9847b8d0d691474479f0` |
| `03-roadmap.png` | 140866 | `17b87303b481326f9e3f87e96e70007e66394beb7765bb0d76a54d446258d47a` |
| `README.md` | 30998 | `d943221ff773d995e27eb9117837a41e8d7e75c0c960022e67f7b2c35c99b7cd` |
| `audit.pdf` | 477195 | `bcb2f00aa6173470ef8fd3b970738fe8a41aba3e5db66aa73302e7a1e5b59964` |
| `fabric.md` | 42145 | `a57940c1bb24389eba33470dce6f9bcefb3c1176bc15231583e81d1def578a76` |

Audit page references below point to pages of the retained 24-page `audit.pdf` (same SHA-256 above).

<a id="adaptive-audit-page-3"></a>
- Audit page 3 of the retained PDF.
<a id="adaptive-audit-page-7"></a>
- Audit page 7 of the retained PDF.
<a id="adaptive-audit-page-8"></a>
- Audit page 8 of the retained PDF.
<a id="adaptive-audit-page-9"></a>
- Audit page 9 of the retained PDF.
<a id="adaptive-audit-page-10"></a>
- Audit page 10 of the retained PDF.
<a id="adaptive-audit-page-13"></a>
- Audit page 13 of the retained PDF.
<a id="adaptive-audit-page-14"></a>
- Audit page 14 of the retained PDF.
<a id="adaptive-audit-page-16"></a>
- Audit page 16 of the retained PDF.
<a id="adaptive-audit-page-18"></a>
- Audit page 18 of the retained PDF.
<a id="adaptive-audit-page-21"></a>
- Audit page 21 of the retained PDF.
