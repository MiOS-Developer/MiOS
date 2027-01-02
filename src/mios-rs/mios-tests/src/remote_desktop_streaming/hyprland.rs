// AI-hint: A stand-in Hyprland for tests that run mios-rdp-rfb-bridge as a program: hyprctl with monitors, rules and a cursor, session instances with an event socket, and the running bridge with its display service.
// AI-related: src/mios-rs/mios-tests/src/remote_desktop_streaming/stage.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming/rdp_bridge.rs, src/mios-rs/mios-runtime/src/port/mios_rdp_rfb_bridge.rs
use super::stage::*;
use crate::support::*;
use regex::Regex;
use serde_json::{from_str, json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{mpsc, Arc, LazyLock, Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{Duration, SystemTime},
};

/// The output the bridge makes for the remote client.
pub const REMOTE: &str = "HEADLESS-MIOS-RDP";

#[derive(Default)]
pub struct State {
    pub monitors: Vec<Value>,
    rules: BTreeMap<String, Value>,
    pub devices: BTreeMap<String, String>,
    pub evals: Vec<String>,
    /// Where the cursor was put, and the monitor that had the focus then.
    pub warps: Vec<(i64, i64, String)>,
    pub cursor: (i64, i64),
    focus: String,
    /// How long every hyprctl takes.
    pub delay: Duration,
    /// The size of the last headless output, which is what wayvnc shows.
    pub size: (u32, u32),
}

fn numbered(rest: &str) -> Regex {
    Regex::new(&format!(r"^{rest}$")).unwrap()
}
static RULE: LazyLock<Regex> = LazyLock::new(|| {
    numbered(
        r#"hl\.monitor\(\{output = "([^"]+)", mode = "(\d+)x(\d+)(?:@([\d.]+))?", position = "(-?\d+)x(-?\d+)", scale = ([\d.]+), transform = (\d+)\}\)"#,
    )
});
static DEVICE: LazyLock<Regex> =
    LazyLock::new(|| numbered(r#"hl\.device\(\{name = "([^"]+)", output = "([^"]+)"\}\)"#));
static FOCUS: LazyLock<Regex> =
    LazyLock::new(|| numbered(r#"hl\.dispatch\(hl\.dsp\.focus\(\{monitor = "([^"]+)"\}\)\)"#));
static MOVE: LazyLock<Regex> = LazyLock::new(|| {
    numbered(r"hl\.dispatch\(hl\.dsp\.cursor\.move\(\{x = (-?\d+), y = (-?\d+)\}\)\)")
});

impl State {
    /// Gives a monitor the rule that was set for its name.
    fn apply(&mut self, name: &str) {
        let Some(rule) = self.rules.get(name).cloned() else {
            return;
        };
        for monitor in self.monitors.iter_mut().filter(|m| m["name"] == name) {
            for (key, value) in rule.as_object().unwrap() {
                monitor[key] = value.clone();
            }
            if name.starts_with("HEADLESS-") {
                let side = |key| rule[key].as_u64().unwrap() as u32;
                self.size = (side("width"), side("height"));
            }
        }
    }
    fn eval(&mut self, code: &str) {
        self.evals.push(code.into());
        if let Some(m) = RULE.captures(code) {
            let int = |i: usize| m[i].parse::<i64>().unwrap();
            let real = |i: usize| m[i].parse::<f64>().unwrap();
            let hz = m.get(4).map_or(60.0, |_| real(4));
            let rule = json!({"width": int(2), "height": int(3), "x": int(5), "y": int(6),
                              "scale": real(7), "transform": int(8), "refreshRate": hz});
            self.rules.insert(m[1].into(), rule);
            self.apply(&m[1]);
        } else if let Some(m) = DEVICE.captures(code) {
            self.devices.insert(m[1].into(), m[2].into());
        } else if let Some(m) = FOCUS.captures(code) {
            self.focus = m[1].into();
        } else if let Some(m) = MOVE.captures(code) {
            self.cursor = (m[1].parse().unwrap(), m[2].parse().unwrap());
            let (x, y) = self.cursor;
            self.warps.push((x, y, self.focus.clone()));
        }
    }
    fn hyprctl(&mut self, args: &[&str]) -> String {
        match args {
            ["eval", code, ..] => {
                self.eval(code);
                "ok".into()
            }
            ["-j", "monitors", "all"] => Value::from(self.monitors.clone()).to_string(),
            ["cursorpos"] => format!("{}, {}", self.cursor.0, self.cursor.1),
            ["output", "create", "headless", name, ..] => {
                self.monitors.push(monitor(name, 60.0));
                self.apply(name);
                "ok".into()
            }
            ["output", "remove", name, ..] => {
                self.monitors.retain(|m| m["name"] != *name);
                "ok".into()
            }
            _ => String::new(),
        }
    }
    pub fn monitor(&self, name: &str) -> Option<Value> {
        self.monitors.iter().find(|m| m["name"] == name).cloned()
    }
}
fn monitor(name: &str, hz: f64) -> Value {
    json!({"name": name, "x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 1.0,
           "transform": 0, "refreshRate": hz, "disabled": false})
}

/// A Hyprland session with the monitor HDMI-A-1 (144 Hz, primary) and whatever the bridge makes.
pub struct Desktop {
    pub stage: Stage,
    state: Arc<Mutex<State>>,
    sessions: Vec<Child>,
    sockets: Vec<UnixListener>,
    pub listeners: Arc<Mutex<Vec<UnixStream>>>,
}

impl Desktop {
    pub fn new() -> Desktop {
        let mut desktop = Desktop::without_session();
        desktop.instance("session", "wayland-1", false, 0);
        desktop
    }
    pub fn without_session() -> Desktop {
        let stage = Stage::new();
        let state = Arc::new(Mutex::new(State {
            monitors: vec![monitor("HDMI-A-1", 144.0)],
            cursor: (900, 500),
            ..State::default()
        }));
        let own = state.clone();
        stage.program("hyprctl", move |call, _| {
            let args: Vec<&str> = call.args.iter().map(String::as_str).collect();
            let mut state = lock(&own);
            let (delay, out) = (state.delay, state.hyprctl(&args));
            drop(state);
            thread::sleep(delay);
            (0, out + "\n")
        });
        stage.says("journalctl", 0, ""); // never the real xrdp journal
                                         // `mios-gen display-scale`: a phone gets 2.5, anything else 1.
        stage.program("mios-gen", |call, _| {
            let after = |flag| {
                let at = call.args.iter().position(|a| a == flag).unwrap();
                call.args[at + 1].parse::<u32>().unwrap()
            };
            let phone = matches!(
                (after("--width"), after("--height")),
                (1100, 2080) | (2080, 1100)
            );
            let scale = if phone { 2.5 } else { 1.0 };
            let out = json!({"version": 1, "scale": scale, "source": "fallback-handheld"});
            (0, format!("{out}\n"))
        });
        Desktop {
            stage,
            state,
            sessions: vec![],
            sockets: vec![],
            listeners: Arc::default(),
        }
    }
    /// A running Hyprland, `age` seconds old. A nested one was started with WAYLAND_DISPLAY.
    pub fn instance(&mut self, name: &str, display: &str, nested: bool, age: u64) {
        let mut hyprland = Command::new("sleep");
        hyprland.arg("600").env_clear().env("PATH", "/usr/bin:/bin");
        if nested {
            hyprland.env("WAYLAND_DISPLAY", "wayland-1");
        }
        // The bridge reads its environment, which is there once spawn returns.
        let hyprland = hyprland
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let path = self.stage.at(&format!("hypr/{name}/hyprland.lock"));
        write(&path, &format!("{}\n{display}\n", hyprland.id()));
        let started = SystemTime::now() - Duration::from_secs(age);
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(started)
            .unwrap();
        self.sessions.push(hyprland);
        // mios-rdp looks for a real socket.
        self.sockets
            .push(UnixListener::bind(self.stage.at(display)).unwrap());
    }
    /// Opens the session's event socket; without this the bridge finds none.
    pub fn open_events(&self) {
        let events = UnixListener::bind(self.stage.at("hypr/session/.socket2.sock")).unwrap();
        let listeners = self.listeners.clone();
        thread::spawn(move || {
            for listener in events.incoming().flatten() {
                lock(&listeners).push(listener);
            }
        });
    }
    pub fn event(&self, line: &str) {
        for mut listener in lock(&self.listeners).iter() {
            writeln!(listener, "{line}").ok();
        }
    }
    pub fn state(&self) -> Arc<Mutex<State>> {
        self.state.clone()
    }
    pub fn now(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
    pub fn remote(&self) -> Option<Value> {
        self.now().monitor(REMOTE)
    }
    pub fn primary(&self) -> Value {
        self.now().monitor("HDMI-A-1").unwrap()
    }
    /// What a Hyprland config reload did to the remote output: its rule is gone and the catch-all puts it right of the layout at 1920x1080.
    pub fn reload_config(&self) {
        let mut state = self.now();
        state.rules.remove(REMOTE);
        let displaced = json!({"width": 1920, "height": 1080, "scale": 1.0, "x": 1920, "y": 0,
                               "transform": 0, "refreshRate": 60.0});
        state.rules.insert(REMOTE.into(), displaced);
        state.apply(REMOTE);
        state.rules.remove(REMOTE);
    }
    /// The instance and display of every hyprctl call after the first `skipped`.
    pub fn used(&self, skipped: usize) -> BTreeSet<(String, String)> {
        let calls = self
            .stage
            .all_calls()
            .into_iter()
            .filter(|c| c.tool == "hyprctl");
        calls.skip(skipped).map(|c| c.session).collect()
    }
    /// The settings every bridge here has, with `more` on top.
    pub fn settings(&self, more: Value) -> Value {
        let mut all = json!({
            "mode": "virtual", "virtual_output": REMOTE, "linger_seconds": 0,
            "runtime_dir": self.stage.at(""), "primary_output": "HDMI-A-1",
            "display_scale_cmd": self.stage.at("bin/mios-gen"),
        });
        all.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        all
    }
    pub fn bridge(&self, settings: &Value, args: &[&str]) -> Bridge {
        let config = self.stage.at("bridge.json");
        write(&config, &settings.to_string());
        let mut command = Command::new("bash");
        command
            .arg(repo().join("tools/lib/miosd.sh"))
            .arg("mios-rdp-rfb-bridge")
            .args(args)
            .arg("--config")
            .arg(config)
            .env_clear()
            .env("PATH", self.stage.path())
            .env("HOME", self.stage.at(""))
            .env("LANG", "C.UTF-8");
        for keep in ["MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR"] {
            command.envs(std::env::var_os(keep).map(|value| (keep, value)));
        }
        Bridge::start(command)
    }
    pub fn service(&self, more: Value) -> Service {
        Service::new(self.bridge(&self.settings(more), &["--display-service"]))
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        for listener in lock(&self.listeners).iter() {
            listener.shutdown(Shutdown::Both).ok();
        }
        for session in &mut self.sessions {
            session.kill().ok();
            session.wait().ok();
        }
    }
}

/// The running bridge and what it logged.
pub struct Bridge {
    program: Child,
    log: Arc<Mutex<Vec<String>>>,
    reader: Option<JoinHandle<()>>,
    input: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
}

impl Bridge {
    pub fn start(mut command: Command) -> Bridge {
        let mut program = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let log = Arc::new(Mutex::new(vec![]));
        let (said, out) = (BufReader::new(program.stderr.take().unwrap()), log.clone());
        let reader = thread::spawn(move || {
            said.lines()
                .map_while(Result::ok)
                .for_each(|line| lock(&out).push(line));
        });
        let (tell, lines) = mpsc::channel();
        let answers = BufReader::new(program.stdout.take().unwrap());
        thread::spawn(move || {
            answers
                .lines()
                .map_while(Result::ok)
                .for_each(|line| drop(tell.send(line)));
        });
        let input = program.stdin.take();
        Bridge {
            program,
            log,
            reader: Some(reader),
            input,
            lines,
        }
    }
    pub fn log(&self) -> Vec<String> {
        lock(&self.log).clone()
    }
    pub fn logged(&self, text: &str) -> bool {
        lock(&self.log).iter().any(|line| line.contains(text))
    }
    pub fn ended(&mut self) -> bool {
        self.program.try_wait().unwrap().is_some()
    }
    /// Asks it to stop, as its unit does, and gives its exit code once the whole log is read.
    pub fn stop(&mut self) -> Option<i32> {
        if !self.ended() {
            let pid = self.program.id().to_string();
            Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        }
        if until("the bridge ends", || self.ended()).is_err() {
            self.program.kill().ok();
        }
        let code = self.program.wait().unwrap().code();
        self.reader.take().map(JoinHandle::join);
        code
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

/// `--display-service`: one JSON request per line; the reply carries its id, events have none.
pub struct Service {
    pub bridge: Bridge,
    sent: u64,
}
impl Service {
    pub fn new(bridge: Bridge) -> Service {
        Service { bridge, sent: 0 }
    }
    pub fn call(&mut self, op: &str, more: Value) -> Res<Value> {
        self.sent += 1;
        let mut ask = json!({"op": op, "id": self.sent});
        ask.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        writeln!(self.bridge.input.as_mut().unwrap(), "{ask}").ok(); // a service that is gone shows below
        loop {
            let Ok(line) = self.bridge.lines.recv_timeout(Duration::from_secs(30)) else {
                return Err(format!("no answer to {op}: {:#?}", self.bridge.log()).into());
            };
            let mut answer: Value = from_str(&line)?;
            if answer["id"] == self.sent {
                answer.as_object_mut().unwrap().remove("id");
                return Ok(answer);
            }
        }
    }
    /// A call for a display of this size that must work.
    pub fn sized(&mut self, op: &str, width: u32, height: u32) -> Res<Value> {
        let answer = self.call(op, json!({"width": width, "height": height}))?;
        assert_eq!(answer["ok"], true, "{answer}");
        Ok(answer)
    }
    /// Stops it and gives the log lines with `text`.
    pub fn complaints(mut self, text: &str) -> Vec<String> {
        self.bridge.stop();
        let log = self.bridge.log().into_iter();
        log.filter(|line| line.contains(text)).collect()
    }
}

/// The hello of a service that has no desktop, and its exit at the end of the input.
pub fn hello_without_a_desktop() -> Check {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("c.json");
    let settings = json!({"mode": "virtual", "virtual_output": REMOTE, "runtime_dir": dir.path()});
    fs::write(&config, settings.to_string())?;
    let out = miosd("mios-rdp-rfb-bridge")
        .args([
            "--display-service".as_ref(),
            "--config".as_ref(),
            config.as_os_str(),
        ])
        .input("{\"id\": 7, \"op\": \"hello\"}\n")
        .limit(20)
        .ok()?;
    let hello: Value = from_str(out.lines().next().unwrap_or(""))?;
    assert_eq!(
        (&hello["id"], &hello["ok"], &hello["output"]),
        (&json!(7), &json!(true), &json!(REMOTE))
    );
    Ok(())
}
