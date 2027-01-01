// AI-hint: Live tests of the shell in a private session: the rows it reserves, new windows over a fullscreen one, the scroll volume, battery glyphs, and a staged Quickshell under a storm of windows. Also what other shell tests share.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live.rs, usr/share/mios/quickshell/Nested.qml, usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/EdgeReveal.qml, src/mios-rs/mios-tests/src/hyprland_and_3d/live/shell/menus.rs, tests/fixtures/shell-hud/vptr.c, usr/share/doc/mios/quickshell-candidate.md
//! `MIOS_QUICKSHELL` names another Quickshell and `MIOS_QS_OLD_QML` the Nested.qml of a shell without scroll volume.
//! For a staged Quickshell: `MIOS_QUICKSHELL_CANDIDATE`, and to see the faults it fixes `MIOS_QUICKSHELL_OLD` (without
//! the update-group fix, as Fedora's 0.2.1) and `MIOS_QUICKSHELL_UNPATCHED` (without the reconnect patch).
use super::{pip::each, *};
use std::collections::BTreeSet;

pub mod design;
pub mod menus;
pub(super) mod notify;
pub(super) mod reserve;

// What tests of the shell share.

/// A QML file of this checkout's shell.
pub(super) fn qml(file: &str) -> String {
    let path = repo().join("usr/share/mios/quickshell").join(file);
    path.canonicalize().unwrap().display().to_string()
}
/// The Quickshell under test, with what a [`Shell`] needs; the case is skipped without a desktop.
pub(super) fn quickshell() -> Fallible<String> {
    Host::here()?;
    needs(&["bwrap"])?;
    build("MIOS_QUICKSHELL", "/usr/bin/quickshell")
}
/// Every process with this in its environment, such as "NAME=value". A bus address there may go on after a comma.
fn processes(setting: &str) -> Vec<u32> {
    let all = fs::read_dir("/proc").unwrap().flatten();
    let pids = all.filter_map(|one| one.file_name().to_str()?.parse().ok());
    let has_it = |pid: &u32| {
        let env = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
        let rest = |one: &[u8]| one.strip_prefix(setting.as_bytes()).map(<[u8]>::to_vec);
        let mut rests = env.split(|b| *b == 0).filter_map(rest);
        rests.any(|rest| rest.is_empty() || rest[0] == b',')
    };
    pids.filter(has_it).collect()
}
/// The Quickshells that run in the session with this runtime folder, and in no other.
fn shells(runtime: &Path) -> Vec<u32> {
    let mut all = processes(&format!("XDG_RUNTIME_DIR={}", runtime.display()));
    all.retain(|pid| {
        let name = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        ["quickshell", "qs", ".quickshell-wr"].contains(&name.trim())
    });
    all
}
/// Ends these processes, by force if they do not go; tells whether all are gone.
fn end_all(who: impl Fn() -> Vec<u32>) -> bool {
    ["TERM", "KILL"].iter().any(|how| {
        who().into_iter().for_each(|pid| signal(pid, how));
        wait(5.0, || who().is_empty().then_some(())).is_some()
    })
}
/// Ends every Quickshell of the session with this runtime folder.
pub(super) fn stop_shells(runtime: &Path) -> Check {
    let gone = end_all(|| shells(runtime));
    ensure(gone, "every shell of the session ends", shells(runtime))
}
/// Waits for the session's own shell, so that it can be stopped, and its terminal; gives the terminal's address.
pub(super) fn desktop_is_up(s: &Session) -> Fallible<String> {
    until(20.0, "the session's own shell runs", || {
        !shells(&s.runtime).is_empty()
    })?;
    let terminal = wait(20.0, || s.window("mios-nested-terminal"));
    let terminal = terminal.ok_or("the session has no terminal")?;
    Ok(terminal["address"].as_str().unwrap_or_default().into())
}
/// Gives the session a bus of its own. Services it starts use the session's folder, never the person's portals.
pub(super) fn private_bus(s: &mut Session) -> Fallible<u32> {
    bus(s, "--session")
}
/// The same without services: nothing can be started over it, a portal neither.
fn bare_bus(s: &mut Session) -> Fallible<u32> {
    let file = s.runtime.join("bare-bus.conf");
    write(&file, BARE_BUS);
    bus(s, &format!("--config-file={}", file.display()))
}
/// It must name an address; the one it is started with counts.
const BARE_BUS: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy>
</busconfig>"#;
fn bus(s: &mut Session, how: &str) -> Fallible<u32> {
    let socket = s.runtime.join("test-bus");
    let address = format!("unix:path={}", socket.display());
    let mut bus = s.command("dbus-daemon");
    bus.args([how, "--nofork", "--nopidfile"])
        .arg(format!("--address={address}"));
    let pid = s.start("bus", &mut bus)?;
    until(5.0, "the private bus is up", || socket.exists())?;
    let env = &mut s.host.env;
    env.insert("DBUS_SESSION_BUS_ADDRESS".into(), address);
    env.remove("AT_SPI_BUS_ADDRESS");
    Ok(pid)
}
/// Where the layers with these names are, among `hyprctl -j layers` or one output's part of it.
pub(super) fn layers(all: &Value, names: &[&str]) -> Vec<[f64; 4]> {
    let named = |one: &&Value| names.contains(&one["namespace"].as_str().unwrap_or_default());
    let place = |one: &Value| ["x", "y", "w", "h"].map(|key| one[key].as_f64().unwrap());
    let all = nested::shell_layers(all).into_iter();
    all.filter(named).map(place).collect()
}

