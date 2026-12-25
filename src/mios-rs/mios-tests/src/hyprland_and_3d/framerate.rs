// AI-hint: Tests of frame rates: the rates of each power state and their way to the compositor, the wallpaper, the 3D view and the top bar, the timing for a 90 Hz screen, and where game windows open.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/plugins/mios-pacing, usr/share/mios/wallpaper/Host.qml, src/mios-rs/miosd/src/framerate.rs, tests/fixtures/framerate/qml-part.mjs
use crate::support::*;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

const PACING: &str = "usr/share/mios/hyprland/plugins/mios-pacing";
const TOML: &str = "usr/share/mios/mios.toml";
const HOST: &str = "usr/share/mios/wallpaper/Host.qml";
const LUA: &str = "usr/share/mios/hyprland/hyprland.lua";

/// QML code must do what its rows say: (file, start of the code, [[names it uses, arguments, value, calls of "@" names]]).
fn qml_gives(parts: &[(&str, &str, &str)]) -> Check {
    if !installed("node") {
        return skip("node is not installed");
    }
    for (file, from, rows) in parts {
        let rows: Vec<[Value; 4]> = serde_json::from_str(rows)?;
        let input = json!({"text": text(file), "from": from, "rows": rows}).to_string();
        let node = run("node").args(["tests/fixtures/framerate/qml-part.mjs"]);
        let got: Vec<[Value; 2]> = serde_json::from_str(&node.input(&input).ok()?)?;
        assert_eq!(got.len(), rows.len());
        for (row, got) in rows.iter().zip(got) {
            assert_eq!(got, row[2..], "{file}: {from} with {} {}", row[0], row[1]);
        }
    }
    Ok(())
}

/// The window placement rules in a compositor configuration, by name.
fn placement_rules(lua: &str) -> BTreeMap<&str, &str> {
    lua.lines()
        .filter(|line| line.starts_with("hl.window_rule("))
        .filter_map(|line| {
            Some((
                line.split_once(r#"["name"] = ""#)?.1.split_once('"')?.0,
                line,
            ))
        })
        .filter(|(name, _)| name.starts_with("mios-placement"))
        .collect()
}

fn render(settings: &str) -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir().unwrap();
    write(&root.path().join(TOML), settings);
    let run = native("mios-gen").args(["render-hyprland", "--root"]);
    let run = run.args([root.path()]);
    (root, run)
}

/// Builds and runs the pacing plugin's own tests, with one text of its header replaced.
fn plugin_tests(old: &str, new: &str) -> Run {
    let dir = tempfile::tempdir().unwrap().keep();
    for file in files(&format!("^{PACING}/(tests/|Makefile|.*hpp)")) {
        write(
            &dir.join(Path::new(file).strip_prefix(PACING).unwrap()),
            text(file),
        );
    }
    let header = text(&format!("{PACING}/pacing.hpp"));
    assert!(header.contains(old), "pacing.hpp has no {old}");
    write(&dir.join("pacing.hpp"), &header.replacen(old, new, 1));
    let script =
        r#"trap 'rm -rf "$1"' EXIT; make -C "$1" test TEST="$1/gate" GUARD_TEST="$1/guard""#;
    run("bash").args(["-c", script, "-"]).args([dir])
}

