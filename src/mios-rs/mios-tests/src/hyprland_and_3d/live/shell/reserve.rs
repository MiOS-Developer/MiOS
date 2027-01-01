// AI-hint: Live tests of the rows the shell reserves: they survive reloads, outputs, the lamp and fullscreen, the shell's guard brings lost ones back and gives up on hopeless ones. Also that stopping the shell's unit spares the apps it launched.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/shell.rs, usr/share/mios/quickshell/EdgeReveal.qml, usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/quickshell/Config.qml, usr/lib/systemd/user/mios-shell.service
//! `MIOS_QUICKSHELL` names another Quickshell; only one without the update-group fix can freeze.
//! `MIOS_SHELL_LIFECYCLE_LIVE=1` tries the stop policy in the caller's own systemd user manager.
use super::*;
use std::os::unix::fs::MetadataExt;

const DESK: &str = "HEADLESS-DESK";
const REMOTE: &str = "HEADLESS-RSV-RDP";
const NONE: [i64; 4] = [0, 0, 0, 0];

/// For a copy of EdgeReveal.qml: calls that lose the reserved rows, and one that asks for the windows so often, on a
/// busy shell, that an answer can name a workspace it does not know yet. That leaks an old Quickshell's update group.
const FAULTS: &str = r#"    Timer { id: rsvHammer; interval: 4; repeat: true; running: false; onTriggered: Hyprland.refreshToplevels() }
    Timer { interval: 25; repeat: true; running: rsvHammer.running; onTriggered: { const t = Date.now(); while (Date.now() - t < 18) {} } }
    IpcHandler {
        target: "reserve-fault-" + (edge.screen ? edge.screen.name : "")
        function ignoreTop(): void { if (edge.topSurface) edge.topSurface.exclusionMode = QS.ExclusionMode.Ignore }
        function ignoreBottom(): void { if (edge.bottomSurface) edge.bottomSurface.exclusionMode = QS.ExclusionMode.Ignore }
        function hammer(on: bool): void { rsvHammer.running = on }
    }
"#;
/// Another client whose zone is larger than the output: the compositor then drops all reserved rows.
const FOREIGN: &str = r#"import QtQuick
import Quickshell as QS
import Quickshell.Wayland
QS.ShellRoot {
    QS.PanelWindow {
        screen: QS.Quickshell.screens.find(s => s.name === "HEADLESS-DESK") || null
        WlrLayershell.namespace: "rsvtest-foreign"
        anchors.bottom: true
        implicitWidth: 40
        implicitHeight: 4
        exclusiveZone: 4000
        color: "transparent"
    }
}
"#;
const QML_ERRORS: &str = "TypeError|ReferenceError|SyntaxError|Cannot read|is not a function|\
    is not defined|Unable to assign|Cannot assign|failed to load|is not a type|\
    Property value set multiple times";
const KEYMAP: &str = "    MiOS.Keymap {}\n";
const FROZEN: &str = "Qt property bindings are frozen";
const RESTORED: &str = "restored after nudge";

/// Copies the shell to a new folder, with the files its links name.
fn copy_shell(to: &Path) -> Check {
    let to = to.display().to_string();
    run("cp").args(["-rL", &qml(""), &to]).ok().map(drop)
}
fn with_faults(edge_reveal: &str) -> Fallible<String> {
    let end = edge_reveal.rfind('}').ok_or("EdgeReveal.qml has no end")?;
    let (start, end) = edge_reveal.split_at(end);
    Ok(format!("{start}{FAULTS}{end}"))
}
/// The rows of the island and the dock, each with the edge margin on both sides.
fn rows(theme: &Value) -> Fallible<[i64; 4]> {
    let of = |key: &str| {
        let value = theme["shell"][key].as_i64();
        value.ok_or(format!("the rendered theme has no shell.{key}"))
    };
    let margins = 2 * of("edge_margin_px")?;
    let (top, bottom) = (of("top_height_px")?, of("dock_height_px")?);
    Ok([0, top + margins, 0, bottom + margins])
}
/// The window shows on the output as a tile that ends exactly below the island and above the dock.
fn tiled_between(window: &Value, output: &Value, rows: [i64; 4]) -> bool {
    let of = |value: &Value| value.as_i64().unwrap_or(i64::MIN / 4);
    let (top, height) = (of(&window["at"][1]), of(&window["size"][1]));
    let (y, end) = (of(&output["y"]), of(&output["y"]) + of(&output["height"]));
    window["workspace"]["name"] == output["activeWorkspace"]["name"]
        && window["fullscreen"] == 0
        && top == y + rows[1]
        && top + height == end - rows[3]
}
/// The guard told of the freeze and made no new surfaces after it: they would be frozen too.
fn left_frozen(log: &str) -> bool {
    let last = log.rfind(FROZEN);
    last.is_some_and(|at| !log[at..].contains("; recreate;"))
}