/// A Quickshell that shows one QML file in a session.
pub(super) struct Shell {
    /// Its output goes to this .log.
    name: String,
    program: String,
    qml: String,
    env: Vec<(String, String)>,
}
impl Shell {
    pub(super) fn new(name: &str, program: &str, qml: &str) -> Shell {
        Shell {
            name: name.into(),
            program: program.into(),
            qml: qml.into(),
            env: Vec::new(),
        }
    }
    pub(super) fn env(mut self, name: &str, value: impl std::fmt::Display) -> Shell {
        self.env.push((name.into(), value.to_string()));
        self
    }
    /// Starts it beside what runs, in the sandbox of the session's own shell.
    pub(super) fn launch(&self, s: &mut Session) -> Fallible<u32> {
        let sandbox = "--die-with-parent --bind / / --dev-bind /dev /dev --ro-bind";
        let mut command = s.command("bwrap");
        command
            .args(sandbox.split(' '))
            .arg(s.runtime.join("input"))
            .args(["/dev/input", "--", &self.program])
            .args(["--no-duplicate", "--path", &self.qml])
            .env("QT_QPA_PLATFORM", "wayland")
            // The session's folder has no sound server.
            .env("PIPEWIRE_RUNTIME_DIR", &s.parent.env["XDG_RUNTIME_DIR"])
            .envs(self.env.iter().cloned());
        s.start(&self.name, &mut command)
    }
    /// Starts it as the session's only shell and waits until it gives this call a `ready` answer.
    pub(super) fn start(
        &self,
        s: &mut Session,
        call: &[&str],
        ready: impl Fn(&Value) -> bool,
    ) -> Fallible<u32> {
        stop_shells(&s.runtime)?;
        let pid = self.launch(s)?;
        let up = wait(30.0, || {
            (!running(pid) || ready(&self.ask(s, call))).then(|| running(pid))
        });
        if up != Some(true) {
            let (name, log) = (&self.name, s.log(&self.name));
            return Err(format!("the shell {name} did not come up:\n{log}").into());
        }
        pause(2.0);
        Ok(pid)
    }
    /// Its answer to an IPC call: JSON or else text; null if it has no such call.
    pub(super) fn ask(&self, s: &Session, call: &[&str]) -> Value {
        let ask = ["ipc", "--path", &self.qml, "--any-display", "call"];
        let env = self.env.iter();
        let run = env.fold(s.run(&self.program), |run, (k, v)| run.env(k, v));
        let Ok(told) = run.args(ask).args(call).limit(30).done() else {
            return Value::Null;
        };
        // An unknown function is no error to it.
        let said = |text: &str| text.to_lowercase().contains("not found");
        let lost = told.code != 0 || said(&told.out) || said(&told.err);
        let text = told.out.trim();
        match serde_json::from_str(text) {
            Ok(answer) => answer,
            Err(_) if lost => Value::Null,
            Err(_) => text.into(),
        }
    }
}

/// An output's size as windows see it, turned if the output is.
fn extent(output: &Value) -> (f64, f64) {
    let of = |key: &str| output[key].as_f64().unwrap_or_default();
    let size = |key: &str| (of(key) / of("scale")).round();
    match output["transform"].as_u64().unwrap_or(0) % 2 {
        0 => (size("width"), size("height")),
        _ => (size("height"), size("width")),
    }
}
/// Builds a Wayland program from tests/fixtures in this folder. `protocols` are XML files and the names it has for them.
pub(super) fn wayland_program(
    folder: &Path,
    source: &str,
    protocols: &[(&str, &str)],
    packages: &str,
) -> Fallible<PathBuf> {
    needs(&["gcc", "wayland-scanner", "pkg-config"])?;
    let libraries = run("pkg-config").args(["--cflags", "--libs"]);
    let libraries = libraries.args(packages.split(' ')).done()?;
    if libraries.code != 0 {
        skip(format!("needs the headers of {packages}"))?;
    }
    let fixtures = repo().join("tests/fixtures").canonicalize()?;
    let mut sources = vec![fixtures.join(source)];
    for (xml, name) in protocols {
        let code = folder.join(format!("{name}-protocol.c"));
        let header = folder.join(format!("{name}-client-protocol.h"));
        for (what, to) in [("client-header", &header), ("private-code", &code)] {
            let scan = run("wayland-scanner").args([what]);
            scan.args([&fixtures.join(xml), to]).ok()?;
        }
        sources.push(code);
    }
    let program = folder.join(sources[0].file_stem().unwrap());
    let gcc = run("gcc").dir(folder).args(["-O1", "-I.", "-o"]);
    let gcc = gcc.args([&program]).args(&sources);
    gcc.args(libraries.out.split_whitespace()).ok()?;
    Ok(program)
}
/// A real pointer for private sessions, built from tests/fixtures/shell-hud.
pub(super) struct Pointer(PathBuf);
impl Pointer {
    pub(super) fn build(folder: &Path) -> Fallible<Pointer> {
        let xml = "shell-hud/wlr-virtual-pointer-unstable-v1.xml";
        let source = "shell-hud/vptr.c";
        let program = wayland_program(folder, source, &[(xml, "vp")], "wayland-client")?;
        Ok(Pointer(program))
    }
    /// Goes to a place on the output and does `how`: hover, click, rclick or scroll:N (N notches up).
    pub(super) fn act(&self, s: &Session, output: &Value, at: [f64; 2], how: &str) -> Check {
        let (width, height) = extent(output);
        let name = output["name"].as_str().ok_or("no output")?;
        let [x, y] = at.map(|n| (n as i64).to_string());
        let run = s.run(&self.0).args([name, &x, &y, how]);
        let run = run.env("VPTR_W", width.to_string());
        run.env("VPTR_H", height.to_string()).ok().map(|_| ())
    }
    /// The same coming from the bottom left corner: a surface that appeared under a still pointer never notices it.
    pub(super) fn enter(&self, s: &Session, output: &Value, at: [f64; 2], how: &str) -> Check {
        self.act(s, output, [3.0, extent(output).1 - 3.0], "hover")?;
        pause(0.3);
        self.act(s, output, at, "hover")?;
        pause(0.4);
        self.act(s, output, at, how)
    }
}