pub const CASES: &[Case] = &[
    ("every power state has the operator's rates", || {
        let policy = setting(&["desktop", "framerate"]);
        let wanted: toml::Table = r#"
            enabled = true
            unlocked = false
            modes = "advertised"
            mode_outputs = []
            mode_tolerance_hz = 0.5
            mode_confirm_s = 15
            profiles = {power-saver = "power-saver", balanced = "balanced", performance = "performance", unknown = "balanced"}
            [tiers]
            unlocked = {desktop_hz = 0, glass_divisor = 2, wallpaper_divisor = 1}
            gaming = {desktop_hz = 120, glass_divisor = 2, wallpaper_divisor = 2}
            performance = {desktop_hz = 90, glass_divisor = 3, wallpaper_divisor = 2}
            battery = {desktop_hz = 60, glass_divisor = 3, wallpaper_divisor = 2}
            balanced = {desktop_hz = 60, glass_divisor = 3, wallpaper_divisor = 2}
            power-saver = {desktop_hz = 60, glass_divisor = 3, wallpaper_divisor = 2}
        "#
        .parse()?;
        for (key, value) in &wanted {
            assert_eq!(policy.get(key), Some(value), "desktop.framerate.{key}");
        }
        assert_eq!(
            setting(&["theme", "wallpaper", "framerate"]).as_integer(),
            Some(30)
        );
        let glass = setting(&["desktop", "hyprland", "hyprglass", "config", "layers"]);
        assert_eq!(glass["live_resample"].as_bool(), Some(true));
        // The remote screen keeps its own pace.
        let ignored = policy.get("exclude_prefixes");
        let ignored =
            ignored.unwrap_or_else(|| setting(&["desktop", "displays", "ignore_prefixes"]));
        let remote = setting(&["remote", "rdp", "virtual_output"])
            .as_str()
            .unwrap();
        let mut ignored = ignored
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str());
        assert!(
            ignored.any(|prefix| remote.starts_with(prefix)),
            "{remote} would be capped"
        );
        Ok(())
    }),
    ("the desktop starts the frame rate service", || {
        let units = setting(&["user_units"]);
        let unit = &units["mios-framerate.service"];
        assert_eq!(unit["Unit"]["PartOf"].as_str(), Some("mios-desktop.target"));
        let wants = units["mios-desktop.target"]["Unit"]["Wants"]
            .as_str()
            .unwrap();
        assert!(wants
            .split(' ')
            .any(|name| name == "mios-framerate.service"));
        let start = unit["Service"]["ExecStart"].as_str().unwrap();
        assert_eq!(start, "/usr/bin/miosd framerate serve");
        native("miosd")
            .args(["framerate", "serve", "--help"])
            .ok()?;
        Ok(())
    }),
    (
        "the service asks before it keeps a new screen mode and puts the old one back",
        || {
            let service = text("src/mios-rs/miosd/src/framerate.rs");
            has(
                service,
                &[
                    "plan::needs_confirm(",
                    "srv.expire_pending();",
                    "self.confirm.declined.insert",
                    "srv.restore_modes();",
                    "let here = plan::restorable_mode(",
                    "self.switch(m, &here, &want,",
                    ".filter(|b| b.exact)",
                    "signal(SignalKind::user_defined1())",
                ],
            )?;
            // The operator's answer.
            native("miosd")
                .args(["framerate", "confirm-mode", "--help"])
                .ok()?;
            Ok(())
        },
    ),
    (
        "a 90 Hz timing comes from the screen's own data and refuses what it cannot show",
        || {
            let edid = "tests/fixtures/framerate/dp3-lg-24gl600f.edid.hex";
            let modeline = |edid: &str, args: &[&str]| {
                let run = native("miosd").args([
                    "framerate",
                    "modeline",
                    "DP-3",
                    "--json",
                    "--edid",
                    edid,
                ]);
                run.env("MIOS_VENDOR_TOML", repo().join(TOML)).args(args)
            };
            // Hyprland cuts the clock to whole MHz, so the promised rate must be the one that clock gives.
            for hz in [60.0, 75.0, 90.0, 100.0, 120.0] {
                let got: Value =
                    serde_json::from_str(&modeline(edid, &["--hz", &hz.to_string()]).ok()?)?;
                let line = got["modeline"].as_str().unwrap();
                let part: Vec<f64> = line.split(' ').filter_map(|n| n.parse().ok()).collect();
                let real = part[0].trunc() * 1e6 / (part[4] * part[8]);
                assert!(
                    (got["refresh_hz"].as_f64().unwrap() - real).abs() < 1e-6,
                    "{line}"
                );
                assert!((real - hz).abs() < 0.05, "{line}: {real} Hz");
                if hz == 90.0 {
                    assert_eq!(
                        line,
                        "modeline 332 1920 1944 1976 2056 1080 1755 1760 1794 +hsync +vsync"
                    );
                    has(
                        got["apply_lua"].as_str().unwrap(),
                        &[&format!("mode = '{line}'")],
                    )?;
                    has(
                        got["restore_lua"].as_str().unwrap(),
                        &["mode = '1920x1080@144.00'"],
                    )?;
                    assert_eq!(got["restore_exact"], true);
                    let range = &got["range"];
                    assert_eq!(
                        (&range["min_v_hz"], &range["max_v_hz"]),
                        (&json!(48), &json!(144))
                    );
                    for (key, value) in [("base_hz", 143.998), ("line_khz", 161.479)] {
                        assert!(
                            (got[key].as_f64().unwrap() - value).abs() < 0.001,
                            "{key}: {got}"
                        );
                    }
                }
            }
            for (args, why) in [
                (&["--hz", "40"][..], "OutOfRange"),
                (&["--hz", "165"], "AboveBase"),
                (&["--hz", "144"], "base timing's own rate"),
                (
                    &["--hz", "90", "--size", "2560x1440"],
                    "no EDID timing at 2560x1440",
                ),
                (&[], "--edid needs --hz"),
            ] {
                modeline(edid, args).refused(why)?;
            }
            let junk = tempfile::NamedTempFile::new()?;
            write(junk.path(), "00 11 22\n");
            modeline(junk.path().to_str().unwrap(), &["--hz", "90"])
                .refused("no detailed timing")?;
            Ok(())
        },
    ),
    (
        "the pacing plugin knows every option it is sent and the wallpaper it slows down",
        || {
            let name = setting(&["desktop", "framerate", "pacing_plugin"])
                .as_str()
                .unwrap();
            let plugin = setting(&["desktop", "hyprland", name]);
            assert_eq!(plugin["enabled"].as_bool(), Some(true));
            assert_eq!(plugin["source_path"].as_str(), Some(PACING));
            assert_eq!(plugin["build_system"].as_str(), Some("make"));
            let options = plugin["config"].as_table().unwrap();
            assert_eq!(
                options["require_vrr"].as_bool(),
                Some(true),
                "a fixed screen would judder"
            );
            let code = text(&format!("{PACING}/main.cpp"));
            let sent = ["max_fps", "wallpaper_fps", "exclude_prefixes", "enabled"];
            for option in options.keys().map(String::as_str).chain(sent) {
                has(code, &[&format!("\"plugin:mios_pacing:{option}\"")])?;
            }
            has(
                code,
                &[
                    "CMonitorFrameScheduler::onFrame",
                    "\"CWLSurfaceResource::frame(\"",
                ],
            )?;
            let layer = options["wallpaper_namespaces"].as_str().unwrap();
            has(
                text(HOST),
                &[&format!("LayerShell.Window.scope: \"{layer}\"")],
            )
        },
    ),
    (
        "the pacing plugin holds the rate and forgets closed surfaces",
        || {
            if !installed("g++") || !installed("make") {
                return skip("no C++ compiler");
            }
            has(&plugin_tests("", "").ok()?, &["all tests passed"])?;
            plugin_tests("if (it->surface.expired())", "if (false)").refused("FAIL")?;
            plugin_tests("if (now + slack < g.next)", "if (false)").refused("FAIL")?;
            Ok(())
        },
    ),
    (
        "the plugin measures the focused window and both top bars read it",
        || {
            let code = text(&format!("{PACING}/main.cpp"));
            has(
                code,
                &[
                    "m_events.stateCommit.listen",
                    "m_events.newSubsurface.listen",
                    "m_events.window.active.listen",
                    "m_events.window.destroy.listen",
                    "MiosPacing::isFrame(",
                    r#"\"window\":"#,
                    r#"\"watched\":{}"#,
                    "g_focused.watches.size()",
                    r#"rest == "window""#,
                    "followFocused()",
                ],
            )?;
            // Closed surfaces go before one is added and before a count is given, or their listeners pile up.
            let prune = "MiosPacing::pruneGone(g_focused.watches, g_focused.rate);";
            for (start, end) in [
                ("void watchSurface(", "g_focused.watches.push_back("),
                ("std::string windowJson()", "return std::format"),
            ] {
                let part = code.split_once(start).ok_or(start)?.1;
                has(part.split_once(end).ok_or(end)?.0, &[prune])?;
            }
            for file in ["Config.qml", "Nested.qml"] {
                let shell = text(&format!("usr/share/mios/quickshell/{file}"));
                has(shell, &["frameWindow = status.window || null"])?;
            }
            let nested = text("usr/share/mios/quickshell/Nested.qml");
            has(
                nested,
                &[
                    r#"["hyprctl", "mios-pacing", "status"]"#,
                    r#""desktop.topbar", "window_fps""#,
                ],
            )?;
            has(
                text("usr/share/mios/quickshell/PanelWindow.qml"),
                &["text: pill.fpsText", "window_fps: pill.windowFps"],
            )?;
            assert_eq!(
                setting(&["desktop", "topbar", "window_fps"]).as_bool(),
                Some(true)
            );
            Ok(())
        },
    ),
    (
        "the top bar shows the screen's and the focused window's frame rate",
        || {
            let on = r#""windowFpsShown": true, "topbarConfig": {}"#;
            let off = r#""windowFpsShown": false, "topbarConfig": {"window_fps": false}"#;
            let row = |window: &str, on: &str, output: &str, fps: i32| {
                format!(r#"[{{"frameWindow": {window}, {on}}}, ["{output}"], {fps}, []]"#)
            };
            let seen = r#"{"output": "DP-1", "fps": 91.6}"#;
            let rates = [
                row(seen, on, "DP-1", 92),
                row(seen, on, "DP-2", -1),
                row(seen, off, "DP-1", -1),
                row("null", on, "DP-1", -1),
                row(r#"{"output": "DP-1", "fps": 0}"#, on, "DP-1", 0),
                row(r#"{"output": "DP-1", "fps": "x"}"#, on, "DP-1", -1),
            ];
            let rates = format!("[{}]", rates.join(","));
            let labels = r#"[
                [{"remoteFrames": false, "outputFps": 144, "windowFps": 92}, [], "144 FPS/92 FPS", []],
                [{"remoteFrames": false, "outputFps": 144, "windowFps": -1}, [], "144 FPS", []],
                [{"remoteFrames": false, "outputFps": -1, "windowFps": 30}, [], "FPS —/30 FPS", []],
                [{"remoteFrames": false, "outputFps": 60, "windowFps": 0}, [], "60 FPS/0 FPS", []],
                [{"remoteFrames": true, "outputFps": 59.94, "windowFps": 30}, [], "59.9 RDP FPS/30 FPS", []]]"#;
            let (find, label) = (
                "function windowFpsFor(",
                "readonly property string fpsText:",
            );
            qml_gives(&[
                ("usr/share/mios/quickshell/Config.qml", find, &rates),
                ("usr/share/mios/quickshell/Nested.qml", find, &rates),
                ("usr/share/mios/quickshell/PanelWindow.qml", label, labels),
            ])
        },
    ),
    (
        "the wallpaper follows the live rate and steps once per shown frame",
        || {
            has(
                text(HOST),
                &[
                    r#"query["ctl"]"#,
                    "\n    property real fps:",
                    "refFps: host.refFps",
                    r#"readonly property real refFps: num("ref", num("fps""#,
                    r#"xhr.open("GET", "file://" + host.ctl)"#,
                ],
            )?;
            has(
                text("tools/native/mios-wallpaperd/src/main.rs"),
                &[r#".env("QML_XHR_ALLOW_FILE_READ", "1")"#],
            )?;
            let rates = r#"[
                [{"host": {"fps": 60, "refFps": 30}}, ["{\"wallpaper_fps\": 45}"], 45, []],
                [{"host": {"fps": 60, "refFps": 30}}, ["{\"wallpaper_fps\": 0}"], 60, []],
                [{"host": {"fps": 60, "refFps": 30}}, ["{\"wallpaper_fps\": 999}"], 240, []],
                [{"host": {"fps": 60, "refFps": 30}}, [""], 30, []]]"#;
            let told = r#"[
                [{}, ["{\"wallpaper_paced\": true}"], true, []],
                [{}, ["{\"wallpaper_paced\": \"yes\"}"], false, []],
                [{}, [""], false, []]]"#;
            let paced = r#"[
                [{"pacedByCompositor": true, "pacedRefused": false, "fixedSteps": 0, "remoteOnly": false}, [], true, []],
                [{"pacedByCompositor": true, "pacedRefused": false, "fixedSteps": 0, "remoteOnly": true}, [], false, []],
                [{"pacedByCompositor": true, "pacedRefused": true, "fixedSteps": 0}, [], false, []],
                [{"pacedByCompositor": false, "pacedRefused": false, "fixedSteps": 0}, [], false, []]]"#;
            // Its own timer must rest while the compositor sets the pace, or every step is shown twice.
            let timer = r#"[
                [{"host": {"fixedSteps": 0, "paced": true}}, [], false, []],
                [{"host": {"fixedSteps": 0, "paced": false, "still": false}}, [], true, []],
                [{"host": {"fixedSteps": 0, "paced": false, "still": true, "settling": true}}, [], true, []],
                [{"host": {"fixedSteps": 0, "paced": false, "still": true, "settling": false}}, [], false, []]]"#;
            // A desktop watched only over a network plays the intro slowly and then holds its picture.
            let still = r#"[
                [{"remoteOnly": true, "fixedSteps": 0, "remoteFps": 0}, [], true, []],
                [{"remoteOnly": true, "fixedSteps": 0, "remoteFps": 2}, [], false, []],
                [{"remoteOnly": false, "fixedSteps": 0, "remoteFps": 0}, [], false, []]]"#;
            let rate = r#"[
                [{"remoteOnly": true, "fixedSteps": 0, "fps": 60, "still": true, "remoteFps": 0}, [], 5, []],
                [{"remoteOnly": true, "fixedSteps": 0, "fps": 60, "still": false, "remoteFps": 12}, [], 12, []],
                [{"remoteOnly": false, "fixedSteps": 0, "fps": 60, "still": false, "remoteFps": 12}, [], 60, []]]"#;
            let frame = r#"[
                [{"host": {"paced": true, "introMs": 0, "simTime": "@time"}, "win": {"visible": true, "update": "@update"},
                  "ocean": {"step": "@step"}}, [], null, ["time", "step", "update"]],
                [{"host": {"paced": false}, "win": {"visible": true}}, [], null, []]]"#;
            // Steps far above the rate mean nobody paces them: back to the timer, and try again later.
            let check = r#"[
                [{"win": {"pacedSteps": 60}, "host": {"fps": 30, "refusePacing": "@refuse"}}, [], null, []],
                [{"win": {"pacedSteps": 120}, "host": {"fps": 30, "refusePacing": "@refuse"}}, [], null, ["refuse"]]]"#;
            let refuse = r#"[
                [{"host": {"pacedRefused": false, "fps": 30, "pacedRetry": {"restart": "@retry"}},
                  "console": {"warn": "@warn"}}, [60], null, ["warn", "retry"]]]"#;
            let mesh = "usr/share/mios/wallpaper/MeshGradient.qml";
            let half = r#"[[{"ocean": {"refFps": 30, "fps": 60}}, [], 0.5, []]]"#;
            qml_gives(&[
                (HOST, "function rateFrom(", rates),
                (HOST, "function pacedFrom(", told),
                (HOST, "readonly property bool paced:", paced),
                (HOST, "        running:", timer),
                (HOST, "readonly property bool still:", still),
                (HOST, "readonly property real rate:", rate),
                (HOST, "onAfterAnimating: {", frame),
                (
                    HOST,
                    "onTriggered: {\n                    const rate",
                    check,
                ),
                (HOST, "function refusePacing(", refuse),
                (mesh, "property real u_rate:", half),
            ])
        },
    ),
    ("the built wallpaper shader takes the step rate", || {
        let shaders = "usr/share/mios/wallpaper/shaders";
        has(
            text(&format!("{shaders}/ocean-sim.frag")),
            &[
                "float u_rate;",
                "atRef()",
                "pow(1.0 - 0.020, u_rate)",
                "sqrt(u_rate)",
            ],
        )?;
        if !installed("node") {
            return skip("node is not installed");
        }
        let names = "const b = require('fs').readFileSync(process.argv[1]);
            process.stdout.write(require('zlib').inflateSync(b.subarray(4)).toString('latin1'))";
        let file = format!("{shaders}/ocean-sim.frag.qsb");
        has(
            &run("node").args(["-e", names, &file]).ok()?,
            &["u_dt", "u_rate"],
        )
    }),
    ("the 3D view takes the rates it is sent", || {
        let patches = setting(&["desktop", "hyprland", "hypr3d", "patches"])
            .as_array()
            .unwrap();
        let place = |name: &str| {
            patches
                .iter()
                .position(|p| p.as_str().unwrap().ends_with(name))
        };
        let patch = place("/hypr3d-mios-frame-rate.patch").ok_or("the patch is not applied")?;
        assert_eq!(
            place("/hypr3d-mios-edge-quality.patch"),
            Some(patch - 1),
            "it builds on that patch"
        );
        // The build stays on one reviewed revision, made for the Hyprland the glass plugin is built for.
        let desktop = setting(&["desktop", "hyprland"]);
        if let Some(held) = desktop["hypr3d"].get("compatibility") {
            assert_eq!(
                held["hyprland_version"],
                desktop["hyprglass"]["hyprland_version"]
            );
            let revision = held["revision"].as_str().unwrap();
            assert!(revision.len() == 40 && revision.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(!held["reason"].as_str().unwrap().trim().is_empty());
        }
        let patch = text(patches[patch].as_str().unwrap());
        let added: Vec<_> = patch
            .lines()
            .filter_map(|line| line.strip_prefix('+'))
            .collect();
        for key in ["max_fps", "glass_fps", "glass_cache_mib", "live_fps"] {
            has(&added.join("\n"), &[&format!("SET_NUM(idx, \"{key}\"")])?;
        }
        Ok(())
    }),
    (
        "games open at the size of every window and fixed-size games are only marked",
        || {
            let shipped = placement_rules(text(LUA));
            let names: Vec<_> = shipped.keys().copied().collect();
            let games = "mios-placement-games";
            let all =
                ["", "-content", "-content-fixed", "-fixed"].map(|end| format!("{games}{end}"));
            assert_eq!(names[0], "mios-placement");
            assert_eq!(names[1..], all);
            let sizes = native("miosd").args(["placement", "rule-size"]);
            let size = sizes.env("MIOS_VENDOR_TOML", repo().join(TOML)).ok()?;
            let size = format!("[\"size\"] = \"{}\"", size.trim());
            let table = setting(&["desktop", "hyprland", "placement", "games"]);
            let mark = format!(
                "[\"tag\"] = \"+{}\"",
                table["candidate_tag"].as_str().unwrap()
            );
            for (name, rule) in &shipped {
                // A game must stay able to change its own resolution.
                lacks(rule, &["suppress_event"])?;
                if name.ends_with("-fixed") {
                    has(
                        rule,
                        &[r#"["float"] = true"#, r#"["modal"] = false"#, &mark],
                    )?;
                    lacks(rule, &[r#"["size"]"#, r#"["center"]"#])?;
                } else {
                    has(rule, &[&size])?;
                }
            }
            has(shipped[games], &["steam_app_.*"])?;
            let x11 = setting(&["desktop", "hyprland", "config", "xwayland"]);
            assert_eq!(x11["force_zero_scaling"].as_bool(), Some(false));

            let head = "[desktop.hyprland.placement.games]\nenabled = ";
            let off = text(TOML).replace(&format!("{head}true"), &format!("{head}false"));
            for (settings, wanted) in [(text(TOML), &names[..]), (&off, &names[..1])] {
                let (root, run) = render(settings);
                run.ok()?;
                let made = std::fs::read_to_string(root.path().join(LUA))?;
                let made = placement_rules(&made);
                assert_eq!(made.keys().copied().collect::<Vec<_>>(), wanted);
                assert!(
                    made.iter().all(|(name, rule)| shipped[name] == *rule),
                    "render again"
                );
            }
            let stretched = text(TOML).replace("oversize = \"fit\"", "oversize = \"stretch\"");
            let (_root, run) = render(&stretched);
            run.refused("oversize must be fit|keep")?;
            Ok(())
        },
    ),
];
