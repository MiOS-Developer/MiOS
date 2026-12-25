// AI-hint: Live tests of the desktop: every case opens its own private nested MiOS session, which ends with the case. The person's desktop is only read and sent keys for the nested window.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tools/native/mios-gen/src/nested_session.rs
//! Run them on a MiOS desktop: `MIOS_LIVE_NESTED=1 cargo test -p mios-tests live`. Elsewhere each says what it needs.
//! `MIOS_LIVE_OUT=DIR` keeps logs and pictures.
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

mod controls;
mod framerate;
mod games;
mod nested;
mod pip;
mod room;
mod shaderglass;
mod spawn;

/// Every live case, one topic file each.
pub const CASES: &[&[Case]] = &[
    HELPERS,
    controls::CASES,
    framerate::CASES,
    games::CASES,
    nested::CASES,
    pip::CASES,
    room::CASES,
    shaderglass::CASES,
    spawn::CASES,
];

pub type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

/// The programs a case starts; it is skipped when one is missing.
pub fn needs(programs: &[&str]) -> Check {
    match programs.iter().find(|program| !installed(program)) {
        Some(program) => skip(format!("needs {program}")),
        None => Ok(()),
    }
}
/// A file, device or plugin the case needs.
pub fn needs_path(path: impl AsRef<Path>) -> Check {
    match path.as_ref() {
        path if path.exists() => Ok(()),
        path => skip(format!("needs {}", path.display())),
    }
}
/// A setting of the caller that names something only they have, such as an earlier build.
pub fn needs_env(name: &str, what: &str) -> Fallible<String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value),
        _ => Err(skip(format!("needs {name}: {what}")).unwrap_err()),
    }
}
/// Asks until there is an answer, at most this long.
pub fn wait<T>(seconds: f64, mut ask: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_secs_f64(seconds);
    loop {
        match ask() {
            None if Instant::now() < end => thread::sleep(Duration::from_millis(50)),
            answer => return answer,
        }
    }
}
pub fn pause(seconds: f64) {
    thread::sleep(Duration::from_secs_f64(seconds));
}

/// The desktop the sessions open in: the person's own, or another session of this case.
#[derive(Clone)]
pub struct Host {
    pub env: HashMap<String, String>,
    launcher: PathBuf,
}
impl Host {
    /// This desktop, or the reason there is none.
    pub fn here() -> Fallible<Host> {
        if std::env::var("MIOS_LIVE_NESTED").as_deref() != Ok("1") {
            skip("needs a MiOS desktop session and MIOS_LIVE_NESTED=1")?;
        }
        for name in [
            "HYPRLAND_INSTANCE_SIGNATURE",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
        ] {
            needs_env(name, "run it inside a MiOS desktop session")?;
        }
        needs(&["hyprctl"])?;
        let ours = std::env::var_os("MIOS_NATIVE_BIN_DIR")
            .map(|dir| PathBuf::from(dir).join("mios-gen"))
            .filter(|path| path.is_file());
        let launcher = ours.unwrap_or_else(|| "/usr/bin/mios-gen".into());
        needs_path(&launcher)?;
        Ok(Host {
            env: std::env::vars().collect(),
            launcher,
        })
    }
    fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        command.env_clear().envs(&self.env).stdin(Stdio::null());
        command
    }
    /// `hyprctl` in this desktop.
    pub fn ctl(&self, args: &[&str]) -> String {
        let out = self.command("hyprctl").args(args).output();
        out.map_or_else(
            |_| String::new(),
            |out| String::from_utf8_lossy(&out.stdout).trim().into(),
        )
    }
    pub fn json(&self, what: &str) -> Value {
        let args: Vec<&str> = std::iter::once("-j").chain(what.split(' ')).collect();
        serde_json::from_str(&self.ctl(&args)).unwrap_or(Value::Null)
    }
    /// Its outputs: name, place, size and scale. They must be the same after a case.
    fn outputs(&self) -> Vec<Value> {
        let keep = ["name", "x", "y", "width", "height", "scale", "transform"];
        let all = self.json("monitors all");
        let each = |one: &Value| json!(keep.map(|key| &one[key]));
        all.as_array().into_iter().flatten().map(each).collect()
    }
}