/// The level of a desktop's sound output, and whether it is muted.
fn volume(desktop: &Host) -> Option<(f64, bool)> {
    let ask = ["get-volume", "@DEFAULT_AUDIO_SINK@"];
    let told = desktop.command("wpctl").args(ask).output().ok()?.stdout;
    let told = String::from_utf8_lossy(&told);
    let level = told.split_whitespace().nth(1)?.parse().ok()?;
    Some((level, told.contains("[MUTED]")))
}
/// The person's volume, which is set back when this is dropped.
pub(super) struct KeptVolume {
    desktop: Host,
    found: (f64, bool),
}
impl KeptVolume {
    pub(super) fn of(desktop: &Host) -> Fallible<KeptVolume> {
        let found = volume(desktop).ok_or_else(|| skip("needs a sound output").unwrap_err())?;
        let desktop = desktop.clone();
        Ok(KeptVolume { desktop, found })
    }
    pub(super) fn now(&self) -> Option<(f64, bool)> {
        volume(&self.desktop)
    }
    pub(super) fn restore(&self) {
        let (level, muted) = (format!("{:.2}", self.found.0), self.found.1 as u8);
        for (what, value) in [("set-volume", level), ("set-mute", muted.to_string())] {
            let mut set = self.desktop.command("wpctl");
            set.args([what, "@DEFAULT_AUDIO_SINK@", &value]);
            set.status().ok();
        }
    }
}
impl Drop for KeptVolume {
    fn drop(&mut self) {
        self.restore();
    }
}

// Judgements on data, proven in the first row.

/// A maximized window is between the bars. Both must reserve rows and leave 120 free: the desktop around the session can
/// shrink its output below that, and the compositor then reports a window with a negative size.
fn between_bars(window: &Value, output: &Value) -> bool {
    let of = |list: &Value, at: usize| list[at].as_f64().unwrap_or(f64::NAN);
    let (top, bottom) = (of(&output["reserved"], 1), of(&output["reserved"], 3));
    let ([width, height], y) = ([0, 1].map(|i| of(&window["size"], i)), of(&window["at"], 1));
    let end = extent(output).1 - bottom;
    let visible = width > 0.0 && height > 0.0 && end - top >= 120.0;
    let inside = y >= top && y + height <= end;
    window["fullscreen"] == 1 && top > 0.0 && bottom > 0.0 && visible && inside
}
/// The middle of the status island, from the shell's own state or else its layer.
fn island_middle(state: &Value, [x, y, width, height]: [f64; 4]) -> [f64; 2] {
    let of = |key: &str| state["hud"][key].as_f64().unwrap_or_default();
    let drawn = of("width") > 0.0;
    let (x, width) = if drawn {
        (of("x"), of("width"))
    } else {
        (x, width)
    };
    [x + width / 2.0, y + height / 2.0]
}
/// The machine's own battery shows a level glyph, a device's its own glyph and then a level glyph.
fn battery_right(battery: &Value) -> bool {
    let of = |key: &str| battery[key].as_str().unwrap_or_default();
    let is_level = |text: &str| {
        let mut glyphs = text.chars();
        let level = |c| matches!(c, '\u{f0079}'..='\u{f0082}' | '\u{f008e}' | '\u{f0084}');
        glyphs.next().is_some_and(level) && glyphs.next().is_none()
    };
    let (icon, level) = (of("icon"), of("level_icon"));
    let right = match of("kind") {
        "BAT" => of("glyphs") == level,
        _ => of("glyphs") == format!("{icon} {level}") && !is_level(icon),
    };
    right && is_level(level)
}
/// What a shell complained about with one of these words, without colours, places and repeats.
fn complaints(log: &str, words: &[&str]) -> BTreeSet<String> {
    let colour = Regex::new(r"\x1b\[[0-9;]*m").unwrap();
    let lines = log
        .lines()
        .filter(|l| words.iter().any(|word| l.contains(word)));
    let bare = lines.map(|line| colour.replace_all(line, "").into_owned());
    let text = |line: String| {
        line.split_once("qml]")
            .map_or(&*line, |(_, text)| text)
            .trim()
            .into()
    };
    bare.map(text).collect()
}

// The bars of the shell.

const STATE: [&str; 2] = ["topbar", "state"];
const BARS: [&str; 2] = ["mios-topbar", "mios-dock"];

