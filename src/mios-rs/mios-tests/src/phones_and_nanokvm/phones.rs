// AI-hint: Tests of the Android and iOS Portal apps, the ARM phone Blade, the Android USB tether and the NanoKVM capture modes.
// AI-related: tools/mios-portal-app/, tools/mios-portal-app/mios-apk-sign-verify.sh, tools/mios-portal-ios/, usr/share/mios/arm-blade/, usr/libexec/mios/mios-tether-android, usr/share/mios/mios.toml
use crate::support::*;
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    fs,
    os::unix::fs::symlink,
};

const ANDROID: &str = "tools/mios-portal-app/app/";
const IOS: &str = "tools/mios-portal-ios/";
const ARM: &str = "usr/share/mios/arm-blade/";
const PROFILE: &str = "etc/profile.d/50-mios.sh";
const UDEV: &str = "usr/lib/udev/rules.d/99-mios-ncm.rules";

fn android(path: &str) -> &'static str {
    text(&format!("{ANDROID}src/{path}"))
}
fn java(class: &str) -> &'static str {
    android(&format!("main/java/io/mios/portal/{class}.java"))
}
fn ios(path: &str) -> &'static str {
    text(&format!("{IOS}Sources/{path}"))
}

/// The body of the Java method that starts with this.
fn method<'a>(source: &'a str, start: &str) -> &'a str {
    let from = source
        .find(start)
        .unwrap_or_else(|| panic!("no method {start}"));
    let body = &source[from + source[from..].find('{').unwrap() + 1..];
    let mut depth = 1;
    let end = body.find(|c| {
        depth += i32::from(c == '{') - i32::from(c == '}');
        depth == 0
    });
    &body[..end.unwrap_or_else(|| panic!("{start} does not end"))]
}
/// Fails unless these texts are there in this order.
fn ordered(whole: &str, wanted: &[&str]) -> Check {
    let mut rest = whole;
    for text in wanted {
        let (_, after) = rest
            .split_once(text)
            .ok_or_else(|| format!("missing, or too early: {text}"))?;
        rest = after;
    }
    Ok(())
}

/// The text from one marker up to the next.
fn between<'a>(whole: &'a str, from: &str, to: &str) -> &'a str {
    let rest = &whole[whole.find(from).unwrap_or_else(|| panic!("no {from}"))..];
    &rest[..rest.find(to).unwrap_or_else(|| panic!("no {to}"))]
}

