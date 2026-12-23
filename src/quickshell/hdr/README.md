# Native alpha-safe HDR integration stage

This is a source-only integration stage, not an installed Qt/Quickshell patch.
The SSOT permission is `[desktop.hyprland.native_hdr].enabled` (default false).
`Glass.nativeHdrOptIn` exposes permission only; it is not evidence of HDR.
Existing dock, notification, search and other UI are encoded-sRGB scenes and
remain on the existing SDR path until each entire scene is color managed.

The native adapter, `qt-native-surface-bridge.hpp`, operates on the actual
QQuickWindow, before platform surface creation. It makes no request on
unpatched Qt, a non-Vulkan backend, unverified output, ordinary SDR-authored
scene, or any session-wide HDR override. The candidate is transparent until
the state contract permits linear rendering. Failure requires destroying the
candidate and constructing an ordinary SDR window, not painting sRGB bytes
into a previously linear-described buffer.

The QtBase 6.12.1 patch is a **proposed package patch** against the exact
upstream source files inspected on B550. It reports Qt's existing ready and
image-description assignment callback for the matching QWindow epoch, clears
it on platform-surface recreation/reset and screen migration, and advertises a
small private receipt ABI. It never creates a second color-managed surface.
Assignment is queued: it does not itself establish a buffer commit or
presentation, particularly when the Vulkan WSI commits from Mesa. The
production gate therefore also requires a native presentation/output observer
bound to the exact Qt-owned wl_surface. The patch has been re-applied with
fuzz=0; the Qt package is not rebuilt or deployed.

## Exact Quickshell implementation seam

Installed upstream revision dacfa9de829ac7cb173825f593236bf2c21f637e:
`src/window/proxywindow.cpp`, `ProxyWindowBase::ensureQWindow()`, creates
the QSurfaceFormat before `createQQuickWindow()`, then sets it before
`connectWindow()` and `completeWindow()`. This is the place to invoke
the native adapter on a fresh, explicitly linear-authored candidate, never
through QML's undocumented/reload-unsafe `_backingWindow` property.
The current `QsSurfaceFormat` contains only opaque selection. An opt-in
extension must participate in equality/reuse detection: a changed
output, requested format or color-policy epoch must never reuse the old
HDR surface. Use `ProxyWindowBase::deleteWindow()` ownership/disown
path for a fresh ordinary SDR fallback. Do not touch existing windows
while proving isolated candidates.

A native Wayland observer in the Quickshell Wayland module should use
existing `wl_proto` generation and the same Qt Wayland client connection
for `wp_presentation` and `wp_color_management_surface_feedback_v1`. Do
not use `get_surface` (Qt owns that object, duplicate creation is a
protocol error). Observe the preferred output description and its
reference/max/min values; correlate a presented next commit after Qt's
assignment epoch and actual alpha-bearing FP16 RHI receipt. Discard
stale/failed/discarded feedback and invalidate on output, mode, resize,
surface reset, scenegraph/context errors and reload. A bare HDR flag,
requested QSurfaceFormat, or advertised capability is not admission.

The existing isolated B550 proof obtained native ready linear BT.709
description, AB4H alpha-bearing float16 DMABUF actual QRhi premultiplied
and presentation; it did not prove production Quickshell activation. The
dual-layer proof must verify more than four distinct alpha levels over
known light/dark owned rectangles, and a calibrated color capture must
verify linear source-over and actual luminance separately.

## Testing and build gates

- `tests/test-qs-hdr-alpha-probe.py`: protocol admission and controlled
  rectangle/alpha-level negative controls.
- `tests/fixtures/qs-hdr/surface-admission.cpp`: native state/generation
  and premultiplication regression; compile-only test until an admitted
  native trusted execution window.
- `qt-native-surface-bridge.hpp`: type/syntax check against exact installed
  Qt private QRhi headers; complete native Quickshell and Qt package
  build/test required before adding any build application.
- Keep production policy false until the native observer and upstream
  bridge are packaged, validated and canaried on HDR and SDR/mixed
  outputs. This source stage does not enable the HDR policy globally.

The native adapter scales no theme color by monitor brightness: encoded
sRGB theme colors are decoded to linear and premultiplied only on an
admitted linear surface; the compositor's image-description reference
white mapping anchors the display. The existing SDR path is unchanged,
including the user's SDR brightness control.