/// A copy of the person's or else the machine's rendered theme for a shell under test, empty if there is none.
fn theme_copy(s: &Session) -> PathBuf {
    let home = s.host.env.get("HOME").cloned().unwrap_or_default();
    let theirs = std::env::var("MIOS_THEME_BRIDGE").ok();
    let theirs = theirs.filter(|path| !path.is_empty()).map(PathBuf::from);
    let theirs = theirs.unwrap_or(Path::new(&home).join(".local/state/mios/theme/theme.json"));
    let found = fs::read_to_string(theirs);
    let found = found.or_else(|_| fs::read_to_string("/etc/mios/theme/theme.json"));
    let theme = s.out.join("theme.json");
    write(&theme, &found.unwrap_or("{}".into()));
    theme
}
/// A session with this shell in place of its own; also the terminal's address. The shell's theme is a copy that a case
/// may change.
fn with_bars(qml: &str) -> Fallible<(Session, Shell, String)> {
    let program = quickshell()?;
    needs(&["alacritty"])?;
    let mut s = Plan::default().open()?;
    let terminal = desktop_is_up(&s)?;
    let theme = theme_copy(&s);
    let shell = Shell::new("shell", &program, qml)
        .env("MIOS_THEME_BRIDGE", theme.display())
        .env("MIOS_NESTED_TOPBAR_ITEMS", "clock,fps,workspaces,batteries");
    shell.start(&mut s, &STATE, Value::is_object)?;
    Ok((s, shell, terminal))
}
/// No bar and no reserved rows, as [`fullscreen`] tells it.
fn nothing() -> (usize, Value) {
    (0, json!([0, 0, 0, 0]))
}
/// The window and its output while it is maximized, and how many bars show. The desktop around the session may resize
/// the output meanwhile, so this is measured again until it stays the same.
fn maximized(s: &Session, window: &str) -> Fallible<(Value, Value, usize)> {
    let size = || ["width", "height", "scale", "transform"].map(|key| s.monitor()[key].clone());
    for _ in 0..3 {
        let before = size();
        pip::screen(s, window, "maximized", "set")?;
        pause(1.5);
        let seen = s.window(window).ok_or("the window is gone")?;
        let bars = layers(&s.json("layers"), &BARS).len();
        let output = s.monitor();
        pip::screen(s, window, "maximized", "unset")?;
        pause(1.0);
        if size() == before {
            return Ok((seen, output, bars));
        }
    }
    Err("the session's output keeps changing its size".into())
}
/// How many of these bars show while the window is fullscreen, and the rows that are reserved then.
fn fullscreen(s: &Session, window: &str, bars: &[&str]) -> Fallible<(usize, Value)> {
    s.focus(window)?;
    pip::screen(s, window, "fullscreen", "set")?;
    pause(2.5);
    let seen = (
        layers(&s.json("layers"), bars).len(),
        s.monitor()["reserved"].clone(),
    );
    pip::screen(s, window, "fullscreen", "unset")?;
    pause(1.5);
    Ok(seen)
}
fn bars_keep_their_rows() -> Check {
    let (mut s, shell, terminal) = with_bars(&qml("Nested.qml"))?;
    let (width, _) = extent(&s.monitor());
    for bar in BARS {
        let place = layers(&s.json("layers"), &[bar]);
        let centred = |p: &[f64; 4]| (p[0] + p[2] / 2.0 - width / 2.0).abs() <= 1.5;
        let all = !place.is_empty() && place.iter().all(centred);
        each!(place; &format!("{bar} is centred on {width}") => all)?;
    }
    let seen = maximized(&s, &terminal)?;
    each!(seen;
        "a maximized window is between the bars" => between_bars(&seen.0, &seen.1),
        "both bars still show" => seen.2 == BARS.len()
    )?;
    stop_shells(&s.runtime)?;
    pause(1.0);
    let seen = maximized(&s, &terminal)?;
    each!(seen; "without the shell that check fails" => !between_bars(&seen.0, &seen.1))?;

    shell.start(&mut s, &STATE, Value::is_object)?;
    let seen = fullscreen(&s, &terminal, &BARS)?;
    each!(seen; "a fullscreen window hides both bars and their rows" => seen == nothing())?;
    s.close()
}

/// Opens a window over the fullscreen terminal: whether it is in front, and the terminal's fullscreen state.
fn open_over(s: &Session, terminal: &str, class: &str, how: &str) -> Fallible<(bool, Value)> {
    pip::screen(s, terminal, "fullscreen", "set")?;
    pause(1.0);
    let start = format!("exec_cmd('alacritty --class {class} -e sleep 600'{how})");
    s.dispatch(&start)?;
    let shown = |w: &Value| [0, 1].iter().all(|i| w["size"][i].as_f64() > Some(0.0));
    wait(10.0, || s.window(class).filter(shown));
    pause(1.0);
    let window = s.window(class).ok_or(format!("no window of {class}"))?;
    let address = window["address"].as_str().unwrap_or_default();
    let front = s.json("activewindow")["address"] == address && shown(&window);
    let below = s.window(terminal).unwrap_or_default()["fullscreen"].clone();
    s.act(address, "close({W})")?;
    pause(1.0);
    pip::screen(s, terminal, "fullscreen", "unset")?;
    pause(0.8);
    Ok((front, below))
}
fn windows_open_over_a_fullscreen_one() -> Check {
    let (s, _, terminal) = with_bars(&qml("Nested.qml"))?;
    s.focus(&terminal)?;
    let seen = open_over(&s, &terminal, "mios-hud-fg", ", {float=true}")?;
    each!(seen;
        "a floating window opens in front" => seen.0,
        "the window below stays fullscreen" => seen.1 == 2
    )?;
    for (rule, wanted) in [(2, true), (0, false)] {
        let rule = format!("on_focus_under_fullscreen={rule}");
        s.eval(&format!("hl.config({{misc={{{rule}}}}})"))?;
        let (front, _) = open_over(&s, &terminal, "mios-hud-tiled", "")?;
        let what = format!("with {rule} it is {wanted} that a tiled window opens in front");
        ensure(front == wanted, &what, front)?;
    }
    s.close()
}

