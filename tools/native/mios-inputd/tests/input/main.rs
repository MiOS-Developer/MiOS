// AI-hint: Tests of the mios-inputd program itself on the shipped mios.toml: every controller gesture and what it does, refused settings, the ownership Lua, the console bridge, serve, and private uinput pads.
// AI-related: tools/native/mios-inputd/src/main.rs, usr/share/mios/mios.toml [keybindings.global], usr/share/doc/mios/keybinds.md, docs/design/mios-global-bindings-tests.md
//! No real pad, compositor, VT, gpm or operator tmux is touched: each test has its own folders, sockets and tmux server.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod console;
mod gestures;
mod lua;
mod pads;
mod rules;
mod serve;

use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::{fs::DirBuilderExt, net::UnixListener, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

pub const BIN: &str = env!("CARGO_BIN_EXE_mios-inputd");
pub const SSOT: &str = include_str!("../../../../../usr/share/mios/mios.toml");
/// A host may switch the global chords off; then Start is the cursor and L3+R3 the room, as before those chords.
pub const LEGACY: &str = "[keybindings.global.controller]\nglobal_capture_toggle = false\nwindow_zoom_chord = []\n[keybindings.global.controller.nav]\nstart_options = false\n";

/// Ends a test whose tool this machine lacks. With `MIOS_TESTS_REQUIRE_TOOLS=1` that is a failure.
pub fn lacks(path: &str) -> bool {
    let missing = !Path::new(path).exists();
    if missing {
        let strict = std::env::var("MIOS_TESTS_REQUIRE_TOOLS").is_ok_and(|v| v == "1");
        assert!(!strict, "needs {path}");
        eprintln!("skipped: needs {path}");
    }
    missing
}

pub fn pause(ms: u64) {
    thread::sleep(Duration::from_millis(ms));
}

pub fn until(seconds: u64, mut seen: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(seconds);
    loop {
        if seen() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        pause(25);
    }
}

/// A private system: the shipped settings, an optional host layer, its own home and runtime folder.
pub struct Host {
    pub dir: tempfile::TempDir,
    pub env: Vec<(String, String)>,
}

impl Host {
    pub fn shipped() -> Host {
        Host::on(SSOT, "")
    }
    pub fn with(layer: &str) -> Host {
        Host::on(SSOT, layer)
    }
    pub fn on(ssot: &str, layer: &str) -> Host {
        let host = Host {
            dir: tempfile::tempdir().unwrap(),
            env: Vec::new(),
        };
        host.write("usr/share/mios/mios.toml", ssot);
        host.write("etc/mios/mios.toml", layer);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(host.run_dir())
            .unwrap();
        host
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    pub fn run_dir(&self) -> PathBuf {
        self.path("run")
    }
    pub fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    pub fn env(mut self, name: &str, value: impl std::fmt::Display) -> Host {
        self.env.push((name.into(), value.to_string()));
        self
    }
    /// Any program in this system's environment and nothing of the caller's.
    pub fn program(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("LC_ALL", "C.UTF-8")
            .env("TERM", "linux")
            .env("HOME", self.path("home"))
            .env("TMUX_TMPDIR", self.run_dir())
            .env("XDG_RUNTIME_DIR", self.run_dir())
            .envs(self.env.iter().map(|(k, v)| (k, v)));
        command
    }
    pub fn inputd(&self, args: &[&str]) -> Command {
        let mut command = self.program(BIN);
        command.arg("--root").arg(self.dir.path()).args(args);
        command
    }
    pub fn run(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .inputd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
    pub fn ok(&self, args: &[&str], input: &str) -> String {
        let out = self.run(args, input);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
    pub fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args, "")).unwrap()
    }
    /// What a refused command says.
    pub fn refused(&self, args: &[&str]) -> String {
        let out = self.run(args, "");
        assert!(!out.status.success(), "{args:?} was accepted");
        String::from_utf8(out.stderr).unwrap()
    }
    pub fn argv(&self, action: &str) -> Value {
        self.json(&["resolve-action", action])["argv"].take()
    }
    pub fn controller(&self) -> Value {
        self.json(&["map"])["global"]["controller"].take()
    }
    pub fn tmux(&self, args: &[&str]) -> String {
        let out = self
            .program("tmux")
            .args(["-L", TMUX])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().into()
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        if self.run_dir().join(format!("tmux-{}", uid())).exists() {
            self.tmux(&["kill-server"]);
        }
    }
}
pub const TMUX: &str = "mios-inputd-test";

pub fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

/// A started program: stopped at the end of its test, its output lines collected.
pub struct Running {
    pub child: Child,
    lines: Arc<Mutex<Vec<String>>>,
}
impl Running {
    pub fn start(command: &mut Command) -> Running {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = Arc::new(Mutex::new(Vec::new()));
        for pipe in [
            Box::new(child.stdout.take().unwrap()) as Box<dyn Read + Send>,
            Box::new(child.stderr.take().unwrap()),
        ] {
            let lines = lines.clone();
            thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(pipe).lines().map_while(Result::ok) {
                    lines.lock().unwrap().push(line);
                }
            });
        }
        Running { child, lines }
    }
    pub fn log(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }
    /// The JSON lines that have this key.
    pub fn said(&self, key: &str) -> Vec<Value> {
        records(&self.log(), key)
    }
    pub fn stop(&mut self) -> Option<i32> {
        stop(&mut self.child)
    }
    pub fn ended(&mut self, seconds: u64) -> Option<i32> {
        let mut code = None;
        until(seconds, || {
            code = self
                .child
                .try_wait()
                .unwrap()
                .map(|s| s.code().unwrap_or(-1));
            code.is_some()
        });
        code
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}
fn stop(child: &mut Child) -> Option<i32> {
    if child.try_wait().unwrap().is_none() {
        // SAFETY: the child is not reaped yet, so its pid is still its own.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        if !until(5, || child.try_wait().unwrap().is_some()) {
            child.kill().unwrap();
        }
    }
    child.wait().unwrap().code()
}
pub fn records(log: &str, key: &str) -> Vec<Value> {
    log.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value| value.get(key).is_some())
        .collect()
}

