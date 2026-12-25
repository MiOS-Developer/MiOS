// AI-hint: mios-inputd on real kernel devices: private uinput pads that only a grabbing reader sees, the bridge on a stand-in compositor, VT and tmux, the agent pad, and nested sessions. Skipped without a writable /dev/uinput.
// AI-related: tools/native/mios-inputd/src/linux.rs, tools/native/mios-inputd/src/runtime.rs, tools/native/mios-inputd/src/vpad.rs, tools/native/mios-inputd/src/nested.rs
use crate::{pause, uid, until, Compositor, Host, Running, Terminal, BIN, SSOT, TMUX};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::OpenOptionsExt, process::CommandExt},
    },
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

const SOUTH: u16 = 0x130;
const EAST: u16 = 0x131;
const NORTH: u16 = 0x133;
const WEST: u16 = 0x134;
const LB: u16 = 0x136;
const RB: u16 = 0x137;
const LT: u16 = 0x138;
const RT: u16 = 0x139;
const GUIDE: u16 = 0x13c;
const L3: u16 = 0x13d;
const R3: u16 = 0x13e;
type Event = (u16, u16, i32);

/// One test at a time makes devices; None (skipped) where this machine cannot.
fn devices() -> Option<MutexGuard<'static, ()>> {
    static ONE: Mutex<()> = Mutex::new(());
    if let Err(why) = fs::File::options().write(true).open("/dev/uinput") {
        let strict = std::env::var("MIOS_TESTS_REQUIRE_TOOLS").is_ok_and(|v| v == "1");
        assert!(!strict, "needs a writable /dev/uinput: {why}");
        eprintln!("skipped: needs a writable /dev/uinput ({why})");
        return None;
    }
    Some(ONE.lock().unwrap_or_else(|e| e.into_inner()))
}

/// A private uinput pad the test plays.
struct Pad {
    child: Child,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
    path: String,
}
impl Pad {
    fn new(layout: &str) -> Pad {
        let mut child = Command::new(BIN)
            .args(["fixture-pad", "--layout", layout])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (to, from) = (child.stdin.take(), child.stdout.take().unwrap());
        let mut pad = Pad {
            child,
            to,
            from: BufReader::new(from),
            path: String::new(),
        };
        let made = pad.answer().unwrap();
        assert_eq!(made["emits"], "grabbed-only");
        pad.path = made["path"].as_str().unwrap().into();
        pad
    }
    fn answer(&mut self) -> Option<Value> {
        let mut line = String::new();
        self.from.read_line(&mut line).unwrap();
        serde_json::from_str(&line).ok()
    }
    fn write(&mut self, events: &[Event]) {
        let line = json!({ "events": events }).to_string() + "\n";
        self.to
            .as_mut()
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
    }
    /// Plays one batch, then waits.
    fn send(&mut self, events: &[Event], ms: u64) {
        self.write(events);
        assert_eq!(self.answer(), Some(json!({"ok": true})));
        pause(ms);
    }
    fn press(&mut self, button: u16, ms: u64) {
        self.send(&[(1, button, 1)], ms);
        self.send(&[(1, button, 0)], 400);
    }
    /// Another button while Guide is down.
    fn guide(&mut self, button: u16) {
        self.send(&[(1, GUIDE, 1)], 100);
        self.send(&[(1, button, 1)], 100);
        self.send(&[(1, button, 0)], 100);
        self.send(&[(1, GUIDE, 0)], 400);
    }
    fn sticks(&mut self, ms: u64) {
        self.send(&[(1, L3, 1), (1, R3, 1)], ms);
        self.send(&[(1, L3, 0), (1, R3, 0)], 500);
    }
}
impl Drop for Pad {
    fn drop(&mut self) {
        drop(self.to.take());
        self.child.kill().ok();
        self.child.wait().unwrap();
    }
}

/// The only reader of a device: nothing else on the machine sees its events.
struct Reader(fs::File);
impl Reader {
    /// None when someone else has the device.
    fn grab(path: &str) -> Option<Reader> {
        let mut options = fs::File::options();
        let file = options.read(true).custom_flags(libc::O_NONBLOCK).open(path);
        let file = file.unwrap();
        // EVIOCGRAB. SAFETY: an integer ioctl on an open descriptor.
        let held = unsafe { libc::ioctl(file.as_raw_fd(), 0x4004_4590 as _, 1) } == 0;
        held.then_some(Reader(file))
    }
    fn read(&mut self, ms: u64) -> Vec<Event> {
        let (mut seen, end) = (Vec::new(), Instant::now() + Duration::from_millis(ms));
        while Instant::now() < end {
            let mut buffer = [0; 24 * 64];
            let got = self.0.read(&mut buffer).unwrap_or(0);
            for event in buffer[..got].as_chunks::<24>().0 {
                let half = |at: usize| u16::from_ne_bytes([event[at], event[at + 1]]);
                let value = i32::from_ne_bytes(event[20..].try_into().unwrap());
                seen.push((half(16), half(18), value));
            }
            pause(2);
        }
        seen
    }
    /// What arrives while `act` runs, and shortly after.
    fn during(&mut self, act: impl FnOnce() + Send) -> Vec<Event> {
        std::thread::scope(|scope| {
            let acting = scope.spawn(act);
            let mut seen = Vec::new();
            while !acting.is_finished() {
                seen.extend(self.read(20));
            }
            acting.join().unwrap();
            seen.extend(self.read(200));
            seen
        })
    }
}
fn axis(events: &[Event], code: u16) -> Vec<i32> {
    let axis = events.iter().filter(|e| e.0 == 3 && e.1 == code);
    axis.map(|e| e.2).collect()
}

