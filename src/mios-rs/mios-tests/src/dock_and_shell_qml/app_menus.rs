// AI-hint: App menus, launching and window capture, as rows of the dock_and_shell_qml table.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    os::unix::{net::UnixListener, net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const SHELL: &str = "usr/share/mios/quickshell";
const PLUGIN: &str = "usr/share/mios/hyprland/plugins/mios-appmenu";

fn fixture(name: &str) -> &'static str {
    text(&format!(
        "src/mios-rs/mios-tests/fixtures/dock_and_shell_qml/{name}"
    ))
}

/// Waits until `get` gives something; after a minute it fails with `what`.
fn wait<T>(what: &str, mut get: impl FnMut() -> Option<T>) -> Result<T, String> {
    let start = Instant::now();
    loop {
        if let Some(found) = get() {
            return Ok(found);
        }
        if start.elapsed() > Duration::from_secs(60) {
            return Err(format!("never came: {what}"));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

// ---- the menu exporter on a bus of its own, beside a stand-in compositor ----

/// miosd from the places tools/lib/miosd.sh looks in.
fn miosd_program() -> Option<PathBuf> {
    let named = std::env::var_os("MIOS_MIOSD_BIN").map(PathBuf::from);
    let native = std::env::var_os("MIOS_NATIVE_BIN_DIR").map(|dir| Path::new(&dir).join("miosd"));
    let built = [
        "release",
        "x86_64-unknown-linux-musl/release",
        "aarch64-unknown-linux-musl/release",
        "debug",
    ]
    .map(|kind| repo().join("src/mios-rs/target").join(kind).join("miosd"));
    let image = PathBuf::from("/usr/bin/miosd");
    (named.into_iter().chain(native).chain(built).chain([image]))
        .find(|path| path.is_file())
        .and_then(|path| path.canonicalize().ok())
}

/// A session with its own bus, runtime folder and stand-in compositor. Everything it started ends with it.
struct Desk {
    dir: tempfile::TempDir,
    running: Vec<Child>,
    /// What the compositor answers, by request.
    answers: Arc<Mutex<HashMap<String, Value>>>,
    listeners: Arc<Mutex<Vec<UnixStream>>>,
    env: Vec<(String, String)>,
}
impl Drop for Desk {
    fn drop(&mut self) {
        for child in self.running.iter_mut().rev() {
            let group = format!("-{}", child.id());
            Command::new("kill")
                .args(["-KILL", "--", &group])
                .stderr(Stdio::null())
                .status()
                .ok();
            child.wait().ok();
        }
    }
}
impl Desk {
    fn new(miosd: &Path) -> Result<Desk, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        // miosd picks its command by its own file name, and a build may be called something else.
        std::os::unix::fs::symlink(miosd, dir.path().join("miosd"))?;
        let runtime = dir.path().to_owned();
        let bus = format!("unix:path={}", runtime.join("bus").display());
        // No service folders, so nothing is started by name.
        write(
            &runtime.join("bus.conf"),
            &format!(
                "<busconfig><type>session</type><listen>{bus}</listen><policy context=\"default\">\
                 <allow send_destination=\"*\"/><allow receive_sender=\"*\"/><allow own=\"*\"/></policy></busconfig>"
            ),
        );
        let hypr = runtime.join("hypr/desk");
        fs::create_dir_all(&hypr)?;
        let answers: Arc<Mutex<HashMap<String, Value>>> = Arc::default();
        let listeners: Arc<Mutex<Vec<UnixStream>>> = Arc::default();
        let (requests, events) = (
            UnixListener::bind(hypr.join(".socket.sock"))?,
            UnixListener::bind(hypr.join(".socket2.sock"))?,
        );
        let known = answers.clone();
        thread::spawn(move || {
            for mut stream in requests.incoming().flatten() {
                let mut request = [0; 256];
                let size = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..size]);
                if let Some(answer) = known.lock().unwrap().get(&*request) {
                    stream.write_all(answer.to_string().as_bytes()).ok();
                }
            }
        });
        let waiting = listeners.clone();
        thread::spawn(move || {
            for stream in events.incoming().flatten() {
                waiting.lock().unwrap().push(stream);
            }
        });
        let home = runtime.display().to_string();
        let mut desk = Desk {
            dir,
            running: Vec::new(),
            answers,
            listeners,
            env: [
                ("HOME", &*home),
                ("XDG_RUNTIME_DIR", &home),
                ("HYPRLAND_INSTANCE_SIGNATURE", "desk"),
                ("DBUS_SESSION_BUS_ADDRESS", &bus),
                ("LC_ALL", "C.UTF-8"),
            ]
            .map(|(name, value)| (name.into(), value.into()))
            .to_vec(),
        };
        let conf = format!("--config-file={}", desk.path("bus.conf").display());
        desk.start("dbus-daemon", &["--nofork", &conf])?;
        wait("the bus", || desk.path("bus").exists().then_some(()))?;
        Ok(desk)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    /// Starts a program of this session; its number.
    fn start(&mut self, program: &str, args: &[&str]) -> Result<u32, String> {
        let log = fs::File::create(self.path(&format!("{}.log", self.running.len())))
            .map_err(|e| e.to_string())?;
        let child = Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| e.to_string())?)
            .stderr(log)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{program}: {e}"))?;
        let number = child.id();
        self.running.push(child);
        Ok(number)
    }
    fn logs(&self) -> String {
        (0..self.running.len())
            .filter_map(|n| fs::read_to_string(self.path(&format!("{n}.log"))).ok())
            .collect()
    }
    fn answer(&self, request: &str, value: Value) {
        self.answers.lock().unwrap().insert(request.into(), value);
    }
    fn event(&self, line: &str) {
        for stream in self.listeners.lock().unwrap().iter_mut() {
            writeln!(stream, "{line}").ok();
        }
    }
    fn focus(&self, class: &str, address: &str, pid: u32, title: &str) {
        let window = json!({"address": address, "class": class, "pid": pid, "title": title,
            "stableId": address.trim_start_matches("0x"), "xwayland": false});
        self.answer("j/activewindow", window);
        self.event(&format!("activewindowv2>>{address}"));
    }
    fn exporter(&mut self) -> Check {
        let miosd = self.path("miosd").display().to_string();
        self.start(&miosd, &["appmenu", "serve"])?;
        wait("the exporter at the compositor", || {
            (!self.listeners.lock().unwrap().is_empty()).then_some(())
        })
        .map_err(|e| format!("{e}\n{}", self.logs()))?;
        Ok(())
    }
    /// The exported menus once they fit.
    fn exported(&self, what: &str, fits: impl Fn(&Value) -> bool) -> Result<Value, String> {
        let read = || {
            let text = fs::read_to_string(self.path("mios/appmenu.json")).ok()?;
            serde_json::from_str::<Value>(&text).ok()
        };
        wait(what, || read().filter(&fits))
            .map_err(|e| format!("{e}; last: {:?}\n{}", read(), self.logs()))
    }
    fn activate(&self, app: &str, id: &str, window: &str) -> Run {
        let run =
            run(self.path("miosd")).args(["appmenu", "activate", app, id, "--window", window]);
        self.with_env(run)
    }
    fn with_env(&self, run: Run) -> Run {
        let env = self.env.iter();
        env.fold(run, |run, (name, value)| run.env(name, value))
    }
    /// The lines an app wrote to its file, once there are this many.
    fn marks(&self, file: &str, count: usize) -> Result<Vec<String>, String> {
        let read = || fs::read_to_string(self.path(file)).unwrap_or_default();
        wait(&format!("{count} lines from {file}"), || {
            let lines: Vec<String> = read().lines().map(String::from).collect();
            (lines.len() >= count).then_some(lines)
        })
        .map_err(|e| format!("{e}; it has {:?}\n{}", read(), self.logs()))
    }
}

