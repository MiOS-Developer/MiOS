// AI-hint: Tests that run mios-rdp-rfb-bridge as a program: between a stand-in xrdp and wayvnc (input, cursor, resizes, a wayvnc crash, a config reload, pacing), and as the display service of the native RDP server.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_rdp_rfb_bridge.rs, usr/libexec/mios/mios-rdp, src/mios-rs/mios-tests/src/remote_desktop_streaming/hyprland.rs, usr/share/mios/mios.toml
use super::{hyprland::*, stage::*};
use crate::support::*;
use serde_json::{from_str, json, Value};
use std::{
    collections::BTreeSet,
    io::{ErrorKind, Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

/// Joins the big-endian bytes of these numbers.
macro_rules! wire {
    ($($n:expr),* $(,)?) => {{ let mut b: Vec<u8> = vec![]; $(b.extend($n.to_be_bytes());)* b }};
}
const PIXELS: [u8; 16] = [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0];
const NEW: &str = "v0.11-dev-b286ab9 (HEAD)";

fn pointer(buttons: u8, x: i16, y: i16) -> Vec<u8> {
    wire![5u8, buttons, x, y]
}
fn key(down: u8) -> Vec<u8> {
    wire![4u8, down, 0u16, 0x61u32]
}
fn request(width: u16, height: u16) -> Vec<u8> {
    wire![3u8, 1u8, 0u16, 0u16, width, height]
}
fn take(from: &mut impl Read, count: usize) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0; count];
    from.read_exact(&mut bytes)?;
    Ok(bytes)
}
fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// What the stand-in wayvnc was asked, one entry per start, and what it is to do at the next frame.
#[derive(Default)]
struct Wayvnc {
    args: Vec<Vec<String>>,
    encodings: Vec<Vec<i32>>,
    /// The client's keys and pointer as the bridge passed them on.
    input: Vec<Vec<u8>>,
    stall: Option<Duration>,
    /// Send half of an update and die, like 0.9.1 when its cursor capture failed.
    crash: bool,
}