fn bridge(host: &Host, pad: &str, options: &[&str]) -> Running {
    let mut command = host.inputd(&["bridge", "--fixture-only", "--device", pad, "--pad-path"]);
    command.arg(host.path("pad.bin")).args(options);
    Running::start(&mut command)
}
/// A bridge that follows a stand-in compositor, once it plays the pad.
fn on_desktop(host: Host, pad: &str) -> (Host, Compositor, Running) {
    let desk = Compositor::start(&host.run_dir(), "desk");
    let host = host.env("HYPRLAND_INSTANCE_SIGNATURE", "desk");
    let bridge = bridge(&host, pad, &["--live-context"]);
    follows(&bridge, &desk);
    (host, desk, bridge)
}
fn ready(bridge: &Running) {
    let up = until(15, || bridge.log().contains(r#""mode":"bridge""#));
    assert!(up, "{}", bridge.log());
    pause(400);
}
/// Ready, and it has seen the window that is in front now.
fn follows(bridge: &Running, desk: &Compositor) {
    ready(bridge);
    looked(desk);
}
/// What the compositor shows now has been read.
fn looked(desk: &Compositor) {
    let before = desk.desk().asked;
    assert!(until(10, || desk.desk().asked > before + 1));
    pause(100);
}
const ENTER: &str = "Return down, Return up";
const TAB: &str = "Tab down, Tab up";

#[test]
fn the_program_proves_its_own_devices() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let proof = host.json(&["fixture"]);
    for claim in [
        "isolated_from_live_bridge",
        "grab_owner_received",
        "ordinary_input_replayed",
        "virtual_app_grab_preserves_host_input",
        "duplicate_owner_rejected",
        "replay_loop_rejected",
        "typing_keyboard_rejected",
        "keyboard_aux_joystick_rejected",
        "grab_lost_fails_closed",
    ] {
        assert_eq!(proof[claim], true, "{claim}");
    }
    assert_eq!(proof["release_after_signals"], json!([15, 9]));

    let typed = host.json(&["fixture-keys", "key:ENTER", "key:SHIFT+ENTER", "key:CTRL+t"]);
    assert_eq!(typed["rejected_by_discovery"], true, "never its own input");
    let strokes = json!([
        [[28, 1], [28, 0]],
        [[42, 1], [28, 1], [28, 0], [42, 0]],
        [[29, 1], [20, 1], [20, 0], [29, 0]]
    ]);
    assert_eq!(typed["strokes"], strokes);
    // The udev rule for the real keyboard must not match a test's one.
    let name = typed["keyboard"].as_str().unwrap();
    assert!(name.starts_with("mios-vctl-") && name != "mios-vctl-keyboard");
}

#[test]
fn a_test_pad_speaks_only_to_a_reader_that_grabbed_it() {
    let Some(_one) = devices() else { return };
    // An empty batch, so that nothing could leak even if this were broken.
    let mut pad = Pad::new("dualsense");
    pad.write(&[]);
    assert!(until(15, || pad.child.try_wait().unwrap().is_some()));
    let mut said = String::new();
    let mut from = pad.child.stderr.take().unwrap();
    from.read_to_string(&mut said).unwrap();
    assert!(said.contains("no exclusive grab"), "{said}");
    assert_eq!(pad.child.wait().unwrap().code(), Some(1));

    let mut pad = Pad::new("dualsense");
    let mut reader = Reader::grab(&pad.path).unwrap();
    pad.send(&[(1, SOUTH, 1), (1, SOUTH, 0), (3, 1, -32767)], 0);
    let seen = reader.read(200);
    assert!(seen.contains(&(1, SOUTH, 1)));
    assert_eq!(axis(&seen, 1), [-32767], "a raw stick jumps in one step");
}

// The desktop.

#[test]
fn each_kind_of_pad_means_the_same() {
    let Some(_one) = devices() else { return };
    // xpad calls the top button West and the left one North.
    for (layout, top, left) in [("xpad", WEST, NORTH), ("dualsense", NORTH, WEST)] {
        let mut pad = Pad::new(layout);
        let (_host, desk, bridge) = on_desktop(Host::shipped(), &pad.path);
        let quirk = bridge.log().contains(r#""quirks":["xpad"]"#);
        assert_eq!(quirk, layout == "xpad", "{}", bridge.log());
        pad.press(left, 150);
        assert!(until(15, || desk.did(TAB) == 1), "{layout}: left is West");
        pad.press(top, 150);
        assert!(
            until(15, || desk.did("window on") == 1),
            "{layout}: top is North"
        );
    }
    let mut pad = Pad::new("xpad-dpad-buttons");
    let (_host, desk, _bridge) = on_desktop(Host::shipped(), &pad.path);
    pad.press(0x2c0, 150);
    pad.press(0x2c3, 150);
    until(15, || desk.did("Down down, Down up") > 0);
    assert_eq!(
        desk.desk().done,
        ["Left down, Left up", "Down down, Down up"]
    );
    pad.guide(0x2c1);
    assert!(until(15, || desk.did("focus right") == 1));
}

#[test]
fn a_captured_app_gets_the_codes_of_its_own_driver() {
    let Some(_one) = devices() else { return };
    let mut pad = Pad::new("xpad");
    let host = Host::shipped().env("HYPRLAND_INSTANCE_SIGNATURE", "desk");
    let desk = Compositor::start(&host.run_dir(), "desk");
    desk.desk().captured = true;
    let bridge = bridge(&host, &pad.path, &["--live-context"]);
    follows(&bridge, &desk);
    let clone = format!("mios-vctl-{}", pad.path.rsplit('/').next().unwrap());
    let mut reader = Reader::grab(&node_named(&clone)).unwrap();
    let seen = reader.during(|| pad.press(WEST, 100));
    assert!(
        seen.contains(&(1, WEST, 1)) && !seen.contains(&(1, NORTH, 1)),
        "{seen:?}"
    );
}
fn node_named(name: &str) -> String {
    let devices = fs::read_to_string("/proc/bus/input/devices").unwrap();
    let named = format!("Name=\"{name}\"");
    let device = devices.split("\n\n").find(|d| d.contains(&named)).unwrap();
    let node = device
        .split_whitespace()
        .find(|w| w.trim_start_matches("Handlers=").starts_with("event"));
    format!(
        "/dev/input/{}",
        node.unwrap().trim_start_matches("Handlers=")
    )
}

#[test]
fn guide_turns_the_hat_and_the_sticks_into_window_actions_once() {
    let Some(_one) = devices() else { return };
    let mut pad = Pad::new("dualsense");
    let (_host, desk, bridge) = on_desktop(Host::shipped(), &pad.path);
    pad.send(&[(3, 16, -1)], 100);
    pad.send(&[(3, 16, 0)], 200);
    assert!(
        until(15, || desk.did("Left down, Left up") == 1),
        "an arrow key without Guide"
    );
    pad.send(&[(1, GUIDE, 1)], 50);
    for (code, value, ms) in [(16, -1, 600), (3, 32767, 100), (1, -32767, 100)] {
        pad.send(&[(3, code, value)], ms);
        pad.send(&[(3, code, 0)], 50);
    }
    pad.send(&[(1, GUIDE, 0)], 400);
    let louder = || bridge.log().matches(r#""action":"mios:volume up""#).count();
    until(15, || desk.did("move right") > 0 && louder() > 0);
    let did = [desk.did("focus left"), desk.did("move right"), louder()];
    assert_eq!(did, [1, 1, 1], "{}", bridge.log());
}

#[test]
fn a_capture_is_announced_once_and_a_refused_one_not_at_all() {
    let Some(_one) = devices() else { return };
    let notice = regex::Regex::new(r"capture_osd_argv = \[.*\]").unwrap();
    let logger = r#"capture_osd_argv = ["/usr/bin/echo", "{message}"]"#;
    let ssot = notice.replace(SSOT, logger);
    assert!(ssot != SSOT);
    let mut pad = Pad::new("dualsense");
    let (_host, desk, bridge) = on_desktop(Host::on(&ssot, ""), &pad.path);
    pad.press(SOUTH, 150);
    assert!(until(15, || desk.did(ENTER) == 1));
    pad.press(NORTH, 150);
    assert!(
        until(15, || bridge.said("osd").len() == 1),
        "{}",
        bridge.log()
    );
    looked(&desk);
    // On a slow machine the first try can still find the desktop's profile.
    let released = (0..3).any(|_| {
        pad.sticks(100);
        until(5, || bridge.said("osd").len() == 2)
    });
    assert!(released, "{}", bridge.log());
    let said = bridge.said("osd");
    assert!(said.iter().all(|s| s["submitted"] == true), "{said:?}");
    let on = "Controller -> org.test.App. Hold L3+R3 to release.";
    assert_eq!(said[0]["osd"], on);
    assert_eq!(said[1]["osd"], "Controller -> MiOS. org.test.App released.");

    desk.desk().class = "org.other.App".into();
    desk.desk().address = "0xdef".into();
    looked(&desk);
    desk.desk().refuse = true;
    pad.press(NORTH, 150);
    let refused = || {
        let tries = bridge.said("ownership");
        tries
            .iter()
            .any(|t| t["ownership"] == "on" && t["ok"] == false)
    };
    assert!(until(15, refused), "{}", bridge.log());
    assert_eq!(bridge.said("osd").len(), 2, "{}", bridge.log());
}

#[test]
fn a_restarted_compositor_is_found_only_when_asked_to_look() {
    let Some(_one) = devices() else { return };
    for look in [true, false] {
        let mut pad = Pad::new("dualsense");
        let host = Host::shipped().env("HYPRLAND_INSTANCE_SIGNATURE", "first");
        let first = Compositor::start(&host.run_dir(), "first");
        let options = ["--live-context", "--rediscover"];
        let bridge = bridge(&host, &pad.path, &options[..1 + usize::from(look)]);
        follows(&bridge, &first);
        pad.press(SOUTH, 150);
        assert!(until(15, || first.did(ENTER) == 1), "{}", bridge.log());
        first.close();
        let second = Compositor::start(&host.run_dir(), "second");
        let found = || {
            let found = bridge.said("compositor");
            found.iter().any(|c| c["signature"] == "second")
        };
        assert_eq!(
            until(if look { 10 } else { 2 }, found),
            look,
            "{}",
            bridge.log()
        );
        pause(500);
        pad.press(SOUTH, 150);
        assert_eq!(
            until(if look { 3 } else { 1 }, || second.did(ENTER) == 1),
            look
        );
    }
}

// Terminals and VTs.

/// The shipped settings with the test's own tmux server as the one to follow.
fn follows_test_tmux() -> Host {
    let ours = regex::Regex::new(r"(?m)^tmux_sockets = \[.*\]$").unwrap();
    let ssot = ours.replace(SSOT, format!("tmux_sockets = [\"{TMUX}\"]"));
    assert!(ssot != SSOT);
    // A slow machine starts tmux later than the shipped deadline allows.
    let patient = "[keybindings.global.controller]\ncontext_stale_ms = 10000\n";
    let host = Host::on(&ssot, patient);
    let focus = ["h -L", "j -D", "k -U", "l -R"].map(|b| b.replace(' ', " select-pane "));
    let binds: String = focus.iter().map(|b| format!("bind {b}\n")).collect();
    host.write(
        "tmux.conf",
        &format!("set -g prefix C-b\nset -g mouse off\n{binds}"),
    );
    host
}
fn session(host: &Host, name: &str) {
    let conf = host.path("tmux.conf");
    let new = [
        "-f",
        conf.to_str().unwrap(),
        "new-session",
        "-d",
        "-s",
        name,
    ];
    host.tmux(&[&new[..], &["-x", "100", "-y", "29"]].concat());
}

/// What each finished tmux verb ran. A slow machine may run past a verb's deadline, so the tests below try again.
fn verbs(bridge: &Running) -> Vec<String> {
    let done = bridge.said("tmux").into_iter().filter(|t| t["ok"] == true);
    done.map(|t| t["ran"].to_string()).collect()
}
/// Flicks the right stick to the left and waits until the bridge is done with it.
fn flick(pad: &mut Pad, bridge: &Running) {
    pad.send(&[(3, 3, -32000)], 80);
    pad.send(&[(3, 3, 0)], 300);
    until(5, || {
        let asked = bridge.said("action");
        let asked = asked
            .iter()
            .filter(|a| a["action"].as_str().is_some_and(|a| a.starts_with("tmux:")));
        asked.count() == bridge.said("tmux").len()
    });
}

#[test]
fn a_terminal_on_the_desktop_gets_tmux_verbs_for_its_own_client() {
    let Some(_one) = devices() else { return };
    // The bridge's own TMUX_PANE names the left pane: it must not be mistaken for the client's.
    let host = follows_test_tmux().env("TMUX_PANE", "%0");
    session(&host, "t");
    // Enough windows that no number of tries comes back to the first one.
    for _ in 0..5 {
        host.tmux(&["new-window", "-t", "t:", "sleep 600"]);
    }
    let mut command = host.program("sh");
    command.args(["-c", &format!("tmux -L {TMUX} attach -t t; :")]);
    let terminal = Terminal::start(command, false);
    assert!(until(15, || !host.tmux(&["list-clients"]).is_empty()));
    let mut pad = Pad::new("dualsense");
    let host = host.env("TMUX", "/nonexistent,1,0");
    let (host, desk, bridge) = on_desktop(host, &pad.path);
    desk.desk().class = "Alacritty".into();
    desk.desk().pid = terminal.child.id();
    pause(1500);
    let show = |what: &str| host.tmux(&["display", "-p", "-t", "t", what]);
    let window = show("#{window_index}");
    // It looks for the client at most once a second; until then LT is a key.
    let moved = until(60, || {
        pad.press(LT, 150);
        until(2, || !verbs(&bridge).is_empty())
    });
    assert!(moved, "{}", bridge.log());
    assert_ne!(show("#{window_index}"), window);
    assert_eq!(bridge.said("tmux")[0]["tmux"], "key p");
    let before = desk.did("Prior down, Prior up");

    // One pane: the desktop moves the focus. Two: tmux does.
    let edge = until(60, || {
        flick(&mut pad, &bridge);
        desk.did("focus left") > 0
    });
    assert!(edge, "{}", bridge.log());
    host.tmux(&["split-window", "-h", "-t", "t"]);
    let right = show("#{pane_id}");
    let (on_desktop, before_split) = (desk.did("focus left"), verbs(&bridge).len());
    let inside = until(60, || {
        host.tmux(&["select-pane", "-t", &right]);
        flick(&mut pad, &bridge);
        verbs(&bridge).len() > before_split
    });
    assert!(inside, "{}", bridge.log());
    assert_ne!(show("#{pane_id}"), right);
    assert_eq!(desk.did("focus left"), on_desktop);

    // The same button in a terminal without tmux is a key.
    desk.desk().pid = pad.child.id();
    pause(1500);
    let ran = bridge.said("tmux").len();
    pad.press(LT, 150);
    assert!(until(15, || desk.did("Prior down, Prior up") == before + 1));
    assert_eq!(bridge.said("tmux").len(), ran);
}

/// A copy of the login service's state: this user on VT 5 (c7) and on the desktop (g2), and the greeter (gr).
fn logins(host: &Host, active: &str) {
    let me = uid();
    host.write(
        &format!("logind/users/{me}"),
        "STATE=active\nSESSIONS=c7 g2\nDISPLAY=g2\n",
    );
    for (name, user, kind) in [
        ("c7", me, "TYPE=tty\nCLASS=user\nTTY=tty5\nVTNR=5"),
        ("g2", me, "TYPE=wayland\nCLASS=user\nTTY=tty2\nVTNR=2"),
        ("gr", 979, "TYPE=wayland\nCLASS=greeter\nVTNR=1"),
    ] {
        let text = format!("UID={user}\nSEAT=seat0\n{kind}\n");
        host.write(&format!("logind/sessions/{name}"), &text);
    }
    host.write("logind/seats/new", &format!("ACTIVE={active}\n"));
    fs::rename(
        host.path("logind/seats/new"),
        host.path("logind/seats/seat0"),
    )
    .unwrap();
}
/// A bridge for that login, with a terminal in place of VT 5.
fn on_vt(host: &Host, pad: &str, vt: &Terminal) -> Running {
    logins(host, "c7");
    let sink = vt.master.as_raw_fd();
    let mut command = host.inputd(&["bridge", "--fixture-only", "--device", pad]);
    command.arg("--pad-path").arg(host.path("pad.bin"));
    command.arg("--logind-state").arg(host.path("logind"));
    command.args([
        "--console-tty",
        &vt.tty,
        "--console-sink-fd",
        &sink.to_string(),
    ]);
    // SAFETY: fcntl is async-signal-safe; the descriptor stays open in this test.
    unsafe {
        command.pre_exec(move || {
            libc::fcntl(sink, libc::F_SETFD, 0);
            Ok(())
        });
    }
    let bridge = Running::start(&mut command);
    let has = |what: &str| bridge.said("seat").iter().any(|s| s["seat"] == what);
    let on = until(15, || has("console") && Reader::grab(pad).is_none());
    assert!(on, "{}", bridge.log());
    pause(500);
    bridge
}
fn seat(bridge: &Running) -> String {
    let seats = bridge.said("seat");
    let last = seats.last().map(|s| s["seat"].as_str().unwrap().to_owned());
    last.unwrap_or_default()
}

#[test]
fn a_bare_vt_gets_key_bytes_and_only_while_its_user_is_active() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let mut command = host.program("sh");
    let typed = host.path("typed");
    let script = format!("stty raw -echo; exec cat > {}", typed.display());
    command.args(["-c", &script]);
    let vt = Terminal::start(command, false);
    let mut pad = Pad::new("dualsense");
    let bridge = on_vt(&host, &pad.path, &vt);
    let mut read = 0;
    let mut new = |some: bool| {
        until(if some { 5 } else { 0 }, || {
            fs::read(&typed).unwrap().len() > read
        });
        pause(300);
        let all = fs::read(&typed).unwrap();
        let new = String::from_utf8(all[read..].to_vec()).unwrap();
        read = all.len();
        new
    };
    for (button, ms, bytes) in [
        (SOUTH, 150, "\r"),
        (WEST, 700, "\x1b\t"),
        (EAST, 700, "\x03"),
        (RT, 150, "\x1b[6~"),
        (NORTH, 150, ""),
    ] {
        pad.press(button, ms);
        assert_eq!(
            new(!bytes.is_empty()),
            bytes,
            "{button:#x}: {}",
            bridge.log()
        );
    }
    pad.send(&[(3, 1, -30000)], 200);
    pad.send(&[(3, 1, 0)], 200);
    assert_eq!(new(true), "\x1b[A", "the left stick is the arrows");
    pad.sticks(100);
    assert_eq!(new(false), "");
    assert!(bridge.said("vt_switch").is_empty(), "no VT switch");
    assert!(
        !bridge.log().contains("hyprland-3d-toggle"),
        "no room on a VT"
    );

    logins(&host, "gr");
    assert!(
        until(15, || seat(&bridge) == "released"),
        "{}",
        bridge.log()
    );
    let greeter = Reader::grab(&pad.path).expect("free for the greeter");
    pad.press(SOUTH, 150);
    assert_eq!(new(false), "", "nothing for another login");
    drop(greeter);
    logins(&host, "c7");
    let back = || ["owned", "console"].contains(&seat(&bridge).as_str());
    assert!(until(15, back), "{}", bridge.log());
    pause(500);
    pad.press(SOUTH, 150);
    assert_eq!(new(true), "\r", "{}", bridge.log());
}

#[test]
fn tmux_on_a_vt_is_driven_through_the_console_bridge() {
    let Some(_one) = devices() else { return };
    let host = follows_test_tmux();
    session(&host, "s1");
    session(&host, "s2");
    host.tmux(&["split-window", "-h", "-t", "s2"]);
    let attach = [
        "console-bridge",
        "--mouse",
        "off",
        "--",
        "tmux",
        "-L",
        TMUX,
        "attach",
        "-t",
        "s2",
    ];
    let vt = Terminal::start(host.inputd(&attach), false);
    assert!(
        until(15, || !host.tmux(&["list-clients"]).is_empty()),
        "{}",
        vt.shown()
    );
    let mut pad = Pad::new("dualsense");
    let bridge = on_vt(&host, &pad.path, &vt);
    pause(1500);
    let shown = || host.tmux(&["list-clients", "-F", "#{client_session}"]);
    assert_eq!(shown(), "s2");
    for (button, wanted) in [(LB, "s1"), (RB, "s2")] {
        let before = verbs(&bridge).len();
        let moved = until(60, || {
            pad.guide(button);
            until(2, || verbs(&bridge).len() > before) && shown() == wanted
        });
        assert!(moved, "{}", bridge.log());
    }
    let ran = bridge.said("tmux");
    let client = ran[0]["client"].as_str().unwrap();
    assert!(client.starts_with("/dev/pts/"), "{client}");
    assert_ne!(
        client, vt.tty,
        "the client's own terminal, below the bridge"
    );
    // At the edge the flick ends: there is no desktop behind a VT.
    host.tmux(&["select-pane", "-t", "s2:.0"]);
    let edge = until(60, || {
        flick(&mut pad, &bridge);
        verbs(&bridge).iter().any(|ran| ran.contains("edge"))
    });
    assert!(edge, "{}", bridge.log());
}

// The agent pad.

/// An agent pad named for tests, gone at the end of its test.
struct Agent<'a> {
    host: &'a Host,
    name: &'a str,
    path: String,
    pid: u64,
}
impl<'a> Agent<'a> {
    fn new(host: &'a Host, name: &'a str) -> Agent<'a> {
        let made = host.json(&["vpad", "create", "--pad", name, "--fixture"]);
        let created = &made["created"];
        assert_eq!(created["name"], format!("mios-input-fixture-vpad-{name}"));
        Agent {
            host,
            name,
            path: created["path"].as_str().unwrap().into(),
            pid: created["pid"].as_u64().unwrap(),
        }
    }
    fn args<'b>(&'b self, args: &'b str) -> Vec<&'b str> {
        let mut words = args.split(' ');
        let mut all = vec!["vpad", words.next().unwrap(), "--pad", self.name];
        all.extend(words);
        all
    }
    fn ok(&self, args: &str) -> Value {
        self.host.json(&self.args(args))
    }
    fn refused(&self, args: &str) -> String {
        self.host.refused(&self.args(args))
    }
}
impl Drop for Agent<'_> {
    fn drop(&mut self) {
        self.host.run(&["vpad", "destroy", "--pad", self.name], "");
        let socket = format!("mios-inputd/vpad/{}.sock", self.name);
        until(15, || !self.host.run_dir().join(&socket).exists());
    }
}
fn device_exists(name: &str) -> bool {
    let devices = fs::read_to_string("/proc/bus/input/devices").unwrap();
    devices.contains(&format!("Name=\"{name}\""))
}

