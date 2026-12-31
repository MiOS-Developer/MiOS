// AI-hint: The console bridge between a Linux VT and its tmux client: gpm or evdev pointer events reach tmux while tmux wants the mouse, and the VT itself never enters mouse mode.
// AI-related: tools/native/mios-inputd/src/console.rs, usr/libexec/mios/mios-terminal
use crate::{lacks, pause, records, until, Host, Terminal, BIN};
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    process::Command,
    sync::{Arc, Mutex},
    thread,
};

const TMUX_BIN: &str = "/usr/bin/tmux";

/// A tmux session "t" of two panes side by side, the right one active.
fn desk(mouse: &str) -> Host {
    let host = Host::shipped();
    host.write(
        "tmux.conf",
        &format!("set -g prefix C-b\nset -g mouse {mouse}\n"),
    );
    let conf = host.path("tmux.conf");
    let size = ["-x", "100", "-y", "29"];
    let new = ["-f", conf.to_str().unwrap(), "new-session", "-d", "-s", "t"];
    host.tmux(&[&new[..], &size].concat());
    host.tmux(&["split-window", "-h", "-t", "t"]);
    assert_eq!(pane(&host), "1");
    host
}
fn pane(host: &Host) -> String {
    host.tmux(&["display", "-p", "-t", "t", "#{pane_index}"])
}
fn attached(host: &Host, command: Command) -> Terminal {
    let terminal = Terminal::start(command, false);
    let client = until(8, || !host.tmux(&["list-clients"]).is_empty());
    assert!(client, "{}", terminal.shown());
    terminal
}
fn bridged(host: &Host, options: &[&str]) -> Terminal {
    let mut command = host.inputd(&["console-bridge", "--vt", "7", "--log"]);
    command
        .arg(host.path("log"))
        .args(options)
        .args(["--", "tmux", "-L"]);
    command.args([crate::TMUX, "attach", "-t", "t"]);
    attached(host, command)
}
fn log(host: &Host) -> String {
    fs::read_to_string(host.path("log")).unwrap_or_default()
}
fn reports(host: &Host) -> Vec<String> {
    let said = records(&log(host), "reports");
    said.iter()
        .map(|r| r["reports"].as_str().unwrap().into())
        .collect()
}

/// A stand-in gpm: it keeps each caller's request and sends it pointer events.
struct Gpm {
    path: String,
    asked: Arc<Mutex<Vec<[u8; 16]>>>,
    callers: Arc<Mutex<Vec<UnixStream>>>,
}
impl Gpm {
    fn start(host: &Host) -> Gpm {
        let path = host.path("gpmctl").to_str().unwrap().to_owned();
        let listener = UnixListener::bind(&path).unwrap();
        let gpm = Gpm {
            path,
            asked: Arc::default(),
            callers: Arc::default(),
        };
        let (asked, callers) = (gpm.asked.clone(), gpm.callers.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, mut request) = (stream.unwrap(), [0; 16]);
                if stream.read_exact(&mut request).is_ok() {
                    callers.lock().unwrap().push(stream);
                    asked.lock().unwrap().push(request);
                }
            }
        });
        gpm
    }
    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
    /// One Gpm_Event of gpm.h: 28 bytes.
    fn send(&self, buttons: u8, x: i16, y: i16, kind: i32, wheel: i16) {
        let mut event = vec![buttons, 0];
        for part in [0i16, 0, 0, x, y] {
            event.extend(part.to_ne_bytes());
        }
        for part in [kind, 1, 0] {
            event.extend(part.to_ne_bytes());
        }
        event.extend(0i16.to_ne_bytes());
        event.extend(wheel.to_ne_bytes());
        let callers = self.callers.lock().unwrap();
        callers.last().unwrap().write_all(&event).unwrap();
    }
    fn hung_up(&self) -> bool {
        let callers = self.callers.lock().unwrap();
        let mut caller = callers.last().unwrap();
        caller.set_nonblocking(true).unwrap();
        matches!(caller.read(&mut [0; 64]), Ok(0))
    }
}
const MOVE: i32 = 1;
const PRESS: i32 = 4 | 16;
const RELEASE: i32 = 8 | 16;

