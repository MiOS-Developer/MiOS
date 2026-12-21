<!-- AI-hint: Entry documentation for the native iPhone / iOS MiOS Portal browser project (SwiftUI + WKWebView + Metal).
     AI-related: tools/mios-portal-ios/IOS-BROWSER.md, tools/render-ios-portal-themes.py, tests/test-ios-portal-themes.py -->
# MiOS Portal — iPhone (iOS) App

Native SwiftUI + `WKWebView` + Metal browser for the MiOS Portal (`task_3827`), mirroring the qualified Android MiOS Portal browser (`tools/mios-portal-app/`) with zero third-party runtime dependencies and full SSOT theme/glass parity from `usr/share/mios/mios.toml`.

See [IOS-BROWSER.md](IOS-BROWSER.md) for architecture, SSOT parity matrix, Metal two-pass shader mapping, ATS/WebKit security invariants, macOS XcodeGen build commands, and remaining device qualification steps.

## Quick Verification (Linux / macOS)

```sh
python3 tools/render-ios-portal-themes.py --out tools/mios-portal-ios --check
python3 -m unittest tests/test-ios-portal-themes.py -v
```

On macOS with Swift 5.9+ and XcodeGen:

```sh
cd tools/mios-portal-ios
swift test
xcodegen generate
```