#[test]
fn the_agent_pad_moves_like_a_hand() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let agent = Agent::new(&host, "ease1");
    let mut reader = Reader::grab(&agent.path).unwrap();
    let mut play = |args: &str| reader.during(|| drop(agent.ok(args)));

    let y = axis(&play("stick --stick left --y -1 --ms 1000 --wait"), 1);
    let steps: Vec<i32> = std::iter::once(&0)
        .chain(&y)
        .zip(&y)
        .map(|(a, b)| a - b)
        .collect();
    assert!(y.len() >= 40, "{} samples", y.len());
    assert_eq!(y.last(), Some(&-32767));
    assert!(
        steps.iter().all(|s| (0..=4000).contains(s)),
        "one way and no jump: {steps:?}"
    );
    assert!(
        steps[0] < 300 && steps[steps.len() - 1] < 300,
        "soft at both ends: {steps:?}"
    );

    let x = axis(
        &play("stick --stick right --x 0.6 --ms 100 --hold-ms 150 --wait"),
        3,
    );
    assert!(
        x.contains(&19660) && x.last() == Some(&0),
        "held, then back: {x:?}"
    );
    let tap = play("button --button BTN_SOUTH --action tap --ms 200 --wait");
    assert!(tap.contains(&(1, SOUTH, 1)) && tap.contains(&(1, SOUTH, 0)));
    let hat = play("dpad --dir left --wait");
    assert!(hat.contains(&(3, 16, -1)) && hat.contains(&(3, 16, 0)));
    let trigger = play("trigger --side right --value 1 --ms 100 --wait");
    assert!(trigger.contains(&(1, RT, 1)), "the button follows the axis");

    assert_eq!(agent.ok("status")["left"], json!([0.0, -1.0]));
    agent.ok("release --ms 100 --wait");
    assert_eq!(agent.ok("status")["triggers"], json!([0.0, 0.0]));
    assert_eq!(host.json(&["vpad", "list"])[0]["pad"], "ease1");
    agent.ok("destroy");
    assert!(until(15, || !device_exists(
        "mios-input-fixture-vpad-ease1"
    )));
    assert_eq!(host.json(&["vpad", "list"]), json!([]));
    agent.refused("status");
}