/// A private desktop with this checkout's whole shell and a tile on an output of its own.
struct Desk {
    s: Session,
    shell: Shell,
    tile: String,
    rows: [i64; 4],
}
impl Desk {
    fn open(faults: bool) -> Fallible<Desk> {
        let program = quickshell()?;
        needs(&["alacritty", "dbus-daemon"])?;
        let nested = Plan::default().set("desktop.nested", "width", "1920");
        let mut s = nested.set("desktop.nested", "height", "1080").open()?;
        desktop_is_up(&s)?;
        s.host.env.remove("QT_QPA_PLATFORMTHEME");
        private_bus(&mut s)?;
        s.add_output(DESK, "1920x1080@60", "0x2000", 1.0)?;
        until(10.0, "the test output is 1920x1080", || {
            let one = s.output(DESK);
            one["width"] == 1920 && one["scale"] == 1.0
        })?;
        let rows = rows(&serde_json::from_slice(&fs::read(theme_copy(&s))?)?)?;
        let shell = Desk::staged(&s, &program, faults)?;
        let mut desk = Desk {
            s,
            shell,
            tile: String::new(),
            rows,
        };
        desk.start_shell()?;
        desk.tile = desk.window("rsvtest.tile1")?;
        desk.keeps_rows("at first", 8.0)?;
        Ok(desk)
    }
    /// A copy of the shell that a case may change. It cannot write the person's settings or state.
    fn staged(s: &Session, program: &str, faults: bool) -> Fallible<Shell> {
        let name = if faults { "faulty" } else { "staged" };
        let at = |name: &str| s.out.join(name);
        copy_shell(&at(name))?;
        if faults {
            let edge = at(name).join("EdgeReveal.qml");
            write(&edge, &with_faults(&fs::read_to_string(&edge)?)?);
        }
        fs::create_dir_all(at("config"))?;
        write(&at("appmenu.json"), "{}");
        let main = at(name).join("Config.qml").display().to_string();
        Ok(Shell::new(name, program, &main)
            .env("MIOS_THEME_BRIDGE", at("theme.json").display())
            .env("MIOS_APPMENU_JSON", at("appmenu.json").display())
            .env("MIOS_USER_TOML", at("config/mios.toml").display())
            .env("XDG_CONFIG_HOME", at("config").display())
            .env("XDG_STATE_HOME", at("config").display())
            .env("NO_AT_BRIDGE", 1)
            .env("GTK_USE_PORTAL", 0)
            .env("QT_NO_XDG_DESKTOP_PORTAL", 1))
    }
    fn start_shell(&mut self) -> Check {
        let parts = ["reserved", "top", "bottom"];
        let known = |told: &Value| parts.iter().all(|part| !told[part].is_null());
        let state = [&*format!("reserve-{DESK}"), "state"];
        self.shell.start(&mut self.s, &state, known)?;
        self.focus(DESK)
    }
    /// Ends the faulty shell and starts the shipped one, which must reserve its rows.
    fn start_shipped(&mut self) -> Check {
        self.shell = Desk::staged(&self.s, &self.shell.program, false)?;
        self.start_shell()?;
        self.keeps_rows("in a new shell", 8.0)
    }
    fn focus(&self, output: &str) -> Check {
        self.s.dispatch(&format!("focus({{monitor='{output}'}})"))?;
        pause(0.3);
        Ok(())
    }
    /// Opens a tile on the focused output.
    fn window(&mut self, class: &str) -> Fallible<String> {
        let rule = r"match={class='^(rsvtest\\.tile.*)$'}, tile=true";
        self.s
            .eval(&format!("hl.window_rule({{name='rsvtest-tile', {rule}}})"))?;
        let window = self.s.terminal(class, class, "exec sleep 3600")?;
        pause(1.0);
        Ok(window)
    }
    fn ask(&self, target: &str, call: &[&str]) -> Value {
        self.shell.ask(&self.s, &[&[target], call].concat())
    }
    /// What the guard of the rows knows.
    fn guard(&self) -> Value {
        self.ask(&format!("reserve-{DESK}"), &["state"])
    }
    fn fault(&self, call: &[&str]) {
        self.ask(&format!("reserve-fault-{DESK}"), call);
    }
    fn frozen(&self) -> Fallible<bool> {
        let told = self.ask(&format!("reserve-{DESK}"), &["probe"]);
        let frozen = told["qt_bindings_frozen"].as_bool();
        Ok(frozen.ok_or(format!("the probe tells nothing: {told}"))?)
    }
    fn reserves(&self, rows: [i64; 4], when: &str, seconds: f64) -> Check {
        let now = || self.s.output(DESK)["reserved"].clone();
        let held = wait(seconds, || (now() == json!(rows)).then_some(()));
        let what = format!("{when} the output reserves {rows:?}");
        ensure(held.is_some(), &what, (now(), self.guard()))
    }
    fn keeps_rows(&self, when: &str, seconds: f64) -> Check {
        self.reserves(self.rows, when, seconds)?;
        let now = || {
            (
                self.s.window(&self.tile).unwrap_or_default(),
                self.s.output(DESK),
            )
        };
        let between = |(tile, output): (Value, Value)| tiled_between(&tile, &output, self.rows);
        let held = wait(3.0, || between(now()).then_some(()));
        let what = format!("{when} the tile is between the island and the dock");
        ensure(held.is_some(), &what, now())
    }
    fn screen(&self, mode: &str, action: &str) -> Check {
        pip::screen(&self.s, &self.tile, mode, action)?;
        pause(1.5);
        Ok(())
    }
    /// Changes a file of the running shell, which reloads it.
    fn edit(&self, file: &str, change: impl Fn(&str) -> String) -> Check {
        let path = Path::new(&self.shell.qml).with_file_name(file);
        write(&path, &change(&fs::read_to_string(&path)?));
        Ok(())
    }
    /// The shell in use logged no QML error, and the desktop around is as it was.
    fn close(self) -> Check {
        let errors: Vec<&str> = QML_ERRORS.split('|').collect();
        let wrong = complaints(&self.s.log(&self.shell.name), &errors);
        each!(wrong; "the shell logs no QML error" => wrong.is_empty())?;
        self.s.close()
    }
}
fn one_line_more(source: &str) -> String {
    format!("{source}\n")
}

