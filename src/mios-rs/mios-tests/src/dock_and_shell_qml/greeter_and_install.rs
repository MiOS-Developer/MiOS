// AI-hint: The greeter, the keyboard link and installing Quickshell, as rows of the dock_and_shell_qml table.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    error::Error,
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{chown, symlink, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread::sleep,
    time::{Duration, Instant},
};

type Any<T> = Result<T, Box<dyn Error>>;

const QUICKSHELL: &str = "usr/share/mios/quickshell";
const GREETER: &str = "usr/share/mios/greeter";
const LAUNCHER: &str = "usr/libexec/mios/mios-greeter-session";
const SESSIONS: &str = "usr/share/wayland-sessions";
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/dock_and_shell_qml");

fn need(programs: &[&str]) -> Check {
    match programs.iter().find(|program| !installed(program)) {
        Some(program) => skip(format!("{program} is not installed")),
        None => Ok(()),
    }
}

/// Runs a command as a user who is not root, on this machine's files.
fn as_nobody() -> Any<Run> {
    need(&["bwrap"])?;
    let user = "--dev-bind / / --unshare-user --uid 65534 --gid 65534 --die-with-parent";
    let bwrap = || run("bwrap").args(user.split(' '));
    if bwrap().args(["true"]).done()?.code != 0 {
        skip("bwrap may not make user namespaces")?;
    }
    Ok(bwrap())
}

/// Waits for something; false when it has not happened after this many seconds.
fn wait(seconds: u64, mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(seconds);
    loop {
        if done() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        sleep(Duration::from_millis(50));
    }
}

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

// ---- the greeter -------------------------------------------------------------------------------

/// The login daemon's side of one connection. The user mios has the password hunter2; demo has pw1, a greeting and a one-time code.
fn greetd(mut peer: UnixStream, asked: &Mutex<Vec<Value>>) -> Option<()> {
    let error =
        |kind: &str, text: &str| json!({"type": "error", "error_type": kind, "description": text});
    let (mut user, mut steps, mut right, mut open) = (String::new(), vec![], true, false);
    loop {
        let mut size = [0; 4];
        peer.read_exact(&mut size).ok()?;
        let mut body = vec![0; u32::from_ne_bytes(size) as usize];
        peer.read_exact(&mut body).ok()?;
        let request: Value = serde_json::from_slice(&body).ok()?;
        asked.lock().unwrap().push(request.clone());
        let next = |steps: &[(&str, &str, &str)], open: &mut bool| match steps.first() {
            Some((kind, text, _)) => {
                json!({"type": "auth_message", "auth_message_type": kind, "auth_message": text})
            }
            None => {
                *open = true;
                json!({"type": "success"})
            }
        };
        let reply = match request["type"].as_str()? {
            "create_session" if !user.is_empty() => error("error", "a session is already open"),
            "create_session" => {
                user = request["username"].as_str()?.into();
                right = true;
                steps = match &user[..] {
                    "mios" => vec![("secret", "Password:", "hunter2")],
                    "demo" => vec![
                        ("info", "Welcome back", ""),
                        ("secret", "Password:", "pw1"),
                        ("visible", "One-time code:", "424242"),
                    ],
                    _ => vec![("secret", "Password:", "\0")],
                };
                next(&steps, &mut open)
            }
            "post_auth_message_response" if !steps.is_empty() => {
                let (kind, _, answer) = steps.remove(0);
                right &= kind == "info" || request["response"] == answer;
                if steps.is_empty() && !right {
                    user.clear();
                    error("auth_error", "pam_authenticate: AUTH_ERR")
                } else {
                    next(&steps, &mut open)
                }
            }
            "start_session" if open => json!({"type": "success"}),
            "cancel_session" => {
                user.clear();
                steps.clear();
                open = false;
                json!({"type": "success"})
            }
            other => error("error", other),
        };
        let reply = reply.to_string();
        let size = (reply.len() as u32).to_ne_bytes();
        peer.write_all(&[&size, reply.as_bytes()].concat()).ok()?;
    }
}

/// Sends one Wayland message together with an open file; the standard library cannot pass files yet.
fn send_with_file(to: &UnixStream, message: &[u8], file: &fs::File) -> Check {
    use std::ffi::{c_int, c_void};
    #[repr(C)]
    struct Part(*const u8, usize);
    #[repr(C)]
    struct Control(usize, c_int, c_int, c_int, c_int);
    #[repr(C)]
    struct Message(
        *const c_void,
        u32,
        *const Part,
        usize,
        *const Control,
        usize,
        c_int,
    );
    extern "C" {
        fn sendmsg(socket: c_int, message: *const Message, flags: c_int) -> isize;
    }
    let part = Part(message.as_ptr(), message.len());
    let control = Control(20, 1, 1, file.as_raw_fd(), 0); // SOL_SOCKET, SCM_RIGHTS
    let whole = Message(std::ptr::null(), 0, &part, 1, &control, 24, 0);
    // SAFETY: the structs have the C layout of 64-bit Linux and everything they point to outlives the call.
    let sent = unsafe { sendmsg(to.as_raw_fd(), &whole, 0) };
    if sent == message.len() as isize {
        return Ok(());
    }
    Err(format!("sendmsg: {}", std::io::Error::last_os_error()).into())
}

