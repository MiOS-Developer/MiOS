<!-- AI-hint: The source-only native HDR integration stage, its SSOT permission and what it does not prove. -->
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

The source-native observer is `wayland-surface-observer.hpp`, using Qt's
registry extension with generated official client headers. It requests
preferred-description information and the next presentation feedback on
the same existing Qt wl_surface; it never duplicates Qt's color-managed
surface object. It checks matching actual output, native epoch, ready
reference/target metadata and completion; discarded/foreign/stale/
changed feedback or timeout invalidate. `quickshell-window-candidate.hpp`
combines this observer with the actual QRhi render-thread evidence,
selected-output probe, bounded async fallback and invalidation on
scenegraph/output/visibility/size/epoch changes.

`quickshell-dacfa9d-native-hdr.patch` is the concrete upstream proxy,
window-interface and optional CMake patch against the verified installed
revision. Its `MIOS_NATIVE_HDR_BRIDGE` build option is deliberately OFF.
The native feature must be built with the verified Qt receipt patch and
adapter headers, and tested in isolated packages first. With the native
feature off or no QML authoring opt-in, existing behavior is SDR.
The separate `quickshell-4f508be-native-hdr.patch` targets upstream release
v0.3.2, exact commit 4f508be500dea6e5732cc3d50382a0048b17e7b1. This is the
revision verified on the PS5 native shell; do not replace it with dacfa9d
or apply the older patch to it. The v0.3.2 port preserves the upstream
Vulkan DMA-BUF device-extension configuration and existing updatesEnabled
contract, declining an HDR probe when render updates are disabled. It is
source-tested with exact fresh upstream archive/fuzz-zero application, not
yet a native-built or installed PS5 package. Both patches retain default-off
admission and use the common exact Qt 6.12.1 adapter headers.

It exposes a read-only `hdrLinearActive` and requires both structured
`surfaceFormat.nativeHdrPermitted` and `nativeHdrLinearAuthored` for a
transparent candidate. The first dual-encoding authored scene patch,
`mios-glow-linear-authoring-501b.patch`, targets the already reviewed
soft glow source commit 501b4892. It leaves the existing shader binary
unchanged, decodes palette RGB stops only when the native gate is ready,
and keeps alpha and source-over behavior identical on SDR.

The existing isolated B550 proof obtained native ready linear BT.709
description, AB4H alpha-bearing float16 DMABUF actual QRhi premultiplied
and presentation; it did not prove production Quickshell activation. The
dual-layer proof must verify more than four distinct alpha levels over
known light/dark owned rectangles, and a calibrated color capture must
verify linear source-over and actual luminance separately.

## Testing and build gates

- `miosd run mios-hdr-probe trace|capture|ramp|canary` with its own tests:
  protocol admission, controlled rectangle/alpha-level and receipt negative
  controls. `cargo test -p mios-tests dock_and_shell_qml` holds this folder's
  source contract.
- `tests/fixtures/qs-hdr/stock-sdr-fallback.cpp`: native stock/unpatched
  Qt offscreen candidate test. Generate the same official Wayland C
  protocol client headers and code used by the optional bridge build,
  link against exact Qt6 Quick/Gui/WaylandClient and wayland-client, and
  run with QT_QPA_PLATFORM=offscreen. It confirms a real ineligible
  QWindow remains unchanged and receives no HDR request.
- `tests/fixtures/qs-hdr/surface-admission.cpp`: native state/generation
  and premultiplication regression; the same test table builds and runs it.
- `qt-native-surface-bridge.hpp`: type/syntax check against exact installed
  Qt private QRhi headers; complete native Quickshell and Qt package
  build/test required before adding any normal build application.
- Keep production policy false until these native source integrations
  are packaged, validated and canaried on HDR and SDR/mixed
  outputs. This source stage does not enable the HDR policy globally.

The native adapter scales no theme color by monitor brightness: encoded
sRGB theme colors are decoded to linear and premultiplied only on an
admitted linear surface; the compositor's image-description reference
white mapping anchors the display. The existing SDR path is unchanged,
including the user's SDR brightness control.
