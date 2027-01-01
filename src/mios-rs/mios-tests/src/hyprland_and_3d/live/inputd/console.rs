// AI-hint: Live tests of the controller on the text console: the pad follows whichever login session is active, to the desktop's window, to a console or to neither, and drives a tmux client there. Also the console's mouse bridge, which needs no desktop.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/inputd.rs, src/mios-rs/mios-tests/src/hyprland_and_3d/live/inputd/pad.rs, tools/native/mios-inputd/src/runtime.rs, tools/native/mios-inputd/src/console.rs, docs/design/mios-global-bindings-tests.md
//! A pseudo-terminal stands in for the console and private files for logind's. No real console or login is touched.
use super::*;
use std::{
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::MetadataExt,
    },
};

/// This person's login sessions: a desktop, a text console and, not theirs, the greeter.
const DESKTOP: &str = "g2";
const CONSOLE: &str = "c7";
const GREETER: &str = "gr";
/// What logind keeps about them: a file and its lines. ME is this person's number, and `_` a space.
const LOGINS: &str = "users/ME STATE=active SESSIONS=c7_g2 DISPLAY=g2
sessions/g2 UID=ME TYPE=wayland CLASS=user SEAT=seat0 TTY=tty2 VTNR=2
sessions/c7 UID=ME TYPE=tty CLASS=user SEAT=seat0 TTY=tty5 VTNR=5
sessions/gr UID=979 TYPE=wayland CLASS=greeter SEAT=seat0 VTNR=1";
/// A folder with a copy of that.
struct Login(PathBuf);
impl Login {
    fn new(at: PathBuf) -> Fallible<Login> {
        let me = fs::metadata("/proc/self")?.uid().to_string();
        for line in LOGINS.replace("ME", &me).lines() {
            let (file, text) = line.split_once(' ').unwrap();
            let text = text.replace(' ', "\n").replace('_', " ");
            write(&at.join(file), &(text + "\n"));
        }
        let login = Login(at);
        login.activate(DESKTOP)?;
        Ok(login)
    }
    fn activate(&self, session: &str) -> Check {
        let new = self.0.join("seats/.seat0");
        write(&new, &format!("ACTIVE={session}\n"));
        Ok(fs::rename(new, self.0.join("seats/seat0"))?)
    }
}

extern "C" {
    fn openpty(
        master: *mut i32,
        slave: *mut i32,
        name: *const u8,
        settings: *const u8,
        size: *const [u16; 4],
    ) -> i32;
    fn dup2(from: i32, to: i32) -> i32;
}
/// A terminal of 100 columns and 30 rows that stands in for the console.
struct Terminal {
    keyboard: fs::File,
    screen: fs::File,
    path: PathBuf,
}
impl Terminal {
    fn open() -> Fallible<Terminal> {
        let (mut master, mut slave, none) = (-1, -1, std::ptr::null());
        // SAFETY: it writes two descriptors, reads the size and takes null for the rest.
        let done = unsafe { openpty(&mut master, &mut slave, none, none, &[30, 100, 0, 0]) };
        ensure(done == 0, "a terminal", std::io::Error::last_os_error())?;
        // Programs that other cases start inherit the originals, but not the clones.
        // SAFETY: openpty just gave us both.
        let own = |fd| unsafe { fs::File::from_raw_fd(fd) }.try_clone();
        let (keyboard, screen) = (own(master)?, own(slave)?);
        let path = fs::read_link(format!("/proc/self/fd/{}", screen.as_raw_fd()))?;
        Ok(Terminal {
            keyboard,
            screen,
            path,
        })
    }
    /// The program reads this terminal's keyboard.
    fn read_by(&self, command: &mut Command) -> Check {
        command.stdin(self.screen.try_clone()?);
        Ok(())
    }
    /// The bridge types on this terminal's keyboard.
    fn typed_by(&self, bridge: &mut Command) {
        const SINK: i32 = 100;
        let keyboard = self.keyboard.as_raw_fd();
        let inherit = move || match unsafe { dup2(keyboard, SINK) } {
            SINK => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        };
        // SAFETY: dup2 may be called between fork and exec.
        unsafe { bridge.pre_exec(inherit) };
        bridge.arg("--console-sink-fd").arg(SINK.to_string());
    }
}

