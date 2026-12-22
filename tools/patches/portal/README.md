# B550 iPhone Home Screen viewer

These are compatibility patches for the B550 Portal lineage. This recovery
branch does not contain its `portal_app.py`; these patches are not applied by
this branch's build.

Apply exactly one patch, only in an isolated checkout with a matching base
for `usr/lib/mios/agent-pipe/mios_pipe/routing/portal_app.py`:

- `b550-tracked-pwa-viewer.patch`: tracked blob at B550 commit
  `8b4998bcad35ea09ec3b10ca7c99ea0c58483b46`; SHA-256
  `c84f666d0bf60486bafa281d47b9d9fb632702820810b47e214afa4e5e047bc3`.
  Adds edge-to-edge canvas sizing, keyboard protection, and uniform fit.
- `b550-installed-pwa-viewer.patch`: installed B550 blob; SHA-256
  `0931ed9207c66c9fa8ca7aed2ef223b3d23bd23ba734d506b328f142074919a7`.
  The installed viewer already has edge-to-edge sizing. This changes only
  its capped fit, preserving its additional private-route validation.

Check the target hash and run `git apply --check` before applying. Neither
variant changes sign-in, session routing, or stream encryption. The entire
desktop remains visible without stretching; a different framebuffer aspect
ratio may still leave black space. iOS owns its status and home indicators.
Portrait, rotation, and keyboard sizing passed isolated regression checks.
A live authenticated desktop in the installed iPhone app remains the final test.

## B550 installed rotation fit follow-up

Apply b550-installed-rotation-fit.patch only to the later installed viewer
with SHA-256 4460d14ccbade626211fa38a11bf2148e0dbce8ecb5f99eebcb5b36073b4e010.
It is not cumulative with the patches above. Run git apply --check first.
The output is eebc60d63735743c8c1161f212623e1bd9ad36eae4e94d40b1f0d3a5e737090d.
The patch resets Fill to Fit on orientation flips and accounts for new pixel
ratios. It preserves the existing 100lvh standalone canvas and 100dvh browser
canvas rather than shrinking the installed PWA's display area.
It does not resize the guest framebuffer or change access policy.
Portrait/landscape/portrait, software keyboard, device pixel ratio changes,
and pointer mapping passed against the exact JavaScript in a Node fixture.
An authenticated installed PWA still needs a device test.

## 2026-12-08 host-specific reference patches (never applied)

These files record exact patches that were staged against two installed
hosts' `portal_app.py` blobs. They are reference material only: no build,
unit or script in this tree applies them, and they must not be applied to
this tree's `portal_app.py`. The regressions below read them as text.

- `b550-installed-ios-frame-20261208.patch`: installed B550 blob (git blob
  `48c88a8`, the same base as `b550-installed-pwa-viewer.patch`); an
  alternative to that patch, not cumulative with it. It keeps the uniform
  fit and watches the Guacamole logical display dimensions in the
  same-origin iframe instead of the iframe box. On reconnect or display
  replacement, observers on the previous document or node are
  disconnected. Expected patched blob:
  `4cb5e5cdbf15ca18fba628bef624ac513f949f3e`.
- `x570-installed-ios-frame-20261208.patch`: the same change for the X570
  lineage, preserving layout-viewport sizing so the soft keyboard does not
  resize the remote surface. Expected base:
  `c3b68efa3887a29f8e554bde5f01de2e944ff243`; expected patched blob:
  `4b96703a31aca02bdd7b9e6ac3c913ab341120da`.
- `b550-installed-mobile-fill-20261208.patch`: optional Fill screen, on top
  of the B550 frame-tracking result
  (`4cb5e5cdbf15ca18fba628bef624ac513f949f3e`), producing
  `3e3a3556b3c84244b3b2a66170b443b29f7aeca4`. Fill covers the Portal
  content area without stretching (cropping edges when ratios differ) and
  never resizes the remote desktop; Show whole desktop returns to the fit.

Regressions (synthetic frames, rotation, iframe reconnect, display
replacement; not proof of a live stream or touch input):
`usr/lib/mios/agent-pipe/test_mios_portal_ios_viewer.py` and
`usr/lib/mios/agent-pipe/test_mios_guac_mobile_fill.py`.

## Private phone mode planning and output guard (source-only reference)

`phone_mode.py` plans a capped, aspect-matched private desktop mode from a
measured phone viewport. `private_output_apply.py` is a guard that would
apply it to the owner's `HEADLESS-MIOS` output through the owner's
`/run/user/<uid>/md-remote` Hyprland sockets and the separate
`mios-vnc/control.sock`. It rejects missing or changed sockets, another
UID, non-private monitor layouts, ambiguous status or any current WayVNC
client, and rolls back only to the exact same verified idle target. An
unverified result must not be advertised as a ready desktop.

No route, executable, privileged helper or runtime configuration installs
either module. A caller would first need to authenticate the owner,
confirm the private binding and supply a trusted admission fence covering
all direct and browser desktop connections; WayVNC's lock-free client
list cannot provide that fence, and a Portal-local mutex is not enough.

Run `python3 -m unittest discover -s tools/patches/portal -p 'test_*.py'`.

## Guacamole tunnel backpressure trace

When the Portal relays `/guacamole/websocket-tunnel`, `bridge_ws` runs with
`trace_desktop` on and logs one line at the first close: direction, status,
frame counts, idle times, payload units per direction, the slowest write per
direction and the age of any write still pending. Payloads are never logged.
With `trace_desktop` off (every other route) no counters are kept.
Regressions: `usr/lib/mios/agent-pipe/test_mios_guac_backpressure.py`,
`usr/lib/mios/agent-pipe/test_mios_guac_relay_loopback.py` (real loopback
relay; skips without uvicorn and websockets).