/// A program on its own 100x30 terminal, which stands in for a Linux VT.
pub struct Terminal {
    pub child: Child,
    pub master: OwnedFd,
    pub tty: String,
    shown: Arc<Mutex<Vec<u8>>>,
}
impl Terminal {
    /// With `alias` the program's stdin is /dev/tty, another name of the same terminal.
    pub fn start(mut command: Command, alias: bool) -> Terminal {
        let (mut master, mut slave, mut name) = (0, 0, [0u8; 64]);
        let size = libc::winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: every pointer is to a live local; the two descriptors are owned from here on.
        let (master, slave) = unsafe {
            let made = libc::openpty(
                &mut master,
                &mut slave,
                name.as_mut_ptr().cast(),
                std::ptr::null(),
                &size,
            );
            assert_eq!(made, 0, "openpty");
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        };
        let tty = name.split(|b| *b == 0).next().unwrap();
        let tty = String::from_utf8(tty.to_vec()).unwrap();
        command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                if alias {
                    libc::dup2(libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR), 0);
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        drop(command);
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (mut from, to) = (fs::File::from(master.try_clone().unwrap()), shown.clone());
        thread::spawn(move || {
            let mut buffer = [0; 65536];
            while let Ok(n @ 1..) = from.read(&mut buffer) {
                to.lock().unwrap().extend(&buffer[..n]);
            }
        });
        Terminal {
            child,
            master,
            tty,
            shown,
        }
    }
    pub fn shown(&self) -> String {
        String::from_utf8_lossy(&self.shown.lock().unwrap()).into()
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

/// A stand-in Hyprland on its private socket: it answers mios-inputd's questions and keeps what it was asked to do.
pub struct Compositor(Arc<Mutex<Desk>>);
pub struct Desk {
    pub class: String,
    pub address: String,
    pub pid: u32,
    pub captured: bool,
    pub room: bool,
    pub refuse: bool,
    /// How often it was asked for the focused window.
    pub asked: usize,
    pub done: Vec<String>,
    closed: bool,
    path: PathBuf,
    // A live process for hyprland.lock to name.
    stand_in: Child,
}
impl Compositor {
    pub fn start(runtime: &Path, name: &str) -> Compositor {
        let dir = runtime.join("hypr").join(name);
        fs::create_dir_all(&dir).unwrap();
        let stand_in = Command::new("sleep").arg("600").spawn().unwrap();
        fs::write(
            dir.join("hyprland.lock"),
            format!("{}\nwayland-1\n", stand_in.id()),
        )
        .unwrap();
        let path = dir.join(".socket.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let desk = Arc::new(Mutex::new(Desk {
            class: "org.test.App".into(),
            address: "0xabc".into(),
            pid: std::process::id(),
            captured: false,
            room: false,
            refuse: false,
            asked: 0,
            done: Vec::new(),
            closed: false,
            path,
            stand_in,
        }));
        let desk2 = desk.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                if desk2.lock().unwrap().closed {
                    return;
                }
                stream
                    .set_read_timeout(Some(Duration::from_millis(50)))
                    .unwrap();
                let (mut asked, mut buffer) = (Vec::new(), [0; 65536]);
                while let Ok(n @ 1..) = stream.read(&mut buffer) {
                    asked.extend(&buffer[..n]);
                }
                let answer = desk2
                    .lock()
                    .unwrap()
                    .answer(&String::from_utf8_lossy(&asked));
                stream.write_all(answer.as_bytes()).ok();
            }
        });
        Compositor(desk)
    }
    pub fn desk(&self) -> std::sync::MutexGuard<'_, Desk> {
        self.0.lock().unwrap_or_else(|broken| broken.into_inner())
    }
    pub fn did(&self, what: &str) -> usize {
        self.desk().done.iter().filter(|d| *d == what).count()
    }
    /// The compositor dies: its socket and its process are gone.
    pub fn close(&self) {
        let mut desk = self.desk();
        if !desk.closed {
            desk.closed = true;
            std::os::unix::net::UnixStream::connect(&desk.path).ok();
            fs::remove_file(&desk.path).ok();
            desk.stand_in.kill().unwrap();
            desk.stand_in.wait().unwrap();
        }
    }
}
impl Drop for Compositor {
    fn drop(&mut self) {
        self.close();
    }
}
impl Desk {
    fn answer(&mut self, asked: &str) -> String {
        let word = |after: &str| {
            asked.split_once(after).map_or(String::new(), |(_, rest)| {
                rest.chars().take_while(|c| c.is_alphanumeric()).collect()
            })
        };
        if asked.contains("MIOS_INPUT_CONTEXT") {
            self.asked += 1;
            let state = json!({"class": self.class, "address": self.address, "pid": self.pid, "room": self.room,
                "captured": self.captured, "released": false, "fullscreen": 0, "handler": ""});
            return format!("MIOS_INPUT_CONTEXT:{state}");
        }
        if asked.contains("MIOS_INPUT_WINDOW_OK") {
            let mode = word("local mode=\"");
            self.done.push(format!("window {mode}"));
            if self.refuse {
                return "MIOS_INPUT_WINDOW_FAIL: refused by the test".into();
            }
            self.captured = mode != "off";
            return format!("MIOS_INPUT_WINDOW_OK:{} {}", self.address, self.class);
        }
        if asked.contains("send_key_state") {
            let strokes = regex::Regex::new(r#"key="([^"]*)",state='(\w+)'"#).unwrap();
            let strokes = strokes
                .captures_iter(asked)
                .map(|c| format!("{} {}", &c[1], &c[2]));
            self.done.push(strokes.collect::<Vec<_>>().join(", "));
        } else if asked.contains("hl.dsp.window.move") {
            self.done.push(format!("move {}", word("direction=\"")));
        } else if asked.contains("hl.dsp.focus") {
            self.done.push(format!("focus {}", word("direction=\"")));
        }
        "ok".into()
    }
}
