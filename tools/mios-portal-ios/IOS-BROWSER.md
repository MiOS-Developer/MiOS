<!-- AI-hint: Architecture, SSOT parity, Metal shader mapping, security invariants, and build/qualification plan for MiOS Portal on iPhone (task_3827).
     AI-related: tools/native/mios-gen/src/port/ios_themes.rs, tools/native/mios-gen/src/port/android_themes.rs, tools/mios-portal-ios/, usr/share/mios/mios.toml -->
# MiOS Portal on iPhone

Implements roadmap **`task_3827`** (*"Bring the native MiOS Portal browser to iPhone after Android qualification"*), bringing parity with the qualified Android `#3826` (`1b6bd2410` / `827f25b15`) browser to iOS 16+ using **SwiftUI + `WKWebView` + Metal** with zero third-party runtime dependencies.

## Architecture

| Layer | Path | Purpose |
| --- | --- | --- |
| SSOT Theme Generator | `mios-gen render-ios-portal-themes.py` | Resolves the palette and glass of `usr/share/mios/mios.toml` as `mios-gen render-android-portal-themes.py` does (a test compares every token of the two); emits `MiOSThemeTokensGenerated.swift`, Xcode `Assets.xcassets/*.colorset`, and opaque 1024x1024 `AppIcon-1024.png`. |
| Pure Core Package | `Package.swift`, `Sources/MiOSPortalCore/` | Foundation-only `MiOSPortalCore` library (`MiOSThemeTokens`, `MiOSGlassGeometry`, `MiOSGlassUniforms`, `PortalLayoutSpec`, `PortalUriPolicy`, `TabModel`, `PortalPreferences`) + `MiOSPortalCoreTests` runnable via `swift test` on Linux and macOS. |
| Metal Refractive Glass | `Sources/MiOSPortalApp/Shaders/MiOSHyprGlass.metal` | Exact 1:1 Metal Shading Language port of `MiOSHyprGlassShader.java` AGSL and desktop `hyprglass` (`mios` preset): two-pass separation (`paneBezelWidth` 1.0x base pane + `edgePassBezelWidth` 8pt narrow edge pass with `uEdgeGain`), `getBevelSDF`, `uRefractionFlow` edge-following refraction, dome lens distortion, R/G/B chromatic aberration, 17-tap Gaussian frost matching `glass_frost`, adaptive dim, vibrancy, film grain noise, bevel ring, fresnel (`0.15`), specular (`0.08`), bottom shadow (`0.06`), and hairline rim outline. |
| Hardened WebKit Host | `Sources/MiOSPortalApp/Web/PortalWebView.swift` | Native `WKWebView` wrapper with KVO title/progress/navigation observers, `PortalUriPolicy` enforcement on every action and response, strict TLS server-trust cancellation, popup containment, process-termination recovery, and throttled `0.25x` backdrop snapshots. Zero JS bridges, zero script evaluation. |
| Bottom-Dock Chrome | `Sources/MiOSPortalApp/Views/PortalRootView.swift`, `PortalSheets.swift` | Zero top bar, edge-to-edge webpage canvas, single `56pt` floating capsule dock (`edgeMarginPt = 8pt`, `insetPt = 6pt`, concentric `28pt` radius) with Back, Forward, Omnibox pill, Tabs badge, Tools (`MiOSAgentGlowRing`), and Settings. Four floating glass sheets animated with `panelTransitionMs = 220ms`. |
| Xcode Project Spec | `project.yml` | XcodeGen configuration targeting iOS 16.0+, bundle ID `io.mios.portal`, linking `MiOSPortalCore` locally with zero external packages. |

## SSOT Parity vs Android `#3826`

