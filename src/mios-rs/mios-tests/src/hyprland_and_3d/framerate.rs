// AI-hint: Tests of frame rates: the rates of each power state and their way to the compositor, the wallpaper, the 3D view and the top bar, the timing for a 90 Hz screen, and where game windows open.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/hyprland/plugins/mios-pacing, usr/share/mios/wallpaper/Host.qml, src/mios-rs/miosd/src/framerate.rs, tests/fixtures/framerate/qml-part.mjs
use super::{
    found,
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

/// QML code must do what its rows say: (file, start of the code, [[names it uses, arguments, value or else what it
/// changed, calls of "@" names]]).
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
            let make = make.args(["TIMER_TEST=./timer", "TIMELINE_TEST=./timeline"]);
            let passed = [
                "all tests passed",
                "PASS gpu_timer_test",
                "PASS timeline_test",
            ];
            match rule {
                "" => has(&make.ok()?, &passed)?,
                _ => drop(make.refused("FAIL")?),
            }
        }
        Ok(())
    }),
    ("the room's GPU passes are all ones the timer knows", || {
        // A name the timer does not know is silently not timed.
        let timer = text(&format!("{PACING}/gpu_timer.hpp"));
        let known = found(r#""(\w+)""#, part(timer, "NAMES{", "};"));
        let of_the_room = ["room_", "glass_", "dome_"];
        let known = known.into_iter();
        let known = known.filter(|name| of_the_room.iter().any(|start| name.starts_with(start)));
        let room = lines("glass-snapshot-scope", "", '+');
        let used = r#"(?:CGpuPass\s+PASS\{(?:glass \? )?|in_place, |emplace\()"(\w+)""#;
        assert_eq!(found(used, &room), known.collect());
        let plugin = setting(&["desktop", "framerate", "pacing_plugin"]);
        let plugin = setting(&["desktop", "hyprland", plugin.as_str().unwrap(), "config"]);
        assert_eq!(plugin["gpu_timers"].as_bool(), Some(true));
        for call in ["mios_gpu_pass_enter", "mios_gpu_pass_leave"] {
            has(&room, &[&format!("\"{call}\"")])?;
            has(text(&format!("{PACING}/main.cpp")), &[&format!("{call}(")])?;
        }
        // The room finds the plugin by this name.
        has(
            text(&format!("{PACING}/Makefile")),
            &["-soname,mios-pacing.so"],
        )?;
        has(&room, &[r#"dlopen("mios-pacing.so", RTLD_NOLOAD"#])?;
        // The driver's flag for a break clears when it is read, so only the plugin may read it.
        lacks(&room, &["GL_GPU_DISJOINT"])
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
        let shown = [
            "text: pill.compactFps",
            "Accessible.name: pill.fpsLabel",
            "window_fps: pill.windowFps",
        ];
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
        // The bar itself has little room, and less while the sound level shares the place.
        let short = r#"[
            [{"remoteFrames": false, "outputFps": 144, "windowFps": 92, "sharingMeter": false}, [], "144/92", []],
            [{"remoteFrames": false, "outputFps": 60, "windowFps": 0, "sharingMeter": false}, [], "60/0", []],
            [{"remoteFrames": false, "outputFps": 144, "windowFps": -1, "sharingMeter": false}, [], "144 FPS", []],
            [{"remoteFrames": false, "outputFps": -1, "windowFps": 30, "sharingMeter": false}, [], "—", []],
            [{"remoteFrames": true, "outputFps": 59.94, "windowFps": -1, "sharingMeter": false}, [], "59.9", []],
            [{"remoteFrames": false, "outputFps": 144, "windowFps": 92, "sharingMeter": true,
              "soundGlyph": {"revealAmount": 0}}, [], "144/92", []],
            [{"remoteFrames": false, "outputFps": 144, "windowFps": 92, "sharingMeter": true,
              "soundGlyph": {"revealAmount": 0.5}}, [], "144", []]]"#;
        let compact = "readonly property string compactFps:";
        qml_gives(&[
            ("usr/share/mios/quickshell/Config.qml", find, &rates),
            ("usr/share/mios/quickshell/Nested.qml", find, &rates),
            ("usr/share/mios/quickshell/PanelWindow.qml", label, labels),
            ("usr/share/mios/quickshell/PanelWindow.qml", compact, short),
        ])
    }),
    ("the wallpaper steps once per shown frame", || {
        has(
            text(HOST),
            &[
                r#"query["ctl"]"#,
                "\n    property real fps: launchFps\n",
                "refFps: host.refFps",
                r#"readonly property real refFps: num("ref", num("fps""#,
                r#"xhr.open("GET", "file://" + host.ctl)"#,
                "host.applyRate(xhr.responseText)",
                // A wallpaper that gave up on the compositor tries it again; one that holds still has settled first.
                "onTriggered: win.pacedRefused = false",
                "interval: host.introMs + 1000\n                onTriggered: win.warming = false",
            ],
        )?;
        let daemon = text("tools/native/mios-wallpaperd/src/main.rs");
        has(
            daemon,
            &[
                "fn rate_query",
                r#".env("QML_XHR_ALLOW_FILE_READ", "1")"#,
                // Qt must wait longer than the slowest rate, or it draws without being asked to.
                r#"CALLBACK_TIMEOUT: &str = "QT_WAYLAND_FRAME_CALLBACK_TIMEOUT""#,
                "control.is_some() && env::var_os(CALLBACK_TIMEOUT).is_none()",
                ".envs(callback_env)",
            ],
        )?;
        let told = |fps: u32, paced: bool, state: &str, changed: Value| {
            let host =
                json!({"fps": fps, "launchFps": 30, "refFps": 24, "pacedByCompositor": paced});
            json!([{"host": host, "console": {"info": "=null"}}, [state], changed, []])
        };
        let (on, off) = (r#""wallpaper_paced": true"#, r#""wallpaper_paced": "yes""#);
        let state = |fps: &str, paced: &str| format!("{{\"wallpaper_fps\": {fps}, {paced}}}");
        let rates = json!([
            told(
                60,
                false,
                &state("45", on),
                json!({"host.fps": 45, "host.pacedByCompositor": true})
            ),
            told(
                60,
                true,
                &state("45", off),
                json!({"host.fps": 45, "host.pacedByCompositor": false})
            ),
            told(60, true, &state("60", on), Value::Null),
            told(60, false, &state("999", off), json!({"host.fps": 240})),
            // No cap means no pace either; without a state the rate is the one it was started with.
            told(
                60,
                true,
                &state("0", on),
                json!({"host.pacedByCompositor": false})
            ),
            told(
                60,
                true,
                "",
                json!({"host.fps": 30, "host.pacedByCompositor": false})
            ),
            told(60, false, &state("-1", on), json!({"host.fps": 30})),
        ])
        .to_string();
        let agreed = r#"[
            [{"host": {"pacedByCompositor": true}, "remote": false}, [], true, []],
            [{"host": {"pacedByCompositor": true}, "remote": true}, [], false, []],
            [{"host": {"pacedByCompositor": false}, "remote": false}, [], false, []]]"#;
        let callbacks = r#"[
            [{"negotiated": true, "pacedRefused": false}, [], true, []],
            [{"negotiated": true, "pacedRefused": true}, [], false, []],
            [{"negotiated": false, "pacedRefused": false}, [], false, []]]"#;
        let remote = r#"[
            [{"modelData": {"name": "HEADLESS-1"}}, [], true, []],
            [{"modelData": {"name": "DP-1"}}, [], false, []],
            [{"modelData": null}, [], false, []]]"#;
        // A screen watched only over a network plays the intro slowly and then holds its picture.
        let still = r#"[
            [{"host": {"remoteFps": 0}, "remote": true}, [], true, []],
            [{"host": {"remoteFps": 2}, "remote": true}, [], false, []],
            [{"host": {"remoteFps": 0}, "remote": false}, [], false, []]]"#;
        let hold = r#"[
            [{"host": {"speed": 0.4}, "remoteStill": true}, [], true, []],
            [{"host": {"speed": 0}, "remoteStill": false}, [], true, []],
            [{"host": {"speed": 0.4}, "remoteStill": false}, [], false, []]]"#;
        let needs_rate = r#"[
            [{"outputActive": true, "hold": true, "warming": true}, [], true, []],
            [{"outputActive": true, "hold": true, "warming": false}, [], false, []],
            [{"outputActive": true, "hold": false, "warming": false}, [], true, []],
            [{"outputActive": false, "hold": false, "warming": true}, [], false, []]]"#;
        let rate = r#"[
            [{"host": {"fps": 60, "remoteFps": 0}, "remote": true, "remoteStill": true}, [], 5, []],
            [{"host": {"fps": 60, "remoteFps": 12}, "remote": true, "remoteStill": false}, [], 12, []],
            [{"host": {"fps": 60, "remoteFps": 12}, "remote": false, "remoteStill": false}, [], 60, []]]"#;
        let runs = |ready: bool, steps: u32, active: bool, wants: bool, pending: bool| {
            let all = [ready, steps == 0, active, wants, !pending];
            let host = json!({"fixedSteps": steps, "hasActiveOutput": active});
            let win = json!({"needsRate": wants, "hdrPending": pending});
            json!([{"ready": ready, "host": host, "win": win}, [], all == [true; 5], []])
        };
        let running = json!([
            runs(true, 0, true, true, false),
            runs(false, 0, true, true, false),
            runs(true, 9, true, true, false),
            runs(true, 0, false, true, false),
            runs(true, 0, true, false, false),
            runs(true, 0, true, true, true),
        ])
        .to_string();
        let frame = r#"[
            [{"win": {"callbacks": true, "running": true, "pacedSteps": 4, "advance": "@advance"}}, [],
              {"win.pacedSteps": 5}, ["advance"]],
            [{"win": {"callbacks": false, "running": true}}, [], null, []],
            [{"win": {"callbacks": true, "running": false}}, [], null, []]]"#;
        let wake = r#"[
            [{"running": true, "waiting": true, "callbacks": true, "win": {"update": "@update"}}, [],
              {"waiting": false}, ["update"]],
            [{"running": true, "waiting": true, "callbacks": false, "advance": "@advance"}, [],
              {"waiting": false}, ["advance"]],
            [{"running": false, "waiting": true}, [], null, []]]"#;
        // At 20 steps a second, a step is due 50 ms after the one before: (time now, paced by the compositor, a step
        // is still drawn, the rate was read again) and what comes of it.
        let advance = |now: u32,
                       paced: bool,
                       drawn: bool,
                       read: bool,
                       changed: Value,
                       calls: Value| {
            let host =
                json!({"introMs": 0, "simTime": "=7", "rechecked": read, "readRate": "@read"});
            let scope = json!({"running": true, "rate": 20, "callbacks": paced, "waiting": false,
                "lastMs": 1000, "dueMs": 1050, "hold": false, "warming": false, "host": host,
                "clock": {"stop": "=null"}, "Date": {"now": format!("={now}")}, "arm": "@wait",
                "ocean": {"requested": drawn, "fps": 1, "intro": 0, "step": "@step"},
                "win": {"update": "@update", "shownMs": 0}});
            json!([scope, [], changed, calls])
        };
        let due = |now: u32, next: u32, fps: u32| json!({"lastMs": now, "dueMs": next, "ocean.fps": fps, "ocean.intro": 1});
        let steps = json!([
            // Either the compositor or the own timer asks for the next one, never both.
            advance(1050, true, false, false, due(1050, 1100, 20), json!(["step", "update"])),
            advance(1050, false, false, false, due(1050, 1100, 20), json!(["step", "wait"])),
            // A little early is fine for the compositor only; much too early means nobody paces, so ask once.
            advance(1040, true, false, false, due(1040, 1100, 25), json!(["step", "update"])),
            advance(1040, false, false, false, Value::Null, json!(["wait"])),
            advance(1010, true, false, false, json!({"host.rechecked": true}), json!(["read", "wait"])),
            advance(1010, true, false, true, Value::Null, json!(["wait"])),
            // A missed step is not made up for.
            advance(1200, true, false, false, due(1200, 1250, 5), json!(["step", "update"])),
            advance(1050, true, true, false, json!({"waiting": true}), json!([])),
            [{"running": false}, [], null, []],
        ])
        .to_string();
        // Steps far above the rate mean nobody paces them: back to the timer, and try again later.
        let check = r#"[
            [{"win": {"pacedSteps": 94, "refusePacing": "@refuse"}, "host": {"fps": 30}}, [],
              {"win.pacedSteps": 0}, []],
            [{"win": {"pacedSteps": 96, "refusePacing": "@refuse"}, "host": {"fps": 30}}, [],
              {"win.pacedSteps": 0}, ["refuse"]]]"#;
        let refuse = r#"[
            [{"pacedRefused": false, "rate": 30, "modelData": {"name": "DP-1"}, "pacedRetry": {"restart": "@retry"},
              "console": {"warn": "@warn"}}, [60], {"pacedRefused": true}, ["warn", "retry"]]]"#;
        let mesh = "usr/share/mios/wallpaper/MeshGradient.qml";
        let half = r#"[[{"ocean": {"refFps": 30, "fps": 60}}, [], 0.5, []]]"#;
        let checks = "onTriggered: {\n                    const rate";
        qml_gives(&[
            (HOST, "function applyRate(", &rates),
            (HOST, "readonly property bool negotiated:", agreed),
            (HOST, "readonly property bool callbacks:", callbacks),
            (HOST, "readonly property bool remote:", remote),
            (HOST, "readonly property bool remoteStill:", still),
            (HOST, "readonly property bool hold:", hold),
            (HOST, "readonly property bool needsRate:", needs_rate),
            (HOST, "readonly property real rate:", rate),
            (HOST, "readonly property bool running:", &running),
            (HOST, "onAfterAnimating: {", frame),
            (HOST, "function wake(", wake),
            (HOST, "function advance(", &steps),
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
