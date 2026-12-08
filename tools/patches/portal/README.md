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