/// How a session is opened: the settings it uses, the launcher's arguments and extra environment.
pub struct Plan {
    pub settings: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}
impl Default for Plan {
    /// The shipped settings, in a picture-in-picture window.
    fn default() -> Plan {
        Plan {
            settings: text("usr/share/mios/mios.toml").into(),
            args: ["--layout", "pip"].map(String::from).into(),
            env: Vec::new(),
        }
    }
}
impl Plan {
    /// Sets `[table] key = value` (a TOML value) in the settings.
    pub fn set(mut self, table: &str, key: &str, value: &str) -> Plan {
        let head = Regex::new(&format!(r"(?m)^\[{}\][^\n]*\n", regex::escape(table))).unwrap();
        let start = match head.find(&self.settings) {
            Some(found) => found.end(),
            None => {
                self.settings += &format!("\n[{table}]\n");
                self.settings.len()
            }
        };
        let rest = &self.settings[start..];
        let end = start + rest.find("\n[").map_or(rest.len(), |at| at + 1);
        let named = |line: &str| line.split('=').next().unwrap().trim() == key;
        let mut lines = self.settings[start..end].split_inclusive('\n');
        let mut at = start;
        let old = lines.find_map(|line| {
            let here = at..at + line.len();
            at = here.end;
            (line.contains('=') && named(line)).then_some(here)
        });
        let new = format!("{key} = {value}\n");
        self.settings
            .replace_range(old.unwrap_or(start..start), &new);
        self
    }
    pub fn args(mut self, args: &[&str]) -> Plan {
        self.args = args.iter().map(|arg| arg.to_string()).collect();
        self
    }
    pub fn env(mut self, name: &str, value: &str) -> Plan {
        self.env.push((name.into(), value.into()));
        self
    }
    /// Opens the session here. One case at a time: they share the screen.
    pub fn open(self) -> Fallible<Session> {
        static ONE: Mutex<()> = Mutex::new(());
        let host = Host::here()?;
        let turn = ONE.lock().unwrap_or_else(|e| e.into_inner());
        Session::begin(host, self, Some(turn))
    }
    /// Opens the session inside another one.
    pub fn open_in(self, parent: &Session) -> Fallible<Session> {
        Session::begin(parent.host.clone(), self, None)
    }
    /// Runs the launcher inside a session, for a start that must be refused: its exit code and output.
    pub fn refused_in(self, parent: &Session) -> Fallible<(i32, String)> {
        let dir = tempfile::tempdir()?;
        let mut launcher = self.launch(&parent.host, dir.path())?;
        let done = wait(30.0, || launcher.try_wait().ok().flatten());
        end(&mut launcher, 0.0);
        let code = done.ok_or("the launcher neither refused nor ended")?;
        let told = fs::read_to_string(dir.path().join("launcher.log"))?;
        Ok((code.code().unwrap_or(-1), told))
    }
    fn launch(&self, host: &Host, dir: &Path) -> Fallible<Child> {
        write(&dir.join("mios.toml"), &self.settings);
        let log = fs::File::create(dir.join("launcher.log"))?;
        let mut command = host.command(&host.launcher);
        for unwanted in ["MIOS_TOML", "DISPLAY", "TMUX", "TMUX_PANE"] {
            command.env_remove(unwanted);
        }
        command
            .arg("nested-session")
            .args(&self.args)
            .env("MIOS_VENDOR_TOML", dir.join("mios.toml"))
            .envs(self.env.iter().cloned())
            .stdout(log.try_clone()?)
            .stderr(log);
        Ok(command.spawn()?)
    }
}

/// Ends a program: politely, then after `seconds` by force.
fn end(child: &mut Child, seconds: f64) {
    if seconds > 0.0 && child.try_wait().ok().flatten().is_none() {
        signal(child.id(), "TERM");
    }
    if wait(seconds, || child.try_wait().ok().flatten()).is_none() {
        child.kill().ok();
        child.wait().ok();
    }
}
pub fn signal(pid: u32, name: &str) {
    let name = format!("-{name}");
    kill_quietly(Command::new("kill").args([&name, "--", &pid.to_string()]));
}
fn kill_quietly(kill: &mut Command) {
    kill.stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok();
}

