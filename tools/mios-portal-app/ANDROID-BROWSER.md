<!-- AI-hint: First Android MiOS Portal browser increment and Pixel 7 Pro acceptance plan.
     AI-related: tools/mios-portal-app/app/src/main/java/io/mios/portal/MainActivity.java, usr/share/mios/mios.toml, usr/lib/mios/ts/portal/app.ts, tests/portal-home/viewport.test.ts -->
# MiOS Portal on Android

This is the Android-first [mobile browser roadmap](../../TASKS.md#ws-portal). The iPhone browser follows Pixel qualification.

## First increment

A Pixel user should be able to open their private Portal, visit another HTTPS site in a second tab, and return to the original session without losing their place.

The Android app has a native [launcher](app/src/main/java/io/mios/portal/HomeLauncherActivity.java),
[tabbed browser](app/src/main/java/io/mios/portal/MainActivity.java), and a separately enabled
[MiOS input method](app/src/main/java/io/mios/portal/MiOSKeyboardService.java).
The launcher status island uses the supported [desktop.topbar] defaults and reserves space
for a centered camera cutout. Its Android notification and power controls open system settings;
it does not claim desktop-only session or telemetry capabilities.

The default dock projects [theme.shell].dock_pinned in order. Portal uses the shared MiOS mark,
Terminal opens the Android Linux Terminal if installed, MiOS AI opens the configured Portal's Chat
page, and the Files and Software seats adapt to the Android file manager and Manage apps.
The app drawer stays first and custom Android pins are preserved. Run
`tools/lib/native.sh mios-gen render-android-portal-themes.py --check --no-icons --out tools/mios-portal-app/app/src/main/res`
to verify the checked-in layout projection. An operator build may set `-PmiosMeshPortalUrl=https://portal.example/` for an optional
Mesh Portal preset; reference builds leave it empty. The original first-increment design follows.

## Launcher first frame

HOME draws its static theme before compiling or submitting private GPU wallpaper work.
The live renderer starts after the first draw and the foreground UI queue becomes idle; it
does not start, animate, or take its wallpaper snapshots without focus, while paused, or
with animation disabled. This reduces post-attach HOME work; Android process-start
timeouts before application attach are separate. Profile the launcher with
`MiOS_LauncherWallpaperInit` and `MiOS_LauncherWallpaperFrame`.

## Native living wallpaper

The browser composites the same bundled MiOS living wallpaper as the launcher behind the
signed-in Portal Home. It opts in only on the configured HTTPS origin and root route when
the hosted Home stylesheet advertises the native-backdrop contract and both page canvases
actually become transparent. Older hosted builds and ordinary HTTPS pages keep their own
background. Reduced transparency keeps the page opaque; disabling Android animations
keeps the native wallpaper still. API 32 and earlier use the built-in static aura.

The browser renders this layer independently of WebView, with no extra full-page bitmap
capture. It pauses animation during touch/scroll, camera preview and backgrounding. Use
the Android trace section `MiOS_BrowserWallpaper` alongside `MiOS_DockBackdropCrop` when
comparing scrolling on a device; wallpaper is intentionally still while the page is moving.

## Implementation plan

1. **Build the existing app first.** Keep the Android package `io.mios.portal`. Restore a verified Gradle wrapper and build an unchanged debug APK for comparison. Start with the platform WebView as the renderer and implement browser controls in the Android app. The current app declares no third-party runtime dependencies.
2. **Give users control of navigation.** Add an editable address field showing the committed origin, Home, Back, Forward, Reload/Stop and a touch-accessible tab switcher. Keep history per tab. Restore the selected tab across rotation and activity recreation. Show a recoverable loading error with Retry and Edit address.
3. **Keep Portal access explicit.** Let the user configure their HTTPS Portal home. Use the existing Portal login and logout. Validate the parsed scheme and exact origin on navigation and redirects. Treat other HTTPS sites as ordinary pages. Keep TLS checks and the manifest's cleartext restriction. Block unsafe schemes and unsolicited external-app launches. Add no JavaScript bridge, embedded credentials or token forwarding. See [Android URI validation](https://developer.android.com/privacy-and-security/risks/unsafe-uri-loading).
4. **Use the MiOS theme.** Generate day/night resources from [mios.toml](../../usr/share/mios/mios.toml) using `[colors]`, `[theme.palette.dark]`, `[theme.palette.light]` and `[theme.shell]`. Use the Portal [mark](../../usr/share/mios/portal/icon-512.png) and the name from `[desktop.portal.gecko]`. Reference `[desktop.portal.gecko.layout]` for desktop behavior. Keep the shared Portal [styles](../../usr/lib/mios/ts/portal/styles.ts) and [keyboard sizing](../../usr/lib/mios/ts/portal/app.ts) in the web layer. Count the keyboard inset once.

## Test path

The checkout pins Android Gradle Plugin 8.5.2, Gradle 8.7, compile/target SDK 34 and minimum SDK 24. Only the wrapper properties are tracked. Provision [JDK 17, SDK Platform 34 and Build Tools 34.0.0](https://developer.android.com/build/releases/agp-8-5-0-release-notes#compatibility) and resolve the build plugins before building the APK.

From the repository root, check the existing web layer independently.

```sh
node --experimental-strip-types --no-warnings --test tests/portal-home/viewport.test.ts
node --experimental-strip-types --no-warnings usr/lib/mios/ts/portal/bundle.ts --root "$PWD" --out usr/share/mios/portal/home.js --check
```

After restoring the wrapper, run `./gradlew :app:assembleDebug :app:lintDebug :app:testDebugUnitTest` in this folder. Add unit tests for URI handling and tab state. Add device tests for navigation, redirects and lifecycle restoration, then run `:app:connectedDebugAndroidTest` on the designated Pixel. Record actual test counts. A task with no test sources provides no coverage.

## Pixel 7 Pro acceptance

- Open HTTP and HTTPS intents in cold and warm sessions. Keep the user’s browser choice intact. Test the sign-in return from Android Terminal and verify that the VM and CLI stay alive. With the VM powered off, verify independent Portal browsing against a reachable server.

- Launch the Android APK on Android 17, record its SHA-256 and installed WebView provider, and verify both palettes, readable controls and cutout spacing.
- Reach the configured Portal over the private network. Test sign-in, a second HTTPS tab, independent history, close, return, logout and relaunch. Verify the other origin receives no Portal credentials.
- Exercise a web terminal and a remote desktop in both orientations. Show and hide the keyboard. The active content must resize above it, accept input and regain its previous size.
- Test offline recovery, an invalid certificate and a lookalike origin. Save redacted captures, test results and crash logs with the source revision. Track any unsupported flow explicitly.


## Android local media preview

Open **Tools → Camera and microphone**. The Portal dock stays visible. Start the camera and
microphone separately. First-time Android permission approval does not auto-start the device:
tap **Start** again. Changing lenses stops capture and requires a new Start. The mic level is
computed from in-memory mono samples; there is no recording, upload or WebView device grant.
Leaving the screen, using the browser navigation, losing foreground focus, or closing the
preview closes the camera and stops the local microphone. Real Preview and mic levels depend
on device permissions and system privacy controls.

This is local capture only. Screen sharing requires a separate per-session Android
[MediaProjection](https://developer.android.com/media/grow/media-projection) flow. Feeding a Linux
or Discord session also requires a separately approved receiver and data path; the existing
Guacamole microphone indicator does not expose the app-local mic or camera as a remote device.