/// A virtual keyboard on the greeter's private compositor.
struct Keys {
    wayland: UnixStream,
    last_id: u32,
    keyboard: u32,
    start: Instant,
}
impl Keys {
    fn connect(socket: &Path) -> Any<Keys> {
        let mut keys = Keys {
            wayland: UnixStream::connect(socket)?,
            last_id: 2,
            keyboard: 0,
            start: Instant::now(),
        };
        let patience = Some(Duration::from_secs(20));
        keys.wayland.set_read_timeout(patience)?;
        let word =
            |body: &[u8], at: usize| u32::from_ne_bytes(body[at..at + 4].try_into().unwrap());
        keys.send(1, 1, &[2])?; // the registry gets id 2
        let globals = keys.sync()?;
        let mut bind = |interface: &str| -> Any<u32> {
            let name = [interface.as_bytes(), b"\0"].concat();
            let found = globals.iter().find(|body| body[8..].starts_with(&name));
            let number = word(
                found.ok_or(format!("the compositor has no {interface}"))?,
                0,
            );
            keys.last_id += 1;
            let mut args = vec![number, name.len() as u32];
            args.extend(name.chunks(4).map(|part| {
                let mut four = [0; 4];
                four[..part.len()].copy_from_slice(part);
                u32::from_ne_bytes(four)
            }));
            args.extend([1, keys.last_id]);
            keys.send(2, 0, &args)?;
            Ok(keys.last_id)
        };
        let seat = bind("wl_seat")?;
        let manager = bind("zwp_virtual_keyboard_manager_v1")?;
        keys.last_id += 1;
        keys.keyboard = keys.last_id;
        keys.send(manager, 0, &[seat, keys.keyboard])?;
        let layout = "xkb_keymap { xkb_keycodes { include \"evdev+aliases(qwerty)\" }; xkb_types { include \"complete\" };
            xkb_compat { include \"complete\" }; xkb_symbols { include \"pc+us+inet(evdev)\" }; };\0";
        let mut file = tempfile::tempfile()?;
        file.write_all(layout.as_bytes())?;
        let message = Self::message(keys.keyboard, 0, &[1, layout.len() as u32]);
        send_with_file(&keys.wayland, &message, &file)?;
        keys.sync()?;
        Ok(keys)
    }
    fn message(object: u32, request: u32, args: &[u32]) -> Vec<u8> {
        let size = (8 + 4 * args.len() as u32) << 16;
        let words = [&[object, size | request], args].concat();
        words.iter().flat_map(|word| word.to_ne_bytes()).collect()
    }
    fn send(&mut self, object: u32, request: u32, args: &[u32]) -> Check {
        Ok(self
            .wayland
            .write_all(&Self::message(object, request, args))?)
    }
    /// Waits until the compositor has read everything; returns the globals it announced meanwhile.
    fn sync(&mut self) -> Any<Vec<Vec<u8>>> {
        self.last_id += 1;
        self.send(1, 0, &[self.last_id])?;
        let mut globals = vec![];
        loop {
            let (mut object, mut rest) = ([0; 4], [0; 4]);
            self.wayland.read_exact(&mut object)?;
            self.wayland.read_exact(&mut rest)?;
            let (object, rest) = (u32::from_ne_bytes(object), u32::from_ne_bytes(rest));
            let mut body = vec![0; (rest >> 16) as usize - 8];
            self.wayland.read_exact(&mut body)?;
            match (object, rest & 0xffff) {
                (1, 0) => {
                    return Err(format!("wayland: {}", String::from_utf8_lossy(&body[12..])).into())
                }
                (2, 0) => globals.push(body),
                (id, 0) if id == self.last_id => return Ok(globals),
                _ => (),
            }
        }
    }
    fn tap(&mut self, code: u32) -> Check {
        for state in [1, 0] {
            let now = self.start.elapsed().as_millis() as u32;
            self.send(self.keyboard, 1, &[now, code, state])?;
        }
        self.sync()?;
        sleep(Duration::from_millis(40));
        Ok(())
    }
    /// Key names separated by spaces; `=text` types the text.
    fn press(&mut self, steps: &str) -> Check {
        for step in steps.split_whitespace() {
            if let Some(text) = step.strip_prefix('=') {
                for letter in text.chars() {
                    let rows = [
                        ("1234567890", 2),
                        ("qwertyuiop", 16),
                        ("asdfghjkl", 30),
                        ("zxcvbnm", 44),
                    ];
                    let code = rows
                        .iter()
                        .find_map(|(row, first)| Some(first + row.find(letter)? as u32));
                    self.tap(code.ok_or("no such key")?)?;
                }
                continue;
            }
            self.tap(match step {
                "Escape" => 1,
                "Tab" => 15,
                "Enter" => 28,
                "F2" => 60,
                "F4" => 62,
                "F10" => 68,
                "F11" => 87,
                "F12" => 88,
                "Up" => 103,
                "Left" => 105,
                "Right" => 106,
                "Down" => 108,
                _ => return Err(format!("no key {step}").into()),
            })?;
        }
        Ok(())
    }
}

/// The greeter's launcher on a private folder: a login daemon, a headless compositor and a stand-in for the text greeter.
struct Greeter {
    dir: tempfile::TempDir,
    launcher: Child,
    asked: Arc<Mutex<Vec<Value>>>,
}
impl Drop for Greeter {
    fn drop(&mut self) {
        let group = format!("-{}", self.launcher.id());
        Command::new("kill")
            .args(["-KILL", "--", &group])
            .stderr(Stdio::null())
            .status()
            .ok();
        self.launcher.kill().ok();
        self.launcher.wait().ok();
    }
}
impl Greeter {
    /// Later arguments and settings win over the usual ones; a `--` in `args` brings another text greeter.
    fn start(args: &[&str], env: &[(&str, &str)]) -> Greeter {
        let dir = tempfile::Builder::new().prefix("mg").tempdir().unwrap(); // socket paths have to be short
        let at = |name: &str| dir.path().join(name);
        let asked = Arc::<Mutex<Vec<Value>>>::default();
        let (listener, log) = (UnixListener::bind(at("greetd")).unwrap(), asked.clone());
        std::thread::spawn(move || {
            for peer in listener.incoming().map_while(Result::ok) {
                greetd(peer, &log);
            }
        });
        let script = "#!/bin/sh\nprintf '%s\\n' $$ \"$*\" \"$GREETD_SOCK\" > \"$0.new\"\nmv \"$0.new\" \"$0.ran\"\n";
        let text_greeter = stand_in(dir.path(), "text", script);
        write(&at("passwd"), "mios:x:1000:1000:MiOS:/home/mios:/bin/bash\ndemo:x:1001:1001:Demo:/home/demo:/bin/bash\n\
            svc:x:990:990:service:/:/usr/sbin/nologin\nnobody2:x:1002:1002::/:/sbin/nologin\n");
        // A keyboard is plugged in unless the case says otherwise; this machine's own devices are never read.
        let keyboard = "I: Bus=0003\nN: Name=\"Synthetic USB keyboard\"\nB: KEY=53ff0000\n";
        write(&at("devices"), keyboard);
        let output = fs::File::create(at("log")).unwrap();
        // Its own session, like the login daemon gives it: in ours the kernel would clear up processes it leaves behind.
        let mut command = Command::new("setsid");
        command
            .arg("sh")
            .arg(repo().join(LAUNCHER))
            .arg("--greeter-dir")
            .arg(repo().join(GREETER))
            .arg("--sessions")
            .arg(repo().join(SESSIONS))
            .args(["--default-session", "hyprland", "--start-timeout", "45"])
            .args(args);
        if !args.contains(&"--") {
            let login = ["--time", "--cmd", "/usr/bin/start me"];
            command.arg("--").arg(text_greeter).args(login);
        }
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("LC_ALL", "C.UTF-8")
            .env("HOME", dir.path())
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("WLR_BACKENDS", "headless")
            .env("WAYLAND_DEBUG", "client")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("GREETD_SOCK", at("greetd"))
            .env("MIOS_GREETER_DRY_RUN", "1")
            .env("MIOS_GREETER_STATE", at("state.json"))
            .env("MIOS_GREETER_PASSWD", at("passwd"))
            .env("MIOS_GREETER_TUIGREET_CACHE", at("none"))
            .env("MIOS_GREETER_TEST_DEVICES", at("devices"))
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(output.try_clone().unwrap())
            .stderr(output);
        let launcher = command.spawn().unwrap();
        Greeter {
            dir,
            launcher,
            asked,
        }
    }
    /// The real glass greeter in the real compositor.
    fn shown(args: &[&str], env: &[(&str, &str)]) -> Any<(Greeter, Keys)> {
        need(&["cage", "qs", "pgrep"])?;
        Greeter::start(args, env).with_keys()
    }
    /// The greeter once it shows its window, and a keyboard on it.
    fn with_keys(self) -> Any<(Greeter, Keys)> {
        let greeter = self;
        if !wait(50, || {
            greeter
                .status()
                .is_some_and(|path| fs::read_to_string(path).is_ok_and(|s| s.trim() == "ready"))
        }) {
            return Err(format!("the greeter never became ready\n{}", greeter.log()).into());
        }
        let mut keys = None;
        wait(5, || {
            keys = Keys::connect(&greeter.dir.path().join("wayland-0")).ok();
            keys.is_some()
        });
        let keys = keys.ok_or("no virtual keyboard")?;
        // Keys sent before the greeter's window has the new keyboard are lost.
        let taken = |line: &str| line.contains("wl_keyboard") && line.contains(".enter(");
        if !wait(20, || {
            greeter
                .file("log")
                .is_some_and(|log| log.lines().any(taken))
        }) {
            return Err(format!("the greeter took no keyboard\n{}", greeter.log()).into());
        }
        Ok((greeter, keys))
    }
    fn file(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.dir.path().join(name)).ok()
    }
    fn log(&self) -> String {
        let log = self.file("log").unwrap_or_default();
        let protocol = |line: &&str| line.starts_with('[') && line.contains('#');
        let said: Vec<&str> = log.lines().filter(|line| !protocol(line)).collect();
        said.join("\n")
    }
    fn status(&self) -> Option<PathBuf> {
        let mut entries = fs::read_dir(self.dir.path()).ok()?.flatten();
        let run = entries.find(|e| e.file_name().to_string_lossy().starts_with("mios-greeter."))?;
        Some(run.path().join("status"))
    }
    fn asked(&self, kind: &str) -> Vec<Value> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .filter(|m| m["type"] == kind)
            .cloned()
            .collect()
    }
    fn exit(&mut self) -> Check {
        let mut code = None;
        if !wait(40, || {
            code = self.launcher.try_wait().unwrap();
            code.is_some()
        }) {
            return Err(format!(
                "the launcher still runs; the daemon was asked {:?}\n{}",
                self.asked,
                self.log()
            )
            .into());
        }
        match code.is_some_and(|code| code.success()) {
            true => Ok(()),
            false => Err(format!("the launcher failed\n{}", self.log()).into()),
        }
    }
    /// The command and environment of the one session that was started, without any text login.
    fn session(&mut self) -> Any<(Value, String)> {
        self.exit()?;
        let started = self.asked("start_session");
        if started.len() != 1 || self.file("text.ran").is_some() {
            return Err(format!(
                "sessions: {started:?}, text login: {:?}\n{}",
                self.file("text.ran"),
                self.log()
            )
            .into());
        }
        Ok((started[0]["cmd"].clone(), started[0]["env"].to_string()))
    }
    /// The launcher must turn into the text greeter: same process, same arguments, same login daemon.
    fn text_login(&mut self, why: &str) -> Check {
        self.exit()?;
        has(&self.log(), &[why])?;
        let ran = self.file("text.ran").ok_or("no text login")?;
        let socket = self.dir.path().join("greetd");
        let wanted = format!("{}\n--time --cmd /usr/bin/start me\n", self.launcher.id());
        has(&ran, &[&wanted])?;
        if !why.contains("socket") {
            has(&ran, &[socket.to_str().unwrap()])?;
        }
        Ok(())
    }
    fn processes(&self) -> Any<Vec<String>> {
        let group = self.launcher.id().to_string();
        let found = run("pgrep")
            .args(["-g", &group, "-x", "qs|quickshell"])
            .ok()?;
        Ok(found.lines().map(str::to_owned).collect())
    }
}

/// Types mios's password, and the name too unless it is `remembered`, with the D-pad keys alone.
/// `input` stands in for the controller's input program.
fn controller_login(remembered: bool, input: Option<&Path>) -> Check {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name).display().to_string();
    // Neither a virtual keyboard nor a controller's touchpad is a keyboard to type on.
    write(
        &dir.path().join("devices"),
        "I: Bus=0006\nN: Name=\"mios-vctl-keyboard\"\nB: KEY=ffffffffffffffff\n\n\
        I: Bus=0005\nN: Name=\"DualSense Wireless Controller Touchpad\"\nB: KEY=2420 10000 0 0 0 0\n",
    );
    let person = json!({"user": "mios", "session": "hyprland"});
    write(&dir.path().join("state"), &person.to_string());
    let (devices, state) = (at("devices"), at("state"));
    let mut env = vec![("MIOS_GREETER_TEST_DEVICES", devices.as_str())];
    if remembered {
        env.push(("MIOS_GREETER_STATE", &state));
    }
    if let Some(input) = input {
        env.push(("MIOS_GREETER_INPUTD", input.to_str().unwrap()));
    }
    let (mut greeter, mut keys) = Greeter::shown(&[], &env)?;
    let settle = || sleep(Duration::from_millis(600));
    // The keyboard on the glass takes the focus: q is lit without any key before, also after it was hidden.
    settle();
    if input.is_some() {
        keys.press("F4")?;
        sleep(Duration::from_millis(200));
        keys.press("F4")?;
        settle();
    }
    let mut enter = |way: &str| -> Check {
        keys.press(way)?;
        let pressed = keys.press("Enter");
        sleep(Duration::from_millis(80));
        pressed
    };
    let nobody = |greeter: &Greeter| {
        let asked = greeter.asked("create_session");
        assert_eq!(asked, [Value::Null; 0], "signed in before the password");
    };
    nobody(&greeter);
    if !remembered {
        for (letter, way) in [
            ("m", "Down Down Right Right Right Right Right Right Right"),
            ("i", "Up Up Left Left"),
            ("o", "Right"),
            ("s", "Down Left Left Left Left Left Left"),
            (
                "Enter",
                "Right Right Right Right Right Right Right Right Right Right",
            ),
        ] {
            enter(way).map_err(|e| format!("{letter}: {e}"))?;
        }
        settle(); // a sign-in at the name would show by now, and the password takes the focus
        nobody(&greeter);
    }
    for (letter, way) in [
        ("h", "Down Right Right Right Right Right Right"),
        ("u", "Up"),
        ("n", "Down Down Right"),
        ("t", "Up Up Left Left Left Left"),
        ("e", "Left Left"),
        ("r", "Right"),
        ("2", "Up Left"),
    ] {
        enter(way).map_err(|e| format!("{letter}: {e}"))?;
    }
    // The compositor may be gone before it answers the last one.
    enter("Down Down Right Right Right Right Right Right Right Right Right Right").ok();
    greeter.session()?;
    assert_eq!(greeter.asked("create_session")[0]["username"], "mios");
    let told = greeter.asked("post_auth_message_response");
    let told: Vec<_> = told.iter().map(|answer| &answer["response"]).collect();
    assert_eq!(told, ["hunter2"]);
    lacks(&greeter.log(), &["hunter2"])
}

