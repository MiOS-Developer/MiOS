// AI-hint: mios-pip-gravity daemon -- gives floating Picture-in-Picture windows soft magnetic flank rails (left/right columns stacked top-to-bottom, packed across both rails), HUD (topbar/dock) magnetism without hiding them, aspect-aware sizing with min/launch/max size magnets on each PiP's natural size, magnet-resize against the non-PiP windows of the active workspace, top/bottom rails on portrait outputs, a motion-anchored rail choice under the inertia or flick mass model, and a springy settle. Adopts Spotify/Discord/browser PiP windows on map, keeps them on top through Hyprland's native pinned layer, and never moves them for maximize/fullscreen/Theatre. Woken by compositor events (paced), polling as the fallback; flat placement pauses while Hypr3D is active and resumes from the kept slots. Config comes only from the layered SSOT table [desktop.pip_gravity].
// AI-related: usr/share/mios/mios.toml, usr/lib/systemd/user/mios-pip-gravity.service, src/mios-rs/mios-tests/src/hyprland_and_3d/pip.rs, tools/native/mios-pip-gravity/src/gravity.rs, tools/native/mios-pip-gravity/src/matrix.rs, tools/native/mios-pip-gravity/src/window.rs, tools/native/mios-pip-gravity/src/hud.rs, usr/share/mios/hyprland/hyprland.lua, usr/share/doc/mios/desktop-pip.md, src/mios-rs/mios-tests/src/hyprland_and_3d/live/pip.rs
mod gravity;
mod hud;
mod matrix;
mod window;

use gravity::{spring_step, Flick, Handling, MassModel, Params, Rect};
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Cfg {
    enabled: bool,
    params: Params,
    matchers: Vec<Matcher>,
    initial_width_frac: f64,
    opening: Option<mios_resolver::window_opening::Policy>,
    fit_default_window: bool,
    keep_above: bool,
    hud_ns: Vec<String>,
    hud_settle: Duration,
    hud_max_height_frac: f64,
    fullscreen_release: Duration,
    stiffness: f64,
    damping: f64,
    throw_min_speed: f64,
    throw_max_speed: f64,
    throw_deceleration: f64,
    /// Magnet-resize, the motion-anchored rail choice and the mass model.
    handling: Handling,
    settle_ms: u128,
    idle_ms: u64,
    config_poll_ms: u64,
    active_ms: u64,
}

struct Matcher {
    class: Option<Regex>,
    title: Option<Regex>,
    initial_title: Option<Regex>,
    sibling_class: Option<Regex>,
}
impl Matcher {
    fn matches(&self, w: &Value, all: &Value) -> bool {
        let text = |key: &str| w.get(key).and_then(Value::as_str).unwrap_or("");
        let test = |r: &Option<Regex>, key: &str| r.as_ref().is_none_or(|r| r.is_match(text(key)));
        test(&self.class, "class")
            && test(&self.title, "title")
            && test(&self.initial_title, "initialTitle")
            && self.sibling_class.as_ref().is_none_or(|r| {
                all.as_array().into_iter().flatten().any(|v| {
                    v["pid"] == w["pid"]
                        && v["address"] != w["address"]
                        && v["class"].as_str().is_some_and(|c| r.is_match(c))
                })
            })
    }
}
/// Automatic-adoption rules from `[desktop.pip_gravity].match`.
fn matchers_from(acc: &toml::Value) -> Result<Vec<Matcher>, String> {
    let mut matchers = Vec::new();
    for m in acc
        .get("match")
        .and_then(|v| v.as_array())
        .ok_or("[desktop.pip_gravity].match missing")?
    {
        let rx = |k: &str| {
            m.get(k)
                .and_then(|v| v.as_str())
                .map(|s| Regex::new(s).map_err(|e| e.to_string()))
                .transpose()
        };
        matchers.push(Matcher {
            class: rx("class")?,
            title: rx("title")?,
            initial_title: rx("initial_title")?,
            sibling_class: rx("sibling_class")?,
        });
    }
    Ok(matchers)
}
/// Keys added after the first shipped [desktop.pip_gravity] table. An SSOT without them (the binary installed before
/// the SSOT that introduced them) turns that one feature off -- exactly the behaviour before the key existed -- instead of
/// refusing the whole table (which failed `ExecStartPre=check` and every nested PiP launch). A present but invalid value
/// is still rejected.
const OPTIONAL_KEYS: &[&str] = &[
    "min_width_px",
    "size_snap_px",
    "fullscreen_release_ms",
    "throw_min_speed_px_s",
    "throw_max_speed_px_s",
    "throw_deceleration_px_s2",
    "resize_snap_proximity_px",
    "rail_swap_px",
    "rail_swap_travel_frac",
    "mass_model",
];
fn load_cfg() -> Result<Cfg, String> {
    let doc = mios_resolver::resolve_merged(None, false).map_err(|e| e.to_string())?;
    cfg_from(&doc)
}
/// The [desktop.pip_gravity] keys of OPTIONAL_KEYS missing from `doc`.
fn missing_optional(doc: &toml::Value) -> Vec<&'static str> {
    let acc = doc.get("desktop").and_then(|d| d.get("pip_gravity"));
    OPTIONAL_KEYS
        .iter()
        .copied()
        .filter(|k| acc.is_none_or(|a| a.get(k).is_none()))
        .collect()
}
fn cfg_from(doc: &toml::Value) -> Result<Cfg, String> {
    let acc = doc
        .get("desktop")
        .and_then(|d| d.get("pip_gravity"))
        .ok_or("desktop.pip_gravity missing")?;
    let f = |k: &str| -> Result<f64, String> {
        let Some(value) = acc.get(k) else {
            return if OPTIONAL_KEYS.contains(&k) {
                Ok(0.0)
            } else {
                Err(format!("[desktop.pip_gravity].{k} missing"))
            };
        };
        let value = if let Some(path) = value.as_str() {
            path.split('.')
                .try_fold(doc, |v, k| v.get(k))
                .ok_or(format!("invalid PiP metric reference: {path}"))?
        } else {
            value
        };
        value
            .as_float()
            .or(value.as_integer().map(|i| i as f64))
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or(format!("invalid PiP metric {k}"))
    };
    let rails: Vec<String> = acc
        .get("rails")
        .and_then(|v| v.as_array())
        .ok_or("[desktop.pip_gravity].rails missing")?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    let matchers = matchers_from(acc)?;
    let throw_min = f("throw_min_speed_px_s")?;
    let throw_max = f("throw_max_speed_px_s")?;
    let throw_deceleration = f("throw_deceleration_px_s2")?;
    if throw_min > 0.0 && (throw_max < throw_min || throw_deceleration <= 0.0) {
        return Err("PiP throw requires maximum >= minimum speed and positive deceleration".into());
    }
    let handling = handling_from(acc, &f)?;
    Ok(Cfg {
        enabled: acc
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        params: Params {
            left: rails.iter().any(|r| r == "left"),
            right: rails.iter().any(|r| r == "right"),
            margin: f("rail_margin")?,
            gap: f("stack_gap")?,
            hud_gap: f("hud_gap")?,
            attract: f("attract_px")?,
            min_w_frac: f("min_width_frac")?,
            max_w_frac: f("max_width_frac")?,
            snap_width: 0.0,
            min_w_px: f("min_width_px")?,
            size_snap: f("size_snap_px")?,
        },
        matchers,
        initial_width_frac: f("initial_width_frac")?,
        opening: mios_resolver::window_opening::Policy::from_ssot(doc)?,
        fit_default_window: acc
            .get("fit_default_window")
            .and_then(|v| v.as_bool())
            .ok_or("PiP fit_default_window missing")?,
        keep_above: acc
            .get("keep_above")
            .and_then(|v| v.as_bool())
            .ok_or("PiP keep_above missing")?,
        hud_ns: acc
            .get("hud_namespaces")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        hud_settle: Duration::from_millis(f("hud_settle_ms")? as u64),
        hud_max_height_frac: {
            let v = f("hud_max_height_frac")?;
            if !(0.0..=1.0).contains(&v) {
                return Err("hud_max_height_frac must be 0..1".into());
            }
            v
        },
        fullscreen_release: Duration::from_millis(f("fullscreen_release_ms")? as u64),
        stiffness: f("spring_stiffness")?,
        damping: f("spring_damping")?,
        throw_min_speed: throw_min,
        throw_max_speed: throw_max,
        throw_deceleration,
        handling,
        settle_ms: f("settle_ms")? as u128,
        idle_ms: f("idle_poll_ms")? as u64,
        config_poll_ms: f("config_poll_ms")? as u64,
        active_ms: f("active_poll_ms")? as u64,
    })
}

/// `[desktop.pip_gravity]` magnet-resize, rail swap and mass model, and `[desktop.pip_gravity.flick]`. A missing key
/// turns its feature off (OPTIONAL_KEYS); `mass_model = "flick"` needs the flick table, which is validated whenever it
/// is present.
fn handling_from(
    acc: &toml::Value,
    f: &dyn Fn(&str) -> Result<f64, String>,
) -> Result<Handling, String> {
    let rail_swap = f("rail_swap_px")?;
    let rail_swap_travel_frac = f("rail_swap_travel_frac")?;
    if rail_swap > 0.0 && !(rail_swap_travel_frac > 0.0 && rail_swap_travel_frac <= 1.0) {
        return Err("PiP rail_swap_px requires rail_swap_travel_frac in (0, 1]".into());
    }
    let flick = acc.get("flick").map(flick_from).transpose()?;
    let mass = match acc.get("mass_model").map(|v| v.as_str()) {
        None | Some(Some("inertia")) => MassModel::Inertia,
        Some(Some("flick")) => MassModel::Flick(
            flick.ok_or("PiP mass_model \"flick\" needs [desktop.pip_gravity.flick]")?,
        ),
        Some(_) => {
            return Err("[desktop.pip_gravity].mass_model must be \"inertia\" or \"flick\"".into())
        }
    };
    Ok(Handling {
        resize_snap: f("resize_snap_proximity_px")?,
        rail_swap,
        rail_swap_travel_frac,
        mass,
    })
}