/// A session with a window that keeps its bytes, and a console beside it that does the same.
struct Desk {
    pad: Pad,
    window: Probe,
    console: Probe,
    terminal: Terminal,
    login: Login,
    session: Session,
}
impl Desk {
    fn open() -> Fallible<Desk> {
        Host::here()?;
        needs(&["alacritty"])?;
        nested::uinput()?;
        let mut session = Session::open()?;
        let window = Probe::open(&mut session, "mios-i3-probe")?;
        let console = Probe {
            window: String::new(),
            bytes: session.out.join("console.bytes"),
        };
        fs::write(&console.bytes, "")?;
        let terminal = Terminal::open()?;
        let mut reader = session.command("sh");
        reader.args(["-c", &Probe::keep(&console.bytes)]);
        terminal.read_by(&mut reader)?;
        session.start("console", &mut reader)?;
        session.focus(&window.window)?;
        pause(0.5);
        Ok(Desk {
            pad: Pad::new("dualsense")?,
            window,
            console,
            terminal,
            login: Login::new(session.out.join("logind"))?,
            session,
        })
    }
    /// The bridge from the pad to the session and the console.
    fn bridge(&self, inputd: &Inputd) -> Fallible<Bridge> {
        let mut bridge = inputd.bridge(&self.session, &self.pad);
        bridge.arg("--logind-state").arg(&self.login.0);
        bridge.arg("--console-tty").arg(&self.terminal.path);
        self.terminal.typed_by(&mut bridge);
        Bridge::start(bridge, &self.session.out.join("bridge"))
    }
    /// Does this with the pad; the window and then the console must get exactly these bytes.
    fn gets(&mut self, when: &str, wanted: [&str; 2], act: fn(&mut Pad) -> Check) -> Check {
        let mut console = String::new();
        let window = self.window.during(|| {
            console = self.console.during(|| act(&mut self.pad))?;
            Ok(())
        })?;
        let what = format!("{when}, the window and the console get {wanted:?}");
        ensure([&window, &console] == wanted, &what, (&window, &console))
    }
}
/// Waits until the bridge last said one of these about the seat.
fn seat_is(bridge: &Bridge, wanted: &[&str]) -> Check {
    let said = || bridge.records("seat");
    let now = || said().last().map(|one| one["seat"].clone());
    let there = || now().is_some_and(|now| wanted.iter().any(|one| now == *one));
    until(5.0, &format!("the seat is {wanted:?}"), there)
        .map_err(|why| format!("{why}; the bridge said {:?}", said()).into())
}
fn on_console(bridge: &Bridge) -> Check {
    let there = || {
        json!(bridge.records("seat"))
            .to_string()
            .contains(r#""seat":"console""#)
    };
    until(5.0, "the bridge serves the console", there)
}

fn follows_the_login() -> Check {
    needs(&["tmux", "mkfifo"])?;
    let mut desk = Desk::open()?;
    let inputd = Inputd::new(&quiet().settings)?;
    let bridge = desk.bridge(&inputd)?;
    let south = |pad: &mut Pad| pad.tap(SOUTH);
    seat_is(&bridge, &["graphical", "owned"])?;
    pause(0.8);
    desk.gets("on the desktop", [r"\r", ""], south)?;

    desk.login.activate(CONSOLE)?;
    on_console(&bridge)?;
    pause(0.5);
    // Enter, back-tab, Ctrl+C, Up and Page Down.
    let keys = r"\r\x1b\t\x03\x1b[A\x1b[6~";
    desk.gets("on the console", ["", keys], |pad| {
        pad.tap(SOUTH)?;
        pad.hold(&[WEST], 0.7)?;
        pad.hold(&[EAST], 0.7)?;
        pad.flick(1, -30000, 0.2)?;
        pad.tap(RT)
    })?;
    // These attach a tmux pane, and here is none.
    desk.gets("with L3 and R3 on the console", ["", ""], |pad| {
        for (value, seconds) in [(1, 0.1), (0, 0.5)] {
            pad.send(&[(KEY, L3, value), (KEY, R3, value)])?;
            pause(seconds);
        }
        Ok(())
    })?;
    let switched = bridge.answers("vt_switch");
    let what = "L3 and R3 switch no console";
    ensure(switched.is_empty(), what, &switched)?;
    // Nor do they open the room.
    let actions = json!(bridge.actions()).to_string();
    lacks(&actions, &["mios:hyprland-3d-toggle"])?;

    desk.login.activate(GREETER)?;
    seat_is(&bridge, &["released"])?;
    // The pad writes only while one reader has it: here the greeter's.
    let greeter = grab(&desk.pad.node)?;
    ensure(greeter.is_some(), "the greeter can have the pad", ())?;
    desk.gets("in another person's session", ["", ""], south)?;
    drop(greeter);

    desk.login.activate(DESKTOP)?;
    seat_is(&bridge, &["graphical", "owned"])?;
    let held = || grab(&desk.pad.node).is_ok_and(|free| free.is_none());
    until(5.0, "the bridge has the pad again", held)?;
    desk.session.focus(&desk.window.window)?;
    pause(0.6);
    desk.gets("back on the desktop", [r"\r", ""], south)?;
    bridge.stop()?;

    drives_tmux(&mut desk, &inputd)?;
    remove(desk.pad)?;
    desk.session.close()
}

const TMUX: &str = "set -g prefix C-b\nset -g mouse on\n";
/// Sessions s1 and s2, the second with two panes side by side and the right one active.
fn two_sessions(tmux: &Tmux) -> Check {
    for step in [
        "new-session -d -s s1 -x 100 -y 29",
        "new-session -d -s s2 -x 100 -y 29",
        "split-window -h -t s2",
    ] {
        tmux.ask(step)?;
    }
    Ok(())
}
/// A pipe that stands in for the console's mouse, and the log of the bridge that reads it.
struct Mouse {
    pipe: fs::File,
    log: PathBuf,
}
impl Mouse {
    /// Also makes the command a console bridge around a tmux client of s2 on this terminal.
    fn new(bridge: &mut Command, tmux: &Tmux, terminal: &Terminal) -> Fallible<Mouse> {
        let [pipe, log] = ["mouse", "mouse.log"].map(|name| tmux.0.join(name));
        run("mkfifo").args([&pipe]).ok()?;
        bridge.args(["console-bridge", "--mouse", "evdev", "--pointer-device"]);
        bridge.arg(&pipe).arg("--log").arg(&log);
        bridge.args(["--", "tmux", "-L", Tmux::SOCKET, "attach", "-t", "s2"]);
        bridge.env("TMUX_TMPDIR", &tmux.0).env("TERM", "linux");
        terminal.read_by(bridge)?;
        let pipe = fs::OpenOptions::new().read(true).write(true).open(pipe)?;
        Ok(Mouse { pipe, log })
    }
    fn send(&self, events: &[Event]) -> Check {
        for (kind, code, value) in events {
            let [kind, code] = [kind, code].map(|part| part.to_ne_bytes());
            let event = [&[0; 16][..], &kind, &code, &value.to_ne_bytes()].concat();
            (&self.pipe).write_all(&event)?;
        }
        Ok(())
    }
    /// A click selects the left pane, while the console, whose output is in this file, never hears of a mouse.
    fn clicks(&self, tmux: &Tmux, output: &Path) -> Check {
        let log = |key| with_key(&fs::read_to_string(&self.log).unwrap_or_default(), key);
        let open = || log("evdev").iter().any(|one| one["evdev"] == "open");
        until(5.0, "the bridge reads the mouse for tmux", open)?;
        let pane = || tmux.ask("display -p -t s2 #{pane_index}");
        ensure(pane()? == "1", "the right pane is active", pane()?)?;
        let (press, let_go, frame) = ((KEY, 0x110, 1), (KEY, 0x110, 0), (0, 0, 0));
        // 40 columns of 8 pixels to the left.
        self.send(&[(2, 0, -320), frame, press, frame, let_go, frame])?;
        let left = || pane().is_ok_and(|pane| pane == "0");
        until(4.0, "a click selects the left pane", left)?;
        let reports = json!(log("reports")).to_string();
        has(&reports, &[r"\u001b[<0;10;15M"])?;
        let shown = String::from_utf8_lossy(&fs::read(output)?).into_owned();
        has(&shown, &["\x1b["])?;
        lacks(&shown, &["\x1b[?1000h", "\x1b[?1006h"])
    }
}
/// The pad and the mouse drive a tmux client on the console.
fn drives_tmux(desk: &mut Desk, inputd: &Inputd) -> Check {
    let tmux = Tmux::start(&mut desk.session, TMUX)?;
    two_sessions(&tmux)?;
    desk.terminal = Terminal::open()?;
    let mut client = inputd.command(&desk.session);
    let mouse = Mouse::new(&mut client, &tmux, &desk.terminal)?;
    desk.session.start("client", &mut client)?;
    let shown = || tmux.ask("list-clients -F #{client_session}");
    let shows = |name: &str| shown().is_ok_and(|now| now == name);
    until(8.0, "tmux is on the console", || shows("s2"))?;
    desk.login.activate(CONSOLE)?;
    let bridge = desk.bridge(inputd)?;
    on_console(&bridge)?;
    pause(1.5);
    for (button, name, session) in [(LB, "LB", "s1"), (RB, "RB", "s2")] {
        desk.pad.send(&[(KEY, GUIDE, 1)])?;
        pause(0.05);
        desk.pad.tap(button)?;
        desk.pad.send(&[(KEY, GUIDE, 0)])?;
        let what = format!("Guide and {name} show tmux session {session}");
        let seen = |why| format!("{why}; tmux verbs: {:?}", bridge.records("tmux"));
        until(3.0, &what, || shows(session)).map_err(seen)?;
    }
    mouse.clicks(&tmux, &desk.session.out.join("client.log"))?;
    bridge.stop()
}

/// An earlier bridge types into the desktop while its person is on the console: the control for the case above.
fn did_not_follow() -> Check {
    let what = "a mios-inputd with bridge --live-context but no --logind-state";
    let old = Inputd::old(what)?;
    if old.knows("--logind-state")? || !old.follows()? {
        return skip(format!("needs MIOS_INPUTD_OLD_BIN: {what}"));
    }
    let mut desk = Desk::open()?;
    desk.login.activate(CONSOLE)?;
    let refused = desk.bridge(&old).err();
    let refused = refused.ok_or("the earlier bridge knows the seat")?;
    has(&refused.to_string(), &["the bridge starts", "Some(2)"])?;
    let bridge = old.bridge(&desk.session, &desk.pad);
    let bridge = Bridge::start(bridge, &desk.session.out.join("bridge"))?;
    pause(0.6);
    desk.gets("with an earlier bridge", [r"\r", ""], |pad| pad.tap(SOUTH))?;
    bridge.stop()?;
    remove(desk.pad)?;
    desk.session.close()
}

// Rows that need no desktop.

fn stands_in() -> Check {
    let dir = tempfile::tempdir()?;
    let (terminal, bytes) = (Terminal::open()?, dir.path().join("bytes"));
    assert!(terminal.path.starts_with("/dev/pts"));
    let mut size = Command::new("stty");
    terminal.read_by(size.arg("size"))?;
    assert_eq!(size.output()?.stdout, b"30 100\n");
    let mut reader = Command::new("sh");
    reader.args(["-c", &Probe::keep(&bytes)]);
    terminal.read_by(&mut reader)?;
    let mut reader = reader.spawn()?;
    let name = format!("/proc/{}/comm", reader.id());
    let keeps = || fs::read_to_string(&name).is_ok_and(|name| name == "cat\n");
    let ready = until(5.0, "the terminal keeps its bytes", keeps);
    let mut writer = Command::new("bash");
    writer.args(["-c", r"printf '\r\033\t\003' >&100"]);
    terminal.typed_by(&mut writer);
    let typed = writer.status();
    let kept = || fs::read(&bytes).is_ok_and(|kept| kept == b"\r\x1b\t\x03");
    let came = until(5.0, "the bytes come as they were typed", kept);
    end(&mut reader, 0.0);
    ready?;
    assert!(typed?.success());
    came?;

    let login = Login::new(dir.path().join("logind"))?;
    login.activate(GREETER)?;
    let seat = fs::read_to_string(login.0.join("seats/seat0"))?;
    assert_eq!(seat, "ACTIVE=gr\n");
    let console = fs::read_to_string(login.0.join("sessions/c7"))?;
    has(&console, &["\nTYPE=tty\n", "VTNR=5\n"])?;
    let me = format!("users/{}", fs::metadata(dir.path())?.uid());
    let user = fs::read_to_string(login.0.join(me))?;
    has(&user, &["\nSESSIONS=c7 g2\nDISPLAY=g2\n"])?;
    assert_eq!(fs::read_dir(login.0.join("seats"))?.count(), 1);
    Ok(())
}
fn mouse_on_a_console() -> Check {
    needs(&["tmux", "mkfifo"])?;
    let dir = tempfile::tempdir()?;
    let tmux = Tmux(dir.path().join("tmux"));
    let host = Host {
        env: [
            ("PATH".into(), std::env::var("PATH")?),
            ("XDG_RUNTIME_DIR".into(), dir.path().display().to_string()),
        ]
        .into(),
        launcher: PathBuf::new(),
    };
    let mut server = host.command("tmux");
    let mut server = tmux.serve(&mut server, TMUX).spawn()?;
    let (terminal, output) = (Terminal::open()?, dir.path().join("output"));
    let act = || -> Check {
        tmux.up()?;
        two_sessions(&tmux)?;
        let inputd = Inputd::new(&quiet().settings)?;
        let mut client = inputd.on(&host);
        let mouse = Mouse::new(&mut client, &tmux, &terminal)?;
        let mut client = client.stdout(fs::File::create(&output)?).spawn()?;
        let done = mouse.clicks(&tmux, &output);
        end(&mut client, 5.0);
        done
    };
    let done = act();
    end(&mut server, 5.0);
    done
}

pub const CASES: &[Case] = &[
    ("the pad follows the active login", follows_the_login),
    ("an earlier bridge ignores the login", did_not_follow),
    ("a terminal and files stand in for the console", stands_in),
    ("a click on a console reaches tmux", mouse_on_a_console),
];
