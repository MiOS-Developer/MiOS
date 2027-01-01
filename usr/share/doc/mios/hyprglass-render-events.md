<!-- AI-hint: How the MiOS Hyprland build and HyprGlass draw Glass around layers, popups and subsurfaces, on ARM64 and x86-64. -->

# Surface Glass on ARM64 and x86-64

The MiOS Hyprland 0.57.2 release tagged `mios4` and its matching HyprGlass build
use two synchronous compositor events. After Hyprland checks layer visibility,
capture restrictions and the lock screen, the layer listener can put the
existing Glass passes around the original content. The surface listener
brackets a layer popup or an eligible window subsurface in the same render
pass. Window decorations continue to use the normal Hyprland decoration API.
The listeners are released on plugin unload.

## Build the pair

Use the regular MiOS image bake on the target architecture. The compositor
and its SDK must be built before HyprGlass. The stock Hyprland executable
cannot satisfy the new plugin's dependency on `Render::surfaceDecorations()`.
The compositor RPM, SDK, matching plugins and corresponding source RPM
belong to the same deployment and rollback.

1. Run the focused checks in the build checkout. For the C++ test, point
   `MIOS_HYPRLAND_SOURCE` at the extracted 0.57.2 source tree or installed
   SDK directory containing `src/desktop/DesktopTypes.hpp`.
2. In the MiOS-DEV build container, check the declared compositor patch series
   against the target SRPM. Use a fresh output directory.
3. Run the standard `automation/65-bake-hyprland.sh` image stage. It retains
   the patched compositor SRPM and uses it when building the plugins. The
   matching Hyprland release selects the HyprGlass revision via hyprpm.
   Check the bake log for the resolved revision. The 0.57.2 pairing tested
   here starts at HyprGlass 1.3.0 (`11c0dd6a3f8ce7ecfb22471a67931244b24ce367`).

```sh
(cd src/mios-rs && cargo test -p mios-tests hyprland_and_3d)   # glass.rs and live/shaderglass.rs
mios-gen build-hyprland --root "$PWD" --srpm "$SRPM" --out "$OUT" --check
```

## Verify in a new graphical session

Check the running architecture and release, then inspect both sides of the
interface in the freshly built image. A compatible binary exports the symbol
that the plugin imports.

```sh
rpm -q hyprland
file /usr/bin/Hyprland /usr/lib64/mios/hyprglass.so
nm -DC --defined-only /usr/bin/Hyprland | grep 'Render::surfaceDecorations()'
nm -DC --undefined-only /usr/lib64/mios/hyprglass.so | grep 'Render::surfaceDecorations()'
hyprctl configerrors
hyprctl hyprglass status
hyprctl hyprglass stats
```

Verify that the shaders are ready and that layers, popups and subsurfaces
are active. Exercise a moving patterned background under the dock and top
bar, an actual Wayland layer popup, and a client with an eligible blur-region
subsurface. Compare screenshots and the per-output draw counters before and
after each action. Confirm the normal window edge pass is still visible.
A working launcher or a visible tint alone does not establish compositor
Glass. Check GPU acceleration separately with the guest's renderer diagnostics.

See the [adaptive compositor engineering guide](framerate.md#adaptive-rendering) for the proposed cross-session behavior, measured limits and linked implementation tasks.
