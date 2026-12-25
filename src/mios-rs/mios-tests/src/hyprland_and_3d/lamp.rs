// AI-hint: Tests of the magic lamp: the wobbly plugin's C++ and its settings, and the dock that tells it where icons and minimized windows are.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/fixtures/dock-lamp/shell.qml, usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/hyprland/plugins/mios-wobbly/lamp.cpp
use crate::support::*;
use serde_json::{json, Value};
use std::{fs, process, thread::sleep, time::Duration, time::Instant};

const PLUGIN: &str = "usr/share/mios/hyprland/plugins/mios-wobbly";
const SHELL: &str = "usr/share/mios/quickshell";

/// A source file on one line with single spaces, so that indentation does not matter.
fn flat(path: &str) -> String {
    let words: Vec<_> = text(path).split_whitespace().collect();
    words.join(" ")
}

/// Minimize must ask the lamp and, without the plugin, move the window away without following it.
fn minimizes(action: &str, window: &str) -> Check {
    let lamp = format!("(hl.plugin.mios_lamp and hl.plugin.mios_lamp.minimize({window}) or ");
    let plain = "hl.dsp.window.move({workspace = \"special:minimized\"";
    has(action, &[&lamp, plain, "follow = false"])
}

/// The real dock in a private window-less shell. Its `sh` and `hyprctl` note every call.
struct Dock {
    dir: tempfile::TempDir,
    shell: process::Child,
}
impl Drop for Dock {
    fn drop(&mut self) {
        self.shell.kill().ok();
        self.shell.wait().ok();
    }
}
impl Dock {
    fn start(clients: &str, origins: Option<Value>) -> Result<Dock, Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let top = dir.path();
        for file in files(&format!(r"^{SHELL}/[^/]+\.qml$")) {
            write(&top.join("qs").join(&file[SHELL.len() + 1..]), text(file));
        }
        let shell = top.join("qs/shell.qml");
        write(&shell, text("tests/fixtures/dock-lamp/shell.qml"));
        write(&top.join("clients.json"), clients);
        write(&top.join("spawns"), "");
        fs::create_dir(top.join("run"))?;
        fs::set_permissions(top.join("run"), fs::Permissions::from_mode(0o700))?;
        for (name, then) in [("sh", "exec /bin/sh \"$@\""), ("hyprctl", "echo ok")] {
            let note = format!("echo \"{name} $*\" >> '{}/spawns'", top.display());
            let script = format!("#!/bin/bash\n{note}\n{then}\n");
            stand_in(&top.join("bin"), name, &script);
        }
        let dock = r#"{"pins_sync_ms": 0, "reorder_idle_ms": 400}"#;
        stand_in(top, "toml-get", &format!("#!/bin/bash\necho '{dock}'\n"));
        if let Some(origins) = origins {
            publish(top, &origins);
        }
        let path = std::env::var("PATH")?;
        let log = fs::File::create(top.join("log"))?;
        let mut command = process::Command::new("quickshell");
        command
            .arg("--path")
            .arg(&shell)
            .env_clear()
            .env("PATH", format!("{}/bin:{path}", top.display()))
            .env("HOME", top)
            .env("QT_QPA_PLATFORM", "offscreen")
            .stdout(log.try_clone()?)
            .stderr(log);
        for (name, file) in [
            ("XDG_RUNTIME_DIR", "run"),
            ("MIOS_DOCK_ICONS_JSON", "dock.json"),
            ("MIOS_LAMP_LAUNCH_JSON", "launch.json"),
            ("MIOS_DOCK_PREFS_JSON", "prefs.json"),
            ("MIOS_LAMP_MINIMIZED_JSON", "minimized.json"),
            ("MIOS_DOCK_FIXTURE_JSON", "clients.json"),
            ("MIOS_TOML_GET", "toml-get"),
        ] {
            command.env(name, top.join(file));
        }
        let shell = command.spawn()?;
        Ok(Dock { dir, shell })
    }
    fn call(&self, args: &[&str]) -> String {
        let shell = self.dir.path().join("qs/shell.qml");
        let done = run("quickshell")
            .args(["ipc", "--path", shell.to_str().unwrap(), "call", "docklamp"])
            .args(args)
            .env("XDG_RUNTIME_DIR", self.dir.path().join("run"))
            .limit(15)
            .done();
        done.map(|done| done.out.trim().into()).unwrap_or_default()
    }
    /// The state after a call; null while the shell does not answer.
    fn state(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.call(args)).unwrap_or_default()
    }
    fn wait(&self, what: &str, ready: impl Fn(&Value) -> bool) -> Result<Value, String> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let state = self.state(&["state"]);
            if ready(&state) {
                return Ok(state);
            }
            if Instant::now() > end {
                return Err(format!("no {what}: {state}\n{}", self.read("log")));
            }
            sleep(Duration::from_millis(100));
        }
    }
    fn written(&self) -> Result<Value, String> {
        self.wait("dock and launch files", |s| {
            s["write_count"].as_u64() >= Some(1) && s["launch_write_count"].as_u64() >= Some(1)
        })
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.dir.path().join(file)).unwrap_or_default()
    }
    fn json(&self, file: &str) -> Value {
        serde_json::from_str(&self.read(file)).unwrap_or_default()
    }
}

