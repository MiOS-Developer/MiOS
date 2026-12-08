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
- `b550-installed-ios-frame-20261208.patch`: installed B550 blob (same
  base as above, git blob `48c88a8`); applies instead of
  `b550-installed-pwa-viewer.patch`, not on top of it. It keeps the same
  uniform capped fit and centering and adds what the December 8 field
  report needs on the phone: the first negotiated frame can be a
  placeholder with stale dimensions, so the viewer now watches the
  stream's own same-origin document (load, ResizeObserver, settle
  timers), refits when the real desktop size arrives, and nudges the
  inner client with a resize so its real canvas replaces the placeholder;
  it refits on `visualViewport` changes for iOS standalone rotation and
  keyboard, and it publishes `window.__miosFit` with a `map(x, y)` that
  converts a viewport point to remote-desktop pixels under the active
  fit (uniform scale plus letterbox offsets). Regression:
  `usr/lib/mios/agent-pipe/test_mios_portal_ios_viewer.py` drives the
  patched viewer JS in node with synthetic frames (placeholder, real
  desktop, rotation, capped profile) and fails unless the state after
  the real frame matches; a first frame alone is not a pass.

Check the target hash and run `git apply --check` before applying. Neither
variant changes sign-in, session routing, or stream encryption. The entire
desktop remains visible without stretching; a different framebuffer aspect
ratio may still leave black space. iOS owns its status and home indicators.
Portrait, rotation, and keyboard sizing passed isolated regression checks.
A live authenticated desktop in the installed iPhone app remains the final test.
