// AI-hint: The parts of the live controller tests: a private pad, a build of mios-inputd with settings of its own, its running bridge, a window that keeps the bytes it gets, and a private tmux.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/inputd.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/nested.rs, tools/native/mios-inputd/src/linux.rs, tools/native/mios-inputd/src/main.rs
use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    process::{ChildStdin, ChildStdout},
};

pub const SOUTH: u16 = 0x130;
pub const EAST: u16 = 0x131;
pub const NORTH: u16 = 0x133;
pub const WEST: u16 = 0x134;
pub const LB: u16 = 0x136;
pub const RB: u16 = 0x137;
pub const LT: u16 = 0x138;
pub const RT: u16 = 0x139;
pub const SELECT: u16 = 0x13a;
pub const START: u16 = 0x13b;
pub const GUIDE: u16 = 0x13c;
pub const L3: u16 = 0x13d;
pub const R3: u16 = 0x13e;
/// The kinds of input event.
pub const KEY: u16 = 1;
pub const AXIS: u16 = 3;
/// Kind, code and value.
pub type Event = (u16, u16, i32);

/// Input devices with this name, or whose name starts so when it ends in `*`.
pub fn devices(name: &str) -> Vec<PathBuf> {
    let all = fs::read_dir("/sys/class/input").into_iter().flatten();
    let ours = |event: &fs::DirEntry| {
        let own = fs::read_to_string(event.path().join("device/name")).unwrap_or_default();
        match name.strip_suffix('*') {
            Some(start) => own.starts_with(start),
            None => own.trim() == name,
        }
    };
    let all = all.flatten().filter(ours).map(|event| event.file_name());
    let all = all.filter(|event| event.to_string_lossy().starts_with("event"));
    all.map(|event| Path::new("/dev/input").join(event))
        .collect()
}
pub fn open_device(node: &Path) -> std::io::Result<fs::File> {
    const NONBLOCK: i32 = 0o4000;
    let mut open = fs::OpenOptions::new();
    open.read(true).custom_flags(NONBLOCK).open(node)
}
/// Takes a device for one reader alone, until the file closes; none while another has it.
pub fn grab(node: &Path) -> Fallible<Option<fs::File>> {
    const EVIOCGRAB: std::ffi::c_ulong = 0x4004_4590;
    let file = open_device(node)?;
    // SAFETY: this request takes one integer.
    let done = unsafe { nested::ioctl(file.as_raw_fd(), EVIOCGRAB, 1) };
    let why = std::io::Error::last_os_error();
    match done {
        0 => Ok(Some(file)),
        _ if why.kind() == std::io::ErrorKind::ResourceBusy => Ok(None),
        _ => Err(format!("{}: {why}", node.display()).into()),
    }
}
/// The events in what a device gives: struct input_event is a time of 16 bytes, then kind, code and value.
fn events(bytes: &[u8]) -> Vec<Event> {
    let short = |b: &[u8]| u16::from_ne_bytes([b[0], b[1]]);
    let one = |b: &[u8; 24]| {
        let value = i32::from_ne_bytes([b[20], b[21], b[22], b[23]]);
        (short(&b[16..]), short(&b[18..]), value)
    };
    bytes.as_chunks().0.iter().map(one).collect()
}
/// Every event that waits to be read.
pub fn drain(device: &mut fs::File) -> Vec<Event> {
    let (mut all, mut some) = (Vec::new(), [0; 24 * 64]);
    while let Ok(count @ 1..) = device.read(&mut some) {
        all.extend(events(&some[..count]));
    }
    all
}
/// The left stick's x in the packet for the room's camera.
pub fn camera_x(packet: &[u8]) -> Option<f32> {
    let whole = packet.len() == 68;
    whole.then(|| f32::from_le_bytes(packet[16..20].try_into().unwrap()))
}