/// The status island, a real pointer to turn the wheel on it, and the volume that this sets.
struct Wheel {
    volume: KeptVolume,
    pointer: Pointer,
    _folder: tempfile::TempDir,
}
impl Wheel {
    /// Made in the open session and dropped before it closes: other cases that set the volume wait for their session.
    fn new(s: &Session) -> Fallible<Wheel> {
        needs(&["wpctl"])?;
        let folder = tempfile::tempdir()?;
        let (volume, pointer) = (KeptVolume::of(&s.parent)?, Pointer::build(folder.path())?);
        Ok(Wheel {
            volume,
            pointer,
            _folder: folder,
        })
    }
    /// Turns the real wheel over the island: the sound level before and after, in percent.
    fn turn(&self, s: &Session, shell: &Shell, notches: i64) -> Fallible<[i64; 2]> {
        let island = layers(&s.json("layers"), &["mios-topbar"]);
        let island = *island.first().ok_or("no status island")?;
        let middle = island_middle(&shell.ask(s, &STATE), island);
        let level = || -> Fallible<i64> {
            let (level, _) = self.volume.now().ok_or("the sound output is gone")?;
            Ok((level * 100.0).round() as i64)
        };
        let before = level()?;
        let how = format!("scroll:{notches}");
        self.pointer.enter(s, &s.monitor(), middle, &how)?;
        pause(0.6);
        Ok([before, level()?])
    }
}
fn wheel_sets_the_volume() -> Check {
    let (s, shell, _) = with_bars(&qml("Nested.qml"))?;
    let wheel = Wheel::new(&s)?;
    let state = || shell.ask(&s, &STATE)["volume"].clone();
    // Of this many 120ths of a notch: the shell's answer, and what it then shows.
    let turn = |delta: i64| {
        let told = shell.ask(&s, &["topbar", "volumeWheel", &delta.to_string()]);
        pause(0.4);
        (told, state())
    };
    let file = s.out.join("theme.json");
    let theme: Value = serde_json::from_str(&fs::read_to_string(&file)?)?;
    let with = |settings: Value| {
        let mut theme = theme.clone();
        for (key, value) in settings.as_object().unwrap() {
            theme["topbar"][key] = value.clone();
        }
        write(&file, &theme.to_string());
        pause(1.5);
    };
    let first = state();
    let of = |key: &str| first[key].as_i64().unwrap_or(-1);
    let (before, step) = (of("percent"), of("step_pct"));
    each!(first; "the shell sees the sound output" => before >= 0 && step > 0)?;
    let up = if before + step <= 100 { 1 } else { -1 };
    let next = before + up * step;

    let (told, seen) = turn(120 * up);
    let text = seen["text"].as_str().unwrap_or_default();
    each!((&told, &seen);
        &format!("a notch sets {next}%") => told == next && text.ends_with(&format!("{next}%")),
        "the percentage shows" => seen["osd"] == true && seen["chip"] == true,
        "the sound item is hidden" => seen["sound_item"] == false
    )?;
    pause((of("osd_ms") as f64 / 1000.0).max(0.5) + 0.7);
    let seen = state();
    let hidden = seen["osd"] == false && seen["chip"] == false;
    each!(seen; "the percentage hides again" => hidden)?;
    let (told, _) = turn(-120 * up);
    each!(told; &format!("a notch back sets {before}%") => told == before)?;
    let halves = [turn(60 * up).0, turn(60 * up).0];
    turn(-120 * up);
    each!(halves; "two half notches of a fine wheel are one" => halves == [json!(-1), json!(next)])?;

    with(json!({"volume_scroll": false}));
    let (told, seen) = turn(120 * up);
    let none = told == -1 && seen["chip"] == false && seen["percent"] == before;
    each!((&told, &seen); "without volume_scroll the wheel does nothing" => none)?;
    with(json!({}));
    let left = state();
    each!(left; &format!("the volume is still {before}%") => left["percent"] == before)?;
    if before > step {
        with(json!({"volume_max_pct": before - step}));
        let (told, seen) = turn(120);
        let kept = told == before && seen["percent"] == before;
        each!((&told, &seen); &format!("a notch up never lowers {before}% to the greatest") => kept)?;
        with(json!({}));
        wheel.volume.restore();
        pause(0.4);
    }

    let [from, to] = wheel.turn(&s, &shell, up)?;
    let seen = state();
    each!((from, to, &seen);
        "a real notch is one step" => to - from == up * step,
        "a real notch shows the percentage" => seen["chip"] == true
    )?;
    let [_, back] = wheel.turn(&s, &shell, -up)?;
    each!((from, back); "a real notch back undoes it" => back == from)?;
    wheel.volume.restore();
    pause(0.4);
    let (left, found) = (wheel.volume.now(), wheel.volume.found);
    each!((left, found); "volume and mute are as found" => left == Some(found))?;
    drop(wheel);
    s.close()
}
fn older_shell_ignores_the_wheel() -> Check {
    let what = "the Nested.qml of a shell without scroll volume";
    let (s, shell, _) = with_bars(&needs_env("MIOS_QS_OLD_QML", what)?)?;
    let wheel = Wheel::new(&s)?;
    let told = shell.ask(&s, &["topbar", "volumeWheel", "120"]);
    let state = shell.ask(&s, &STATE);
    let notch = if wheel.volume.found.0 < 0.9 { 1 } else { -1 };
    let [from, to] = wheel.turn(&s, &shell, notch)?;
    each!((&told, &state, from, to);
        "it has no wheel call" => told.is_null(),
        "it tells its state, without a volume" => state.is_object() && state["volume"].is_null(),
        "a real notch changes nothing" => from == to
    )?;
    drop(wheel);
    s.close()
}

// A new Quickshell under a storm of windows.

/// What makes a log line a complaint about the shell's own files.
const BROKEN: [&str; 3] = ["ERROR", "is not a type", "not installed"];