fn rows_survive_changes() -> Check {
    let desk = Desk::open(false)?;
    let guard = desk.guard();
    let [_, top, _, bottom] = desk.rows;
    each!(guard;
        "the guard expects these rows" => guard["expected"] == json!({"top": top, "bottom": bottom}),
        "the guard has nothing to do" => guard["stage"] == 0
    )?;
    for file in ["PanelWindow.qml", "Sidebar.qml", "EdgeReveal.qml"] {
        desk.edit(file, one_line_more)?;
        pause(2.5);
        desk.keeps_rows(&format!("after a reload of {file}"), 8.0)?;
    }
    // Another object in the tree: the reload cannot reuse the old surfaces.
    let more = format!("{KEYMAP}    QtObject {{ objectName: \"rsvtest\" }}\n");
    for (from, to, what) in [(KEYMAP, &*more, "one more"), (&more, KEYMAP, "the old")] {
        desk.edit("Config.qml", |source| source.replacen(from, to, 1))?;
        pause(3.0);
        desk.keeps_rows(&format!("after a reload with {what} object"), 8.0)?;
    }
    remote_output(&desk)?;

    desk.ask("docklamp", &["minimize", &desk.tile]);
    pause(1.5);
    let tile = desk.s.window(&desk.tile).unwrap_or_default();
    let place = tile["workspace"]["name"].as_str().unwrap_or_default();
    each!(tile; "the lamp put the tile away" => place.starts_with("special:"))?;
    desk.reserves(desk.rows, "while the tile is minimized", 8.0)?;
    desk.ask("docklamp", &["restore", &desk.tile, "icon"]);
    pause(2.0);
    desk.keeps_rows("after the lamp brought the tile back", 8.0)?;

    desk.s.ctl(&["reload"]);
    pause(3.0);
    desk.keeps_rows("after a reload of the compositor", 8.0)?;
    desk.screen("maximized", "set")?;
    desk.reserves(desk.rows, "while the tile is maximized", 8.0)?;
    desk.screen("maximized", "unset")?;
    desk.keeps_rows("after it was maximized", 8.0)?;
    desk.close()
}
/// An output comes, changes to a phone's size and goes, as a remote connection does it.
fn remote_output(desk: &Desk) -> Check {
    let s = &desk.s;
    let output = s.output(DESK);
    let of = |key: &str| output[key].as_i64().unwrap_or_default();
    let (x, y) = (of("x"), of("y") + of("height"));
    let set = |mode: &str, x: i64, scale: f64| {
        s.eval(&format!(
            "hl.monitor({{output='{REMOTE}', mode='{mode}', position='{x}x{y}', scale={scale}, transform=0}})"
        ))
    };
    s.eval(&format!(
        "hl.workspace_rule({{workspace='name:rsvremote', monitor='{REMOTE}', default=true}})"
    ))?;
    set("1280x720@60", x + 320, 1.0)?;
    s.ctl(&["output", "create", "headless", REMOTE]);
    pause(1.5);
    // The session gives an output of a new size its own scale once.
    let resized = wait(10.0, || {
        set("1100x2080@60", x + (of("width") - 440) / 2, 2.5).ok()?;
        pause(0.5);
        let one = s.output(REMOTE);
        (one["width"] == 1100 && one["scale"] == 2.5).then_some(())
    });
    each!(s.output(REMOTE); "the second output has a phone's size" => resized.is_some())?;
    pause(2.0);
    desk.focus(REMOTE)?;
    desk.focus(DESK)?;
    desk.keeps_rows("beside a second output", 8.0)?;
    s.ctl(&["output", "remove", REMOTE]);
    pause(2.0);
    each!(s.output(REMOTE); "the second output is gone" => s.output(REMOTE).is_null())?;
    desk.keeps_rows("after the second output went", 8.0)
}