/// A private MiOS desktop. Dropping it ends its programs and compositor.
pub struct Session {
    /// The desktop inside: its environment starts programs in it.
    pub host: Host,
    parent: Host,
    /// What the launcher wrote about it: session.json.
    pub about: Value,
    /// Scratch files and logs of the case; kept in MIOS_LIVE_OUT.
    pub out: PathBuf,
    /// The session's own runtime folder.
    pub runtime: PathBuf,
    pub pid: u32,
    launcher: Child,
    started: Vec<Child>,
    outputs: Vec<Value>,
    _scratch: Option<tempfile::TempDir>,
    _turn: Option<MutexGuard<'static, ()>>,
}
impl Session {
    /// The shipped desktop in a picture-in-picture window.
    pub fn open() -> Fallible<Session> {
        Plan::default().open()
    }
    fn begin(host: Host, plan: Plan, turn: Option<MutexGuard<'static, ()>>) -> Fallible<Session> {
        // A session with its own seat has its own /tmp.
        let scratch = tempfile::Builder::new()
            .prefix("mios-live-")
            .tempdir_in("/var/tmp")?;
        let (out, scratch) = match std::env::var_os("MIOS_LIVE_OUT") {
            Some(keep) => {
                let out = PathBuf::from(keep).join(scratch.path().file_name().unwrap());
                fs::create_dir_all(&out)?;
                (out, None)
            }
            None => (scratch.path().to_path_buf(), Some(scratch)),
        };
        let outputs = host.outputs();
        let mut launcher = plan.launch(&host, &out)?;
        let folder = Path::new(&host.env["XDG_RUNTIME_DIR"])
            .join(format!("mios-nested-desktop-{}", launcher.id()));
        let mut ended = None;
        let about = wait(60.0, || {
            ended = launcher.try_wait().ok().flatten();
            let file = fs::read_to_string(folder.join("session.json")).unwrap_or_default();
            let about = serde_json::from_str::<Value>(&file).ok();
            about.or(ended.map(|_| Value::Null))
        });
        let about = match about.filter(|about| about.is_object()) {
            Some(about) => about,
            None => {
                end(&mut launcher, 10.0);
                let log = fs::read_to_string(out.join("launcher.log"))?;
                return Err(format!("the session did not start ({ended:?}):\n{log}").into());
            }
        };
        let mut inside = host.clone();
        for unwanted in ["MIOS_TOML", "DISPLAY", "TMUX", "TMUX_PANE"] {
            inside.env.remove(unwanted);
        }
        let runtime = PathBuf::from(about["runtime"].as_str().ok_or("no runtime")?);
        let instance = &about["instance"];
        let pid = instance["pid"].as_u64().ok_or("no compositor pid")? as u32;
        for (name, value) in [
            ("XDG_RUNTIME_DIR", &about["runtime"]),
            ("HYPRLAND_INSTANCE_SIGNATURE", &instance["instance"]),
            ("WAYLAND_DISPLAY", &instance["wl_socket"]),
        ] {
            let value = value.as_str().ok_or(format!("no {name}"))?;
            inside.env.insert(name.into(), value.into());
        }
        let settings = out.join("mios.toml").display().to_string();
        inside.env.insert("MIOS_VENDOR_TOML".into(), settings);
        let session = Session {
            host: inside,
            parent: host,
            about,
            out,
            runtime,
            pid,
            launcher,
            started: Vec::new(),
            outputs,
            _scratch: scratch,
            _turn: turn,
        };
        let name = "HYPRLAND_INSTANCE_SIGNATURE";
        if session.host.env[name] == session.parent.env[name] {
            return Err("the session has the person's own compositor".into());
        }
        let ready = || session.json("monitors").get(0).map(|_| ());
        wait(20.0, ready).ok_or("the session never showed an output")?;
        Ok(session)
    }
    pub fn ctl(&self, args: &[&str]) -> String {
        self.host.ctl(args)
    }
    /// `hyprctl -j` of this, such as "clients" or "getoption plugin:x:y"; null if there is no answer.
    pub fn json(&self, what: &str) -> Value {
        self.host.json(what)
    }
    /// Runs Lua in the compositor. An error fails the case.
    pub fn eval(&self, lua: &str) -> Fallible<String> {
        let told = self.ctl(&["eval", lua]);
        if told.to_lowercase().contains("error") {
            return Err(format!("{lua}: {told}").into());
        }
        Ok(told)
    }
    /// A value of the compositor's Lua, as text. Lua has no other way to answer hyprctl than an error.
    pub fn ask(&self, lua: &str) -> String {
        let told = self.ctl(&["eval", &format!("error({lua},0)")]);
        told.trim_start_matches("error: ").into()
    }
    pub fn dispatch(&self, call: &str) -> Fallible<String> {
        self.eval(&format!("hl.dispatch(hl.dsp.{call})"))
    }
    pub fn monitor(&self) -> Value {
        self.json("monitors")[0].clone()
    }
    /// The output's size as windows see it.
    pub fn size(&self) -> (f64, f64) {
        let one = self.monitor();
        let of = |key: &str| one[key].as_f64().unwrap() / one["scale"].as_f64().unwrap();
        (of("width"), of("height"))
    }
    pub fn windows(&self) -> Vec<Value> {
        let all = self.json("clients");
        all.as_array().cloned().unwrap_or_default()
    }
    /// The window with this address, class or title.
    pub fn window(&self, name: &str) -> Option<Value> {
        let named = |one: &Value| ["address", "class", "title"].iter().any(|k| one[k] == name);
        self.windows().into_iter().find(named)
    }
    /// x, y, width and height of a window.
    pub fn place(&self, name: &str) -> Option<[f64; 4]> {
        let one = self.window(name)?;
        let of = |key: &str, at: usize| one[key][at].as_f64();
        Some([of("at", 0)?, of("at", 1)?, of("size", 0)?, of("size", 1)?])
    }
    /// A command in the session. It gets the session's own screen, bus and settings.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        self.host.command(program)
    }
    /// A checked command in the session, with the caller's HOME.
    pub fn run(&self, program: impl AsRef<OsStr>) -> Run {
        let start = run(program);
        let env = self.host.env.iter();
        env.fold(start, |run, (name, value)| run.env(name, value))
    }
    /// Starts a program that runs until the case ends or [`Session::stop`]. Its output goes to NAME.log.
    pub fn start(&mut self, name: &str, command: &mut Command) -> Fallible<u32> {
        let log = fs::File::create(self.out.join(format!("{name}.log")))?;
        command
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0);
        let child = command.spawn().map_err(|e| format!("{name}: {e}"))?;
        self.started.push(child);
        Ok(self.started.last().unwrap().id())
    }
    pub fn log(&self, name: &str) -> String {
        let bytes = fs::read(self.out.join(format!("{name}.log"))).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }
    pub fn stop(&mut self, pid: u32) {
        if let Some(at) = self.started.iter().position(|child| child.id() == pid) {
            end(&mut self.started.remove(at), 5.0);
            stop_group(pid);
        }
    }
    /// Opens a terminal window of this class and title that runs `script` in sh; gives its address.
    pub fn terminal(&mut self, class: &str, title: &str, script: &str) -> Fallible<String> {
        needs(&["alacritty"])?;
        let mut command = self.command("alacritty");
        command.args(["--class", class, "--title", title, "-e", "sh", "-c", script]);
        self.opened(class, &mut command)
    }
    /// Starts a program and waits for its new window of this class; gives its address.
    pub fn opened(&mut self, class: &str, command: &mut Command) -> Fallible<String> {
        let old: Vec<Value> = self
            .windows()
            .iter()
            .map(|w| w["address"].clone())
            .collect();
        self.start(&format!("window-{class}-{}", old.len()), command)?;
        let new = |w: &Value| w["class"] == class && !old.contains(&w["address"]);
        let window = wait(20.0, || self.windows().into_iter().find(new));
        let window = window.ok_or(format!("no window of {class}"))?;
        Ok(window["address"].as_str().unwrap_or_default().into())
    }
    /// Sends a key "down" or "up" to the session's window, as the desktop around it would.
    pub fn key(&self, mods: &str, key: &str, state: &str) {
        let window = self.about["parent_window"].as_str().unwrap_or_default();
        let window = format!("address:{window}");
        let lua = format!("hl.dispatch(hl.dsp.send_key_state({{mods='{mods}',key='{key}',state='{state}',window='{window}'}}))");
        self.parent.ctl(&["eval", &lua]);
    }
    /// Holds a key this long.
    pub fn hold(&self, mods: &str, key: &str, seconds: f64) {
        self.key(mods, key, "down");
        pause(seconds);
        self.key(mods, key, "up");
    }
    pub fn tap(&self, mods: &str, key: &str) {
        self.hold(mods, key, 0.05);
    }
    /// A picture of the session's output, at the output's own pixels.
    pub fn picture(&self, name: &str) -> Fallible<Picture> {
        needs(&["grim"])?;
        let monitor = self.monitor();
        let scale = monitor["scale"].to_string();
        let output = monitor["name"].as_str().ok_or("no output")?;
        let file = self.out.join(format!("{name}.ppm"));
        let mut grim = self.command("grim");
        let done = grim
            .args(["-t", "ppm", "-s", &scale, "-o", output])
            .arg(&file)
            .output()?;
        if !done.status.success() {
            return Err(String::from_utf8_lossy(&done.stderr).into_owned().into());
        }
        Picture::read(&fs::read(&file)?)
    }
    /// The 3D room's own account of itself, while its plugin is loaded.
    pub fn room(&self) -> Option<Value> {
        let told = self.ask("hl.plugin.hypr3d.export_layout()");
        let json = told.get(told.find('{')?..=told.rfind('}')?)?;
        serde_json::from_str(json).ok()
    }
    /// Opens or closes the 3D room, and waits until it has.
    pub fn toggle_room(&self) -> Check {
        let active = || {
            self.ask("tostring(hl.plugin.hypr3d.active())")
                .contains("true")
        };
        let before = active();
        self.run(&self.host.launcher)
            .args(["hyprland-3d-toggle"])
            .ok()?;
        wait(10.0, || (active() != before).then_some(())).ok_or("the room did not change")?;
        Ok(())
    }
    /// Whether the compositor still answers.
    pub fn alive(&self) -> bool {
        self.json("monitors").is_array()
    }
    /// Ends the session and checks that the desktop around it is as it was.
    pub fn close(self) -> Check {
        let (parent, outputs) = (self.parent.clone(), self.outputs.clone());
        drop(self);
        match parent.outputs() == outputs {
            true => Ok(()),
            false => Err("the case changed the outputs of the desktop around it".into()),
        }
    }
}
fn stop_group(pid: u32) {
    kill_quietly(Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]));
}
impl Drop for Session {
    fn drop(&mut self) {
        for mut child in self.started.drain(..).rev() {
            end(&mut child, 3.0);
            stop_group(child.id());
        }
        // The launcher ends, and tidies up, once its compositor has.
        signal(self.pid, "TERM");
        wait(20.0, || self.launcher.try_wait().ok().flatten());
        end(&mut self.launcher, 10.0);
    }
}