/// Moves the windows between new workspaces as fast as it can, then back.
fn churn(s: &Session, windows: &[String], seconds: f64) {
    let send = |to: &dyn Fn(usize) -> String| {
        let call = |(i, window): (usize, &String)| {
            let (to, window) = (to(i), format!("window='address:{window}'"));
            format!("hl.dispatch(hl.dsp.window.move({{workspace='{to}', follow=false, {window}}}))")
        };
        let calls: Vec<String> = windows.iter().enumerate().map(call).collect();
        s.ctl(&["eval", &calls.join(" ")]);
    };
    let (start, mut count) = (Instant::now(), 0);
    while start.elapsed().as_secs_f64() < seconds {
        send(&|i| format!("name:churn{}", (count + i) % 7));
        // An uneven step, so that the windows do not follow a pattern.
        count += windows.len() + start.elapsed().subsec_micros() as usize % 4;
    }
    send(&|_| "1".into());
}
/// How a shell came out of the storm.
#[derive(Debug)]
struct Storm {
    survived: bool,
    /// Whether its Qt bindings stopped following their inputs.
    frozen: Value,
    /// What it logged about the compositor's event socket.
    dropped: bool,
    reconnected: bool,
    hides_the_island: bool,
    between_bars: bool,
    broken: BTreeSet<String>,
}
/// Storms this Quickshell, then stops it while the storm goes on, for which the compositor drops its event socket.
fn storm(name: &str, program: &str) -> Fallible<Storm> {
    quickshell()?;
    needs_path(program)?;
    needs(&["alacritty"])?;
    let mut s = Plan::default().open()?;
    let terminal = desktop_is_up(&s)?;
    pause(2.0);
    stop_shells(&s.runtime)?;
    for _ in 0..4 {
        s.dispatch("exec_cmd('alacritty --class mios-qs-churn -e sleep 900')")?;
    }
    let windows = wait(20.0, || {
        let mut all = s.windows();
        all.retain(|one| one["class"] == "mios-qs-churn");
        let address = |one: &Value| Some(one["address"].as_str()?.to_string());
        let all: Vec<String> = all.iter().filter_map(address).collect();
        (all.len() == 4).then_some(all)
    });
    let windows = windows.ok_or("the four windows do not open")?;
    let output = s.monitor()["name"].as_str().ok_or("no output")?.to_string();
    let probe = [&*format!("reserve-{output}"), "probe"];
    let shell = Shell::new(name, program, &qml("Nested.qml"));
    let sandbox = shell.start(&mut s, &probe, Value::is_object)?;
    let own = *shells(&s.runtime).first().ok_or("no Quickshell runs")?;
    pause(1.0);
    let frozen = || shell.ask(&s, &probe)["qt_bindings_frozen"].clone();
    let mut now = frozen();
    each!(now; "the bindings work before the storm" => now == false)?;
    for _ in 0..3 {
        churn(&s, &windows, 15.0);
        pause(2.0);
        now = frozen();
        if now == true {
            break;
        }
    }
    signal(own, "STOP");
    churn(&s, &windows, 4.0);
    signal(own, "CONT");
    pause(4.0);
    let hides_the_island = fullscreen(&s, &terminal, &BARS[..1])? == nothing();
    let (window, output, _) = maximized(&s, &terminal)?;
    let survived = running(sandbox) && running(own);
    let log = s.log(name);
    s.close()?;
    Ok(Storm {
        survived,
        frozen: now,
        dropped: log.contains("PeerClosedError") || log.contains("event socket disconnected"),
        reconnected: log.contains("event socket reconnected"),
        hides_the_island,
        between_bars: between_bars(&window, &output),
        broken: complaints(&log, &BROKEN),
    })
}
fn candidate() -> Fallible<String> {
    needs_env("MIOS_QUICKSHELL_CANDIDATE", "a staged Quickshell to try")
}
fn candidate_survives_the_storm() -> Check {
    let seen = storm("candidate", &candidate()?)?;
    each!(seen;
        "it still runs" => seen.survived,
        "its bindings still work" => seen.frozen == false,
        "it lost the event socket and connected again" => seen.dropped && seen.reconnected,
        "a fullscreen window hides the island" => seen.hides_the_island,
        "a maximized window is between the bars" => seen.between_bars,
        "it loads our QML without errors" => seen.broken.is_empty()
    )
}
fn unpatched_goes_deaf() -> Check {
    let what = "the same Quickshell without the reconnect patch";
    let seen = storm("unpatched", &needs_env("MIOS_QUICKSHELL_UNPATCHED", what)?)?;
    each!(seen;
        "its bindings still work" => seen.frozen == false,
        "it lost the event socket for good" => seen.dropped && !seen.reconnected,
        "it keeps the island over a fullscreen window" => !seen.hides_the_island
    )
}
fn old_freezes() -> Check {
    let what = "a Quickshell without the update-group fix, such as Fedora's 0.2.1";
    let seen = storm("old", &needs_env("MIOS_QUICKSHELL_OLD", what)?)?;
    each!(seen; "the storm freezes its bindings" => seen.frozen == true)
}
fn candidate_runs_the_whole_desktop() -> Check {
    let (candidate, installed) = (candidate()?, quickshell()?);
    needs(&["dbus-daemon"])?;
    let mut s = Plan::default().open()?;
    desktop_is_up(&s)?;
    let words = [&BROKEN[..], &["TypeError", "ReferenceError"]].concat();
    let mut errors = Vec::new();
    for (name, program) in [("installed", &installed), ("candidate", &candidate)] {
        stop_shells(&s.runtime)?;
        let bus = private_bus(&mut s)?;
        // Empty for each: no settings of the person's can be written, and none of the other's are read.
        let config = s.out.join(format!("config-{name}"));
        fs::create_dir(&config)?;
        let shell = Shell::new(name, program, &qml("Config.qml"))
            .env("XDG_CONFIG_HOME", config.display())
            .env("MIOS_USER_TOML", config.join("mios.toml").display());
        let pid = shell.launch(&mut s)?;
        pause(20.0);
        let (up, log) = (running(pid), s.log(name));
        each!(log;
            &format!("the {name} one loads the desktop") => log.contains("Configuration Loaded"),
            "the candidate stays up" => up || name == "installed"
        )?;
        errors.push(complaints(&log, &words));
        s.stop(bus);
    }
    let new: Vec<_> = errors[1].difference(&errors[0]).collect();
    each!(new; "the candidate complains about nothing new" => new.is_empty())?;
    s.close()
}