/// The private pad of mios-inputd, "xpad" or "dualsense". Dropping it removes the device.
pub struct Pad {
    child: Child,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
    pub node: PathBuf,
    pub name: String,
    pub xpad: bool,
}
impl Pad {
    pub fn new(layout: &str) -> Fallible<Pad> {
        nested::uinput()?;
        Pad::start(Command::new(program(INPUTD)?), layout)
    }
    fn start(mut command: Command, layout: &str) -> Fallible<Pad> {
        command.args(["fixture-pad", "--layout", layout]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = command.stderr(Stdio::piped()).spawn()?;
        let mut pad = Pad {
            to: child.stdin.take(),
            from: BufReader::new(child.stdout.take().unwrap()),
            child,
            node: PathBuf::new(),
            name: String::new(),
            xpad: layout == "xpad",
        };
        let about = pad.answer()?;
        let of = |key: &str| about[key].as_str().unwrap_or_default();
        (pad.node, pad.name) = (of("path").into(), of("name").into());
        Ok(pad)
    }
    /// The pad's next line. It ends instead when it refuses to write.
    fn answer(&mut self) -> Fallible<Value> {
        let mut line = String::new();
        if self.from.read_line(&mut line)? == 0 {
            let mut why = String::new();
            let told = self.child.stderr.take();
            told.map(|mut told| told.read_to_string(&mut why));
            return Err(format!("the pad ended: {why}").into());
        }
        Ok(serde_json::from_str(&line)?)
    }
    /// Sends these at once. An xpad reports its top and left button the other way round.
    pub fn send(&mut self, events: &[Event]) -> Check {
        let real = |&(kind, code, value): &Event| match (kind, code) {
            (KEY, NORTH) if self.xpad => (kind, WEST, value),
            (KEY, WEST) if self.xpad => (kind, NORTH, value),
            _ => (kind, code, value),
        };
        let events: Vec<Event> = events.iter().map(real).collect();
        let to = self.to.as_mut().unwrap();
        writeln!(to, "{}", json!({ "events": events }))?;
        let answer = self.answer()?;
        ensure(answer["ok"] == true, "the pad sends", answer)
    }
    /// Holds buttons together, pressed and let go one after the other.
    pub fn hold(&mut self, codes: &[u16], seconds: f64) -> Check {
        for value in [1, 0] {
            for code in codes {
                self.send(&[(KEY, *code, value)])?;
            }
            pause(if value == 1 { seconds } else { 0.35 });
        }
        Ok(())
    }
    pub fn tap(&mut self, code: u16) -> Check {
        self.hold(&[code], 0.06)
    }
    /// Moves an axis there for a while, then back to rest.
    pub fn flick(&mut self, axis: u16, value: i32, seconds: f64) -> Check {
        self.send(&[(AXIS, axis, value)])?;
        pause(seconds);
        self.send(&[(AXIS, axis, 0)])?;
        pause(0.35);
        Ok(())
    }
}
impl Drop for Pad {
    fn drop(&mut self) {
        // The pad ends with its input.
        self.to = None;
        wait(5.0, || self.child.try_wait().ok().flatten());
        end(&mut self.child, 0.0);
    }
}

const INPUTD: &str = "/usr/libexec/mios/mios-inputd";
/// A build of mios-inputd that reads settings of its own and none of the person's.
pub struct Inputd {
    program: PathBuf,
    folder: tempfile::TempDir,
}
impl Inputd {
    /// This checkout's build, or the installed one.
    pub fn new(settings: &str) -> Fallible<Inputd> {
        Inputd::with(program(INPUTD)?, settings)
    }
    /// The earlier build that the caller names; `what` says how old it has to be.
    pub fn old(what: &str) -> Fallible<Inputd> {
        let program = needs_env("MIOS_INPUTD_OLD_BIN", what)?;
        let settings = needs_env("MIOS_INPUTD_OLD_SSOT", "the mios.toml of that build")?;
        needs_path(&program)?;
        needs_path(&settings)?;
        Inputd::with(program.into(), &fs::read_to_string(settings)?)
    }
    fn with(program: PathBuf, settings: &str) -> Fallible<Inputd> {
        let folder = tempfile::tempdir()?;
        write(&folder.path().join("usr/share/mios/mios.toml"), settings);
        fs::create_dir(folder.path().join("home"))?;
        Ok(Inputd { program, folder })
    }
    /// Whether this build's bridge can follow a private session.
    pub fn follows(&self) -> Fallible<bool> {
        self.knows("--live-context")
    }
    /// Whether this build's bridge has this option.
    pub fn knows(&self, option: &str) -> Fallible<bool> {
        let help = run(&self.program).args(["bridge", "--help"]).ok()?;
        Ok(help.contains(option))
    }
    /// A checked command that needs no desktop; gives its JSON.
    pub fn ask(&self, args: &[&str], input: &str) -> Fallible<Value> {
        let run = run(&self.program).args([Path::new("--root"), self.folder.path()]);
        Ok(serde_json::from_str(&run.args(args).input(input).ok()?)?)
    }
    /// A command that acts on the session.
    pub fn command(&self, session: &Session) -> Command {
        self.on(&session.host)
    }
    /// A command that acts on a desktop.
    pub fn on(&self, host: &Host) -> Command {
        let mut command = host.command(&self.program);
        // The caller's settings would win over the root.
        let names = host.env.keys();
        for name in names.filter(|name| name.starts_with("MIOS_") && name.contains("TOML")) {
            command.env_remove(name);
        }
        let home = self.folder.path().join("home");
        command.env("XDG_CONFIG_HOME", home.join(".config"));
        command.env("HOME", home);
        command.arg("--root").arg(self.folder.path());
        command
    }
    /// Which window has the focus and who owns the controller there; null without an answer.
    pub fn context(&self, session: &Session) -> Value {
        let told = self.command(session).arg("context").output();
        let told = told.map(|out| out.stdout).unwrap_or_default();
        serde_json::from_slice(&told).unwrap_or_default()
    }
    /// The bridge between this pad and the session, for [`Bridge::start`].
    pub fn bridge(&self, session: &Session, pad: &Pad) -> Command {
        let mut command = self.command(session);
        command.args(["bridge", "--fixture-only", "--live-context", "--device"]);
        command.arg(&pad.node).arg("--pad-path").arg(self.packet());
        command
    }
    /// Where the bridge writes for the room's camera.
    pub fn packet(&self) -> PathBuf {
        self.folder.path().join("pad.bin")
    }
}

/// A running bridge and what it says: actions on its output, everything else on its error output.
pub struct Bridge {
    child: Child,
    log: PathBuf,
}
impl Bridge {
    /// Starts it and waits until it has its pad. It writes to LOG.out and LOG.err.
    pub fn start(mut command: Command, log: &Path) -> Fallible<Bridge> {
        let file = |end: &str| fs::File::create(log.with_extension(end));
        command.stdout(file("out")?).stderr(file("err")?);
        let mut bridge = Bridge {
            child: command.spawn()?,
            log: log.into(),
        };
        let (mut ended, mut up) = (None, false);
        wait(10.0, || {
            ended = bridge.child.try_wait().ok().flatten();
            up = bridge.records("mode").iter().any(|r| r["mode"] == "bridge");
            (up || ended.is_some()).then_some(())
        });
        let ended = ended.map(|ended| ended.code());
        let seen = (ended, bridge.said());
        ensure(up && ended.is_none(), "the bridge starts", seen)?;
        Ok(bridge)
    }
    fn read(&self, end: &str) -> String {
        fs::read_to_string(self.log.with_extension(end)).unwrap_or_default()
    }
    fn said(&self) -> String {
        self.read("out") + &self.read("err")
    }
    /// The logged records with this key, oldest first.
    pub fn records(&self, key: &str) -> Vec<Value> {
        with_key(&self.read("err"), key)
    }
    /// The actions it took, oldest first.
    pub fn actions(&self) -> Vec<Value> {
        let all = self.answers("action").into_iter();
        all.map(|one| one["action"].clone()).collect()
    }
    /// The records with this key on its output, oldest first.
    pub fn answers(&self, key: &str) -> Vec<Value> {
        with_key(&self.read("out"), key)
    }
    /// Ends it, which must work when asked politely.
    pub fn stop(mut self) -> Check {
        end(&mut self.child, 10.0);
        let code = self.child.wait()?.code();
        let what = "the bridge ends cleanly";
        ensure(code == Some(0), what, (code, self.said()))
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        end(&mut self.child, 3.0);
    }
}
/// The lines that are JSON records with this key.
pub fn with_key(lines: &str, key: &str) -> Vec<Value> {
    let all = lines.lines().filter_map(|line| line.parse::<Value>().ok());
    all.filter(|one| one.get(key).is_some()).collect()
}

/// A terminal window that keeps every byte it receives.
pub struct Probe {
    pub window: String,
    pub bytes: PathBuf,
}
impl Probe {
    pub fn open(session: &mut Session, class: &str) -> Fallible<Probe> {
        let bytes = session.out.join(format!("{class}.bytes"));
        fs::write(&bytes, "")?;
        let window = session.terminal(class, class, &Probe::keep(&bytes))?;
        Ok(Probe { window, bytes })
    }
    /// The script for a terminal that keeps its bytes in this file.
    pub fn keep(bytes: &Path) -> String {
        format!("stty raw -echo; exec cat > '{}'", bytes.display())
    }
    /// The bytes that arrive while this is done, as text with escapes.
    pub fn during(&self, act: impl FnOnce() -> Check) -> Fallible<String> {
        let before = fs::read(&self.bytes)?.len();
        act()?;
        pause(0.35);
        Ok(fs::read(&self.bytes)?[before..].escape_ascii().to_string())
    }
}

/// A tmux server of our own. It ends with the session.
pub struct Tmux(pub PathBuf);
impl Tmux {
    /// The name of its socket, for the setting `tmux_sockets`.
    pub const SOCKET: &str = "mios-live-pads";
    pub fn start(session: &mut Session, settings: &str) -> Fallible<Tmux> {
        needs(&["tmux"])?;
        let tmux = Tmux(session.out.join("tmux"));
        let mut server = session.command("tmux");
        session.start("tmux", tmux.serve(&mut server, settings))?;
        tmux.up()?;
        Ok(tmux)
    }
    /// Makes this command its server.
    pub fn serve<'a>(&self, server: &'a mut Command, settings: &str) -> &'a mut Command {
        write(&self.0.join("tmux.conf"), settings);
        server.env("TMUX_TMPDIR", &self.0).arg("-D");
        server.args(["-L", Tmux::SOCKET, "-f"]);
        server.arg(self.0.join("tmux.conf"))
    }
    pub fn up(&self) -> Check {
        // This asks only, where start-server could start a second one first.
        let up = || self.ask("show-options -g prefix").is_ok();
        until(5.0, "the tmux server answers", up)
    }
    pub fn ask(&self, args: &str) -> Fallible<String> {
        let tmux = run("tmux").env("TMUX_TMPDIR", &self.0).limit(5);
        let told = tmux.args(["-L", Tmux::SOCKET]).args(args.split(' '));
        Ok(told.ok()?.trim().into())
    }
    /// The shell command for a client of this session.
    pub fn attach(&self, name: &str) -> String {
        let (at, socket) = (self.0.display(), Tmux::SOCKET);
        format!("TMUX_TMPDIR='{at}' exec tmux -L {socket} attach -t {name}")
    }
}

