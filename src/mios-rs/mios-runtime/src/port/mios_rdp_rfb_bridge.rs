// AI-hint: [remote.rdp] RFB bridge between xrdp (RFB 3.3) and wayvnc (RFB 3.8), and the owner of the remote Hyprland output: create, scale, place, pace, remove.
// AI-related: usr/libexec/mios/mios-rdp-rfb-bridge, usr/libexec/mios/mios-rdp, src/mios-rdp-server/crates/mios-rdp-server/src/display.rs, usr/share/mios/mios.toml [remote.rdp]
//! Two threads: the control thread owns the output policy and may block on hyprctl; the relay
//! thread moves RFB bytes and never does. `--display-service` runs the same policy for the native
//! server as JSON lines on stdin/stdout, without a relay.
use crate::support::{self, Json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, IntoRawFd, OwnedFd, RawFd},
        unix::{
            fs::{OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    process::{Child, Command},
    sync::{
        atomic::{AtomicI32, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-rdp-rfb-bridge", main)];

const BUF: usize = 1 << 18;
/// Unsent bytes at which the relay stops reading the other side.
const HIGH_WATER: usize = 1 << 16;
/// Largest client message held for framing (clipboard text is the only long one).
const MAX_MESSAGE: usize = 64 << 20;
const MAX_LINE: usize = 1 << 16;
const STATS_WINDOW: Duration = Duration::from_secs(2);
const V37: &[u8] = b"RFB 003.007\n";
const V38: &[u8] = b"RFB 003.008\n";
const SEC_NONE: u8 = 1;

const ENC_RAW: i32 = 0;
const ENC_COPYRECT: i32 = 1;
const ENC_CURSOR: i32 = -239;
const ENC_XCURSOR: i32 = -240;
const ENC_DESKTOP_SIZE: i32 = -223;
const ENC_EDS: i32 = -308;

type Size = (u16, u16);

/// "WxH", for sizes and positions.
fn by<T: std::fmt::Display>((a, b): (T, T)) -> String {
    format!("{a}x{b}")
}

fn seconds(count: f64) -> Duration {
    Duration::try_from_secs_f64(count.min(1e9)).unwrap_or_default()
}

macro_rules! log {
    ($($part:tt)*) => {{
        let _ = writeln!(io::stderr(), "[mios-rdp-bridge] {}", format_args!($($part)*));
    }};
}

/// Python's `:g`, for the magnitudes logged here.
fn g(value: f64) -> String {
    let lead = if value == 0.0 {
        0
    } else {
        value.abs().log10().floor() as i32
    };
    let text = format!("{value:.*}", (5 - lead).clamp(0, 12) as usize);
    match text.contains('.') {
        true => text.trim_end_matches('0').trim_end_matches('.').into(),
        false => text,
    }
}

/// The ready events of each (fd, wanted events); a negative fd is ignored.
fn wait(fds: &[(RawFd, i16)], timeout: Option<Duration>) -> Vec<i16> {
    let mut polled: Vec<_> = fds
        .iter()
        .map(|&(fd, events)| libc::pollfd {
            fd,
            events,
            revents: 0,
        })
        .collect();
    let ms = timeout.map_or(-1, |t| {
        t.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
    });
    // SAFETY: the pointer and length describe `polled`, which outlives the call.
    if unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, ms) } < 0 {
        return vec![0; fds.len()];
    }
    polled.iter().map(|p| p.revents).collect()
}

// ---------------------------------------------------------------- JSON values as Python reads them

fn text(value: &Json) -> String {
    match value {
        Json::Str(s) => s.clone(),
        Json::Bool(b) => if *b { "True" } else { "False" }.into(),
        Json::Null => "None".into(),
        other => other.dumps(false, true),
    }
}

fn num(value: &Json) -> Option<f64> {
    match value {
        Json::Int(n) => Some(*n as f64),
        Json::Float(n) => Some(*n),
        Json::Bool(b) => Some(f64::from(u8::from(*b))),
        Json::Str(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Str(s) => !s.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
        other => num(other) != Some(0.0),
    }
}

fn get_text(from: &Json, key: &str, default: &str) -> String {
    from.get(key).map_or_else(|| default.into(), text)
}

fn get_num(from: &Json, key: &str, default: f64) -> f64 {
    from.get(key).and_then(num).unwrap_or(default)
}

fn get_flag(from: &Json, key: &str, default: bool) -> bool {
    from.get(key).map_or(default, truthy)
}

fn get_int(from: &Json, key: &str) -> i64 {
    get_num(from, key, 0.0) as i64
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn argv(cfg: &Json) -> Vec<String> {
    match cfg.get("wayvnc_argv") {
        Some(Json::List(rows)) => rows.iter().map(text).collect(),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- scale policy

/// Largest scale <= target that Hyprland accepts for a mode: on its 1/120 grid, with a whole logical size.
fn valid_scale(w: i64, h: i64, target: f64) -> f64 {
    let top = (target * 120.0 + 1e-6).min(1e6) as i64;
    (120..=top)
        .rev()
        .find(|k| (w * 120) % k == 0 && (h * 120) % k == 0)
        .map_or(1.0, |k| k as f64 / 120.0)
}

/// The scale rule of [remote.rdp] alone, used when the display-scale policy is unavailable.
fn target_scale(cfg: &Json, w: i64, h: i64, dpi: Option<f64>) -> f64 {
    let raw = get_text(cfg, "virtual_scale", "auto");
    let raw = raw.trim().to_lowercase();
    if raw != "auto" {
        return valid_scale(w, h, raw.parse().unwrap_or(1.0f64).max(1.0));
    }
    let short = w.min(h) as f64;
    let aspect = w.max(h) as f64 / short.max(1.0);
    let small = get_num(cfg, "small_screen_scale", 2.0);
    let scale = if let Some(dpi) = dpi.filter(|_| get_flag(cfg, "scale_dpi_hint", true)) {
        if dpi >= 130.0 {
            dpi / get_num(cfg, "scale_reference_dpi", 120.0)
        } else {
            1.0
        }
    } else if h > w {
        small.max(short / get_num(cfg, "mobile_logical_width", 420.0))
    } else if aspect >= 1.85 && short <= get_num(cfg, "small_screen_px", 1300.0) {
        small.max(short / get_num(cfg, "mobile_logical_height", 420.0))
    } else if short < get_num(cfg, "small_screen_px", 900.0) {
        small
    } else if short >= 2160.0 {
        get_num(cfg, "uhd_scale", 2.0)
    } else {
        1.0
    };
    let min_short = get_num(cfg, "min_logical_short_px", 360.0);
    let fits = if min_short > 0.0 {
        short / min_short
    } else {
        f64::INFINITY
    };
    let scale = scale.min(fits).min(get_num(cfg, "max_scale", 3.0));
    valid_scale(w, h, scale.max(1.0))
}

/// Scale of the remote output from the [desktop.scaling] policy, and what the policy said about it.
fn policy_scale(cfg: &Json, w: i64, h: i64, dpi: Option<f64>, vout: &str) -> (f64, Json) {
    let program = get_text(cfg, "display_scale_cmd", "/usr/bin/mios-gen");
    let (width, height) = (w.to_string(), h.to_string());
    let hint = dpi.map(|d| (d.round_ties_even() as i64).to_string());
    let mut cmd = vec![&*program, "display-scale", "--width", &width];
    cmd.extend(["--height", &height, "--remote", "--output", vout]);
    cmd.extend(["--format", "json"]);
    if let Some(hint) = &hint {
        cmd.extend(["--dpi", hint]);
    }
    let done = support::run(&cmd, None, Some(Duration::from_secs(5)));
    let why = match done {
        Ok(done) if done.code == 0 => {
            let doc = Json::parse(&String::from_utf8_lossy(&done.stdout)).ok();
            let scale = doc.as_ref().and_then(|d| d.get("scale")).and_then(num);
            if let (Some(doc), Some(s)) = (doc, scale.filter(|s| (1.0..=10.0).contains(s))) {
                let v = valid_scale(w, h, s);
                if (v - s).abs() > 1e-6 {
                    let (s, v) = (g(s), g(v));
                    log!("policy scale {s} is not valid for {w}x{h}; using {v}");
                }
                return (v, doc);
            }
            "no usable scale in its answer".into()
        }
        Ok(done) if done.timed_out => "timed out".into(),
        Ok(done) => {
            let err = String::from_utf8_lossy(&done.stderr);
            match err.trim() {
                "" => format!("rc {}", done.code),
                err => err.chars().take(200).collect(),
            }
        }
        Err(_) => "not runnable".into(),
    };
    log!("display-scale policy unavailable ({why}); legacy [remote.rdp] scale");
    (
        target_scale(cfg, w, h, dpi),
        dict(vec![("source", Json::Str("legacy".into()))]),
    )
}

/// DPI xrdp logged for the attaching client ("... over N mm (D DPI)").
fn xrdp_dpi_hint(seconds_ago: u64) -> Option<f64> {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() - seconds_ago;
    let since = format!("--since=@{since}");
    let cmd = [
        "journalctl",
        "-q",
        "-o",
        "cat",
        "-u",
        "xrdp.service",
        &since,
        "-g",
        "monitor height is",
    ];
    let done = support::run(&cmd, None, Some(Duration::from_secs(3))).ok()?;
    let out = String::from_utf8_lossy(&done.stdout);
    last_dpi(&out).filter(|_| !done.timed_out)
}

fn last_dpi(journal: &str) -> Option<f64> {
    let dpi = regex::Regex::new(r"\((\d+) DPI\)").ok()?;
    let last: f64 = dpi.captures_iter(journal).last()?[1].parse().ok()?;
    (last > 0.0).then_some(last)
}

type Version = (u32, u32, u32);

fn parse_version(out: &str) -> Option<Version> {
    let re = regex::Regex::new(r"wayvnc:?\s+v?(\d+)\.(\d+)(?:\.(\d+))?").ok()?;
    let m = re.captures(out)?;
    let patch = m.get(3).map_or(Some(0), |p| p.as_str().parse().ok())?;
    Some((m[1].parse().ok()?, m[2].parse().ok()?, patch))
}

/// wayvnc before 0.10 exits when cursor capture fails, which Hyprland makes it do on a scaled output.
fn scaled_capture_ok(version: Option<Version>) -> bool {
    version.is_some_and(|v| v >= (0, 10, 0))
}

/// Whether wayvnc draws the pointer into the frames: its cursor capture never recovers on a scaled output.
fn overlay_cursor(cfg: &Json, argv: &[String], scaled_ok: bool) -> bool {
    if argv.iter().any(|a| a == "--render-cursor" || a == "-r") {
        return true;
    }
    let raw = get_text(cfg, "render_cursor", "auto");
    match raw.trim().to_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => return true,
        "false" | "no" | "off" | "0" => return false,
        "auto" => {}
        _ => log!("unknown [remote.rdp].render_cursor {raw:?}; using auto"),
    }
    get_text(cfg, "mode", "virtual") == "virtual"
        && get_flag(cfg, "output_scale", true)
        && scaled_ok
}

/// A refresh rate of [remote.rdp], or `default` when it is not in 1..=240.
fn rate(cfg: &Json, key: &str, default: i64) -> i64 {
    let Some(raw) = cfg.get(key) else {
        return default;
    };
    match num(raw).map(|n| n as i64) {
        Some(hz) if (1..=240).contains(&hz) => hz,
        _ => {
            let raw = raw.dumps(false, true);
            log!("invalid [remote.rdp].{key} {raw}; using {default}");
            default
        }
    }
}

fn target_hz(cfg: &Json) -> i64 {
    let legacy = cfg.get("target_hz").is_none() && cfg.get("max_fps").is_some();
    rate(cfg, if legacy { "max_fps" } else { "target_hz" }, 90)
}

fn is_adaptive(cfg: &Json) -> bool {
    let raw = get_text(cfg, "refresh_pacing", "adaptive");
    let kind = raw.trim().to_lowercase();
    if kind != "adaptive" && kind != "fixed" {
        log!("unknown [remote.rdp].refresh_pacing {raw:?}; using adaptive");
    }
    kind != "fixed"
}

/// Refresh of the remote output following what the client takes, so frames nobody receives are not
/// rendered. It stays at least HEADROOM times the delivered rate, and returns to the target at once
/// when the client keeps up; an idle screen changes nothing.
struct Pacer {
    target: i64,
    floor: i64,
    levels: BTreeSet<i64>,
    hz: i64,
    low: u32,
    changed: Option<Instant>,
}

impl Pacer {
    const LEVELS: [i64; 9] = [30, 45, 60, 75, 90, 120, 144, 165, 240];
    const UP: f64 = 0.75;
    const DOWN: f64 = 0.5;
    const HEADROOM: f64 = 2.0;
    const IDLE: f64 = 2.0;
    const DOWN_WINDOWS: u32 = 3;
    const DWELL: Duration = Duration::from_secs(4);

    fn new(target: i64, floor: i64) -> Self {
        let floor = floor.min(target).max(1);
        let between = Self::LEVELS
            .into_iter()
            .filter(|lv| floor < *lv && *lv < target);
        Pacer {
            target,
            floor,
            levels: between.chain([floor, target]).collect(),
            hz: target,
            low: 0,
            changed: None,
        }
    }

    fn level_for(&self, fps: f64) -> i64 {
        let need = (fps * Self::HEADROOM).max(self.floor as f64);
        let mut levels = self.levels.iter();
        *levels
            .find(|lv| **lv as f64 >= need - 1e-6)
            .unwrap_or(&self.target)
    }

    /// One window's delivered frames/s -> the new refresh, or None when it stays.
    fn update(&mut self, fps: f64, now: Instant) -> Option<i64> {
        if self
            .changed
            .is_some_and(|at| now.duration_since(at) < Self::DWELL)
        {
            return None;
        }
        let want = if fps >= Self::UP * self.hz as f64 {
            self.low = 0;
            (self.hz < self.target).then_some(self.target)
        } else {
            let want = self.level_for(fps);
            let slow = Self::IDLE < fps && fps < Self::DOWN * self.hz as f64 && want < self.hz;
            self.low = if slow { self.low + 1 } else { 0 };
            (self.low >= Self::DOWN_WINDOWS).then_some(want)
        }?;
        (self.hz, self.low, self.changed) = (want, 0, Some(now));
        Some(want)
    }
}

/// Delivered-frame counters of one attach, sampled into rates.
struct Stats {
    start: Instant,
    at: Instant,
    last: (u64, u64, u64),
    fps: f64,
    requests: f64,
    mb: f64,
    peak: f64,
}

impl Stats {
    fn new(now: Instant) -> Self {
        Stats {
            start: now,
            at: now,
            last: (0, 0, 0),
            fps: 0.0,
            requests: 0.0,
            mb: 0.0,
            peak: 0.0,
        }
    }

    fn sample(&mut self, now: Instant, updates: u64, requests: u64, bytes: u64) {
        let dt = now.duration_since(self.at).as_secs_f64();
        if dt > 0.0 {
            let per = |new: u64, old: u64, unit: f64, digits: f64| {
                ((new - old) as f64 / dt / unit * digits).round_ties_even() / digits
            };
            self.fps = per(updates, self.last.0, 1.0, 10.0);
            self.requests = per(requests, self.last.1, 1.0, 10.0);
            self.mb = per(bytes, self.last.2, 1e6, 100.0);
            self.peak = self.peak.max(self.fps);
        }
        (self.at, self.last) = (now, (updates, requests, bytes));
    }
}

/// $XDG_RUNTIME_DIR/mios-rdp/stats.json, replaced atomically.
fn write_stats(runtime_dir: &str, doc: &Json) {
    let dir = Path::new(runtime_dir).join("mios-rdp");
    let tmp = dir.join("stats.json.tmp");
    let _ = fs::create_dir_all(&dir)
        .and_then(|()| fs::write(&tmp, doc.dumps(false, true)))
        .and_then(|()| fs::rename(&tmp, dir.join("stats.json")));
}

/// Positions of outputs of these logical widths side by side, centred under the primary's bottom edge.
fn attach_below(primary: (i64, i64, i64, i64), widths: &[i64]) -> Vec<(i64, i64)> {
    let (px, py, pw, ph) = primary;
    let mut x = px + (pw - widths.iter().sum::<i64>()).div_euclid(2);
    widths
        .iter()
        .map(|w| {
            x += w;
            (x - w, py + ph)
        })
        .collect()
}

/// The client DPI for the Hyprland scaling handler, in mios-display-hints.json; None removes the entry.
fn write_display_hint(dir: &str, output: &str, dpi: Option<f64>) {
    let path = Path::new(dir).join("mios-display-hints.json");
    let empty = || dict(vec![("outputs", Json::Dict(Vec::new()))]);
    let mut data = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| Json::parse(&raw).ok())
        .filter(|doc| matches!(doc.get("outputs"), Some(Json::Dict(_))))
        .unwrap_or_else(empty);
    let Json::Dict(top) = &mut data else { return };
    let outputs = top.iter_mut().find(|row| row.0 == "outputs");
    let Some((_, Json::Dict(outputs))) = outputs else {
        return;
    };
    let entry = dpi.map(|d| dict(vec![("dpi", Json::Int(d.round_ties_even() as i64))]));
    let at = outputs.iter().position(|row| row.0 == output);
    match (entry, at) {
        (Some(entry), Some(at)) if outputs[at].1 == entry => return,
        (Some(entry), Some(at)) => outputs[at].1 = entry,
        (Some(entry), None) => outputs.push((output.into(), entry)),
        (None, Some(at)) => drop(outputs.remove(at)),
        (None, None) => return,
    }
    let tmp = Path::new(dir).join(format!(
        "mios-display-hints.json.{}.tmp",
        std::process::id()
    ));
    let write = || -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(data.dumps(false, true).as_bytes())?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.sync_all()?;
        fs::rename(&tmp, &path)?;
        fs::File::open(dir)?.sync_all()
    };
    if let Err(e) = write() {
        log!("display hint not written: {e}");
        let _ = fs::remove_file(&tmp);
    }
}

// ---------------------------------------------------------------- RFB streams

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn put16(b: &mut [u8], at: usize, value: u16) {
    b[at..at + 2].copy_from_slice(&value.to_be_bytes());
}

fn rect(x: u16, y: u16, w: u16, h: u16, enc: i32) -> Vec<u8> {
    let mut out: Vec<u8> = [x, y, w, h].iter().flat_map(|v| v.to_be_bytes()).collect();
    out.extend(enc.to_be_bytes());
    out
}

/// A FramebufferUpdate holding one ExtendedDesktopSize rect (one screen at 0,0).
fn eds_update(reason: u16, status: u16, (w, h): Size) -> Vec<u8> {
    let mut out = vec![0, 0, 0, 1];
    out.extend(rect(reason, status, w, h, ENC_EDS));
    out.extend([1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
    out.extend([w, h].iter().flat_map(|v| v.to_be_bytes()));
    out.extend([0; 4]);
    out
}

/// Frames client->server messages after ClientInit. In virtual mode a SetDesktopSize is consumed
/// and answered here; coordinates are clamped to the framebuffer xrdp was told (a request beyond
/// it crashes older servers); an unknown message has no known length, so it ends the session.
#[derive(Default)]
struct ClientStream {
    buf: Vec<u8>,
    init_done: bool,
    align: u16,
    /// Encodings wayvnc must not be offered while it draws the pointer itself.
    drop_cursor: bool,
    /// The last SetPixelFormat and SetEncodings, replayed to a restarted wayvnc.
    pixel_format: Vec<u8>,
    encodings: Vec<u8>,
    requests: u64,
    pointer: bool,
    /// The newest size asked for and not yet applied.
    resize: Option<Size>,
}

impl ClientStream {
    /// Length of the message at the start of `b`; None when more bytes are needed to know.
    fn need(b: &[u8]) -> Result<Option<usize>, String> {
        let after = |header: usize, len: &dyn Fn() -> usize| (b.len() >= header).then(len);
        let need = match b[0] {
            0 => Some(20),
            3 | 150 => Some(10),
            4 => Some(8),
            5 => Some(6),
            2 => after(4, &|| 4 + 4 * be16(b, 2) as usize),
            6 => after(8, &|| 8 + (be32(b, 4) as i32).unsigned_abs() as usize),
            248 => after(9, &|| 9 + b[8] as usize),
            251 => after(8, &|| 8 + 16 * b[6] as usize),
            t => {
                return Err(format!(
                    "unknown client message type {t}; closing the connection"
                ))
            }
        };
        match need {
            Some(n) if n > MAX_MESSAGE => Err(format!(
                "client message of {n} bytes refused; closing the connection"
            )),
            need => Ok(need),
        }
    }

    fn feed(
        &mut self,
        data: &[u8],
        mut server: Option<&mut ServerStream>,
        to_server: &mut Vec<u8>,
        to_client: &mut Vec<u8>,
    ) -> Result<(), String> {
        self.buf.extend_from_slice(data);
        let mut at = 0;
        if !self.init_done && !self.buf.is_empty() {
            to_server.push(self.buf[0]);
            self.init_done = true;
            at = 1;
        }
        while at < self.buf.len() {
            let Some(need) = Self::need(&self.buf[at..])?.filter(|n| at + n <= self.buf.len())
            else {
                break;
            };
            let mut msg = self.buf[at..at + need].to_vec();
            at += need;
            let fb = server
                .as_ref()
                .map(|s| s.fb)
                .filter(|fb| fb.0 > 0 && fb.1 > 0);
            match msg[0] {
                0 => {
                    self.pixel_format.clone_from(&msg);
                    if let Some(server) = &mut server {
                        server.set_bpp(msg[4]);
                    }
                }
                2 => {
                    if self.drop_cursor {
                        let keep: Vec<_> = msg[4..]
                            .chunks(4)
                            .filter(|e| ![ENC_CURSOR, ENC_XCURSOR].contains(&(be32(e, 0) as i32)))
                            .flatten()
                            .copied()
                            .collect();
                        put16(&mut msg, 2, (keep.len() / 4) as u16);
                        msg.splice(4.., keep);
                    }
                    self.encodings.clone_from(&msg);
                }
                3 => {
                    self.requests += 1;
                    if let Some((fw, fh)) = fb {
                        let (x, y) = (be16(&msg, 2).min(fw - 1), be16(&msg, 4).min(fh - 1));
                        let w = be16(&msg, 6).min(fw - x).max(1);
                        let h = be16(&msg, 8).min(fh - y).max(1);
                        for (i, v) in [x, y, w, h].into_iter().enumerate() {
                            put16(&mut msg, 2 + 2 * i, v);
                        }
                    }
                }
                5 => {
                    if let Some((fw, fh)) = fb {
                        for (at, top) in [(2, fw), (4, fh)] {
                            // Signed, so a wrapped negative coordinate becomes 0.
                            let v = (be16(&msg, at) as i16).max(0) as u16;
                            put16(&mut msg, at, v.min(top - 1));
                        }
                    }
                    self.pointer = true;
                }
                251 => {
                    let size = self.desktop_size(&mut msg);
                    let screens = msg[6];
                    log!("client SetDesktopSize {} ({screens} screen(s))", by(size));
                    if let Some(server) = &mut server {
                        if screens != 1 {
                            let fb = server.fb;
                            server.inject(&eds_update(1, 3, fb), to_client);
                        } else if !server.raw {
                            // xrdp gives up on the resize unless its next update is the reply.
                            server.target = Some(size);
                            server.inject(&eds_update(1, 0, size), to_client);
                            self.resize = Some(size);
                        }
                        continue;
                    }
                }
                _ => {}
            }
            to_server.extend(msg);
        }
        self.buf.drain(..at);
        Ok(())
    }

    /// The size asked for, a single screen rounded down to `align` so fractional scales stay possible.
    fn desktop_size(&self, msg: &mut [u8]) -> Size {
        let (w, h) = (be16(msg, 2), be16(msg, 4));
        if msg[6] != 1 || self.align < 2 {
            return (w, h);
        }
        let (aw, ah) = (w - w % self.align, h - h % self.align);
        if (aw, ah) == (w, h) || aw == 0 || ah == 0 {
            return (w, h);
        }
        for at in [2, 16] {
            put16(msg, at, aw);
            put16(msg, at + 2, ah);
        }
        log!("client asked {w}x{h}; aligned to {aw}x{ah}");
        (aw, ah)
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
enum State {
    #[default]
    Init,
    Msg,
    Header,
    Rect,
    Eds,
}

/// Frames server->client messages in virtual mode. wayvnc runs with resizing off, so the bridge
/// announces and answers ExtendedDesktopSize for it: `target` is a size promised to xrdp that
/// wayvnc has not reported yet, and until it does old-size rects are rewritten to it. Injections
/// happen only between messages. An unknown encoding ends framing (`raw`) and resizing with it.
#[derive(Default)]
struct ServerStream {
    /// The output's real pixel size: some wayvnc releases first announce a scaled output's logical size.
    expect: Option<Size>,
    small: Vec<u8>,
    state: State,
    need: usize,
    /// Payload bytes left of the current rect or message, withheld from xrdp when `drop`.
    skip: usize,
    drop: bool,
    rects: usize,
    bpp: usize,
    fb: Size,
    raw: bool,
    target: Option<Size>,
    queue: Vec<u8>,
    updates: u64,
    debug: bool,
}

impl ServerStream {
    fn new(expect: Option<Size>) -> Self {
        ServerStream {
            expect: expect.filter(|e| e.0 > 0 && e.1 > 0),
            need: 24,
            debug: std::env::var("MIOS_RDP_DEBUG").is_ok_and(|v| !v.is_empty()),
            ..Default::default()
        }
    }

    fn boundary(&self) -> bool {
        self.state == State::Msg && self.small.is_empty() && self.skip == 0
    }

    fn inject(&mut self, data: &[u8], out: &mut Vec<u8>) {
        if self.raw {
            return;
        }
        if self.boundary() {
            out.extend(data);
        } else {
            self.queue.extend(data);
        }
    }

    fn set_bpp(&mut self, bits: u8) {
        self.bpp = match bits {
            24 | 32 => 4,
            bits => (bits as usize).div_ceil(8).max(1),
        };
    }

    fn enter(&mut self, state: State, need: usize) {
        self.small.clear();
        (self.state, self.need) = (state, need);
    }

    fn next_rect(&mut self) {
        match self.rects {
            0 => self.enter(State::Msg, 1),
            _ => self.enter(State::Rect, 12),
        }
    }

    fn rect_done(&mut self, payload: usize) {
        self.skip = payload;
        self.rects -= 1;
        self.next_rect();
    }

    fn feed(&mut self, mut data: &[u8], out: &mut Vec<u8>) {
        while !data.is_empty() {
            if self.raw {
                out.extend(data);
                return;
            }
            if self.skip > 0 {
                let (now, rest) = data.split_at(self.skip.min(data.len()));
                if !self.drop {
                    out.extend(now);
                }
                self.skip -= now.len();
                self.drop &= self.skip > 0;
                data = rest;
            } else {
                let (now, rest) = data.split_at((self.need - self.small.len()).min(data.len()));
                self.small.extend(now);
                data = rest;
                if self.small.len() < self.need {
                    return;
                }
                self.handle(out);
            }
            if self.boundary() {
                out.append(&mut self.queue);
            }
        }
    }

    fn passthrough(&mut self, what: &str, out: &mut Vec<u8>) {
        log!("{what}; passing through, resizing disabled");
        self.raw = true;
        out.append(&mut self.small);
    }

    fn handle(&mut self, out: &mut Vec<u8>) {
        match self.state {
            State::Init => {
                self.need = 24 + be32(&self.small, 20) as usize;
                if self.small.len() < self.need {
                    return;
                }
                self.fb = (be16(&self.small, 0), be16(&self.small, 2));
                if let Some(real) = self.expect.filter(|e| *e != self.fb) {
                    let (told, real_size) = (by(self.fb), by(real));
                    log!("wayvnc announced {told}; the output is {real_size}, shown to xrdp until wayvnc catches up");
                    put16(&mut self.small, 0, real.0);
                    put16(&mut self.small, 2, real.1);
                    (self.fb, self.target) = (real, Some(real));
                }
                self.set_bpp(self.small[4]);
                out.append(&mut self.small);
                self.enter(State::Msg, 1);
                // Tells xrdp that this server can be resized.
                out.extend(eds_update(0, 0, self.fb));
            }
            State::Msg => match self.small[0] {
                0 => (self.state, self.need) = (State::Header, 4),
                1 => (self.state, self.need) = (State::Header, 6),
                3 => (self.state, self.need) = (State::Header, 8),
                248 => (self.state, self.need) = (State::Header, 9),
                2 | 150 => out.append(&mut self.small),
                t => self.passthrough(&format!("unknown server message type {t}"), out),
            },
            State::Header => {
                let b = std::mem::take(&mut self.small);
                out.extend(&b);
                self.rects = 0;
                match b[0] {
                    0 => {
                        self.updates += 1;
                        self.rects = be16(&b, 2) as usize;
                    }
                    1 => self.skip = 6 * be16(&b, 4) as usize,
                    3 => self.skip = (be32(&b, 4) as i32).unsigned_abs() as usize,
                    _ => self.skip = b[8] as usize,
                }
                self.next_rect();
            }
            State::Rect => self.handle_rect(out),
            State::Eds => {
                let screens = self.small[12] as usize;
                self.need = 16 + 16 * screens;
                if self.small.len() < self.need {
                    return;
                }
                let mut msg = std::mem::take(&mut self.small);
                let size = (be16(&msg, 4), be16(&msg, 6));
                self.fb = size;
                if be16(&msg, 0) != 1 {
                    let (w, h) = self.seen(size);
                    put16(&mut msg, 4, w);
                    put16(&mut msg, 6, h);
                    if screens == 1 {
                        // xrdp compares layouts with id and flags: keep the ones the bridge announced.
                        msg[16..20].copy_from_slice(&1u32.to_be_bytes());
                        msg[28..32].fill(0);
                        if (w, h) != size {
                            put16(&mut msg, 24, w);
                            put16(&mut msg, 26, h);
                        }
                    }
                }
                out.extend(msg);
                self.rect_done(0);
            }
        }
    }

    fn handle_rect(&mut self, out: &mut Vec<u8>) {
        let b = &self.small;
        let (x, y, w, h) = (be16(b, 0), be16(b, 2), be16(b, 4), be16(b, 6));
        let enc = be32(b, 8) as i32;
        if self.debug && enc != ENC_RAW {
            log!(
                "S2C rect enc={enc} x={x} y={y} {w}x{h} fb={:?} target={:?}",
                self.fb,
                self.target
            );
        }
        let pixels = w as usize * h as usize * self.bpp;
        match enc {
            ENC_RAW | ENC_COPYRECT => {
                let payload = if enc == ENC_RAW { pixels } else { 4 };
                match self.target {
                    Some(t) if t == (w, h) => {
                        self.fb = t;
                        self.target = None;
                    }
                    Some((tw, th))
                        if x as u32 + w as u32 > tw as u32 || y as u32 + h as u32 > th as u32 =>
                    {
                        // Old-framebuffer pixels outside the promised size would end the xrdp
                        // session, and so would an empty rect: one black pixel stands in.
                        out.extend(self.filler());
                        self.drop = payload > 0;
                        return self.rect_done(payload);
                    }
                    _ => {}
                }
                out.append(&mut self.small);
                self.rect_done(payload);
            }
            ENC_CURSOR => {
                out.append(&mut self.small);
                self.rect_done(pixels + (w as usize).div_ceil(8) * h as usize);
            }
            ENC_DESKTOP_SIZE => {
                self.fb = (w, h);
                let shown = self.seen((w, h));
                out.extend(&eds_update(0, 0, shown)[4..]);
                self.rect_done(0);
            }
            ENC_EDS => (self.state, self.need) = (State::Eds, 16),
            enc => self.passthrough(&format!("unexpected encoding {enc}"), out),
        }
    }

    fn filler(&self) -> Vec<u8> {
        let mut out = rect(0, 0, 1, 1, ENC_RAW);
        out.resize(12 + self.bpp, 0);
        out
    }

    /// wayvnc died: complete the message xrdp is in the middle of, so the stream is between messages
    /// again. Partly read headers were never forwarded. False when that cannot be done.
    fn resync(&mut self, out: &mut Vec<u8>) -> bool {
        if self.raw || self.state == State::Init {
            return false;
        }
        if !self.drop {
            out.resize(out.len() + self.skip, 0);
        }
        (self.skip, self.drop) = (0, false);
        if matches!(self.state, State::Rect | State::Eds) {
            out.extend(self.filler().repeat(self.rects));
        }
        self.rects = 0;
        self.enter(State::Msg, 1);
        out.append(&mut self.queue);
        true
    }

    /// The size to show xrdp for a size wayvnc reported.
    fn seen(&mut self, size: Size) -> Size {
        self.target.take_if(|t| *t == size);
        self.target.unwrap_or(size)
    }
}

// ---------------------------------------------------------------- relay

struct Flow {
    client: ClientStream,
    server: Option<ServerStream>,
    /// wayvnc's connection; None from its death until the control thread connects a new one.
    up: Option<UnixStream>,
    down: bool,
    to_client: Vec<u8>,
    to_server: Vec<u8>,
    bytes: u64,
    ended: Option<&'static str>,
}

struct Link {
    flow: Mutex<Flow>,
    wake_relay: UnixStream,
    wake_control: UnixStream,
}

impl Link {
    fn lock(&self) -> MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `change` on the server stream, if there is one, and let the relay send what it injected.
    fn with_server<T>(
        &self,
        change: impl FnOnce(&mut ServerStream, &mut Vec<u8>) -> T,
    ) -> Option<T> {
        let mut flow = self.lock();
        let Flow {
            server, to_client, ..
        } = &mut *flow;
        let done = server.as_mut().map(|s| change(s, to_client));
        nudge(&self.wake_relay);
        done
    }
}

fn nudge(mut end: &UnixStream) {
    let _ = end.write(&[1]);
}

fn drain(mut end: &UnixStream) {
    let _ = end.read(&mut [0; 4096]);
}

fn blocked(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

/// Bytes read into `buf`; Some(0) when none are ready, None when the peer is gone.
fn read_some(mut from: &UnixStream, buf: &mut [u8]) -> Option<usize> {
    match from.read(buf) {
        Ok(0) => None,
        Ok(n) => Some(n),
        Err(e) => blocked(&e).then_some(0),
    }
}

/// Send what the peer takes now; false when it is gone.
fn write_some(mut to: &UnixStream, pending: &mut Vec<u8>) -> bool {
    while !pending.is_empty() {
        match to.write(pending) {
            Ok(n) => drop(pending.drain(..n)),
            Err(e) => return blocked(&e),
        }
    }
    true
}

impl Flow {
    fn take_client(&mut self, data: &[u8]) -> Result<(), String> {
        self.client.feed(
            data,
            self.server.as_mut(),
            &mut self.to_server,
            &mut self.to_client,
        )?;
        if self.up.is_none() {
            self.to_server.clear();
        }
        Ok(())
    }

    fn take_server(&mut self, data: &[u8]) {
        let before = self.to_client.len();
        match &mut self.server {
            Some(server) => server.feed(data, &mut self.to_client),
            None => self.to_client.extend(data),
        }
        self.bytes += (self.to_client.len() - before) as u64;
    }

    fn upstream_lost(&mut self) {
        self.up = None;
        self.to_server.clear();
        let server = self.server.as_mut();
        match server.map(|s| s.resync(&mut self.to_client)) {
            Some(true) => return self.down = true,
            Some(false) => log!("server stream not framed; cannot resume after a wayvnc restart"),
            None => {}
        }
        self.ended = Some("wayvnc closed");
    }
}

fn relay(link: &Link, client: &UnixStream, woken: &UnixStream) {
    let mut buf = vec![0; BUF];
    loop {
        let fds = {
            let flow = link.lock();
            if flow.ended.is_some() {
                return nudge(&link.wake_control);
            }
            let events = |out: &Vec<u8>, other: &Vec<u8>| {
                let mut events = if out.is_empty() { 0 } else { libc::POLLOUT };
                if other.len() < HIGH_WATER {
                    events |= libc::POLLIN;
                }
                events
            };
            let up = events(&flow.to_server, &flow.to_client);
            // An unwanted hang-up would spin the loop: leave wayvnc out until xrdp takes its bytes.
            let up_fd = flow
                .up
                .as_ref()
                .filter(|_| up != 0)
                .map_or(-1, |s| s.as_raw_fd());
            [
                (woken.as_raw_fd(), libc::POLLIN),
                (client.as_raw_fd(), events(&flow.to_client, &flow.to_server)),
                (up_fd, up),
            ]
        };
        let ready = wait(&fds, None);
        if ready[0] != 0 {
            drain(woken);
        }
        let gone = libc::POLLHUP | libc::POLLERR;
        let mut flow = link.lock();
        if ready[1] & libc::POLLIN != 0 {
            match read_some(client, &mut buf).map(|n| flow.take_client(&buf[..n])) {
                Some(Ok(())) => {}
                Some(Err(e)) => {
                    log!("{e}");
                    flow.ended = Some("xrdp closed");
                }
                None => flow.ended = Some("xrdp closed"),
            }
        } else if ready[1] & gone != 0 {
            flow.ended = Some("xrdp closed");
        }
        if ready[2] & (libc::POLLIN | gone) != 0 {
            match flow.up.as_ref().and_then(|up| read_some(up, &mut buf)) {
                Some(n) => flow.take_server(&buf[..n]),
                None => flow.upstream_lost(),
            }
        }
        let Flow {
            up,
            to_client,
            to_server,
            ..
        } = &mut *flow;
        let up_open = up.as_ref().is_none_or(|up| write_some(up, to_server));
        let client_open = write_some(client, to_client);
        if !up_open {
            flow.upstream_lost();
        }
        if !client_open {
            flow.ended = Some("xrdp closed");
        }
        if flow.down || flow.client.resize.is_some() {
            nudge(&link.wake_control);
        }
    }
}

// ---------------------------------------------------------------- RFB handshake

/// A connection being set up: every read ends at the deadline or as soon as an `abort` fd is ready.
struct Setup<'a> {
    until: Instant,
    abort: &'a [RawFd],
}

impl Setup<'_> {
    fn read(&self, mut from: &UnixStream, len: usize) -> Result<Vec<u8>, String> {
        let mut out = vec![0; len];
        let mut have = 0;
        while have < len {
            let mut fds = vec![(from.as_raw_fd(), libc::POLLIN)];
            fds.extend(self.abort.iter().map(|fd| (*fd, libc::POLLIN)));
            let left = self.until.saturating_duration_since(Instant::now());
            let ready = wait(&fds, Some(left));
            if ready[1..].iter().any(|r| *r != 0) {
                return Err("interrupted".into());
            }
            if ready[0] == 0 {
                if left.is_zero() {
                    return Err("timed out".into());
                }
                continue;
            }
            match from.read(&mut out[have..]) {
                Ok(0) => return Err("connection closed".into()),
                Ok(n) => have += n,
                Err(e) if blocked(&e) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(out)
    }

    fn refusal(&self, up: &UnixStream) -> Result<String, String> {
        let len = be32(&self.read(up, 4)?, 0).min(1 << 16);
        Ok(String::from_utf8_lossy(&self.read(up, len as usize)?).into_owned())
    }

    /// wayvnc to its version (3.8 at most) and security type None. Ok(Some(reason)) is a refusal.
    fn upstream(&self, up: &UnixStream) -> Result<Option<String>, String> {
        let send = |mut up: &UnixStream, b: &[u8]| up.write_all(b).map_err(|e| e.to_string());
        let theirs = self.read(up, 12)?;
        if !theirs.starts_with(b"RFB 003.") {
            return Ok(Some("upstream is not an RFB server".into()));
        }
        let version = theirs.as_slice().min(V38);
        send(up, version)?;
        let private = "wayvnc demands authentication on its private socket";
        if version < V37 {
            let chosen = be32(&self.read(up, 4)?, 0);
            return Ok((chosen != u32::from(SEC_NONE)).then(|| private.into()));
        }
        let count = self.read(up, 1)?[0];
        if count == 0 {
            return Ok(Some(format!("wayvnc refused: {}", self.refusal(up)?)));
        }
        if !self.read(up, count.into())?.contains(&SEC_NONE) {
            return Ok(Some(private.into()));
        }
        send(up, &[SEC_NONE])?;
        if version == V38 && be32(&self.read(up, 4)?, 0) != 0 {
            let reason = self.refusal(up)?;
            return Ok(Some(format!("wayvnc security failed: {reason}")));
        }
        Ok(None)
    }

    /// Both sides of a new session; false when it cannot go on.
    fn session(&self, mut client: &UnixStream, up: &UnixStream) -> Result<bool, String> {
        let refused = self.upstream(up)?;
        client
            .write_all(b"RFB 003.003\n")
            .map_err(|e| e.to_string())?;
        self.read(client, 12)?;
        if let Some(reason) = refused {
            fail_client(client, &reason);
            return Ok(false);
        }
        // 3.3: the server chooses, and None has no SecurityResult.
        client
            .write_all(&[0, 0, 0, SEC_NONE])
            .map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// A restarted wayvnc, which xrdp must not notice: the bridge is its client until the relay
    /// takes over. Its framebuffer size.
    fn restarted(&self, mut up: &UnixStream) -> Result<Size, String> {
        if let Some(reason) = self.upstream(up)? {
            return Err(reason);
        }
        up.write_all(&[1]).map_err(|e| e.to_string())?;
        let init = self.read(up, 24)?;
        self.read(up, be32(&init, 20).min(1 << 16) as usize)?;
        Ok((be16(&init, 0), be16(&init, 2)))
    }
}

/// RFB 3.3 connection-failed.
fn fail_client(mut client: &UnixStream, reason: &str) {
    let mut out = vec![0; 4];
    out.extend((reason.len() as u32).to_be_bytes());
    out.extend(reason.as_bytes());
    let _ = client.write_all(&out);
}

// ---------------------------------------------------------------- Hyprland

/// Hyprland started inside another Wayland or X session: a test window, never the person's session.
fn nested_compositor(pid: i32) -> bool {
    let env = fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
    env.split(|b| *b == 0).any(|e| {
        [&b"WAYLAND_DISPLAY="[..], b"DISPLAY="]
            .iter()
            .any(|key| e.strip_prefix(*key).is_some_and(|value| !value.is_empty()))
    })
}

/// hyprctl against the newest live Hyprland session, looked up again at each attach.
struct Hypr {
    rt: String,
    sig: String,
    /// What the session's programs get on top of this process's environment.
    env: BTreeMap<&'static str, String>,
    /// One named instance, nested or not.
    pin: String,
    /// mode "own": the person's desktop without a screen, started when none runs.
    own: bool,
    /// Held while a client is attached: it keeps that desktop's display on.
    watching: Option<UnixStream>,
}

impl Hypr {
    fn open_desktop(&mut self) -> Result<(), String> {
        if let Some(held) = &self.watching {
            if wait(&[(held.as_raw_fd(), libc::POLLIN)], Some(Duration::ZERO))[0] == 0 {
                return Ok(());
            }
            self.watching = None;
        }
        let cmd = ["mios-gen", "remote-desktop", "session"];
        let done = support::run(&cmd, None, Some(Duration::from_secs(85)));
        let done = done.map_err(|e| e.to_string())?;
        if done.timed_out {
            return Err("mios-gen remote-desktop timed out".into());
        }
        let doc = Json::parse(&String::from_utf8_lossy(&done.stdout)).ok();
        let field = |key: &str| Some(doc.as_ref()?.get(key)?.as_str()?.to_owned());
        let (Some(runtime), Some(instance), 0) = (field("runtime"), field("instance"), done.code)
        else {
            return Err(String::from_utf8_lossy(&done.stderr).trim().into());
        };
        let hold = || -> io::Result<UnixStream> {
            let mut held = UnixStream::connect(Path::new(&runtime).join("clients.sock"))?;
            held.set_read_timeout(Some(Duration::from_secs(10)))?;
            let _ = held.read(&mut [0; 1])?;
            Ok(held)
        };
        self.watching = Some(hold().map_err(|e| e.to_string())?);
        self.env.insert("XDG_RUNTIME_DIR", runtime.clone());
        (self.rt, self.pin) = (runtime, instance);
        Ok(())
    }

    fn resolve(&mut self) -> bool {
        if self.own {
            if let Err(e) = self.open_desktop() {
                log!("no desktop for this connection: {e}");
                return false;
            }
        }
        let live = |entry: fs::DirEntry| {
            let name = entry.file_name().into_string().ok()?;
            if !self.pin.is_empty() && name != self.pin {
                return None;
            }
            let lock = entry.path().join("hyprland.lock");
            let held = fs::read_to_string(&lock).ok()?;
            let mut lines = held.split('\n');
            let pid: i32 = lines.next()?.trim().parse().ok()?;
            let display = lines.next()?.trim().to_owned();
            // SAFETY: signal 0 only checks that the process exists.
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            let usable = alive
                && !display.is_empty()
                && Path::new(&self.rt).join(&display).exists()
                && (!self.pin.is_empty() || !nested_compositor(pid));
            let since = fs::metadata(&lock).ok()?.modified().ok()?;
            usable.then_some((since, name, display))
        };
        let names = fs::read_dir(Path::new(&self.rt).join("hypr"));
        let Some((_, name, display)) = names
            .ok()
            .and_then(|dir| dir.flatten().filter_map(live).max())
        else {
            return false;
        };
        self.env.insert("HYPRLAND_INSTANCE_SIGNATURE", name.clone());
        self.env.insert("WAYLAND_DISPLAY", display);
        self.sig = name;
        true
    }

    fn ctl(&self, args: &[&str]) -> String {
        let env: Vec<_> = self.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut cmd = vec!["env"];
        cmd.extend(env.iter().map(String::as_str));
        cmd.push("hyprctl");
        cmd.extend(args);
        let why = match support::run(&cmd, None, Some(Duration::from_secs(2))) {
            Ok(done) if done.timed_out => "timed out".into(),
            Ok(done) if done.code == 127 => "not found".into(),
            Ok(done) => return String::from_utf8_lossy(&done.stdout).trim().into(),
            Err(e) => e.to_string(),
        };
        log!("hyprctl {} failed: {why}", args[0]);
        String::new()
    }

    fn eval(&self, lua: &str) -> bool {
        let out = self.ctl(&["eval", lua]);
        if out != "ok" {
            log!("hyprctl eval refused: {out:?} for {lua}");
        }
        out == "ok"
    }

    fn monitors(&self) -> Vec<Json> {
        match Json::parse(&self.ctl(&["-j", "monitors", "all"])) {
            Ok(Json::List(rows)) => rows,
            _ => Vec::new(),
        }
    }

    fn monitor(&self, name: &str) -> Option<Json> {
        self.monitors().into_iter().find(|m| name_of(m) == name)
    }

    fn cursor(&self) -> Option<(i64, i64)> {
        parse_cursorpos(&self.ctl(&["cursorpos"]))
    }

    fn events(&self) -> Option<Events> {
        let path = Path::new(&self.rt)
            .join("hypr")
            .join(&self.sig)
            .join(".socket2.sock");
        let sock = UnixStream::connect(path).ok()?;
        sock.set_nonblocking(true).ok()?;
        Some(Events {
            sock,
            buf: Vec::new(),
        })
    }
}

/// Hyprland's event socket.
struct Events {
    sock: UnixStream,
    buf: Vec<u8>,
}

impl Events {
    /// The complete lines that have arrived; None once Hyprland closed the socket.
    fn lines(&mut self) -> Option<Vec<String>> {
        let mut chunk = [0; 4096];
        loop {
            match read_some(&self.sock, &mut chunk) {
                None => return None,
                Some(0) => break,
                Some(n) => self.buf.extend(&chunk[..n]),
            }
        }
        let lines = take_lines(&mut self.buf);
        if self.buf.len() > MAX_LINE {
            self.buf.clear();
        }
        Some(lines)
    }
}

fn take_lines(buf: &mut Vec<u8>) -> Vec<String> {
    let end = buf.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
    let whole: Vec<u8> = buf.drain(..end).collect();
    let text = String::from_utf8_lossy(&whole);
    text.lines().map(str::to_owned).collect()
}

fn lua_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn parse_cursorpos(raw: &str) -> Option<(i64, i64)> {
    let (x, y) = raw.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

fn name_of(m: &Json) -> &str {
    m.get("name").and_then(Json::as_str).unwrap_or_default()
}

fn enabled(m: &Json) -> bool {
    !get_flag(m, "disabled", false)
}

fn scale_of(m: &Json) -> f64 {
    Some(get_num(m, "scale", 1.0))
        .filter(|s| *s != 0.0)
        .unwrap_or(1.0)
}

fn size_of(m: &Json) -> (i64, i64) {
    (get_int(m, "width"), get_int(m, "height"))
}

fn position_of(m: &Json) -> (i64, i64) {
    (get_int(m, "x"), get_int(m, "y"))
}

/// Layout rect (x, y, w, h) of a monitor in logical pixels.
fn logical_rect(m: &Json) -> (i64, i64, i64, i64) {
    let ((x, y), (mut w, mut h), scale) = (position_of(m), size_of(m), scale_of(m));
    if get_int(m, "transform") % 2 != 0 {
        (w, h) = (h, w);
    }
    let logical = |px: i64| (px as f64 / scale).round_ties_even() as i64;
    (x, y, logical(w), logical(h))
}

/// The enabled monitor whose layout rect contains the position.
fn monitor_at(mons: &[Json], pos: Option<(i64, i64)>) -> Option<&str> {
    let (px, py) = pos?;
    let holds = |m: &&Json| {
        let (x, y, w, h) = logical_rect(m);
        enabled(m) && (x..x + w).contains(&px) && (y..y + h).contains(&py)
    };
    mons.iter().find(holds).map(name_of)
}

/// "5x-3" -> (5, -3)
fn parse_pair(text: &str) -> Option<(i64, i64)> {
    let (x, y) = text.split_once('x')?;
    let whole = |s: &str| (!s.starts_with('+')).then(|| s.parse().ok()).flatten();
    Some((whole(x)?, whole(y)?))
}

fn stop_child(child: &mut Child) -> String {
    let until = Instant::now() + Duration::from_secs(5);
    let mut status = child.try_wait();
    if matches!(status, Ok(None)) {
        // SAFETY: the child is not reaped yet, so its pid is still its own.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    }
    while matches!(status, Ok(None)) {
        if Instant::now() >= until {
            let _ = child.kill();
            status = child.wait().map(Some);
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        status = child.try_wait();
    }
    match status {
        Ok(Some(status)) => status.to_string(),
        _ => "unknown".into(),
    }
}

// ---------------------------------------------------------------- the remote output

#[derive(Debug, PartialEq)]
enum Act {
    /// The remote output was removed.
    Gone,
    /// The config was reloaded, which drops the bridge's monitor and workspace rules.
    Reload,
    /// Another remote output came or went: the group is centred again.
    Place(&'static str),
}

/// A pending re-apply of the output's rules: debounced, then checked again because Hyprland applies
/// reloaded rules on a later frame.
struct Reapply {
    why: String,
    restate: bool,
    tries: u32,
    due: Instant,
    /// The size held as `target` meanwhile, so xrdp never sees a transient mode.
    masked: Option<Size>,
}

/// One remote display. The seat has one pointer: the local position is saved at attach and given
/// back once at detach, only when the remote client moved it and it is still on the remote display.
struct Display {
    cfg: Json,
    mode: String,
    vout: String,
    hints_dir: String,
    hypr: Hypr,
    /// Readable once the process has to stop.
    stop: OwnedFd,
    link: Option<Arc<Link>>,
    events: Option<Events>,
    attached: bool,
    linger: Option<Instant>,
    position: (i64, i64),
    dpi: Option<f64>,
    saved_local: Option<(i64, i64, String)>,
    remote_pointer: bool,
    /// Mode and scale last given to the output, applied again after a config reload.
    applied: Option<(i64, i64, f64)>,
    reapply: Option<Reapply>,
    /// The configured wayvnc's version, looked up once.
    wayvnc: Option<Option<Version>>,
    warned: HashSet<String>,
    hz: i64,
    min_hz: i64,
    out_hz: i64,
    adaptive: bool,
    pacer: Option<Pacer>,
}

impl Display {
    fn new(cfg: Json, hints_dir: String, stop: OwnedFd) -> Self {
        let hz = target_hz(&cfg);
        let pin = cfg.get("hypr_instance").filter(|v| truthy(v));
        Display {
            mode: get_text(&cfg, "mode", "virtual"),
            vout: get_text(&cfg, "virtual_output", "HEADLESS-MIOS-RDP"),
            hints_dir,
            hypr: Hypr {
                rt: get_text(&cfg, "runtime_dir", ""),
                sig: String::new(),
                env: BTreeMap::new(),
                pin: pin.map(text).unwrap_or_default(),
                own: cfg.get("own_desktop") == Some(&Json::Bool(true)),
                watching: None,
            },
            stop,
            link: None,
            events: None,
            attached: false,
            linger: None,
            position: (0, 0),
            dpi: None,
            saved_local: None,
            remote_pointer: false,
            applied: None,
            reapply: None,
            wayvnc: None,
            warned: HashSet::new(),
            hz,
            min_hz: rate(&cfg, "min_hz", 30),
            out_hz: hz,
            adaptive: is_adaptive(&cfg),
            pacer: None,
            cfg,
        }
    }

    fn is_virtual(&self) -> bool {
        self.mode == "virtual"
    }

    fn pacing(&self) -> &'static str {
        if self.adaptive {
            "adaptive"
        } else {
            "fixed"
        }
    }

    /// Sleep; true at once when the process has to stop.
    fn nap(&self, time: Duration) -> bool {
        wait(&[(self.stop.as_raw_fd(), libc::POLLIN)], Some(time))[0] != 0
    }

    fn warn_once(&mut self, key: &str, msg: &str) {
        if self.warned.insert(key.into()) {
            log!("{msg}");
        }
    }

    // -- the local cursor

    fn save_local(&mut self) {
        if self.saved_local.is_some() {
            return; // a replacing client keeps the position the first one saved
        }
        let pos = self.hypr.cursor();
        let mons = self.hypr.monitors();
        if let (Some((x, y)), Some(name)) = (pos, monitor_at(&mons, pos)) {
            if !name.is_empty() && name != self.vout {
                self.saved_local = Some((x, y, name.into()));
            }
        }
        self.remote_pointer = false;
    }

    fn restore_local(&mut self) {
        let moved = std::mem::take(&mut self.remote_pointer);
        let Some((x, y, name)) = self.saved_local.take().filter(|_| moved) else {
            return;
        };
        let cursor = self.hypr.cursor();
        let mons = self.hypr.monitors();
        let still_there = mons.iter().any(|m| name_of(m) == name && enabled(m));
        if monitor_at(&mons, cursor) != Some(&self.vout) || !still_there {
            return;
        }
        // In this order: focusing a monitor may move the cursor to its centre.
        let on = lua_str(&name);
        self.hypr
            .eval(&format!("hl.dispatch(hl.dsp.focus({{monitor = {on}}}))"));
        self.hypr.eval(&format!(
            "hl.dispatch(hl.dsp.cursor.move({{x = {x}, y = {y}}}))"
        ));
        log!(
            "remote client left the cursor on {}; returned it to {name} {x},{y}",
            self.vout
        );
    }

    // -- placement

    /// The remote output and its `<name>-*` siblings are placed as one group.
    fn is_remote(&self, name: &str) -> bool {
        name.strip_prefix(&self.vout)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    }

    /// The configured primary output, else the local output at 0,0, else the first local one.
    fn primary_rect(&mut self, mons: &[Json]) -> Option<(i64, i64, i64, i64)> {
        let local: Vec<_> = mons
            .iter()
            .filter(|m| enabled(m) && !name_of(m).starts_with("HEADLESS-"))
            .collect();
        let want = get_text(&self.cfg, "primary_output", "");
        let want = want.trim();
        let named = local
            .iter()
            .find(|m| !want.is_empty() && name_of(m) == want);
        if let Some(m) = named {
            return Some(logical_rect(m));
        }
        let origin = local.iter().find(|m| position_of(m) == (0, 0));
        let pick = origin.or(local.first())?;
        if !want.is_empty() {
            let msg = format!(
                "primary output {want} is not an enabled local output; attaching below {}",
                name_of(pick)
            );
            self.warn_once(&format!("primary:{want}"), &msg);
        }
        Some(logical_rect(pick))
    }

    /// Logical position of every remote output; `own` is the mode about to be given to this one.
    fn layout(
        &mut self,
        mons: &[Json],
        own: Option<(i64, i64, f64)>,
    ) -> BTreeMap<String, (i64, i64)> {
        let attach = get_text(&self.cfg, "virtual_attach", "below-center");
        let attach = attach.trim().to_lowercase();
        if let Some(fixed) = parse_pair(&attach) {
            return BTreeMap::from([(self.vout.clone(), fixed)]);
        }
        if attach != "below-center" {
            log!("unknown [remote.rdp].virtual_attach {attach:?}; using below-center");
        }
        let mut group: BTreeMap<String, i64> = mons
            .iter()
            .filter(|m| enabled(m) && self.is_remote(name_of(m)))
            .map(|m| (name_of(m).to_owned(), logical_rect(m).2))
            .collect();
        let width = group.entry(self.vout.clone()).or_default();
        if let Some((w, _, scale)) = own {
            *width = (w as f64 / scale).round_ties_even() as i64;
        }
        let widths: Vec<i64> = group.values().copied().collect();
        let primary = self.primary_rect(mons);
        match primary {
            Some(_) => drop(self.warned.remove("noprimary")),
            // Never centred on a 0-wide rect, which would put the output at a negative x.
            None => self.warn_once(
                "noprimary",
                "no enabled local output to attach below; remote output(s) at 0x0",
            ),
        }
        let below = primary.unwrap_or((0, 0, widths.iter().sum(), 0));
        group
            .into_keys()
            .zip(attach_below(below, &widths))
            .collect()
    }

    /// Compute the group layout, move the other remote outputs and remember this one's position.
    fn place(&mut self, own: Option<(i64, i64, f64)>) -> (i64, i64) {
        let mons = self.hypr.monitors();
        for (name, (x, y)) in self.layout(&mons, own) {
            if name == self.vout {
                self.position = (x, y);
                continue;
            }
            let Some(m) = mons.iter().find(|m| name_of(m) == name) else {
                continue;
            };
            if position_of(m) == (x, y) {
                continue;
            }
            let (w, h) = size_of(m);
            let mut mode = format!("{w}x{h}");
            let refresh = get_num(m, "refreshRate", 0.0);
            if refresh != 0.0 {
                mode += &format!("@{refresh:.3}");
            }
            self.monitor_rule(&name, &mode, (x, y), scale_of(m), get_int(m, "transform"));
        }
        self.position
    }

    fn monitor_rule(&self, name: &str, mode: &str, at: (i64, i64), scale: f64, turn: i64) -> bool {
        let (name, mode, at) = (lua_str(name), lua_str(mode), by(at));
        self.hypr.eval(&format!(
            "hl.monitor({{output = {name}, mode = {mode}, position = \"{at}\", scale = {scale:.6}, transform = {turn}}})"
        ))
    }

    /// Give the remote output this mode (at the current refresh, unless the mode names one) and scale.
    fn own_rule(&self, mode: &str, scale: f64) -> bool {
        let mode = match mode.contains('@') {
            true => mode.into(),
            false => format!("{mode}@{}", self.out_hz),
        };
        self.monitor_rule(&self.vout, &mode, self.position, scale, 0)
    }

    fn set_refresh(&mut self, hz: i64, why: &str) {
        self.out_hz = hz;
        let (Some(m), Some((w, h, scale))) = (self.hypr.monitor(&self.vout), self.applied) else {
            return;
        };
        let now = get_num(&m, "refreshRate", 0.0);
        if (now - hz as f64).abs() < 0.5 {
            return;
        }
        let refused = if self.own_rule(&format!("{w}x{h}"), scale) {
            ""
        } else {
            " (refused)"
        };
        log!(
            "{why}: {} refresh {} -> {hz} Hz{refused}",
            self.vout,
            g(now)
        );
    }

    /// Place the output again from the logical size it really has: Hyprland may substitute a scale.
    fn recenter(&mut self, mode: &str) {
        let Some(m) = self.hypr.monitor(&self.vout) else {
            return;
        };
        let pos = self.place(None);
        if position_of(&m) != pos {
            self.own_rule(mode, scale_of(&m));
            let (at, scale) = (by(pos), g(scale_of(&m)));
            log!("{} re-centred at {at} (scale {scale})", self.vout);
        }
    }

    fn workspace_rule(&self) {
        let ws = get_text(&self.cfg, "virtual_workspace", "");
        let ws = ws.trim();
        if ws.is_empty() {
            return;
        }
        let known = ws.bytes().all(|b| b.is_ascii_digit())
            || ws.strip_prefix("name:").is_some_and(|n| !n.is_empty());
        let selector = if known {
            ws.into()
        } else {
            format!("name:{ws}")
        };
        self.hypr.eval(&format!(
            "hl.workspace_rule({{workspace = {}, monitor = {}, default = true}})",
            lua_str(&selector),
            lua_str(&self.vout)
        ));
    }

    /// Give the output back its mode, scale and position if Hyprland changed them; true if it had.
    fn put_back(&mut self, why: &str, restate: bool) -> bool {
        let (Some((w, h, scale)), Some(m)) = (self.applied, self.hypr.monitor(&self.vout)) else {
            return false;
        };
        if restate {
            self.workspace_rule();
        }
        let pos = self.place(self.applied);
        let ((cw, ch), at, refresh) = (
            size_of(&m),
            position_of(&m),
            get_num(&m, "refreshRate", 0.0),
        );
        if (cw, ch) == (w, h)
            && (scale_of(&m) - scale).abs() < 1e-3
            && at == pos
            && get_int(&m, "transform") == 0
            && (refresh - self.out_hz as f64).abs() < 0.5
        {
            return false;
        }
        self.own_rule(&format!("{w}x{h}"), scale);
        let was = format!("{cw}x{ch}@{} scale {}", g(refresh), g(scale_of(&m)));
        let (at, now, scale, pos) = (by(at), self.out_hz, g(scale), by(pos));
        log!(
            "{why}: {} was {was} at {at}; re-applied {w}x{h}@{now} scale {scale} at {pos}",
            self.vout
        );
        true
    }

    fn reapply_soon(&mut self, why: String, restate: bool) {
        if let Some(pending) = &mut self.reapply {
            pending.restate |= restate;
            return;
        }
        let want = self.applied.map(|(w, h, _)| (w as u16, h as u16));
        let masked = self
            .link
            .as_ref()
            .and_then(|link| {
                link.with_server(|s, _| {
                    let mask = want.filter(|want| s.target.is_none() && s.fb == *want);
                    s.target = s.target.or(mask);
                    mask
                })
            })
            .flatten();
        let delay = get_num(&self.cfg, "reapply_delay_seconds", 0.3);
        self.reapply = Some(Reapply {
            why,
            restate,
            tries: 0,
            due: Instant::now() + seconds(delay),
            masked,
        });
    }

    // -- life of the output

    fn ensure_virtual(&mut self) -> bool {
        if let Some(m) = self.hypr.monitor(&self.vout) {
            let (w, h) = size_of(&m);
            self.applied.get_or_insert((w, h, scale_of(&m)));
            return true;
        }
        let init = get_text(&self.cfg, "virtual_initial_mode", "1280x720");
        let mode = init.split('@').next().and_then(parse_pair);
        let (w, h) = mode.unwrap_or((1280, 720));
        self.place(Some((w, h, 1.0)));
        self.workspace_rule(); // Hyprland did not reuse it for a re-added output
        self.own_rule(&init, 1.0);
        let out = self.hypr.ctl(&["output", "create", "headless", &self.vout]);
        for _ in 0..30 {
            if self.hypr.monitor(&self.vout).is_some() {
                self.applied = Some((w, h, 1.0));
                let at = by(self.position);
                log!("created virtual output {} at {at} ({out})", self.vout);
                return true;
            }
            if self.nap(Duration::from_millis(100)) {
                break;
            }
        }
        log!("could not create virtual output {}: {out:?}", self.vout);
        false
    }

    fn remove_virtual(&self, why: &str) {
        if self.hypr.monitor(&self.vout).is_some() {
            let out = self.hypr.ctl(&["output", "remove", &self.vout]);
            log!("removing virtual output {} ({why}): {out}", self.vout);
        }
        write_display_hint(&self.hints_dir, &self.vout, None);
    }

    /// The output for a new client, at the target refresh: a lingering one may be paced down.
    fn prepare(&mut self) -> bool {
        self.linger = None;
        self.save_local();
        self.out_hz = self.hz;
        self.pacer = self.adaptive.then(|| Pacer::new(self.hz, self.min_hz));
        if !self.ensure_virtual() {
            return false;
        }
        if let Some(m) = self.hypr.monitor(&self.vout) {
            self.position = position_of(&m);
        }
        self.set_refresh(self.hz, "new client");
        true
    }

    fn detached(&mut self) {
        self.attached = false;
        if !self.is_virtual() {
            return;
        }
        // Cursor first: Hyprland moves it itself once the output is removed.
        self.restore_local();
        if get_flag(&self.cfg, "own_desktop", false) {
            self.hypr.watching = None;
        }
        if get_flag(&self.cfg, "keep_virtual_output", false) {
            return;
        }
        let linger = get_num(&self.cfg, "linger_seconds", 20.0);
        if linger <= 0.0 {
            self.remove_virtual("client detached");
        } else {
            self.linger = Some(Instant::now() + seconds(linger));
        }
    }

    fn drop_stale(&mut self, why: &str) {
        if !get_flag(&self.cfg, "keep_virtual_output", false) && self.hypr.resolve() {
            self.remove_virtual(why);
        }
    }

    /// Every other output, to notice when a resize disturbed one.
    fn physical(&self) -> String {
        let mut rows: Vec<_> = self
            .hypr
            .monitors()
            .iter()
            .filter(|m| !self.is_remote(name_of(m)))
            .map(|m| {
                let (w, h) = size_of(m);
                let hz = get_num(m, "refreshRate", 0.0);
                let ((x, y), turn) = (position_of(m), get_int(m, "transform"));
                format!(
                    "{} {w}x{h}@{hz:.2} scale {} at {x}x{y} transform {turn}",
                    name_of(m),
                    g(scale_of(m))
                )
            })
            .collect();
        rows.sort();
        rows.join(", ")
    }

    /// Apply a mode and scale and wait for them; the size the output ended up with.
    fn set_mode(&mut self, w: i64, h: i64, scale: f64) -> Option<(i64, i64)> {
        self.applied = Some((w, h, scale));
        self.place(self.applied);
        self.own_rule(&format!("{w}x{h}"), scale);
        let (mut got, mut absent) = (None, 0);
        for _ in 0..30 {
            got = self.hypr.monitor(&self.vout).as_ref().map(size_of);
            absent = if got.is_none() { absent + 1 } else { 0 };
            // An output that was removed ends the wait: capture must stop before it moves to a physical one.
            if got == Some((w, h)) || absent == 2 || self.nap(Duration::from_millis(100)) {
                break;
            }
        }
        got
    }

    fn check_physical(&self, before: &str) {
        let after = self.physical();
        if before != after {
            log!("WARNING: local outputs changed during the virtual resize: {before} -> {after}");
        }
    }

    fn wayvnc_version(&mut self) -> Option<Version> {
        if self.wayvnc.is_none() {
            let argv = argv(&self.cfg);
            let binary = argv.first().map_or("/usr/bin/wayvnc", String::as_str);
            let cmd = [binary, "--version"];
            let done = support::run(&cmd, None, Some(Duration::from_secs(5)));
            let found = done.ok().filter(|d| !d.timed_out).and_then(|d| {
                parse_version(&String::from_utf8_lossy(&[d.stdout, d.stderr].concat()))
            });
            self.wayvnc = Some(found);
        }
        self.wayvnc.flatten()
    }

    fn describe_dpi(&self) -> String {
        self.dpi.map_or("none".into(), support::float_repr)
    }

    /// Apply the size a client asked for over RFB; xrdp already has the reply that promised it.
    fn resize(&mut self, link: &Link, asked: Size) {
        let (w, h) = (asked.0.into(), asked.1.into());
        if self.dpi.is_none() && get_flag(&self.cfg, "scale_dpi_hint", true) {
            self.dpi = xrdp_dpi_hint(60);
        }
        if self.dpi.is_some() {
            write_display_hint(&self.hints_dir, &self.vout, self.dpi);
        }
        let (want, info) = policy_scale(&self.cfg, w, h, self.dpi, &self.vout);
        let mut scale = want;
        if (want - 1.0).abs() > 1e-3 {
            if !get_flag(&self.cfg, "output_scale", true) {
                log!(
                    "policy scale {} not applied ([remote.rdp].output_scale = false)",
                    g(want)
                );
                scale = 1.0;
            } else if !scaled_capture_ok(self.wayvnc_version()) {
                log!(
                    "policy scale {} not applied: wayvnc {} exits on a scaled output (cursor capture); \
                     install the upstream build (automation/70-bake-wayvnc-upstream.sh)",
                    g(want),
                    show_version(self.wayvnc_version()));
                scale = 1.0;
            }
        }
        let before = self.physical();
        let got = self.set_mode(w, h, scale);
        if got != Some((w, h)) {
            let real = got.filter(|(w, h)| *w > 0 && *h > 0);
            let announced = link.with_server(|s, out| {
                // A newer request owns the target.
                s.target.take_if(|t| *t == asked)?;
                let shown = got.map_or(s.fb, |(w, h)| (w as u16, h as u16));
                s.inject(&eds_update(0, 0, shown), out);
                Some(())
            });
            if announced.flatten().is_some() {
                // Never push a mode Hyprland refused again.
                self.applied = real.map(|(w, h)| (w, h, scale)).or(self.applied);
                let is = got.map_or("absent".into(), by);
                log!(
                    "{} did not reach {w}x{h} (is {is}); announced the real size",
                    self.vout
                );
            }
            return;
        }
        link.with_server(|s, _| {
            if s.target.is_none_or(|t| t == asked) {
                (s.fb, s.target) = (asked, None);
            }
        });
        self.recenter(&format!("{w}x{h}"));
        self.check_physical(&before);
        let scale = self
            .hypr
            .monitor(&self.vout)
            .map_or(scale, |m| scale_of(&m));
        self.applied = Some((w, h, scale));
        let logical = [w, h].map(|px| (px as f64 / scale).round_ties_even());
        let (logical, at, dpi) = (by(logical.into()), by(self.position), self.describe_dpi());
        let (source, mobile) = (
            get_text(&info, "source", "?"),
            get_text(&info, "mobile", "?"),
        );
        let (vout, facing, scale, want) = (&self.vout, facing(w, h), g(scale), g(want));
        log!("{vout} now {w}x{h} {facing} at scale {scale} (logical {logical}, at {at}, policy {want} {source}, mobile {mobile}, dpi hint {dpi})");
    }

    // -- capture target, pacing and events

    fn mirror_output(&self) -> String {
        let named = get_text(&self.cfg, "output", "");
        if !named.trim().is_empty() {
            return named.trim().into();
        }
        let mut mons = self.hypr.monitors();
        mons.retain(|m| enabled(m) && name_of(m) != self.vout);
        let focused = mons.iter().find(|m| get_flag(m, "focused", false));
        focused.or(mons.first()).map_or("", name_of).into()
    }

    /// One window's delivered frames/s; not while a resize or a re-apply owns the mode.
    fn pace(&mut self, fps: f64) {
        if self.applied.is_none() || self.reapply.is_some() {
            return;
        }
        let hz = self
            .pacer
            .as_mut()
            .and_then(|p| p.update(fps, Instant::now()));
        let Some(hz) = hz.filter(|hz| *hz != self.out_hz) else {
            return;
        };
        let fps = g(fps);
        let why = if hz < self.out_hz {
            format!("pacing: the client takes {fps} frames/s")
        } else {
            format!("pacing: the client keeps up ({fps} frames/s)")
        };
        self.set_refresh(hz, &why);
    }

    fn event_action(&self, line: &str) -> Option<Act> {
        let (event, data) = line.trim().split_once(">>")?;
        let mut names = data.split(',');
        match event.strip_suffix("v2").unwrap_or(event) {
            "configreloaded" => Some(Act::Reload),
            "monitorremoved" if names.clone().any(|n| n == self.vout) => Some(Act::Gone),
            "monitorremoved" if names.any(|n| self.is_remote(n)) => Some(Act::Place("removed")),
            "monitoradded" if names.any(|n| self.is_remote(n)) => Some(Act::Place("added")),
            _ => None,
        }
    }

    /// Take the events that have arrived and schedule the re-apply they ask for.
    fn read_events(&mut self) -> Vec<Act> {
        let Some(events) = &mut self.events else {
            return Vec::new();
        };
        let Some(lines) = events.lines() else {
            self.events = None;
            return Vec::new();
        };
        let acts: Vec<_> = lines.iter().filter_map(|l| self.event_action(l)).collect();
        for act in &acts {
            match act {
                Act::Gone => {}
                Act::Reload => self.reapply_soon("Hyprland config reloaded".into(), true),
                Act::Place(what) => self.reapply_soon(format!("remote output {what}"), false),
            }
        }
        acts
    }

    fn events_fd(&self) -> (RawFd, i16) {
        let fd = self.events.as_ref().map_or(-1, |e| e.sock.as_raw_fd());
        (fd, libc::POLLIN)
    }

    fn due(&self) -> Option<Instant> {
        self.reapply
            .as_ref()
            .map(|r| r.due)
            .into_iter()
            .chain(self.linger)
            .min()
    }

    /// Do what is due: a re-apply step or the removal of an output nobody came back to.
    fn tick(&mut self) {
        let now = Instant::now();
        if self.linger.take_if(|at| *at <= now).is_some() && !self.attached {
            let seconds = g(get_num(&self.cfg, "linger_seconds", 20.0));
            self.remove_virtual(&format!("no client for {seconds}s"));
        }
        let Some(mut step) = self.reapply.take_if(|r| r.due <= now) else {
            return;
        };
        let restate = std::mem::take(&mut step.restate);
        if step.tries < 4 && self.put_back(&step.why, restate) {
            step.tries += 1;
            step.due = Instant::now() + Duration::from_millis(500);
            self.reapply = Some(step);
        } else if let (Some(link), Some(masked)) = (&self.link, step.masked) {
            link.with_server(|s, _| {
                if s.fb == masked {
                    s.target.take_if(|t| *t == masked);
                }
            });
        }
    }
}

fn facing(w: i64, h: i64) -> &'static str {
    if h > w {
        "portrait"
    } else {
        "landscape"
    }
}

fn show_version(version: Option<Version>) -> String {
    version.map_or("unknown".into(), |(a, b, c)| format!("{a}.{b}.{c}"))
}

fn until(due: Option<Instant>) -> Option<Duration> {
    due.map(|at| at.saturating_duration_since(Instant::now()))
}

// ---------------------------------------------------------------- xrdp sessions

struct Session {
    link: Arc<Link>,
    woken: UnixStream,
    relay: Option<JoinHandle<()>>,
    child: Child,
    target: String,
    extra: Vec<&'static str>,
    restarts: Vec<Instant>,
    stats: Stats,
    next_stats: Instant,
    last_log: Instant,
}

/// The xrdp side: one client at a time on a private socket, a new one replacing the last.
struct Server {
    display: Display,
    listener: UnixListener,
    session: Option<Session>,
}

impl Server {
    /// What ends the set-up of a session: a stop, or a newer client.
    fn abort(&self) -> [RawFd; 2] {
        [self.display.stop.as_raw_fd(), self.listener.as_raw_fd()]
    }

    fn aborted(&self, time: Duration) -> bool {
        let fds = self.abort().map(|fd| (fd, libc::POLLIN));
        wait(&fds, Some(time)).iter().any(|r| *r != 0)
    }

    fn spawn_wayvnc(&self, target: &str, extra: &[&str]) -> Option<(Child, UnixStream)> {
        let sock = get_text(&self.display.cfg, "vnc_sock", "");
        let _ = fs::remove_file(&sock);
        let argv = argv(&self.display.cfg);
        let (program, rest) = argv.split_first()?;
        let mut cmd = Command::new(program);
        cmd.args(rest).args(extra).args(["-o", target, &sock]);
        let mut child = match cmd.envs(&self.display.hypr.env).spawn() {
            Ok(child) => child,
            Err(e) => {
                log!("wayvnc did not start ({e})");
                return None;
            }
        };
        for _ in 0..100 {
            if let Ok(up) = UnixStream::connect(&sock) {
                return Some((child, up));
            }
            if !matches!(child.try_wait(), Ok(None)) || self.aborted(Duration::from_millis(100)) {
                break;
            }
        }
        log!("wayvnc did not start ({})", stop_child(&mut child));
        None
    }

    fn attach(&mut self, client: UnixStream) {
        if let Some(old) = self.session.take() {
            log!("new client attached; closing the previous one (the remote display stays)");
            self.close(old, None);
        }
        self.display.attached = true;
        match self.open(&client) {
            Ok(session) => self.session = session,
            Err(reason) => fail_client(&client, reason),
        }
        if self.session.is_none() {
            self.display.detached();
        }
    }

    /// Ok(None) when the client already has its answer, Err with the reason it gets otherwise.
    fn open(&mut self, client: &UnixStream) -> Result<Option<Session>, &'static str> {
        let started = Instant::now();
        let display = &mut self.display;
        let is_virtual = display.is_virtual();
        if !display.hypr.resolve() {
            return Err("no live Hyprland session");
        }
        let target = if !is_virtual {
            display.mirror_output()
        } else if display.prepare() {
            display.vout.clone()
        } else {
            return Err("could not create the remote display");
        };
        if target.is_empty() {
            return Err("no output to share");
        }
        let argv = argv(&display.cfg);
        let scaled_ok = is_virtual && scaled_capture_ok(display.wayvnc_version());
        let overlay = overlay_cursor(&display.cfg, &argv, scaled_ok);
        // wayvnc's own resizing goes through wlr-output-management, which lists every output again
        // and so replaced the physical monitor's rule: the bridge resizes instead.
        let mut extra = vec!["--disable-resizing"];
        if overlay && !argv.iter().any(|a| a == "--render-cursor" || a == "-r") {
            extra.push("--render-cursor");
        }
        // Starting the person's own desktop can take longer than the 30 s looked back.
        let since = 30 + started.elapsed().as_secs();
        display.dpi = is_virtual.then(|| xrdp_dpi_hint(since)).flatten();
        let Some((mut child, up)) = self.spawn_wayvnc(&target, &extra) else {
            return Err("live desktop capture did not start");
        };
        let setup = Setup {
            until: Instant::now() + Duration::from_secs(15),
            abort: &self.abort(),
        };
        let ready = setup.session(client, &up).unwrap_or_else(|e| {
            log!("handshake failed: {e}");
            false
        });
        let session = ready.then(|| self.start(client, up, overlay)).transpose();
        let (link, woken, relay) = match session {
            Ok(Some(parts)) => parts,
            other => {
                if let Err(e) = other {
                    log!("session not started: {e}");
                }
                stop_child(&mut child);
                return Ok(None);
            }
        };
        log!(
            "client attached ({}: {target}, wayvnc pid {}, pointer {})",
            self.display.mode,
            child.id(),
            if overlay {
                "drawn into the frames"
            } else {
                "as the RFB cursor"
            }
        );
        let now = Instant::now();
        Ok(Some(Session {
            link,
            woken,
            relay: Some(relay),
            child,
            target,
            extra,
            restarts: Vec::new(),
            stats: Stats::new(now),
            next_stats: now + STATS_WINDOW,
            last_log: now,
        }))
    }

    /// Hand both connections to a relay thread.
    fn start(
        &mut self,
        client: &UnixStream,
        up: UnixStream,
        overlay: bool,
    ) -> io::Result<(Arc<Link>, UnixStream, JoinHandle<()>)> {
        let display = &mut self.display;
        let is_virtual = display.is_virtual();
        let size = |m: Json| (get_int(&m, "width") as u16, get_int(&m, "height") as u16);
        let server =
            is_virtual.then(|| ServerStream::new(display.hypr.monitor(&display.vout).map(size)));
        let align = get_num(&display.cfg, "size_align", 0.0) as u16;
        let (wake_relay, relay_end) = UnixStream::pair()?;
        let (wake_control, control_end) = UnixStream::pair()?;
        for end in [&wake_relay, &relay_end, &wake_control, &control_end, &up] {
            end.set_nonblocking(true)?;
        }
        let client = client.try_clone()?;
        client.set_nonblocking(true)?;
        let link = Arc::new(Link {
            flow: Mutex::new(Flow {
                client: ClientStream {
                    align: if is_virtual { align } else { 0 },
                    drop_cursor: overlay,
                    ..Default::default()
                },
                server,
                up: Some(up),
                down: false,
                to_client: Vec::new(),
                to_server: Vec::new(),
                bytes: 0,
                ended: None,
            }),
            wake_relay,
            wake_control,
        });
        let shared = Arc::clone(&link);
        let thread = std::thread::Builder::new()
            .name("rfb-relay".into())
            .spawn(move || relay(&shared, &client, &relay_end))?;
        if is_virtual {
            display.link = Some(Arc::clone(&link));
            display.events = display.hypr.events();
        }
        Ok((link, control_end, thread))
    }

    /// End a session; `why` is None when a new client replaces it.
    fn close(&mut self, mut session: Session, why: Option<&str>) {
        let pointer = {
            let mut flow = session.link.lock();
            flow.ended.get_or_insert("closed");
            flow.client.pointer
        };
        nudge(&session.link.wake_relay);
        if let Some(relay) = session.relay.take() {
            let _ = relay.join();
        }
        let display = &mut self.display;
        display.remote_pointer |= pointer && display.is_virtual();
        (display.link, display.events, display.reapply) = (None, None, None);
        if session.stats.start.elapsed() > Duration::from_secs(1) {
            log!(
                "attach stats: peak {} frames/s delivered (target {} Hz, pacing {}, refresh at detach {} Hz)",
                g(session.stats.peak),
                display.hz,
                display.pacing(),
                display.out_hz);
        }
        if let Some(why) = why {
            log!("session ended: {why}");
            log!("client detached");
        }
        stop_child(&mut session.child);
    }

    /// Serve what the relay, Hyprland and the clock asked for; Err with why the session is over.
    fn step(&mut self, s: &mut Session) -> Result<(), &'static str> {
        drain(&s.woken);
        let (ended, asked, down) = {
            let mut flow = s.link.lock();
            let down = std::mem::take(&mut flow.down);
            (flow.ended, flow.client.resize.take(), down)
        };
        if let Some(why) = ended {
            return Err(why);
        }
        self.check_events(s)?;
        if let Some(size) = asked {
            self.display.resize(&s.link, size);
        }
        if down {
            self.recover(s)?;
        }
        if s.next_stats <= Instant::now() {
            self.sample(s);
        }
        Ok(())
    }

    /// Stop capture the moment the output is removed: wayvnc would fall back to a physical one.
    fn check_events(&mut self, s: &mut Session) -> Result<(), &'static str> {
        let display = &mut self.display;
        if !display.is_virtual() {
            return Ok(());
        }
        let gone = match display.events {
            Some(_) => display.read_events().contains(&Act::Gone),
            None => display.hypr.monitor(&display.vout).is_none(),
        };
        if !gone {
            return Ok(());
        }
        let _ = s.child.kill();
        log!(
            "{} was removed; stopping capture before wayvnc can fall back",
            display.vout
        );
        Err("output removed")
    }

    /// wayvnc died while xrdp is connected: start it again without xrdp noticing.
    fn recover(&mut self, s: &mut Session) -> Result<(), &'static str> {
        const LOST: &str = "wayvnc closed";
        log!(
            "wayvnc exited ({}) while the client is attached; restarting it, xrdp stays connected",
            stop_child(&mut s.child)
        );
        let limit = get_num(&self.display.cfg, "wayvnc_restarts", 5.0).max(0.0) as usize;
        loop {
            s.restarts
                .retain(|at| at.elapsed() < Duration::from_secs(60));
            let tried = s.restarts.len();
            if tried >= limit {
                log!(
                    "wayvnc failed {tried} time(s) within 60 s ([remote.rdp].wayvnc_restarts = {limit}); ending the session");
                return Err(LOST);
            }
            s.restarts.push(Instant::now());
            let pause = Duration::from_millis(250 * (tried as u64 + 1)).min(Duration::from_secs(2));
            if self.aborted(pause) {
                return Err(LOST);
            }
            if let Some(why) = s.link.lock().ended {
                return Err(why);
            }
            self.check_events(s)?;
            if self.restart(s) {
                return Ok(());
            }
        }
    }

    fn restart(&mut self, s: &mut Session) -> bool {
        let Some((child, up)) = self.spawn_wayvnc(&s.target, &s.extra) else {
            return false;
        };
        s.child = child;
        let setup = Setup {
            until: Instant::now() + Duration::from_secs(10),
            abort: &self.abort(),
        };
        let ready = setup.restarted(&up).and_then(|size| {
            up.set_nonblocking(true)
                .map(|()| size)
                .map_err(|e| e.to_string())
        });
        let (sw, sh) = match ready {
            Ok(size) => size,
            Err(e) => {
                log!("restarted wayvnc handshake failed: {e}");
                stop_child(&mut s.child);
                return false;
            }
        };
        let display = &self.display;
        let real = display.hypr.monitor(&display.vout).map_or((sw, sh), |m| {
            (get_int(&m, "width") as u16, get_int(&m, "height") as u16)
        });
        let mut flow = s.link.lock();
        let Flow {
            client,
            server: Some(server),
            to_client,
            to_server,
            ..
        } = &mut *flow
        else {
            return false;
        };
        if server.target.is_none() && real != server.fb {
            // The output changed meanwhile: xrdp fits the client to it.
            server.fb = real;
            server.inject(&eds_update(0, 0, real), to_client);
        }
        if server.target.is_none() && (sw, sh) != server.fb {
            server.target = Some(server.fb); // hides a logical size until wayvnc reports the real one
        }
        let fb = server.fb;
        to_server.extend(&client.pixel_format);
        to_server.extend(&client.encodings);
        to_server.extend([3, 0, 0, 0, 0, 0]);
        to_server.extend(sw.min(fb.0).max(1).to_be_bytes());
        to_server.extend(sh.min(fb.1).max(1).to_be_bytes());
        flow.up = Some(up);
        drop(flow);
        nudge(&s.link.wake_relay);
        let (pid, theirs, ours) = (s.child.id(), by((sw, sh)), by(fb));
        log!("wayvnc restarted (pid {pid}, server {theirs}, client {ours}); full update requested");
        true
    }

    fn sample(&mut self, s: &mut Session) {
        let now = Instant::now();
        s.next_stats = now + STATS_WINDOW;
        let (frames, requests, bytes, settled) = {
            let flow = s.link.lock();
            let server = flow.server.as_ref();
            (
                server.map(|v| v.updates),
                flow.client.requests,
                flow.bytes,
                server.is_some_and(|v| !v.raw && v.target.is_none()),
            )
        };
        let st = &mut s.stats;
        st.sample(now, frames.unwrap_or(0), requests, bytes);
        let display = &mut self.display;
        if settled {
            display.pace(st.fps);
        }
        let since = now.duration_since(st.start).as_secs_f64();
        let time = SystemTime::now().duration_since(UNIX_EPOCH);
        let count = |n: u64| Json::Int(n as i64);
        let doc = dict(vec![
            ("output", Json::Str(s.target.clone())),
            ("target_hz", Json::Int(display.hz)),
            ("output_hz", Json::Int(display.out_hz)),
            ("pacing", Json::Str(display.pacing().into())),
            ("since", Json::Float((since * 10.0).round() / 10.0)),
            ("frames", frames.map_or(Json::Null, count)),
            ("requests", count(requests)),
            ("bytes", count(bytes)),
            ("peak_fps", Json::Float(st.peak)),
            ("time", Json::Float(time.map_or(0.0, |t| t.as_secs_f64()))),
            ("fps", Json::Float(st.fps)),
            ("requests_per_s", Json::Float(st.requests)),
            ("mb_per_s", Json::Float(st.mb)),
        ]);
        write_stats(&get_text(&display.cfg, "runtime_dir", ""), &doc);
        let every = get_num(&display.cfg, "stats_seconds", 60.0).max(0.0);
        if every > 0.0 && now.duration_since(s.last_log).as_secs_f64() >= every {
            s.last_log = now;
            log!(
                "stats {}: {} frames/s delivered (target {}, refresh {}), {} requests/s, {} MB/s",
                s.target,
                g(st.fps),
                display.hz,
                display.out_hz,
                g(st.requests),
                g(st.mb)
            );
        }
    }

    fn run(&mut self) {
        loop {
            let session = self.session.as_ref();
            let mut due = self.display.due();
            if let Some(s) = session {
                due = due.into_iter().chain([s.next_stats]).min();
                if self.display.is_virtual() && self.display.events.is_none() {
                    // No event socket: look at the outputs instead.
                    let poll = Instant::now() + Duration::from_millis(500);
                    due = due.into_iter().chain([poll]).min();
                }
            }
            let fds = [
                (self.display.stop.as_raw_fd(), libc::POLLIN),
                (self.listener.as_raw_fd(), libc::POLLIN),
                (session.map_or(-1, |s| s.woken.as_raw_fd()), libc::POLLIN),
                self.display.events_fd(),
            ];
            let ready = wait(&fds, until(due));
            if ready[0] != 0 {
                break;
            }
            if ready[1] != 0 {
                if let Ok((client, _)) = self.listener.accept() {
                    self.attach(client);
                }
                continue;
            }
            if let Some(mut session) = self.session.take() {
                match self.step(&mut session) {
                    Ok(()) => self.session = Some(session),
                    Err(why) => {
                        self.close(session, Some(why));
                        self.display.detached();
                    }
                }
            }
            self.display.tick();
        }
        if let Some(session) = self.session.take() {
            self.close(session, Some("service stopping"));
            self.display.detached();
        }
        self.display.linger = None;
        if self.display.is_virtual() {
            self.display.drop_stale("service stopping");
        }
    }
}

fn serve(cfg: Json, stop: OwnedFd) -> support::Outcome<()> {
    for key in ["runtime_dir", "listen", "vnc_sock", "wayvnc_argv"] {
        if cfg.get(key).is_none() {
            return Err(format!("the config has no {key}").into());
        }
    }
    let listen = get_text(&cfg, "listen", "");
    let hints = get_text(&cfg, "runtime_dir", "");
    let mut display = Display::new(cfg, hints, stop);
    display.drop_stale("stale from a previous run");
    let _ = fs::remove_file(&listen);
    // SAFETY: umask cannot fail, and the relay thread, which creates no files, is not running yet.
    let old = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(&listen);
    // SAFETY: as above.
    unsafe { libc::umask(old) };
    let listener = listener.map_err(|e| format!("{listen}: {e}"))?;
    fs::set_permissions(&listen, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let output = match display.is_virtual() {
        true => format!(", virtual output {}", display.vout),
        false => String::new(),
    };
    log!("listening on {listen} (mode {}{output})", display.mode);
    if display.is_virtual() {
        let version = display.wayvnc_version();
        let primary = get_text(&display.cfg, "primary_output", "");
        log!(
            "wayvnc {} {}: scaled remote output {}; attach {} of {}",
            argv(&display.cfg).first().map_or("?", String::as_str),
            show_version(version),
            if scaled_capture_ok(version) {
                "supported"
            } else {
                "NOT supported (scale stays 1; build automation/70-bake-wayvnc-upstream.sh)"
            },
            get_text(&display.cfg, "virtual_attach", "below-center"),
            if primary.is_empty() {
                "the local output at 0,0"
            } else {
                &primary
            }
        );
    }
    let mut server = Server {
        display,
        listener,
        session: None,
    };
    server.run();
    let _ = fs::remove_file(&listen);
    Ok(())
}

// ---------------------------------------------------------------- display service (native server)

fn refused(error: impl Into<String>) -> Json {
    dict(vec![
        ("ok", Json::Bool(false)),
        ("error", Json::Str(error.into())),
    ])
}

/// The output policy for the native RDP server: one JSON request per line, answered with its "id";
/// events have none. Capture, encoding and input are the server's own.
struct Service {
    display: Display,
    mirror: String,
    device_rules: Vec<String>,
    done: bool,
}

impl Service {
    /// The output this service hands out: the remote one, or the shared physical one.
    fn output(&self) -> &str {
        match self.display.is_virtual() {
            true => &self.display.vout,
            false => &self.mirror,
        }
    }

    fn applied_doc(&self) -> Json {
        let Some(m) = self.display.hypr.monitor(self.output()) else {
            return refused(format!("{} not present", self.display.vout));
        };
        let ((w, h), (x, y)) = (size_of(&m), position_of(&m));
        let refresh = Some(get_num(&m, "refreshRate", 0.0)).filter(|r| *r != 0.0);
        let hz = refresh.map_or(self.display.out_hz, |r| r.round_ties_even() as i64);
        dict(vec![
            ("ok", Json::Bool(true)),
            ("output", Json::Str(name_of(&m).into())),
            ("width", Json::Int(w)),
            ("height", Json::Int(h)),
            ("scale", Json::Float(scale_of(&m))),
            ("x", Json::Int(x)),
            ("y", Json::Int(y)),
            ("hz", Json::Int(hz)),
        ])
    }

    fn device_rule(&self, name: &str) -> bool {
        self.display.hypr.eval(&format!(
            "hl.device({{name = {}, output = {}}})",
            lua_str(name),
            lua_str(self.output())
        ))
    }

    fn apply_layout(&mut self, mut w: i64, mut h: i64, dpi: Option<f64>) -> Json {
        if !self.display.is_virtual() {
            return self.applied_doc();
        }
        let d = &mut self.display;
        let align = get_num(&d.cfg, "size_align", 0.0) as i64;
        if align > 1 {
            let down = |v: i64| align.max(v - v.rem_euclid(align));
            (w, h) = (down(w), down(h));
        }
        // H.264 4:2:0 needs even sizes.
        (w, h) = (w - w.rem_euclid(2), h - h.rem_euclid(2));
        if dpi.is_some() {
            d.dpi = dpi;
            write_display_hint(&d.hints_dir, &d.vout, dpi);
        }
        let (want, info) = policy_scale(&d.cfg, w, h, d.dpi, &d.vout);
        let scale = if get_flag(&d.cfg, "output_scale", true) {
            want
        } else {
            1.0
        };
        let before = d.physical();
        let got = d.set_mode(w, h, scale);
        d.recenter(&format!("{w}x{h}"));
        d.check_physical(&before);
        if let Some(m) = d.hypr.monitor(&d.vout) {
            let (w, h) = size_of(&m);
            d.applied = Some((w, h, scale_of(&m)));
        }
        if got != Some((w, h)) {
            let is = got.map_or("absent".into(), by);
            log!("{} did not reach {w}x{h} (is {is})", d.vout);
        }
        let doc = self.applied_doc();
        let d = &self.display;
        let shown = |a: &str, b: &str| by((get_text(&doc, a, "?"), get_text(&doc, b, "?")));
        let (vout, facing, size) = (&d.vout, facing(w, h), shown("width", "height"));
        let (scale, at) = (get_text(&doc, "scale", "?"), shown("x", "y"));
        let (want, source, dpi) = (g(want), get_text(&info, "source", "?"), d.describe_dpi());
        log!("{vout} now {size} {facing} at scale {scale} (policy {want} {source}, dpi hint {dpi}) at {at}");
        doc
    }

    fn attach(&mut self, w: i64, h: i64) -> Result<Json, Json> {
        let d = &mut self.display;
        if !d.hypr.resolve() {
            return Err(refused("no live Hyprland session"));
        }
        if d.is_virtual() {
            if !d.prepare() {
                return Err(refused("could not create the remote display"));
            }
        } else {
            self.mirror = d.mirror_output();
            if self.mirror.is_empty() {
                return Err(refused("no output to share"));
            }
        }
        d.attached = true;
        d.remote_pointer = true; // input is not seen here: the cursor's place decides at detach
        if d.events.is_none() {
            d.events = d.hypr.events();
        }
        Ok(self.apply_layout(w, h, None))
    }

    fn detach(&mut self) {
        self.display.events = None;
        self.display.detached();
    }

    /// Err is a refusal, answered like any other reply.
    fn handle(&mut self, req: &Json) -> Result<Json, Json> {
        let number = |key: &str, default: f64| match req.get(key) {
            None => Ok(default),
            Some(value) => num(value)
                .map(|n| n.clamp(-1e9, 1e9))
                .ok_or_else(|| refused(format!("bad {key}"))),
        };
        let ok = |key: &str, value: Json| dict(vec![("ok", Json::Bool(true)), (key, value)]);
        let d = &mut self.display;
        match req.get("op").and_then(Json::as_str).unwrap_or_default() {
            "hello" => {
                return Ok(dict(vec![
                    ("ok", Json::Bool(true)),
                    ("service", Json::Str("mios-rdp display".into())),
                    ("version", Json::Int(1)),
                    ("mode", Json::Str(d.mode.clone())),
                    ("output", Json::Str(d.vout.clone())),
                    ("target_hz", Json::Int(d.hz)),
                    ("pacing", Json::Str(d.pacing().into())),
                ]))
            }
            "attach" => {
                let (w, h) = (number("width", 1280.0)?, number("height", 720.0)?);
                return self.attach(w as i64, h as i64);
            }
            "layout" if !d.attached => return Err(refused("not attached")),
            "layout" => {
                let (w, h) = (number("width", 0.0)?, number("height", 0.0)?);
                let dpi = req.get("dpi").and_then(num).filter(|d| *d != 0.0);
                return Ok(self.apply_layout(w as i64, h as i64, dpi));
            }
            "pace" => {
                let fps = number("fps", 0.0)?;
                if d.is_virtual() {
                    d.pace(fps);
                }
            }
            "refresh" => {
                let hz = (number("hz", d.hz as f64)? as i64).min(d.hz).max(d.min_hz);
                if d.is_virtual() && d.applied.is_some() {
                    d.set_refresh(hz, &get_text(req, "why", "server request"));
                    if let Some(pacer) = &mut d.pacer {
                        pacer.hz = hz;
                    }
                }
            }
            "device_rule" => {
                let name = get_text(req, "name", "");
                if !device_name(&name) {
                    return Err(refused(format!("bad device name {name:?}")));
                }
                let applied = self.device_rule(&name);
                if applied && !self.device_rules.contains(&name) {
                    self.device_rules.push(name);
                }
                return Ok(ok("applied", Json::Bool(applied)));
            }
            "detach" => return Ok(dict(vec![("ok", Json::Bool(true))])),
            "quit" => {
                self.shutdown();
                return Ok(ok("quit", Json::Bool(true)));
            }
            op => return Err(refused(format!("unknown op {op:?}"))),
        }
        Ok(ok("hz", Json::Int(self.display.out_hz)))
    }

    fn shutdown(&mut self) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        self.detach();
        self.display.linger = None;
        if self.display.is_virtual() {
            self.display.drop_stale("service stopping");
        }
    }

    /// Answer one line; false when the service is done or the server no longer reads.
    fn answer(&mut self, line: &str, out: &mut dyn Write) -> bool {
        let Ok(req @ Json::Dict(_)) = Json::parse(line) else {
            return true;
        };
        let mut reply = self.handle(&req).unwrap_or_else(|refusal| refusal);
        if let Json::Dict(rows) = &mut reply {
            rows.push(("id".into(), req.get("id").cloned().unwrap_or(Json::Null)));
        }
        let sent = emit(out, &reply);
        let op = req.get("op").and_then(Json::as_str);
        if op == Some("detach") {
            self.detach(); // after the reply: the server does not wait for the clean-up
        }
        sent && !self.done
    }

    fn follow_events(&mut self, out: &mut dyn Write) {
        for act in self.display.read_events() {
            if act == Act::Gone {
                let vout = self.display.vout.clone();
                log!("{vout} was removed");
                let event = vec![
                    ("event", Json::Str("gone".into())),
                    ("output", Json::Str(vout)),
                ];
                emit(out, &dict(event));
            } else if act == Act::Reload {
                for name in &self.device_rules {
                    self.device_rule(name);
                }
                emit(out, &dict(vec![("event", Json::Str("reapplied".into()))]));
            }
        }
    }

    fn run(&mut self, mut input: fs::File, out: &mut dyn Write) {
        let mut buf = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let fds = [
                (self.display.stop.as_raw_fd(), libc::POLLIN),
                (input.as_raw_fd(), libc::POLLIN),
                self.display.events_fd(),
            ];
            let ready = wait(&fds, until(self.display.due()));
            if ready[0] != 0 {
                break;
            }
            if ready[2] != 0 {
                self.follow_events(out);
            }
            if ready[1] != 0 {
                let len = match input.read(&mut chunk) {
                    Err(e) if blocked(&e) => continue,
                    read => read.unwrap_or(0),
                };
                buf.extend(&chunk[..len]);
                if len == 0 && !buf.is_empty() {
                    buf.push(b'\n'); // the last request may lack its line end
                }
                for line in take_lines(&mut buf) {
                    if !self.answer(&line, out) {
                        return self.shutdown();
                    }
                }
                if len == 0 || buf.len() > MAX_LINE {
                    break;
                }
            }
            self.display.tick();
        }
        self.shutdown();
    }
}

/// A device name as Hyprland spells it, safe inside a rule.
fn device_name(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=64).contains(&name.len())
        && name.bytes().next().is_some_and(plain)
        && name.bytes().all(|b| plain(b) || b"._()-".contains(&b))
}

fn emit(out: &mut dyn Write, doc: &Json) -> bool {
    writeln!(out, "{}", doc.dumps(false, true))
        .and_then(|()| out.flush())
        .is_ok()
}

fn display_service(cfg: Json, stop: OwnedFd) -> support::Outcome<()> {
    if cfg.get("runtime_dir").is_none() {
        return Err("the config has no runtime_dir".into());
    }
    let own = cfg.get("hints_dir").filter(|v| truthy(v)).map(text);
    let hints = own.unwrap_or_else(|| get_text(&cfg, "runtime_dir", ""));
    let mut display = Display::new(cfg, hints, stop);
    if display.is_virtual() {
        display.drop_stale("stale from a previous run");
    }
    log!(
        "display service for {} (mode {}, target {} Hz, pacing {})",
        display.vout,
        display.mode,
        display.hz,
        display.pacing()
    );
    let input = std::os::fd::AsFd::as_fd(&io::stdin()).try_clone_to_owned()?;
    let mut service = Service {
        display,
        mirror: String::new(),
        device_rules: Vec::new(),
        done: false,
    };
    service.run(input.into(), &mut io::stdout());
    Ok(())
}

/// The write end `on_stop` reports to.
static STOP: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_stop(_signal: libc::c_int) {
    // SAFETY: write is async-signal-safe, and the descriptor stays open for the process's life.
    unsafe { libc::write(STOP.load(Ordering::Relaxed), [1u8].as_ptr().cast(), 1) };
}

/// A descriptor that becomes readable at SIGTERM or SIGINT, which no longer end the process. A
/// handler and not signalfd: a blocked signal would stay blocked in wayvnc.
fn stop_signals() -> io::Result<OwnedFd> {
    let (read, write) = UnixStream::pair()?;
    STOP.store(write.into_raw_fd(), Ordering::Relaxed);
    let handler = on_stop as extern "C" fn(libc::c_int);
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only calls write.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
    Ok(read.into())
}

const USAGE: &str = "usage: mios-rdp-rfb-bridge [-h] --config CONFIG [--display-service]";

fn main(args: &[String]) -> i32 {
    let (mut config, mut service) = (None, false);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "{USAGE}\n\n  --config CONFIG    JSON written by mios-rdp vnc (or mios-rdp native)\n  \
                     --display-service  serve the remote-output policy to mios-rdp-server as JSON lines on stdin/stdout"
                );
                return 0;
            }
            "--display-service" => service = true,
            "--config" => config = rest.next().cloned(),
            other => match other.strip_prefix("--config=") {
                Some(path) => config = Some(path.into()),
                None => {
                    log!("unrecognized argument {other}\n{USAGE}");
                    return 2;
                }
            },
        }
    }
    let Some(config) = config else {
        log!("--config is required\n{USAGE}");
        return 2;
    };
    let start = || -> support::Outcome<i32> {
        let raw = fs::read_to_string(&config).map_err(|e| format!("{config}: {e}"))?;
        let cfg = Json::parse(&raw).map_err(|e| format!("{config}: {e}"))?;
        let vout = get_text(&cfg, "virtual_output", "");
        if get_text(&cfg, "mode", "") == "virtual" && !vout.starts_with("HEADLESS-") {
            log!("virtual_output must start with HEADLESS- (wayvnc resizes only headless outputs)");
            return Ok(2);
        }
        let stop = stop_signals()?;
        if service {
            display_service(cfg, stop)?;
        } else {
            serve(cfg, stop)?;
        }
        Ok(0)
    };
    start().unwrap_or_else(|e| {
        log!("{e}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOUT: &str = "HEADLESS-MIOS-RDP";
    /// The header of a FramebufferUpdate with two rects.
    const TWO_RECTS: &[u8] = &[0, 0, 0, 2];

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    /// The server side after wayvnc's ServerInit for a 30x20 screen.
    fn server() -> ServerStream {
        let mut server = ServerStream::new(Some((30, 20)));
        let mut init = vec![0, 30, 0, 20, 32];
        init.resize(24, 0);
        let mut out = Vec::new();
        server.feed(&init, &mut out);
        assert_eq!(out.split_off(24), eds_update(0, 0, (30, 20)));
        server
    }

    /// A session's link, with the ends that wake the relay and the control thread.
    fn link(up: Option<UnixStream>) -> (Arc<Link>, UnixStream, UnixStream) {
        let (wake_relay, relay_end) = UnixStream::pair().unwrap();
        let (wake_control, control) = UnixStream::pair().unwrap();
        for end in [&wake_relay, &relay_end, &wake_control] {
            end.set_nonblocking(true).unwrap();
        }
        let link = Arc::new(Link {
            flow: Mutex::new(Flow {
                client: ClientStream::default(),
                server: Some(server()),
                up,
                down: false,
                to_client: Vec::new(),
                to_server: Vec::new(),
                bytes: 0,
                ended: None,
            }),
            wake_relay,
            wake_control,
        });
        (link, relay_end, control)
    }

    /// Complete framebuffer updates, read as strictly as xrdp does: how many there are.
    fn frames(mut data: &[u8], fb: Size) -> usize {
        let mut count = 0;
        while !data.is_empty() {
            assert_eq!(data[0], 0);
            let rects = be16(data, 2);
            data = &data[4..];
            for _ in 0..rects {
                let (x, y, w, h) = (be16(data, 0), be16(data, 2), be16(data, 4), be16(data, 6));
                assert!(x + w <= fb.0 && y + h <= fb.1);
                assert_eq!(be32(data, 8) as i32, ENC_RAW);
                data = &data[12 + w as usize * h as usize * 4..];
            }
            count += 1;
        }
        count
    }

    #[test]
    fn rfb_streams_stay_framed_through_resizes_and_a_lost_upstream() {
        let feed = |client: &mut ClientStream, shown: &mut ServerStream, data: &[u8]| {
            let (mut up, mut down) = (Vec::new(), Vec::new());
            let fed = client.feed(data, Some(shown), &mut up, &mut down);
            fed.map(|()| (up, down))
        };
        let mut shown = server();
        let mut client = ClientStream {
            align: 4,
            ..Default::default()
        };
        let mut resize = vec![251, 0, 0, 101, 0, 50, 1, 0];
        resize.resize(24, 0);
        let refused = |why: &str| Err(format!("{why}; closing the connection"));
        for (label, data, want) in [
            (
                "ClientInit and half a pointer message",
                vec![1, 5, 0, 0xff],
                Ok((vec![1], vec![])),
            ),
            (
                "the other half, for a pointer at -5,300",
                vec![0xfb, 1, 44],
                Ok((vec![5, 0, 0, 0, 0, 19], vec![])),
            ),
            ("resize", resize, Ok((vec![], eds_update(1, 0, (100, 48))))),
            (
                "unknown type",
                vec![99],
                refused("unknown client message type 99"),
            ),
            (
                "endless clipboard",
                vec![6, 0, 0, 0, 0x7f, 0, 0, 0],
                refused("client message of 2130706440 bytes refused"),
            ),
        ] {
            let fed = feed(&mut client, &mut shown, &data);
            if fed.is_err() {
                client.buf.clear();
            }
            assert_eq!(fed, want, "{label}");
        }
        let asked = Some((100, 48));
        assert_eq!((shown.target, client.resize), (asked, asked));

        // Known messages pass verbatim however they are split: two keys, a request, a pointer.
        let key = [4u8, 1, 0, 0, 0, 0, 0, 0x61];
        let mut messages = [key, [4, 0, 0, 0, 0, 0, 0, 0x61]].concat();
        messages.extend([3, 1, 0, 0, 0, 0, 0, 30, 0, 20, 5, 1, 0, 10, 0, 19]);
        for size in [1, 3, messages.len()] {
            let (mut client, mut shown) = (ClientStream::default(), server());
            let init = feed(&mut client, &mut shown, &[1]);
            assert_eq!(init, Ok((vec![1], vec![])));
            let mut out = Vec::new();
            for part in messages.chunks(size) {
                out.extend(feed(&mut client, &mut shown, part).unwrap().0);
            }
            assert_eq!(out, messages, "in pieces of {size}");
            assert_eq!((client.pointer, client.requests), (true, 1));
            // An unknown type never falls back to passing bytes through.
            for data in [&[0x7f, 4, 0, 0][..], &messages[..8]] {
                assert!(feed(&mut client, &mut shown, data).is_err());
            }
        }

        let (mut client, mut shown) = (ClientStream::default(), server());
        shown.fb = (1100, 2080);
        let mut moves = vec![1];
        let mut clamped = vec![1];
        for ((x, y), (cx, cy)) in [((-5i16, 3000i16), (0u16, 2079u16)), ((5000, -1), (1099, 0))] {
            moves.extend([[5, 0], x.to_be_bytes(), y.to_be_bytes()].concat());
            clamped.extend([[5, 0], cx.to_be_bytes(), cy.to_be_bytes()].concat());
        }
        let (up, _) = feed(&mut client, &mut shown, &moves).unwrap();
        assert_eq!(up, clamped, "pointers are clamped on both sides");

        // Cursor encodings are dropped only when wayvnc draws the pointer in.
        let encodings = |list: &[i32]| {
            let mut out = vec![2, 0, 0, list.len() as u8];
            out.extend(list.iter().flat_map(|e| e.to_be_bytes()));
            out
        };
        let asked = encodings(&[0, 1, ENC_CURSOR, ENC_XCURSOR, ENC_DESKTOP_SIZE, ENC_EDS]);
        let kept = encodings(&[0, 1, ENC_DESKTOP_SIZE, ENC_EDS]);
        for (drop_cursor, want) in [(true, kept), (false, asked.clone())] {
            let mut client = ClientStream {
                drop_cursor,
                ..Default::default()
            };
            let data = [&[1], &asked[..], &key].concat();
            let (up, _) = feed(&mut client, &mut server(), &data).unwrap();
            assert_eq!(up, [&[1], &want[..], &key].concat());
            assert_eq!(client.encodings, want, "what a restarted wayvnc gets");
        }

        // A logical size wayvnc announces is shown as the real one until the real one arrives.
        let real = (1100, 2080);
        let mut shown = ServerStream::new(Some(real));
        let mut init = [440u16.to_be_bytes(), 832u16.to_be_bytes()].concat();
        init.resize(24, 0);
        for (label, data, at, target) in [
            ("init", init, 0, Some(real)),
            ("stale", eds_update(0, 0, (440, 832)), 8, Some(real)),
            ("real", eds_update(0, 0, real), 8, None),
        ] {
            let mut out = Vec::new();
            shown.feed(&data, &mut out);
            assert_eq!((be16(&out, at), be16(&out, at + 2)), real, "{label}");
            assert_eq!(shown.target, target, "{label}");
        }

        // Pixels of the old size are replaced until the new size arrives.
        let (mut shown, mut out) = (server(), Vec::new());
        shown.target = Some((10, 10));
        let old_pixels = rect(8, 0, 4, 1, ENC_RAW);
        let new_size = rect(0, 0, 30, 20, ENC_DESKTOP_SIZE);
        for byte in [TWO_RECTS, &old_pixels, &[7; 16], &new_size].concat() {
            shown.feed(&[byte], &mut out);
        }
        let told = eds_update(0, 0, (10, 10)).split_off(4);
        assert_eq!(out, [TWO_RECTS, &shown.filler(), &told].concat());
        assert!(shown.boundary());

        // An update cut short by a dead wayvnc is completed before anything else is sent.
        let (mut cut, mut out) = (server(), Vec::new());
        let half = [TWO_RECTS, &rect(0, 0, 4, 4, ENC_RAW), &[7; 20]].concat();
        cut.feed(&half, &mut out);
        cut.inject(b"later", &mut out);
        assert!(cut.resync(&mut out));
        let want = [&half[..], &[0; 44], &cut.filler(), b"later"].concat();
        assert_eq!(out, want);
        let mut update = vec![0, 0, 0, 3];
        for _ in 0..3 {
            update.extend(rect(0, 0, 4, 4, ENC_RAW));
            update.extend([7; 64]);
        }
        for at in 0..=update.len() {
            let (mut cut, mut out) = (server(), Vec::new());
            let begun = usize::from(at >= 4);
            cut.feed(&update[..at], &mut out);
            assert!(begun == 1 || out.is_empty(), "a partial header passed on");
            assert!(cut.resync(&mut out) && cut.boundary());
            assert_eq!(frames(&out, (30, 20)), begun, "cut at {at}");
            cut.feed(&update, &mut out);
            assert_eq!(frames(&out, (30, 20)), begun + 1, "after a cut at {at}");
        }
        let mut raw = server();
        raw.raw = true;
        for (label, mut unframed) in [
            ("nothing framed yet", ServerStream::new(None)),
            ("an unframed stream cannot resume", raw),
        ] {
            assert!(!unframed.resync(&mut Vec::new()), "{label}");
        }

        // Delivered frames are counted per window; a bell and an empty clipboard are not frames.
        let (mut client, mut shown) = (ClientStream::default(), server());
        let requests = [3u8, 1, 0, 0, 0, 0, 0, 4, 0, 2].repeat(3);
        feed(&mut client, &mut shown, &[1]).unwrap();
        feed(&mut client, &mut shown, &requests).unwrap();
        let update = [&[0u8, 0, 0, 1][..], &rect(0, 0, 4, 2, ENC_RAW), &[0; 32]].concat();
        let mut out = Vec::new();
        shown.feed(&update.repeat(2), &mut out);
        shown.feed(&[2, 3, 0, 0, 0, 0, 0, 0, 0], &mut out);
        assert_eq!((shown.updates, client.requests), (2, 3));
        let (start, bytes) = (Instant::now(), out.len() as u64);
        let mut stats = Stats::new(start);
        for (second, want) in [(2, (1.0, 1.5, 1.0)), (4, (0.0, 0.0, 1.0))] {
            stats.sample(start + Duration::from_secs(second), 2, 3, bytes);
            let got = (stats.fps, stats.requests, stats.peak);
            assert_eq!(got, want, "after {second} s");
        }

        // xrdp <-> relay <-> wayvnc over real sockets: a wayvnc that dies is replaced unnoticed.
        let pair = || UnixStream::pair().unwrap();
        let ((mut xrdp, client), (mut wayvnc, up)) = (pair(), pair());
        for end in [&client, &up] {
            end.set_nonblocking(true).unwrap();
        }
        let (link, relay_end, control) = link(Some(up));
        for end in [&xrdp, &wayvnc, &control] {
            end.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        }
        let shared = Arc::clone(&link);
        let thread = std::thread::spawn(move || relay(&shared, &client, &relay_end));
        let mut got = [0; 4];
        xrdp.write_all(&[1, 4, 0, 0]).unwrap();
        wayvnc.read_exact(&mut got[..1]).unwrap();
        wayvnc.write_all(&[2, 2]).unwrap();
        xrdp.read_exact(&mut got[..2]).unwrap();
        assert_eq!(got, [2, 2, 0, 0]);
        drop(wayvnc);
        (&control).read_exact(&mut got[..1]).unwrap();
        assert!(link.lock().down && link.lock().ended.is_none());
        let (mut wayvnc, up) = pair();
        up.set_nonblocking(true).unwrap();
        link.lock().up = Some(up);
        nudge(&link.wake_relay);
        wayvnc.write_all(&[2]).unwrap();
        xrdp.read_exact(&mut got[..1]).unwrap();
        drop(xrdp);
        thread.join().unwrap();
        assert_eq!(link.lock().ended, Some("xrdp closed"));
    }

    #[test]
    fn the_remote_output_is_scaled_paced_and_placed() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().to_str().unwrap();
        let path = |name: &str| dir.path().join(name);
        let program = |name: &str, script: &str| {
            fs::write(path(name), format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(path(name), fs::Permissions::from_mode(0o755)).unwrap();
            format!("{at}/{name}")
        };
        // This hyprctl prints the monitors in `mons` and logs its evals to `evals`.
        program("hyprctl", &format!("cd '{at}'\ncase $1 in eval) echo \"$2\" >> evals; echo ok;; -j) cat mons;; cursorpos) cat cursor;; esac"));
        let (stop, _held) = UnixStream::pair().unwrap();
        let display = |cfg: &str| {
            let stop = stop.try_clone().unwrap();
            let mut display = Display::new(json(cfg), at.into(), stop.into());
            let search = format!("{at}:/usr/bin:/bin");
            display.hypr.env.insert("PATH", search);
            display
        };
        // The evals logged since the last call.
        let evals = || -> Vec<String> {
            let text = fs::read_to_string(path("evals")).unwrap_or_default();
            let _ = fs::remove_file(path("evals"));
            text.lines().map(str::to_owned).collect()
        };

        for (cfg, w, h, dpi, want) in [
            ("{}", 1100, 2080, None, 2.5),
            ("{}", 1920, 1080, None, 1.0),
            ("{}", 3840, 2160, None, 2.0),
            ("{}", 1920, 1080, Some(160.0), 4.0 / 3.0),
            (r#"{"virtual_scale":"1.5"}"#, 1920, 1080, None, 1.5),
            (r#"{"virtual_scale":"x"}"#, 1100, 2080, None, 1.0),
        ] {
            assert_eq!(target_scale(&json(cfg), w, h, dpi), want, "{cfg} {w}x{h}");
        }
        assert_eq!(valid_scale(1920, 1080, f64::INFINITY), 120.0);
        let policy = r#"s=fallback; for a; do [ "$a" = --dpi ] && s=dpi-hint; done
echo "{\"scale\": 2.5, \"source\": \"$s\"}""#;
        let good = program("good", policy);
        let bad = program("bad", "echo nope >&2; exit 2");
        for (cmd, own, dpi, scale, source) in [
            (&*good, "1.5", Some(568.0), 2.5, "dpi-hint"),
            (&*good, "1.5", None, 2.5, "fallback"),
            (&*bad, "1.5", None, 4.0 / 3.0, "legacy"),
            ("/nonexistent", "auto", None, 2.5, "legacy"),
        ] {
            let cfg = format!(r#"{{"display_scale_cmd":"{cmd}","virtual_scale":"{own}"}}"#);
            let (got, info) = policy_scale(&json(&cfg), 1100, 2080, dpi, VOUT);
            let from = get_text(&info, "source", "");
            assert_eq!((got, &*from), (scale, source), "{cmd} {dpi:?}");
        }

        for (said, version, scaled_capture) in [
            ("wayvnc: 0.9.1\nneatvnc: 0.9.5", Some((0, 9, 1)), false),
            ("wayvnc: v0.11-dev-3", Some((0, 11, 0)), true),
            ("", None, false),
        ] {
            let read = parse_version(said);
            let got = (read, scaled_capture_ok(read));
            assert_eq!(got, (version, scaled_capture), "{said}");
        }
        // The version is asked of the configured program.
        let new = "echo 'wayvnc: v0.11-dev-b286ab9 (HEAD)'; echo 'neatvnc: v1.1-dev'";
        let new = program("new", new);
        let old = program("old", "echo 'wayvnc: 0.9.1'");
        for (binary, version) in [
            (&*new, Some((0, 11, 0))),
            (&*old, Some((0, 9, 1))),
            ("/nonexistent/wayvnc", None),
        ] {
            let mut d = display(&format!(r#"{{"wayvnc_argv":["{binary}"]}}"#));
            assert_eq!(d.wayvnc_version(), version, "{binary}");
        }
        // The pointer is drawn in on a scalable remote output.
        for (cfg, argv, scaled, want) in [
            (
                r#"{"mode":"virtual","output_scale":true}"#,
                "/w",
                true,
                true,
            ),
            (
                r#"{"mode":"virtual","output_scale":true}"#,
                "/w",
                false,
                false,
            ),
            (
                r#"{"mode":"virtual","output_scale":false}"#,
                "/w",
                true,
                false,
            ),
            (
                r#"{"mode":"mirror","output_scale":true}"#,
                "/w",
                true,
                false,
            ),
            (
                r#"{"mode":"virtual","render_cursor":false}"#,
                "/w",
                true,
                false,
            ),
            (
                r#"{"mode":"virtual","render_cursor":"off"}"#,
                "/w",
                true,
                false,
            ),
            (
                r#"{"mode":"mirror","render_cursor":true}"#,
                "/w",
                false,
                true,
            ),
            (
                r#"{"output_scale":false}"#,
                "/w --render-cursor",
                false,
                true,
            ),
        ] {
            let own: Vec<_> = argv.split(' ').map(str::to_owned).collect();
            let got = overlay_cursor(&json(cfg), &own, scaled);
            assert_eq!(got, want, "{cfg} {argv} {scaled}");
        }

        // xrdp logs 0 for a screen of unknown size.
        let journals = ["a (96 DPI)\nb (440 DPI)\n", "a (96 DPI)\nb (0 DPI)\n"];
        assert_eq!(journals.map(last_dpi), [Some(440.0), None]);
        assert_eq!([59.951, 90.0, 0.05].map(g), ["59.951", "90", "0.05"]);
        let names = ["mios-remote-touch", "x\", output = \"HDMI-A-1"];
        assert_eq!(names.map(device_name), [true, false]);
        for (cfg, want) in [
            ("{}", (90, "adaptive", 30)),
            (r#"{"target_hz":75}"#, (75, "adaptive", 30)),
            (r#"{"max_fps":45}"#, (45, "adaptive", 30)),
            (r#"{"max_fps":30}"#, (30, "adaptive", 30)),
            (r#"{"target_hz":90,"max_fps":30}"#, (90, "adaptive", 30)),
            (r#"{"target_hz":0}"#, (90, "adaptive", 30)),
            (r#"{"target_hz":-5}"#, (90, "adaptive", 30)),
            (r#"{"target_hz":500}"#, (90, "adaptive", 30)),
            (r#"{"target_hz":1000}"#, (90, "adaptive", 30)),
            (r#"{"target_hz":"fast"}"#, (90, "adaptive", 30)),
            (r#"{"target_hz":null}"#, (90, "adaptive", 30)),
            (
                r#"{"refresh_pacing":"Fixed","min_hz":45}"#,
                (90, "fixed", 45),
            ),
            (
                r#"{"refresh_pacing":"turbo","min_hz":"x"}"#,
                (90, "adaptive", 30),
            ),
            (r#"{"min_hz":0}"#, (90, "adaptive", 30)),
        ] {
            let d = display(cfg);
            assert_eq!((d.hz, d.pacing(), d.min_hz), want, "{cfg}");
        }

        for (target, floor, want) in [
            (90, 30, vec![30, 45, 60, 75, 90]),
            (144, 30, vec![30, 45, 60, 75, 90, 120, 144]),
            (60, 120, vec![60]),
        ] {
            let levels = Vec::from_iter(Pacer::new(target, floor).levels);
            assert_eq!(levels, want, "{target} from {floor}");
        }
        // Rates come every 2 s, then at the given seconds; any change not listed is wrong.
        for (label, every, later, want) in [
            (
                "a slow client lowers the refresh, changes are kept apart, an idle screen changes nothing",
                vec![11.0, 11.0, 11.0, 29.0, 1.0, 29.0],
                vec![],
                vec![(4, 30), (10, 90)],
            ),
            (
                "stable at the floor, and one fast window restores the target",
                vec![11.0; 7],
                vec![(100, 24.0)],
                vec![(4, 30), (100, 90)],
            ),
            (
                "never below twice the delivered rate",
                vec![30.0; 8],
                vec![(100, 46.0)],
                vec![(4, 60), (100, 90)],
            ),
            (
                "an idle screen",
                vec![0.0, 0.5, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0],
                vec![],
                vec![],
            ),
            (
                "noise",
                vec![11.0, 11.0, 80.0, 11.0, 11.0, 60.0, 11.0],
                vec![],
                vec![],
            ),
            ("never below the floor", vec![3.0; 6], vec![], vec![(4, 30)]),
            (
                "not too soon after a change and never above the target",
                vec![11.0; 3],
                vec![(5, 80.0), (8, 80.0), (100, 500.0)],
                vec![(4, 30), (8, 90)],
            ),
        ] {
            let (mut pacer, start) = (Pacer::new(90, 30), Instant::now());
            let mut changes = Vec::new();
            for (second, fps) in (0..).step_by(2).zip(every).chain(later) {
                if let Some(hz) = pacer.update(fps, start + Duration::from_secs(second)) {
                    changes.push((second, hz));
                }
            }
            assert_eq!(changes, want, "{label}");
            assert_eq!(pacer.hz, want.last().map_or(90, |change| change.1), "{label}");
        }

        // The display hint is private, keeps the other outputs' hints and is removed again.
        let theirs = r#"{"outputs": {"DP-1": {"dpi": 110}}}"#;
        let both =
            format!(r#"{{"outputs": {{"DP-1": {{"dpi": 110}}, "{VOUT}": {{"dpi": 568}}}}}}"#);
        let ours = format!(r#"{{"outputs": {{"{VOUT}": {{"dpi": 440}}}}}}"#);
        for (before, dpi, with, without) in [
            (None, 439.6, ours, r#"{"outputs": {}}"#),
            (Some(theirs), 568.4, both, theirs),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (at, hints) = (dir.path(), dir.path().join("mios-display-hints.json"));
            if let Some(before) = before {
                fs::write(&hints, before).unwrap();
            }
            write_display_hint(at.to_str().unwrap(), VOUT, Some(dpi));
            assert_eq!(fs::read_to_string(&hints).unwrap(), with);
            let mode = fs::metadata(&hints).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            write_display_hint(at.to_str().unwrap(), VOUT, None);
            assert_eq!(fs::read_to_string(&hints).unwrap(), without);
            let files = fs::read_dir(at).unwrap().count();
            assert_eq!(files, 1, "no temporary file left");
        }
        write_stats(at, &json(r#"{"fps": 88.5, "target_hz": 90}"#));
        let text = fs::read_to_string(path("mios-rdp/stats.json")).unwrap();
        assert_eq!(get_num(&json(&text), "fps", 0.0), 88.5);
        let files = fs::read_dir(path("mios-rdp")).unwrap().count();
        assert_eq!(files, 1, "no temporary file left");
        write_stats("/proc/nonexistent-dir", &json("{}")); // an unwritable place is ignored

        let mut service = Service {
            display: display("{}"),
            mirror: String::new(),
            device_rules: Vec::new(),
            done: false,
        };
        let mut say = |line: &str| {
            let mut out = Vec::new();
            assert!(service.answer(line, &mut out), "{line}");
            String::from_utf8(out).unwrap()
        };
        assert_eq!(say(r#"{"id": 7, "op": "hello"}"#), format!("{{\"ok\": true, \"service\": \"mios-rdp display\", \"version\": 1, \"mode\": \"virtual\", \"output\": \"{VOUT}\", \"target_hz\": 90, \"pacing\": \"adaptive\", \"id\": 7}}\n"));
        assert_eq!(say("garbage"), "");
        for (line, error) in [
            (r#"{"op":"layout","width":8}"#, "not attached"),
            (r#"{"op":"attach","width":"z"}"#, "bad width"),
            (r#"{"op":"attach"}"#, "no live Hyprland session"),
            (
                r#"{"op":"device_rule","name":"X"}"#,
                "bad device name \"X\"",
            ),
        ] {
            assert_eq!(get_text(&json(&say(line)), "error", ""), error);
        }
        assert_eq!(evals(), [""; 0]);

        // Remote outputs are centred below the primary; old placements in the config are ignored.
        let hdmi = r#"{"name":"HDMI-A-1","x":0,"y":0,"width":1920,"height":1080,"scale":1}"#;
        let dp1 = r#"{"name":"DP-1","x":1920,"y":0,"width":2560,"height":1440,"scale":1.6}"#;
        let dp2 = r#"{"name":"DP-2","x":1920,"y":0,"width":2560,"height":1440}"#;
        let on_hdmi = r#"{"primary_output":"HDMI-A-1"}"#;
        let on_dp1 = r#"{"primary_output":"DP-1"}"#;
        let old = |attach: &str| {
            format!(
                r#"{{"virtual_attach":"{attach}","virtual_position":"right","far_gap_px":10000}}"#
            )
        };
        let phone = (1100, 2080, 2.5);
        for (cfg, mons, own, want) in [
            (on_hdmi, vec![hdmi], phone, (740, 1080)),
            (on_hdmi, vec![hdmi], (2080, 1100, 2.5), (544, 1080)),
            (on_hdmi, vec![hdmi], (1080, 2400, 3.0), (780, 1080)),
            (on_hdmi, vec![hdmi], (1280, 720, 1.0), (320, 1080)),
            (on_hdmi, vec![hdmi], (2560, 1600, 2.0), (320, 1080)),
            (&*old("right"), vec![hdmi], phone, (740, 1080)),
            (&*old("far"), vec![hdmi], phone, (740, 1080)),
            (&*old("300x2000"), vec![hdmi], phone, (300, 2000)),
            // Without a configured primary it is the output at 0,0, listed first or not.
            ("{}", vec![dp2, hdmi], phone, (740, 1080)),
            (on_dp1, vec![hdmi], phone, (740, 1080)),
            (on_dp1, vec![], phone, (0, 0)),
        ] {
            let rows: Vec<_> = mons.iter().map(|m| json(m)).collect();
            let got = display(cfg).layout(&rows, Some(own))[VOUT];
            assert_eq!(got, want, "{cfg} {mons:?} {own:?}");
        }
        assert_eq!(attach_below((0, 0, 1920, 1080), &[440]), [(740, 1080)]);
        let own = Some(phone);
        let second = format!("{VOUT}-2");
        let sibling = format!(r#"{{"name":"{second}","width":800,"height":600,"transform":1}}"#);
        let both = display(on_dp1).layout(&[json(hdmi), json(&sibling), json(dp1)], own);
        assert_eq!((both[VOUT], both[&second]), ((2200, 900), (2640, 900)));

        // A missing or disabled primary is replaced by a local output or the origin.
        let off = json(&hdmi.replace("\"scale\"", "\"disabled\":true,\"scale\""));
        let moved = json(&hdmi.replace("\"x\":0", "\"x\":300"));
        let mut d = display(r#"{"primary_output":"DP-9"}"#);
        for (mon, want, warned) in [
            (off, (0, 0), "noprimary"),
            (moved.clone(), (1040, 1080), "primary:DP-9"),
        ] {
            assert_eq!(d.layout(&[mon], own)[VOUT], want, "{warned}");
            assert_eq!(d.warned, HashSet::from([warned.to_owned()]));
        }
        let mut d = display(on_hdmi);
        assert_eq!(d.layout(&[moved], own)[VOUT], (1040, 1080));
        assert!(d.warned.is_empty(), "the named primary is there");

        // The group is moved without touching local outputs.
        let rule = |name: &str, mode: &str, at: &str, scale: &str| {
            format!("hl.monitor({{output = \"{name}\", mode = \"{mode}\", position = \"{at}\", scale = {scale}, transform = 0}})")
        };
        let sibling = format!(r#"{{"name":"{second}","x":5000,"y":0,"width":1280,"height":720}}"#);
        fs::write(path("mons"), format!("[{hdmi},{sibling}]")).unwrap();
        assert_eq!(d.place(own), (100, 1080));
        assert_eq!(evals(), [rule(&second, "1280x720", "540x1080", "1.000000")]);

        let remote = |w: i64, x: i64, hz: i64| {
            format!(
                r#"{{"name":"{VOUT}","x":{x},"y":1080,"width":{w},"height":2080,"scale":2.5,"refreshRate":{hz}}}"#
            )
        };
        let mons = |w: i64, x: i64, hz: i64| {
            let rows = format!("[{hdmi},{}]", remote(w, x, hz));
            fs::write(path("mons"), rows).unwrap();
        };
        let at_hz = |hz: i64| {
            let mode = format!("1100x2080@{hz}");
            rule(VOUT, &mode, "740x1080", "2.500000")
        };

        // The local cursor comes back only from the remote output.
        let both = [json(hdmi), json(&remote(1100, 740, 90))];
        for (pos, want) in [
            (Some((1919, 1079)), Some("HDMI-A-1")),
            (Some((740 + 439, 1080 + 831)), Some(VOUT)),
            (Some((740 + 440, 1090)), None),
            (None, None),
        ] {
            assert_eq!(monitor_at(&both, pos), want, "{pos:?}");
        }
        let said = ["1320, 495", "error: no instance", ""];
        assert_eq!(said.map(parse_cursorpos), [Some((1320, 495)), None, None]);
        mons(1100, 740, 90);
        let mut d = display("{}");
        let home = || Some((900, 500, "HDMI-A-1".to_owned()));
        let unplugged = Some((1, 1, "DP-9".to_owned()));
        for (label, moved, saved, cursor, warps) in [
            ("left on the remote output", true, home(), "800, 1300", 2),
            ("no remote input", false, home(), "800, 1300", 0),
            ("nothing saved", true, None, "800, 1300", 0),
            ("the operator took it back", true, home(), "400, 300", 0),
            ("monitor gone", true, unplugged, "800, 1300", 0),
        ] {
            fs::write(path("cursor"), cursor).unwrap();
            (d.remote_pointer, d.saved_local) = (moved, saved);
            d.restore_local();
            assert_eq!(evals().len(), warps, "{label}");
            assert_eq!(d.saved_local, None, "{label}");
        }

        for (event, want) in [
            ("configreloaded>>".to_owned(), Some(Act::Reload)),
            (
                format!("monitorremovedv2>>3,{VOUT},Headless"),
                Some(Act::Gone),
            ),
            (format!("monitorremoved>>{VOUT}"), Some(Act::Gone)),
            (
                format!("monitoraddedv2>>4,{second},Headless"),
                Some(Act::Place("added")),
            ),
            (
                format!("monitorremoved>>{second}"),
                Some(Act::Place("removed")),
            ),
            ("monitoraddedv2>>5,DP-3,Dell".to_owned(), None),
            ("monitoradded>>DP-9".to_owned(), None),
            ("monitoradded>>HEADLESS-MIOS-SCALETEST".to_owned(), None),
            (format!("focusedmon>>{VOUT},3"), None),
        ] {
            assert_eq!(d.event_action(&event), want, "{event}");
        }

        // A config reload puts the output back, once its mode is known and something changed.
        let mut d = display(r#"{"virtual_workspace":"remote","reapply_delay_seconds":0}"#);
        mons(1100, 1920, 90);
        assert!(!d.put_back("reload", false), "it never invents a mode");
        d.applied = own;
        mons(1100, 740, 90);
        assert!(!d.put_back("no change", false));
        assert_eq!(evals(), [""; 0]);
        mons(1100, 740, 60);
        assert!(d.put_back("reload", true), "the refresh alone counts");
        let workspace = format!("hl.workspace_rule({{workspace = \"name:remote\", monitor = \"{VOUT}\", default = true}})");
        assert_eq!(evals(), [workspace, at_hz(90)]);
        d.own_rule("1280x720@60", 1.0);
        let named = rule(VOUT, "1280x720@60", "740x1080", "1.000000");
        assert_eq!(evals(), [named], "a named refresh stays");
        mons(1920, 1920, 60);
        d.reapply_soon("reload".into(), false);
        d.tick();
        assert_eq!(evals(), [at_hz(90)]);
        assert!(d.reapply.is_some(), "checked again later");

        // A paced refresh reaches the remote output only.
        let mut d = display(r#"{"target_hz":90}"#);
        mons(1100, 740, 90);
        assert!(d.prepare());
        assert_eq!(evals(), [""; 0], "already at the target");
        for _ in 0..3 {
            d.pace(11.0);
        }
        assert_eq!((evals(), d.out_hz), (vec![at_hz(30)], 30));
        mons(1100, 740, 60);
        assert!(d.put_back("reload", false), "back to the paced refresh");
        assert_eq!(evals(), [at_hz(30)]);
        mons(1100, 740, 30);
        d.pacer.as_mut().unwrap().changed = None;
        d.pace(25.0);
        assert_eq!((evals(), d.out_hz), (vec![at_hz(90)], 90));
        // The output still runs at 30 Hz when the next client comes: it starts at the target.
        d.out_hz = 30;
        assert!(d.prepare());
        assert_eq!((evals(), d.out_hz), (vec![at_hz(90)], 90));
        let mut d = display(r#"{"refresh_pacing":"fixed"}"#);
        mons(1100, 740, 90);
        assert!(d.prepare() && d.pacer.is_none());
        for _ in 0..6 {
            d.pace(11.0);
        }
        assert_eq!((evals(), d.out_hz), (vec![], 90));

        // Until wayvnc reports the size a client asked for, slow windows are not even counted.
        let mut d = display(&format!(r#"{{"runtime_dir":"{at}"}}"#));
        assert!(d.prepare());
        let (link, _relay_end, woken) = link(None);
        let now = Instant::now();
        let mut session = Session {
            link: Arc::clone(&link),
            woken,
            relay: None,
            child: Command::new("true").spawn().unwrap(),
            target: VOUT.into(),
            extra: Vec::new(),
            restarts: Vec::new(),
            stats: Stats::new(now),
            next_stats: now,
            last_log: now,
        };
        let mut control = Server {
            display: d,
            listener: UnixListener::bind(path("listen")).unwrap(),
            session: None,
        };
        let mut window = |target: Option<Size>| {
            session.stats.at = Instant::now() - STATS_WINDOW;
            {
                let mut flow = link.lock();
                let server = flow.server.as_mut().unwrap();
                server.updates += 22;
                server.target = target;
            }
            control.sample(&mut session);
            let display = &control.display;
            (display.pacer.as_ref().unwrap().low, display.out_hz)
        };
        let asked = Some((1100, 2080));
        assert_eq!([asked; 6].map(&mut window), [(0, 90); 6]);
        assert_eq!([None; 3].map(&mut window), [(1, 90), (2, 90), (0, 30)]);
        session.child.wait().unwrap();
    }
}
