<!-- AI-hint: Documentation for the MiOS Portal Android app, a minimal native WebView wrapper that gives MiOS a standalone, chrome-less mobile front-end to the MiOS Portal (the dashboard + chat UI served by mios-agent-pipe at GET / over the tailnet). Covers why this wrapper exists in the whole-system context, and three build paths for the APK: Android Studio (signed APK), command-line Gradle, and Bubblewrap TWA from the portal PWA manifest — plus the no-build PWA install option.
     AI-related: mios-portal-app, mios-agent-pipe -->
# MiOS Portal — Android app

## Purpose

MiOS is an immutable, bootc/OCI-shaped Fedora workstation that is *also* a
local, self-hosted agentic AI operating system: the same image that ships the
GNOME desktop ships the inference lanes, the multi-agent **agent-pipe**
orchestrator, MiOS-Hermes, and the PostgreSQL+pgvector memory behind one
OpenAI-compatible endpoint. The **MiOS Portal** is that system's web front door —
a dashboard + chat UI **served by `mios-agent-pipe` itself** (`GET /`, with its
`/portal/*` data endpoints for stats, services, and the swarm view), reachable
over the box's Tailscale tailnet at `https://mios.your-tailnet.ts.net/`. Login
gates the portal UI; the `/v1`, `/a2a`, and `/health` surfaces stay open as
programmatic endpoints.

This subproject is the Portal's **mobile face**: a minimal native Android
**WebView wrapper** so the operator can drive the running MiOS box from a phone
as if the Portal were a standalone app — one full-screen Activity, no browser
chrome, links stay in-app, hardware Back navigates WebView history. It is the
"minimal Android webapp wrapper" — the offline-buildable APK option, for when a
native installable is preferable to a browser tab. It adds no MiOS-side state of
its own; it simply renders the Portal that the agent-pipe already serves.

> **Where this builds.** The build host needs the Android toolchain (JDK 17 +
> Android SDK). That toolchain is **NOT present in the MiOS VM** (it isn't part
> of the OS image), so the APK is built *here*, on a machine with Android Studio
> (which bundles the SDK + Gradle). The MiOS box only needs to be reachable over
> the tailnet so the WebView has something to load.

## Fullscreen Portal from Android Terminal

In the full mobile build, tap the **Portal** key at the right end of the MiOS keyboard’s top row while typing in Android Terminal. Portal fills the display. Use **Tools → Return to Terminal** to return directly, or use Back at the beginning of the tab’s history. Browser navigation and text entry remain in their respective apps.

The private browser activity uses Android’s translucent activity lifecycle with a solid page background. Terminal can remain visible to Android beneath it without showing its contents through the browser. This path needs no overlay or screen-capture permission. The keyboard sends no text or URL with the launch request. Home, Recents, screen lock and unrelated apps can still background Terminal. For split screen, start in the standalone MiOS Portal browser and select **Tools → Open Terminal beside Portal**.

For a private network Portal, **Tools → Tailscale at startup** opens the instructions and Android VPN settings. Verify the intended VPN in Android settings because another app may own an active tunnel.

## Build a signed APK (Android Studio — easiest)
1. **Android Studio → Open** → select this folder (`tools/mios-portal-app`).
   Let it sync (it provides Gradle + SDK; it will regenerate the gradle
   wrapper jar if missing).
2. Edit the target URL if your tailnet name differs:
   `app/src/main/res/values/strings.xml` → `portal_url`
   (default `https://mios.your-tailnet.ts.net/`).
3. **Build → Generate Signed Bundle / APK → APK** → create/select a keystore
   → **release** → finish. The signed `app-release.apk` is under
   `app/build/outputs/apk/release/`.
4. Sideload it on the phone (allow "install unknown apps"). Open it with
   **Tailscale connected + "Use Tailscale DNS" ON** (the WebView uses the
   system resolver, so the `.ts.net` name resolves — no Chrome DoH issue).

## Command line (if you have JDK 17 + Android SDK on PATH)
```bash
# one-time, if the wrapper jar is absent:
gradle wrapper --gradle-version 8.7
./gradlew assembleRelease            # unsigned -> app/build/outputs/apk/release/
# then sign with apksigner using your keystore.
```

## Optional mobile app-only Portal browser package

To build a standalone mobile browser APK without registering a HOME launcher
role, system keyboard IME, or launcher/wallpaper permissions, set
`-PmiosAppOnly=true`:

```bash
./gradlew -PmiosAppOnly=true assembleRelease
```

This package uses the distinct `io.mios.portal.app` application ID (preserving
the default `io.mios.portal` MiOS Home + Portal package and the
`io.mios.portal.tv` TV package). It removes `HomeLauncherActivity`,
`MiOSKeyboardService`, `QUERY_ALL_PACKAGES`, and `SET_WALLPAPER`, keeps a
single standard mobile `LAUNCHER` entry for `MainActivity`, and hides the
`MiOS Home` launcher action in Tools. `-PmiosAppOnly=true` and
`-PmiosTvBrowser=true` are mutually exclusive. Use the ordinary release signing
flow before device installation.

## Optional browser-only Android TV package

To build a separate browser app for a TV, set `-PmiosTvBrowser=true`:

```bash
./gradlew -PmiosTvBrowser=true assembleRelease
```

This package is `io.mios.portal.tv`, has a Leanback launcher entry and does not
register a HOME activity. The existing MiOS Keyboard remains an optional
system input method; the mobile build is unchanged.
It uses the normal Portal browser, keeps system navigation, and exposes the
focus state of its native controls for remote navigation. Use the ordinary
release signing flow before device installation. A manifest and compile test
alone do not prove full TV usability; verify D-pad navigation, input, Back,
HTTPS Portal access, stock Home return and the TV's current firmware on-device.
Keep Google TV Home. To try the keyboard, enable MiOS Keyboard under
Settings → System → Keyboard → Manage keyboards, then choose it using the
Android input-method picker. The system default keyboard remains available.
TV remote D-pad moves between visible MiOS keys; Center commits the selected
key, and Back is left to Android. No automatic keyboard switch is performed.

## Alternative — Bubblewrap (TWA from the PWA, uses the manifest)
`node`/`npm` are present in the MiOS VM. With a build host that has internet
once (Bubblewrap fetches JDK + Android SDK on first run):
```bash
npx @bubblewrap/cli init --manifest https://mios.your-tailnet.ts.net/portal/manifest.webmanifest
npx @bubblewrap/cli build
```
This produces a Trusted Web Activity APK from the Portal's web manifest (served
by the agent-pipe at `/portal/manifest.webmanifest`). A TWA additionally needs
`/.well-known/assetlinks.json` with the signing fingerprint for full
URL-bar-less mode; the WebView wrapper above needs none.

## Easiest of all — no APK
The Portal is an installable PWA: open it in Chrome → **Install** button (top
bar) or **⋮ → Add to Home Screen** → standalone chrome-less app. No build. Same
URL, same Tailscale-DNS requirement as above — this is the zero-toolchain way to
get a home-screen icon for the running MiOS box.