fn fullscreen_reserves_nothing() -> Check {
    let desk = Desk::open(false)?;
    desk.screen("fullscreen", "set")?;
    desk.reserves(NONE, "under a fullscreen window", 8.0)?;
    let guard = desk.guard();
    each!(guard;
        "the guard sees the fullscreen window" => guard["fullscreen"] == true,
        "the guard expects no rows" => guard["expected"] == json!({"top": 0, "bottom": 0})
    )?;
    pause(6.0); // The guard looks every five seconds.
    let guard = desk.guard();
    each!(guard; "the guard still does nothing" => guard["stage"] == 0)?;
    desk.reserves(NONE, "still under a fullscreen window", 0.0)?;
    desk.screen("fullscreen", "unset")?;
    desk.keeps_rows("after fullscreen", 8.0)?;

    desk.screen("fullscreen", "set")?;
    let body = "the island stays mapped through the fullscreen exit";
    desk.ask("notifications", &["post", "Reserve test", body, "info"]);
    pause(0.8);
    desk.screen("fullscreen", "unset")?;
    pause(0.5);
    desk.keeps_rows("after fullscreen ended under a notification", 8.0)?;
    desk.close()
}

fn guard_restores_lost_rows() -> Check {
    let mut desk = Desk::open(true)?;
    desk.fault(&["ignoreTop"]);
    desk.fault(&["ignoreBottom"]);
    desk.reserves(NONE, "with the fault", 3.0)?;
    desk.keeps_rows("after the guard acted", 15.0)?;
    let guard = desk.guard();
    each!(guard; "the guard counts it" => guard["reasserts"].as_i64() >= Some(1))?;
    let log = || desk.s.log(&desk.shell.name);
    until(10.0, "the guard logs its success", || {
        log().contains(RESTORED)
    })?;
    let lost = format!("[reserve] {DESK}: compositor reserved [0,0,0,0]");
    has(&log(), &[&lost])?;
    desk.start_shipped()?;
    desk.close()
}

fn guard_gives_up_on_a_foreign_zone() -> Check {
    let mut desk = Desk::open(false)?;
    let file = desk.s.out.join("foreign/shell.qml");
    write(&file, FOREIGN);
    let file = file.display().to_string();
    let foreign = Shell::new("foreign", &desk.shell.program, &file).launch(&mut desk.s)?;
    desk.reserves(NONE, "beside another client's oversized zone", 6.0)?;
    until(25.0, "the guard gives up", || desk.guard()["stage"] == 3)?;
    let tries = desk.guard()["reasserts"].clone();
    pause(8.0);
    let guard = desk.guard();
    each!((&tries, &guard);
        "the guard counts its tries" => tries.is_u64(),
        "then it does not try again" => guard["reasserts"] == tries
    )?;
    desk.s.stop(foreign);
    desk.keeps_rows("after the other client left", 10.0)?;
    until(8.0, "the guard watches again", || {
        desk.guard()["stage"] == 0
    })?;
    desk.close()
}