fn desktop_session(profile: &str) -> Value {
    json!([
        "/usr/bin/mios-gen",
        "hyprland-session",
        "--hardware-profile",
        profile
    ])
}

/// The remembered session is the other one; the graphics card the machine booted on decides.
fn boot_card(profile: &str, session: &str, remembered: &str) -> Check {
    let state = tempfile::tempdir()?;
    let file = state.path().join("state.json");
    write(&file, &json!({ "session": remembered }).to_string());
    let env = [
        ("MIOS_GREETER_STATE", file.to_str().unwrap()),
        ("MIOS_GREETER_BOOT_SESSION", session),
    ];
    let (mut greeter, mut keys) = Greeter::shown(&["--default-session", session], &env)?;
    keys.press("Down Tab =hunter2")?;
    keys.press("Enter").ok(); // the compositor may be gone before it answers
    let (command, _) = greeter.session()?;
    if command != desktop_session(profile) {
        return Err(format!("started {command}").into());
    }
    Ok(())
}

/// The two graphics cards of a machine.
struct Cards {
    /// The PCI addresses of the integrated and the discrete one.
    pci: [String; 2],
    igpu: String,
    dgpu: String,
    dgpu_render: String,
}
/// The cards that MiOS has names for below `root`; a case without both is skipped.
fn cards(root: &Path) -> Any<Cards> {
    let node = |pci: &str, kind: &str| {
        let nodes = fs::read_dir(root.join("sys/class/drm")).ok()?.flatten();
        let mut names = nodes.filter_map(|node| {
            let device = fs::canonicalize(node.path().join("device")).ok()?;
            let name = node.file_name().into_string().ok()?;
            // card1-DP-1 is a connector of card1.
            let same = name.starts_with(kind) && !name.contains('-') && device.ends_with(pci);
            same.then(|| format!("/dev/dri/{name}"))
        });
        names.next()
    };
    let find = || {
        let pci = |name: &str| fs::read_to_string(root.join("etc/mios/hyprland").join(name));
        let pci = |name: &str| Some(pci(name).ok()?.trim().to_owned()).filter(|p| !p.is_empty());
        let pci = [pci("igpu-pci")?, pci("dgpu-pci")?];
        Some(Cards {
            igpu: node(&pci[0], "card")?,
            dgpu: node(&pci[1], "card")?,
            dgpu_render: node(&pci[1], "renderD")?,
            pci,
        })
    };
    let none = "needs a machine with the two graphics cards named in /etc/mios/hyprland";
    find().ok_or_else(|| skip(none).unwrap_err())
}

/// What mios-gen plans for these cards with the shipped settings, `from` in them replaced by `to`.
fn card_plan(cards: &Cards, command: &[&str], from: &str, to: &str) -> Any<Value> {
    let settings = "usr/share/mios/mios.toml";
    has(text(settings), &[from])?;
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name);
    write(&at(settings), &text(settings).replacen(from, to, 1));
    for (name, pci) in ["igpu", "dgpu"].iter().zip(&cards.pci) {
        write(
            &at(&format!("etc/mios/hyprland/{name}-pci")),
            &format!("{pci}\n"),
        );
    }
    for program in [LAUNCHER, "usr/bin/cage", "usr/bin/alacritty"] {
        stand_in(dir.path(), program, "#!/bin/sh\n");
    }
    let plan = native("mios-gen").args(command).args(["--dry-run"]);
    let plan = plan.args(["--root".as_ref(), dir.path()]).limit(120).ok()?;
    Ok(serde_json::from_str(&plan)?)
}

// ---- the keyboard link and the shell's files ---------------------------------------------------

/// Runs one case of qml_functions.js on the shell in this folder.
fn qml_functions(case: &str, shell: &Path) -> Any<Run> {
    need(&["node"])?;
    let mobile = serde_json::to_string(setting(&["desktop", "mobile"]))?;
    let args = [
        Path::new(FIXTURES).join("qml_functions.js"),
        shell.into(),
        case.into(),
    ];
    Ok(run("node").args(args).env("MOBILE", mobile))
}

/// The case holds for the shipped files, and fails when `from` in one of them becomes `to`.
fn qml_case(case: &str, breaks: &[(&str, &str, &str, &str)]) -> Check {
    qml_functions(case, &repo().join(QUICKSHELL))?.ok()?;
    let files = [
        "OskBridge",
        "VirtualKeyboard",
        "Config",
        "PortalLoginPopup",
        "Mobile",
    ]
    .map(|f| format!("{QUICKSHELL}/{f}.qml"));
    for (file, from, to, why) in breaks {
        let broken = tree(&files.each_ref().map(|f| &f[..]));
        let (dir, path) = (
            broken.path().join(QUICKSHELL),
            format!("{QUICKSHELL}/{file}.qml"),
        );
        has(text(&path), &[from])?;
        write(&broken.path().join(&path), &text(&path).replace(from, to));
        qml_functions(case, &dir)?.refused(why)?;
    }
    Ok(())
}

/// Lints the greeter as the one module it is, with its linked files in place: the exit code and what was said.
fn lint_greeter(from: &str, to: &str) -> Any<(i32, String)> {
    let name = ["qmllint", "qmllint-qt6", "/usr/lib64/qt6/bin/qmllint"]
        .into_iter()
        .find(|name| installed(name));
    let Some(program) = name else {
        skip("qmllint is not installed")?;
        unreachable!()
    };
    let dir = tempfile::tempdir()?;
    let module = fs::canonicalize(dir.path())?.join("MiOS/Greeter");
    let mut paths = vec![];
    for entry in fs::read_dir(repo().join(GREETER))? {
        let name = entry?.file_name().into_string().unwrap();
        let mut source = text(&format!("{GREETER}/{name}")).to_owned();
        if name == "shell.qml" {
            has(&source, &[from])?;
            source = source.replacen(from, to, 1);
        }
        write(&module.join(&name), &source);
        if name.ends_with(".qml") && (from.is_empty() || name == "shell.qml") {
            paths.push(module.join(name));
        }
    }
    assert!(paths.contains(&module.join("shell.qml")), "{paths:?}");
    let lint = run(program).args(["-I", "/usr/lib64/qt6/qml"]).args(&paths);
    let done = lint.dir(&module).done()?;
    Ok((done.code, done.out + &done.err))
}

// ---- installing a Quickshell candidate ---------------------------------------------------------

const INSTALLER: &str = "src/quickshell/install-candidate.sh";
const MODULES: &str = "usr/lib64/qt6/qml/Quickshell";
const ENTRY: &str = "usr/share/applications/org.quickshell.desktop";
const ICON: &str = "usr/share/icons/hicolor/scalable/apps/org.quickshell.svg";
const STATE: &str = "var/lib/mios-build/rollback/quickshell-candidate";

/// Type, mode, owner and content of everything under a folder.
fn snapshot(top: &Path) -> BTreeMap<PathBuf, (u32, u32, u32, Vec<u8>)> {
    let (mut all, mut todo) = (BTreeMap::new(), vec![top.to_owned()]);
    while let Some(path) = todo.pop() {
        let meta = path.symlink_metadata().unwrap();
        let content = if meta.is_dir() {
            todo.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
            vec![]
        } else if meta.is_symlink() {
            fs::read_link(&path)
                .unwrap()
                .into_os_string()
                .into_encoded_bytes()
        } else {
            fs::read(&path).unwrap()
        };
        let name = path.strip_prefix(top).unwrap().to_owned();
        all.insert(name, (meta.mode(), meta.uid(), meta.gid(), content));
    }
    all
}

/// Who runs the installer: a user on a scratch root, or root on a sandbox whose `/` is that scratch root.
#[derive(Clone, Copy, PartialEq, Debug)]
enum As {
    User,
    LiveRoot,
}