/// `[desktop.pip_gravity.flick]`: every factor `[a, b]` is `a + b / m` (m = pane area over output area, clamped to
/// `[min_mass, 1]`), with non-negative terms and a positive sum.
fn flick_from(t: &toml::Value) -> Result<Flick, String> {
    let num = |v: &toml::Value| {
        v.as_float()
            .or(v.as_integer().map(|i| i as f64))
            .filter(|v| v.is_finite())
    };
    let one = |k: &str| -> Result<f64, String> {
        t.get(k)
            .and_then(num)
            .filter(|v| *v > 0.0 && *v <= 1.0)
            .ok_or(format!("[desktop.pip_gravity.flick].{k} must be in (0, 1]"))
    };
    let pair = |k: &str| -> Result<[f64; 2], String> {
        let bad = || {
            format!("[desktop.pip_gravity.flick].{k} must be [a, b] with a, b >= 0 and a + b > 0")
        };
        let a = t.get(k).and_then(|v| v.as_array()).ok_or_else(bad)?;
        match a.as_slice() {
            [x, y] => match (num(x), num(y)) {
                (Some(x), Some(y)) if x >= 0.0 && y >= 0.0 && x + y > 0.0 => Ok([x, y]),
                _ => Err(bad()),
            },
            _ => Err(bad()),
        }
    };
    Ok(Flick {
        min_mass: one("min_mass")?,
        swap_speed: pair("swap_speed_px_s")?,
        swap_distance: pair("swap_distance")?,
        pull: pair("pull")?,
        stiffness: pair("stiffness")?,
        velocity_smoothing: one("velocity_smoothing")?,
    })
}

struct Ipc {
    path: String,
}
impl Ipc {
    fn new() -> Result<Self, String> {
        let rt = std::env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR unset")?;
        let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE")
            .map_err(|_| "HYPRLAND_INSTANCE_SIGNATURE unset")?;
        Ok(Ipc {
            path: format!("{rt}/hypr/{sig}/.socket.sock"),
        })
    }
    fn send(&self, cmd: &str) -> Result<String, String> {
        let mut s = UnixStream::connect(&self.path).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(2))).ok();
        s.write_all(cmd.as_bytes()).map_err(|e| e.to_string())?;
        let mut out = String::new();
        s.read_to_string(&mut out).map_err(|e| e.to_string())?;
        Ok(out)
    }
    fn json(&self, what: &str) -> Option<Value> {
        serde_json::from_str(&self.send(&format!("j/{what}")).ok()?).ok()
    }
}