#[test]
fn gpm_clicks_reach_tmux_only_while_it_wants_the_mouse() {
    if lacks(TMUX_BIN) {
        return;
    }
    let host = desk("off");
    let gpm = Gpm::start(&host);
    let vt = bridged(&host, &["--mouse", "gpm", "--gpm-socket", &gpm.path]);
    pause(2000);
    assert_eq!(gpm.asked(), 0, "gpm's own selection keeps working");

    host.tmux(&["set", "-g", "mouse", "on"]);
    assert!(until(6, || gpm.asked() > 0), "{}", log(&host));
    let request = gpm.asked.lock().unwrap()[0];
    let half = |at: usize| u16::from_ne_bytes([request[at], request[at + 1]]);
    let vc = i32::from_ne_bytes(request[12..].try_into().unwrap());
    assert_eq!((vc, half(0)), (7, 0xffff), "every event of this VT");
    assert_ne!(half(2) & MOVE as u16, 0, "gpm goes on drawing its pointer");
    let modes = records(&log(&host), "mouse_mode");
    assert!(modes
        .iter()
        .any(|m| m["mouse_mode"] != "Off" && m["sgr"] == true));

    gpm.send(4, 10, 5, PRESS, 0);
    gpm.send(4, 10, 5, RELEASE, 0);
    assert!(until(4, || pane(&host) == "0"), "{}", log(&host));
    assert!(reports(&host).concat().contains("\x1b[<0;10;5M"));
    gpm.send(0, 70, 8, MOVE, 1);
    let copying = || host.tmux(&["display", "-p", "-t", "t:.1", "#{pane_in_mode}"]) == "1";
    assert!(until(4, copying), "the wheel scrolls the right pane");
    for mode in ["1000", "1002", "1003", "1006"] {
        let on = format!("\x1b[?{mode}h");
        assert!(!vt.shown().contains(&on), "the VT got mouse mode {mode}");
    }

    host.tmux(&["set", "-g", "mouse", "off"]);
    assert!(until(4, || gpm.hung_up()), "{}", log(&host));
    let gone = records(&log(&host), "gpm");
    assert!(gone.iter().any(|r| r["gpm"] == "disconnected"));
    host.tmux(&["send-keys", "-t", "t:.1", "-X", "cancel"]);
    host.tmux(&["select-pane", "-t", "t:.1"]);
    pause(300);
    let before = reports(&host).len();
    pause(700);
    assert_eq!((reports(&host).len(), pane(&host).as_str()), (before, "1"));
}

#[test]
fn without_the_bridge_tmux_asks_the_vt_itself_for_the_mouse() {
    if lacks(TMUX_BIN) {
        return;
    }
    let host = desk("on");
    let mut command = host.program("tmux");
    command.args(["-L", crate::TMUX, "attach", "-t", "t"]);
    let vt = attached(&host, command);
    let asked = until(4, || vt.shown().contains("\x1b[?1000h"));
    assert!(asked, "{}", vt.shown());
}

#[test]
fn an_evdev_pointer_clicks_the_cell_it_points_at() {
    if lacks(TMUX_BIN) {
        return;
    }
    let host = desk("on");
    let fifo = host.path("pointer");
    let made = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success());
    let mut device = fs::File::options()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    let _vt = bridged(
        &host,
        &[
            "--mouse",
            "evdev",
            "--pointer-device",
            fifo.to_str().unwrap(),
        ],
    );
    let open = || {
        records(&log(&host), "evdev")
            .iter()
            .any(|r| r["evdev"] == "open")
    };
    assert!(until(6, open), "{}", log(&host));
    // From the middle (50, 15), 320 pixels left are 40 cells of 8.
    let mut events = Vec::new();
    for (kind, code, value) in [
        (2u16, 0u16, -320i32),
        (0, 0, 0),
        (1, 0x110, 1),
        (0, 0, 0),
        (1, 0x110, 0),
        (0, 0, 0),
    ] {
        events.extend([0; 16]);
        events.extend(kind.to_ne_bytes());
        events.extend(code.to_ne_bytes());
        events.extend(value.to_ne_bytes());
    }
    device.write_all(&events).unwrap();
    assert!(until(4, || pane(&host) == "0"), "{}", log(&host));
    assert!(reports(&host).concat().contains("\x1b[<0;10;15M"));
}

#[test]
fn with_the_mouse_off_it_asks_nobody() {
    if lacks(TMUX_BIN) {
        return;
    }
    let host = desk("on");
    let gpm = Gpm::start(&host);
    let _vt = bridged(&host, &["--mouse", "off", "--gpm-socket", &gpm.path]);
    pause(2500);
    assert_eq!(gpm.asked(), 0);
}

#[test]
fn the_program_gets_the_size_of_the_vt_and_its_exit_code_comes_back() {
    let host = Host::shipped();
    let seen = host.path("seen");
    let shell = format!("stty size > {0}; tty >> {0}; exit 7", seen.display());
    let mut command = host.inputd(&["console-bridge", "--mouse", "off", "--log"]);
    command
        .arg(host.path("log"))
        .args(["--", "sh", "-c", &shell]);
    let mut vt = Terminal::start(command, false);
    assert!(until(10, || vt.child.try_wait().unwrap().is_some()));
    assert_eq!(vt.child.wait().unwrap().code(), Some(7), "{}", vt.shown());
    let seen = fs::read_to_string(seen).unwrap();
    let (size, tty) = seen.split_once('\n').unwrap();
    assert_eq!(size, "30 100");
    assert!(tty.starts_with("/dev/pts/") && tty.trim() != vt.tty);
    let ended = records(&log(&host), "console_bridge");
    let ended = ended
        .iter()
        .any(|r| r["console_bridge"] == "exited" && r["status"] == 7);
    assert!(ended, "{}", log(&host));
}

#[test]
fn a_pty_is_never_a_linux_vt() {
    for alias in [false, true] {
        // It must answer before any settings are read.
        let mut command = Command::new(BIN);
        command.args(["--root", "/nonexistent", "console-vt"]);
        let mut vt = Terminal::start(command, alias);
        assert!(until(5, || vt.child.try_wait().unwrap().is_some()));
        assert!(!vt.child.wait().unwrap().success());
        let told = until(2, || vt.shown().contains("controlling Linux VT"));
        assert!(told, "{}", vt.shown());
        assert!(!vt.shown().starts_with(|c: char| c.is_ascii_digit()));
    }
}