/// A scratch root with the packaged 0.2.1 files, and a staged 0.3.2 as its build leaves it: folders 0700, binary not stripped.
struct Candidate {
    dir: tempfile::TempDir,
    root: PathBuf,
    stage: PathBuf,
    script: PathBuf,
}
impl Drop for Candidate {
    fn drop(&mut self) {
        Command::new("chmod")
            .args(["-R", "u+rwX"])
            .arg(self.dir.path())
            .stderr(Stdio::null())
            .status()
            .ok();
    }
}
fn binary(path: &Path, version: &str, options: &str) -> Check {
    fs::create_dir_all(path.parent().unwrap())?;
    let code = format!("#include <stdio.h>\nint main(void) {{ puts(\"{version}\"); return 0; }}\n");
    run("gcc")
        .args(["-O1", options, "-x", "c", "-", "-o"])
        .args([path])
        .input(&code)
        .ok()?;
    Ok(())
}
fn folders(top: &Path, permissions: u32) {
    for (path, (kind, ..)) in snapshot(top) {
        if kind & 0o170000 == 0o040000 {
            mode(&top.join(path), permissions);
        }
    }
}
fn debug_sections(path: &Path) -> Any<bool> {
    Ok(run("readelf")
        .args(["-S", "-W"])
        .args([path])
        .ok()?
        .contains(".debug_"))
}
impl Candidate {
    fn new() -> Any<Candidate> {
        need(&["gcc", "strip", "readelf"])?;
        as_nobody()?;
        let dir = tempfile::tempdir()?;
        let (root, stage) = (dir.path().join("root"), dir.path().join("stage"));
        let (modules, view) = (
            [MODULES, "/qmldir"].concat(),
            [MODULES, "/Io/FileView.qml"].concat(),
        );
        for (name, content) in [
            (&modules[..], "module Quickshell 021\n"),
            (&view, "// 0.2.1\n"),
            (ENTRY, "[Desktop Entry]\nName=qs 0.2.1\n"),
            (ICON, "<svg/>\n"),
            ("usr/share/unrelated.txt", "not quickshell\n"),
        ] {
            write(&root.join(name), content);
            mode(&root.join(name), 0o644);
        }
        binary(
            &root.join("usr/bin/quickshell"),
            "Quickshell 0.2.1 (packaged)",
            "-s",
        )?;
        symlink("/usr/bin/quickshell", root.join("usr/bin/qs"))?;
        // Where the sandbox puts the machine's own programs, and the script and the stage.
        for name in "host/usr etc proc dev tmp stage shim var".split(' ') {
            fs::create_dir_all(root.join(name))?;
        }
        write(&root.join("script"), "");
        for name in ["lib", "lib64", "bin"] {
            symlink(format!("host/usr/{name}"), root.join(name))?;
        }
        folders(&root, 0o755);
        mode(&root.join("usr/lib64"), 0o555);
        // A namespace with one user cannot drop groups; the staged program still runs.
        let shim =
            "#!/bin/bash\nwhile [[ $# -gt 0 && $1 != -- ]]; do shift; done; shift; exec \"$@\"\n";
        stand_in(&dir.path().join("shim"), "setpriv", shim);
        let script = dir.path().join("script.sh");
        write(&script, text(INSTALLER));
        let new = Candidate {
            dir,
            root,
            stage,
            script,
        };
        new.fresh_stage("Quickshell 0.3.2 (revision test, staged candidate)")?;
        Ok(new)
    }
    fn fresh_stage(&self, version: &str) -> Check {
        if self.stage.exists() {
            fs::remove_dir_all(&self.stage)?;
        }
        let modules =
            "/qmldir /Wayland/_BackgroundEffect/qmldir /WindowManager/qmldir /Io/FileView.qml";
        let modules = modules.split(' ').map(|name| [MODULES, name].concat());
        for name in modules.chain([ENTRY.into(), ICON.into()]) {
            write(&self.stage.join(&name), &format!("0.3.2 {name}\n"));
            mode(&self.stage.join(name), 0o600);
        }
        binary(&self.stage.join("usr/bin/quickshell"), version, "-g3")?;
        symlink("/usr/bin/quickshell", self.stage.join("usr/bin/qs"))?;
        folders(&self.stage, 0o700);
        Ok(())
    }
    /// Changes the script under test, to show that a check of it is what prevents the damage.
    fn broken(self, from: &str, to: &str) -> Any<Candidate> {
        assert_eq!(text(INSTALLER).matches(from).count(), 1, "{from}");
        write(&self.script, &text(INSTALLER).replace(from, to));
        Ok(self)
    }
    /// bash as that caller; `binds` puts more files into the sandbox. The script is $SCRIPT.
    fn bash(&self, who: As, binds: &[&Path], args: &[&str]) -> Run {
        if who == As::User {
            let nobody = as_nobody().unwrap().args(["env"]);
            let script = format!("SCRIPT={}", self.script.display());
            return nobody.args([&script, "bash"]).args(args);
        }
        let live = format!(
            "--die-with-parent --unshare-all --uid 0 --gid 0 --bind {0}/root / --ro-bind /usr /host/usr \
             --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp --ro-bind {0}/stage /stage \
             --ro-bind {0}/script.sh /script --ro-bind {0}/shim /shim --setenv SCRIPT /script \
             --setenv PATH /shim:/host/usr/bin --setenv HOME /tmp",
            self.dir.path().display()
        );
        let bwrap = run("bwrap").args(live.split(' ')).args(binds);
        bwrap.args(["bash"]).args(args)
    }
    fn on(&self, who: As, verb: &str) -> Run {
        let (root, stage) = match who {
            As::User => (self.root.to_str().unwrap(), self.stage.to_str().unwrap()),
            As::LiveRoot => ("/", "/stage"),
        };
        let command = "verb=$1 root=$2 stage=$3; case $verb in plan|install) set -- --stage \"$stage\";; *) set --;; esac
            exec bash \"$SCRIPT\" \"$verb\" --root \"$root\" \"$@\"";
        self.bash(who, &[], &["-c", command, "_", verb, root, stage])
    }
    fn usr(&self) -> BTreeMap<PathBuf, (u32, u32, u32, Vec<u8>)> {
        snapshot(&self.root.join("usr"))
    }
    fn active(&self) -> bool {
        self.root.join(STATE).join("current").exists()
    }
    /// The install is refused for this reason and leaves the root as it was.
    fn refuses(&self, what: &str, attempt: Run, why: &str) -> Check {
        let before = self.usr();
        attempt.refused(why).map_err(|e| format!("{what}: {e}"))?;
        if self.usr() != before || self.active() {
            return Err(format!("{what}: refused, but something was written").into());
        }
        Ok(())
    }
}
pub const CASES: &[Case] = &[
    // ---- the greeter
    ("the greeter's files pass the QML linter, and it sees a broken one", || {
        let (code, said) = lint_greeter("", "")?;
        assert_eq!(code, 0, "{said}");
        let complaint = |line: &str| {
            line.starts_with("Warning:") || line.contains("[syntax]") || line.contains("Error:")
        };
        assert_eq!(said.lines().find(|line| complaint(line)), None, "{said}");
        let (code, said) = lint_greeter("function submit() {", "function submit( {")?;
        // Qt 6.8 names the place and the token it expected, but no category.
        let syntax = regex::Regex::new(r"\[syntax\]|shell\.qml:\d+:\d+: Expected token")?;
        assert!(code != 0 && syntax.is_match(&said), "{code} {said}");
        has(&lint_greeter("GlassButton {", "GlasButton {")?.1, &["GlasButton"])
    }),
    ("the login keyboard is the desktop's own, in a dock without any desktop service", || {
        let linked = fs::read_link(repo().join(GREETER).join("KeyboardLayout.qml"))?;
        assert_eq!(linked, Path::new("../quickshell/KeyboardLayout.qml"));
        let wanted: [(&str, &[&str]); 4] = [
            ("shell", &["id: loginDock", "color: Glass.fill", "barHeight: shell.theme.dockHeight", "anchors.bottom: buttons.top",
                "available: loginDock.y", "iconActive: keyboard.expanded", "case Qt.Key_F4: keyboard.toggle()", "keyboard.enterFocus(false)"]),
            ("LoginKeyboard", &["loginOnly: true", "if (expanded) home()", "navActive: controllerFocusMode && activeFocus", "field.input"]),
            ("GlassButton", &["button.iconActive ? button.theme.cursor"]),
            ("KeyboardLayout", &[r#"if (navActive) navigate("left")"#, "activateFocused()"]),
        ];
        let source = |file: &str| text(&format!("{GREETER}/{file}.qml"));
        for (file, wanted) in wanted {
            has(source(file), wanted).map_err(|e| format!("{file}: {e}"))?;
        }
        lacks(source("shell"), &["VirtualKeyboard {"])?;
        for file in ["shell", "LoginKeyboard"] {
            lacks(source(file), &["OskBridge", "DockLamp", "Quickshell.Hyprland", "mios-osk-send"])?;
        }
        Ok(())
    }),
    ("the greeter launcher is plain sh, and the desktop installs what it starts", || {
        run("sh").args(["-n", LAUNCHER]).ok()?;
        let packages = setting(&["packages", "hyprland", "pkgs"]).as_array().unwrap();
        for package in ["greetd", "cage", "tuigreet"] {
            assert!(packages.iter().any(|p| p.as_str() == Some(package)), "{package}");
        }
        let theme = fs::read_link(repo().join(GREETER).join("Theme.qml"))?;
        assert_eq!(theme, Path::new("../quickshell/Theme.qml"), "the greeter has its own colours");
        need(&["shellcheck"])?;
        run("shellcheck").args(["-s", "sh", LAUNCHER]).ok()?;
        Ok(())
    }),
    ("the launcher turns into the text login whenever the greeter cannot do its work", || {
        let dir = tempfile::tempdir()?;
        let qs = stand_in(dir.path(), "qs", "#!/bin/sh\n");
        for (name, compositor, args, why) in [
            ("ends", "exit 3", "", "status 3, state 'none') without launching a session"),
            ("silent", "sleep 60", "--start-timeout 1", "not ready within 1s"),
            ("hangs", "echo ready > $MIOS_GREETER_STATUS; sleep 60", "--heartbeat-timeout 1", "no heartbeat for"),
            ("asked", "echo fallback > $MIOS_GREETER_STATUS", "", "operator chose text login"),
            ("started", "echo launched > $MIOS_GREETER_STATUS", "", ""),
            ("missing", "", "", "missing missing"),
            ("ends", "", "--client terminal", "terminal (none) missing"),
            ("ends", "", "--client other", "unknown client other"),
            ("ends", "", "--greeter-dir /nonexistent", "/nonexistent/shell.qml missing"),
            ("ends", "", "--drm-device /dev/null0", "/dev/null0 is not a character device"),
            ("ends", "", "no socket", "GREETD_SOCK not a socket"),
        ] {
            let path = dir.path().join(name);
            if !compositor.is_empty() {
                stand_in(dir.path(), name, &format!("#!/bin/sh\n{compositor}\n"));
            }
            let mut env = vec![("MIOS_GREETER_CAGE", path.to_str().unwrap()), ("MIOS_GREETER_QS", qs.to_str().unwrap())];
            if args == "no socket" {
                env.push(("GREETD_SOCK", "/nonexistent"));
            }
            let args: Vec<&str> = args.split_whitespace().filter(|_| args != "no socket").collect();
            let mut greeter = Greeter::start(&args, &env);
            if !why.is_empty() {
                greeter.text_login(why).map_err(|e| format!("{why}: {e}"))?;
                continue;
            }
            greeter.exit()?;
            assert_eq!(greeter.file("text.ran"), None, "text login after a started session");
        }
        Ok(())
    }),
    ("a wrong password asks again and the right one starts the desktop", || {
        let (mut greeter, mut keys) = Greeter::shown(&[], &[])?;
        keys.press("Down Tab =wrongpw Enter")?; // Down picks the first person in passwd, never a service
        assert!(wait(10, || !greeter.asked("cancel_session").is_empty()), "{}", greeter.log());
        assert_eq!(greeter.asked("create_session")[0]["username"], "mios");
        assert_eq!(greeter.asked("post_auth_message_response")[0]["response"], "wrongpw");
        sleep(Duration::from_millis(300)); // the password field takes the focus back and shows nothing new
        assert_eq!(fs::read_to_string(greeter.status().unwrap())?.trim(), "ready");
        keys.press("=hunter2")?;
        keys.press("Enter").ok();
        let (command, env) = greeter.session()?;
        assert_eq!(command, desktop_session("igpu"));
        has(&env, &["\"XDG_SESSION_TYPE=wayland\"", "\"XDG_CURRENT_DESKTOP=Hyprland\""])?;
        let remembered: Value = serde_json::from_str(&greeter.file("state.json").unwrap())?;
        assert_eq!(remembered, json!({"user": "mios", "session": "hyprland"}));
        Ok(())
    }),
    ("another session can be chosen, and a one-time code is asked for after the password", || {
        let sessions = tempfile::tempdir()?;
        for name in ["hyprland.desktop", "tmux-console.desktop"] {
            write(&sessions.path().join(name), text(&format!("{SESSIONS}/{name}")));
        }
        let (mut greeter, mut keys) = Greeter::shown(&["--sessions", sessions.path().to_str().unwrap()], &[])?;
        keys.press("Down Down Tab =pw1 F2 Enter")?;
        // The greeting is answered by itself, then the password.
        let answered = || greeter.asked("post_auth_message_response").iter().any(|m| m["response"] == "pw1");
        assert!(wait(10, answered), "{:?}", greeter.asked);
        sleep(Duration::from_millis(500)); // the code field takes the focus
        keys.press("=424242")?;
        keys.press("Enter").ok();
        assert_eq!(greeter.session()?.0, json!(["/usr/libexec/mios/mios-terminal"]));
        Ok(())
    }),
    ("booting on the integrated card starts its desktop whatever was used last", || {
        boot_card("igpu", "hyprland", "mios-desktop-dgpu")
    }),
    ("booting on the graphics card starts its desktop whatever was used last", || {
        boot_card("dgpu", "mios-desktop-dgpu", "hyprland")
    }),
    ("the two graphics cards of a machine are found by their stored addresses", || {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name);
        let nodes = [("card0", "a"), ("card2", "b"), ("card2-DP-1", "b"), ("renderD128", "a"), ("renderD129", "b"),
            ("card3-DP-1", "connector"), ("renderD130", "connector")];
        for (node, pci) in nodes {
            fs::create_dir_all(at(&format!("sys/class/drm/{node}")))?;
            fs::create_dir_all(at(pci))?;
            symlink(at(pci), at(&format!("sys/class/drm/{node}/device")))?;
        }
        write(&at("etc/mios/hyprland/igpu-pci"), "a\n");
        assert!(cards(dir.path()).is_err(), "one stored address is not enough");
        for wrong in ["c", "connector"] {
            write(&at("etc/mios/hyprland/dgpu-pci"), wrong);
            assert!(cards(dir.path()).is_err(), "no card has the address {wrong}");
        }
        write(&at("etc/mios/hyprland/dgpu-pci"), "b\n");
        let found = cards(dir.path())?;
        assert_eq!(found.pci, ["a", "b"]);
        assert_eq!([found.igpu, found.dgpu, found.dgpu_render], ["card0", "card2", "renderD129"].map(|n| format!("/dev/dri/{n}")));
        Ok(())
    }),
    ("a desktop session lights its own card and leaves the other dark unless told", || {
        let cards = cards(Path::new("/"))?;
        let (igpu, dgpu) = (&cards.igpu, &cards.dgpu);
        let session = |profile, from: &str, to: &str| {
            card_plan(&cards, &["hyprland-session", "--hardware-profile", profile], from, to)
        };
        let plan = session("dgpu", "", "")?;
        let lit = json!([plan["devices"], plan["headless_devices"], plan["render_node"]]);
        assert_eq!(lit, json!([[dgpu], [igpu], cards.dgpu_render]));
        assert_eq!(session("igpu", "", "")?["devices"], json!([igpu]));
        let only = "include_other_devices = false\n# The login greeter on this GPU";
        let plan = session("dgpu", only, &only.replace("false", "true"))?;
        assert_eq!(json!([plan["devices"], plan["headless_devices"]]), json!([[dgpu, igpu], []]));
        Ok(())
    }),
    ("a login typed into the text greeter on the graphics card starts its desktop", || {
        let cards = cards(Path::new("/"))?;
        need(&["cage", "alacritty", "/usr/bin/tuigreet"])?;
        let plan = ["hyprland-greeter", "--kind", "tuigreet", "--hardware-profile", "dgpu"];
        let plan = card_plan(&cards, &plan, "", "")?;
        let dir = tempfile::tempdir()?;
        let config = dir.path().join("terminal.toml");
        write(&config, plan["terminal_config_text"].as_str().ok_or("no terminal settings")?);
        let built = std::env::var("MIOS_NATIVE_BIN_DIR").unwrap_or_default();
        let host = format!("#!/bin/sh\nexport MIOS_NATIVE_BIN_DIR='{built}'\nexec bash '{}' mios-gen \"$@\"\n",
            repo().join("tools/lib/native.sh").display());
        let host = stand_in(dir.path(), "host", &host);
        let terminal = run("sh").args(["-c", "command -v alacritty"]).ok()?;
        let args = ["--client", "terminal", "--start-timeout", "20", "--terminal", terminal.trim(), "--terminal-config",
            config.to_str().unwrap(), "--drm-device", &cards.dgpu, "--", "/usr/bin/tuigreet", "--time", "--asterisks",
            "--cmd", "/usr/bin/mios-gen hyprland-session --hardware-profile dgpu"];
        let env = [("MIOS_GREETER_HOST_CHILD", host.to_str().unwrap())];
        let (mut greeter, mut keys) = Greeter::start(&args, &env).with_keys()?;
        sleep(Duration::from_secs(2)); // the terminal is up before tuigreet reads keys
        keys.press("=mios Enter")?;
        sleep(Duration::from_millis(800));
        keys.press("=hunter2")?;
        keys.press("Enter").ok();
        has(&greeter.session()?.0.to_string(), &["hyprland-session"])?;
        has(&greeter.log(), &["started terminal greeter", &format!("DRM {}", cards.dgpu)])?;
        lacks(&greeter.log(), &["starting text greeter"])
    }),
    ("a controller signs in on the glass keyboard, and its input program stops with the greeter", || {
        let dir = tempfile::tempdir()?;
        let script = "#!/bin/sh\ntrap 'echo stopped >> \"$0.log\"; exit 0' TERM INT\necho \"started $*\" >> \"$0.log\"\n\
            while :; do sleep 0.2; done\n";
        let input = stand_in(dir.path(), "input", script);
        controller_login(true, Some(&input))?;
        assert_eq!(fs::read_to_string(dir.path().join("input.log"))?, "started serve --greeter\nstopped\n");
        Ok(())
    }),
    ("a controller is on the first letter at once when the person is remembered", || {
        controller_login(true, None)
    }),
    ("a controller types the name, then the password", || controller_login(false, None)),
    ("hiding and showing the login keyboard signs nobody in", || {
        // No keyboard is plugged in and nothing has been typed.
        let env = [("MIOS_GREETER_TEST_DEVICES", "/nonexistent-greeter-test-devices")];
        let (mut greeter, mut keys) = Greeter::shown(&[], &env)?;
        for _ in 0..2 {
            keys.press("F4")?;
            sleep(Duration::from_millis(700));
            assert_eq!(fs::read_to_string(greeter.status().unwrap())?.trim(), "ready");
            assert_eq!(greeter.asked("create_session"), [Value::Null; 0]);
            assert!(greeter.launcher.try_wait()?.is_none(), "{}", greeter.log());
        }
        assert_eq!(greeter.file("text.ran"), None);
        Ok(())
    }),
    ("power off and restart need a second press, and Escape takes the first one back", || {
        let marks = tempfile::tempdir()?;
        let mark = |name: &str| marks.path().join(name);
        let command = |name: &str| format!("touch {}", mark(name).display());
        let (off, again) = (command("off"), command("again"));
        let env = [("MIOS_GREETER_POWEROFF_CMD", &off[..]), ("MIOS_GREETER_REBOOT_CMD", &again)];
        let (greeter, mut keys) = Greeter::shown(&[], &env)?;
        keys.press("F12")?;
        assert!(!wait(1, || mark("off").exists()), "one press was enough");
        keys.press("F12")?;
        assert!(wait(10, || mark("off").exists()), "{}", greeter.log());
        keys.press("F11 Escape F11")?;
        assert!(!wait(1, || mark("again").exists()), "Escape did not take it back");
        keys.press("F11")?;
        assert!(wait(10, || mark("again").exists()), "{}", greeter.log());
        Ok(())
    }),
    ("a healthy greeter stays: it shows life, falls back to nothing and never powers off in a test", || {
        let (mut greeter, mut keys) = Greeter::shown(&[], &[])?;
        keys.press("F12 F12")?;
        let status = greeter.status().unwrap();
        let written = || status.metadata().map(|m| (m.mtime(), m.mtime_nsec())).ok();
        let first = written();
        assert!(wait(15, || written() != first), "no sign of life");
        assert_eq!(fs::read_to_string(&status)?.trim(), "ready");
        assert!(greeter.launcher.try_wait()?.is_none(), "{}", greeter.log());
        assert_eq!(greeter.file("text.ran"), None);
        Ok(())
    }),
    ("F10 leaves the greeter for the text login", || {
        let (mut greeter, mut keys) = Greeter::shown(&[], &[])?;
        keys.press("F10").ok();
        greeter.text_login("operator chose text login")
    }),
    ("a greeter that crashes, at the start or later, leaves the text login", || {
        need(&["cage", "qs"])?;
        let env = [("MIOS_GREETER_QS", "/bin/false")];
        Greeter::start(&[], &env).text_login("without launching a session")?;
        let (mut greeter, _keys) = Greeter::shown(&[], &[])?;
        let programs = greeter.processes()?;
        run("kill").args(["-KILL"]).args(&programs).ok()?;
        greeter.text_login("without launching a session")
    }),
    ("a greeter that hangs is ended before the text login starts", || {
        let (mut greeter, _keys) = Greeter::shown(&["--heartbeat-timeout", "7"], &[])?;
        let programs = greeter.processes()?;
        run("kill").args(["-STOP"]).args(&programs).ok()?;
        greeter.text_login("no heartbeat")?;
        let gone = |id: &String| {
            let state = fs::read_to_string(format!("/proc/{id}/stat"));
            state.map_or(true, |stat| stat.rsplit(')').next().unwrap().trim().starts_with('Z'))
        };
        assert!(wait(5, || programs.iter().all(gone)), "the hung greeter was left behind");
        Ok(())
    }),
    // ---- the keyboard link
    ("the focus reporter finds, follows and clears the field on real buses, and says why it cannot", || {
        need(&["node", "dbus-daemon"])?;
        let reporter = ["bash", "tools/lib/miosd.sh", "mios-osk-focus.py"];
        // It refuses root, so the whole private session belongs to another user.
        let known = as_nobody()?.args(reporter).done()?;
        if known.code == 127 {
            return skip(known.err);
        }
        let dir = tempfile::tempdir()?;
        let bus = format!("{FIXTURES}/osk_focus_bus.js");
        let test = as_nobody()?.args(["node", &bus]).args(reporter);
        has(&test.env("XDG_RUNTIME_DIR", dir.path()).ok()?, &["focus reporter passed"])
    }),
    ("typing needs a focused field, a visible keyboard, this seat and the same window", || {
        // The input program's own guards sit in its Wayland loop, which no test can enter without a compositor.
        let source = text("tools/native/mios-inputd/src/osk.rs").split_whitespace().collect::<Vec<_>>();
        has(&source.join(" "), &[
            "if !v { routing.navigation = false; }",
            "routing.navigation = v && routing.visible;",
            "if wl.im_state.available && wl.im_state.active && committable(&text) {",
        ])?;
        qml_case(
            "typing needs a focused field, a visible keyboard, this seat and the same window",
            &[
                ("OskBridge", "if (active && keyboardVisible &&", "if (active &&", "only fading out"),
                ("OskBridge", "if (active && keyboardVisible &&", "if (fieldActive && keyboardVisible &&", "without an input method"),
                ("OskBridge", "&& !!targetAddress && typeof text", "&& typeof text", "no window has the focus"),
                ("OskBridge", "typeof text === \"string\" && text.length > 0", "true", "is not text"),
                ("VirtualKeyboard", " && !altActive", "", "ALT"),
                ("VirtualKeyboard", " && !superActive", "", "SUPER"),
                ("VirtualKeyboard", "DockLamp.addressOf(Hyprland.activeToplevel) !== address", "false", "lost the focus"),
            ],
        )
    }),
    ("dictation types only into the field it was started in, from the chosen microphone", || {
        qml_case(
            "dictation types only into the field it was started in, from the chosen microphone",
            &[
                ("OskBridge", "a.priority - b.priority || ", "", "is not the first"),
                ("OskBridge", "m.name === name) || null", "m.name === name) || list[0]", "the place of a lost one"),
                ("OskBridge", "fallbackGeneration !== voiceFallbackBaseline + 1", "true", "ended the dictation"),
                ("OskBridge", "fallbackGeneration !== voiceFallbackBaseline + 1", "false", "two changes of field"),
                ("OskBridge", "activationGeneration === voiceGeneration", "true", "words went to another field"),
                ("OskBridge", "msg.id !== voiceId || ", "", "an old recording"),
                ("OskBridge", "voiceState !== \"processing\" || ", "", "before Stop"),
                ("OskBridge", " && bridge.voiceState !== \"inserting\"", "", "drop the last words"),
                ("OskBridge", "voiceAllowed && sourcePresent", "voiceAllowed", "unplugged"),
            ],
        )
    }),
    ("the accessibility reporter runs only without a keyboard on this seat and restarts ever slower", || {
        qml_case(
            "the accessibility reporter runs only without a keyboard on this seat and restarts ever slower",
            &[
                ("OskBridge", "bridge.serving && bridge.local", "bridge.local", "turned off in the settings"),
                ("OskBridge", "bridge.physicalKeyboard === false", "!bridge.physicalKeyboard", "\"physical_keyboard\":null"),
                ("OskBridge", "Math.min(30000, fallbackRetryDelay * 2)", "3000", "6000"),
                ("OskBridge", "!fallbackProc.running && !fallbackRetry.running", "!fallbackProc.running", "before the wait was over"),
            ],
        )?;
        has(text(&format!("{QUICKSHELL}/OskBridge.qml")), &["onFallbackEligibleChanged: syncFallback()", "onTriggered: bridge.syncFallback()"])
    }),
    ("a phone's status line keeps its place while its keyboard is open, and a turn drops it", || {
        qml_case(
            "a phone's status line keeps its place while its keyboard is open, and a turn drops it",
            &[
                ("Mobile", "h / w >= a.min_aspect", "true", "a browser tab"),
                ("Mobile", "a.applies_to.indexOf(o.origin) >= 0", "true", "a local screen"),
                ("Mobile", "!(o.logical_height > o.logical_width) || ", "", "a phone on its side"),
                ("Mobile", " && cutouts[name]) seen", " && false) seen", "the keyboard open"),
                ("Mobile", " || !cutouts[name]) return 0", ") return 0", "a browser tab"),
            ],
        )
    }),
    ("the keyboard and the seat of this machine do not count for a person on a phone", || {
        qml_case(
            "the keyboard and the seat of this machine do not count for a person on a phone",
            &[
                ("OskBridge", "onPhone ? false : hostKeyboard", "hostKeyboard", "strictly"),
                ("OskBridge", "hostLocal || (onPhone && available)", "hostLocal", "strictly"),
                ("OskBridge", "(onPhone && available)", "onPhone", "is no seat"),
                ("Mobile", " && outputs[name].origin === \"remote\"", "", "who is on a phone"),
                ("Config", "MiOS.Mobile.onPhone(", "MiOS.Mobile.isMobile(", "the shell's own link"),
            ],
        )
    }),
    ("a keyboard opened by hand keeps the controller only on the window it was opened for", || {
        qml_case(
            "a keyboard opened by hand keeps the controller only on the window it was opened for",
            &[("Config", "&& shellRoot.oskManualTarget !== targetAddress", "&& false", "true !== false")],
        )?;
        // How the shell's parts are joined.
        has(text(&format!("{QUICKSHELL}/Config.qml")), &[
            "keyboardVisible: oskPresentation.routeVisible",
            "physicalKeyboard: oskBridge.physicalKeyboard",
            "fieldActive: oskBridge.fieldActive",
            "independentDockVisible: Object.keys(shellRoot.oskIndependentDocks).length > 0",
        ])?;
        has(text(&format!("{QUICKSHELL}/Sidebar.qml")), &["independentKeyboardShown: dock.keyboardOpen && root.mobile && root.oskWanted"])
    }),
    ("the keyboard stays for a short change of field but takes no input meanwhile", || {
        need(&["qmltestrunner"])?;
        let dir = tempfile::tempdir()?;
        let out = run("qmltestrunner")
            .args(["-input", &format!("{FIXTURES}/tst_osk_presentation.qml")])
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("NO_AT_BRIDGE", "1")
            .ok()?;
        has(&out, &["11 passed, 0 failed"])
    }),
    // ---- the shell's files
    ("the Portal prompt hands the password to the Portal session once and forgets it", || {
        qml_case(
            "the Portal prompt hands the password to the Portal session once and forgets it",
            &[("PortalLoginPopup", "portalData.login(password)", "portalData.refresh()", "refresh is not a function")],
        )?;
        let popup = text(&format!("{QUICKSHELL}/PortalLoginPopup.qml"));
        has(popup, &["echoMode: TextInput.Password", "popup.portalData.stats", "popup.portalData.swarmNodes"])?;
        lacks(popup, &["FileView", "setText", "write"])
    }),
    ("the shell is made of the panel, dock, notices and one Portal prompt on the first screen", || {
        has(text(&format!("{QUICKSHELL}/Config.qml")), &[
            "ShellRoot {",
            "MiOS.PanelWindow {",
            "MiOS.Sidebar {",
            "MiOS.Notifications {",
            "readonly property QtObject portalData: MiOS.PortalSession.portal",
            "MiOS.PortalLoginPopup {",
            "portalData: shellRoot.portalData",
            "primaryOutput: modelData === QS.Quickshell.screens[0]",
        ])?;
        for file in ["PanelWindow", "Sidebar", "Notifications", "NotifModel", "PortalData", "PortalLoginPopup", "Theme"] {
            assert!(!text(&format!("{QUICKSHELL}/{file}.qml")).is_empty(), "{file}");
        }
        has(text("usr/share/mios/hyprland/hyprland.conf"), &["exec-once = quickshell --config /usr/share/mios/quickshell/Config.qml"])?;
        for (session, profile) in [("hyprland", "igpu"), ("mios-desktop-dgpu", "dgpu")] {
            let entry = text(&format!("{SESSIONS}/{session}.desktop"));
            let command = format!("/usr/bin/mios-gen hyprland-session --hardware-profile {profile}");
            assert_eq!(unit_values(entry, "Desktop Entry", "Exec"), [command]);
        }
        Ok(())
    }),
    ("the theme follows its file while the shell runs and keeps its values when the file is broken", || {
        has(text(&format!("{QUICKSHELL}/Theme.qml")), &["path: QS.Quickshell.env(\"MIOS_THEME_BRIDGE\") || \"/etc/mios/theme/theme.json\""])?;
        need(&["qs"])?;
        let dir = tempfile::Builder::new().prefix("mt").tempdir()?;
        let runtime = tempfile::tempdir()?; // Quickshell writes its own quickshell folder there
        let at = |name: &str| dir.path().join(name);
        symlink(repo().join(QUICKSHELL), at("quickshell"))?;
        write(&at("shell.qml"), &fs::read_to_string(format!("{FIXTURES}/theme_bridge.qml"))?);
        write(&at("theme.json"), "{\"font_size\": 23}");
        // Each step waits for the shell to say what it saw of the last one.
        let steps = "qs -p shell.qml > log 2>&1 & shell=$!; trap 'kill $shell' EXIT
            seen() { i=0; until grep -q \"$1\" log; do i=$((i+1)); [ $i -lt 200 ] || { cat log; exit 1; }; sleep 0.1; done; }
            seen 'seen 23 string string string string'; echo '{\"font_size\": 31}' > theme.json
            seen 'seen 31'; echo '{oops' > theme.json; seen unparsable; grep -o 'seen [0-9]*' log | tail -n 1";
        let last = run("sh")
            .args(["-c", steps])
            .dir(dir.path())
            .env("XDG_RUNTIME_DIR", runtime.path())
            .env("MIOS_THEME_BRIDGE", at("theme.json"))
            .env("QT_QPA_PLATFORM", "offscreen")
            .ok()?;
        assert_eq!(last, "seen 31\n");
        Ok(())
    }),
    ("the image build writes a shell only where none is, and never a colour of its own", || {
        let bake = text("automation/66-bake-quickshell.sh");
        lacks(bake, &["color: \"#"])?;
        let from = bake.find("if [[ ! -s \"${DESTDIR}/usr/share/mios/quickshell/Config.qml\"").ok_or("no such step")?;
        let step = &bake[from..from + bake[from..].find("\nfi\n").unwrap() + 4];
        for (before, after) in [("// the shipped shell\n", "// the shipped shell\n"), ("", "Sidebar {}")] {
            let dir = tempfile::tempdir()?;
            let config = dir.path().join(QUICKSHELL).join("Config.qml");
            write(&config, before);
            run("bash").args(["-euc", &format!("mios_log() {{ :; }}\n{step}")]).env("DESTDIR", dir.path()).ok()?;
            has(&fs::read_to_string(config)?, &[after])?;
        }
        Ok(())
    }),
    // ---- installing a Quickshell candidate
    ("installing the candidate changes no folder, and rolling back restores every byte", || {
        for who in [As::User, As::LiveRoot] {
            let new = Candidate::new()?;
            // A real candidate, when the tester names one.
            if let Some(real) = std::env::var_os("MIOS_QS_STAGE") {
                fs::remove_dir_all(&new.stage)?;
                run("cp").args([Path::new("-a"), real.as_ref(), &new.stage]).ok()?;
            }
            let (before, staged) = (new.usr(), snapshot(&new.stage.join("usr")));
            let prefix = if who == As::User { new.root.to_str().unwrap() } else { "" };
            let plan = new.on(who, "plan").ok()?;
            has(&plan, &[&format!("create  {prefix}/{MODULES}/WindowManager/qmldir\n"), &format!("replace {prefix}/usr/bin/quickshell\n")])?;
            assert!(new.usr() == before && !new.active(), "planning wrote something");

            let done = new.on(who, "install").done()?;
            assert_eq!(done.code, 0, "{who:?}: {}", done.err);
            let modes: Vec<&str> = done.err.lines().filter(|line| line.contains("/usr") && line.as_bytes()[0] != b'[').collect();
            assert!(modes.len() == 3 && modes[0].starts_with("755 ") && modes[2].starts_with("555 "), "{modes:?}");
            let after = new.usr();
            for (path, meta) in &before {
                if meta.0 & 0o170000 == 0o040000 {
                    assert_eq!(after.get(path), Some(meta), "folder {path:?}");
                }
            }
            for (path, (kind, _, _, content)) in &staged {
                let wanted = match (kind & 0o170000, path.to_str().unwrap()) {
                    (0o040000, _) if !before.contains_key(path) => (0o040755, vec![]),
                    (0o040000, _) => continue,
                    (_, "bin/qs") => (0o120777, b"quickshell".to_vec()),
                    (_, "bin/quickshell") => (0o100755, after[path].3.clone()),
                    _ => (0o100644, content.clone()),
                };
                assert_eq!((after[path].0, &after[path].3), (wanted.0, &wanted.1), "{path:?}");
            }
            assert!(!after.keys().any(|path| path.to_string_lossy().contains(".mios-new.")), "a temporary file is left");
            assert_eq!(after[Path::new("share/unrelated.txt")], before[Path::new("share/unrelated.txt")]);
            let (program, original) = (new.root.join("usr/bin/quickshell"), new.stage.join("usr/bin/quickshell"));
            assert!(debug_sections(&original)? && !debug_sections(&program)?, "not stripped");
            assert!(program.metadata()?.len() < original.metadata()?.len());
            has(&run(&program).args(["--version"]).ok()?, &["Quickshell 0.3.2 "])?;

            has(&new.on(who, "status").ok()?, &[&format!("active: {prefix}/{STATE}/txn-"), " dir\n"])?;
            let state = new.root.join(STATE);
            let kept = state.join(fs::read_to_string(state.join("current"))?.trim());
            assert_eq!(kept.metadata()?.mode() & 0o777, 0o700);
            assert!(fs::read(kept.join("backup/usr/bin/quickshell"))? == before[Path::new("bin/quickshell")].3, "the backup differs");
            new.on(who, "install").refused("already active")?;
            assert!(new.usr() == after);

            new.on(who, "rollback").ok()?;
            assert!(new.usr() == before, "{who:?}: the rollback left a difference");
            has(&new.on(who, "status").ok()?, &["no active"])?;
            new.on(who, "rollback").refused("no active install")?;
        }
        Ok(())
    }),
    ("a failed install is undone", || {
        let new = Candidate::new()?;
        for after in ["1", "6"] {
            let attempt = new.on(As::User, "install").env("QS_INSTALL_FAIL_AFTER", after);
            new.refuses(after, attempt, "partial install undone")?;
        }
        let failed = fs::read_dir(new.root.join(STATE))?.flatten();
        assert!(failed.filter(|e| e.file_name().to_string_lossy().ends_with(".failed")).count() == 2);
        // A file that cannot be backed up stops it before the first write.
        let before = new.usr();
        mode(&new.root.join(ICON), 0);
        new.on(As::User, "install").refused("partial install undone")?;
        mode(&new.root.join(ICON), 0o644);
        assert!(new.usr() == before && !new.active(), "written although a backup failed");
        // The script itself notices a folder whose mode changed, and files that a rollback left.
        let new = Candidate::new()?.broken("    TEMPS=()\n", "    TEMPS=(); chmod 0700 \"$R/usr/share\"\n")?;
        new.on(As::User, "install").refused("directory modes or owners changed")?;
        let new = Candidate::new()?.broken("create) rm -f -- \"$R/$rel\" ;;", "create) ;;")?;
        new.on(As::User, "install").ok()?;
        new.on(As::User, "rollback").refused("still present")?;
        Ok(())
    }),
    ("an unsafe stage or root is refused and nothing is written", || {
        type Change = fn(&Candidate) -> std::io::Result<()>;
        let cases: &[(&str, &str, Change)] = &[
            ("other program", "outside the candidate's allowlist: usr/bin/evil", |c| fs::write(c.stage.join("usr/bin/evil"), "x")),
            ("file beside an allowed one", "outside the candidate's allowlist", |c| fs::write(c.stage.join(format!("{ENTRY}.bak")), "x")),
            ("tab in a name", "names with tabs", |c| fs::write(c.stage.join(MODULES).join("Io/a\tb"), "x")),
            ("link to elsewhere", "points outside the candidate", |c| {
                fs::remove_file(c.stage.join("usr/bin/qs"))?;
                symlink("/etc/shadow", c.stage.join("usr/bin/qs"))
            }),
            ("other version", "reports 'Quickshell 0.2.9 (other)', expected", |c| {
                c.fresh_stage("Quickshell 0.2.9 (other)").map_err(|e| std::io::Error::other(e.to_string()))
            }),
            ("no program", "stage has no usr/bin/quickshell", |c| fs::remove_file(c.stage.join("usr/bin/quickshell"))),
            ("linked folder in the root", "icons is a symlink", |c| {
                fs::remove_dir_all(c.root.join("usr/share/icons"))?;
                fs::create_dir(c.dir.path().join("elsewhere"))?;
                symlink(c.dir.path().join("elsewhere"), c.root.join("usr/share/icons"))
            }),
        ];
        for (what, why, change) in cases {
            let new = Candidate::new()?;
            change(&new)?;
            new.refuses(what, new.on(As::User, "install"), why)?;
            let elsewhere = new.dir.path().join("elsewhere");
            assert!(!elsewhere.exists() || fs::read_dir(elsewhere)?.next().is_none(), "written through the link");
        }
        let new = Candidate::new()?;
        let stage = new.stage.to_str().unwrap();
        for (args, why) in [
            (&["install", "--stage", stage][..], "--root is required"),
            (&["install", "--root", "/", "--stage", stage], "needs root"),
            (&["rollback", "--root", "/"], "needs root"),
        ] {
            let command = ["-c", "exec bash \"$SCRIPT\" \"$@\"", "_"];
            new.refuses(why, new.bash(As::User, &[], &[&command[..], args].concat()), why)?;
        }
        Ok(())
    }),
    ("a stage file that was swapped after the check is never copied", || {
        let open = "source \"$SCRIPT\"; STAGE=$(realpath \"$1\"); open_stage_file \"$2\"; cat <&3";
        let check = "[[ $opened == \"$STAGE/$rel\" ]]";
        for broken in [false, true] {
            let new = Candidate::new()?;
            let new = if broken { new.broken(check, "true")? } else { new };
            let read = |name: &str| new.bash(As::User, &[], &["-c", open, "_", new.stage.to_str().unwrap(), name]);
            let module = format!("{MODULES}/qmldir");
            assert_eq!(read(&module).ok()?, format!("0.3.2 {module}\n"));
            let elsewhere = new.dir.path().join("elsewhere");
            write(&elsewhere.join("org.quickshell.svg"), "secret\n");
            fs::remove_file(new.stage.join(ENTRY))?;
            symlink(elsewhere.join("org.quickshell.svg"), new.stage.join(ENTRY))?;
            let folder = new.stage.join(ICON).parent().unwrap().to_owned();
            fs::remove_dir_all(&folder)?;
            symlink(&elsewhere, &folder)?;
            for name in [ENTRY, ICON] {
                if broken {
                    assert_eq!(read(name).ok()?, "secret\n", "the check is not what stops it");
                } else {
                    lacks(&read(name).refused("resolves to")?, &["secret"])?;
                }
            }
        }
        Ok(())
    }),
    ("root does not copy another owner's file out of the stage", || {
        for broken in [false, true] {
            let new = Candidate::new()?;
            let new = if broken { new.broken("[[ $owner == \"$(stat -c %u -- \"$STAGE\")\" ]]", "true")? } else { new };
            // Without root to change an owner, a file of the machine's root is the foreign one.
            let own = new.dir.path().join("foreign");
            write(&own, "foreign\n");
            let foreign = if chown(&own, Some(65534), Some(65534)).is_ok() { own } else { "/etc/os-release".into() };
            let target = Path::new("/stage").join(ENTRY);
            let install = ["-c", "exec bash \"$SCRIPT\" install --root / --stage /stage"];
            let attempt = new.bash(As::LiveRoot, &[Path::new("--ro-bind"), &foreign, &target], &install);
            if broken {
                attempt.ok()?;
                assert_eq!(fs::read(new.root.join(ENTRY))?, fs::read(foreign)?, "the check is not what stops it");
            } else {
                let before = new.usr();
                has(&attempt.refused("not the stage owner")?, &["partial install undone"])?;
                assert!(new.usr() == before);
            }
        }
        Ok(())
    }),
    ("the list of folders ends on the live root, and a folder that is missing is made", || {
        let new = Candidate::new()?;
        let list = format!("source \"$SCRIPT\"; R=; ENTRIES=($'f\\t{MODULES}/Wayland/_BackgroundEffect/qmldir' $'f\\tusr/bin/qs'); dir_snapshot");
        let listed = new.bash(As::LiveRoot, &[], &["-c", &list]).ok()?;
        let names: Vec<&str> = listed.lines().map(|line| line.splitn(4, ' ').last().unwrap()).collect();
        let module = |name: &str| format!("/{MODULES}{name}");
        assert_eq!(names, [
            "/usr", "/usr/bin", "/usr/lib64", "/usr/lib64/qt6", "/usr/lib64/qt6/qml", &module(""), "/usr/share",
        ]);
        let endless = Candidate::new()?.broken("while [[ $d == \"$R\"/?* ]]; do printf '%s\\n' \"$d\"; d=${d%/*}; done",
            "while [[ $d == \"$R\"/* ]]; do printf '%s\\n' \"$d\"; d=$(dirname -- \"$d\"); done")?;
        let error = endless.bash(As::LiveRoot, &[], &["-c", &list]).limit(4).done().unwrap_err();
        has(&error.to_string(), &["still ran"])?;

        for broken in [false, true] {
            let new = Candidate::new()?;
            let new = if broken { new.broken("        if [[ -d $d ]]; then\n", "        if [[ -d $d ]] || exit 1; then\n")? } else { new };
            mode(&new.root.join("usr/lib64"), 0o755);
            fs::remove_dir_all(new.root.join("usr/lib64"))?;
            fs::remove_dir_all(new.root.join("usr/share"))?;
            let before = new.usr();
            if broken {
                new.refuses("silent end", new.on(As::User, "install"), "cannot snapshot the destination directories")?;
                continue;
            }
            new.on(As::User, "install").ok()?;
            assert!(new.root.join(MODULES).join("qmldir").is_file());
            assert_eq!(new.root.join("usr/lib64").metadata()?.mode() & 0o777, 0o755);
            new.on(As::User, "rollback").ok()?;
            assert!(new.usr() == before);
        }
        Ok(())
    }),
    ("status that may not read the state says so instead of reporting no install", || {
        let mut new = Candidate::new()?;
        new.on(As::User, "install").ok()?;
        let parent = new.root.join(STATE).parent().unwrap().to_owned();
        mode(&parent, 0);
        lacks(&new.on(As::User, "status").refused("run status with sudo")?, &["no active"])?;
        new = new.broken("    check_state_readable\n", "")?;
        has(&new.on(As::User, "status").ok()?, &["no active candidate install"])?;
        mode(&parent, 0o700);
        has(&new.on(As::User, "status").ok()?, &["active: "])
    }),
    ("rolling back leaves files alone that a package update changed since", || {
        for broken in [false, true] {
            let new = Candidate::new()?;
            let new = if broken { new.broken("${#changed[@]} -gt 0", "${#changed[@]} -gt 99")? } else { new };
            new.on(As::User, "install").ok()?;
            let file = new.root.join(MODULES).join("Io/FileView.qml");
            write(&file, "// 0.3.3 package update\n");
            let before = new.usr();
            if broken {
                new.on(As::User, "rollback").ok()?;
                assert_eq!(fs::read_to_string(file)?, "// 0.2.1\n", "the check is not what stops it");
                continue;
            }
            has(&new.on(As::User, "rollback").refused("changed since the install")?, &[file.to_str().unwrap()])?;
            assert!(new.usr() == before && new.active(), "a refused rollback wrote something");
        }
        Ok(())
    }),
    ("the installer unpacks no archive and stops no program, and the guide uses it", || {
        let words = r"(?m)^[^#\n]*?(^|[\s;|&(])(tar|systemctl|pkill|kill|killall|hyprctl|loginctl|chmod -R|chown -R)(\s|$)";
        let words = regex::Regex::new(words)?;
        let found = words.find(text(INSTALLER)).map(|found| found.as_str());
        assert_eq!(found, None);
        assert!(words.is_match("  x && systemctl stop\n") && !words.is_match("# tar x\n"));
        let guide = text("usr/share/doc/mios/quickshell-candidate.md");
        has(guide, &[INSTALLER, "--root /"])?;
        lacks(guide, &["install-quickshell-candidate.sh"])?;
        // The old way may be named only as the mistake it was.
        let old = regex::Regex::new(r"tar\s+-C\s+/")?;
        for line in guide.lines().filter(|line| old.is_match(line)) {
            has(line, &["would have reset"])?;
        }
        Ok(())
    }),
];