#[test]
fn the_agent_pad_refuses_nonsense_and_waits_for_its_reader() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let agent = Agent::new(&host, "val1");
    for (args, why) in [
        ("stick --ease bounce", "ease"),
        ("button --button BTN_TL2", "analog"),
        ("dpad --dir sideways", "dpad dir"),
        ("create --fixture", "already exists"),
    ] {
        let said = agent.refused(args);
        assert!(said.contains(why), "{args}: {said}");
    }
    host.refused(&["vpad", "create", "--pad", "../x", "--fixture"]);

    agent.ok("stick --stick left --x 0.5 --ms 60 --wait");
    assert!(agent.ok("info")["withheld_frames"].as_u64() > Some(0));
    let mut reader = Reader::grab(&agent.path).unwrap();
    let seen = reader.read(500);
    assert!(
        seen.contains(&(3, 0, 16384)),
        "the whole state at once: {seen:?}"
    );
    assert_eq!(agent.ok("info")["withheld_frames"], 0);
}

#[test]
fn an_idle_agent_pad_goes_away() {
    let Some(_one) = devices() else { return };
    let host = Host::with("[keybindings.global.controller.agent_pad]\nidle_exit_s = 10\n");
    let agent = Agent::new(&host, "idle1");
    let holder = PathBuf::from(format!("/proc/{}", agent.pid));
    assert!(holder.exists());
    assert!(until(20, || !holder.exists()));
    assert!(!device_exists("mios-input-fixture-vpad-idle1"));
}