/// An RFB 3.8 server: a 4x4 rect per request, and the new size first whenever the output's changed.
fn serve(
    args: &[String],
    own: &Mutex<Wayvnc>,
    size: impl Fn() -> (u16, u16),
) -> std::io::Result<i32> {
    let start = {
        let mut own = lock(own);
        own.args.push(args.to_vec());
        own.encodings.push(vec![]);
        own.input.push(vec![]);
        own.args.len() - 1
    };
    let listener = UnixListener::bind(args.last().unwrap())?;
    listener.set_nonblocking(true)?;
    let began = Instant::now();
    let mut to = loop {
        match listener.accept() {
            Ok((bridge, _)) => break bridge,
            Err(e) if e.kind() == ErrorKind::WouldBlock && began.elapsed().as_secs() < 30 => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    };
    to.set_nonblocking(false)?;
    let mut from = to.try_clone()?;
    to.write_all(b"RFB 003.008\n")?;
    take(&mut from, 12)?;
    to.write_all(&[1, 1])?;
    take(&mut from, 1)?;
    to.write_all(&wire![0u32])?;
    take(&mut from, 1)?;
    let mut shown = size();
    to.write_all(&[&wire![shown.0, shown.1][..], &PIXELS, &wire![4u32], b"fake"].concat())?;
    loop {
        let kind = take(&mut from, 1)?[0];
        match kind {
            0 => drop(take(&mut from, 19)?),
            2 => {
                let count = u16_at(&take(&mut from, 3)?, 1);
                let list = take(&mut from, 4 * usize::from(count))?;
                lock(own).encodings[start] = list.chunks(4).map(|c| u32_at(c, 0) as i32).collect();
            }
            4 | 5 => {
                let body = take(&mut from, if kind == 4 { 7 } else { 5 })?;
                lock(own).input[start].extend([&[kind][..], &body].concat());
            }
            6 => {
                let count = u32_at(&take(&mut from, 7)?, 3);
                take(&mut from, count as usize)?;
            }
            3 => {
                take(&mut from, 9)?;
                thread::sleep(Duration::from_millis(10));
                let (stall, crash) = {
                    let mut own = lock(own);
                    (own.stall.take(), std::mem::take(&mut own.crash))
                };
                thread::sleep(stall.unwrap_or_default());
                let square = wire![0u16, 0u16, 4u16, 4u16, 0i32];
                if crash {
                    to.write_all(&[wire![0u16, 2u16], square, vec![0; 20]].concat())?;
                    return Ok(3);
                }
                let (mut count, mut rects) = (1u16, vec![]);
                if size() != shown {
                    shown = size();
                    count = 2;
                    rects = wire![0u16, 0u16, shown.0, shown.1, -308i32, 1u32 << 24];
                    rects.extend(wire![0u32, 0u16, 0u16, shown.0, shown.1, 0u32]);
                }
                to.write_all(&[wire![0u16, count], rects, square, vec![0; 64]].concat())?;
            }
            _ => return Ok(9),
        }
    }
}

/// What the xrdp side got.
#[derive(Clone, Default)]
struct Seen {
    size: (u16, u16),
    /// When every frame came.
    frames: Vec<Instant>,
    /// The answers to a wish for another size: reason, status, width and height.
    sizes: Vec<(u16, u16, u16, u16)>,
    /// A message that makes xrdp drop the session.
    error: String,
    closed: bool,
    /// How long it takes over a frame.
    pause: Duration,
}

/// The xrdp side (RFB 3.3, the messages of its VNC library), which reads every message strictly.
struct Xrdp {
    to: Arc<Mutex<UnixStream>>,
    seen: Arc<Mutex<Seen>>,
    reader: Option<thread::JoinHandle<()>>,
}
impl Xrdp {
    fn connect(path: &str) -> Res<Xrdp> {
        let mut from = UnixStream::connect(path)?;
        from.set_read_timeout(Some(Duration::from_secs(25)))?;
        let mut to = from.try_clone()?;
        assert_eq!(take(&mut from, 12)?, b"RFB 003.003\n");
        to.write_all(b"RFB 003.003\n")?;
        assert_eq!(take(&mut from, 4)?, [0, 0, 0, 1]);
        to.write_all(&[1])?;
        let size = take(&mut from, 4)?;
        let size = (u16_at(&size, 0), u16_at(&size, 2));
        take(&mut from, 16)?;
        let name = u32_at(&take(&mut from, 4)?, 0);
        take(&mut from, name as usize)?;
        let encodings = wire![0i32, 1i32, -239i32, -223i32, -308i32];
        let first = [
            &[0; 4][..],
            &PIXELS,
            &wire![2u8, 0u8, 5u16],
            &encodings,
            &request(size.0, size.1),
        ];
        to.write_all(&first.concat())?;
        let seen = Arc::new(Mutex::new(Seen {
            size,
            ..Seen::default()
        }));
        let to = Arc::new(Mutex::new(to));
        let (own, answers) = (seen.clone(), to.clone());
        let reader = thread::spawn(move || {
            if let Err(e) = Xrdp::read(&mut from, &own, &answers) {
                let mut own = lock(&own);
                match e.kind() {
                    ErrorKind::InvalidData => own.error = e.to_string(),
                    _ => own.closed = true,
                }
            }
        });
        Ok(Xrdp {
            to,
            seen,
            reader: Some(reader),
        })
    }
    fn read(
        from: &mut UnixStream,
        seen: &Mutex<Seen>,
        to: &Mutex<UnixStream>,
    ) -> std::io::Result<()> {
        let bad = |what: String| Err(std::io::Error::new(ErrorKind::InvalidData, what));
        loop {
            let head = take(from, 4)?;
            if head[0] != 0 {
                return bad(format!("server message type {}", head[0]));
            }
            for _ in 0..u16_at(&head, 2) {
                let rect = take(from, 12)?;
                let [x, y, w, h] = [0, 2, 4, 6].map(|at| u16_at(&rect, at));
                let kind = u32_at(&rect, 8) as i32;
                if kind == -308 {
                    let screens = take(from, 4)?[0];
                    take(from, 16 * usize::from(screens))?;
                    let mut seen = lock(seen);
                    seen.size = (w, h);
                    seen.sizes.push((x, y, w, h));
                    continue;
                }
                if kind == -223 {
                    lock(seen).size = (w, h);
                    continue;
                }
                let (width, height) = lock(seen).size;
                if x + w > width || y + h > height || w == 0 || h == 0 {
                    return bad(format!("rect {x},{y} {w}x{h} outside {width}x{height}"));
                }
                let area = usize::from(w) * usize::from(h);
                let size = match kind {
                    0 => area * 4,
                    1 => 4,
                    -239 => area * 4 + usize::from(w).div_ceil(8) * usize::from(h),
                    other => return bad(format!("encoding {other}")),
                };
                take(from, size)?;
            }
            let (pause, size) = {
                let mut seen = lock(seen);
                seen.frames.push(Instant::now());
                (seen.pause, seen.size)
            };
            thread::sleep(pause);
            lock(to).write_all(&request(size.0, size.1))?;
        }
    }
    /// Sends whole messages in writes of `piece` bytes.
    fn send(&self, data: &[u8], piece: usize) -> Check {
        let mut to = lock(&self.to);
        for part in data.chunks(piece) {
            to.write_all(part)?;
            if part.len() < data.len() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(())
    }
    fn resize(&self, w: u16, h: u16) -> Check {
        let ask = [
            wire![251u8, 0u8, w, h, 1u8, 0u8],
            wire![1u32, 0u16, 0u16, w, h, 0u32],
        ];
        self.send(&ask.concat(), 99)
    }
    fn seen(&self) -> Seen {
        lock(&self.seen).clone()
    }
    fn frames(&self) -> usize {
        lock(&self.seen).frames.len()
    }
    fn more_frames(&self, count: usize) -> Check {
        let from = self.frames();
        until("more frames", || self.frames() >= from + count)
    }
    fn close(&mut self) {
        lock(&self.to).shutdown(Shutdown::Both).ok();
        self.reader.take().map(thread::JoinHandle::join);
    }
}
impl Drop for Xrdp {
    fn drop(&mut self) {
        self.close();
    }
}

/// A desktop and a wayvnc for one session of the bridge.
struct Live {
    desktop: Desktop,
    wayvnc: Arc<Mutex<Wayvnc>>,
    log: Vec<String>,
}
impl Live {
    fn new(version: &'static str) -> Live {
        let desktop = Desktop::new();
        let wayvnc = Arc::new(Mutex::new(Wayvnc::default()));
        let (own, state) = (wayvnc.clone(), desktop.state());
        desktop.stage.program("wayvnc", move |call, _| {
            if call.args == ["--version"] {
                return (0, format!("wayvnc: {version}\n"));
            }
            let size = || {
                let (w, h) = lock(&state).size;
                (w as u16, h as u16)
            };
            (serve(&call.args, &own, size).unwrap_or(0), String::new())
        });
        Live {
            desktop,
            wayvnc,
            log: vec![],
        }
    }
    /// One RDP session: `script` drives it while it lasts.
    fn session(
        &mut self,
        more: Value,
        script: impl FnOnce(&Live, &Xrdp, &Bridge) -> Check,
    ) -> Res<Seen> {
        let stage = &self.desktop.stage;
        let front = stage.at("rfb.sock");
        let mut settings = json!({
            "keep_virtual_output": true, "vnc_sock": stage.at("w.sock"), "listen": front,
            "wayvnc_argv": [stage.at("bin/wayvnc")], "scale_dpi_hint": false, "output_scale": true,
            "virtual_attach": "below-center", "virtual_initial_mode": "1280x720", "virtual_workspace": "",
        });
        settings
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let mut bridge = self.desktop.bridge(&self.desktop.settings(settings), &[]);
        // Its path is there before it accepts.
        let ran = until("the bridge listens", || bridge.logged("listening on")).and_then(|()| {
            let mut xrdp = Xrdp::connect(front.to_str().unwrap())?;
            let ran = script(self, &xrdp, &bridge);
            xrdp.close();
            ran.and_then(|()| until("the detach", || bridge.logged("client detached")))?;
            Ok(xrdp.seen())
        });
        let code = bridge.stop();
        self.log = bridge.log();
        let seen = ran.map_err(|e| format!("{e}\n{}", self.log.join("\n")))?;
        assert_eq!((code, front.exists()), (Some(0), false));
        Ok(seen)
    }
    fn logged(&self, text: &str) -> bool {
        self.log.iter().any(|line| line.contains(text))
    }
    fn starts(&self) -> usize {
        lock(&self.wayvnc).args.len()
    }
    fn input(&self) -> Vec<u8> {
        lock(&self.wayvnc)
            .input
            .first()
            .cloned()
            .unwrap_or_default()
    }
    /// Waits for the remote output to have this place, as (width, height, scale, x, y).
    fn placed(&self, at: (u32, u32, f64, i64, i64)) -> Check {
        until(&format!("the output at {at:?}"), || {
            self.desktop.remote().is_some_and(|m| place(&m) == at)
        })
    }
    fn hz(&self) -> f64 {
        self.desktop
            .remote()
            .map_or(0.0, |m| m["refreshRate"].as_f64().unwrap())
    }
}
fn place(m: &Value) -> Place {
    let int = |key: &str| m[key].as_i64().unwrap();
    (
        int("width") as u32,
        int("height") as u32,
        m["scale"].as_f64().unwrap(),
        int("x"),
        int("y"),
    )
}
const PORTRAIT: (u32, u32, f64, i64, i64) = (1100, 2080, 2.5, 740, 1080);
const LANDSCAPE: (u32, u32, f64, i64, i64) = (2080, 1100, 2.5, (1920 - 832) / 2, 1080);

/// The cursor's moves while the client sent `events`, and after it left with the cursor at `end`.
fn hand_back(events: Vec<u8>, end: (i64, i64)) -> Res<[Vec<(i64, i64, String)>; 2]> {
    let mut live = Live::new(NEW);
    let mut during = vec![];
    live.session(json!({}), |live, xrdp, _| {
        xrdp.send(&events, 99)?;
        until("the events reach wayvnc", || live.input() == events)?;
        let mut state = live.desktop.now();
        during = state.warps.clone();
        state.cursor = end;
        Ok(())
    })?;
    let after = live.desktop.now().warps.clone();
    Ok([during, after])
}

/// How long frames stopped around `cause`.
const SLOW: Duration = Duration::from_secs(1);
fn longest_gap(cause: impl FnOnce(&Live, &Xrdp, &Bridge) -> Check) -> Res<Duration> {
    let mut from = 0;
    let seen = Live::new(NEW).session(json!({}), |live, xrdp, bridge| {
        xrdp.more_frames(3)?;
        from = xrdp.frames();
        cause(live, xrdp, bridge)?;
        until("frames after it", || xrdp.frames() > from + 3)
    })?;
    assert_eq!(seen.error, "");
    let gaps = seen.frames[from - 1..]
        .windows(2)
        .map(|two| two[1] - two[0]);
    Ok(gaps.max().unwrap())
}

/// An output's size, scale and position.
type Place = (u32, u32, f64, i64, i64);
/// A session whose output a config reload displaced: where it was 1.5 s later, and what the bridge then set.
fn after_reload(event: bool) -> Res<(Live, Seen, Place, Vec<String>)> {
    let mut live = Live::new(NEW);
    live.desktop.open_events();
    let (mut at, mut set) = ((0, 0, 0.0, 0, 0), vec![]);
    let more = json!({"reapply_delay_seconds": 0.05, "virtual_workspace": "remote"});
    let seen = live.session(more, |live, xrdp, bridge| {
        xrdp.resize(1100, 2080)?;
        live.placed(PORTRAIT)?;
        until("the bridge hears events", || {
            !lock(&live.desktop.listeners).is_empty() && bridge.logged("now 1100x2080")
        })?;
        live.desktop.reload_config();
        let before = live.desktop.now().evals.len();
        if event {
            live.desktop.event("configreloaded>>");
        }
        thread::sleep(Duration::from_millis(1500));
        at = place(&live.desktop.remote().unwrap());
        set = live.desktop.now().evals[before..].to_vec();
        xrdp.more_frames(3)
    })?;
    Ok((live, seen, at, set))
}

/// A client slower than the display, then a fast one: the refresh for each, and the frames it got.
fn paced(more: Value) -> Res<(Live, [f64; 2], Value)> {
    let mut live = Live::new(NEW);
    let fixed = more["refresh_pacing"] == "fixed";
    let (mut hz, mut stats) = ([0.0; 2], Value::Null);
    let seen = live.session(more, |live, xrdp, _| {
        lock(&xrdp.seen).pause = Duration::from_millis(90); // about 10 frames a second, a phone over its link
        until("90 Hz at first", || live.hz() == 90.0)?;
        let rate = |over: &mut dyn FnMut() -> Check| -> Res<f64> {
            let (began, frames) = (Instant::now(), xrdp.frames());
            over()?;
            Ok((xrdp.frames() - frames) as f64 / began.elapsed().as_secs_f64())
        };
        // The bridge measures in windows of 2 s, needs three slow ones and keeps changes 4 s apart.
        let slow = rate(&mut || match fixed {
            true => {
                thread::sleep(Duration::from_secs(9));
                Ok(())
            }
            false => until("30 Hz for a slow client", || live.hz() == 30.0),
        })?;
        hz[0] = live.hz();
        let after = rate(&mut || {
            thread::sleep(Duration::from_millis(1200));
            Ok(())
        })?;
        assert!(
            after > 0.7 * slow,
            "pacing cost the client frames: {slow} to {after} a second"
        );
        lock(&xrdp.seen).pause = Duration::ZERO;
        if !fixed {
            until("90 Hz again for a fast client", || live.hz() == 90.0)?;
        }
        hz[1] = live.hz();
        stats = live.desktop.stage.json("mios-rdp/stats.json");
        Ok(())
    })?;
    assert_eq!(seen.error, "");
    Ok((live, hz, stats))
}

/// The display service as the native RDP server runs it.
fn native(mode: &str) -> (Desktop, Service) {
    let desktop = Desktop::new();
    let service = desktop.service(json!({
        "mode": mode, "virtual_attach": "below-center", "virtual_workspace": "remote",
        "virtual_initial_mode": "1280x720", "target_hz": 90, "min_hz": 30, "refresh_pacing": "adaptive",
        "output_scale": true, "virtual_scale": "auto", "hints_dir": desktop.stage.at(""),
        "reapply_delay_seconds": 0.01,
    }));
    (desktop, service)
}
/// A native session of a phone held upright.
fn phone() -> Res<(Desktop, Service)> {
    let (desktop, mut service) = native("virtual");
    service.sized("attach", 1100, 2080)?;
    Ok((desktop, service))
}

/// The rate and pacing the service follows with these settings, and what it says of them.
fn rates(more: Value) -> Res<((i64, String), Vec<String>)> {
    let desktop = Desktop::new();
    let mut service = desktop.service(more);
    let hello = service.call("hello", json!({}))?;
    let follows = (
        hello["target_hz"].as_i64().unwrap(),
        hello["pacing"].as_str().unwrap().into(),
    );
    Ok((follows, service.complaints("[remote.rdp]")))
}
fn at(answer: &Value) -> (i64, i64) {
    (answer["x"].as_i64().unwrap(), answer["y"].as_i64().unwrap())
}

/// The Hyprland that mios-rdp and the bridge take of those running, which must be the same.
fn taken(desktop: &Desktop) -> Res<Option<String>> {
    let script = "eval \"$(sed -n '/^_live_instance()/,/^}/p' \"$1\")\"; _live_instance \"$2\"";
    let rdp = repo().join("usr/libexec/mios/mios-rdp");
    let said = run("bash").args([
        "-c".as_ref(),
        script.as_ref(),
        "x".as_ref(),
        rdp.as_os_str(),
    ]);
    let found = said
        .args([desktop.stage.at("")])
        .limit(10)
        .done()?
        .out
        .trim()
        .to_string();
    let before = desktop.stage.calls("hyprctl").len();
    let mut service = desktop.service(json!({}));
    let answer = service.call("attach", json!({"width": 1280, "height": 720}))?;
    let used = desktop.used(before);
    service.bridge.stop();
    if answer["ok"] == false {
        assert_eq!(
            (answer["error"].as_str(), used.len()),
            (Some("no live Hyprland session"), 0)
        );
        assert_eq!(found, "");
        return Ok(None);
    }
    let (name, display) = found.split_once(' ').ok_or("mios-rdp found no session")?;
    assert_eq!(used, BTreeSet::from([(name.into(), display.into())]));
    Ok(Some(found))
}

pub const CASES: &[Case] = &[
    (
        "input reaches wayvnc as it was sent, also in pieces",
        || {
            let sent = [
                key(1),
                key(0),
                pointer(0, 10, 10),
                pointer(1, 10, 10),
                pointer(0, 11, 11),
                pointer(0, 50, 60),
            ]
            .concat();
            let seen = Live::new(NEW).session(json!({}), |live, xrdp, _| {
                xrdp.send(&sent, 99)?;
                until("the input", || live.input() == sent)?;
                xrdp.send(&sent, 3)?;
                until("the input in pieces", || live.input() == sent.repeat(2))
            })?;
            assert_eq!(seen.error, "");
            Ok(())
        },
    ),
    ("an unknown client message ends the session", || {
        let mut live = Live::new(NEW);
        live.session(json!({}), |live, xrdp, _| {
            xrdp.more_frames(2)?;
            xrdp.send(&key(1), 99)?;
            until("the key", || live.input() == key(1))?;
            // One byte further on this would read as a key.
            xrdp.send(&[vec![0x7F, 4, 0, 0, 0, 0, 0, 0x61], key(0)].concat(), 99)?;
            until("the end of the session", || xrdp.seen().closed)
        })?;
        assert_eq!(live.input(), key(1));
        assert!(live.logged("unknown client message type 127"));
        Ok(())
    }),
    ("the cursor goes back once, when the client leaves", || {
        let clicks = [1, 0, 0, 1, 0, 0, 0].map(|b| pointer(b, 100, 100)).concat();
        let back = vec![(900, 500, "HDMI-A-1".to_string())];
        assert_eq!(hand_back(clicks, (900, 1300))?, [vec![], back]);
        Ok(())
    }),
    (
        "the cursor stays if the person here moved it or the client never did",
        || {
            let click = [pointer(1, 1, 1), pointer(0, 1, 1)].concat();
            assert_eq!(hand_back(click, (10, 10))?, [vec![], vec![]]);
            assert_eq!(
                hand_back([key(1), key(0)].concat(), (900, 1300))?,
                [vec![], vec![]]
            );
            Ok(())
        },
    ),
    ("frames go on while hyprctl is slow", || {
        let gap = longest_gap(|live, xrdp, bridge| {
            let before = live.desktop.stage.calls("hyprctl").len();
            live.desktop.now().delay = SLOW;
            xrdp.resize(1100, 2080)?;
            until("five slow calls", || {
                live.desktop.stage.calls("hyprctl").len() >= before + 5
            })?;
            live.desktop.now().delay = Duration::ZERO;
            until("the new size", || bridge.logged("now 1100x2080"))
        })?;
        assert!(gap < SLOW * 2 / 5, "frames stopped for {gap:?}");
        Ok(())
    }),
    ("a stop of the frames would show", || {
        let gap = longest_gap(|live, _, _| {
            lock(&live.wayvnc).stall = Some(SLOW);
            until("the stop", || lock(&live.wayvnc).stall.is_none())
        })?;
        assert!(gap > SLOW * 4 / 5, "only {gap:?}");
        Ok(())
    }),
    (
        "resizing and turning keep the connection, at 90 Hz and off the primary output",
        || {
            let mut live = Live::new(NEW);
            let seen = live.session(json!({}), |live, xrdp, _| {
                xrdp.more_frames(3)?;
                assert_eq!(
                    live.desktop.remote().unwrap()["y"],
                    1080,
                    "not below the primary from the start"
                );
                for (size, place) in [((1100, 2080), PORTRAIT), ((2080, 1100), LANDSCAPE)] {
                    xrdp.resize(size.0, size.1)?;
                    until("the client's new size", || xrdp.seen().size == size)?;
                    live.placed(place)?;
                    xrdp.more_frames(3)?;
                }
                assert!(!xrdp.seen().closed);
                Ok(())
            })?;
            assert_eq!((seen.error.as_str(), live.starts()), ("", 1));
            for answer in [(1, 0, 1100, 2080), (1, 0, 2080, 1100)] {
                assert!(seen.sizes.contains(&answer), "{:?}", seen.sizes);
            }
            assert_eq!(live.desktop.primary()["x"], 0);
            let evals = live.desktop.now().evals.clone();
            assert!(!evals.iter().any(|e| e.contains("HDMI-A-1")), "{evals:?}");
            let mut rules = evals
                .iter()
                .filter(|e| e.contains("hl.monitor("))
                .peekable();
            assert!(
                rules.peek().is_some() && rules.all(|e| e.contains("@90")),
                "{evals:?}"
            );
            Ok(())
        },
    ),
    (
        "a wayvnc that cannot take a scaled output gets scale 1",
        || {
            let mut live = Live::new("0.9.1");
            live.session(json!({}), |_, xrdp, bridge| {
                xrdp.more_frames(2)?;
                xrdp.resize(1100, 2080)?;
                until("the new size", || {
                    xrdp.seen().size == (1100, 2080) && bridge.logged("now 1100x2080")
                })
            })?;
            let remote = live.desktop.remote().unwrap();
            assert_eq!(place(&remote), (1100, 2080, 1.0, (1920 - 1100) / 2, 1080));
            assert!(live.logged("exits on a scaled output"));
            Ok(())
        },
    ),
    (
        "a wayvnc that dies within a frame is started again unseen",
        || {
            let mut live = Live::new(NEW);
            let seen = live.session(json!({"render_cursor": false}), |live, xrdp, _| {
                xrdp.resize(1100, 2080)?;
                live.placed(PORTRAIT)?;
                xrdp.more_frames(3)?;
                lock(&live.wayvnc).crash = true;
                until("another wayvnc", || live.starts() == 2)?;
                xrdp.more_frames(5)?;
                assert!(!xrdp.seen().closed);
                Ok(())
            })?;
            assert_eq!(
                (seen.error.as_str(), seen.size, live.starts()),
                ("", (1100, 2080), 2)
            );
            assert_eq!(
                lock(&live.wayvnc).encodings[1],
                [0, 1, -239, -223, -308],
                "xrdp's own wish again"
            );
            assert!(live.logged("wayvnc restarted"));
            Ok(())
        },
    ),
    ("without restarts a dead wayvnc ends the session", || {
        let mut live = Live::new(NEW);
        live.session(json!({"wayvnc_restarts": 0}), |live, xrdp, _| {
            xrdp.more_frames(3)?;
            lock(&live.wayvnc).crash = true;
            until("the end of the session", || xrdp.seen().closed)
        })?;
        assert_eq!(live.starts(), 1);
        assert!(live.logged("ending the session"));
        Ok(())
    }),
    (
        "a scaled output has the pointer drawn into its frames, unless that is off",
        || {
            for (more, drawn, wish) in [
                (json!({}), true, &[0, 1, -223, -308][..]),
                (
                    json!({"render_cursor": false}),
                    false,
                    &[0, 1, -239, -223, -308],
                ),
            ] {
                let mut live = Live::new(NEW);
                live.session(more, |live, xrdp, _| {
                    xrdp.more_frames(3)?;
                    until("its encodings", || {
                        !lock(&live.wayvnc).encodings[0].is_empty()
                    })
                })?;
                let wayvnc = lock(&live.wayvnc);
                assert_eq!(wayvnc.args[0].iter().any(|a| a == "--render-cursor"), drawn);
                assert_eq!(wayvnc.encodings[0], wish);
                assert!(!drawn || live.logged("pointer drawn into the frames"));
            }
            Ok(())
        },
    ),
    (
        "after a config reload the remote output goes back to its place",
        || {
            let (live, seen, at, set) = after_reload(true)?;
            assert_eq!(
                (at, seen.size, seen.error.as_str()),
                (PORTRAIT, (1100, 2080), "")
            );
            let mut log = live.log.iter();
            let said = log.any(|l| {
                l.contains("Hyprland config reloaded") && l.contains("re-applied 1100x2080")
            });
            assert!(said, "{:?}", live.log);
            assert!(
                set.iter()
                    .any(|e| e.contains("hl.workspace_rule({workspace = \"name:remote\"")),
                "{set:?}"
            );
            assert!(!live
                .desktop
                .now()
                .evals
                .iter()
                .any(|e| e.contains("HDMI-A-1")));
            Ok(())
        },
    ),
    ("without the reload's event it stays displaced", || {
        let (_, _, at, set) = after_reload(false)?;
        assert_eq!((at, set), ((1920, 1080, 1.0, 1920, 0), vec![]));
        Ok(())
    }),
    (
        "a slow client lowers the refresh and a fast one raises it again",
        || {
            let (live, hz, stats) = paced(json!({"target_hz": 90}))?;
            assert_eq!(
                (hz, &stats["pacing"], &stats["target_hz"]),
                ([30.0, 90.0], &json!("adaptive"), &json!(90))
            );
            assert!(
                [json!(30), json!(90)].contains(&stats["output_hz"]),
                "{stats}"
            );
            let down =
                |l: &String| l.contains("pacing: the client takes") && l.contains("90 -> 30 Hz");
            assert!(live.log.iter().any(down), "{:?}", live.log);
            assert!(live.logged("pacing: the client keeps up"), "{:?}", live.log);
            Ok(())
        },
    ),
    ("fixed pacing keeps the refresh", || {
        let (live, hz, stats) = paced(json!({"target_hz": 90, "refresh_pacing": "fixed"}))?;
        assert_eq!((hz, &stats["pacing"]), ([90.0, 90.0], &json!("fixed")));
        assert!(!live.logged("pacing:"), "{:?}", live.log);
        Ok(())
    }),
    (
        "the native server's phone gets a scaled output below the primary",
        || {
            let (desktop, mut service) = native("virtual");
            let before = desktop.primary();
            let r = service.sized("attach", 1100, 2080)?;
            // Centred: 1100 pixels at 2.5 are 440 wide.
            assert_eq!(
                (&r["output"], place(&r), &r["hz"]),
                (&json!(REMOTE), PORTRAIT, &json!(90))
            );
            let r = service.sized("layout", 2080, 1100)?;
            assert_eq!(place(&r), LANDSCAPE);
            assert_eq!(desktop.primary(), before);
            let r = service.sized("layout", 1101, 2079)?;
            assert_eq!(
                (&r["width"], &r["height"]),
                (&json!(1100), &json!(2078)),
                "sizes are even"
            );
            Ok(())
        },
    ),
    (
        "the display service refuses a layout without a client and an unknown request",
        || {
            let (desktop, mut service) = native("virtual");
            assert_eq!(
                service.call("layout", json!({"width": 800, "height": 600}))?["ok"],
                false
            );
            assert_eq!(service.call("format_disk", json!({}))?["ok"], false);
            assert_eq!(desktop.remote(), None);
            Ok(())
        },
    ),
    (
        "an input device of the client goes to the remote output only",
        || {
            let (desktop, mut service) = phone()?;
            let r = service.call("device_rule", json!({"name": "x\", output = \"HDMI-A-1"}))?;
            assert_eq!(
                (&r["ok"], desktop.now().devices.len()),
                (&json!(false), 0),
                "a rule was slipped in"
            );
            let r = service.call("device_rule", json!({"name": "mios-remote-touch"}))?;
            assert_eq!(r, json!({"ok": true, "applied": true}));
            assert_eq!(
                desktop.now().devices,
                [("mios-remote-touch".into(), REMOTE.into())].into()
            );
            Ok(())
        },
    ),
    (
        "the native server's pace changes the remote refresh only",
        || {
            let (desktop, mut service) = phone()?;
            let mut hz = Value::Null;
            for _ in 0..4 {
                hz = service.call("pace", json!({"fps": 11.0}))?["hz"].clone();
            }
            assert_eq!(
                (hz, &desktop.remote().unwrap()["refreshRate"]),
                (json!(30), &json!(30.0))
            );
            assert_eq!(desktop.primary()["refreshRate"], 144.0);
            thread::sleep(Duration::from_millis(4100)); // two changes are at least 4 s apart
            assert_eq!(service.call("pace", json!({"fps": 88.0}))?["hz"], 90);
            Ok(())
        },
    ),
    (
        "a wished refresh stays between the least and the target",
        || {
            let (_desktop, mut service) = phone()?;
            for (wish, given) in [(5, 30), (500, 90)] {
                assert_eq!(service.call("refresh", json!({"hz": wish}))?["hz"], given);
            }
            Ok(())
        },
    ),
    (
        "a detach gives back a cursor left on the phone, and removes the output",
        || {
            for (cursor, back) in [
                ((900, 1500), vec![(900, 500, "HDMI-A-1".into())]),
                ((900, 500), vec![]),
            ] {
                let (desktop, mut service) = phone()?;
                desktop.now().cursor = cursor;
                service.call("detach", json!({}))?;
                // The cursor comes first, so it is decided by then.
                until("the output is gone", || desktop.remote().is_none())?;
                assert_eq!(desktop.now().warps, back);
            }
            Ok(())
        },
    ),
    ("a mirrored screen keeps its size", || {
        let (desktop, mut service) = native("mirror");
        let r = service.sized("attach", 800, 600)?;
        assert_eq!(
            (&r["output"], &r["width"], &r["height"]),
            (&json!("HDMI-A-1"), &json!(1920), &json!(1080))
        );
        let r = service.call("layout", json!({"width": 640, "height": 480}))?;
        assert_eq!((&r["width"], &r["height"]), (&json!(1920), &json!(1080)));
        assert!(!desktop.now().evals.iter().any(|e| e.contains("hl.monitor")));
        Ok(())
    }),
    (
        "the display service answers hello and leaves with its input",
        hello_without_a_desktop,
    ),
    (
        "a refresh setting that cannot be followed is named once",
        || {
            for bad in [json!(0), json!(-5), json!(1000), json!("fast"), Value::Null] {
                let (follows, said) = rates(json!({"target_hz": bad}))?;
                assert_eq!(
                    (follows, said.len()),
                    ((90, "adaptive".into()), 1),
                    "{bad}: {said:?}"
                );
                has(&said[0], &["invalid [remote.rdp].target_hz", "using 90"])?;
                if !bad.is_null() {
                    has(&said[0], &[bad.to_string().trim_matches('"')])?;
                }
            }
            let (follows, mut said) = rates(json!({"refresh_pacing": "turbo", "min_hz": "x"}))?;
            said.sort_by_key(|line| line.contains("unknown"));
            assert_eq!(
                (follows, said.len()),
                ((90, "adaptive".into()), 2),
                "{said:?}"
            );
            has(
                &said[0],
                &["invalid [remote.rdp].min_hz ", "x", "; using 30"],
            )?;
            has(
                &said[1],
                &[
                    "unknown [remote.rdp].refresh_pacing ",
                    "turbo",
                    "; using adaptive",
                ],
            )?;
            let (_, said) = rates(json!({"min_hz": 0}))?;
            assert_eq!(said.len(), 1, "{said:?}");
            has(&said[0], &["invalid [remote.rdp].min_hz 0; using 30"])
        },
    ),
    ("good or absent refresh settings raise no complaint", || {
        assert_eq!(rates(json!({}))?, ((90, "adaptive".into()), vec![]));
        let own = json!({"target_hz": 75, "refresh_pacing": "Fixed", "min_hz": 45});
        assert_eq!(rates(own)?, ((75, "fixed".into()), vec![]));
        Ok(())
    }),
    ("a primary output that is not there is named once", || {
        for (primary, said) in [
            (
                "DP-9",
                Some("DP-9 is not an enabled local output; attaching below HDMI-A-1"),
            ),
            ("HDMI-A-1", None),
        ] {
            let desktop = Desktop::new();
            let mut service = desktop.service(json!({"primary_output": primary}));
            for op in ["attach", "layout"] {
                assert_eq!(at(&service.sized(op, 1100, 2080)?), (740, 1080));
            }
            let log = service.complaints("enabled local output");
            assert_eq!(log.len(), usize::from(said.is_some()), "{log:?}");
            has(&log.join(""), &[said.unwrap_or("")])?;
        }
        Ok(())
    }),
    (
        "without any local output the remote one is at the origin",
        || {
            let desktop = Desktop::new();
            desktop.now().monitors[0]["disabled"] = true.into();
            let mut service = desktop.service(json!({}));
            assert_eq!(at(&service.sized("attach", 1100, 2080)?), (0, 0));
            desktop.now().monitors.retain(|m| m["name"] == REMOTE);
            assert_eq!(at(&service.sized("layout", 1100, 2080)?), (0, 0));
            let log = service.complaints("enabled local output");
            assert_eq!(log.len(), 1, "{log:?}");
            has(&log[0], &["no enabled local output"])
        },
    ),
    (
        "the bridge places a phone as mios-gen display-scale does",
        || {
            let ask = [
                "display-scale",
                "--width",
                "1100",
                "--height",
                "2080",
                "--dpi",
                "568",
                "--remote",
            ];
            let gen = || crate::support::native("mios-gen");
            let policy = gen()
                .env("MIOS_ROOT", repo())
                .args(ask)
                .args(["--attach-below", "0,0,1920,1080", "--format", "json"])
                .ok()?;
            let policy: Value = from_str(&policy)?;
            let desktop = Desktop::new();
            // The real policy, from this checkout.
            let gen = stand_in(
            &desktop.stage.at("real"),
            "mios-gen",
            &format!(
                "#!/bin/bash\nexport MIOS_ROOT={0}\nexec bash {0}/tools/lib/native.sh mios-gen \"$@\"\n",
                repo().display()
            ),
        );
            let mut service = desktop.service(json!({"display_scale_cmd": gen}));
            service.sized("attach", 1100, 2080)?;
            let r = service.call("layout", json!({"width": 1100, "height": 2080, "dpi": 568}))?;
            assert_eq!(at(&r), at(&policy["position"]));
            assert_eq!(r["scale"].as_f64(), policy["scale"].as_f64());
            assert_eq!(service.complaints("legacy"), [""; 0]);
            Ok(())
        },
    ),
    (
        "the person's session wins over a newer Hyprland in a window",
        || {
            let mut desktop = Desktop::without_session();
            desktop.instance("session", "wayland-1", false, 3600);
            desktop.instance("nested", "wayland-2", true, 1);
            assert_eq!(taken(&desktop)?.as_deref(), Some("session wayland-1"));
            Ok(())
        },
    ),
    (
        "of two sessions the newest wins, and a window alone is refused",
        || {
            let mut desktop = Desktop::without_session();
            desktop.instance("old", "wayland-1", false, 3600);
            desktop.instance("new", "wayland-2", false, 1);
            assert_eq!(taken(&desktop)?.as_deref(), Some("new wayland-2"));
            let mut desktop = Desktop::without_session();
            desktop.instance("nested", "wayland-3", true, 1);
            assert_eq!(taken(&desktop)?, None);
            Ok(())
        },
    ),
];

/// Against the running Hyprland, with a throwaway output far from the layout that is always removed. Making and removing an output moves the cursor, so run it only when the person at the screen agrees.
#[test]
#[ignore = "makes an output in the running Hyprland: cargo test -p mios-tests -- --ignored real_hyprland"]
fn rdp_output_goes_back_to_its_place_in_the_real_hyprland() {
    const NAME: &str = "HEADLESS-MIOS-SCALETEST";
    let sibling = format!("{NAME}-2"); // its arrival makes the bridge look at its own output again
    let ctl = |args: &[&str]| {
        let out = Command::new("hyprctl").args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let all = || from_str::<Vec<Value>>(&ctl(&["-j", "monitors", "all"])).unwrap();
    let own = || all().into_iter().find(|m| m["name"] == NAME);
    let others = || {
        let rest = all()
            .into_iter()
            .filter(|m| !m["name"].as_str().unwrap().starts_with(NAME));
        let mut rest: Vec<_> = rest
            .map(|m| format!("{} {:?} {}", m["name"], place(&m), m["transform"]))
            .collect();
        rest.sort();
        rest
    };
    let put = |name: &str, at: &str| {
        let rule = format!(
            "hl.monitor({{output = \"{name}\", mode = \"1280x720\", position = \"{at}\", scale = 1.000000, transform = 0}})"
        );
        ctl(&["eval", &rule]);
    };
    let (before, desktop) = (others(), Desktop::without_session());
    assert!(own().is_none(), "an earlier test output is still there");
    let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let (runtime, display) = (var("XDG_RUNTIME_DIR"), var("WAYLAND_DISPLAY"));
    for name in ["hypr", &display] {
        std::os::unix::fs::symlink(format!("{runtime}/{name}"), desktop.stage.at(name)).unwrap();
    }
    let settings = desktop.settings(json!({
        "virtual_output": NAME, "virtual_attach": "20000x20000", "virtual_workspace": "",
        "virtual_initial_mode": "1280x720",
    }));
    write(&desktop.stage.at("real.json"), &settings.to_string());
    let mut command = Command::new("bash");
    command.arg(repo().join("tools/lib/miosd.sh")).args([
        "mios-rdp-rfb-bridge",
        "--display-service",
        "--config",
    ]);
    command.arg(desktop.stage.at("real.json"));
    let mut service = Service::new(Bridge::start(command));
    let at_home = || own().is_some_and(|m| place(&m) == (1100, 2080, 2.5, 20000, 20000));
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        service.sized("attach", 1100, 2080).unwrap();
        until("the test output", at_home).unwrap();
        put(NAME, "21000x20000"); // as a config reload does
        thread::sleep(Duration::from_millis(500));
        let moved = place(&own().unwrap());
        assert_eq!(
            (moved.0, moved.3),
            (1280, 21000),
            "the displacement did not happen"
        );
        put(&sibling, "25000x20000");
        ctl(&["output", "create", "headless", &sibling]);
        until("its old place", at_home).unwrap();
        let hz = own().unwrap()["refreshRate"].as_f64().unwrap();
        assert!((hz - 90.0).abs() < 0.5, "{hz}");
        thread::sleep(Duration::from_secs(2));
        let log = service.bridge.log();
        assert_eq!(
            log.iter().filter(|l| l.contains("re-applied")).count(),
            1,
            "{log:?}"
        );
    }));
    ctl(&["output", "remove", &sibling]);
    service.bridge.stop();
    ctl(&["output", "remove", NAME]);
    if let Err(why) = ran {
        std::panic::resume_unwind(why);
    }
    until("the test output is gone", || own().is_none()).unwrap();
    assert_eq!(others(), before, "the other outputs changed");
}