/// Every item in the menus as "label | state | shortcut", submenus indented; `+` starts a section, `-` is disabled.
fn outline(snapshot: &Value) -> Vec<String> {
    fn add(items: &Value, indent: &str, out: &mut Vec<String>) {
        for item in items.as_array().into_iter().flatten() {
            let of = |key: &str| item[key].as_str().unwrap_or("").to_string();
            let is = |key: &str| item[key] == json!(true);
            let mut line = format!("{indent}{}", of("label"));
            if let Some(toggle) = item["toggle"].as_str() {
                line += &format!(" | {toggle} {}", if is("checked") { "on" } else { "off" });
            }
            if item["shortcut"].is_string() {
                line += &format!(" | {}", of("shortcut"));
            }
            if is("separator_before") {
                line = format!("+{line}");
            }
            if item["enabled"] == json!(false) {
                line = format!("-{line}");
            }
            out.push(line);
            for key in ["items", "submenu"] {
                add(&item[key], &format!("{indent}  "), out);
            }
        }
    }
    let mut out = Vec::new();
    add(&snapshot["menus"], "", &mut out);
    out
}
/// The id of the item with this label.
fn id_of(menus: &Value, label: &str) -> String {
    fn find<'a>(items: &'a Value, label: &str) -> Option<&'a Value> {
        items.as_array()?.iter().find_map(|item| {
            if item["label"] == json!(label) {
                return Some(&item["id"]);
            }
            find(&item["items"], label).or_else(|| find(&item["submenu"], label))
        })
    }
    let id = find(&menus["menus"], label).and_then(Value::as_str);
    id.unwrap_or_else(|| panic!("no {label} in {menus}")).into()
}
/// Compiles a fixture against these pkg-config packages; None when they are not installed.
fn compiled(
    desk: &Desk,
    source: &str,
    packages: &[&str],
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let found = run("pkg-config")
        .args(["--cflags", "--libs"])
        .args(packages)
        .done()?;
    if found.code != 0 {
        return Ok(None);
    }
    let program = desk.path("app").display().to_string();
    let path = repo()
        .join("src/mios-rs/mios-tests/fixtures/dock_and_shell_qml")
        .join(source);
    let compiler = if source.ends_with(".c") { "gcc" } else { "g++" };
    run(compiler)
        .args(["-fPIC", "-w", "-o", &program])
        .args([&path])
        .args(found.out.split_whitespace())
        .limit(240)
        .ok()?;
    Ok(Some(program))
}