/// Moves a window through new workspaces while the shell keeps asking for the windows: whether its bindings froze.
fn freeze(desk: &Desk, window: &str) -> Fallible<bool> {
    let send = |to: &str| {
        let call = format!("move({{workspace='{to}', W, follow=false}})");
        desk.s.act(window, &call)
    };
    for attempt in 0..3 {
        desk.fault(&["hammer", "true"]);
        for i in 0..200 {
            send(&format!("name:rsvleak{attempt}_{i}"))?;
        }
        let home = desk.s.output(DESK)["activeWorkspace"]["name"].clone();
        send(home.as_str().ok_or("the output shows no workspace")?)?;
        desk.fault(&["hammer", "false"]);
        pause(0.5);
        if desk.frozen()? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn guard_reports_frozen_bindings() -> Check {
    let mut desk = Desk::open(true)?;
    each!((); "the bindings work at first" => !desk.frozen()?)?;
    let window = desk.window("rsvtest.tile9")?;
    if !freeze(&desk, &window)? {
        desk.s.close()?;
        return skip("needs a Quickshell without the update-group fix, and luck: nothing froze");
    }
    // New surfaces send a zone of 0 from now on.
    desk.edit("PanelWindow.qml", one_line_more)?;
    desk.reserves(NONE, "after a reload with frozen bindings", 8.0)?;
    until(25.0, "the guard gives up", || desk.guard()["stage"] == 3)?;
    let (guard, log) = (desk.guard(), desk.s.log(&desk.shell.name));
    each!((&guard, &log);
        "the guard says why" => guard["qt_bindings_frozen"] == true && guard["last"] == "frozen",
        "it logs it and makes no new surfaces" => left_frozen(&log)
    )?;
    desk.start_shipped()?;
    each!((); "a new shell's bindings work" => !desk.frozen()?)?;
    desk.close()
}

/// When a program started, or None once it is gone: its number may be used again.
fn born(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(") ")?;
    rest.split(' ').nth(19).map(String::from)
}
/// Whether an app survives the stop of the user unit that launched it, with this KillMode.
fn app_survives(mode: &str, manager: &dyn Fn(&str) -> Run) -> Fallible<bool> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("app");
    let unit = format!("mios-shell-lifecycle-{mode}-{}", std::process::id());
    let launch = r#"sleep 300 & echo $! > "$0"; wait"#;
    manager("systemd-run")
        .args(["--user", "--collect", &format!("--unit={unit}")])
        .args([&format!("--property=KillMode={mode}"), "sh", "-c", launch])
        .args([&file])
        .ok()?;
    let app = wait(5.0, || fs::read_to_string(&file).ok()?.trim().parse().ok());
    let started = app.and_then(born);
    let stopped = manager("systemctl").args(["--user", "stop", &unit]).ok();
    let app: u32 = app.ok_or("the unit launched no app")?;
    // An app that is to end may take a moment.
    let ended = wait(if mode == "process" { 0.0 } else { 3.0 }, || {
        (!running(app)).then_some(())
    });
    if ended.is_none() && started.is_some() && born(app) == started {
        signal(app, "TERM");
    }
    stopped?;
    started.ok_or("the app ended before the unit was stopped")?;
    Ok(ended.is_none())
}
fn stop_policy(manager: &dyn Fn(&str) -> Run) -> Check {
    for (mode, survives) in [("control-group", false), ("process", true)] {
        let seen = app_survives(mode, manager)?;
        ensure(
            seen == survives,
            &format!("with KillMode={mode} an app survives: {survives}"),
            seen,
        )?;
    }
    Ok(())
}
fn launched_apps_survive_the_shell() -> Check {
    let on = needs_env(
        "MIOS_SHELL_LIFECYCLE_LIVE",
        "1, to use your systemd user manager",
    )?;
    if on != "1" || fs::metadata("/proc/self")?.uid() == 0 {
        return skip("needs MIOS_SHELL_LIFECYCLE_LIVE=1 and a user that is not root");
    }
    stop_policy(&|program| {
        let names = ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"];
        let set = names
            .iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?)));
        set.fold(run(program), |run, (name, value)| run.env(name, value))
    })
}