type Element = HashMap<String, String>;
/// Every TAG element's attributes, comments left out.
fn elements(xml: &str, tag: &str) -> Vec<Element> {
    let xml = Regex::new("(?s)<!--.*?-->").unwrap().replace_all(xml, "");
    let element = Regex::new(&format!(r#"<{tag}((?:\s+[\w:]+="[^"]*")*)\s*/?>"#)).unwrap();
    let attribute = Regex::new(r#"([\w:]+)="([^"]*)""#).unwrap();
    let read = |found: regex::Captures| {
        let pairs = attribute.captures_iter(found.get(1).unwrap().as_str());
        pairs.map(|a| (a[1].into(), a[2].into())).collect()
    };
    element.captures_iter(&xml).map(read).collect()
}
fn names(found: &[Element]) -> Vec<&str> {
    found.iter().map(|e| &*e["android:name"]).collect()
}

/// A command on the tether link, with a handset of this USB id on interface usb7.
/// For adb, a handset's serial number is also its USB state.
fn tether(args: &[&str], handset: Option<&str>) -> Result<Done, Box<dyn std::error::Error>> {
    let sys = tempfile::tempdir()?;
    let net = sys.path().join("class/net");
    fs::create_dir_all(&net)?;
    if let Some((vendor, product)) = handset.and_then(|id| id.split_once(':')) {
        let device = sys.path().join("devices/usb1/1-1");
        let link = device.join("1-1:1.0/net/usb7");
        fs::create_dir_all(&link)?;
        write(&device.join("idVendor"), &format!("{vendor}\n"));
        write(&device.join("idProduct"), &format!("{product}\n"));
        symlink(&link, net.join("usb7"))?;
        symlink(device.join("1-1:1.0"), link.join("device"))?;
    }
    let adb = "[ $2 != gone ] && printf 'Pixel 7 Pro\n%s\n%s\n' $2 $2\n";
    write(&sys.path().join("adb"), adb);
    let adb = format!("sh {}", sys.path().join("adb").display());
    run("bash")
        .args(["usr/libexec/mios/mios-tether-android"])
        .args(args)
        .env("MIOS_TOML", repo().join("usr/share/mios/mios.toml"))
        .env("MIOS_IP", "echo")
        .env("MIOS_ADB", adb)
        .env("MIOS_SYSFS", sys.path())
        .done()
}
fn tether_setting(key: &str) -> &'static str {
    setting(&["edge", "android_tether", key]).as_str().unwrap()
}
fn tether_ids(key: &str) -> Vec<&'static str> {
    let ids = setting(&["edge", "android_tether", key])
        .as_array()
        .unwrap();
    ids.iter().map(|id| id.as_str().unwrap()).collect()
}

/// The detailed timings of an EDID and its CEA block, as (width, height, Hz).
fn display_modes(edid: &[u8]) -> Vec<(usize, usize, usize)> {
    let base = (54..126).step_by(18);
    let extra = match edid.get(128..131) {
        Some([2, _, first]) if *first >= 4 => 128 + usize::from(*first)..238,
        _ => 0..0,
    };
    let timings = base.chain(extra.step_by(18)).map(|at| &edid[at..at + 18]);
    let sizes = timings.filter(|t| t[..2] != [0, 0]).map(|t| {
        let n = |low: usize, high: usize, shift: u32| {
            usize::from(t[low]) | (usize::from(t[high]) << shift & 0xf00)
        };
        let clock = 10_000 * (usize::from(t[0]) + 256 * usize::from(t[1]));
        let (wide, tall) = (n(2, 4, 4), n(5, 7, 4));
        let total = (wide + n(3, 4, 8)) * (tall + n(6, 7, 8));
        (wide, tall, (clock + total / 2) / total)
    });
    sizes.collect()
}

const CASES: &[Case] = &[
    (
        "the Android app is a home screen with an opt-in keyboard",
        || {
            let manifest = android("main/AndroidManifest.xml");
            let categories = elements(manifest, "category");
            assert!(names(&categories).contains(&"android.intent.category.HOME"));
            let screens = elements(manifest, "activity");
            assert!(names(&screens).contains(&".HomeLauncherActivity"));
            let services = elements(manifest, "service");
            assert_eq!(names(&services), [".MiOSKeyboardService"]);
            let guard = "android.permission.BIND_INPUT_METHOD";
            assert_eq!(services[0]["android:permission"], guard);
            let keyboard = elements(android("main/res/xml/mios_method.xml"), "input-method");
            assert_eq!(keyboard[0]["android:isDefault"], "false");
            Ok(())
        },
    ),
    (
        "a home screen that starts cold tells its late Portal panel it is in front",
        || {
            let shown = |home: &str| -> Check {
                // The panel is made at the first drawn frame, which comes after onResume.
                ordered(
                    method(home, "private void attachPortalPanel()"),
                    &[
                        "if (portalPanel != null || root == null) return;",
                        "portalPanel = new LauncherPortalPanel(",
                        "portalPanel.setHostResumed(resumed);",
                        "root.addView(portalPanel, matchParent());",
                    ],
                )
            };
            let home = java("HomeLauncherActivity");
            shown(home)?;
            assert!(shown(&home.replace("portalPanel.setHostResumed(resumed);", "")).is_err());

            let create = method(home, "protected void onCreate(");
            has(
                create,
                &["if (resumed && !isDestroyed()) activateLauncher();"],
            )?;
            lacks(create, &["new LauncherPortalPanel"])?;
            has(
                method(home, "private void activateLauncher()"),
                &["attachPortalPanel();"],
            )?;
            let resume = method(home, "protected void onResume()");
            ordered(
                resume,
                &[
                    "resumed = true;",
                    "if (firstFrameDrawn) activateLauncher();",
                ],
            )?;
            has(
                resume,
                &["if (portalPanel != null) portalPanel.setHostResumed(true);"],
            )?;
            let pause = "if (portalPanel != null) portalPanel.setHostResumed(false);";
            has(
                method(home, "protected void onPause()"),
                &["resumed = false;", pause],
            )
        },
    ),
    (
        "the first swipe loads the Portal, and only while its panel can be seen",
        || {
            let (home, panel) = (java("HomeLauncherActivity"), java("LauncherPortalPanel"));
            has(
                method(home, "public boolean dispatchTouchEvent("),
                &["else launchPortalBrowser();"],
            )?;
            has(
                method(home, "private void launchPortalBrowser()"),
                &["portalPanel.showPanel();"],
            )?;
            has(method(panel, "void showPanel()"), &["scheduleContent();"])?;
            has(
                method(panel, "private void ensureContent()"),
                &["if (!open || !hostResumed) return;"],
            )?;
            let deadline =
                "navigation.shouldArmDeadline(open, hostResumed, state == State.LOADING)";
            has(
                method(panel, "private boolean hasVisiblePendingLoad()"),
                &[deadline],
            )
        },
    ),
    (
        "the TV app drops the home screen and keeps the keyboard",
        || {
            let tv = android("tv/AndroidManifest.xml");
            let screens = elements(tv, "activity");
            let gone = [".HomeLauncherActivity", ".TerminalPortalActivity"];
            assert_eq!(names(&screens), gone);
            assert!(screens.iter().all(|s| s["tools:node"] == "remove"));
            assert!(elements(tv, "service").is_empty());
            let alias = &elements(tv, "activity-alias")[0];
            assert_eq!(alias["tools:node"], "replace");
            assert_eq!(alias["android:targetActivity"], ".MainActivity");
            let categories = elements(
                between(tv, "<activity-alias", "</activity-alias>"),
                "category",
            );
            assert_eq!(
                names(&categories),
                ["android.intent.category.LEANBACK_LAUNCHER"]
            );
            assert_eq!(
                elements(tv, "category").len(),
                1,
                "a role outside the alias"
            );
            let features = elements(tv, "uses-feature");
            for feature in ["android.hardware.touchscreen", "android.software.leanback"] {
                let found = features.iter().find(|f| f["android:name"] == feature);
                assert_eq!(found.unwrap()["android:required"], "false", "{feature}");
            }
            let banner = &elements(tv, "application")[0]["android:banner"];
            assert_eq!(banner, "@drawable/mios_portal_tv_banner");
            let mut removed = elements(tv, "uses-permission");
            removed.retain(|p| p.get("tools:node").is_some_and(|node| node == "remove"));
            let mut removed = names(&removed);
            removed.sort_unstable();
            let want = [
                "android.permission.QUERY_ALL_PACKAGES",
                "android.permission.SET_WALLPAPER",
            ];
            assert_eq!(removed, want);
            Ok(())
        },
    ),
    ("the TV app is opt-in and has its own package name", || {
        has(
            text(&format!("{ANDROID}build.gradle")),
            &[
                "gradleProperty('miosTvBrowser')",
                "getOrElse(false)",
                r#"applicationId(tvBrowser ? "io.mios.portal.tv" : "io.mios.portal")"#,
                r#"sourceSets.release.manifest.srcFile "src/tv/AndroidManifest.xml""#,
                r#"sourceSets.debug.manifest.srcFile "src/tv/AndroidManifest.xml""#,
            ],
        )
    }),
    (
        "the browser-only app is no home screen and no keyboard, and has one icon",
        || {
            let only = android("appOnly/AndroidManifest.xml");
            for (tag, gone) in [
                (
                    "activity",
                    &[".HomeLauncherActivity", ".TerminalPortalActivity"][..],
                ),
                ("service", &[".MiOSKeyboardService"]),
                (
                    "uses-permission",
                    &[
                        "android.permission.QUERY_ALL_PACKAGES",
                        "android.permission.SET_WALLPAPER",
                    ],
                ),
                ("activity-alias", &[]),
                ("category", &[]),
            ] {
                let mut found = elements(only, tag);
                found.sort_by_key(|e| e["android:name"].clone());
                assert_eq!(names(&found), gone, "{tag}");
                assert!(found.iter().all(|e| e["tools:node"] == "remove"), "{tag}");
            }
            // The one icon left is the browser's own.
            let main = android("main/AndroidManifest.xml");
            let alias = between(main, "<activity-alias", "</activity-alias>");
            let about = &elements(alias, "activity-alias")[0];
            assert_eq!(about["android:name"], ".PortalBrowserLauncher");
            assert_eq!(about["android:targetActivity"], ".MainActivity");
            let categories = elements(alias, "category");
            assert_eq!(names(&categories), ["android.intent.category.LAUNCHER"]);
            has(
                java("MainActivity"),
                &[
                    "if (BuildConfig.MIOS_APP_ONLY) return;",
                    "if (BuildConfig.MIOS_APP_ONLY) toolsLauncherBtn.setVisibility(View.GONE);",
                ],
            )?;
            let focus = method(
                java("MainActivity"),
                "private void styleTvFocus(View control)",
            );
            lacks(focus, &["MIOS_APP_ONLY"])?;
            // The device test asks Android itself for these roles.
            has(
                android("androidTest/java/io/mios/portal/AppOnlyBrowserInstrumentedTest.java"),
                &[
                    "assumeTrue(BuildConfig.MIOS_APP_ONLY);",
                    "assertFalse(BuildConfig.MIOS_TV_BROWSER);",
                    "assertEquals(\"io.mios.portal.app\", pkg);",
                    "Intent.CATEGORY_HOME",
                    "Intent.CATEGORY_LEANBACK_LAUNCHER",
                    "Intent.CATEGORY_LAUNCHER",
                    "\"android.view.InputMethod\"",
                    "R.string.action_mios_home",
                ],
            )
        },
    ),
    (
        "the browser-only app is opt-in, never a TV app, and has the same version",
        || {
            let gradle = text(&format!("{ANDROID}build.gradle"));
            has(
                gradle,
                &[
                    "def appOnly = providers.gradleProperty('miosAppOnly').map { it == 'true' }.getOrElse(false)",
                    r#"applicationId "io.mios.portal.app""#,
                    r#"buildConfigField "boolean", "MIOS_APP_ONLY", appOnly.toString()"#,
                    r#"sourceSets.debug.manifest.srcFile "src/appOnly/AndroidManifest.xml""#,
                    r#"sourceSets.release.manifest.srcFile "src/appOnly/AndroidManifest.xml""#,
                ],
            )?;
            ordered(gradle, &["if (tvBrowser && appOnly)", "GradleException"])?;
            let versions = Regex::new(r#"\bversion(?:Code (\d+)|Name "(\d+\.\d+\.\d+)")\s"#)?;
            let found: Vec<_> = versions.captures_iter(gradle).collect();
            assert_eq!(found.len(), 2, "one version for every package");
            assert!(found[0][1].parse::<u32>()? >= 29);
            assert!(found[1].get(2).is_some());
            Ok(())
        },
    ),
    (
        "an app is installed only with the expected signature",
        || {
            let expected = "5147809e56e2824a000000000000000000000000000000000000000000000001";
            let written = "51:47:80:9E:56:E2:82:4A".to_owned() + &expected[16..];
            let other = expected.replace('1', "2");
            let verify = &["--verify-only"][..];
            let [hook, lazy] = ["@/hook", "true"].map(|hook| ["--signer-hook", hook]);
            let on = &["--adb-serial", "TEST:5555"][..];
            // (target, expected signature, the one found, arguments, install arguments) -> (exit code, what it says, installed)
            for (target, want, signer, how, on, code, says, installed) in [
                (
                    "pixel",
                    &*written,
                    expected,
                    &hook[..],
                    on,
                    0,
                    "state=verified target=pixel apk=@/out.apk sha256=",
                    true,
                ),
                (
                    "tv",
                    expected,
                    &*other,
                    verify,
                    on,
                    2,
                    "FAIL-CLOSED signer mismatch",
                    false,
                ),
                ("tv", expected, "", verify, on, 2, "got=none", false),
                (
                    "tv",
                    expected,
                    expected,
                    &lazy,
                    on,
                    3,
                    "did not produce",
                    false,
                ),
                (
                    "tv",
                    expected,
                    expected,
                    verify,
                    &[],
                    64,
                    "--adb-serial is",
                    false,
                ),
                (
                    "tv",
                    expected,
                    expected,
                    &[],
                    on,
                    64,
                    "--signer-hook is",
                    false,
                ),
                (
                    "tv",
                    "not-a-sha",
                    expected,
                    verify,
                    on,
                    64,
                    "SHA-256",
                    false,
                ),
                (
                    "car",
                    expected,
                    expected,
                    verify,
                    on,
                    64,
                    "pixel or tv",
                    false,
                ),
            ] {
                let dir = tempfile::tempdir()?;
                let at = |text: &str| text.replace('@', &dir.path().display().to_string());
                write(&dir.path().join("in.apk"), "PK");
                stand_in(dir.path(), "hook", "#!/bin/sh\ncp \"$2\" \"$3\"\n");
                let digest = format!("echo 'Signer #1 certificate SHA-256 digest: {signer}'");
                stand_in(dir.path(), "signer", &format!("#!/bin/sh\n{digest}\n"));
                let adb = at("#!/bin/sh\necho \"$*\" >>@/log\n");
                stand_in(dir.path(), "adb", &adb);
                let done = run("bash")
                    .args(["tools/mios-portal-app/mios-apk-sign-verify.sh"])
                    .args(["--target", target, "--expected-sha256", want, "--install"])
                    .args(["--apk", "@/in.apk", "--out", "@/out.apk"].map(at))
                    .args(how.iter().chain(on).map(|arg| at(arg)))
                    .env("MIOS_APKSIGNER", at("@/signer"))
                    .env("MIOS_ADB", at("@/adb"))
                    .done()?;
                let all = done.out + &done.err;
                assert_eq!(done.code, code, "{all}");
                has(&all, &[&at(says)])?;
                let log = fs::read_to_string(dir.path().join("log")).unwrap_or_default();
                let wanted = match installed {
                    true => at("-s TEST:5555 install -r @/out.apk\n"),
                    false => String::new(),
                };
                assert_eq!(log, wanted, "{all}");
            }
            Ok(())
        },
    ),
    (
        "a TV remote drives the keyboard and the browser, and Back stays Back",
        || {
            has(
                java("MiOSKeyboardService"),
                &[
                    "BuildConfig.MIOS_TV_BROWSER && isInputViewShown()",
                    "return super.onKeyDown(keyCode, event)",
                ],
            )?;
            let view = java("MiOSKeyboardView");
            has(
                view,
                &[
                    "if (repeat == 0) fire(",
                    "MiOSKeyboardNavigation.closest(center, centers)",
                ],
            )?;
            let keys = between(
                view,
                "static boolean isRemoteNavigationKey(int code)",
                "boolean handleRemoteKeyDown",
            );
            lacks(keys, &["KEYCODE_BACK"])?;
            has(
                java("MainActivity"),
                &[
                    "Intent.CATEGORY_LEANBACK_LAUNCHER",
                    "if (BuildConfig.MIOS_TV_BROWSER) toolsLauncherBtn.setVisibility(View.GONE)",
                    "if (BuildConfig.MIOS_TV_BROWSER) return;",
                    "styleTvFocus(omniboxPill);",
                    "styleTvFocus(btn);",
                ],
            )?;
            let focus = elements(android("main/res/drawable/mios_tv_focus.xml"), "item");
            assert_eq!(focus[0]["android:state_focused"], "true");
            Ok(())
        },
    ),
    (
        "the Android launcher and browser draw their first frame before heavy work",
        || {
            let start = |class| {
                between(
                    java(class),
                    "protected void onCreate(",
                    "protected void onResume(",
                )
            };
            lacks(
                start("HomeLauncherActivity"),
                &[
                    "rebuildDockPinnedApps();",
                    "new LauncherPortalPanel",
                    "scheduleBackdropCapture(",
                ],
            )?;
            has(java("HomeLauncherActivity"), &["attachPortalPanel();"])?;
            lacks(start("MainActivity"), &["scheduleBackdropCapture("])?;
            has(
                java("MainActivity"),
                &[
                    "if (!firstFrameDrawn || !resumed",
                    "Choreographer.getInstance().postFrameCallback",
                ],
            )
        },
    ),
    ("the iOS app icon is an opaque 1024 pixel square", || {
        let set = format!("{IOS}Resources/Assets.xcassets/AppIcon.appiconset/");
        let png = fs::read(repo().join(&set).join("AppIcon-1024.png"))?;
        // Width, height, 8 bits, colour type 2: RGB without alpha.
        assert_eq!(png[12..26], *b"IHDR\0\0\x04\0\0\0\x04\0\x08\x02");
        let contents: serde_json::Value = serde_json::from_str(text(&(set + "Contents.json")))?;
        let image = &contents["images"][0];
        assert_eq!([&image["size"], &image["platform"]], ["1024x1024", "ios"]);
        Ok(())
    }),
    ("iOS colours come only from the generated tokens", || {
        let colour = Regex::new(r"(#|0x)[0-9a-fA-F]{6,8}\b")?;
        let swift = files(&format!(r"^{IOS}.*\.swift$"));
        assert!(swift.iter().any(|path| path.contains("/Generated/")));
        for path in swift.iter().filter(|path| !path.contains("/Generated/")) {
            if let Some(found) = colour.find(text(path)) {
                return Err(format!("{path}: {}", found.as_str()).into());
            }
        }
        Ok(())
    }),
    (
        "iOS has one bottom dock, no top bar and no third-party code",
        || {
            let layout = ios("MiOSPortalCore/PortalLayoutSpec.swift");
            has(
                layout,
                &["hasTopBar: Bool = false", "singleBottomDock: Bool = true"],
            )?;
            let root = ios("MiOSPortalApp/Views/PortalRootView.swift");
            lacks(
                root,
                &[
                    "topBar",
                    "NavigationStack",
                    "NavigationView",
                    ".navigationTitle",
                    "dockAddressRow",
                    "dockNavRow",
                ],
            )?;
            has(
                root,
                &[
                    "tokens.dockHeightPt",
                    "tokens.edgeMarginPt",
                    "tokens.insetPt",
                    "MiOSGlassGeometry.dockCapsuleRadius(heightPt: tokens.dockHeightPt)",
                    "MiOSAgentGlowRing",
                ],
            )?;
            has(
                ios("MiOSPortalApp/Views/PortalSheets.swift"),
                &[
                    "PortalLayoutSpec.panelTransitionSeconds",
                    "PortalLayoutSpec.presetPortalURLs",
                    "OmniboxSheet",
                    "TabsSheet",
                    "ToolsSheet",
                    "SettingsSheet",
                ],
            )?;
            lacks(text(&format!("{IOS}Package.swift")), &[".package("])?;
            lacks(text(&format!("{IOS}project.yml")), &["url:"])
        },
    ),
    (
        "the iOS glass shader takes the desktop's two passes and uniforms",
        || {
            let metal = ios("MiOSPortalApp/Shaders/MiOSHyprGlass.metal");
            let uniforms = [
                "uEdgePassWidth",
                "uRefractionFlow",
                "uAdaptiveDim",
                "uNoise",
                "uContrast",
                "uBrightness",
                "uVibrancy",
                "uVibrancyDarkness",
                "uTintAlpha",
                "uEdgeGain",
                "uFrostRadius",
            ];
            has(metal, &uniforms)?;
            has(ios("MiOSPortalApp/Glass/MiOSGlassSurface.swift"), &uniforms)?;
            let passes = [
                "getBevelSDF",
                "sampleFrost",
                "paneBezelWidth",
                "edgePassBezelWidth",
            ];
            has(metal, &passes)?;
            has(metal, &["0.15", "0.08", "0.06"])?;
            lacks(metal, &["0.96", "* 0.32", "* 0.22", "* 0.09"])?;
            let packed: String = metal.split_whitespace().collect();
            has(
                &packed,
                &["min(u.uBevelSize,(u.uBevelSize/max(28.0*u.uDensity"],
            )?;
            let swift = ios("MiOSPortalCore/MiOSGlassUniforms.swift");
            has(
                swift,
                &[
                    "edgePassWidth",
                    "refractionFlow",
                    "adaptiveDim",
                    "vibrancyDarkness",
                ],
            )?;
            let packed: String = swift.split_whitespace().collect();
            lacks(
                &packed,
                &["frostSigmaPx*safeDensity*4", "frostSigmaPx*safeDensity*6"],
            )
        },
    ),
    (
        "iOS allows no plain http, script bridge or untrusted certificate",
        || {
            let plist: String = ios("MiOSPortalApp/Info.plist").split_whitespace().collect();
            let transport = between(&plist, "<key>NSAppTransportSecurity</key>", "</dict>");
            let off = [
                "ArbitraryLoads",
                "ArbitraryLoadsInWebContent",
                "LocalNetworking",
            ];
            for key in off.map(|key| format!("<key>NSAllows{key}</key><false/>")) {
                has(transport, &[&key])?;
            }
            lacks(&plist, &["NSExceptionDomains"])?;
            let swift = files(&format!(r"^{IOS}Sources/.*\.swift$"));
            assert!(!swift.is_empty());
            for path in swift {
                let unsafe_parts = [
                    "WKScriptMessageHandler",
                    "addScriptMessageHandler",
                    "evaluateJavaScript",
                    ".useCredential",
                    "URLCredential(trust:",
                    "NSAllowsArbitraryLoads",
                    "http://",
                ];
                lacks(text(path), &unsafe_parts).map_err(|e| format!("{path}: {e}"))?;
            }
            has(
                ios("MiOSPortalApp/Web/PortalWebView.swift"),
                &[
                    "javaScriptCanOpenWindowsAutomatically = false",
                    "allowsLinkPreview = false",
                    "allowsPictureInPictureMediaPlayback = true",
                    "cancelAuthenticationChallenge",
                    "PortalUriPolicy.evaluate",
                    "webViewWebContentProcessDidTerminate",
                ],
            )
        },
    ),
    (
        "both phone browsers keep the same secrets out of their history",
        || {
            let core = |file: &str| ios(&format!("MiOSPortalCore/{file}.swift"));
            let quoted = Regex::new(r#""([^"]+)""#)?;
            let keys = |list: &'static str| -> Vec<&str> {
                let found = quoted.captures_iter(list);
                found.map(|key| key.get(1).unwrap().as_str()).collect()
            };
            let (android, swift) = (java("PortalUriPolicy"), core("PortalUriPolicy"));
            let secrets = keys(between(android, "SENSITIVE_PARAMS =", ")));"));
            let ios = keys(between(swift, "sensitiveParams: Set<String> = [", "]\n"));
            assert_eq!(secrets, ios);
            assert!(secrets.len() >= 25);
            assert_eq!(secrets.iter().collect::<HashSet<_>>().len(), secrets.len());
            for key in
                "access_token id_token refresh_token code state authorization api_key".split(' ')
            {
                assert!(secrets.contains(&key), "{key}");
            }
            // Cleaned when a page is stored and when an older history is read back.
            let clean = "PortalUriPolicy.redactSensitiveParams(";
            for prefs in [java("PortalPreferences"), core("PortalPreferences")] {
                assert!(prefs.matches(clean).count() >= 2);
            }
            has(java("MainActivity"), &[&format!("{clean}item.getUrl())")])?;
            // A web app's own address follows the #, with a query of its own.
            has(android, &["fragment.indexOf('?')"])?;
            has(
                swift,
                &["fragment.firstIndex(of: \"?\")", "func resolveDefaultHome("],
            )
        },
    ),
    (
        "the phone Blade's sshd suits the phone clients and lets root in from the tailnet only",
        || {
            let config = text(&format!("{ARM}01-mios-arm-blade.conf"));
            let (all, tailnet) = config
                .split_once("Match Address ")
                .ok_or("no Match Address")?;
            let values = |part: &'static str, key: &str| -> Vec<&str> {
                let lines = part.lines().filter_map(|l| l.trim().split_once(' '));
                lines.filter(|l| l.0 == key).map(|l| l.1.trim()).collect()
            };
            for (key, want) in [
                ("UsePAM", "no"),
                ("GSSAPIAuthentication", "no"),
                ("StrictModes", "no"),
                ("UseDNS", "no"),
                ("Subsystem", "sftp internal-sftp"),
                ("PermitRootLogin", "prohibit-password"),
            ] {
                assert_eq!(values(all, key), [want], "{key}");
            }
            let from = "100.64.0.0/10,fd7a:115c:a1e0::/48,127.0.0.1,::1";
            assert_eq!(tailnet.lines().next(), Some(from));
            assert_eq!(values(tailnet, "PermitRootLogin"), ["yes"]);
            let exchanges = values(config, "KexAlgorithms");
            assert_eq!(exchanges.len(), 1);
            lacks(&exchanges[0].to_lowercase(), &["mlkem", "sntrup"])?;
            let wanted = [
                "curve25519-sha256",
                "ecdh-sha2-nistp256",
                "diffie-hellman-group14-sha256",
            ];
            has(exchanges[0], &wanted)?;
            // In the vendor directory it would weaken every x86 machine.
            assert!(!repo()
                .join("usr/lib/ssh/sshd_config.d/01-mios-arm-blade.conf")
                .exists());
            Ok(())
        },
    ),
    (
        "the phone Blade's files parse and name no cloud or tailnet address",
        || {
            let cloud = Regex::new(
                r"(?i)api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis\.com|openrouter\.ai",
            )?;
            let host = Regex::new(r"\b100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d+\.\d+\b(/\d+)?")?;
            for name in [
                "01-mios-arm-blade.conf",
                "mios-arm-services",
                "mios-proot-ps",
            ] {
                let file = text(&format!("{ARM}{name}"));
                assert!(!cloud.is_match(file), "{name}");
                for found in host.captures_iter(file) {
                    let range = found.get(2).map_or("", |m| m.as_str());
                    assert!(
                        ["/10", "/16", "/24"].contains(&range),
                        "{name}: {}",
                        &found[0]
                    );
                }
            }
            for script in [
                &*format!("{ARM}mios-arm-services"),
                &format!("{ARM}mios-proot-ps"),
                PROFILE,
            ] {
                run("bash").args(["-n", script]).ok()?;
            }
            Ok(())
        },
    ),
    (
        "the phone Blade's agent-pipe is the Rust program or none",
        || {
            let dir = tempfile::tempdir()?;
            let at = dir.path().display();
            // Its folders are in the fixture, and no sshd is started.
            let script = text(&format!("{ARM}mios-arm-services"))
                .replace("/usr/sbin/sshd", "true")
                .replace(" /run/", &format!(" {at}/run/"))
                .replace(":-/run/", &format!(":-{at}/run/"))
                .replace(" /var/", &format!(" {at}/var/"))
                .replace(":-/var/", &format!(":-{at}/var/"));
            let start = |relay: &std::path::Path| {
                run("bash")
                    .args(["-c", &script, "mios-arm-services", "start"])
                    .env("MIOS_ARM_AGENT_RELAY", relay)
                    .env("MIOS_ARM_ENV_FILE", "/nonexistent")
                    .env("MIOS_ARM_SSHD_PIDFILE", dir.path().join("sshd.pid"))
                    .env("MIOS_PORTS_AGENT_PIPE", "1")
            };
            start(&dir.path().join("none")).refused("built for this processor")?;
            let (log, id) = ("var/log/mios/agent-pipe.log", "var/run/mios-agent-pipe.pid");
            assert!(!dir.path().join(log).exists() && !dir.path().join(id).exists());
            let relay = stand_in(dir.path(), "relay", "#!/bin/sh\necho \"asked: $*\"\n");
            start(&relay).refused("asked: run mios-agent-pipe\n")?;
            assert!(dir.path().join(id).exists());
            Ok(())
        },
    ),
    ("a login where ps cannot run stays silent", || {
        let line = text(PROFILE).lines().find(|l| l.starts_with("SYSDPID="));
        let script = format!(
            "set -eo pipefail\n{}\necho \"[$SYSDPID]\"",
            line.ok_or("no SYSDPID line")?
        );
        let bin = tempfile::tempdir()?;
        for (ps, want) in [
            (
                "echo 'ps: Unable to get system boot time' >&2; exit 1",
                "[]\n",
            ),
            ("echo '/lib/systemd/systemd 41'", "[41]\n"),
        ] {
            stand_in(bin.path(), "ps", &format!("#!/bin/sh\n{ps}\n"));
            let done = run("bash")
                .args(["-c", &script])
                .path_first(bin.path())
                .done()?;
            assert_eq!((done.code, &*done.out, &*done.err), (0, want, ""));
        }
        Ok(())
    }),
    (
        "the remote login builds on ARM, where a C char is unsigned",
        || {
            let source = text("src/mios-rs/miosd/src/remote_login.rs");
            has(source, &["[0 as libc::c_char; 4096]"])?;
            lacks(source, &["[0i8; 4096]"])
        },
    ),
    (
        "the USB tether takes NCM handsets, reports RNDIS ones and says when there is none",
        || {
            let (link, host) = (tether_setting("interface"), tether_setting("host_addr"));
            let prefix = setting(&["edge", "android_tether", "prefix_len"]);
            let dry = tether(&["status", "--dry-run"], None)?;
            assert_eq!(dry.code, 0, "{}", dry.err);
            has(&dry.out, &[link, host, tether_setting("node_addr")])?;
            for id in tether_ids("ncm_product_ids") {
                assert_eq!(tether(&["status"], Some(id))?.code, 0, "{id}");
            }
            let ncm = tether_ids("ncm_product_ids")[1];
            let setup = tether(&["setup_host", "--dry-run"], Some(ncm))?;
            assert_eq!(setup.code, 0, "{}", setup.err);
            has(&setup.out, &[&format!("{host}/{prefix}"), link])?;
            let rndis = Some(tether_ids("rndis_product_ids")[0]);
            let status = tether(&["status"], rndis)?;
            assert_eq!(status.code, 2);
            has(&status.out, &["degraded"])?;
            assert_eq!(tether(&["setup_host"], rndis)?.code, 2);
            assert_eq!(tether(&["status"], None)?.code, 1);
            assert_eq!(tether(&["bogus"], None)?.code, 64);
            for (state, code, found) in [
                ("ncm,adb", 0, "state=ok protocol=ncm "),
                ("rndis,adb", 2, "state=degraded protocol=rndis "),
                ("adb", 1, "state=adb_only protocol=none "),
                ("gone", 1, "state=unreachable "),
            ] {
                let handset = tether(&["probe_adb", state], None)?;
                assert_eq!(handset.code, code, "{handset:?}");
                has(&handset.out, &[found])?;
            }
            assert_eq!(tether(&["probe_adb"], None)?.code, 64);
            Ok(())
        },
    ),
    (
        "the tether's udev rule and script use the ids and addresses of the settings",
        || {
            let rule: String = text(UDEV).lines().filter(|l| !l.starts_with('#')).collect();
            let matched = Regex::new(r#"idVendor\}=="(\w+)".*idProduct\}=="([^"]+)""#)?;
            let matched = matched.captures(&rule).ok_or("the rule names no ids")?;
            let mut ids: Vec<String> = matched[2]
                .split('|')
                .map(|product| format!("{}:{product}", &matched[1]))
                .collect();
            ids.sort();
            let mut wanted = tether_ids("ncm_product_ids");
            wanted.sort_unstable();
            assert_eq!(ids, wanted);
            assert_eq!(ids, ["18d1:4eeb", "18d1:4eec"]);
            lacks(text(UDEV), &["4ee3"])?;
            assert!(!repo().join("etc/udev/rules.d/99-mios-ncm.rules").exists());
            let fixed =
                Regex::new(r"192\.168\.|usb0|4ee[0-9a-f]|\b\d+\.\d+\.\d+\.\d+\b|\bpython3?\b")?;
            assert!(!fixed.is_match(text("usr/libexec/mios/mios-tether-android")));
            Ok(())
        },
    ),
    (
        "the NanoKVM captures 1080p60 or 1440p60, which its chip can lock",
        || {
            let hdmi = |key: &str| setting(&["nanokvm", "hdmi", key]).to_string();
            assert_eq!(hdmi("capture_modes"), r#"["1920x1080@60", "2560x1440@60"]"#);
            assert_eq!(
                hdmi("video_modes"),
                r#"["direct", "h264", "mjpeg", "webrtc"]"#
            );
            assert_eq!(hdmi("passthrough_vrr"), "0");
            for (name, mode) in [
                ("mios-kvm-fw-1080p60", (1920, 1080, 60)),
                ("nanokvm-pro-1920x1080-60", (1920, 1080, 60)),
                ("nanokvm-pro-2560x1440-60", (2560, 1440, 60)),
            ] {
                let edid =
                    fs::read(repo().join(format!("tests/fixtures/nanokvm/edid/{name}.bin")))?;
                assert_eq!(edid[..8], [0, 255, 255, 255, 255, 255, 255, 0], "{name}");
                let modes = display_modes(&edid);
                assert!(modes.contains(&mode), "{name}: {modes:?}");
                assert!(
                    !modes.iter().any(|m| m.0 == 2560 && m.2 >= 120),
                    "{name}: {modes:?}"
                );
            }
            Ok(())
        },
    ),
    (
        "the Portal's panels frost with the blur the NanoKVM viewer copies",
        || {
            // mios-nanokvm-render's own test holds the viewer to the same formula.
            let mios = "@MIOS:desktop.hyprland.hyprglass.presets.mios";
            has(
            text("usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl"),
            &[&format!(
                "const blur = `calc(${{4 * {mios}.blur_strength@ *\n    Math.sqrt({mios}.blur_iterations@)}} * var(--mios-device-px, 1px))`;"
            )],
        )
        },
    ),
];
#[test]
fn phones() {
    table(CASES);
}