#[cfg(test)]
fn hypr3d_active(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    std::fs::read(path)
        .map(|b| {
            String::from_utf8_lossy(&b)
                .lines()
                .rev()
                .find(|l| l.starts_with("active="))
                .map(|l| l.starts_with("active=1"))
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

fn num(v: &Value, i: usize) -> f64 {
    v.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

/// Id of the monitor whose logical rectangle contains (x, y).
fn monitor_at(mons: &Value, x: f64, y: f64) -> Option<i64> {
    mons.as_array()?.iter().find_map(|m| {
        let g = |k: &str| m.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let sc = g("scale").max(0.1);
        let (mx, my) = (g("x"), g("y"));
        let rotated = m.get("transform").and_then(Value::as_i64).unwrap_or(0) % 2 != 0;
        let (mw, mh) = if rotated {
            (g("height") / sc, g("width") / sc)
        } else {
            (g("width") / sc, g("height") / sc)
        };
        (x >= mx && x < mx + mw && y >= my && y < my + mh)
            .then(|| m.get("id").and_then(|i| i.as_i64()))
            .flatten()
    })
}

#[cfg(test)]
mod monitor_tests {
    use super::monitor_at;
    #[test]
    fn scaled_rotated_and_negative_origin_outputs_keep_logical_bounds() {
        let mons = serde_json::json!([
            {"id": 3, "x": -960, "y": 100, "width": 1920, "height": 1080, "scale": 2.0, "transform": 0},
            {"id": 4, "x": 0, "y": 100, "width": 1920, "height": 1080, "scale": 1.0, "transform": 1}
        ]);
        assert_eq!(monitor_at(&mons, -1.0, 200.0), Some(3));
        assert_eq!(monitor_at(&mons, 1000.0, 1900.0), Some(4));
        assert_eq!(monitor_at(&mons, 1200.0, 200.0), None);
        assert_eq!(monitor_at(&mons, -961.0, 200.0), None);
    }
    #[test]
    fn centre_picks_owning_monitor_and_misses_outside() {
        let m: serde_json::Value = serde_json::json!([
            {"id": 0, "x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 1.0},
            {"id": 1, "x": 1920, "y": 0, "width": 1920, "height": 1080, "scale": 1.0}
        ]);
        assert_eq!(monitor_at(&m, 1526.0, 827.0), Some(0));
        assert_eq!(monitor_at(&m, 2100.0, 100.0), Some(1));
        assert_eq!(monitor_at(&m, 5000.0, 100.0), None);
    }

    #[test]
    fn hypr3d_status_uses_the_latest_frame_line() {
        let p = std::env::temp_dir().join(format!("mios-pg-status-{}", std::process::id()));
        std::fs::write(&p, "active=1 frames=186 transition=0.6 target=0\nrender: x\nactive=0 frames=187 transition=0 target=0\n").unwrap();
        assert!(!super::hypr3d_active(p.to_str().unwrap()));
        std::fs::write(
            &p,
            "active=0 frames=1\n--- frame 2\nactive=1 frames=2 transition=1 target=1\nrender: y\n",
        )
        .unwrap();
        assert!(super::hypr3d_active(p.to_str().unwrap()));
        let _ = std::fs::remove_file(&p);
        assert!(
            !super::hypr3d_active(p.to_str().unwrap()),
            "missing file means flat desktop"
        );
        assert!(!super::hypr3d_active(""), "unset path means flat desktop");
    }
}

struct Track {
    last: Rect,
    observed_at: Instant,
    release_velocity: [f64; 2],
    throw_goal: Option<Rect>,
    /// The size the operator (or the client) chose: planning input for clamping, size magnets and the squeeze. Only a
    /// resize that is not ours updates it, so a squeezed size never feeds back into the plan (see gravity::plan).
    natural: (f64, f64),
    /// The last frames this daemon dispatched (newest last). A busy compositor applies a frame a tick or more late, so
    /// a window showing ANY of them is ours, not an operator resize (that misread adopted animation frames as natural
    /// sizes and shrank PiPs step by step). They expire FRAME_GRACE after the newest dispatch: a stale frame list made a
    /// much later operator resize to one of those sizes count as ours, so the next tick re-animated it back.
    expected: Vec<Rect>,
    dispatched_at: Option<Instant>,
    stable_since: Instant,
    settled: bool,
    anim: Option<([f64; 4], [f64; 4], Rect)>,
    /// Hypr3D owns placement (see RoomHold).
    room: Option<RoomHold>,
    /// Just released by the room: settle only on the exact kept slot. The room's close can leave a window a pixel or
    /// two off (inside SETTLE_PX), which the ordinary settle tolerance would keep for good.
    exact: bool,
    /// The geometry the operator's current drag (a move, not a resize) started from; None once it settled.
    anchor: Option<Rect>,
    /// The rail the drag started on, or the PiP last settled on (gravity::rail_side).
    anchor_rail: Option<bool>,
    /// The drag velocity (px/s), smoothed with `velocity_smoothing` (the flick model's rail choice reads it).
    drag_velocity: [f64; 2],
    /// Weight of the newest drag sample in `drag_velocity` (Handling::velocity_smoothing, set by the daemon).
    velocity_smoothing: f64,
}

/// Room ownership of one PiP. While the room is active, and after it closed until the window has been geometrically
/// still for `settle_ms` (Hypr3D's close keeps moving and re-rastering windows for many ticks), every move and resize
/// is the room's: the natural size is never updated, nothing is dispatched, and the PiP plans from its kept flat slot.
/// Only then does flat placement resume, restoring the kept slot and natural size at once.
#[derive(Clone, Copy, Debug)]
struct RoomHold {
    slot: Rect,
    /// Start of the current stillness run after the room closed (None while the room is active).
    still_since: Option<Instant>,
}

/// Dispatched frames remembered per PiP (about 260 ms of animation at the active tick).
const EXPECTED_FRAMES: usize = 16;
/// Dispatched frames stay "ours" this long after the newest dispatch (the compositor's worst observed apply lag is a few
/// ticks), then expire.
const FRAME_GRACE: Duration = Duration::from_millis(1000);

impl Track {
    fn new(cur: Rect, now: Instant) -> Self {
        Track {
            last: cur,
            observed_at: now,
            release_velocity: [0.0; 2],
            throw_goal: None,
            natural: (cur.w, cur.h),
            expected: Vec::new(),
            dispatched_at: None,
            stable_since: now,
            settled: false,
            anim: None,
            room: None,
            exact: false,
            anchor: None,
            anchor_rail: None,
            drag_velocity: [0.0; 2],
            velocity_smoothing: 1.0,
        }
    }
    /// The drag state the rail choice reads.
    fn motion(&self) -> gravity::Motion {
        gravity::Motion {
            anchor: self.anchor,
            anchor_rail: self.anchor_rail,
            velocity: self.drag_velocity,
        }
    }
    /// Settled (or the drag otherwise ended) on `at`: no drag in progress; the rail it rests on is the new anchor.
    fn settle_on(&mut self, at: Rect, mon: Rect) {
        self.anchor = None;
        self.drag_velocity = [0.0; 2];
        self.anchor_rail = Some(gravity::rail_side(at, mon));
    }
    /// The room took over placement this tick. The kept slot is the last flat geometry; re-entering the room before a
    /// release finished keeps the original slot (the window is still where the room left it).
    fn enter_room(&mut self) {
        self.release_velocity = [0.0; 2];
        self.throw_goal = None;
        self.anchor = None;
        self.drag_velocity = [0.0; 2];
        let slot = self.room.map_or(self.last, |h| h.slot);
        self.room = Some(RoomHold {
            slot,
            still_since: None,
        });
        self.anim = None;
        self.settled = true;
    }
    /// The room (or its release) still owns this PiP: flat placement must not observe or move it.
    fn held(&self) -> bool {
        self.room.is_some()
    }
    /// The flat slot this PiP keeps (its kept room slot while held).
    fn kept(&self) -> Rect {
        self.room.map_or(self.last, |h| h.slot)
    }
    /// Planning input: the kept flat slot while the room owns it, else the current position; always the natural size.
    fn plan_input(&self, cur: Rect) -> Rect {
        let at = if self.held() {
            self.kept()
        } else {
            self.throw_goal.unwrap_or(cur)
        };
        Rect::new(at.x, at.y, self.natural.0, self.natural.1)
    }
    /// After the existing stillness/release interval, freeze the inertial endpoint until the spring settles.
    /// Own animation frames, resizes and room geometry never seed a throw.
    fn project_throw(&mut self, cur: Rect, now: Instant, cfg: &Cfg, mon: Rect) {
        if !cfg.handling.throws()
            || self.held()
            || self.settled
            || self.anim.is_some()
            || self.throw_goal.is_some()
            || now.duration_since(self.stable_since).as_millis() < cfg.settle_ms
        {
            return;
        }
        let params = rail_params(cfg, mon);
        let width = if params.snap_width > 0.0 {
            params.snap_width
        } else {
            mon.w * cfg.initial_width_frac
        };
        let projected = gravity::throw_projection(
            cur,
            self.release_velocity,
            width,
            cfg.throw_min_speed,
            cfg.throw_max_speed,
            cfg.throw_deceleration,
        );
        if projected.x != cur.x || projected.y != cur.y {
            // Throw within the output where the operator released it. Dragging across outputs selects the new
            // output before release; inertia must never teleport a window onto another user's or remote output.
            self.throw_goal = Some(gravity::bound_frame(projected, mon, &[], &params));
            let speed = self.release_velocity[0].hypot(self.release_velocity[1]);
            if speed > cfg.throw_max_speed {
                for v in &mut self.release_velocity {
                    *v *= cfg.throw_max_speed / speed;
                }
            }
        }
    }
    /// The window shows frames of ours. Position and size are matched independently: a move applies at once while a
    /// resize lands only when the client commits a buffer of the new size, so under load the position can come from a
    /// newer frame than the size.
    fn ours(&self, cur: Rect, now: Instant) -> bool {
        if self
            .dispatched_at
            .is_none_or(|at| now.duration_since(at) > FRAME_GRACE)
        {
            return false;
        }
        let near = |a: f64, b: f64| (a - b).abs() < gravity::SETTLE_PX;
        self.expected
            .iter()
            .any(|e| near(e.x, cur.x) && near(e.y, cur.y))
            && self
                .expected
                .iter()
                .any(|e| near(e.w, cur.w) && near(e.h, cur.h))
    }
    /// Record a frame dispatched to the compositor.
    fn dispatched(&mut self, frame: Rect, now: Instant) {
        if self.expected.len() >= EXPECTED_FRAMES {
            self.expected.remove(0);
        }
        self.expected.push(frame);
        self.dispatched_at = Some(now);
    }
    /// Observe the window's current geometry once per flat tick (before the settle/animate step).
    fn observe(&mut self, cur: Rect, now: Instant, settle: Duration) {
        let close = |a: Rect, b: Rect| {
            (a.x - b.x).abs() < gravity::SETTLE_PX
                && (a.y - b.y).abs() < gravity::SETTLE_PX
                && (a.w - b.w).abs() < gravity::SETTLE_PX
                && (a.h - b.h).abs() < gravity::SETTLE_PX
        };
        if self
            .dispatched_at
            .is_some_and(|at| now.duration_since(at) > FRAME_GRACE)
        {
            self.expected.clear();
            self.dispatched_at = None;
        }
        let observed_dt = now.duration_since(self.observed_at).as_secs_f64();
        self.observed_at = now;
        if let Some(hold) = self.room.as_mut() {
            self.release_velocity = [0.0; 2];
            self.throw_goal = None;
            // Leaving the room: whatever moves or resizes the window now is the room's close, not the operator.
            self.expected.clear();
            self.dispatched_at = None;
            self.anim = None;
            match hold.still_since {
                // first flat tick: start the stillness run (`last` is the pre-room geometry, not comparable)
                None => hold.still_since = Some(now),
                Some(_) if !close(self.last, cur) => hold.still_since = Some(now),
                Some(since) if now.duration_since(since) >= settle => {
                    // Still for settle_ms: release. Restore the kept slot and natural size at once (no further wait).
                    trace(&format!(
                        "room released {:?} (kept slot {:?}, natural {:?})",
                        cur, hold.slot, self.natural
                    ));
                    self.room = None;
                    self.exact = true;
                    self.settled = false;
                    self.stable_since = now.checked_sub(settle).unwrap_or(now);
                }
                Some(_) => {}
            }
        } else if !self.ours(cur, now) && !close(self.last, cur) {
            // moved/resized by the operator (or the client): wait until they let go, then re-plan
            if (cur.w - self.last.w).abs() >= gravity::SETTLE_PX
                || (cur.h - self.last.h).abs() >= gravity::SETTLE_PX
            {
                trace(&format!(
                    "natural size {:?} -> {:?} (resize not ours; last {:?}, newest frame {:?})",
                    self.natural,
                    (cur.w, cur.h),
                    self.last,
                    self.expected.last()
                ));
                self.natural = (cur.w, cur.h);
            }
            let resized = (cur.w - self.last.w).abs() >= gravity::SETTLE_PX
                || (cur.h - self.last.h).abs() >= gravity::SETTLE_PX;
            self.release_velocity = if !resized && observed_dt > 0.0 {
                [
                    (cur.x - self.last.x) / observed_dt,
                    (cur.y - self.last.y) / observed_dt,
                ]
            } else {
                [0.0; 2]
            };
            // A move starts (or continues) a drag from where the window was; a resize is never a drag, so dragging
            // an inner edge never swaps the rail by its displacement.
            if resized {
                self.drag_velocity = [0.0; 2];
            } else {
                if self.anchor.is_none() {
                    self.anchor = Some(self.last);
                }
                let w = self.velocity_smoothing.clamp(0.0, 1.0);
                for (v, sample) in self.drag_velocity.iter_mut().zip(self.release_velocity) {
                    *v = *v * (1.0 - w) + sample * w;
                }
            }
            self.throw_goal = None;
            self.anim = None;
            self.settled = false;
            self.stable_since = now;
        }
        self.last = cur;
    }
}

impl Track {
    /// Settle on, or start animating toward, this tick's planned target (after `observe`).
    fn step_toward(&mut self, cur: Rect, tgt: Rect, now: Instant, settle: Duration) {
        let close = |a: Rect, b: Rect| {
            (a.x - b.x).abs() < gravity::SETTLE_PX
                && (a.y - b.y).abs() < gravity::SETTLE_PX
                && (a.w - b.w).abs() < gravity::SETTLE_PX
                && (a.h - b.h).abs() < gravity::SETTLE_PX
        };
        // Another PiP can change a settled window's target while this window itself is still.
        if self.settled && !close(tgt, cur) {
            self.settled = false;
            self.stable_since = now.checked_sub(settle).unwrap_or(now);
        }
        if let Some((_, _, goal)) = self.anim.as_mut() {
            *goal = tgt;
        }
        if self.anim.is_none() && !self.settled && now.duration_since(self.stable_since) >= settle {
            if close(tgt, cur) && !(self.exact && cur != tgt) {
                self.settled = true;
                self.exact = false;
            } else {
                let velocity = if self.throw_goal.is_some() {
                    [self.release_velocity[0], self.release_velocity[1], 0.0, 0.0]
                } else {
                    [0.0; 4]
                };
                self.anim = Some(([cur.x, cur.y, cur.w, cur.h], velocity, tgt));
            }
        }
    }
}

fn room_active(ipc: &Ipc) -> Result<bool, String> {
    let reply=ipc.send("/eval local p=hl.plugin and hl.plugin.hypr3d;local a=false;if p and p.active then local ok,v=pcall(p.active);a=ok and v and true or false end;error('MIOS_PIP_ROOM:'..tostring(a),0)")?;
    if reply.contains("MIOS_PIP_ROOM:true") {
        Ok(true)
    } else if reply.contains("MIOS_PIP_ROOM:false") {
        Ok(false)
    } else {
        Err("native room status unavailable".into())
    }
}
fn rail_params(cfg: &Cfg, mon: Rect) -> Params {
    let mut p = cfg.params.clone();
    if cfg.fit_default_window {
        if let Some(policy) = &cfg.opening {
            let (opening_w, _) = policy.size(mon.w, mon.h, None);
            let width = gravity::flank_width(mon.w, opening_w, p.margin);
            if width >= 1.0 {
                p.snap_width = width;
            }
        }
    }
    p
}
/// Native stay-on-top (see window::stacking): re-pin a floating managed PiP that has stayed unpinned for `grace`
/// (a fullscreen PiP is unpinned natively and restored by binds:allow_pin_fullscreen, so a transient never counts), and
/// raise a PiP only above an overlapping PINNED non-PiP window.
fn keep_above(
    ipc: &Ipc,
    clients: &Value,
    unpinned: &mut HashMap<String, Instant>,
    now: Instant,
    grace: Duration,
) -> Result<(), String> {
    let list = clients.as_array().ok_or("native window list missing")?;
    let (repin, raise) = window::stacking(clients);
    let lost: Vec<String> = repin
        .iter()
        .filter_map(|i| list[*i]["address"].as_str().map(String::from))
        .collect();
    unpinned.retain(|a, _| lost.contains(a));
    for i in repin {
        let w = &list[i];
        let Some(addr) = w["address"].as_str() else {
            continue;
        };
        let since = *unpinned.entry(addr.to_string()).or_insert(now);
        if now.duration_since(since) < grace {
            continue;
        }
        let id = window::Identity::read(w)?;
        let reply=ipc.send(&format!("/eval {}dispatch(hl.dsp.window.pin({{window=target,action='enable'}}));error('MIOS_PIP_PINNED',0)",id.guard()))?;
        if !reply.contains("MIOS_PIP_PINNED") {
            return Err(reply);
        }
        unpinned.remove(addr);
    }
    for i in raise {
        let id = window::Identity::read(&list[i])?;
        let reply=ipc.send(&format!("/eval {}dispatch(hl.dsp.window.alter_zorder({{mode='top',window=target}}));error('MIOS_PIP_RAISED',0)",id.guard()))?;
        if !reply.contains("MIOS_PIP_RAISED") {
            return Err(reply);
        }
    }
    Ok(())
}
/// Compositor events wake the loop at once (adoption on map, stay-on-top on focus/pin/fullscreen changes); polling
/// remains the fallback when the event socket is unavailable. Title changes are deliberately not wake events: a client can
/// retitle every frame, and no adoption rule needs a late title (Discord matches its initial title, Spotify its sibling).
const WAKE_EVENTS: &[&str] = &[
    "openwindow",
    "closewindow",
    "activewindowv2",
    "fullscreen",
    "changefloatingmode",
    "pin",
    "movewindowv2",
    "workspacev2",
    "focusedmonv2",
    "monitoraddedv2",
    "monitorremovedv2",
    "openlayer",
    "closelayer",
    "activespecialv2",
];
fn spawn_events(tx: mpsc::SyncSender<()>) {
    let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") else {
        return;
    };
    let Ok(sig) = std::env::var("HYPRLAND_INSTANCE_SIGNATURE") else {
        return;
    };
    let path = format!("{rt}/hypr/{sig}/.socket2.sock");
    std::thread::spawn(move || loop {
        if let Ok(s) = UnixStream::connect(&path) {
            for line in BufReader::new(s).lines() {
                let Ok(line) = line else { break };
                if WAKE_EVENTS.contains(&line.split(">>").next().unwrap_or("")) {
                    let _ = tx.try_send(());
                }
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    });
}
/// Floor for the event-paced tick (ms); `active_poll_ms` below it is raised to it.
const MIN_TICK_MS: u64 = 8;
/// Wait for the next tick: the poll timeout, or an earlier compositor event. Event wakes are coalesced and paced, so a
/// burst of events (hover focus, a title updating every frame, a layout storm) yields at most one tick per `floor`
/// (one round of native IPC requests, never a process spawn), not one tick per event.
fn wait_tick(wake: &mpsc::Receiver<()>, timeout: Duration, last_tick: Instant, floor: Duration) {
    let _ = wake.recv_timeout(timeout);
    let gap = floor.saturating_sub(last_tick.elapsed());
    if !gap.is_zero() {
        std::thread::sleep(gap);
    }
    while wake.try_recv().is_ok() {}
}
/// Opt-in diagnostics on stderr (MIOS_PIP_GRAVITY_TRACE=1): room transitions, dropped tracks, natural-size updates.
fn trace(msg: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var("MIOS_PIP_GRAVITY_TRACE").is_ok_and(|v| v == "1")) {
        eprintln!("mios-pip-gravity: {msg}");
    }
}
/// A track (kept slot + natural size) survives while its window still exists as a managed PiP, even when it is
/// transiently out of the plan (hidden, on a special workspace, not floating, mid room transition); it is dropped only
/// once the window closed or left PiP.
fn keep_track(addr: &str, planned: &[String], clients: &Value) -> bool {
    planned.iter().any(|a| a == addr)
        || clients.as_array().into_iter().flatten().any(|c| {
            c["address"].as_str() == Some(addr)
                && window::has_tag(c, window::MANAGED)
                && !window::has_tag(c, window::OPT_OUT)
        })
}
fn apply(ipc: &Ipc, cfg: &Cfg, w: &Value, mode: &str) -> Result<(), String> {
    let mons = ipc.json("monitors").ok_or("native monitors unavailable")?;
    let mid = w["monitor"].as_i64().ok_or("window monitor missing")?;
    let mon = mons
        .as_array()
        .and_then(|v| v.iter().find(|m| m["id"].as_i64() == Some(mid)))
        .ok_or("window monitor removed")?;
    let scale = mon["scale"].as_f64().unwrap_or(1.0).max(0.1);
    let reserved = mon.get("reserved").cloned().unwrap_or_default();
    let area = Rect::new(
        mon["x"].as_f64().unwrap_or(0.0) + num(&reserved, 0),
        mon["y"].as_f64().unwrap_or(0.0) + num(&reserved, 1),
        mon["width"].as_f64().ok_or("monitor width missing")? / scale
            - num(&reserved, 0)
            - num(&reserved, 2),
        mon["height"].as_f64().ok_or("monitor height missing")? / scale
            - num(&reserved, 1)
            - num(&reserved, 3),
    );
    let p = rail_params(cfg, area);
    let width = if p.snap_width > 0.0 {
        p.snap_width
    } else {
        area.w * cfg.initial_width_frac
    };
    let size = w.get("size").cloned().unwrap_or_default();
    let aspect = {
        let sw = num(&size, 0).max(1.0);
        let sh = num(&size, 1).max(1.0);
        sw / sh
    };
    let height = (width / aspect.max(0.1)).max(1.0);
    let (ax, ay) = gravity::launch_anchor(area, width, height, p.margin);
    let anchor = Some((ax.round() as i64, ay.round() as i64));
    if let Some(lua) = window::plan(w, mode, width, anchor)? {
        let reply = ipc.send(&format!("/eval {lua}"))?;
        if !reply.contains("MIOS_PIP_APPLIED") {
            return Err(reply);
        }
    }
    Ok(())
}
fn window_command() -> Result<(), String> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let raw_mode = args.first().ok_or("PiP command missing")?;
    let mode = match raw_mode.as_str() {
        "pin" | "enable" => "on",
        m => m,
    };
    let arg = |name: &str| {
        args.windows(2)
            .find(|v| v[0] == name)
            .map(|v| v[1].as_str())
    };
    let address = arg("--window").ok_or("--window required")?;
    let ipc = Ipc::new()?;
    let clients = ipc
        .json("clients")
        .ok_or("native window list unavailable")?;
    let w = clients
        .as_array()
        .and_then(|v| v.iter().find(|w| w["address"].as_str() == Some(address)))
        .ok_or("window no longer exists")?;
    let id = window::Identity::read(w)?;
    if let Some(pid) = arg("--pid") {
        if pid.parse::<u64>().ok() != Some(id.pid) {
            return Err("preview window process changed".into());
        }
    }
    if let Some(stable) = arg("--stable-id") {
        if stable != id.stable {
            return Err("preview native window identity changed".into());
        }
    }
    if mode == "status" {
        println!("{}", window::status(w));
        return Ok(());
    }
    apply(&ipc, &load_cfg()?, w, mode)?;
    let refreshed = ipc
        .json("clients")
        .ok_or("could not confirm native PiP state")?;
    let live = refreshed
        .as_array()
        .and_then(|v| v.iter().find(|w| id.matches(w)))
        .ok_or("window changed before confirming PiP state")?;
    let mut result = window::status(live);
    result["applied"] = serde_json::json!(true);
    println!("{result}");
    Ok(())
}
pub fn main() {
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some("toggle" | "on" | "off" | "status" | "pin" | "enable")
    ) {
        if let Err(e) = window_command() {
            eprintln!("mios-pip-gravity: {e}");
            std::process::exit(1);
        }
        return;
    }

    if std::env::args().nth(1).as_deref() == Some("check") {
        match load_cfg() {
            Ok(c) => {
                println!(
                    "ok enabled={} rails L={} R={} matchers={} resize_snap={} rail_swap={} mass_model={}",
                    c.enabled,
                    c.params.left,
                    c.params.right,
                    c.matchers.len(),
                    c.handling.resize_snap,
                    c.handling.rail_swap,
                    match c.handling.mass {
                        MassModel::Inertia => "inertia",
                        MassModel::Flick(_) => "flick",
                    }
                );
                if let Ok(doc) = mios_resolver::resolve_merged(None, false) {
                    let off = missing_optional(&doc);
                    if !off.is_empty() {
                        eprintln!("note: [desktop.pip_gravity] lacks {} (older SSOT): those features are off", off.join(", "));
                    }
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2)
            }
        }
        return;
    }
    let mut cfg = load_cfg().unwrap_or_else(|e| {
        eprintln!("mios-pip-gravity: {e}");
        std::process::exit(2)
    });
    let ipc = Ipc::new().unwrap_or_else(|e| {
        eprintln!("mios-pip-gravity: {e}");
        std::process::exit(2)
    });
    let (wake_tx, wake) = mpsc::sync_channel::<()>(1);
    spawn_events(wake_tx);
    let mut tracks: HashMap<String, Track> = HashMap::new();
    let mut huds = hud::HudTracker::default();
    let mut latch = matrix::Latch::default();
    let mut unpinned: HashMap<String, Instant> = HashMap::new();
    let mut last_tick = Instant::now();
    let mut config_at = Instant::now();
    let mut was_room = false;
    loop {
        let busy = tracks.values().any(|t| t.anim.is_some() || !t.settled);
        wait_tick(
            &wake,
            Duration::from_millis(if busy { cfg.active_ms } else { cfg.idle_ms }),
            last_tick,
            Duration::from_millis(cfg.active_ms.max(MIN_TICK_MS)),
        );
        let now = Instant::now();
        let dt = now.duration_since(last_tick).as_secs_f64().min(0.05);
        last_tick = now;
        if now.duration_since(config_at) >= Duration::from_millis(cfg.config_poll_ms.max(1)) {
            config_at = now;
            match load_cfg() {
                Ok(next) => cfg = next,
                Err(e) => eprintln!("PiP config rejected; retaining validated policy: {e}"),
            }
        }
        if !cfg.enabled {
            tracks.clear();
            continue;
        }
        // An unanswered room query (the compositor busy in a Hypr3D transition) skips the tick but keeps every track:
        // dropping them lost each PiP's kept slot and natural size, so the next tick re-packed from transient geometry.
        let room = match room_active(&ipc) {
            Ok(v) => v,
            Err(e) => {
                trace(&format!("room status unavailable: {e}"));
                for t in tracks.values_mut() {
                    t.anim = None;
                }
                continue;
            }
        };
        if room != was_room {
            trace(&format!("room active={room}"));
            was_room = room;
        }
        let (Some(clients), Some(mons)) = (ipc.json("clients"), ipc.json("monitors")) else {
            continue;
        };
        // Adoption also occurs while the room is active. Only flat-desktop gravity is suspended there.
        for c in clients.as_array().into_iter().flatten() {
            if c["mapped"] == true
                && c["hidden"] == false
                && c["fullscreen"].as_i64() == Some(0)
                && !window::has_tag(c, window::MANAGED)
                && !window::has_tag(c, window::OPT_OUT)
                && cfg.matchers.iter().any(|m| m.matches(c, &clients))
            {
                if let Err(e) = apply(&ipc, &cfg, c, "on") {
                    eprintln!("PiP adoption: {e}");
                }
            }
        }
        if room {
            // Hypr3D owns placement (Theatre included). Keep each PiP's last flat slot, drop animations; re-plan on exit.
            for t in tracks.values_mut() {
                t.enter_room();
            }
            continue;
        }
        if cfg.keep_above {
            if let Err(e) = keep_above(
                &ipc,
                &clients,
                &mut unpinned,
                now,
                Duration::from_millis(cfg.settle_ms as u64),
            ) {
                eprintln!("PiP stacking: {e}");
            }
        }
        // HUD bars, sampled every tick; only settled, bar-sized rects constrain PiPs (the dock morphing into the
        // full-pane app drawer is a transient overlay, not a bar).
        {
            let heights: HashMap<String, f64> = mons
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| {
                    let sc = m
                        .get("scale")
                        .and_then(|s| s.as_f64())
                        .unwrap_or(1.0)
                        .max(0.1);
                    // A rotated output's logical height is its mode width.
                    let rotated = m.get("transform").and_then(Value::as_i64).unwrap_or(0) % 2 != 0;
                    let raw = if rotated {
                        m.get("width")
                    } else {
                        m.get("height")
                    };
                    Some((m.get("name")?.as_str()?.to_string(), raw?.as_f64()? / sc))
                })
                .collect();
            let mut samples = Vec::new();
            if let Some(Value::Object(m)) = ipc.json("layers") {
                for (out, mon) in m {
                    for (_, lvl) in mon
                        .get("levels")
                        .and_then(|l| l.as_object())
                        .into_iter()
                        .flatten()
                    {
                        for l in lvl.as_array().into_iter().flatten() {
                            let ns = l.get("namespace").and_then(|n| n.as_str()).unwrap_or("");
                            if cfg.hud_ns.iter().any(|h| h == ns) {
                                let g = |k: &str| l.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
                                samples.push(hud::Sample {
                                    key: format!("{out}/{ns}"),
                                    rect: Rect::new(g("x"), g("y"), g("w"), g("h")),
                                    output_height: heights.get(&out).copied().unwrap_or(0.0),
                                });
                            }
                        }
                    }
                }
            }
            huds.update(&samples, now, cfg.hud_settle, cfg.hud_max_height_frac);
        }
        // candidate PiPs, grouped by monitor id; `frozen` marks a maximized/fullscreen PiP whose pre-fullscreen slot
        // stays reserved (planned around, never moved) so its neighbours hold still and it restores into it.
        let mut by_mon: HashMap<i64, Vec<(String, Rect, bool)>> = HashMap::new();
        // The non-PiP windows on each output's active workspace (not fullscreen): magnet-resize targets.
        let active_ws: HashMap<i64, i64> = mons
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| {
                Some((
                    m.get("id")?.as_i64()?,
                    m.get("activeWorkspace")?.get("id")?.as_i64()?,
                ))
            })
            .collect();
        let mut others_by_mon: HashMap<i64, Vec<Rect>> = HashMap::new();
        for c in clients.as_array().into_iter().flatten() {
            let s = |k: &str| c.get(k).and_then(Value::as_str).unwrap_or("");
            let b = |k: &str| c.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
            let ws = c
                .get("workspace")
                .and_then(|w| w.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("");
            if !b("mapped") || b("hidden") || ws.starts_with("special") {
                continue;
            }
            if window::has_tag(c, window::OPT_OUT) || !window::has_tag(c, window::MANAGED) {
                let at = c.get("at").cloned().unwrap_or_default();
                let sz = c.get("size").cloned().unwrap_or_default();
                let rect = Rect::new(num(&at, 0), num(&at, 1), num(&sz, 0), num(&sz, 1));
                let field = c.get("monitor").and_then(|m| m.as_i64()).unwrap_or(0);
                let mid = monitor_at(&mons, rect.cx(), rect.cy()).unwrap_or(field);
                let ws_id = c
                    .get("workspace")
                    .and_then(|w| w.get("id"))
                    .and_then(|i| i.as_i64());
                if rect.w > 0.0
                    && rect.h > 0.0
                    && c.get("fullscreen").and_then(|f| f.as_i64()).unwrap_or(0) == 0
                    && ws_id.is_some()
                    && active_ws.get(&mid).copied() == ws_id
                {
                    others_by_mon.entry(mid).or_default().push(rect);
                }
                continue;
            }
            if c.get("fullscreen").and_then(|f| f.as_i64()).unwrap_or(0) != 0 {
                if let Some(t) = tracks.get(s("address")) {
                    let kept = t.kept();
                    let mid = monitor_at(&mons, kept.cx(), kept.cy())
                        .unwrap_or_else(|| c.get("monitor").and_then(|m| m.as_i64()).unwrap_or(0));
                    by_mon
                        .entry(mid)
                        .or_default()
                        .push((s("address").to_string(), kept, true));
                }
                continue;
            }
            if !b("floating") {
                continue;
            }
            let at = c.get("at").cloned().unwrap_or_default();
            let sz = c.get("size").cloned().unwrap_or_default();
            let rect = Rect::new(num(&at, 0), num(&at, 1), num(&sz, 0), num(&sz, 1));
            // The monitor owning the window's centre wins: Hyprland keeps a pinned window's old
            // monitor id after it is moved across outputs, which would plan it on the wrong one.
            let field = c.get("monitor").and_then(|m| m.as_i64()).unwrap_or(0);
            let actual_mid = monitor_at(&mons, rect.cx(), rect.cy()).unwrap_or(field);
            let t = tracks
                .entry(s("address").to_string())
                .or_insert_with(|| Track::new(rect, now));
            t.velocity_smoothing = cfg.handling.velocity_smoothing();
            t.observe(rect, now, Duration::from_millis(cfg.settle_ms as u64));
            if let Some(m) = mons
                .as_array()
                .and_then(|all| all.iter().find(|m| m["id"].as_i64() == Some(actual_mid)))
            {
                let g = |k: &str| m.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                let scale = g("scale").max(0.1);
                let rotated = m.get("transform").and_then(Value::as_i64).unwrap_or(0) % 2 != 0;
                let (w, h) = if rotated {
                    (g("height") / scale, g("width") / scale)
                } else {
                    (g("width") / scale, g("height") / scale)
                };
                t.project_throw(rect, now, &cfg, Rect::new(g("x"), g("y"), w, h));
            }
            let mid = actual_mid;
            if actual_mid != field {
                // Re-home it so the compositor renders it on the output it now sits on (pin is kept).
                if let Some(name) = mons
                    .as_array()
                    .and_then(|a| {
                        a.iter()
                            .find(|m| m.get("id").and_then(|i| i.as_i64()) == Some(actual_mid))
                    })
                    .and_then(|m| m.get("name"))
                    .and_then(|n| n.as_str())
                {
                    // move(monitor) resets the position, so put it back where it was dropped.
                    let Ok(id) = window::Identity::read(c) else {
                        continue;
                    };
                    let _ = ipc.send(&format!(
                        "/eval {}hl.dispatch(hl.dsp.window.move({{monitor={},window=target}}));hl.dispatch(hl.dsp.window.move({{x={},y={},window=target}}))",
                        id.guard(), serde_json::to_string(name).unwrap(), rect.x.round(), rect.y.round()
                    ));
                }
            }
            by_mon
                .entry(mid)
                .or_default()
                .push((s("address").to_string(), rect, false));
        }
        let live: Vec<String> = by_mon
            .values()
            .flatten()
            .map(|(a, _, _)| a.clone())
            .collect();
        let before = tracks.len();
        let kept: Vec<&String> = tracks
            .keys()
            .filter(|a| !live.contains(a) && keep_track(a, &live, &clients))
            .collect();
        if !kept.is_empty() {
            trace(&format!(
                "kept {} unplanned PiP track(s) {kept:?}",
                kept.len()
            ));
        }
        tracks.retain(|a, _| keep_track(a, &live, &clients));
        if tracks.len() != before {
            trace(&format!(
                "dropped {} track(s) of closed or unmanaged windows",
                before - tracks.len()
            ));
        }
        latch.retain(
            &mons
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.get("id").and_then(|i| i.as_i64()))
                .collect::<Vec<_>>(),
        );
        for (mid, pips) in by_mon {
            let Some(m) = mons.as_array().and_then(|a| {
                a.iter()
                    .find(|m| m.get("id").and_then(|i| i.as_i64()) == Some(mid))
            }) else {
                continue;
            };
            let sc = m
                .get("scale")
                .and_then(|s| s.as_f64())
                .unwrap_or(1.0)
                .max(0.1);
            let res = m.get("reserved").cloned().unwrap_or_default();
            let (mx, my) = (
                m.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0),
                m.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0),
            );
            let (w, h) = (
                m["width"].as_f64().unwrap_or(0.0),
                m["height"].as_f64().unwrap_or(0.0),
            );
            let (mw, mh) = if m["transform"].as_i64().unwrap_or(0) % 2 != 0 {
                (h / sc, w / sc)
            } else {
                (w / sc, h / sc)
            };
            let fresh = matrix::Bounds {
                output: Rect::new(mx, my, mw, mh),
                area: Rect::new(
                    mx + num(&res, 0),
                    my + num(&res, 1),
                    mw - num(&res, 0) - num(&res, 2),
                    mh - num(&res, 1) - num(&res, 3),
                ),
                huds: huds
                    .rects()
                    .into_iter()
                    .filter(|r| r.cx() >= mx && r.cx() < mx + mw)
                    .collect(),
            };
            // Any maximized/fullscreen window on this output's visible workspace: the HUDs auto-hide and the reserved
            // area collapses, so PiPs keep the last ordinary bounds instead of jumping into the freed space and back.
            let visible_ws = [m.get("activeWorkspace"), m.get("specialWorkspace")]
                .into_iter()
                .flatten()
                .filter_map(|w| w.get("id").and_then(|i| i.as_i64()))
                .filter(|id| *id != 0)
                .collect::<Vec<_>>();
            let fullscreen = clients.as_array().into_iter().flatten().any(|c| {
                c["mapped"] == true
                    && c["hidden"] == false
                    && c["fullscreen"].as_i64().unwrap_or(0) != 0
                    && c["workspace"]["id"]
                        .as_i64()
                        .is_some_and(|id| visible_ws.contains(&id))
            });
            let bounds = latch.bounds(mid, fresh, fullscreen, now, cfg.fullscreen_release);
            let (mon, mon_huds) = (bounds.area, bounds.huds);
            // Current positions with natural sizes (a PiP seen for the first time: its current size).
            let rects: Vec<Rect> = pips
                .iter()
                .map(|(a, r, frozen)| match tracks.get(a) {
                    Some(t) if !*frozen => t.plan_input(*r),
                    Some(t) => {
                        let k = t.kept();
                        Rect::new(k.x, k.y, t.natural.0, t.natural.1)
                    }
                    None => *r,
                })
                .collect();
            let motions: Vec<gravity::Motion> = pips
                .iter()
                .map(|(a, _, frozen)| match tracks.get(a) {
                    Some(t) if !*frozen => t.motion(),
                    _ => gravity::Motion::default(),
                })
                .collect();
            let others = others_by_mon.get(&mid).map_or(&[][..], |v| v.as_slice());
            let targets = gravity::plan_with_motion(
                &rects,
                &motions,
                mon,
                &mon_huds,
                others,
                &rail_params(&cfg, mon),
                &cfg.handling,
            );
            for ((addr, cur, frozen), tgt) in pips.iter().zip(targets) {
                if *frozen {
                    continue;
                }
                let t = tracks
                    .entry(addr.clone())
                    .or_insert_with(|| Track::new(*cur, now));
                if t.anchor_rail.is_none() {
                    t.anchor_rail = Some(gravity::rail_side(*cur, mon));
                }
                if t.natural != (cur.w, cur.h) {
                    trace(&format!(
                        "  ^ {addr} fullscreen={} anim={}",
                        clients
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|c| c["address"].as_str() == Some(addr))
                            .map_or(-1, |c| c["fullscreen"].as_i64().unwrap_or(-1)),
                        t.anim.is_some()
                    ));
                }
                // Leaving the room: hold still (never dispatch) until the room's close has finished moving this window.
                if t.held() {
                    continue;
                }
                t.step_toward(*cur, tgt, now, Duration::from_millis(cfg.settle_ms as u64));
                if t.settled && t.anim.is_none() {
                    t.settle_on(tgt, mon);
                }
                if let Some((p, v, tg)) = t.anim.as_mut() {
                    let goal_rect = *tg;
                    let goal = [tg.x, tg.y, tg.w, tg.h];
                    let mut done = true;
                    let stiffness = cfg.handling.stiffness(cfg.stiffness, p[2], p[3], mon);
                    for i in 0..4 {
                        done &=
                            spring_step(&mut p[i], &mut v[i], goal[i], stiffness, cfg.damping, dt);
                    }
                    let r = Rect::new(
                        p[0].round(),
                        p[1].round(),
                        p[2].round().max(1.0),
                        p[3].round().max(1.0),
                    );
                    let r = gravity::bound_frame(r, mon, &mon_huds, &rail_params(&cfg, mon));
                    for i in 0..4 {
                        let bounded = [r.x, r.y, r.w, r.h][i];
                        if p[i].round() != bounded.round() {
                            p[i] = bounded;
                            v[i] = 0.0;
                        }
                    }
                    let Some(native) = clients
                        .as_array()
                        .and_then(|v| v.iter().find(|w| w["address"].as_str() == Some(addr)))
                    else {
                        continue;
                    };
                    let Ok(id) = window::Identity::read(native) else {
                        continue;
                    };
                    let cmd = format!(
                        "/eval {}hl.dispatch(hl.dsp.window.resize({{x={},y={},exact=true,window=target}}));hl.dispatch(hl.dsp.window.move({{x={},y={},window=target}}))",
                        id.guard(), r.w, r.h, r.x, r.y
                    );
                    let _ = ipc.send(&cmd);
                    t.dispatched(r, now);
                    if done {
                        t.anim = None;
                        t.settled = true;
                        t.exact = false;
                        t.throw_goal = None;
                        t.release_velocity = [0.0; 2];
                        t.settle_on(goal_rect, mon);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod track_tests {
    use super::*;
    const SETTLE: Duration = Duration::from_millis(350);
    #[test]
    fn release_velocity_is_latched_once_and_own_frames_resizes_and_room_never_throw() {
        let doc: toml::Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let cfg = cfg_from(&doc).unwrap();
        let mon = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let t0 = Instant::now();
        let start = Rect::new(100.0, 300.0, 400.0, 225.0);
        let moved = Rect::new(260.0, 300.0, 400.0, 225.0);
        let mut t = Track::new(start, t0);
        let moved_at = t0 + Duration::from_millis(40);
        t.observe(moved, moved_at, SETTLE);
        t.project_throw(moved, moved_at, &cfg, mon);
        assert!(
            t.throw_goal.is_none(),
            "never throw before release/stillness"
        );
        let released = moved_at + SETTLE;
        t.observe(moved, released, SETTLE);
        t.project_throw(moved, released, &cfg, mon);
        let goal = t
            .throw_goal
            .expect("a fast release must project across the monitor");
        assert!(goal.cx() > mon.cx());
        assert!(goal.x >= mon.x && goal.right() <= mon.right());
        t.step_toward(moved, goal, released, SETTLE);
        let frame = Rect::new(700.0, 300.0, 400.0, 225.0);
        t.dispatched(frame, released);
        t.observe(frame, released + Duration::from_millis(16), SETTLE);
        assert_eq!(
            t.throw_goal,
            Some(goal),
            "own spring frames never reseed the throw"
        );
        let resized = Rect::new(frame.x, frame.y, 500.0, 281.25);
        t.observe(resized, released + Duration::from_millis(32), SETTLE);
        assert_eq!(t.release_velocity, [0.0; 2]);
        assert!(t.throw_goal.is_none(), "resize is never a throw");
        t.enter_room();
        assert_eq!(t.release_velocity, [0.0; 2]);
        assert!(t.throw_goal.is_none());
    }

    #[test]
    fn a_move_records_its_anchor_and_smoothed_velocity_but_a_resize_never_does() {
        let t0 = Instant::now();
        let r0 = Rect::new(10.0, 10.0, 200.0, 100.0);
        let mut t = Track::new(r0, t0);
        t.settled = true;
        t.velocity_smoothing = 0.6;
        assert_eq!(t.motion(), gravity::Motion::default());
        let t1 = t0 + Duration::from_millis(50);
        t.observe(Rect::new(60.0, 10.0, 200.0, 100.0), t1, SETTLE);
        assert_eq!(t.anchor, Some(r0), "the anchor is where the drag started");
        assert!(
            (t.drag_velocity[0] - 0.6 * 1000.0).abs() < 1e-6,
            "{:?}",
            t.drag_velocity
        );
        let t2 = t1 + Duration::from_millis(50);
        t.observe(Rect::new(120.0, 10.0, 200.0, 100.0), t2, SETTLE);
        assert_eq!(t.anchor, Some(r0), "kept across drag steps");
        assert!(t.motion().velocity[0] > 500.0);
        t.settle_on(
            Rect::new(1448.0, 10.0, 200.0, 100.0),
            Rect::new(0.0, 0.0, 1920.0, 1080.0),
        );
        assert_eq!(
            (t.anchor, t.drag_velocity, t.anchor_rail),
            (None, [0.0; 2], Some(true))
        );
        // A resize is not a drag: no anchor, no speed.
        let mut r = Track::new(r0, t0);
        r.settled = true;
        r.observe(Rect::new(10.0, 10.0, 300.0, 150.0), t1, SETTLE);
        assert_eq!((r.anchor, r.drag_velocity), (None, [0.0; 2]));
        assert_eq!(
            r.natural,
            (300.0, 150.0),
            "an operator resize is the natural size"
        );
    }
    /// The magnet-resized size the daemon dispatches is its own frame: it never becomes the natural size, so the next
    /// plan starts from the size the operator chose and reproduces the snapped target.
    #[test]
    fn a_magnet_resized_frame_never_becomes_the_natural_size() {
        let t0 = Instant::now();
        let natural = Rect::new(982.0, 100.0, 930.0, 523.0);
        let mut t = Track::new(natural, t0);
        t.settled = true;
        let snapped = Rect::new(978.0, 100.0, 934.0, 523.0);
        t.dispatched(snapped, t0 + Duration::from_millis(16));
        t.observe(snapped, t0 + Duration::from_millis(32), SETTLE);
        assert_eq!(t.natural, (930.0, 523.0));
        assert_eq!(t.plan_input(snapped), Rect::new(978.0, 100.0, 930.0, 523.0));
        assert_eq!(t.anchor, None, "our own frame is not a drag");
    }
    #[test]
    fn the_flick_model_never_projects_a_throw() {
        let mut doc: toml::Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        doc["desktop"]["pip_gravity"]
            .as_table_mut()
            .unwrap()
            .insert("mass_model".into(), toml::Value::String("flick".into()));
        let cfg = cfg_from(&doc).unwrap();
        let t0 = Instant::now();
        let mut t = Track::new(Rect::new(100.0, 300.0, 400.0, 225.0), t0);
        let moved = Rect::new(260.0, 300.0, 400.0, 225.0);
        t.observe(moved, t0 + Duration::from_millis(40), SETTLE);
        let released = t0 + Duration::from_millis(40) + SETTLE;
        t.observe(moved, released, SETTLE);
        t.project_throw(moved, released, &cfg, Rect::new(0.0, 0.0, 1920.0, 1080.0));
        assert!(
            t.throw_goal.is_none(),
            "the drag speed enters the rail choice instead"
        );
        assert!(t.motion().anchor.is_some());
    }

    /// Settled in a squeezed slot (our own plan) with the natural size the operator chose, then the room ran.
    fn roomed(t0: Instant) -> (Track, Rect) {
        let slot = Rect::new(1172.0, 140.0, 212.0, 100.0);
        let mut t = Track::new(Rect::new(1172.0, 140.0, 272.0, 128.0), t0);
        t.last = slot;
        t.settled = true;
        t.enter_room();
        (t, slot)
    }
    #[test]
    fn returning_from_the_room_restores_the_kept_slot_and_natural_size_once_the_window_is_still() {
        let t0 = Instant::now();
        let (mut t, slot) = roomed(t0);
        let room_left = Rect::new(1153.0, 571.0, 231.0, 109.0); // moved and re-rastered by Hypr3D
        assert_eq!(
            t.plan_input(room_left),
            Rect::new(slot.x, slot.y, 272.0, 128.0),
            "plans from the kept slot and the natural size"
        );
        let exit = t0 + Duration::from_secs(5);
        t.observe(room_left, exit, SETTLE);
        assert!(
            t.held(),
            "the first flat tick only starts the stillness run"
        );
        t.observe(room_left, exit + Duration::from_millis(200), SETTLE);
        assert!(t.held(), "not yet still for settle_ms");
        let now = exit + SETTLE;
        t.observe(room_left, now, SETTLE);
        assert_eq!(
            t.natural,
            (272.0, 128.0),
            "the room's raster size is not an operator resize"
        );
        assert!(
            !t.held() && !t.settled && now.duration_since(t.stable_since) >= SETTLE,
            "released: restored at once, no further wait"
        );
        assert_eq!(
            t.plan_input(room_left),
            Rect::new(1153.0, 571.0, 272.0, 128.0),
            "afterwards ordinary planning from the current position"
        );
    }
    /// The verifier's live2 trace: after `room active=false` Hypr3D's close kept moving and resizing the window for twelve
    /// ticks (218x103 -> 264x125 while it flew back), and the old release on the first flat tick took each frame for an
    /// operator resize.
    #[test]
    fn the_rooms_close_animation_over_several_ticks_never_becomes_the_natural_size() {
        let t0 = Instant::now();
        let (mut t, slot) = roomed(t0);
        let mut now = t0 + Duration::from_secs(5);
        let close: Vec<Rect> = (0..12)
            .map(|i| {
                let k = i as f64;
                Rect::new(
                    1169.0 - 4.0 * k,
                    590.0 - 24.0 * k,
                    215.0 + 4.0 * k,
                    102.0 + 2.0 * k,
                )
            })
            .collect();
        for f in &close {
            t.observe(*f, now, SETTLE);
            assert_eq!(
                t.natural,
                (272.0, 128.0),
                "room frame {f:?} is not an operator resize"
            );
            assert!(t.held(), "still moving: the room keeps ownership");
            assert_eq!(
                t.plan_input(*f),
                Rect::new(slot.x, slot.y, 272.0, 128.0),
                "neighbours plan around the kept slot meanwhile"
            );
            now += Duration::from_millis(16);
        }
        // the animation ended where it ended; still for settle_ms -> released into the kept slot with the natural size
        let end = *close.last().unwrap();
        t.observe(end, now, SETTLE);
        t.observe(end, now + SETTLE, SETTLE);
        assert!(!t.held());
        assert_eq!(t.natural, (272.0, 128.0));
        // re-entering the room before a release finished keeps the original flat slot, not the room geometry
        let (mut t, slot) = roomed(t0);
        t.observe(close[0], now, SETTLE);
        t.enter_room();
        assert_eq!(t.kept(), slot);
    }
    /// live2 of this round: the room's close left one PiP at y=677 for its kept slot y=678 (inside SETTLE_PX), and the
    /// ordinary settle tolerance kept it there for good.
    #[test]
    fn a_release_a_pixel_off_the_kept_slot_still_restores_it_exactly() {
        let t0 = Instant::now();
        let (mut t, slot) = roomed(t0);
        let off = Rect::new(slot.x, slot.y - 1.0, slot.w, slot.h);
        let exit = t0 + Duration::from_secs(5);
        t.observe(off, exit, SETTLE);
        t.observe(off, exit + SETTLE, SETTLE);
        assert!(!t.held());
        t.step_toward(off, slot, exit + SETTLE, SETTLE);
        assert!(
            t.anim.is_some_and(|(_, _, goal)| goal == slot),
            "animates the last pixel back into the kept slot"
        );
        // ordinary operation keeps the tolerance: a settled window a pixel off its target is not re-animated
        let mut u = Track::new(off, t0);
        u.step_toward(off, slot, t0 + SETTLE, SETTLE);
        assert!(
            u.settled && u.anim.is_none(),
            "no jitter for sub-SETTLE_PX differences outside a room release"
        );
        // exactly on the slot: settles without dispatching
        let (mut t, slot) = roomed(t0);
        t.observe(slot, exit, SETTLE);
        t.observe(slot, exit + SETTLE, SETTLE);
        t.step_toward(slot, slot, exit + SETTLE, SETTLE);
        assert!(t.settled && t.anim.is_none() && !t.exact);
    }
    #[test]
    fn expired_dispatched_frames_no_longer_hide_a_later_operator_resize() {
        let t0 = Instant::now();
        let mut t = Track::new(Rect::new(8.0, 140.0, 272.0, 128.0), t0);
        let frames = [
            Rect::new(8.0, 150.0, 262.0, 123.0),
            Rect::new(8.0, 160.0, 240.0, 113.0),
            Rect::new(8.0, 180.0, 212.0, 100.0),
        ];
        for (i, f) in frames.iter().enumerate() {
            t.dispatched(*f, t0 + Duration::from_millis(16 * i as u64));
        }
        t.settled = true;
        t.observe(frames[2], t0 + Duration::from_millis(48), SETTLE); // settled on our last frame
                                                                      // 60 s later the operator drags the bottom-right edge to exactly the size of an old animation frame
        let later = t0 + Duration::from_secs(60);
        t.observe(Rect::new(8.0, 180.0, 240.0, 113.0), later, SETTLE);
        assert_eq!(
            t.natural,
            (240.0, 113.0),
            "an operator resize long after the animation is the operator's"
        );
        assert!(!t.settled && t.stable_since == later);
        // within the grace the same observation is still a lagging frame of ours
        let mut t = Track::new(Rect::new(8.0, 140.0, 272.0, 128.0), t0);
        for (i, f) in frames.iter().enumerate() {
            t.dispatched(*f, t0 + Duration::from_millis(16 * i as u64));
        }
        t.observe(
            Rect::new(8.0, 180.0, 240.0, 113.0),
            t0 + Duration::from_millis(200),
            SETTLE,
        );
        assert_eq!(t.natural, (272.0, 128.0));
    }
    #[test]
    fn negative_control_an_operator_resize_updates_the_natural_size_and_waits_for_the_release() {
        let t0 = Instant::now();
        let mut t = Track::new(Rect::new(8.0, 140.0, 272.0, 128.0), t0);
        t.settled = true;
        let now = t0 + Duration::from_secs(1);
        t.observe(Rect::new(8.0, 140.0, 400.0, 188.0), now, SETTLE);
        assert_eq!(t.natural, (400.0, 188.0));
        assert!(
            !t.settled && t.stable_since == now,
            "waits settle_ms after the operator lets go"
        );
        // A pure move keeps the natural size.
        t.observe(
            Rect::new(300.0, 300.0, 400.0, 188.0),
            now + Duration::from_secs(1),
            SETTLE,
        );
        assert_eq!(t.natural, (400.0, 188.0));
    }
    #[test]
    fn a_transiently_unplanned_pip_keeps_its_track_until_it_closes_or_leaves_pip() {
        let managed = serde_json::json!([{"address":"0x1","tags":[window::MANAGED],"hidden":true},{"address":"0x2","tags":[]}]);
        assert!(
            keep_track("0x1", &[], &managed),
            "hidden / special workspace / room transition: keep"
        );
        assert!(
            keep_track("0x3", &["0x3".to_string()], &managed),
            "planned this tick"
        );
        assert!(!keep_track("0x2", &[], &managed), "left PiP");
        assert!(!keep_track("0x9", &[], &managed), "closed");
        let opted =
            serde_json::json!([{"address":"0x1","tags":[window::MANAGED, window::OPT_OUT]}]);
        assert!(!keep_track("0x1", &[], &opted), "opted out");
    }
    #[test]
    fn a_lagging_compositor_showing_an_older_frame_of_ours_is_not_an_operator_resize() {
        let t0 = Instant::now();
        let mut t = Track::new(Rect::new(8.0, 140.0, 272.0, 128.0), t0);
        let frames = [
            Rect::new(8.0, 150.0, 262.0, 123.0),
            Rect::new(8.0, 160.0, 250.0, 118.0),
            Rect::new(8.0, 168.0, 240.0, 113.0),
        ];
        for f in frames {
            t.dispatched(f, t0);
        }
        t.anim = Some((
            [8.0, 168.0, 240.0, 113.0],
            [0.0; 4],
            Rect::new(8.0, 180.0, 212.0, 100.0),
        ));
        t.observe(frames[0], t0 + Duration::from_millis(48), SETTLE); // the compositor is two frames behind
        assert_eq!(
            t.natural,
            (272.0, 128.0),
            "an in-flight frame of ours never becomes the natural size"
        );
        assert!(t.anim.is_some(), "the animation continues");
        // negative control: the single-frame memory the daemon had before misreads the same lag as an operator resize
        let mut old = Track::new(Rect::new(8.0, 140.0, 272.0, 128.0), t0);
        old.dispatched(frames[2], t0);
        old.expected.drain(..old.expected.len() - 1);
        old.observe(frames[0], t0 + Duration::from_millis(48), SETTLE);
        assert_eq!(
            old.natural,
            (262.0, 123.0),
            "one remembered frame: the lagging frame is taken for an operator resize"
        );
    }
    #[test]
    fn a_size_that_lags_the_position_is_still_ours_but_a_foreign_size_is_not() {
        let t0 = Instant::now();
        let mut t = Track::new(Rect::new(8.0, 140.0, 272.0, 128.0), t0);
        let frames = [
            Rect::new(8.0, 150.0, 262.0, 123.0),
            Rect::new(8.0, 160.0, 250.0, 118.0),
            Rect::new(8.0, 168.0, 240.0, 113.0),
        ];
        for f in frames {
            t.dispatched(f, t0);
        }
        // newest position, the client still at the oldest size
        t.observe(
            Rect::new(8.0, 168.0, 262.0, 123.0),
            t0 + Duration::from_millis(48),
            SETTLE,
        );
        assert_eq!(t.natural, (272.0, 128.0));
        // whole-frame matching (the previous rule) misreads the same observation
        assert!(
            !t.expected.iter().any(|e| (e.x - 8.0).abs() < 3.0
                && (e.y - 168.0).abs() < 3.0
                && (e.w - 262.0).abs() < 3.0),
            "no single frame matches"
        );
        // negative control: a size we never dispatched is the operator's
        t.observe(
            Rect::new(8.0, 168.0, 400.0, 188.0),
            t0 + Duration::from_millis(64),
            SETTLE,
        );
        assert_eq!(t.natural, (400.0, 188.0));
    }
    #[test]
    fn our_own_animation_frames_never_change_the_natural_size() {
        let t0 = Instant::now();
        let mut t = Track::new(Rect::new(8.0, 140.0, 272.0, 128.0), t0);
        let frame = Rect::new(8.0, 160.0, 212.0, 100.0);
        t.dispatched(frame, t0);
        t.settled = true;
        t.observe(frame, t0 + Duration::from_millis(16), SETTLE);
        assert_eq!(t.natural, (272.0, 128.0));
        assert!(t.settled);
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::*;
    /// An event storm (10 000 events in ~250 ms) never ticks faster than the floor; the unpaced loop ticked per event.
    #[test]
    fn an_event_storm_is_coalesced_to_at_most_one_tick_per_floor() {
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let storm = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_millis(250);
            let mut n = 0u32;
            while Instant::now() < end {
                let _ = tx.try_send(());
                n += 1;
                if n.is_multiple_of(40) {
                    std::thread::sleep(Duration::from_micros(1000));
                }
            }
            n
        });
        let floor = Duration::from_millis(16);
        let (start, mut last, mut ticks) = (Instant::now(), Instant::now(), 0u32);
        while start.elapsed() < Duration::from_millis(250) {
            wait_tick(&rx, Duration::from_millis(120), last, floor);
            last = Instant::now();
            ticks += 1;
        }
        let sent = storm.join().unwrap();
        assert!(sent > 1000, "storm too small: {sent}");
        assert!(ticks <= 250 / 16 + 2, "{ticks} ticks for {sent} events");
        // negative control: without the floor the same receiver ticks on (nearly) every event
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let storm = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_millis(100);
            while Instant::now() < end {
                let _ = tx.try_send(());
                std::thread::sleep(Duration::from_micros(200));
            }
        });
        let (start, mut last, mut unpaced) = (Instant::now(), Instant::now(), 0u32);
        while start.elapsed() < Duration::from_millis(100) {
            wait_tick(&rx, Duration::from_millis(120), last, Duration::ZERO);
            last = Instant::now();
            unpaced += 1;
        }
        storm.join().unwrap();
        assert!(
            unpaced > 3 * (100 / 16 + 2),
            "unpaced loop should tick per event: {unpaced}"
        );
    }
    #[test]
    fn map_and_fullscreen_wake_but_per_frame_title_updates_do_not() {
        for e in [
            "openwindow",
            "closewindow",
            "fullscreen",
            "pin",
            "changefloatingmode",
        ] {
            assert!(WAKE_EVENTS.contains(&e), "{e}");
        }
        for e in ["windowtitle", "windowtitlev2", "mousemove"] {
            assert!(!WAKE_EVENTS.contains(&e), "{e} must not wake the loop");
        }
    }
    /// Hyprland's socket2 has no resize event, and `movewindow` duplicates `movewindowv2`: a geometry change wakes the
    /// active poll (`active_poll_ms`) while a PiP is unsettled, never a made-up event name that can never arrive.
    #[test]
    fn every_wake_event_is_a_real_socket2_event() {
        const SOCKET2: &[&str] = &[
            "workspace",
            "workspacev2",
            "focusedmon",
            "focusedmonv2",
            "activewindow",
            "activewindowv2",
            "fullscreen",
            "monitorremoved",
            "monitorremovedv2",
            "monitoradded",
            "monitoraddedv2",
            "createworkspace",
            "createworkspacev2",
            "destroyworkspace",
            "destroyworkspacev2",
            "moveworkspace",
            "moveworkspacev2",
            "renameworkspace",
            "activespecial",
            "activespecialv2",
            "activelayout",
            "openwindow",
            "closewindow",
            "movewindow",
            "movewindowv2",
            "openlayer",
            "closelayer",
            "submap",
            "changefloatingmode",
            "urgent",
            "screencast",
            "windowtitle",
            "windowtitlev2",
            "togglegroup",
            "moveintogroup",
            "moveoutofgroup",
            "ignoregrouplock",
            "lockgroups",
            "configreloaded",
            "pin",
            "minimized",
            "bell",
        ];
        for e in WAKE_EVENTS {
            assert!(SOCKET2.contains(e), "{e} is not a Hyprland socket2 event");
        }
        for e in ["resizewindow", "resizewindowv2"] {
            assert!(!WAKE_EVENTS.contains(&e), "{e} does not exist");
        }
    }
    #[test]
    fn without_events_the_poll_timeout_still_ticks() {
        let (_tx, rx) = mpsc::sync_channel::<()>(1);
        let t = Instant::now();
        wait_tick(
            &rx,
            Duration::from_millis(30),
            Instant::now(),
            Duration::from_millis(16),
        );
        let e = t.elapsed();
        assert!(
            e >= Duration::from_millis(29) && e < Duration::from_millis(200),
            "{e:?}"
        );
    }
}

#[cfg(test)]
mod matcher_tests {
    use super::*;
    #[test]
    fn discord_popout_uses_stable_initial_title() {
        let m = Matcher {
            class: Some(Regex::new("(?i)^discord$").unwrap()),
            initial_title: Some(Regex::new("^Discord Popout$").unwrap()),
            title: None,
            sibling_class: None,
        };
        let pop = serde_json::json!({"class":"discord","title":"Changing channel name","initialTitle":"Discord Popout"});
        assert!(m.matches(&pop, &Value::Null));
        let main = serde_json::json!({"class":"discord","title":"Discord Popout","initialTitle":"#general | Server - Discord"});
        assert!(!m.matches(&main, &Value::Null));
    }
    /// The shipped SSOT rules: Discord (native/Flatpak/PTB/Canary/Vesktop) call, stream and video popouts, Spotify's
    /// mini-player, browser PiP; and the windows that must never be captured.
    #[test]
    fn shipped_rules_adopt_spotify_discord_and_browser_pip_only() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let doc: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let ms = matchers_from(&doc["desktop"]["pip_gravity"]).unwrap();
        let all = serde_json::json!([{"address":"0x10","pid":500,"class":"Spotify","title":"Spotify Premium","initialTitle":"Spotify"}]);
        let hit = |w: serde_json::Value| ms.iter().any(|m| m.matches(&w, &all));
        for (class, initial) in [
            ("discord", "Discord Popout"),
            ("com.discordapp.Discord", "Discord Popout"),
            ("discordcanary", "Discord Popout"),
            ("vesktop", "Discord Popout"),
        ] {
            assert!(
                hit(
                    serde_json::json!({"address":"0x1","pid":1,"class":class,"title":"Voice Connected","initialTitle":initial})
                ),
                "{class} popout"
            );
        }
        assert!(
            hit(
                serde_json::json!({"address":"0x2","pid":500,"class":"chromium-browser","title":"Any track • Any artist","initialTitle":"Spotify"})
            ),
            "Spotify mini-player"
        );
        assert!(hit(
            serde_json::json!({"address":"0x3","pid":2,"class":"firefox","title":"Picture-in-Picture","initialTitle":"Picture-in-Picture"})
        ));
        assert!(hit(
            serde_json::json!({"address":"0x4","pid":3,"class":"chromium","title":"Picture in picture","initialTitle":"Picture in picture"})
        ));
        // negative controls: the Discord and Spotify main windows, an unrelated Chromium window, a channel named like a popout
        assert!(!hit(
            serde_json::json!({"address":"0x5","pid":1,"class":"discord","title":"Friends - Discord","initialTitle":"Discord"})
        ));
        assert!(!hit(
            serde_json::json!({"address":"0x6","pid":1,"class":"discord","title":"Discord Popout","initialTitle":"#general | Server - Discord"})
        ));
        assert!(!hit(
            serde_json::json!({"address":"0x10","pid":500,"class":"Spotify","title":"Spotify Premium","initialTitle":"Spotify"})
        ));
        assert!(!hit(
            serde_json::json!({"address":"0x7","pid":900,"class":"chromium-browser","title":"Any track • Any artist","initialTitle":"New Tab"})
        ));
        assert!(!hit(
            serde_json::json!({"address":"0x8","pid":4,"class":"Alacritty","title":"Discord Popout","initialTitle":"Discord Popout"})
        ));
    }
    #[test]
    fn spotify_browser_tab_is_not_the_native_miniplayer() {
        let m = Matcher {
            class: Some(Regex::new("^chromium-browser$").unwrap()),
            initial_title: None,
            sibling_class: Some(Regex::new("(?i)^spotify$").unwrap()),
            title: None,
        };
        let pop = serde_json::json!({"address":"0x1","pid":123,"class":"chromium-browser","initialTitle":"Spotify - Web Player: Music for everyone"});
        assert!(!m.matches(&pop, &serde_json::json!([])));
        assert!(!m.matches(
            &pop,
            &serde_json::json!([{"address":"0x2","pid":124,"class":"spotify"}])
        ));
        assert!(m.matches(
            &pop,
            &serde_json::json!([{"address":"0x2","pid":123,"class":"spotify"}])
        ));
        let mut track = pop.clone();
        track["initialTitle"] = serde_json::json!("Any track • Any artist");
        assert!(m.matches(
            &track,
            &serde_json::json!([{"address":"0x2","pid":123,"class":"spotify"}])
        ));
    }
}