/// Pixels of a screenshot.
#[derive(Clone)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    rgb: Vec<u8>,
}
impl Picture {
    /// Reads a binary PPM, which is what grim writes.
    pub fn read(bytes: &[u8]) -> Fallible<Picture> {
        let (mut words, mut at) = (Vec::new(), 0);
        while words.len() < 4 {
            let rest = bytes.get(at..).ok_or("a cut picture")?;
            let skip = rest.iter().take_while(|b| b.is_ascii_whitespace()).count();
            let word = rest[skip..].iter().take_while(|b| !b.is_ascii_whitespace());
            let length = word.count();
            words.push(std::str::from_utf8(&rest[skip..skip + length])?);
            at += skip + length;
        }
        let (width, height) = (words[1].parse()?, words[2].parse()?);
        let rgb = bytes.get(at + 1..).unwrap_or_default().to_vec();
        if words[0] != "P6" || words[3] != "255" || rgb.len() != width * height * 3 {
            return Err(format!("not a whole P6 picture: {words:?}").into());
        }
        Ok(Picture { width, height, rgb })
    }
    pub fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let from = (y * self.width + x) * 3;
        self.rgb[from..from + 3].try_into().unwrap()
    }
    /// The pixels of a box, row by row, cut at the edges.
    pub fn part(&self, x: usize, y: usize, width: usize, height: usize) -> Picture {
        let (right, bottom) = ((x + width).min(self.width), (y + height).min(self.height));
        let rows = y.min(bottom)..bottom;
        let columns = x.min(right)..right;
        let (width, height) = (columns.len(), rows.len());
        let pixels = rows.flat_map(|y| columns.clone().map(move |x| (x, y)));
        let rgb = pixels.flat_map(|(x, y)| self.at(x, y)).collect();
        Picture { width, height, rgb }
    }
    pub fn pixels(&self) -> impl Iterator<Item = [u8; 3]> + '_ {
        self.rgb.as_chunks().0.iter().copied()
    }
    /// The share of pixels for which this holds.
    pub fn share(&self, holds: impl Fn([u8; 3]) -> bool) -> f64 {
        let all = self.pixels().count().max(1);
        self.pixels().filter(|p| holds(*p)).count() as f64 / all as f64
    }
    /// The average red, green and blue.
    pub fn mean(&self) -> [f64; 3] {
        let all = self.pixels().count().max(1) as f64;
        [0, 1, 2].map(|c| self.pixels().map(|p| f64::from(p[c])).sum::<f64>() / all)
    }
    /// The average difference per channel from a picture of the same size.
    pub fn differs(&self, other: &Picture) -> f64 {
        assert_eq!((self.width, self.height), (other.width, other.height));
        let pairs = self.rgb.iter().zip(&other.rgb);
        let sum: f64 = pairs.map(|(a, b)| f64::from(a.abs_diff(*b))).sum();
        sum / self.rgb.len().max(1) as f64
    }
}