/// The outline of the menubar both fixture apps have.
fn menubar(open: &str, one_txt: &str, grid: &str, zoom: [&str; 2]) -> Vec<String> {
    let lines = [
        "File",
        &format!("  {open}"),
        "  Recent",
        &format!("    {one_txt}"),
        "-+  Disabled Item",
        "View",
        &format!("  Show Grid | check {grid}"),
        &format!("+  Zoom 100% | radio {}", zoom[0]),
        &format!("  Zoom 200% | radio {}", zoom[1]),
    ];
    lines.map(String::from).to_vec()
}

fn qt_menus() -> Check {
    let Some(miosd) = miosd_program() else {
        return skip("miosd is not built");
    };
    for program in ["dbus-daemon", "g++", "gdbus", "pkg-config", "weston"] {
        if !installed(program) {
            return skip(format!("{program} is not installed"));
        }
    }
    let accessibility = "/usr/libexec/at-spi-bus-launcher";
    if !Path::new(accessibility).is_file() {
        return skip("at-spi-bus-launcher is not installed");
    }
    let mut desk = Desk::new(&miosd)?;
    let Some(app) = compiled(&desk, "appmenu_qt.cpp", &["Qt6Widgets", "Qt6DBus"])? else {
        return skip("the Qt 6 headers are not installed");
    };
    desk.start(accessibility, &["--launch-immediately"])?;
    let ask = |desk: &Desk, args: &str| desk.with_env(run("gdbus").args(args.split(' '))).ok();
    wait("the accessibility bus", || {
        let owner = "call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.NameHasOwner org.a11y.Bus";
        ask(&desk, owner)
            .ok()
            .filter(|answer| answer.contains("true"))
    })?;
    let display = "--backend=headless --socket=desk --idle-time=0 --no-config";
    desk.start("weston", &display.split(' ').collect::<Vec<_>>())?;
    wait("the display", || desk.path("desk").exists().then_some(()))?;
    desk.env.push(("WAYLAND_DISPLAY".into(), "desk".into()));
    desk.env.push(("QT_QPA_PLATFORM".into(), "wayland".into()));
    desk.exporter()?;
    let act = |desk: &Desk, menus: &Value, label: &str| {
        let window = menus["address"].as_str().unwrap();
        desk.activate("org.mios.Qt", &id_of(menus, label), window)
    };

    let marks = desk.path("marks").display().to_string();
    let pid = desk.start(&app, &[&marks])?;
    let service = desk.marks("marks", 1)?.remove(0);
    desk.focus("org.mios.Qt", "0x1", pid, "Main window");
    let shown = |grid| {
        menubar(
            "Open | Ctrl+O",
            "one.txt",
            &format!("{grid} | Ctrl+G"),
            ["on", "off"],
        )
    };
    let menus = desk.exported("the app's menus", |s| outline(s) == shown("on"))?;
    assert_eq!([&menus["source"], &menus["address"]], ["dbusmenu", "0x1"]);
    assert_ne!(menus["binding"], "kde-appmenu");

    // Qt numbers its menubars; the compositor learns the path from the window.
    let nodes = ask(
        &desk,
        &format!("introspect --session --dest {service} --object-path /MenuBar"),
    )?;
    let number = regex::Regex::new(r"node (\d+)")?
        .captures(&nodes)
        .ok_or("no /MenuBar")?;
    let path = format!("/MenuBar/{}", &number[1]);
    let binding = |address: &str, pid: u32| json!({"version": 1, "menus": [{"address": address, "pid": pid, "service": service, "path": path}]});
    desk.answer("j/mios-appmenu", binding("0x1", pid));
    desk.event("miosappmenu>>0x1");
    let menus = desk.exported("the compositor's binding", |s| {
        s["binding"] == "kde-appmenu"
    })?;
    assert_eq!(outline(&menus), shown("on"));
    act(&desk, &menus, "Show Grid").ok()?;
    act(&desk, &menus, "Disabled Item").refused("disabled")?;
    assert_eq!(desk.marks("marks", 2)?[1..], ["Show Grid off"]);
    desk.exported("the new state", |s| outline(s) == shown("off"))?;

    // The second window has no menubar, and another process may not claim one that is not its own.
    desk.focus("org.mios.Qt", "0x2", pid, "Tool window");
    let tool = desk.exported("the tool window", |s| s["address"] == "0x2")?;
    assert_eq!(tool["menus"], json!([]));
    let bare = desk.start("sleep", &["300"])?;
    desk.answer("j/mios-appmenu", binding("0x3", bare));
    desk.focus("org.mios.Bare", "0x3", bare, "Bare");
    let bare = desk.exported("the bare app", |s| s["address"] == "0x3")?;
    assert_eq!(bare["menus"], json!([]));

    // A menubar drawn inside the window is only there for accessibility. Qt names no toggles or shortcuts to it.
    let own = desk.path("own").display().to_string();
    let pid = desk.start(&app, &[&own, "own"])?;
    desk.marks("own", 1)?;
    desk.focus("org.mios.Qt", "0x4", pid, "Main window");
    let menus = desk.exported("the accessible menus", |s| {
        s["address"] == "0x4" && !outline(s).is_empty()
    })?;
    assert_eq!([&menus["source"], &menus["binding"]], ["accessibility"; 2]);
    let plain = "File|  Open|  Recent|-+  Disabled Item|View|  Show Grid|+  Zoom 100%|  Zoom 200%";
    assert_eq!(outline(&menus).join("|"), plain);
    act(&desk, &menus, "Show Grid").ok()?;
    assert_eq!(desk.marks("own", 2)?[1..], ["Show Grid off"]);
    Ok(())
}