#[cfg(test)]
mod cfg_tests {
    use super::*;
    fn shipped() -> toml::Value {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }
    #[test]
    fn throw_policy_requires_positive_force_and_consistent_speed_bounds() {
        for (key, value) in [
            ("throw_deceleration_px_s2", 0.0),
            ("throw_max_speed_px_s", 100.0),
            ("throw_min_speed_px_s", -1.0),
        ] {
            let mut doc = shipped();
            doc["desktop"]["pip_gravity"]
                .as_table_mut()
                .unwrap()
                .insert(key.into(), toml::Value::Float(value));
            assert!(cfg_from(&doc).is_err(), "{key}");
        }
    }
    #[test]
    fn the_shipped_ssot_sets_every_key() {
        let c = cfg_from(&shipped()).unwrap();
        assert_eq!(
            (c.params.min_w_px, c.params.size_snap, c.fullscreen_release),
            (160.0, 24.0, Duration::from_millis(600))
        );
        assert!(missing_optional(&shipped()).is_empty());
        // Merged from mios-pip-resize-gravity, on by default; the default mass model stays inertia.
        assert_eq!(
            (
                c.handling.resize_snap,
                c.handling.rail_swap,
                c.handling.rail_swap_travel_frac
            ),
            (32.0, 120.0, 0.25)
        );
        assert_eq!(c.handling.mass, MassModel::Inertia);
        assert!(
            shipped()["desktop"]["pip_gravity"].get("flick").is_some(),
            "the flick table ships"
        );
    }
    #[test]
    fn the_flick_model_is_selected_by_the_ssot_and_validated() {
        let with = |k: &str, v: toml::Value| {
            let mut doc = shipped();
            doc["desktop"]["pip_gravity"]
                .as_table_mut()
                .unwrap()
                .insert(k.into(), v);
            doc
        };
        let c = cfg_from(&with("mass_model", toml::Value::String("flick".into()))).unwrap();
        let MassModel::Flick(f) = &c.handling.mass else {
            panic!("flick not selected")
        };
        assert_eq!(
            (
                f.min_mass,
                f.swap_speed,
                f.swap_distance,
                f.pull,
                f.stiffness,
                f.velocity_smoothing
            ),
            (
                0.1,
                [150.0, 30.0],
                [0.5, 0.05],
                [0.6, 0.04],
                [0.7, 0.03],
                0.6
            )
        );
        assert!(cfg_from(&with("mass_model", toml::Value::String("heavy".into()))).is_err());
        let mut no_table = with("mass_model", toml::Value::String("flick".into()));
        no_table["desktop"]["pip_gravity"]
            .as_table_mut()
            .unwrap()
            .remove("flick");
        assert!(cfg_from(&no_table).is_err(), "flick needs its table");
        let mut bad = shipped();
        bad["desktop"]["pip_gravity"]["flick"]
            .as_table_mut()
            .unwrap()
            .insert(
                "pull".into(),
                toml::Value::Array(vec![toml::Value::Float(-1.0), toml::Value::Float(0.1)]),
            );
        assert!(
            cfg_from(&bad).is_err(),
            "a malformed flick table is refused even under inertia"
        );
        assert!(cfg_from(&with("rail_swap_travel_frac", toml::Value::Float(0.0))).is_err());
        assert!(cfg_from(&with("resize_snap_proximity_px", toml::Value::Integer(-1))).is_err());
    }
    /// The binary installed before the SSOT that introduced its newer keys (deployment order): those features are off,
    /// the daemon (and `check`, the service's ExecStartPre) still runs.
    #[test]
    fn an_older_ssot_without_the_newer_keys_turns_those_features_off_instead_of_failing() {
        let mut doc = shipped();
        let acc = doc["desktop"]["pip_gravity"].as_table_mut().unwrap();
        for k in OPTIONAL_KEYS {
            acc.remove(*k);
        }
        let c = cfg_from(&doc).expect("older SSOT accepted");
        assert_eq!(
            (c.params.min_w_px, c.params.size_snap, c.fullscreen_release),
            (0.0, 0.0, Duration::ZERO)
        );
        assert_eq!(
            c.handling,
            Handling::default(),
            "no magnet-resize, nearer-half rails, inertia"
        );
        assert_eq!(missing_optional(&doc), OPTIONAL_KEYS.to_vec());
        // negative controls: an invalid value is still rejected, and so is a missing original key
        let mut bad = shipped();
        bad["desktop"]["pip_gravity"]
            .as_table_mut()
            .unwrap()
            .insert("min_width_px".into(), toml::Value::Integer(-1));
        assert!(cfg_from(&bad).is_err());
        let mut old = shipped();
        old["desktop"]["pip_gravity"]
            .as_table_mut()
            .unwrap()
            .remove("settle_ms");
        assert_eq!(
            cfg_from(&old).err().as_deref(),
            Some("[desktop.pip_gravity].settle_ms missing")
        );
    }
}