/// Everything above that needs no desktop, with stand-ins for the launcher and hyprctl.
const HELPERS: &[Case] = &[
    ("a private session ends with its case", || {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name).display().to_string();
        let launcher = r#"#!/bin/sh
[ "$3" = refuse ] && { echo "no such layout" >&2; exit 2; }
d=$XDG_RUNTIME_DIR/mios-nested-desktop-$$
mkdir "$d"; sleep 300 & c=$!
trap 'kill $c 2>/dev/null; rm -r "$d"; exit 0' TERM
printf '{"runtime":"%s","parent_window":"0x1","instance":{"pid":%s,"instance":"inner","wl_socket":"wl-9"}}' "$d" "$c" > "$d/s"
mv "$d/s" "$d/session.json"; wait $c; rm -r "$d"
"#;
        let hyprctl = r#"#!/bin/sh
echo "$HYPRLAND_INSTANCE_SIGNATURE $*" >> "$CALLS"
case "$*" in
*monitors*) echo '[{"name":"A","width":300,"height":200,"scale":2.0}]' ;;
*clients) echo '[{"address":"0x5","class":"x","title":"T","at":[1,2],"size":[3,4]}]' ;;
*export_layout*) echo 'error: {"owns_input":true}' ;;
*bad*) echo 'error: no such call' ;;
*) echo ok ;;
esac
"#;
        stand_in(&dir.path().join("bin"), "hyprctl", hyprctl);
        let path = format!("{}:{}", at("bin"), std::env::var("PATH")?);
        let env = [
            ("PATH", path.as_str()),
            ("CALLS", &at("calls")),
            ("XDG_RUNTIME_DIR", &at("")),
            ("WAYLAND_DISPLAY", "wl-0"),
            ("HYPRLAND_INSTANCE_SIGNATURE", "outer"),
            ("MIOS_TOML", "x"),
        ];
        let host = Host {
            env: env.map(|(k, v)| (k.into(), v.into())).into(),
            launcher: stand_in(dir.path(), "mios-gen", launcher),
        };
        let mut session = Session::begin(host, Plan::default(), None)?;
        let (runtime, pid, out) = (session.runtime.clone(), session.pid, session.out.clone());
        assert_eq!(session.size(), (150.0, 100.0));
        assert_eq!(session.place("x"), Some([1.0, 2.0, 3.0, 4.0]));
        assert!(session.window("T").is_some() && session.window("Z").is_none());
        assert_eq!(session.room().unwrap()["owns_input"], true);
        assert!(session.eval("bad").is_err());
        session.tap("SUPER", "k");
        let seen = session.run("sh").args(["-c", "env"]).ok()?;
        has(&seen, &["WAYLAND_DISPLAY=wl-9", "SIGNATURE=inner"])?;
        lacks(&seen, &["MIOS_TOML="])?;
        let mut sleeper = session.command("sh");
        let sleeper =
            session.start("sleeper", sleeper.args(["-c", "sleep 300 & echo $!; wait"]))?;
        let child = wait(5.0, || session.log("sleeper").trim().parse::<u32>().ok()).unwrap();
        let alive = |pid: u32| {
            let state = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            !state.is_empty() && !state.contains(") Z")
        };
        assert!([pid, sleeper, child].iter().all(|pid| alive(*pid)));
        let refused = Plan::default().args(&["--layout", "refuse"]);
        let (code, told) = refused.refused_in(&session)?;
        assert_eq!((code, told.trim()), (2, "no such layout"));
        let failed = Plan::default().args(&["--layout", "refuse"]);
        let failed = failed.open_in(&session).err().unwrap().to_string();
        has(&failed, &["did not start", "no such layout"])?;
        session.close()?;
        let gone = || (![pid, sleeper, child].iter().any(|pid| alive(*pid))).then_some(());
        wait(5.0, gone).ok_or("something still runs")?;
        assert!(!runtime.exists() && (std::env::var("MIOS_LIVE_OUT").is_ok() || !out.exists()));
        // Only keys for its own window went to the desktop around it.
        let calls = fs::read_to_string(at("calls"))?;
        let outer = calls.lines().filter(|call| call.starts_with("outer"));
        let outer = outer.filter(|call| !call.ends_with("-j monitors all"));
        assert!(outer
            .clone()
            .all(|call| call.contains("window='address:0x1'")));
        assert_eq!(outer.count(), 2);
        Ok(())
    }),
    ("a session's settings change only where asked", || {
        let plan = |settings: &str| Plan {
            settings: settings.into(),
            ..Plan::default()
        };
        for (old, new) in [
            (
                "[a]\nb = 1\nbc = 2\n[c]\nb = 3\n",
                "[a]\nb = 9\nbc = 2\n[c]\nb = 3\n",
            ),
            (
                "[a.b]\nb = 0\n[a] # c\nb = 1\n",
                "[a.b]\nb = 0\n[a] # c\nb = 9\n",
            ),
            ("[x]\n\n[a]\nz = 2", "[x]\n\n[a]\nb = 9\nz = 2"),
            ("[x]\nb = 1\n", "[x]\nb = 1\n\n[a]\nb = 9\n"),
        ] {
            assert_eq!(
                plan(&format!("\n{old}")).set("a", "b", "9").settings,
                format!("\n{new}")
            );
        }
        let set = Plan::default().set("desktop.hyprland.hypr3d", "path", "\"/x.so\"");
        let set: toml::Table = set.settings.parse()?;
        assert_eq!(
            set["desktop"]["hyprland"]["hypr3d"]["path"].as_str(),
            Some("/x.so")
        );
        Ok(())
    }),
    ("a screenshot is read whole or refused", || {
        let picture =
            Picture::read(b"P6\n2 2\n255\n\x01\x02\x03\x00\x00\x00\xff\xff\xff\x01\x02\x03")?;
        assert_eq!((picture.at(0, 0), picture.at(1, 1)), ([1, 2, 3], [1, 2, 3]));
        assert_eq!(picture.part(1, 0, 9, 9).mean(), [0.5, 1.0, 1.5]);
        assert_eq!(picture.share(|p| p == [255; 3]), 0.25);
        assert_eq!(picture.differs(&picture), 0.0);
        assert!(Picture::read(b"P6\n2 2\n255\n\x01").is_err());
        assert!(Picture::read(b"P5").is_err());
        Ok(())
    }),
];