// ---- the menus in the top bar, launching and the capture glow ----

/// Runs the menu bar's own tests on the shipped AppMenu.qml, or on a broken copy.
fn app_menu(change: fn(String) -> String) -> Result<Option<Done>, Box<dyn std::error::Error>> {
    if !installed("qmltestrunner") {
        return Ok(None);
    }
    let dir = tempfile::tempdir()?;
    for file in fixture("app_menu.bundle").split("//// ").skip(1) {
        let (path, content) = file.split_once('\n').unwrap();
        write(&dir.path().join(path), content);
    }
    // The stand-in surface is a plain item: no layer settings, no screen edges, and a `top` of its own.
    let layer = regex::Regex::new(r"(?m)^    (WlrLayershell\.\w+|anchors\.(top|left)): .*$")?;
    let source = text(&format!("{SHELL}/AppMenu.qml"));
    let menu = layer.replace_all(source, "");
    let menu = regex::Regex::new(r"(property var |menus\.|: |\? )top\b([:); ]|\.appId)")?
        .replace_all(&menu, "${1}focused$2");
    let menu = change(menu.into_owned());
    write(&dir.path().join("AppMenu.qml"), &menu);
    let run = run("qmltestrunner")
        .args(["-silent", "-import", ".", "-input", "tst_appmenu.qml"])
        .env("QT_QPA_PLATFORM", "offscreen")
        .env("QT_QUICK_BACKEND", "software")
        .env("QT_FORCE_STDERR_LOGGING", "1")
        .dir(dir.path());
    run.done().map(Some)
}

