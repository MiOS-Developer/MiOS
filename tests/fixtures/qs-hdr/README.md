<!-- AI-hint: What the transparent native HDR probe shows on Qt 6.12.1; not production enablement. -->
# Transparent native HDR capability probe (not production enablement)

On Fedora Qt 6.12.1, OpenGL QRhi accepts SDR only; the Vulkan backend
matches `HDRExtendedSrgbLinear` against R16G16B16A16_SFLOAT and
VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT. HDR10's 10:10:10:2 format has only
four alpha values, unsuitable for a transparent glass or soft halo surface.
A monitor reporting HDR or ten-bit scanout is insufficient to establish that
a shell surface is HDR.

This non-installed probe checks a disposable 8x8 alpha-bearing Wayland
background layer. It requests a per-window scRGB swapchain (Qt private
property, version-sensitive) and explicit linear-sRGB surface description;
it never sets a session-wide HDR override. Qt owns all its Wayland objects.
The probe paints only values within nominal SDR range; a separate actual
HDR-luminance and compositing test is required. It is not a basis for
reclassifying SDR UI content as HDR.

Build the fixture in an isolated compiler location using the installed,
matching Qt version. Example for the currently verified Qt 6.12.1 headers:

```sh
/usr/lib64/qt6/libexec/moc Fp16Bridge.cpp -o Fp16Bridge.moc
g++ -O0 -std=c++17 Fp16Bridge.cpp -o Fp16Bridge \
  $(pkg-config --cflags --libs Qt6Quick Qt6Qml Qt6Gui) \
  -I/usr/include/qt6/QtGui/6.12.1/QtGui \
  -I/usr/include/qt6/QtCore/6.12.1/QtCore \
  -I/usr/include/qt6/QtCore/6.12.1 \
  -I/usr/include/qt6/QtGui/6.12.1
```

Use the normal MiOS program-trust deployment workflow for the disposable
probe; never bypass execution policy. On an admitted HDR test output,
launch only this noninteractive process with WAYLAND_DEBUG=client and
collect its own trace. The verifier (`miosd run mios-hdr-probe trace FILE`)
checks actual QRhi format, support and
premultiplied-alpha flags, a ready linear sRGB or Windows-scRGB image
description on the same surface, a committed AB4H/AR4H float16 alpha
DMABUF, and actual presentation feedback. It rejects opaque FP16, HDR10,
SDR fallback and mismatched or incomplete protocol evidence. The test
does not verify luminance, complete production Quickshell surface color
management, or output-specific color accuracy. On unsupported paths,
keep conventional SDR and the compositor's proper SDR-to-HDR mapping.

Production admission requires a distinct, output-specific test:
- Verify actual buffer precision, alpha and metadata together, and
  capture a known alpha ramp over controlled light and dark backdrops.
  With Fp16AlphaRamp.qml shown, `miosd run mios-hdr-probe capture FILE` saves
  its two layers as PPM and `miosd run mios-hdr-probe ramp FILE` judges them.
- Verify the scene uses linear light, decoding encoded sRGB theme colors
  before multiplication by alpha; the entire scenegraph must blend in
  the same transfer space, not just one shader.
- Read the compositor's actual image-description reference white and
  mastering/output limits. Avoid assuming Windows-scRGB reference white
  or applying SDR mapping twice.
- Verify SDR/HDR output migration, mixed outputs, mode changes, resize,
  Vulkan context failure, presentation and no focus/input disruption.
- Hypr3D has separate RGBA8 scene, MSAA, and capture targets; upgrading
  those to FP16 alone is insufficient. Verify each FBO capability,
  snapshot provenance, texture conversion and final composition color space.

Primary implementation sources:
- https://github.com/qt/qtbase/blob/v6.12.1/src/gui/rhi/qrhivulkan.cpp
- https://github.com/qt/qtbase/blob/v6.12.1/src/gui/rhi/qrhigles2.cpp
- https://github.com/qt/qtdeclarative/blob/v6.12.1/src/quick/scenegraph/qsgrhisupport.cpp
- https://gitlab.freedesktop.org/wayland/wayland-protocols/-/blob/main/staging/color-management/color-management-v1.xml
