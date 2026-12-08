# MiOS iPhone Home Screen viewer

These are compatibility patches for the B550 and X570 Portal lineages. This recovery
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
- `b550-installed-ios-frame-20261208.patch`: installed B550 blob (same
  base as above, git blob `48c88a8`); applies instead of
  `b550-installed-pwa-viewer.patch`, not on top of it. It keeps the same
  uniform fit and watches Guacamole logical display dimensions in the
  same-origin iframe. On reconnect or display replacement, observers on
  the previous document or node are disconnected. Expected patched blob:
  `4cb5e5cdbf15ca18fba628bef624ac513f949f3e`.
- `x570-installed-ios-frame-20261208.patch` preserves X570 layout-viewport
  sizing so the soft keyboard does not resize the remote surface.
  Expected base: `c3b68efa3887a29f8e554bde5f01de2e944ff243`.
  Expected patched blob: `4b96703a31aca02bdd7b9e6ac3c913ab341120da`.

Patch a temporary copy with exact context and verify both the base and
changed blob. A zero exit from Git apply can hide a skipped patch when
the temporary directory is within a parent checkout. Check Python syntax.

The viewer regression drives synthetic frames, rotation, iframe reconnect,
and display replacement. This is not proof of a live stream or touch input.
For rollout, keep one Portal healthy, back up the old source, wait for
shutdown before starting the patched unit, then verify the changed blob
and new process. Local health and login should return 200 and anonymous
desktop should redirect with 303. Restore the previous blob if checks fail.
No sign-in, session routing or stream encryption changes are included.

## B550 Fill screen option

The optional `b550-installed-mobile-fill-20261208.patch` applies after the
B550 frame-tracking patch, to blob `4cb5e5cdbf15ca18fba628bef624ac513f949f3e`.
The resulting blob is `3e3a3556b3c84244b3b2a66170b443b29f7aeca4`.

Use Fill screen from the viewer toolbar after Guacamole reports the desktop
dimensions. It covers the Portal content area without stretching; if the
screen and desktop ratios differ, it crops the edges. Show whole desktop
returns to the default fit. It does not resize the remote desktop or hide
iOS system UI. Geometry and complete rendered-script parsing passed in
isolation. Physical iPhone touch and sustained video still need verification.