pub const CASES: &[Case] = &[
    (
        "a GTK app's menubar is exported with its states, follows them and takes activations",
        || {
            let Some(miosd) = miosd_program() else {
                return skip("miosd is not built");
            };
            for program in ["dbus-daemon", "gcc", "pkg-config"] {
                if !installed(program) {
                    return skip(format!("{program} is not installed"));
                }
            }
            let mut desk = Desk::new(&miosd)?;
            let Some(app) = compiled(&desk, "appmenu_gio.c", &["gio-2.0"])? else {
                return skip("the GLib headers are not installed");
            };
            let marks = desk.path("marks").display().to_string();
            let pid = desk.start(&app, &[&marks])?;
            wait("the app", || desk.path("marks").exists().then_some(()))?;
            desk.focus("org.mios.Fixture", "0x1", pid, "App");
            desk.exporter()?;
            let menus = desk.exported("the app's menus", |s| {
                s["address"] == "0x1" && s["source"] == "gtk"
            })?;
            assert_eq!(menus["app_id"], "org.mios.Fixture");
            let shown = |grid, zoom| menubar("Open | Ctrl+O", "one.txt", grid, zoom);
            assert_eq!(outline(&menus), shown("on", ["on", "off"]));

            let act = |label: &str, window: &str| {
                desk.activate("org.mios.Fixture", &id_of(&menus, label), window)
            };
            for label in ["Open", "one.txt", "Show Grid", "Zoom 200%"] {
                act(label, "0x1").ok()?;
            }
            assert_eq!(
                desk.marks("marks", 4)?,
                ["open", "recent one.txt", "grid", "zoom 200"]
            );
            desk.exported("the new states", |s| {
                outline(s) == shown("off", ["off", "on"])
            })?;
            act("Disabled Item", "0x1").refused("disabled")?;
            act("Open", "0x2").refused("a different window")?;
            desk.activate("org.mios.Other", "gtk:0.0.0", "0x1")
                .refused("focused application changed")?;

            // An app that exports nothing gets nothing, and the first one gets its menus back.
            let bare = desk.start("sleep", &["300"])?;
            desk.focus("org.mios.Bare", "0x3", bare, "Bare");
            let none = desk.exported("the bare app", |s| s["address"] == "0x3")?;
            assert_eq!(
                none,
                json!({"app_id": "org.mios.Bare", "source": "none", "menus": [], "address": "0x3"})
            );
            desk.focus("org.mios.Fixture", "0x1", pid, "App");
            desk.exported("the menus again", |s| {
                outline(s) == shown("off", ["off", "on"])
            })?;
            assert_eq!(
                desk.marks("marks", 4)?.len(),
                4,
                "a refused item reached the app"
            );
            Ok(())
        },
    ),
    (
        "a Qt app's menubar is bound to its own window, or read and pressed through accessibility",
        qt_menus,
    ),
    (
        "the top bar shows, opens and drives the focused window's own menus",
        || {
            let Some(done) = app_menu(|menu| menu)? else {
                return skip("qmltestrunner is not installed");
            };
            assert_eq!(done.code, 0, "{}{}", done.out, done.err);
            Ok(())
        },
    ),
    (
        "one start handler of the menu bar both places the pills and hands the keyboard back",
        || {
            // The first placement shows nothing yet, so only the source can tell that it is there.
            let bar = text(&format!("{SHELL}/AppMenu.qml"));
            let start = regex::Regex::new(r"(?m)^    Component\.onCompleted\s*:")?;
            let handlers: Vec<usize> = start.find_iter(bar).map(|m| m.end()).collect();
            assert_eq!(handlers.len(), 1, "handlers");
            let body = bar[handlers[0]..].split("\n    }").next().unwrap();
            has(body, &["updateRowPosition()", "giveKeysBack.restart()"])
        },
    ),
    ("the menu bar tests refuse a broken menu bar", || {
        type Break = (&'static str, fn(String) -> String);
        let breaks: [Break; 4] = [
            ("Property value set multiple times", |m| {
                m.replace(
                    "    property int openMenu: -1\n",
                    "    property int openMenu: -1\n    Component.onCompleted: {}\n",
                )
            }),
            ("test_pills_only_for_the_window", |m| {
                m.replace(" || s.address !== appAddress", "")
            }),
            ("test_keyboard", |m| {
                m.replace("Keys.onPressed:", "Keys.onReleased:")
            }),
            ("test_the_keyboard_goes_back", |m| {
                m.replace(
                    "if (visible) { keysBackLooks = 0; giveKeysBack.restart() }",
                    "",
                )
            }),
        ];
        for (why, change) in breaks {
            let Some(done) = app_menu(change)? else {
                return skip("qmltestrunner is not installed");
            };
            assert_ne!(done.code, 0, "{why}: accepted");
            has(&(done.out + &done.err), &[why])?;
        }
        Ok(())
    }),
    (
        "launching an app starts it once, cleans its environment and reports every failure",
        || {
            if !installed("quickshell") {
                return skip("quickshell is not installed");
            }
            let dir = tempfile::tempdir()?;
            let base = dir.path();
            let at = |name: &str| base.join(name).display().to_string();
            write(
                &base.join("AppLaunch.qml"),
                text(&format!("{SHELL}/AppLaunch.qml")),
            );
            write(&base.join("DockLamp.qml"), "pragma Singleton\nimport Quickshell\nSingleton { function recordLaunch(entry, output, rect) {} }\n");
            write(&base.join("shell.qml"), fixture("app_launch.qml"));
            for name in ["notify", "gio", "terminal"] {
                let script = format!("#!/bin/sh\nprintf '%s|' {name} \"${{MIOS_FAKE-clean}}\" \"$@\" >{}.$$\ncase \"$*\" in *dispatch-failed*) exit 9;; esac\n", at("event"));
                stand_in(base, name, &script);
            }
            let policy = json!({"overall_timeout_ms": 1000, "notification_program": at("notify"),
            "desktop_launcher_program": at("gio"), "environment_program": "env",
            "terminal_command": [at("terminal"), "--title", "{name}", "-e"]});
            stand_in(
                base,
                "policy",
                &format!("#!/bin/sh\ncat <<'END'\n{policy}\nEND\n"),
            );
            stand_in(
                base,
                "preflight",
                r#"#!/bin/sh
for name; do :; done
case $name in
timeout) exec sleep 30 ;;
failed) echo '{"ok":false,"error":"Synthetic sandbox failure"}'; exit 1 ;;
esac
echo '{"ok":true,"desktop_file":"/synthetic/'"$name"'.desktop","unset_environment":["MIOS_FAKE"]}'
"#,
            );
            fs::create_dir(base.join("runtime"))?;
            let done = run("quickshell")
                .args(["--no-color", "--path", &at("shell.qml")])
                .env("XDG_RUNTIME_DIR", at("runtime"))
                .env("QT_QPA_PLATFORM", "offscreen")
                .env("QT_QUICK_BACKEND", "software")
                .env("MIOS_TOML_GET", at("policy"))
                .env("MIOS_APP_PREFLIGHT", at("preflight"))
                .env("MIOS_FAKE", "not-for-apps")
                .limit(30)
                .done()?;
            let log = done.out + &done.err;
            assert_eq!(done.code, 0, "{log}");
            has(&log, &["NOTHING PENDING"])?;
            let events = || {
                let mut events: Vec<String> = fs::read_dir(base)
                    .unwrap()
                    .flatten()
                    .filter(|f| f.file_name().to_string_lossy().starts_with("event."))
                    .map(|f| fs::read_to_string(f.path()).unwrap())
                    .collect();
                events.sort();
                events
            };
            // Notes and terminals outlive the shell that starts them.
            let events = wait("six events", || {
                Some(events()).filter(|e| e.len() >= 6 && e.iter().all(|e| e.ends_with('|')))
            })
            .map_err(|e| format!("{e}: {:?}\n{log}", events()))?;
            assert_eq!(events, [
            "gio|clean|launch|/synthetic/dispatch-failed.desktop|",
            "gio|clean|launch|/synthetic/success.desktop|",
            "notify|not-for-apps|Could not open Dispatch failure|The application launch command failed. Please try again.|",
            "notify|not-for-apps|Could not open Failure|Synthetic sandbox failure|",
            "notify|not-for-apps|Could not open Timeout|Application startup timed out. Please try again.|",
            "terminal|not-for-apps|--title|Terminal test|-e|synthetic-tui|--flag|",
        ]);
            Ok(())
        },
    ),
    (
        "the capture glow is a soft ring outside the window, blended over what is behind",
        || {
            for program in ["qmltestrunner", "xvfb-run"] {
                if !installed(program) {
                    return skip(format!("{program} is not installed"));
                }
            }
            let dir = tempfile::tempdir()?;
            let shell = repo().join(SHELL).canonicalize()?;
            let probe = fixture("capture_glow.qml")
                .replace("SHELL", &format!("file://{}", shell.display()));
            write(&dir.path().join("tst_glow.qml"), &probe);
            run("xvfb-run")
                .args(["-d", "qmltestrunner", "-silent", "-input", "tst_glow.qml"])
                .dir(dir.path())
                .env("QT_QPA_PLATFORM", "xcb")
                .env("QSG_RHI_BACKEND", "opengl")
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .ok()?;
            Ok(())
        },
    ),
    (
        "the capture glow's colours come from the shared agent palette or there are none",
        || {
            let glass = text(&format!("{SHELL}/Glass.qml"));
            has(
                glass,
                &[
                    "table(\"nanokvm.ai_mode.agent_glow\")",
                    "capturePalette(captureGlowSpec.palette, palette)",
                ],
            )?;
            let from = glass.find("function capturePalette(").unwrap();
            let body = &glass[from..from + glass[from..].find("\n    }").unwrap() + 6];
            let script = format!("{body}
            const palette = {{cursor: '#123456', accent: '#abcdef', ansi_12_bright_blue: '#0000ff'}}
            const asked = [['cursor', 'ansi_12_bright_blue', 'accent'], ['cursor', '#11223344'],
                [], ['cursor'], ['cursor', 'missing'], ['cursor', '#xxff00'], 'cursor']
            for (const names of asked) console.log(Array.from(capturePalette(names, palette)).join())");
            let colours = run("node").args(["-e", &script]).ok()?;
            assert_eq!(
                colours,
                "#123456,#0000ff,#abcdef\n#123456,#11223344\n\n\n\n\n\n"
            );
            Ok(())
        },
    ),
    (
        "the capture glow lies under the shell's controls, takes no input and gets no glass",
        || {
            let config = text(&format!("{SHELL}/Config.qml"));
            has(
                &config[config.find("id: captureGlow").unwrap()..],
                &[
                    "WlrLayershell.layer: WlrLayer.Top",
                    "mask: QS.Region { width: 0; height: 0 }",
                    "WlrLayershell.keyboardFocus: WlrKeyboardFocus.None",
                    "shellRoot.flatFeedbackAllowed(shellRoot.feedbackNow)",
                ],
            )?;
            for file in ["Sidebar", "Search", "PanelWindow"] {
                has(
                    text(&format!("{SHELL}/{file}.qml")),
                    &["WlrLayershell.layer: WlrLayer.Overlay"],
                )?;
            }
            let layers = [
                "desktop",
                "hyprland",
                "hyprglass",
                "config",
                "layers",
                "exclude_namespaces",
            ];
            let excluded: Vec<&str> = setting(&layers).as_str().unwrap().split(',').collect();
            assert!(
                excluded.contains(&"mios-dock-capture-glow") && !excluded.contains(&"mios-dock")
            );
            Ok(())
        },
    ),
    (
        "the compositor's menu plugin is built, loaded and checks the addresses it is given",
        || {
            let plugin = setting(&["desktop", "hyprland", "mios-appmenu"]);
            assert_eq!(plugin["enabled"].as_bool(), Some(true));
            assert_eq!(plugin["source_path"].as_str(), Some(PLUGIN));
            let load = format!(
                "mios_section(\"mios-appmenu\", function()\nhl.plugin.load({})\nend)",
                plugin["path"]
            );
            assert_eq!(
                plugin["path"].as_str(),
                Some("/usr/lib64/mios/mios-appmenu.so")
            );
            for (file, wanted) in [
            ("usr/share/mios/hyprland/hyprland.lua", &[&*load][..]),
            ("automation/65-bake-hyprland.sh", &["/usr/libexec/mios/mios-gen build-hyprland-plugin --root / --name mios-appmenu"]),
            (&format!("{PLUGIN}/appmenu.xml"), &["name=\"org_kde_kwin_appmenu_manager\" version=\"2\"", "name=\"set_address\""]),
            (&format!("{PLUGIN}/main.cpp"), &["wl_global_create"]),
        ] {
            has(text(file), wanted).map_err(|e| format!("{file}: {e}"))?;
        }
            for program in ["make", "g++"] {
                if !installed(program) {
                    return skip(format!("{program} is not installed"));
                }
            }
            let dir = tempfile::tempdir()?;
            let target = format!("TEST={}", dir.path().join("check").display());
            run("make")
                .args(["-s", "-C", PLUGIN, "test", &target])
                .limit(120)
                .ok()?;
            Ok(())
        },
    ),
    ("sandboxed apps may reach the menu exporter", || {
        let talk = setting(&["flatpak", "overrides", "global", "session_bus_talk"]);
        assert!(talk
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some("com.canonical.AppMenu.Registrar")));
        let file = text("var/lib/flatpak/overrides/global");
        has(file, &["Generated by mios-gen"])?;
        assert_eq!(
            unit_values(
                file,
                "Session Bus Policy",
                "com.canonical.AppMenu.Registrar"
            ),
            ["talk"]
        );
        Ok(())
    }),
    (
        "the window-snap command prints a rectangle and tells bad input apart by exit code",
        || {
            let screen = r#"{"screens":[{"work":{"x":0,"y":0,"width":1920,"height":1080}}]}"#;
            for (region, layout, code, out) in [
                ("right-half", screen, 0, "960 0 960 1080"),
                ("sideways", screen, 2, ""),
                ("left-half", "not json", 3, ""),
            ] {
                let done = miosd("mios_window_region.py")
                    .args([region])
                    .input(layout)
                    .done()?;
                assert_eq!(
                    (done.code, done.out.trim()),
                    (code, out),
                    "{region}: {}",
                    done.err
                );
            }
            Ok(())
        },
    ),
];
