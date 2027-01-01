// AI-hint: Tests of frame rates: the rates of each power state and their way to the compositor, the wallpaper, the 3D view and the top bar, the timing for a 90 Hz screen, and where game windows open.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/plugins/mios-pacing, usr/share/mios/wallpaper/Host.qml, src/mios-rs/miosd/src/framerate.rs, tests/fixtures/framerate/qml-part.mjs
use super::{
    live::{needs, Fallible},
    part,
    room::lines,
};
use crate::support::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const PACING: &str = "usr/share/mios/hyprland/plugins/mios-pacing";
const TOML: &str = "usr/share/mios/mios.toml";
const HOST: &str = "usr/share/mios/wallpaper/Host.qml";
const LUA: &str = "usr/share/mios/hyprland/hyprland.lua";

/// QML code must do what its rows say: (file, start of the code, [[names it uses, arguments, value, calls of "@" names]]).
fn qml_gives(parts: &[(&str, &str, &str)]) -> Check {
    needs(&["node"])?;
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
    let rules = lua.lines().filter(|l| l.starts_with("hl.window_rule("));
    let named = rules.filter_map(|rule| {
        let name = rule.split_once(r#"["name"] = ""#)?.1;
        Some((name.split_once('"')?.0, rule))
    });
    named
        .filter(|(name, _)| name.starts_with("mios-placement"))
        .collect()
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
        // The remote screen keeps its own pace.
        let ignored = policy.get("exclude_prefixes");
        let ignored =
            ignored.unwrap_or_else(|| setting(&["desktop", "displays", "ignore_prefixes"]));
        let mut ignored = ignored.as_array().unwrap().iter();
        let remote = setting(&["remote", "rdp", "virtual_output"]);
        let remote = remote.as_str().unwrap();
        assert!(
            ignored.any(|prefix| remote.starts_with(prefix.as_str().unwrap())),
            "{remote} would be capped"
        );
        Ok(())
    }),
    ("the frame rate service starts with the desktop", || {
        let service = "mios-framerate.service";
        let units = setting(&["user_units"]);
        let unit = &units[service];
        assert_eq!(unit["Unit"]["PartOf"].as_str(), Some("mios-desktop.target"));
        let wants = &units["mios-desktop.target"]["Unit"]["Wants"];
        let mut wants = wants.as_str().unwrap().split(' ');
        assert!(wants.any(|name| name == service));
        let start = unit["Service"]["ExecStart"].as_str();
        assert_eq!(start, Some("/usr/bin/miosd framerate serve"));
        // confirm-mode is the operator's answer to a new screen mode.
        for verb in ["serve", "confirm-mode"] {
            native("miosd").args(["framerate", verb, "--help"]).ok()?;
        }
        Ok(())
    }),
    ("a new screen mode is confirmed or put back", || {
        has(
            text("src/mios-rs/miosd/src/framerate.rs"),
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
        )
    }),
    ("a screen timing comes from the screen's own data", || {
        let edid = "tests/fixtures/framerate/dp3-lg-24gl600f.edid.hex";
        let modeline = |edid: &str, args: &str| {
            let run = native("miosd").args(["framerate", "modeline", "DP-3", "--json", "--edid"]);
            let run = run.args([edid]).args(args.split_whitespace());
            run.env("MIOS_VENDOR_TOML", repo().join(TOML))
        };
        let timing = |hz: f64| -> Fallible<Value> {
            let told = modeline(edid, &format!("--hz {hz}")).ok()?;
            Ok(serde_json::from_str(&told)?)
        };
        // Hyprland cuts the clock to whole MHz, so the promised rate must be the one that clock gives.
        for hz in [60.0, 75.0, 90.0, 100.0, 120.0] {
            let got = timing(hz)?;
            let line = got["modeline"].as_str().unwrap();
            let part: Vec<f64> = line.split(' ').filter_map(|n| n.parse().ok()).collect();
            let real = part[0].trunc() * 1e6 / (part[4] * part[8]);
            let promised = got["refresh_hz"].as_f64().unwrap();
            assert!((promised - real).abs() < 1e-6, "{line}: {promised} Hz");
            assert!((real - hz).abs() < 0.05, "{line}: {real} Hz");
        }
        let got = timing(90.0)?;
        let line = "modeline 332 1920 1944 1976 2056 1080 1755 1760 1794 +hsync +vsync";
        assert_eq!(got["modeline"], line);
        for (lua, mode) in [("apply_lua", line), ("restore_lua", "1920x1080@144.00")] {
            has(got[lua].as_str().unwrap(), &[&format!("mode = '{mode}'")])?;
        }
        assert_eq!(got["restore_exact"], true);
        assert_eq!(got["range"]["min_v_hz"], 48);
        assert_eq!(got["range"]["max_v_hz"], 144);
        for (key, value) in [("base_hz", 143.998), ("line_khz", 161.479)] {
            let off = got[key].as_f64().unwrap() - value;
            assert!(off.abs() < 0.001, "{key}: {got}");
        }
        let junk = tempfile::NamedTempFile::new()?;
        write(junk.path(), "00 11 22\n");
        let junk = junk.path().to_str().unwrap();
        for (edid, args, why) in [
            (edid, "--hz 40", "OutOfRange"),
            (edid, "--hz 165", "AboveBase"),
            (edid, "--hz 144", "base timing's own rate"),
            (
                edid,
                "--hz 90 --size 2560x1440",
                "no EDID timing at 2560x1440",
            ),
            (edid, "", "--edid needs --hz"),
            (junk, "--hz 90", "no detailed timing"),
        ] {
            modeline(edid, args).refused(why)?;
        }
        Ok(())
    }),
    ("the pacing plugin knows every option it is sent", || {
        let name = setting(&["desktop", "framerate", "pacing_plugin"]);
        let plugin = setting(&["desktop", "hyprland", name.as_str().unwrap()]);
        assert_eq!(plugin["enabled"].as_bool(), Some(true));
        assert_eq!(plugin["source_path"].as_str(), Some(PACING));
        assert_eq!(plugin["build_system"].as_str(), Some("make"));
        let options = plugin["config"].as_table().unwrap();
        let vrr = options["require_vrr"].as_bool();
        assert_eq!(vrr, Some(true), "a fixed screen would judder");
        let code = text(&format!("{PACING}/main.cpp"));
        let sent = ["max_fps", "wallpaper_fps", "exclude_prefixes", "enabled"];
        for option in options.keys().map(String::as_str).chain(sent) {
            has(code, &[&format!("\"plugin:mios_pacing:{option}\"")])?;
        }
        let hooks = [
            "CMonitorFrameScheduler::onFrame",
            "\"CWLSurfaceResource::frame(\"",
        ];
        has(code, &hooks)?;
        // The wallpaper it slows down.
        let layer = options["wallpaper_namespaces"].as_str().unwrap();
        let scope = format!("LayerShell.Window.scope: \"{layer}\"");
        has(text(HOST), &[&scope])
    }),
    ("the pacing plugin passes its own tests", || {
        needs(&["g++", "make"])?;
        let dir = tree(&files(&format!("^{PACING}/(tests/|Makefile|.*hpp)")));
        let plugin = dir.path().join(PACING);
        let header = text(&format!("{PACING}/pacing.hpp"));
        // As shipped, then without each of its two rules.
        for (rule, broken) in [
            ("", ""),
            ("if (it->surface.expired())", "if (false)"),
            ("if (now + slack < g.next)", "if (false)"),
        ] {
            assert!(header.contains(rule), "pacing.hpp has no {rule}");
            write(
                &plugin.join("pacing.hpp"),
                &header.replacen(rule, broken, 1),
            );
            let make = run("make").dir(&plugin).limit(110);
            let make = make.args(["-W", "pacing.hpp", "test"]);
            let make = make.args(["TEST=./gate", "GUARD_TEST=./guard"]);
            match rule {
                "" => has(&make.ok()?, &["all tests passed"])?,
                _ => drop(make.refused("FAIL")?),
            }
        }
        Ok(())
    }),
    ("the plugin tells both top bars the window's rate", || {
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
            has(part(code, start, end), &[prune])?;
        }
        let reads = "frameWindow = status.window || null";
        let asks = r#"["hyprctl", "mios-pacing", "status"]"#;
        let set = r#""desktop.topbar", "window_fps""#;
        let shown = ["text: pill.fpsText", "window_fps: pill.windowFps"];
        for (file, wanted) in [
            ("Config", &[reads][..]),
            ("Nested", &[reads, asks, set]),
            ("PanelWindow", &shown),
        ] {
            has(
                text(&format!("usr/share/mios/quickshell/{file}.qml")),
                wanted,
            )?;
        }
        let on = setting(&["desktop", "topbar", "window_fps"]);
        assert_eq!(on.as_bool(), Some(true));
        Ok(())
    }),
    ("the top bar shows screen and window rates", || {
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
        let find = "function windowFpsFor(";
        let label = "readonly property string fpsText:";
        qml_gives(&[
            ("usr/share/mios/quickshell/Config.qml", find, &rates),
            ("usr/share/mios/quickshell/Nested.qml", find, &rates),
            ("usr/share/mios/quickshell/PanelWindow.qml", label, labels),
        ])
    }),
    ("the wallpaper steps once per shown frame", || {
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
        let daemon = text("tools/native/mios-wallpaperd/src/main.rs");
        has(daemon, &[r#".env("QML_XHR_ALLOW_FILE_READ", "1")"#])?;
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
            [{"pacedByCompositor": true, "pacedRefused": true, "fixedSteps": 0, "remoteOnly": false}, [], false, []],
            [{"pacedByCompositor": false, "pacedRefused": false, "fixedSteps": 0, "remoteOnly": false}, [], false, []],
            [{"pacedByCompositor": true, "pacedRefused": false, "fixedSteps": 0, "remoteOnly": true}, [], false, []]]"#;
        // Its own timer must rest while the compositor sets the pace, or every step is shown twice. A still picture
        // for a viewer without a rate needs it only until the picture has settled.
        let timer = r#"[
            [{"host": {"fixedSteps": 0, "paced": true, "still": false}}, [], false, []],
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
        let checks = "onTriggered: {\n                    const rate";
        qml_gives(&[
            (HOST, "function rateFrom(", rates),
            (HOST, "function pacedFrom(", told),
            (HOST, "readonly property bool paced:", paced),
            (HOST, "        running:", timer),
            (HOST, "readonly property bool still:", still),
            (HOST, "readonly property real rate:", rate),
            (HOST, "onAfterAnimating: {", frame),
            (HOST, checks, check),
            (HOST, "function refusePacing(", refuse),
            (mesh, "property real u_rate:", half),
        ])
    }),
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
        needs(&["node"])?;
        let names = "const b = require('fs').readFileSync(process.argv[1]);
            process.stdout.write(require('zlib').inflateSync(b.subarray(4)).toString('latin1'))";
        let file = format!("{shaders}/ocean-sim.frag.qsb");
        let names = run("node").args(["-e", names, &file]).ok()?;
        has(&names, &["u_dt", "u_rate"])
    }),
    ("the 3D view takes the rates it is sent", || {
        let added = lines("frame-rate", "", '+');
        for key in ["max_fps", "glass_fps", "glass_cache_mib", "live_fps"] {
            has(&added, &[&format!("SET_NUM(idx, \"{key}\"")])?;
        }
        Ok(())
    }),
    ("games open at the size of every window", || {
        let shipped = placement_rules(text(LUA));
        let names: Vec<_> = shipped.keys().copied().collect();
        let games = "mios-placement-games";
        let all = ["", "-content", "-content-fixed", "-fixed"].map(|end| format!("{games}{end}"));
        assert_eq!(names[0], "mios-placement");
        assert_eq!(names[1..], all);
        let size = native("miosd").args(["placement", "rule-size"]);
        let size = size.env("MIOS_VENDOR_TOML", repo().join(TOML)).ok()?;
        let size = format!("[\"size\"] = \"{}\"", size.trim());
        let tag = setting(&["desktop", "hyprland", "placement", "games", "candidate_tag"]);
        let mark = format!("[\"tag\"] = \"+{}\"", tag.as_str().unwrap());
        for (name, rule) in &shipped {
            // A game must stay able to change its own resolution.
            lacks(rule, &["suppress_event"])?;
            // Games of a fixed size are only marked.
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

        let root = tempfile::tempdir()?;
        let render = |from: &str, to: &str| {
            assert!(text(TOML).contains(from), "mios.toml has no {from}");
            write(&root.path().join(TOML), &text(TOML).replace(from, to));
            let gen = native("mios-gen").args(["render-hyprland", "--root"]);
            gen.args([root.path()])
        };
        let on = "[desktop.hyprland.placement.games]\nenabled = true";
        let off = on.replace("true", "false");
        for (state, wanted) in [(on, &names[..]), (&off, &names[..1])] {
            render(on, state).ok()?;
            let made = std::fs::read_to_string(root.path().join(LUA))?;
            let made = placement_rules(&made);
            assert_eq!(made.keys().copied().collect::<Vec<_>>(), wanted);
            let same = made.iter().all(|(name, rule)| shipped[name] == *rule);
            assert!(same, "render again");
        }
        render("oversize = \"fit\"", "oversize = \"stretch\"")
            .refused("oversize must be fit|keep")?;
        Ok(())
    }),
];