fn judgements() -> Check {
    // A phone's output that is turned: 720 rows.
    let output = json!({"width": 1440, "height": 2560, "scale": 2.0, "transform": 1,
        "reserved": [0, 44, 0, 72]});
    assert_eq!(extent(&output), (1280.0, 720.0));
    let window = json!({"fullscreen": 1, "at": [0, 44], "size": [1280, 604]});
    assert!(between_bars(&window, &output));
    for (what, key, value) in [
        ("not maximized", "fullscreen", json!(2)),
        ("under the top bar", "at", json!([0, 43])),
        ("under the dock", "size", json!([1280, 605])),
        ("no width", "size", json!([0, 604])),
        ("no height", "size", json!([1280, -142])),
    ] {
        let mut bad = window.clone();
        bad[key] = value;
        assert!(!between_bars(&bad, &output), "{what}");
    }
    for (height, enough) in [(120, true), (119, false)] {
        let low = json!({"height": 116 + height, "scale": 1.0, "reserved": [0, 44, 0, 72]});
        let window = json!({"fullscreen": 1, "at": [0, 44], "size": [1280, height]});
        assert_eq!(between_bars(&window, &low), enough, "{height} rows left");
    }
    // Once seen: a shrunk output, and a window inside the rows only by its negative height.
    let low = json!({"height": 328, "scale": 1.0, "reserved": [0, 176, 0, 288]});
    let lost = json!({"fullscreen": 1, "at": [0, 176], "size": [444, -142]});
    assert!(!between_bars(&lost, &low));
    let bare = json!({"height": 720, "scale": 1.0, "reserved": [0, 0, 0, 0]});
    assert!(!between_bars(&window, &bare), "no bars");

    let one = |name: &str, x: u32| json!({"namespace": name, "x": x, "y": 2, "w": 30, "h": 4});
    let all =
        json!({"A": {"levels": {"2": [one("bar", 1)]}}, "B": {"levels": {"2": [one("x", 5)]}}});
    let bar = [1.0, 2.0, 30.0, 4.0];
    assert_eq!(layers(&all, &["bar"]), [bar]);
    assert!(layers(&all["B"], &["bar"]).is_empty() && layers(&Value::Null, &["bar"]).is_empty());
    let drawn = json!({"hud": {"x": 10, "width": 4}});
    assert_eq!(island_middle(&Value::Null, bar), [16.0, 4.0]);
    assert_eq!(island_middle(&drawn, bar), [12.0, 4.0]);

    let (empty, full, alert) = ("\u{f0079}", "\u{f0082}", "\u{f0084}");
    for (kind, icon, level, glyphs, right) in [
        ("BAT", "", empty, empty, true),
        ("BAT", "", empty, "x \u{f0079}", false),
        ("BAT", "", "x", "x", false),
        ("MOUSE", "m", full, "m \u{f0082}", true),
        ("MOUSE", "m", full, full, false),
        ("MOUSE", alert, full, "\u{f0084} \u{f0082}", false),
    ] {
        let one = json!({"kind": kind, "icon": icon, "level_icon": level, "glyphs": glyphs});
        assert_eq!(battery_right(&one), right, "{one}");
    }
    let log = "\x1b[31mERROR x: [a.qml] A is not a type\nfine\nERROR z: [b.qml] A is not a type\nTypeError: y";
    let told = |words| Vec::from_iter(complaints(log, words));
    assert_eq!(told(&BROKEN), ["A is not a type"]);
    assert_eq!(told(&["TypeError"]), ["TypeError: y"]);
    Ok(())
}

const HYPRCTL: &str = r#"#!/bin/sh
case "$*" in
*instances*) echo '[{"instance":"outer","pid":7}]' ;;
*monitors*) echo '[{"name":"A","width":300,"height":200,"scale":2.0}]' ;;
*clients) echo '[{"address":"0x5","class":"mios-nested-terminal"}]' ;;
esac"#;
const BWRAP: &str = r#"#!/bin/sh
while [ "$1" != -- ]; do shift; done; shift; "$@""#;
const WPCTL: &str = r#"#!/bin/sh
[ "$1" = get-volume ] && exec cat "$XDG_RUNTIME_DIR/level"
echo "$*" >> "$XDG_RUNTIME_DIR/set""#;
const QUICKSHELL: &str = r#"#!/bin/sh
if [ "$1" != ipc ]; then
    [ "$3" = broken ] && { echo "no such file"; exit 1; }
    echo "$*" > "$XDG_RUNTIME_DIR/shown"; echo "$ITEMS"; sleep 300 & wait; exit
fi
case "$6 $7" in
"topbar state") grep -q " $3$" "$XDG_RUNTIME_DIR/shown" && echo "{\"items\":\"$ITEMS\"}" ;;
"topbar name") echo island ;;
*) echo "Function not found." ;;
esac"#;
const VPTR: &str = r#"#!/bin/sh
echo "$* $VPTR_W $VPTR_H" >> "$XDG_RUNTIME_DIR/pointer"; [ "$4" != bad ]"#;