#[test]
fn the_agents_tool_command_drives_the_pad() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let agent = Agent::new(&host, "mcp1");
    let _reader = Reader::grab(&agent.path).unwrap();
    let ssot: toml::Table = SSOT.parse().unwrap();
    let command = ssot["verbs"]["virtual_controller"]["cmd"].as_str().unwrap();
    let call = [
        ("op", "stick"),
        ("pad", "mcp1"),
        ("stick", "left"),
        ("x", "0.5"),
        ("y", "0"),
        ("ms", "120"),
        ("wait", "True"),
    ];
    // "{op!}" is a required word, "{pad?--pad}" an optional flag.
    let mut line = command.to_owned();
    for (name, value) in call {
        line = line.replace(&format!("{{{name}!}}"), value);
        line = line.replace(
            &format!("{{{name}?--{name}}}"),
            &format!(" --{name} {value}"),
        );
    }
    let line = regex::Regex::new(r"\{[a-z_]+\?--[a-z-]+\}")
        .unwrap()
        .replace_all(&line, "");
    let words: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(
        words[..3],
        ["/usr/libexec/mios/mios-inputd", "vpad", "stick"]
    );
    let done = host.json(&words[1..]);
    assert_eq!(done["wait"]["state"]["left"], json!([0.5, 0.0]), "{line}");
}

