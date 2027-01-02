<!-- AI-hint: What the native Hyprland glass greeter stage renders for review, and what it leaves alone; the live login still uses Cage. -->
<!-- AI-related: tools/native/mios-gen/src/render.rs, usr/share/mios/mios.toml -->
# Native Hyprland glass greeter — staged source contract

The production graphical login still uses Cage, the shared MiOS keyboard and
the existing greetd/PAM conversation. The native compositor path must reuse the
same MiOS Hyprglass preset and layer-render pipeline as the authenticated
desktop, not simulate blur in QML. This stage implements only the common
Hyprglass projection and a review-only native greeter scope. It does not install,
start, select or activate a new greeter backend.

## Review projection

In an **isolated review host tier**, opt in to the stdout-only renderer:

```toml
[desktop.greeter.native_hyprland]
enabled = true
card_namespace = "mios-greeter-card"
dock_namespace = "mios-greeter-dock"
background_namespace = "mios-greeter-backdrop"
```

`mios-gen render-greeter-native-glass --root <review-root>` emits a **Lua
fragment**, not a complete Hyprland configuration and not an activation receipt.
The vendor default has no active native table, so the command declines by
default. Existing `[desktop.greeter].compositor = "cage"` is unchanged. The
command reads vendor/host projection tiers only; no authenticated user's config,
desktop IPC, runtime state/monitor changes, credentials or launcher hooks.

The native scope reuses the canonical Hyprglass presets, palette resolution,
configuration and deterministic login glass-rate calculation, with two exact
allowed namespaces. The background joins the existing layer exclusion list.
Invalid/duplicate namespaces, conflict with exclusions, absent plugin or paired
surface-decoration source patches, invalid preset/system plugin path, disabled
layers, or layer blur fallback are rejected. The returned mock state
`greeter_glass_config_calls_completed` only indicates these Lua calls returned;
it is not evidence of a load-compatible binary, negotiated surface, actual
glass pixels, or safe login.

The desktop renderer continues using the same shared helper with its existing
desktop layer rules and fallback behavior. Existing desktop-generated Lua must
remain byte-identical.

## Remaining native backend gate

1. Build the current canonical paired Hyprland compositor RPM/SDK and Hyprglass
   plugin, including the matching surface-decoration and touch-routing patches
   from [desktop.hyprland.compositor] and [desktop.hyprland.hyprglass].
   The source release tag is derived from SSOT (currently mios5), not a claim
   about any installed node. Verify package signing, exact ABI/export and plugin
   registration on the target architecture. The surface-render guide explains
   why a stock or old compositor cannot satisfy the latest layer event API.
2. Extend the greeter launcher to admit an explicit native backend only after
   that proof. Generate a separate minimal pre-auth Lua configuration:
   selected boot GPU/output, canonical native glass fragment, exact greeter
   executable and no desktop session.lua, arbitrary binds, user config or
   authenticated services. Track exact child lifetimes, private greetd/runtime
   socket ownership, heartbeat, plugin/effect failure and bounded fallback to
   the tested Cage greeter, then existing tuigreet. Do not claim native glass
   merely because a plugin file exists.
3. Refactor the existing greeter into shared local login state, card, dock and
   backdrop components. In native mode the backdrop is a noninteractive
   layer while the sign-in card and dock are compositor-visible glass layers
   with the exact projected namespaces. Reuse shared GlassSurface, Theme and
   KeyboardLayout; vendor/host-resolved material tokens are shared with the
   desktop through a nonsecret greeter bridge. No full desktop Glass singleton,
   DockLamp, OskBridge, Config or authenticated user services pre-login. The
   existing local-only controller navigation and TextInput target remain;
   exactly one keyboard-focus owner across the native surfaces. Cage remains
   the rollback path. No duplicated QML specular/blur if actual native glass
   has been proven.
4. Run focused generator/paired-ABI tests and an actual private mock-greetd
   Hyprland fixture. Check the real layer namespaces and distinguish native
   blur/refraction on a disposable contrast pattern with effect on/off; no
   credential or private screen capture. Verify initial D-pad highlight,
   username/password, physical keyboard, extra synthetic PAM prompt, wrong,
   cancel and correct login; no desktop services or nonlocal input authority;
   exact cleanup/fallback. Test missing plugin, disabled effects, invalid
   namespace and focus changes. A source fixture or successful Lua call is not
   a runtime effect test.
5. With exact signed packages and proof, seek authorized one-node-at-a-time
   physical greeter canaries: PS5 first, then B550 and appropriate X570 guest
   target. Preserve current working controller path, live desktop, cluster
   services and user-entered credential secrecy. Real effect and real
   controller acceptance are required before promoting from preview to default.

Current stage is source review only; all native activation remains gated.