/// A desktop of stand-in programs in this folder, for rows that need no real one.
fn stand_in_desktop(dir: &Path, programs: &[(&str, &str)]) -> Fallible<Host> {
    let bin = dir.join("bin");
    for (name, script) in programs {
        stand_in(&bin, name, script);
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH")?);
    let env = [
        ("PATH", &*path),
        ("XDG_RUNTIME_DIR", dir.to_str().unwrap()),
        ("WAYLAND_DISPLAY", "wl-0"),
        ("HYPRLAND_INSTANCE_SIGNATURE", "outer"),
    ];
    Ok(Host {
        env: env.map(|(k, v)| (k.into(), v.into())).into(),
        launcher: stand_in(&bin, "mios-gen", LAUNCHER),
    })
}
/// Everything above that tests share, with stand-ins for the programs of a desktop.
fn shared_parts() -> Check {
    needs(&["dbus-daemon", "gdbus"])?;
    let folder = tempfile::tempdir()?;
    let (dir, bin) = (folder.path(), folder.path().join("bin"));
    let programs = [
        ("hyprctl", HYPRCTL),
        ("bwrap", BWRAP),
        ("wpctl", WPCTL),
        ("quickshell", QUICKSHELL),
    ];
    let host = stand_in_desktop(dir, &programs)?;
    let program = bin.join("quickshell");
    write(&dir.join("level"), "Volume: 0.40 [MUTED]\n");
    assert_eq!(KeptVolume::of(&host)?.now(), Some((0.4, true)));
    let set = "set-volume @DEFAULT_AUDIO_SINK@ 0.40\nset-mute @DEFAULT_AUDIO_SINK@ 1\n";
    assert_eq!(fs::read_to_string(dir.join("set"))?, set, "it was set back");
    write(&dir.join("level"), "");
    assert!(KeptVolume::of(&host).is_err());

    let mut s = Session::begin(host, Plan::default(), None)?;
    let mut theirs = s.parent.command(&program);
    theirs.args(["--no-duplicate", "--path", "theirs"]);
    let theirs = theirs.process_group(0).spawn()?;
    let other = theirs.id();
    s.started.push(theirs); // It ends with the case.
    let shell = |name: &str| Shell::new(name, program.to_str().unwrap(), &format!("{name}.qml"));
    shell("own").launch(&mut s)?;
    assert_eq!(desktop_is_up(&s)?, "0x5");
    let ours = shell("ours").env("ITEMS", "clock");
    ours.start(&mut s, &STATE, |told| told["items"] == "clock")?;
    assert_eq!(shells(&s.runtime).len(), 1, "the session's own shell ended");
    assert_eq!(s.log("ours").trim(), "clock");
    assert_eq!(ours.ask(&s, &["topbar", "name"]), "island");
    assert!(ours.ask(&s, &["topbar", "volumeWheel"]).is_null());

    let pointer = Pointer(stand_in(&bin, "vptr", VPTR));
    pointer.enter(&s, &s.monitor(), [75.5, 9.0], "scroll:-1")?;
    let went = fs::read_to_string(s.runtime.join("pointer"))?;
    let wanted = ["3 97 hover", "75 9 hover", "75 9 scroll:-1"];
    let wanted = wanted.map(|at| format!("A {at} 150 100\n")).concat();
    assert_eq!(went, wanted);
    let bad = pointer.act(&s, &s.monitor(), [0.0, 0.0], "bad");
    assert!(bad.is_err());

    let first = private_bus(&mut s)?;
    s.stop(first);
    let second = private_bus(&mut s)?;
    let ask = "call --session -d org.freedesktop.DBus -o / -m org.freedesktop.DBus.GetId";
    s.run("gdbus").args(ask.split(' ')).ok()?;
    let bus = s.runtime.join("test-bus").display().to_string();
    has(&s.host.env["DBUS_SESSION_BUS_ADDRESS"], &[&bus])?;
    s.stop(second);
    bare_bus(&mut s)?;
    let ask = ask.replace("GetId", "ListActivatableNames");
    let services = s.run("gdbus").args(ask.split(' ')).ok()?;
    assert_eq!(services.trim(), "(['org.freedesktop.DBus'],)");

    stop_shells(&s.runtime)?;
    assert!(shells(&s.runtime).is_empty());
    let mut broken = shell("broken");
    broken.qml = "broken".into();
    let why = broken.start(&mut s, &STATE, Value::is_object).unwrap_err();
    has(&why.to_string(), &["did not come up", "no such file"])?;
    assert_eq!(shells(dir), [other], "another desktop's shell still runs");
    s.close()
}

fn batteries() -> Check {
    let (s, shell, _) = with_bars(&qml("Nested.qml"))?;
    let state = shell.ask(&s, &STATE);
    s.close()?;
    let all = state["batteries"].as_array();
    let all = all.ok_or("the shell tells no list of batteries")?;
    if all.is_empty() {
        return skip("needs a battery that UPower reports");
    }
    let wrong: Vec<_> = all.iter().filter(|one| !battery_right(one)).collect();
    each!(wrong; "each battery shows its level, a device's also its kind" => wrong.is_empty())
}

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("rows, layers, glyphs and complaints of a shell are judged right", judgements),
    ("only the session's own shells are started, asked and ended", shared_parts),
    ("the bars keep their rows and hide only for a fullscreen window", bars_keep_their_rows),
    ("new windows open in front of a fullscreen one", windows_open_over_a_fullscreen_one),
    ("the wheel on the status island sets the volume and shows it", wheel_sets_the_volume),
    ("a shell from before the scroll volume ignores the wheel", older_shell_ignores_the_wheel),
    ("each battery in the status island has its glyphs", batteries),
    ("a staged Quickshell keeps working after a storm of windows", candidate_survives_the_storm),
    ("a Quickshell without the reconnect patch goes deaf in the storm", unpatched_goes_deaf),
    ("a Quickshell without the update-group fix freezes in the storm", old_freezes),
    ("a staged Quickshell runs the whole desktop shell", candidate_runs_the_whole_desktop),
];