- **Colors**: All 39 semantic palette/glass/glow tokens + `iconBg` match Android `mios_theme_generated.xml` bit-for-bit across Day and Night themes.
- **Layout**: `dockHeightPt = 56`, `edgeMarginPt = 8`, `insetPt = 6`, `cornerRadiusPt = 28`, `cornerRadiusSmPt = 22`, `portalRadiusPt = 20`, `panelTransitionMs = 220`, `touchTargetPt = 44`, `agentGlowEnabled = true`, `agentGlowBloomPt = 0`, `agentGlowPausedAlphaPct = 45`.
- **Optics**: `frostSigmaPt = 1.4142`, `edgePass = 1`, `edgePassWidthPt = 8`, `refractionFlow = 0.6`, `refractionSpread = 0.85`, `lensDistortion = 0.8`, `chromaticAberration = 0.35`, `blurNoise = 0.01`, `blurVibrancy = 0.25`, `blurVibrancyDarkness = 0.08`, `blurContrast = 1.08`, `blurBrightness = 0.88`, `adaptiveDim = 0` (light) / `0.1` (dark), `tintAlpha = 0` (light) / `0.08` (dark).
- **Wire format**: `TabModel.serialize()` / `deserialize()` uses the identical `v1|nextId|activeId` format as Android `TabModel.java`.
- **Portal URL presets**: Default placeholder remains generic (`https://mios.your-tailnet.ts.net/`), matching commit `73604e0fd` and Android `strings.xml`. Settings offers `https://portal.taildd86d0.ts.net/` explicitly as a user-selectable preset chip.

## Security Invariants

- **Strict ATS (`Info.plist`)**: `NSAllowsArbitraryLoads = false`, `NSAllowsArbitraryLoadsInWebContent = false`, `NSAllowsLocalNetworking = false`, and no `NSExceptionDomains`.
- **Zero JS bridge / zero script injection**: No `WKUserContentController` script message handlers, no user scripts, no script evaluation calls.
- **Strict TLS**: `URLAuthenticationChallenge` server-trust challenges call `.cancelAuthenticationChallenge` — never trust overrides.
- **HTTPS-only & exact-origin enforcement**: `PortalUriPolicy` blocks cleartext HTTP, unsafe schemes (`javascript:`, `file:`, `content:`, `data:`, `blob:`, `intent:`, `mailto:`, `tel:`, etc.), protocol-relative URLs, backslashes, whitespace/control chars, invalid ports, and embedded userinfo credentials. Lookalike origins (port mismatch, punycode `xn--`, prefix/suffix/first-label spoofing, Levenshtein distance 1) display a warning badge.
- **No stored credentials**: `PortalPreferences` stores only Portal home URL, appearance mode, reduced-transparency toggle, bookmarks, history, and serialized tab metadata.

## Regenerating SSOT Outputs

From the repository root:

```sh
tools/lib/native.sh mios-gen render-ios-portal-themes.py --out tools/mios-portal-ios
tools/lib/native.sh mios-gen render-ios-portal-themes.py --out tools/mios-portal-ios --check
cargo test --manifest-path tools/native/Cargo.toml -p mios-gen ios_themes
cargo test --manifest-path src/mios-rs/Cargo.toml -p mios-tests phones
```

## Building on macOS (Xcode 15+ / iOS 16+)

1. Install Xcode 15+ (with iOS 16+ SDK/Simulator runtime) and [XcodeGen](https://github.com/yonaskolb/XcodeGen).
2. Run Pure Core tests:
   ```sh
   cd tools/mios-portal-ios
   swift test
   ```
3. Generate the `.xcodeproj` and build for iPhone Simulator:
   ```sh
   xcodegen generate
   xcodebuild -project MiOSPortal.xcodeproj -scheme MiOSPortal -destination 'platform=iOS Simulator,name=iPhone 15 Pro' build
   ```
4. Sign with your Apple Developer team in Xcode for physical iPhone deployment.

## Verification Status & Still Outstanding

- **Verified on Linux (`B550`)**: SSOT theme/asset/AppIcon generation and `--check` drift gate; cross-platform parity vs Android `mios-gen render-android-portal-themes.py` & `usr/share/mios/mios.toml`; Metal two-pass shader contract checks; static single-dock/zero-top-bar/no-hardcoded-hex checks; ATS & WebKit security invariants.
- **Still outstanding (requires macOS / Xcode / Swift toolchain / physical iPhone)**:
  - `swift test` execution of `MiOSPortalCoreTests` (`swift` CLI is not installed on B550).
  - `xcodegen generate` and `xcodebuild` compilation of `MiOSPortalApp` and `MiOSHyprGlass.metal` (Metal shader compiler requires macOS/Xcode).
  - iPhone Simulator and physical iPhone visual QA (Dynamic Island/cutout spacing, keyboard single-inset resize on web terminal/remote desktop, Day/Night & Solid glass fallback, Tailnet Portal login/logout, second-origin cookie isolation, invalid TLS cert, offline recovery, and lookalike origin badge).