/// Replaces the plugin's list of minimized windows in one step, as the plugin does.
fn publish(dir: &std::path::Path, origins: &Value) {
    let body = json!({"version": 1, "minimized": origins}).to_string();
    write(&dir.join("new"), &body);
    fs::rename(dir.join("new"), dir.join("minimized.json")).unwrap();
}

fn window(address: &str, workspace: &str, monitor: &str) -> Value {
    json!({"address": address, "workspace": {"name": workspace}, "class": "a.b", "monitorName": monitor})
}

fn minimized(state: &Value) -> Vec<(&str, &str)> {
    let windows = state["minimized_windows"].as_array().unwrap().iter();
    windows
        .map(|w| {
            (
                w["address"].as_str().unwrap(),
                w["monitorName"].as_str().unwrap(),
            )
        })
        .collect()
}

pub const CASES: &[Case] = &[
    (
        "the minimize buttons ask the lamp and work without it",
        || {
            let find = |path: &[&str], key, value| {
                let mut rows = setting(path).as_array().unwrap().iter();
                let row = rows.find(|row| row.get(key).and_then(|v| v.as_str()) == Some(value));
                row.unwrap_or_else(|| panic!("no {value} in {path:?}"))["action"]
                    .as_str()
                    .unwrap()
            };
            let bar = find(&["desktop", "hyprland", "hyprbars", "buttons"], "icon", "–");
            let phone = find(
                &["desktop", "mobile", "window_controls"],
                "label",
                "Minimize",
            );
            minimizes(bar, "")?;
            minimizes(phone, r#"{window = "address:{address}"}"#)?;
            assert!(minimizes(&bar.replace("hl.plugin.mios_lamp and", ""), "").is_err());
            assert!(minimizes(&bar.replace(", follow = false", ""), "").is_err());
            Ok(())
        },
    ),
    (
        "the plugin knows every lamp and wobble setting it is given",
        || {
            let sources = [
                text(&format!("{PLUGIN}/main.cpp")),
                text(&format!("{PLUGIN}/lamp.cpp")),
            ]
            .concat();
            let key = regex::Regex::new(r#"\["(\w+)"\] = [^{]"#)?;
            for name in ["mios_lamp", "mios_wobbly"] {
                let lua = text("usr/share/mios/hyprland/hyprland.lua");
                let table = lua.split_once(&format!("[\"{name}\"] = {{")).unwrap().1;
                let keys: Vec<_> = key
                    .captures_iter(table.split_once('}').unwrap().0)
                    .map(|c| c[1].to_string())
                    .collect();
                assert!(keys.len() >= 8, "{name}: {keys:?}");
                for key in keys {
                    has(&sources, &[&format!("\"plugin:{name}:{key}\"")])?;
                }
            }
            Ok(())
        },
    ),
    (
        "the wobble and lamp models pass their own C++ tests",
        || {
            if !installed("make") || !installed("g++") {
                return skip("make or g++ missing");
            }
            let dir = tempfile::tempdir()?;
            let out = run("make")
                .args(["-j2", "-C", PLUGIN, "test"])
                .env("TMPDIR", dir.path())
                .limit(110)
                .ok()?;
            has(&out, &["passed", "OK (0 failures)"])
        },
    ),
    (
        "a wobbling window keeps its brightness while its glass fades",
        || {
            let main = flat(&format!("{PLUGIN}/main.cpp"));
            has(&main, &[
            "uniform float uGain;",
            "clamp(texture(uTex, vUV) * uGain, 0.0, 1.0)",
            "const float gain = 1.0f / std::max(s->paneFade, 0.05f);",
            "glUniform1f(g_locGain, gain);",
            "const float paneMin = std::clamp((float)g_cfg.paneFade->value(), 0.05f, 1.0f);",
            "s.paneFade = paneMin >= 1.0f ? 1.0f : (float)MiosLamp::wobblePaneFade(dev, paneMin, 2.0);",
            "alpha(Desktop::View::WINDOW_ALPHA_LAYOUT)->setValueAndWarp(s.paneFade);",
            "g_cfg.flipY, g_cfg.paneFade})",
        ])?;
            assert!(
                regex::Regex::new(r#""plugin:mios_wobbly:pane_fade", "[^"]*", 1\.F\)"#)?
                    .is_match(&main),
                "full-strength glass by default"
            );
            lacks(
                &main,
                &["const float gain = 1.0f;", "glUniform1f(g_locGain, 1.0f);"],
            )
        },
    ),
    // No compositor runs here, so these hold the source to fixes that were each made for a real fault.
    (
        "minimize and restore keep their fixes in the plugin",
        || {
            let lamp = flat(&format!("{PLUGIN}/lamp.cpp"));
            for (count, line) in [
            (2, "rec.geometry = CBox{w->positionAnimation()->goal(), w->sizeAnimation()->goal()}; rec.timeMs = epochMs();"),
            (2, "recordFullLayout(rec);"),
            (2, "recordTiles(w);"),
            (6, "publishMinimized();"),
        ] {
            assert_eq!(lamp.matches(line).count(), count, "{line}");
        }
            has(&lamp, &[
            // the window's workspace and output move together
            "w->m_workspace->m_monitor = target;",
            "w->m_monitor = target;",
            "syncWorkspaceMonitor(w, origMon, nullptr, true);",
            "syncWorkspaceMonitor(w, m.originMonitor.lock(), nullptr, true);",
            "syncWorkspaceMonitor(w, mon, nullptr, true);",
            // the exact tiling comes back, and guesses are only for when it cannot
            "doRestoreMoves(*s, w); g_lamps.emplace(w.get(), std::move(s));",
            "dynamic_cast<Layout::Tiled::CDwindleAlgorithm*>",
            "const bool treeRestored = applyTiles(s.workspaceTo, w);",
            "if (!treeRestored && g_layoutManager && !desiredBoxes.empty()) {",
            "if (!ok) { for (const auto& b : backup) {",
            "if (splitDesired.x >= pDesired.x + pDesired.w - 8.0) { dir = 'r'; } else if (pDesired.x >= splitDesired.x + splitDesired.w - 8.0) { dir = 'l';",
            r#"dispatch(std::format("hl.dsp.window.swap({{direction = \"{}\", window = \"{}\"}})", swapDir, sel));"#,
            "if (sib && sib != w && sib->mapped() && sib->m_workspace == targetWs && !sib->isFloating()) { sib->positionAnimation()->warp(); sib->sizeAnimation()->warp();",
            r#"continue; // Do NOT overwrite with "slot", "edge", or "fallback""#,
            // the list for the dock is replaced in one step, and only when it changed
            "if (body == g_publishedMinimized) return;",
            "if (std::rename(tmp.c_str(), path.c_str()) != 0) {",
            "if (std::erase_if(g_minimized, [&](const SMinimized& m) { return m.window.get() == w.get(); }) > 0)",
        ])?;
            // a dispatcher string from the old config format is an error that nothing reports
            lacks(&lamp, &["dispatch(\"swapwindow", "if (false &&"])
        },
    ),
    (
        "the dock and the plugin share their files, with no process per event",
        || {
            let dock = text("usr/share/mios/quickshell/DockLamp.qml");
            let lamp = text(&format!("{PLUGIN}/lamp.cpp"));
            for file in [
                "mios-dock-icons.json",
                "mios-lamp-launch.json",
                "mios-lamp-minimized.json",
            ] {
                has(dock, &[&format!("(runtimeDir + \"/{file}\")")])?;
                assert!(
                    regex::Regex::new(&format!(r#"runtimePath\(g_cfg\.\w+, "{file}"\)"#))?
                        .is_match(lamp),
                    "{file}"
                );
            }
            has(lamp, &["\"plugin:mios_lamp:minimized_file\""])?;
            lacks(dock, &["\"mios-lamp\", \"status\""])?;
            let part = |kind: &str, name: &str| -> Result<&str, String> {
                let start = format!("property {kind} {name}: {kind} {{");
                let body = dock.split_once(&start).ok_or(format!("no {start}"))?.1;
                Ok(body.split_once("\n    }").unwrap().0)
            };
            has(part("FileView", "dockWriter")?, &["atomicWrites: true"])?;
            has(part("FileView", "launchWriter")?, &["blockWrites: true"])?;
            has(part("FileView", "minimizedView")?, &["watchChanges: true"])?;
            for timer in ["refreshFast", "refreshSettled", "refreshAfterLamp"] {
                lacks(part("Timer", timer)?, &["running = true", "Status"])?;
            }
            Ok(())
        },
    ),
    (
        "a minimized window's dock tile shows it once and restores it from there",
        || {
            has(text(&format!("{SHELL}/Sidebar.qml")), &[
            "DockLamp.restore(addr, \"minimized\", rect)",
            "readonly property var allMinimizedTiles:",
            "return dock.allMinimizedTiles.filter(m => !dock.dockApps.some(e => root.ownsClass(e, m.appId) || root.ownsClass(e, m.initialClass)))",
            "return dock.allMinimizedTiles.find(m => root.ownsClass(entry, m.appId) || root.ownsClass(entry, m.initialClass))",
        ])?;
            lacks(
                text(&format!("{SHELL}/Sidebar.qml")),
                &[
                    "DockLamp.restore(addr, \"icon\", rect)",
                    "if (root.isToplevelMinimized(t)) return",
                ],
            )?;
            has(text(&format!("{SHELL}/DockLamp.qml")), &[
            "const isSpecial = wsName.startsWith(\"special:\") || tlWsName.startsWith(\"special:\")",
        ])
        },
    ),
    ("rearranging the dock ends by itself", || {
        assert!(setting(&["desktop", "dock", "reorder_idle_ms"]).as_integer() > Some(0));
        has(
            text(&format!("{SHELL}/DockConfig.qml")),
            &["reorderIdleMs: num(table, \"reorder_idle_ms\""],
        )?;
        let dock = text(&format!("{SHELL}/DockLamp.qml"));
        has(dock, &["Timer { interval: DockConfig.reorderIdleMs; running: lamp.reorderMode; onTriggered: lamp.reorderMode = false }"])?;
        let moving = dock.split_once("function movePin(").unwrap().1;
        has(
            moving.split_once("\n    }").unwrap().0,
            &["lamp.touchReorder()"],
        )
    }),
    (
        "the dock's QML files parse, and a broken one does not",
        || {
            let packaged = "/usr/lib64/qt6/bin/qmllint";
            let lint = if installed("qmllint") {
                "qmllint"
            } else {
                packaged
            };
            if lint == packaged && !std::path::Path::new(packaged).is_file() {
                return skip("qmllint missing");
            }
            for file in ["DockLamp.qml", "Sidebar.qml", "Config.qml"] {
                let args = ["-I", "/usr/lib64/qt6/qml", file];
                let done = run(lint).args(args).dir(&repo().join(SHELL)).done()?;
                lacks(&(done.out + &done.err), &["[syntax]", "Error:"])
                    .map_err(|e| format!("{file}: {e}"))?;
            }
            let dir = tempfile::tempdir()?;
            write(
                &dir.path().join("Broken.qml"),
                "import QtQuick\nItem { property var rect: [1, 2, }\n",
            );
            let done = run(lint).args(["Broken.qml"]).dir(dir.path()).done()?;
            has(&(done.out + &done.err), &["[syntax]"])
        },
    ),
    ("the dock tells the plugin where everything is", || {
        if !installed("quickshell") {
            return skip("quickshell missing");
        }
        let clients = [
            window("0xdeadbeef01", "special:minimized", "PHONE"),
            window("0x12345678", "1", "DESK"),
        ];
        let dock = Dock::start(&json!({"clients": clients}).to_string(), None)?;
        let state = dock.written()?;
        assert_eq!(minimized(&state), [("0xdeadbeef01", "PHONE")]);
        let file = dock.json("dock.json");
        assert_eq!(file["version"], 1);
        let outputs = &file["outputs"];
        let hidden = json!([816, 1016, 288, 56]);
        for (at, want) in [
            ("/DESK/visible", json!(true)),
            ("/DESK/edge", json!("bottom")),
            ("/DESK/dock_rect", hidden.clone()),
            ("/DESK/edge_rect", json!([816, 1078, 288, 2])),
            ("/DESK/icons/0/rect", json!([880, 1016, 48, 56])),
            ("/DESK/icons/1/rect", json!([936, 1016, 48, 56])),
            ("/DESK/icons/2/rect", json!([992, 1016, 48, 56])),
            ("/DESK/icons/3/rect", json!([1048, 1016, 48, 56])),
            ("/DESK/minimized_slot", json!([1104, 1016, 48, 56])),
            // an icon under the pointer grows around its middle, its neighbour stays
            ("/HOVER/icons/0/rect", json!([877, 1012, 55, 64])),
            ("/HOVER/icons/1/rect", json!([936, 1016, 48, 56])),
            ("/HIDDEN/visible", json!(false)),
            ("/HIDDEN/dock_rect", hidden),
            ("/HIDDEN/edge_rect", json!([816, 1078, 288, 2])),
            ("/PHONE/dock_rect", json!([2128, 872, 176, 56])),
            ("/PHONE/icons/0/rect", json!([2192, 872, 48, 56])),
            (
                "/PHONE/minimized",
                json!([{"address": "0xdeadbeef01", "rect": [2248, 872, 48, 56]}]),
            ),
            ("/REMOTE-PHONE/dock_rect", json!([3330, 1920, 440, 140])),
            ("/REMOTE-PHONE/icons/0/rect", json!([3490, 1920, 120, 140])),
            (
                "/REMOTE-PHONE/minimized",
                json!([{"address": "0xdeadbeef01", "rect": [3630, 1920, 120, 140]}]),
            ),
        ] {
            assert_eq!(outputs.pointer(at), Some(&want), "{at}");
        }
        assert_eq!(outputs["DESK"]["icons"].as_array().map(Vec::len), Some(4));
        // the launch from 15 seconds ago is gone
        let launches = dock.json("launch.json")["pending"].clone();
        assert_eq!(launches.as_array().map(Vec::len), Some(1), "{launches}");
        assert_eq!(launches[0]["app_id"], "org.gnome.Nautilus");
        assert_eq!(launches[0]["rect"], json!([992, 1016, 48, 56]));
        assert!(launches[0]["classes"]
            .as_array()
            .unwrap()
            .contains(&json!("nautilus")));

        let window = r#"{window = "address:0xdeadbeef01"}"#;
        let away = dock.call(&["minimize", "0xdeadbeef01"]);
        minimizes(&away, window)?;
        has(
            &away,
            &[
                r#"hl.dsp.window.move({workspace = "special:minimized", window = "address:0xdeadbeef01", follow = false})"#,
            ],
        )?;
        has(
            &dock.call(&["restore", "0xdeadbeef01", "minimized"]),
            &[
                r#"hl.plugin.mios_lamp and hl.plugin.mios_lamp.restore({window = "address:0xdeadbeef01", source = "minimized"})"#,
                r#"hl.dsp.window.move({workspace = "e+0", window = "address:0xdeadbeef01"})"#,
            ],
        )?;
        assert!(dock.state(&["state"])["restoring_windows"]["0xdeadbeef01"].is_object());
        Ok(())
    }),
    ("pins and stars keep their order and are saved", || {
        if !installed("quickshell") {
            return skip("quickshell missing");
        }
        let dock = Dock::start("{}", None)?;
        dock.written()?;
        for (list, call, want) in [
            (
                "custom_pinned",
                &["pin", "mios-terminal.desktop"][..],
                json!(["mios-terminal"]),
            ),
            (
                "custom_pinned",
                &["pin", "mios-zen.desktop"],
                json!(["mios-terminal", "mios-zen"]),
            ),
            (
                "custom_pinned",
                &["movePin", "mios-zen", "-1"],
                json!(["mios-zen", "mios-terminal"]),
            ),
            (
                "custom_pinned",
                &["unpin", "mios-zen"],
                json!(["mios-terminal"]),
            ),
            (
                "starred_apps",
                &["star", "org.gnome.Nautilus.desktop"],
                json!(["org.gnome.Nautilus"]),
            ),
            (
                "starred_apps",
                &["star", "mios-portal.desktop"],
                json!(["org.gnome.Nautilus", "mios-portal"]),
            ),
            (
                "starred_apps",
                &["moveStar", "mios-portal", "-1"],
                json!(["mios-portal", "org.gnome.Nautilus"]),
            ),
            (
                "starred_apps",
                &["unstar", "org.gnome.Nautilus"],
                json!(["mios-portal"]),
            ),
            ("reorder_mode", &["setReorderMode", "true"], json!(true)),
            ("reorder_mode", &["setReorderMode", "false"], json!(false)),
            ("reorder_mode", &["setReorderMode", "true"], json!(true)),
        ] {
            assert_eq!(dock.state(call)[list], want, "{call:?}");
        }
        dock.wait("end of rearranging", |s| s["reorder_mode"] == json!(false))?;
        dock.wait("saved pins", |s| {
            s["prefs_write_count"].as_u64() >= Some(2)
                && dock.json("prefs.json")["starred"] == json!(["mios-portal"])
        })?;
        assert_eq!(dock.json("prefs.json")["pinned"], json!(["mios-terminal"]));
        Ok(())
    }),
    (
        "a minimized window belongs to the output the plugin names",
        || {
            if !installed("quickshell") {
                return skip("quickshell missing");
            }
            // Hyprland reports one output for both, whichever window was minimized last.
            let clients = ["0xa0a0", "0xb0b0"].map(|a| window(a, "special:minimized", "DESK"));
            let clients = json!({"clients": clients}).to_string();
            let origins = |b: &str| json!([{"address": "0xa0a0", "monitor": "DESK"}, {"address": "0xb0b0", "monitor": b}]);
            let shared = [("0xa0a0", "DESK"), ("0xb0b0", "DESK")];
            let dock = Dock::start(&clients, Some(origins("PHONE")))?;
            let named = |output: &'static str| {
                move |s: &Value| {
                    s["plugin_origin"]["0xb0b0"] == output
                        && s["minimized_windows"].as_array().map(Vec::len) == Some(2)
                }
            };
            assert_eq!(
                minimized(&dock.wait("origin", named("PHONE"))?),
                [("0xa0a0", "DESK"), ("0xb0b0", "PHONE")]
            );
            // the phone went away: the plugin rewrites its list, and the running dock sees it
            publish(dock.dir.path(), &origins("DESK"));
            assert_eq!(minimized(&dock.wait("new origin", named("DESK"))?), shared);
            lacks(&dock.read("spawns"), &["mios-lamp"])?;

            // without the plugin's list, or with a broken one, the reported output counts
            let dock = Dock::start(&clients, None)?;
            dock.written()?;
            for broken in [false, true] {
                if broken {
                    write(&dock.dir.path().join("minimized.json"), "{not json");
                }
                sleep(Duration::from_secs(1));
                let state = dock.state(&["state"]);
                assert_eq!(state["plugin_origin"], json!({}), "broken: {broken}");
                assert_eq!(minimized(&state), shared, "broken: {broken}");
            }
            Ok(())
        },
    ),
    ("launches are on disk at once and start no process", || {
        if !installed("quickshell") {
            return skip("quickshell missing");
        }
        let dock = Dock::start("{}", None)?;
        dock.written()?;
        for _ in 0..5 {
            dock.call(&["launch", "org.gnome.Nautilus.desktop", "DESK"]);
        }
        dock.wait("six launches", |_| {
            dock.json("launch.json")["pending"].as_array().map(Vec::len) == Some(6)
        })?;
        assert_eq!(dock.json("dock.json")["version"], 1);
        lacks(
            &dock.read("spawns"),
            &["dock.json", "launch.json", "mios-lamp"],
        )?;
        // the note taker works: saving pins does run a shell
        dock.call(&["pin", "mios-terminal.desktop"]);
        dock.wait("saved pin", |s| s["prefs_write_count"].as_u64() >= Some(1))?;
        has(&dock.read("spawns"), &["sh -c", "prefs.json"])
    }),
    ("broken window data and addresses do nothing", || {
        if !installed("quickshell") {
            return skip("quickshell missing");
        }
        let dock = Dock::start("{malformed json", None)?;
        assert_eq!(dock.written()?["minimized_windows"], json!([]));
        for address in [r#"0x12"; os.execute("bad")"#, "0x12\n", "0xZZ", " "] {
            for call in [
                &["minimize", address][..],
                &["restore", address, "minimized"],
            ] {
                assert_eq!(dock.call(call), "error: invalid address", "{call:?}");
            }
        }
        assert_eq!(dock.state(&["state"])["last_dispatched"], "");
        Ok(())
    }),
];