// Nested sessions.

fn sleeper() -> Running {
    Running::start(Command::new("sleep").arg("120"))
}
/// Registers a nested session that holds these devices.
fn register(host: &Host, seat: &str, launcher: &Running, nodes: &[&str]) {
    let pid = launcher.child.id();
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let start = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap();
    let devices: Vec<Value> = nodes
        .iter()
        .map(|n| json!({"path": n, "kind": "controller", "siblings": [], "name": "", "spec": "", "virtual": true}))
        .collect();
    let session = json!({"seat": seat, "launcher_pid": pid, "launcher_start": start.parse::<u64>().unwrap(),
        "state": "running", "runtime": host.path("nested"), "instance": "inner", "wayland_display": "wayland-test",
        "pad_state": host.path("nested/tmp/mios-hypr3d-pad.bin"), "devices": devices});
    host.write(
        &format!("run/mios/nested-sessions/{seat}.json"),
        &session.to_string(),
    );
}
/// The compositor of that session, in its room.
fn inner(host: &Host) -> Compositor {
    fs::create_dir_all(host.path("nested/tmp")).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(host.path("nested"), fs::Permissions::from_mode(0o700)).unwrap();
    let inner = Compositor::start(&host.path("nested"), "inner");
    inner.desk().room = true;
    inner
}
/// The left stick's Y in the session's room packet.
fn room_y(host: &Host) -> Option<f32> {
    let packet = fs::read(host.path("nested/tmp/mios-hypr3d-pad.bin")).ok()?;
    (packet.len() == 68).then(|| f32::from_ne_bytes(packet[20..24].try_into().unwrap()))
}
fn watch(host: &Host, ms: u64) -> Vec<f32> {
    let (mut seen, end) = (Vec::new(), Instant::now() + Duration::from_millis(ms));
    while Instant::now() < end {
        seen.extend(room_y(host));
        pause(5);
    }
    seen
}
/// How many different positions were seen on the way.
fn between(seen: &[f32]) -> usize {
    let middle = seen.iter().filter(|y| (-0.95..-0.05).contains(*y));
    middle
        .map(|y| (y * 1000.0) as i32)
        .collect::<BTreeSet<_>>()
        .len()
}