/// Stand-ins for the user manager. It runs the unit in a group of its own and stops that, or only the unit's shell.
const SYSTEMD_RUN: &str = r#"#!/bin/sh
echo "$4" > "$0.mode"; shift 4
setsid "$@" > /dev/null 2>&1 & echo $! > "$0.pid""#;
const SYSTEMCTL: &str = r#"#!/bin/sh
run=${0%/*}/systemd-run; read pid < "$run.pid"
case "$(cat "$run.mode") $FORCE" in *process*) kill $pid ;; *) kill -- -$pid ;; esac"#;
fn stop_policy_is_judged() -> Check {
    let dir = tempfile::tempdir()?;
    stand_in(dir.path(), "systemd-run", SYSTEMD_RUN);
    stand_in(dir.path(), "systemctl", SYSTEMCTL);
    let manager = |program: &str| run(dir.path().join(program));
    stop_policy(&manager)?;
    let blind = |program: &str| manager(program).env("FORCE", "process");
    let wrong = stop_policy(&blind).unwrap_err().to_string();
    has(
        &wrong,
        &["with KillMode=control-group an app survives: false"],
    )
}

fn rows_are_judged() -> Check {
    rows(&json!(settings()["theme"]))?;
    let theme = json!({"shell": {"edge_margin_px": 8, "top_height_px": 28, "dock_height_px": 56}});
    assert_eq!(rows(&theme)?, [0, 44, 0, 72]);
    assert!(rows(&json!({})).is_err());
    let rows = [0, 44, 0, 72];
    let output = json!({"y": 2000, "height": 1080, "activeWorkspace": {"name": "2"}});
    let tile =
        json!({"at": [0, 2044], "size": [960, 964], "fullscreen": 0, "workspace": {"name": "2"}});
    assert!(tiled_between(&tile, &output, rows));
    for (what, key, value) in [
        ("under the island", "at", json!([0, 2043])),
        ("under the dock", "size", json!([960, 965])),
        ("above its place", "size", json!([960, 963])),
        ("fullscreen", "fullscreen", json!(2)),
        ("not shown", "workspace", json!({"name": "3"})),
    ] {
        let mut bad = tile.clone();
        bad[key] = value;
        assert!(!tiled_between(&bad, &output, rows), "{what}");
    }
    assert!(!tiled_between(&Value::Null, &Value::Null, rows));

    assert!(left_frozen(&format!(
        "; recreate; top\n{FROZEN}\n; frozen; top"
    )));
    assert!(!left_frozen(&format!("{FROZEN}\n; recreate; top")) && !left_frozen(""));
    Ok(())
}
/// The faults and texts above still belong to the shipped shell: else a live row would change or find nothing.
fn faults_fit_the_shell() -> Check {
    let shipped = |file: &str| text(&format!("usr/share/mios/quickshell/{file}"));
    assert_eq!(shipped("Config.qml").matches(KEYMAP).count(), 1);
    let edge = shipped("EdgeReveal.qml");
    let names = "import Quickshell as QS;import Quickshell.Hyprland;import Quickshell.Io;id: edge;\
        property var topSurface;property var bottomSurface;reserveLast = \"nudge\";\
        reserveLast = \"recreate\";\"; \" + reserveLast;\" restored after \" + reserveLast;\
        : compositor reserved ;reserveLast = \"frozen\"";
    has(edge, &names.split(';').collect::<Vec<_>>())?;
    has(edge, &[FROZEN])?;
    let faulty = with_faults(edge)?;
    assert!(faulty.trim_end().ends_with(&format!("{FAULTS}}}")));
    assert_eq!(faulty.replacen(FAULTS, "", 1), edge);
    assert!(with_faults("").is_err() && FOREIGN.contains(DESK));

    let dir = tempfile::tempdir()?;
    let copy = dir.path().join("copy");
    copy_shell(&copy)?;
    let linked = fs::read_to_string(copy.join("DiffReview.qml"))?;
    assert_eq!(linked, shipped("DiffReview.qml"));
    Ok(())
}

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("the rows of a tile and a frozen guard are judged right", rows_are_judged),
    ("the planted faults fit the shipped shell", faults_fit_the_shell),
    ("both ways to stop a unit are told apart", stop_policy_is_judged),
    ("launched apps survive the stop of the shell's unit", launched_apps_survive_the_shell),
    ("the shell's rows survive reloads, outputs, the lamp and maximizing", rows_survive_changes),
    ("a fullscreen window takes the shell's rows and gives them back", fullscreen_reserves_nothing),
    ("the shell brings its lost rows back", guard_restores_lost_rows),
    ("the shell gives up on a foreign zone until that is gone", guard_gives_up_on_a_foreign_zone),
    ("the shell reports frozen bindings and does not loop", guard_reports_frozen_bindings),
];
