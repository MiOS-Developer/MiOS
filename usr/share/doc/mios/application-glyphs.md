<!-- AI-hint: The MiOS action glyph catalog: geometry and interaction rules, and how to change and render the glyphs. -->
<!-- AI-related: usr/share/mios/theme/application-glyphs.json, tools/native/mios-gen/src/port/glyphs.rs -->

# MiOS action glyphs

Use the [application glyph catalog](../../mios/theme/application-glyphs.json)
for MiOS-owned controls. It defines semantic IDs and neutral 24-unit vector
geometry. The catalog does not define app logos, permissions, or feature
status. Do not replace third-party application icons to match it.

## Geometry and interaction

- Draw in the catalog view box with its stroke width, round caps, and round
  joins. Render glyphs at 24 units where space permits, with platform density
  scaling. Prefer vector output over font glyphs and pre-scaled bitmaps.
- Size the surface and target from MiOS theme values in mios.toml. The default
  shell dock is 56 units with an 8-unit edge margin and 6-unit inner inset.
  Derive the outer capsule radius from the dock height and the inner radius
  from the outer radius minus the inset. Keep the token-defined corner curve.
- Keep at least a 48 dp Android or 44 pt / CSS px touch target. At compact
  widths move secondary actions into Controls rather than shrinking targets.
- Name icon-only controls for the action they take, such as Stop camera.
  Provide a tooltip and equivalent screen-reader name. Treat the SVG or image
  as decorative when the control provides that name. Preserve keyboard focus.
- Never use color alone for state. Preserve an off slash or distinct shape,
  visible selected backing where relevant, and semantic state on the control.
  Check foreground contrast against both themes and reduced transparency.

## Camera and application controls

Use the same camera, microphone, lens, frame and settings silhouettes on local,
web and remote surfaces. An active icon must reflect the real state of the
existing camera or audio session. Do not provide shutter, Record, or remote
camera actions until the underlying permission-gated capability exists. The
catalog can define a symbol before any app exposes that action. System camera
and microphone privacy indicators are not replaced.

Adapters generate native resources from the catalog. Android uses
VectorDrawable resources; Portal web inlines SVG from generated TypeScript;
installed desktop apps use namespaced symbolic SVG. Keep generated geometry
out of handwritten UI code. A platform without a verified adapter continues
to use its existing controls until it is migrated.

## Regenerate and check

From the repository root, run the shared renderer followed by the Android
theme renderer if Android uses a changed glyph:

    tools/lib/native.sh mios-gen render-application-glyphs.py
    tools/lib/native.sh mios-gen render-android-portal-themes.py --out tools/mios-portal-app/app/src/main/res --no-icons

Run both commands again with --check for drift. For a Portal web change,
also regenerate the Portal bundles by the normal web build workflow.
Desktop assets install as mios-app-<name>-symbolic.svg under the hicolor
scalable actions directory. This namespaced set complements the installed
icon theme without replacing its stock or third-party symbols.