#[test]
fn a_pad_given_to_a_nested_session_is_never_the_hosts() {
    let Some(_one) = devices() else { return };
    for (given_first, word) in [(true, "skipped"), (false, "released")] {
        let mut pad = Pad::new("dualsense");
        let host = Host::shipped().env("HYPRLAND_INSTANCE_SIGNATURE", "desk");
        let (launcher, desk) = (sleeper(), Compositor::start(&host.run_dir(), "desk"));
        if given_first {
            register(&host, "p2", &launcher, &[&pad.path]);
        }
        let bridge = bridge(&host, &pad.path, &["--live-context"]);
        if !given_first {
            ready(&bridge);
            assert!(Reader::grab(&pad.path).is_none());
            register(&host, "p2", &launcher, &[&pad.path]);
        }
        let told = || bridge.said("nested").iter().any(|n| n["nested"] == word);
        assert!(until(10, told), "{}", bridge.log());
        pause(300);
        assert_eq!(bridge.log().contains(r#""mode":"bridge""#), !given_first);
        let mut reader = Reader::grab(&pad.path).expect("the session owns it");
        pad.send(&[(1, SOUTH, 1), (1, SOUTH, 0)], 300);
        assert!(reader.read(200).contains(&(1, SOUTH, 1)));
        assert_eq!(desk.did(ENTER), 0);
    }
    // A pad made for a seat belongs to that seat before any session runs.
    let named = "[desktop.nested.devices]\nvirtual_pad_name = \"mios-input-fixture-vpad-{seat}\"\n";
    let host = Host::with(named).env("HYPRLAND_INSTANCE_SIGNATURE", "desk");
    let (agent, _desk) = (
        Agent::new(&host, "seat1"),
        Compositor::start(&host.run_dir(), "desk"),
    );
    let bridge = bridge(&host, &agent.path, &["--live-context"]);
    let told = || bridge.log().contains(r#""nested":"seat-pad""#);
    assert!(until(10, told), "{}", bridge.log());
    pause(300);
    assert!(!bridge.log().contains(r#""mode":"bridge""#));
}

#[test]
fn an_assigned_agent_pad_plays_its_session() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let (agent, inner, mut launcher) = (Agent::new(&host, "room1"), inner(&host), sleeper());
    register(&host, "room1", &launcher, &[&agent.path]);
    assert_eq!(agent.ok("assign")["assigned"], "room1");
    assert!(until(15, || room_y(&host).is_some()));
    pause(500);
    agent.ok("stick --stick left --y -1 --ms 4000");
    let seen = watch(&host, 5500);
    assert!(between(&seen) >= 8, "a ramp, not a step: {seen:?}");
    assert!(seen.last().unwrap() < &-0.9);
    assert!(seen.windows(2).all(|w| w[1] <= w[0] + 1e-6), "one way");

    inner.desk().room = false;
    looked(&inner);
    agent.ok("release --ms 80 --wait");
    agent.ok("button --button BTN_SOUTH --wait");
    assert!(
        until(15, || inner.did(ENTER) == 1),
        "{:?}",
        inner.desk().done
    );

    // An app that captured the pad reads the device itself.
    let log =
        || fs::read_to_string(host.run_dir().join("mios-inputd/vpad/room1-bridge.log")).unwrap();
    let count = |what: &str| log().matches(&format!("\"nested\":\"{what}\"")).count();
    let (passed, grabbed) = (count("passthrough"), count("grab"));
    inner.desk().captured = true;
    assert!(until(15, || count("passthrough") > passed), "{}", log());
    let mut reader = Reader::grab(&agent.path).expect("free for the app");
    let seen = reader.during(|| drop(agent.ok("button --button BTN_EAST --wait")));
    assert!(seen.contains(&(1, EAST, 1)));
    assert_eq!(inner.did("Escape down, Escape up"), 0);
    drop(reader);
    inner.desk().captured = false;
    assert!(until(15, || count("grab") > grabbed), "{}", log());
    assert!(Reader::grab(&agent.path).is_none());

    launcher.stop();
    assert!(until(15, || count("ended") > 0), "{}", log());
    assert!(until(15, || agent.ok("info")["assigned"].is_null()));
}

#[test]
fn two_agent_pads_of_a_seat_share_one_bridge() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let (a, b) = (Agent::new(&host, "duo-a"), Agent::new(&host, "duo-b"));
    let (_inner, launcher) = (inner(&host), sleeper());
    register(&host, "duo", &launcher, &[&a.path, &b.path]);
    let first = a.ok("assign --seat duo");
    let second = b.ok("assign --seat duo");
    let pid = &first["bridge"]["bridge_pid"];
    assert_eq!(&second["bridge"]["bridge_pid"], pid);
    assert_eq!(second["bridge"]["shared"], true);
    assert!(until(15, || room_y(&host).is_some()));
    let status = format!("/proc/{pid}/status");
    let runs = || fs::read_to_string(&status).is_ok_and(|s| !s.contains("State:\tZ"));
    a.ok("destroy");
    let log =
        || fs::read_to_string(host.run_dir().join("mios-inputd/vpad/duo-a-bridge.log")).unwrap();
    assert!(
        until(10, || log().contains(r#""nested":"gone""#)),
        "{}",
        log()
    );
    pause(500);
    assert!(runs(), "the second pad still needs it: {}", log());
    assert_eq!(b.ok("info")["assigned"]["seat"], "duo");
    b.ok("stick --stick left --y -1 --ms 200 --wait");
    assert!(until(15, || room_y(&host).is_some_and(|y| y < -0.9)));
    b.ok("release --ms 60 --wait");
    b.ok("destroy");
    assert!(until(15, || !runs()), "the last pad ends it");
    let seats = host.run_dir().join("mios-inputd/vpad/seats");
    let empty = || fs::read_dir(&seats).map_or(true, |mut d| d.next().is_none());
    assert!(until(15, empty));
}

#[test]
fn a_nested_bridge_takes_only_its_own_pads_as_they_are() {
    let Some(_one) = devices() else { return };
    let host = Host::shipped();
    let (_inner, launcher) = (inner(&host), sleeper());
    {
        let agent = Agent::new(&host, "room2");
        register(&host, "room2", &launcher, &["/dev/input/event999"]);
        assert!(agent.refused("assign").contains("does not hold this pad"));
        assert!(agent
            .refused("assign --seat nobody")
            .contains("no live nested session"));
    }
    let mut pad = Pad::new("dualsense");
    register(&host, "step1", &launcher, &[&pad.path]);
    let bridge =
        Running::start(&mut host.inputd(&["bridge", "--nested", "step1", "--fixture-only"]));
    ready(&bridge);
    assert!(until(15, || room_y(&host).is_some()));
    pause(300);
    pad.send(&[(3, 1, -32767)], 0);
    let seen = watch(&host, 500);
    assert!(
        between(&seen) <= 1 && seen.last().unwrap() < &-0.9,
        "{seen:?}"
    );
}