/// The shipped settings for the bridge, with a private tmux server and a silent capture notice.
pub fn quiet() -> Plan {
    let controller = "keybindings.global.controller";
    let quiet = r#"["/usr/bin/logger", "--no-act", "-s", "{message}"]"#;
    let sockets = format!("[\"{}\"]", Tmux::SOCKET);
    Plan::default()
        .set(controller, "capture_osd_argv", quiet)
        .set(&format!("{controller}.nav"), "tmux_sockets", &sockets)
}

// Rows that need no desktop.

fn judgements() -> Check {
    let mut bytes = vec![0; 16];
    for part in [KEY, RB, 1, 0] {
        bytes.extend(part.to_ne_bytes());
    }
    let one = bytes.clone();
    bytes.extend([&[9; 16][..], &AXIS.to_ne_bytes(), &[0, 0]].concat());
    bytes.extend((-30000i32).to_ne_bytes());
    let wanted = [(KEY, RB, 1), (AXIS, 0, -30000)];
    assert_eq!(events(&bytes), wanted);
    assert_eq!(events(&bytes[..47]), wanted[..1], "a cut event is none");
    let mut both = tempfile::tempfile()?;
    both.write_all(&one)?;
    assert_eq!(drain(&mut both), [], "nothing waits");
    std::io::Seek::rewind(&mut both)?;
    assert_eq!(drain(&mut both), wanted[..1]);
    let file = tempfile::NamedTempFile::new()?;
    assert!(grab(file.path()).is_err(), "only a held device is held");

    let mut packet = [0; 68];
    packet[16..20].copy_from_slice(&0.75f32.to_le_bytes());
    assert_eq!(camera_x(&packet), Some(0.75));
    assert_eq!(camera_x(&packet[..67]), None);

    let log = "text\n{\"osd\":\"a\"}\n[1]\n{\"tmux\":\"key p\",\"ok\":true}\n{\"cut\n";
    let found = json!({"tmux": "key p", "ok": true});
    assert_eq!(with_key(log, "tmux"), [found]);
    assert!(with_key(log, "seat").is_empty());
    Ok(())
}
/// The pad and the bridge, with stand-ins for mios-inputd.
fn stand_ins() -> Check {
    let dir = tempfile::tempdir()?;
    let sent = dir.path().join("sent");
    let script = format!(
        r#"#!/bin/sh
[ "$3" = none ] && {{ echo "unknown layout" >&2; exit 1; }}
echo '{{"path":"/dev/input/event9","name":"n"}}'
while read -r line; do
    case $line in *,304,*) echo "no exclusive grab" >&2; exit 1 ;; esac
    echo "$line" >> '{}'; echo '{{"ok":true}}'
done"#,
        sent.display()
    );
    let script = stand_in(dir.path(), "pad", &script);
    let start = |layout| Pad::start(Command::new(&script), layout);
    let why = start("none").err().ok_or("a bad layout is accepted")?;
    has(&why.to_string(), &["the pad ended", "unknown layout"])?;
    for (layout, north, west) in [("dualsense", 307, 308), ("xpad", 308, 307)] {
        fs::write(&sent, "")?;
        let mut pad = start(layout)?;
        assert_eq!(pad.node, Path::new("/dev/input/event9"));
        pad.hold(&[NORTH, WEST], 0.0)?;
        pad.flick(NORTH, -5, 0.0)?;
        let mut lines = String::new();
        let presses = [
            (KEY, north, 1),
            (KEY, west, 1),
            (KEY, north, 0),
            (KEY, west, 0),
        ];
        for event in presses
            .into_iter()
            .chain([(AXIS, NORTH, -5), (AXIS, NORTH, 0)])
        {
            lines += &format!("{}\n", json!({ "events": [event] }));
        }
        assert_eq!(fs::read_to_string(&sent)?, lines, "{layout}");
        // A pad that nobody holds alone refuses to write, and that fails the case.
        let why = pad.tap(SOUTH).unwrap_err().to_string();
        has(&why, &["the pad ended", "no exclusive grab"])?;
        let id = pad.child.id();
        drop(pad);
        assert!(!running(id));
    }

    let bridge = |script: &str| {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        Bridge::start(command, &dir.path().join("bridge"))
    };
    let ends_with = |code| {
        let said = r#"echo '{"mode":"bridge","action":"b"}' >&2; echo '{"action":"a"}'"#;
        bridge(&format!(
            "trap 'exit {code}' TERM; {said}; while :; do sleep .05; done"
        ))
    };
    let polite = ends_with(0)?;
    let told = || polite.actions() == ["a"] && polite.records("action").len() == 1;
    until(5.0, "only its output has actions", told)?;
    polite.stop()?;
    let rude = ends_with(3)?.stop().unwrap_err().to_string();
    has(&rude, &["cleanly", "Some(3)"])?;
    let refused = bridge("echo 'unexpected argument' >&2; exit 2").err();
    let refused = refused.ok_or("a bridge that ended is up")?.to_string();
    has(&refused, &["the bridge starts", "Some(2)", "unexpected"])
}

pub const CASES: &[Case] = &[
    ("controller events and records are read right", judgements),
    ("a failing pad or bridge fails its case", stand_ins),
];
