// AI-hint: miosd framerate, pure part: Hyprland monitors -> per-output mechanism (VRR cap, advertised-mode fallback,
//          uncapped, excluded), nearest advertised mode or (modes = "extended-vblank") the panel's fastest EDID timing
//          slowed to D by a longer vertical front porch (a modeline: DP-3 90 Hz), the one `hyprctl eval` chunk that sets the cap / glass / Hypr3D
//          rates, the state file, the gaming exit hold and the modeset hysteresis. No I/O: unit-tested on fixtures.
// AI-related: src/mios-rs/miosd/src/framerate.rs, tools/native/mios-resolver/src/framerate.rs, usr/share/mios/mios.toml [desktop.framerate]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use mios_resolver::edid_timing::{self, RangeLimits, Timing};
use mios_resolver::framerate::{
    whole_hz, Inputs, Mechanism, OutputState, Policy, Rates, State, STATE_VERSION,
};
use serde_json::Value as Json;

/// One output as `hyprctl monitors all -j` reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
    /// advertised (EDID) modes: (width, height, refresh Hz)
    pub modes: Vec<(u32, u32, f64)>,
    /// adaptive sync active on the output now
    pub vrr: bool,
    pub disabled: bool,
    pub dpms: bool,
    pub mirror: bool,
    pub x: i64,
    pub y: i64,
    pub scale: f64,
    pub transform: i64,
    /// the framebuffer format, "" when the compositor does not report one
    pub format: String,
    /// make|model|serial: the panel identity bad modes are keyed by
    pub identity: String,
    /// the panel's EDID timings (sysfs; None for a virtual output or an unreadable EDID)
    pub edid: Option<Edid>,
}

/// What the plan needs from an EDID: every detailed timing and the range limits descriptor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edid {
    pub timings: Vec<Timing>,
    pub range: Option<RangeLimits>,
}

impl Edid {
    /// None when the blob carries no detailed timing (not an EDID, or a truncated read).
    pub fn parse(bytes: &[u8]) -> Option<Edid> {
        let timings = edid_timing::detailed_timings(bytes);
        (!timings.is_empty()).then(|| Edid {
            timings,
            range: edid_timing::range_limits(bytes),
        })
    }
}

/// Size and refresh of a mode string: an advertised "WxH@Hz" or a modeline (its timing's own refresh).
pub fn mode_dims(s: &str) -> Option<(u32, u32, f64)> {
    parse_mode(s)
        .or_else(|| Timing::parse_modeline(s).map(|t| (t.hdisplay, t.vdisplay, t.refresh_hz())))
}

/// "1920x1080@143.998Hz" / "1920x1080@60.00" -> (1920, 1080, 143.998)
pub fn parse_mode(s: &str) -> Option<(u32, u32, f64)> {
    let s = s.trim().trim_end_matches("Hz");
    let (size, hz) = s.split_once('@')?;
    let (w, h) = size.split_once('x')?;
    let hz: f64 = hz.parse().ok()?;
    (hz.is_finite() && hz > 0.0).then_some((w.parse().ok()?, h.parse().ok()?, hz))
}

pub fn mode_string(w: u32, h: u32, hz: f64) -> String {
    format!("{w}x{h}@{hz:.2}")
}

pub fn parse_monitors(v: &Json) -> Vec<Monitor> {
    let s = |m: &Json, k: &str| m.get(k).and_then(Json::as_str).unwrap_or("").to_owned();
    let f = |m: &Json, k: &str| m.get(k).and_then(Json::as_f64).unwrap_or(0.0);
    let b = |m: &Json, k: &str| m.get(k).and_then(Json::as_bool).unwrap_or(false);
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let name = s(m, "name");
            if name.is_empty() {
                return None;
            }
            let mirror = !matches!(
                m.get("mirrorOf").and_then(Json::as_str),
                None | Some("none") | Some("")
            );
            Some(Monitor {
                width: f(m, "width") as u32,
                height: f(m, "height") as u32,
                refresh: f(m, "refreshRate"),
                modes: m
                    .get("availableModes")
                    .and_then(Json::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_str().and_then(parse_mode))
                    .collect(),
                vrr: b(m, "vrr"),
                disabled: b(m, "disabled"),
                dpms: m.get("dpmsStatus").and_then(Json::as_bool).unwrap_or(true),
                mirror,
                x: f(m, "x") as i64,
                y: f(m, "y") as i64,
                scale: m.get("scale").and_then(Json::as_f64).unwrap_or(1.0),
                transform: f(m, "transform") as i64,
                format: s(m, "currentFormat"),
                identity: format!("{}|{}|{}", s(m, "make"), s(m, "model"), s(m, "serial")),
                edid: None,
                name,
            })
        })
        .collect()
}

impl Monitor {
    /// Enabled, not mirroring, and not on the exclusion list: the outputs the policy holds.
    pub fn local(&self, policy: &Policy) -> bool {
        !self.disabled && !self.mirror && !policy.excluded(&self.name)
    }

    /// The largest advertised refresh at the current resolution (the current refresh when nothing is advertised).
    pub fn max_hz(&self) -> f64 {
        self.modes
            .iter()
            .filter(|(w, h, _)| *w == self.width && *h == self.height)
            .map(|m| m.2)
            .fold(self.refresh, f64::max)
    }
}

/// How D is held on one output.
#[derive(Clone, Debug, PartialEq)]
pub enum Mech {
    /// the pacing plugin caps commits at `cap` Hz (0 = no cap) on an output running VRR
    VrrCap,
    /// switch to this mode: advertised ("WxH@Hz") or an extended-vblank modeline ("modeline <MHz> hd hss hse ht ...")
    Mode(String),
    /// nothing holds D here (no VRR, mechanism = "cap", no plugin, or a pinned mode)
    Uncapped(&'static str),
    /// a remote/virtual output: its own pacing
    Excluded,
}

impl Mech {
    pub fn name(&self) -> &'static str {
        match self {
            Mech::VrrCap => "vrr-cap",
            Mech::Mode(_) => "mode",
            Mech::Uncapped(_) => "uncapped",
            Mech::Excluded => "excluded",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct OutputPlan {
    pub mech: Mech,
    pub cap_hz: u32,
    pub max_hz: u32,
    pub refresh_hz: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub scene_scale: Option<(f64, bool)>,
    pub glass_scale: Option<f64>,
    pub rates: Rates,
    pub max_hz: Option<u32>,
    pub outputs: BTreeMap<String, OutputPlan>,
}

/// What the plan may use on this compositor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Env {
    /// A maximized or fullscreen focused window on a local output.
    pub covered: bool,
    /// plugin:mios_pacing:* options exist (the plugin is loaded)
    pub pacing: bool,
    /// [desktop.hyprland.mios-pacing.config].require_vrr
    pub require_vrr: bool,
    /// outputs whose mode the operator pinned ([desktop.hyprland.monitors.<name>].mode = "WxH@Hz")
    pub pinned: BTreeSet<String>,
    /// identity -> modes that failed verification once
    pub bad: BTreeMap<String, BTreeSet<String>>,
    /// panel identities whose last automatic modeset the operator did not confirm in time: no more automatic modesets
    /// there (the output goes back to its baseline) until `miosd framerate confirm-mode --reset`
    pub declined: BTreeSet<String>,
}

/// The advertised mode at the output's resolution nearest `target` Hz (ties: the higher rate), never a blocklisted one.
pub fn nearest_mode(m: &Monitor, target: f64, bad: Option<&BTreeSet<String>>) -> Option<String> {
    m.modes
        .iter()
        .filter(|(w, h, _)| *w == m.width && *h == m.height)
        .map(|(w, h, hz)| (mode_string(*w, *h, *hz), *hz))
        .filter(|(s, _)| !bad.is_some_and(|b| b.contains(s)))
        .min_by(|a, b| {
            let da = (a.1 - target).abs();
            let db = (b.1 - target).abs();
            da.partial_cmp(&db)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
        })
        .map(|(s, _)| s)
}

/// `modes = "extended-vblank"`: the fastest EDID timing at the output's size slowed to `target` Hz by a longer
/// vertical front porch, as a modeline. None without an EDID timing at that size, when the target is the base timing's
/// own rate (an advertised mode then), or when the panel's range or the line granularity cannot carry it.
pub fn extended_mode(m: &Monitor, target: f64, tolerance_hz: f64) -> Result<String, String> {
    let e = m.edid.as_ref().ok_or("no EDID")?;
    let base = edid_timing::fastest_at(&e.timings, m.width, m.height)
        .ok_or_else(|| format!("no EDID timing at {}x{}", m.width, m.height))?;
    if (base.refresh_hz() - target).abs() <= tolerance_hz {
        return Err(format!("{target} Hz is the base timing's own rate"));
    }
    edid_timing::extended_vblank_modeline(&base, target, tolerance_hz, e.range.as_ref())
        .map(|t| t.modeline())
        .map_err(|why| format!("{why:?}"))
}

/// The mode that holds `target` Hz on `m`: the nearest advertised mode when it is within the policy's tolerance;
/// else, with `modes = "extended-vblank"`, the derived modeline (unless it failed verification before); else the nearest
/// advertised mode anyway (90 -> 99.93 on DP-3).
pub fn choose_mode(
    m: &Monitor,
    target: f64,
    policy: &Policy,
    bad: Option<&BTreeSet<String>>,
) -> Option<String> {
    let near = nearest_mode(m, target, bad);
    let close = near
        .as_deref()
        .and_then(parse_mode)
        .is_some_and(|x| (x.2 - target).abs() <= policy.mode_tolerance_hz);
    if close || !policy.extended_vblank() {
        return near;
    }
    match extended_mode(m, target, policy.mode_tolerance_hz) {
        Ok(line) if !bad.is_some_and(|b| b.contains(&line)) => Some(line),
        _ => near,
    }
}

/// The plan for these inputs on these outputs. D and the cap come from the policy (D capped at the largest local
/// refresh); per output: excluded -> left alone; VRR active (or require_vrr off) with the plugin loaded -> the cap;
/// else, unless mechanism = "cap" or the operator pinned the mode, the mode for D (`choose_mode`). An output in
/// `mode_outputs` takes the mode path even with VRR and the plugin available.
pub fn plan(policy: &Policy, inputs: &Inputs, monitors: &[Monitor], env: &Env) -> Plan {
    let locals: Vec<&Monitor> = monitors.iter().filter(|m| m.local(policy)).collect();
    let max_hz = locals
        .iter()
        .map(|m| whole_hz(m.max_hz()))
        .max()
        .filter(|m| *m > 0);
    let rates = policy.plan_with_coverage(inputs, max_hz, env.covered);
    let mut outputs = BTreeMap::new();
    for m in monitors.iter().filter(|m| !m.disabled && !m.mirror) {
        let max = whole_hz(m.max_hz());
        let refresh_hz = (m.refresh * 1000.0).round() / 1000.0;
        if policy.excluded(&m.name) {
            outputs.insert(
                m.name.clone(),
                OutputPlan {
                    mech: Mech::Excluded,
                    cap_hz: 0,
                    max_hz: max,
                    refresh_hz,
                },
            );
            continue;
        }
        let cappable = env.pacing && (m.vrr || !env.require_vrr);
        let target = if rates.cap_hz == 0 {
            m.max_hz()
        } else {
            f64::from(rates.cap_hz)
        };
        // mode_outputs forces the mode path, except on an output whose mode the operator pinned: that one keeps the
        // policy's own mechanism (the VRR cap where it can), since the daemon never changes a pinned mode
        let mechanism = if policy.mode_output(&m.name) && !env.pinned.contains(&m.name) {
            Mechanism::Mode
        } else {
            policy.mechanism
        };
        let mech = match mechanism {
            Mechanism::Cap if cappable => Mech::VrrCap,
            Mechanism::Cap => Mech::Uncapped(if env.pacing {
                "no active VRR"
            } else {
                "pacing plugin not loaded"
            }),
            Mechanism::Auto if cappable => Mech::VrrCap,
            _ if env.pinned.contains(&m.name) => Mech::Uncapped("mode pinned by the operator"),
            _ if env.declined.contains(&m.identity) => Mech::Uncapped("mode switch not confirmed"),
            _ => match choose_mode(m, target, policy, env.bad.get(&m.identity)) {
                Some(mode) => Mech::Mode(mode),
                None => Mech::Uncapped("no advertised mode"),
            },
        };
        let cap_hz = if mech == Mech::VrrCap {
            rates.cap_hz
        } else {
            0
        };
        outputs.insert(
            m.name.clone(),
            OutputPlan {
                mech,
                cap_hz,
                max_hz: max,
                refresh_hz,
            },
        );
    }
    Plan {
        scene_scale: None,
        glass_scale: None,
        rates: policy.with_wallpaper_demand(rates),
        max_hz,
        outputs,
    }
}

/// Which rate consumers are loaded in the compositor (each part of the chunk is sent only to a loaded one, so a
/// missing plugin never raises a config error).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Consumers {
    pub pacing: bool,
    /// the pacing plugin can hold the wallpaper's frame callbacks (its wallpaper_fps option exists and its
    /// CWLSurfaceResource::frame hook is live)
    pub pacing_wallpaper: bool,
    pub hyprglass: bool,
    pub hypr3d: bool,
}

/// The compositor presents the wallpaper at W (Host.qml then steps once per presented frame).
pub fn wallpaper_paced(r: &Rates, c: Consumers) -> bool {
    c.pacing && c.pacing_wallpaper && r.wallpaper_fps > 0
}

/// plugin:mios_pacing:wallpaper_fps for this plan: W while paced, else 0 (no throttle).
pub fn wallpaper_throttle(r: &Rates, c: Consumers) -> u32 {
    if wallpaper_paced(r, c) {
        r.wallpaper_fps
    } else {
        0
    }
}

/// Hypr3D's room pump rate: D, or 0 (every output frame) when nothing is capped (unlocked).
pub fn hypr3d_max_fps(r: &Rates) -> u32 {
    if r.cap_hz == 0 {
        0
    } else {
        r.desktop_hz
    }
}

/// ONE `hyprctl eval` chunk for every rate consumer, each wrapped in a pcall and feature-detected at run time.
pub fn rates_lua(plan: &Plan, policy: &Policy, c: Consumers) -> String {
    let r = &plan.rates;
    let mut body = String::new();
    if c.pacing {
        // wallpaper_fps: the wallpaper's frame callbacks at W; 0 (no throttle) while W is unknown, so a previous tier's
        // throttle never outlives the state that told Host.qml to follow it. An older plugin build gets no key at all.
        let wallpaper = if c.pacing_wallpaper {
            format!(", wallpaper_fps = {}", wallpaper_throttle(r, c))
        } else {
            String::new()
        };
        body += &format!(
            " pcall(hl.config, {{plugin = {{mios_pacing = {{max_fps = {}, exclude_prefixes = {}{wallpaper}}}}}}})\n",
            r.cap_hz,
            crate::placement::lua_str(&policy.exclude_prefixes.join(","))
        );
    }
    if c.hyprglass {
        if let Some(scale) = plan.glass_scale {
            body += &format!(" if hl.plugin.hyprglass then pcall(hl.plugin.hyprglass.config, {{intermediate_scale = {scale:.6}}}) end\n");
        }
        body += &format!(
            " if hl.plugin.hyprglass then pcall(hl.plugin.hyprglass.config, {{layers = {{live_resample_fps = {g}}}, windows = {{live_resample_fps = {g}}}}}) end\n",
            g = r.glass_fps
        );
    }
    if c.hypr3d {
        // The room's reflections move with the viewer. Never reuse a background cap.
        let room = policy.rates(&r.tier, Some(r.desktop_hz));
        if let Some((scale, allow)) = plan.scene_scale {
            body += &format!(" if hl.plugin.hypr3d then pcall(hl.plugin.hypr3d.config, {{render = {{allow_subnative_scene = {allow}, scale = {scale:.6}}}}}) end\n");
        }
        body += &format!(
            " if hl.plugin.hypr3d then pcall(hl.plugin.hypr3d.config, {{render = {{max_fps = {}, glass_fps = {}}}, world = {{live_fps = {}}}}}) end\n",
            hypr3d_max_fps(r),
            room.glass_fps,
            r.wallpaper_fps
        );
    }
    format!("(function()\n{body}end)()")
}

/// The way back to the mode an output shows now, as a mode string the daemon can program without inventing a timing.
#[derive(Clone, Debug, PartialEq)]
pub struct Restore {
    pub mode: String,
    /// `mode` is what the output shows (true) or, for a mode it does not advertise and the daemon did not set, the
    /// configured monitor rule's advertised mode (false: going there is a real change, so it is not exempt from the
    /// confirmation guard)
    pub exact: bool,
}

/// How the daemon names the mode `m` shows, for its baseline and every revert snapshot. A "WxH@Hz" string of a mode
/// the output does NOT advertise is never used: Hyprland would program it as a custom CVT timing (no reduced
/// blanking, not in the EDID). In order:
/// 1. `set`: the exact mode string (an advertised mode or its own modeline) the daemon last put on this output, when
///    the output still shows it;
/// 2. the advertised mode the output shows (refresh within 0.01 Hz);
/// 3. an output that advertises nothing (a virtual or nested output: its modes are custom anyway): the shown mode;
/// 4. otherwise (someone else's custom mode or modeline, e.g. the DP-3 apply script's): the configured rule's mode
///    (`rule`: [desktop.hyprland.monitors.<output>].mode, else the catch-all's, "preferred" by default) among the
///    advertised modes at the current size -- "highrr" the fastest, "preferred" the EDID's first timing, else the
///    fastest -- with `exact = false`.
pub fn restorable_mode(m: &Monitor, set: Option<&str>, rule: &str) -> Restore {
    if let Some(s) = set.filter(|s| verified(Some(m), s)) {
        return Restore {
            mode: s.to_owned(),
            exact: true,
        };
    }
    let here: Vec<f64> = m
        .modes
        .iter()
        .filter(|(w, h, _)| *w == m.width && *h == m.height)
        .map(|x| x.2)
        .collect();
    // hyprctl lists advertised modes to 0.01 Hz ("1920x1080@144.00Hz" for 143.998): the nearest within 0.01
    let near = |target: f64| {
        here.iter()
            .copied()
            .filter(|hz| (hz - target).abs() < 0.01)
            .min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()))
    };
    if let Some(hz) = near(m.refresh) {
        return Restore {
            mode: mode_string(m.width, m.height, hz),
            exact: true,
        };
    }
    if m.modes.is_empty() {
        return Restore {
            mode: mode_string(m.width, m.height, m.refresh),
            exact: true,
        };
    }
    let fastest = here
        .iter()
        .copied()
        .fold(None::<f64>, |a, hz| Some(a.map_or(hz, |a| a.max(hz))));
    let preferred = m
        .edid
        .as_ref()
        .and_then(|e| e.timings.first())
        .filter(|t| t.hdisplay == m.width && t.vdisplay == m.height)
        .and_then(|t| near(t.refresh_hz()));
    let hz = match rule {
        "highrr" => fastest,
        "preferred" => preferred.or(fastest),
        _ => fastest,
    };
    match hz {
        Some(hz) => Restore {
            mode: mode_string(m.width, m.height, hz),
            exact: false,
        },
        // nothing advertised at this size (another resolution's custom mode): the rule's named mode, as the config does
        None => Restore {
            mode: rule.to_owned(),
            exact: false,
        },
    }
}

/// `hl.monitor` for a mode switch (advertised or modeline), keeping the output's position, scale and transform.
pub fn monitor_lua(m: &Monitor, mode: &str) -> String {
    let scale = format!("{:.6}", m.scale);
    format!(
        "hl.monitor({{output = {}, mode = {}, position = {}, scale = {}, transform = {}}})",
        crate::placement::lua_str(&m.name),
        crate::placement::lua_str(mode),
        crate::placement::lua_str(&format!("{}x{}", m.x, m.y)),
        scale.trim_end_matches('0').trim_end_matches('.'),
        m.transform
    )
}

/// Two mode strings ("WxH@Hz" or modelines) name the same mode (same size, refresh within 0.5 Hz: 143.998 and 144.00
/// are one mode; the extended-vblank 90.010 Hz modeline and "1920x1080@90.00" too).
pub fn same_mode(a: &str, b: &str) -> bool {
    match (mode_dims(a), mode_dims(b)) {
        (Some((aw, ah, az)), Some((bw, bh, bz))) => aw == bw && ah == bh && (az - bz).abs() < 0.5,
        _ => false,
    }
}

/// Panel identity -> modes (the operator's confirmed modes; the blocklist).
pub type ModeSets = BTreeMap<String, BTreeSet<String>>;

/// Whether an automatic switch of panel `identity` to `mode` must be confirmed by the operator within `confirm_s`
/// seconds ([desktop.framerate].mode_confirm_s) or be reverted: always, except with confirmation off (0), for the
/// output's baseline (the mode it showed before the daemon first switched it: going back is the revert itself) and
/// for a mode the operator already confirmed on this panel.
pub fn needs_confirm(
    confirm_s: u64,
    identity: &str,
    mode: &str,
    baseline: Option<&str>,
    confirmed: &ModeSets,
) -> bool {
    confirm_s > 0
        && !baseline.is_some_and(|b| same_mode(b, mode))
        && !confirmed
            .get(identity)
            .is_some_and(|set| set.iter().any(|c| same_mode(c, mode)))
}

/// A verified automatic modeset waiting for the operator's confirmation; at `deadline` the previous mode comes back.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingMode {
    pub output: String,
    pub identity: String,
    pub mode: String,
    pub previous: String,
    /// `hl.monitor` restoring `previous` with the output's layout at the time of the switch
    pub restore_lua: String,
    pub deadline: Instant,
}

impl PendingMode {
    /// Seconds left before the revert (0 when due).
    #[allow(dead_code)]
    pub fn left(&self, now: Instant) -> u64 {
        self.deadline.saturating_duration_since(now).as_secs()
    }

    pub fn due(&self, now: Instant) -> bool {
        now >= self.deadline
    }
}

/// Test hook (MIOS_FRAMERATE_TEST_MODES = "NAME=WxH@Hz,WxH@Hz;NAME2=..."): extra advertised modes for VIRTUAL
/// outputs (HEADLESS-* and WAYLAND-* only -- a headless or a nested Wayland-backend output: their modes are custom
/// anyway, and such an output lists only the custom mode it was last given, or none), so the nested tests exercise
/// the modeset, confirmation, revert and baseline paths. A real panel's (EDID) list is never touched.
pub fn inject_test_modes(monitors: &mut [Monitor], spec: &str) {
    for entry in spec.split(';') {
        let Some((name, modes)) = entry.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if !(name.starts_with("HEADLESS-") || name.starts_with("WAYLAND-")) {
            continue;
        }
        if let Some(m) = monitors.iter_mut().find(|m| m.name == name) {
            for x in modes.split(',').filter_map(parse_mode) {
                if !m
                    .modes
                    .iter()
                    .any(|y| y.0 == x.0 && y.1 == x.1 && (y.2 - x.2).abs() < 0.5)
                {
                    m.modes.push(x);
                }
            }
        }
    }
}

/// True when output `m` shows `mode` and is usable (present, enabled, DPMS on, same size, refresh within 0.5 Hz).
pub fn verified(m: Option<&Monitor>, mode: &str) -> bool {
    let (Some(m), Some((w, h, hz))) = (m, mode_dims(mode)) else {
        return false;
    };
    !m.disabled && m.dpms && m.width == w && m.height == h && (m.refresh - hz).abs() < 0.5
}

pub fn state(
    plan: &Plan,
    policy: &Policy,
    inputs: &Inputs,
    c: Consumers,
    pid: u32,
    seq: u64,
) -> State {
    let r = &plan.rates;
    State {
        adaptive: None,
        views: Vec::new(),
        version: STATE_VERSION,
        pid,
        seq,
        tier: r.tier.clone(),
        desktop_hz: r.desktop_hz,
        cap_hz: r.cap_hz,
        glass_fps: r.glass_fps,
        wallpaper_fps: r.wallpaper_fps,
        max_hz: plan.max_hz.unwrap_or(0),
        unlocked: policy.unlocked,
        wallpaper_paced: wallpaper_paced(r, c),
        inputs: inputs.clone(),
        outputs: plan
            .outputs
            .iter()
            .map(|(name, o)| {
                (
                    name.clone(),
                    OutputState {
                        mechanism: o.mech.name().into(),
                        cap_hz: o.cap_hz,
                        max_hz: o.max_hz,
                        mode: match &o.mech {
                            Mech::Mode(mode) => Some(mode.clone()),
                            _ => None,
                        },
                        refresh_hz: o.refresh_hz,
                    },
                )
            })
            .collect(),
    }
}

/// GameMode clients come and go while a launcher re-registers: gaming stays on for `hold` after the last one left.
#[derive(Clone, Debug, Default)]
pub struct GamingHold {
    on: bool,
    off_since: Option<Instant>,
}

impl GamingHold {
    /// The held value for the raw signal at `now`, and when it would drop (to wake up then).
    pub fn update(&mut self, raw: bool, now: Instant, hold: Duration) -> (bool, Option<Instant>) {
        if raw {
            self.on = true;
            self.off_since = None;
            return (true, None);
        }
        if !self.on {
            return (false, None);
        }
        let since = *self.off_since.get_or_insert(now);
        if now.duration_since(since) >= hold {
            self.on = false;
            self.off_since = None;
            (false, None)
        } else {
            (true, Some(since + hold))
        }
    }
}

/// Modeset hysteresis per output: a wanted mode must hold for `hold` and modesets are `min_interval` apart.
#[derive(Clone, Debug, Default)]
pub struct ModesetGate {
    pending: BTreeMap<String, (String, Instant)>,
    last: BTreeMap<String, Instant>,
}

impl ModesetGate {
    /// Ok(true) = switch `output` to `mode` now; Ok(false) with a wake time = not yet. `current` is what it shows.
    pub fn decide(
        &mut self,
        output: &str,
        mode: &str,
        current_matches: bool,
        now: Instant,
        hold: Duration,
        min_interval: Duration,
    ) -> (bool, Option<Instant>) {
        if current_matches {
            self.pending.remove(output);
            return (false, None);
        }
        let since = match self.pending.get(output) {
            Some((m, t)) if m == mode => *t,
            _ => {
                self.pending.insert(output.into(), (mode.into(), now));
                now
            }
        };
        let mut due = since + hold;
        if let Some(last) = self.last.get(output) {
            due = due.max(*last + min_interval);
        }
        if now >= due {
            self.pending.remove(output);
            self.last.insert(output.into(), now);
            (true, None)
        } else {
            (false, Some(due))
        }
    }

    pub fn forget(&mut self, output: &str) {
        self.pending.remove(output);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        ))
        .unwrap();
        let doc: toml::Value = text.parse().unwrap();
        Policy::from_ssot(&doc)
            .unwrap()
            .expect("the SSOT carries [desktop.framerate] (the staged framerate edit)")
    }

    /// DP-3 on this host (EDID modes from hyprctl) and the RDP virtual output.
    fn monitors(vrr: bool) -> Vec<Monitor> {
        let j: Json = serde_json::from_str(&format!(r#"[
          {{"name":"DP-3","make":"LG Electronics","model":"LG 24GL600F","serial":"X","width":1920,"height":1080,"refreshRate":143.998,
           "x":0,"y":0,"scale":1.0,"transform":0,"dpmsStatus":true,"vrr":{vrr},"disabled":false,"mirrorOf":"none",
           "availableModes":["1920x1080@144.00Hz","1920x1080@119.98Hz","1920x1080@119.88Hz","1920x1080@100.00Hz","1920x1080@99.93Hz","1920x1080@74.99Hz","1920x1080@60.00Hz","1920x1080@59.94Hz","1920x1080@50.00Hz","1280x720@60.00Hz"]}},
          {{"name":"HEADLESS-MIOS-RDP","make":"","model":"","serial":"","width":1170,"height":2532,"refreshRate":90.0,"x":1920,"y":0,"scale":2.0,
           "transform":0,"dpmsStatus":true,"vrr":false,"disabled":false,"mirrorOf":"none","availableModes":[]}}
        ]"#)).unwrap();
        parse_monitors(&j)
    }

    fn env(pacing: bool) -> Env {
        Env {
            pacing,
            require_vrr: true,
            ..Default::default()
        }
    }

    fn inputs(profile: &str, battery: bool, gaming: bool) -> Inputs {
        Inputs {
            gaming,
            on_battery: battery,
            profile: Some(profile.into()),
        }
    }

    #[test]
    fn modes_parse_from_hyprctl_strings() {
        assert_eq!(
            parse_mode("1920x1080@143.998Hz"),
            Some((1920, 1080, 143.998))
        );
        assert_eq!(parse_mode("1920x1080@60.00"), Some((1920, 1080, 60.0)));
        assert_eq!(parse_mode("1920x1080"), None);
        assert_eq!(parse_mode("axb@60"), None);
        let m = &monitors(true)[0];
        assert_eq!(
            (m.max_hz(), m.modes.len(), m.identity.as_str()),
            (144.0, 10, "LG Electronics|LG 24GL600F|X")
        );
    }

    #[test]
    fn vrr_outputs_are_capped_and_remote_outputs_left_alone() {
        let p = policy();
        let pl = plan(
            &p,
            &inputs("performance", false, false),
            &monitors(true),
            &env(true),
        );
        assert_eq!(
            (
                pl.rates.desktop_hz,
                pl.rates.cap_hz,
                pl.rates.glass_fps,
                pl.rates.wallpaper_fps
            ),
            (90, 90, 30, 12)
        );
        assert_eq!(pl.outputs["DP-3"].mech, Mech::VrrCap);
        assert_eq!(pl.outputs["DP-3"].cap_hz, 90);
        assert_eq!(
            pl.outputs["HEADLESS-MIOS-RDP"].mech,
            Mech::Excluded,
            "the RDP output keeps [remote.rdp] pacing"
        );
        assert_eq!(pl.outputs["HEADLESS-MIOS-RDP"].cap_hz, 0);
        assert_eq!(
            pl.max_hz,
            Some(144),
            "the excluded output's rate never sets G/W"
        );
    }

    #[test]
    fn without_vrr_the_nearest_advertised_mode_is_used_never_a_custom_one() {
        let p = policy();
        let mons = monitors(false);
        let mode = |profile: &str, battery: bool, gaming: bool, e: &Env| {
            plan(&p, &inputs(profile, battery, gaming), &mons, e).outputs["DP-3"]
                .mech
                .clone()
        };
        assert_eq!(
            mode("performance", false, false, &env(true)),
            Mech::Mode("1920x1080@99.93".into()),
            "90 -> 99.93 (no 90 Hz EDID mode)"
        );
        assert_eq!(
            mode("balanced", false, false, &env(true)),
            Mech::Mode("1920x1080@60.00".into())
        );
        assert_eq!(
            mode("balanced", false, true, &env(true)),
            Mech::Mode("1920x1080@119.98".into())
        );
        assert_eq!(
            mode("balanced", false, false, &env(false)),
            Mech::Mode("1920x1080@60.00".into()),
            "no plugin: modes"
        );
        let mut u = p.clone();
        u.unlocked = true;
        assert_eq!(
            plan(&u, &Inputs::default(), &mons, &env(true)).outputs["DP-3"].mech,
            Mech::Mode("1920x1080@144.00".into())
        );
        // a mode that failed verification is never chosen again
        let mut e = env(true);
        e.bad.insert(
            "LG Electronics|LG 24GL600F|X".into(),
            ["1920x1080@99.93".to_string()].into(),
        );
        assert_eq!(
            mode("performance", false, false, &e),
            Mech::Mode("1920x1080@100.00".into())
        );
        // negative controls: pinned mode, mechanism = cap
        let mut e = env(true);
        e.pinned.insert("DP-3".into());
        assert!(matches!(
            mode("performance", false, false, &e),
            Mech::Uncapped(_)
        ));
        let mut c = p.clone();
        c.mechanism = Mechanism::Cap;
        assert!(matches!(
            plan(&c, &inputs("performance", false, false), &mons, &env(true)).outputs["DP-3"].mech,
            Mech::Uncapped(_)
        ));
        // mechanism = mode switches even with VRR
        let mut m = p.clone();
        m.mechanism = Mechanism::Mode;
        assert_eq!(
            plan(
                &m,
                &inputs("performance", false, false),
                &monitors(true),
                &env(true)
            )
            .outputs["DP-3"]
                .mech,
            Mech::Mode("1920x1080@99.93".into())
        );
    }

    /// The DP-3 EDID fixture (tests/fixtures/framerate, the real panel's blob with its serial zeroed).
    fn dp3_edid() -> Edid {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../tests/fixtures/framerate/dp3-lg-24gl600f.edid.hex"
        ))
        .unwrap();
        let bytes: Vec<u8> = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .flat_map(|l| {
                l.split_whitespace()
                    .map(|b| u8::from_str_radix(b, 16).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(bytes.len(), 256);
        Edid::parse(&bytes).expect("the fixture parses")
    }

    /// The 90 Hz extended-vblank modeline with Hyprland's whole-MHz clock (90.010 Hz as Hyprland programs it).
    const DP3_90: &str = "modeline 332 1920 1944 1976 2056 1080 1755 1760 1794 +hsync +vsync";
    /// The pre-fix derivation (332.18 MHz, vtotal 1795): 90.009 on paper, 89.960 Hz on the wire.
    const DP3_90_FRACTIONAL: &str =
        "modeline 332.18 1920 1944 1976 2056 1080 1756 1761 1795 +hsync +vsync";

    fn extended(p: &Policy, outputs: &[&str]) -> Policy {
        let mut q = p.clone();
        q.modes = mios_resolver::framerate::MODES_EXTENDED_VBLANK.into();
        q.mode_outputs = outputs.iter().map(|s| s.to_string()).collect();
        q
    }

    #[test]
    fn extended_vblank_gives_dp3_a_real_90_hz_mode_only_where_no_advertised_mode_fits() {
        let p = extended(&policy(), &[]);
        let mut mons = monitors(false);
        mons[0].edid = Some(dp3_edid());
        let mode = |profile: &str, gaming: bool, pol: &Policy, ms: &[Monitor], e: &Env| {
            plan(pol, &inputs(profile, false, gaming), ms, e).outputs["DP-3"]
                .mech
                .clone()
        };
        assert_eq!(
            mode("performance", false, &p, &mons, &env(true)),
            Mech::Mode(DP3_90.into()),
            "90: the 144 Hz timing (whole-MHz clock) with 672 more blank lines"
        );
        assert_eq!(
            mode("balanced", false, &p, &mons, &env(true)),
            Mech::Mode("1920x1080@60.00".into()),
            "60 is advertised: no custom timing"
        );
        assert_eq!(
            mode("balanced", true, &p, &mons, &env(true)),
            Mech::Mode("1920x1080@119.98".into()),
            "120: 119.98 is within 0.5 Hz"
        );
        let mut u = p.clone();
        u.unlocked = true;
        assert_eq!(
            plan(&u, &Inputs::default(), &mons, &env(true)).outputs["DP-3"].mech,
            Mech::Mode("1920x1080@144.00".into())
        );
        // the modeline is what Hyprland is told, and what verification and the confirm set compare against
        let m = &mons[0];
        assert!(monitor_lua(m, DP3_90).contains(
            "mode = 'modeline 332 1920 1944 1976 2056 1080 1755 1760 1794 +hsync +vsync'"
        ));
        assert_eq!(
            mode_dims(DP3_90).map(|d| (d.0, d.1, (d.2 * 1000.0).round() / 1000.0)),
            Some((1920, 1080, 90.01))
        );
        // negative control: the fractional-MHz modeline is 89.960 Hz as Hyprland parses it, not the 90.009 it claims
        assert_eq!(
            mode_dims(DP3_90_FRACTIONAL).map(|d| (d.2 * 1000.0).round() / 1000.0),
            Some(89.96)
        );
        let mut shown = m.clone();
        shown.refresh = 90.01037;
        assert!(
            verified(Some(&shown), DP3_90),
            "the panel showing 90.010 Hz verifies the modeline"
        );
        assert!(!verified(Some(m), DP3_90), "still at 144: not verified");
        assert!(same_mode(DP3_90, "1920x1080@90.01") && !same_mode(DP3_90, "1920x1080@99.93"));
        assert!(!needs_confirm(
            15,
            &m.identity,
            DP3_90,
            None,
            &[(m.identity.clone(), [DP3_90.to_string()].into())].into()
        ));
        assert!(needs_confirm(
            15,
            &m.identity,
            DP3_90,
            Some("1920x1080@144.00"),
            &ModeSets::new()
        ));
        // VRR active: still the cap unless the output is a mode output
        let mut vrr = monitors(true);
        vrr[0].edid = Some(dp3_edid());
        assert_eq!(
            mode("performance", false, &p, &vrr, &env(true)),
            Mech::VrrCap
        );
        let forced = extended(&policy(), &["DP-3"]);
        assert_eq!(
            mode("performance", false, &forced, &vrr, &env(true)),
            Mech::Mode(DP3_90.into()),
            "mode_outputs: a real 90 Hz scanout"
        );
        assert_eq!(
            plan(
                &forced,
                &inputs("performance", false, false),
                &vrr,
                &env(true)
            )
            .outputs["DP-3"]
                .cap_hz,
            0,
            "no cap on a moded output"
        );
        assert_eq!(
            plan(
                &forced,
                &inputs("performance", false, false),
                &vrr,
                &env(true)
            )
            .outputs["HEADLESS-MIOS-RDP"]
                .mech,
            Mech::Excluded
        );
    }

    #[test]
    fn extended_vblank_negative_controls() {
        let mut base = policy();
        base.modes = mios_resolver::framerate::MODES_ADVERTISED.into();
        let mut mons = monitors(false);
        mons[0].edid = Some(dp3_edid());
        let mech = |pol: &Policy, ms: &[Monitor], e: &Env| {
            plan(pol, &inputs("performance", false, false), ms, e).outputs["DP-3"]
                .mech
                .clone()
        };
        assert_eq!(
            mech(&base, &mons, &env(true)),
            Mech::Mode("1920x1080@99.93".into()),
            "modes = advertised: never a custom timing"
        );
        assert_eq!(
            mech(&extended(&base, &[]), &mons, &env(true)),
            Mech::Mode(DP3_90.into()),
            "the same output with extended-vblank"
        );
        let p = extended(&base, &[]);
        let no_edid = monitors(false);
        assert_eq!(
            mech(&p, &no_edid, &env(true)),
            Mech::Mode("1920x1080@99.93".into()),
            "no EDID: the nearest advertised mode"
        );
        let mut other_size = mons.clone();
        other_size[0].width = 2560;
        other_size[0].height = 1440;
        assert!(extended_mode(&other_size[0], 90.0, 0.5)
            .unwrap_err()
            .contains("no EDID timing at 2560x1440"));
        let mut e = env(true);
        e.bad
            .insert(mons[0].identity.clone(), [DP3_90.to_string()].into());
        assert_eq!(
            mech(&p, &mons, &e),
            Mech::Mode("1920x1080@99.93".into()),
            "a modeline that failed verification is never retried"
        );
        let mut e = env(true);
        e.pinned.insert("DP-3".into());
        assert!(
            matches!(
                mech(&extended(&base, &["DP-3"]), &mons, &e),
                Mech::Uncapped(_)
            ),
            "no VRR: a pinned mode wins over mode_outputs"
        );
        // with VRR active a pinned mode_outputs output keeps the cap (the daemon never changes its mode, but still holds D)
        let mut vrr = monitors(true);
        vrr[0].edid = Some(dp3_edid());
        let pinned_vrr = plan(
            &extended(&base, &["DP-3"]),
            &inputs("performance", false, false),
            &vrr,
            &e,
        );
        assert_eq!(
            (
                pinned_vrr.outputs["DP-3"].mech.clone(),
                pinned_vrr.outputs["DP-3"].cap_hz
            ),
            (Mech::VrrCap, 90),
            "pinned + mode_outputs + VRR: the cap"
        );
        assert_eq!(
            plan(
                &extended(&base, &["DP-3"]),
                &inputs("performance", false, false),
                &vrr,
                &env(true)
            )
            .outputs["DP-3"]
                .mech,
            Mech::Mode(DP3_90.into()),
            "control: unpinned, mode_outputs still forces the mode"
        );
        let mut e = env(true);
        e.declined.insert(mons[0].identity.clone());
        assert!(
            matches!(mech(&p, &mons, &e), Mech::Uncapped(_)),
            "a declined panel gets no more modesets"
        );
        assert!(
            extended_mode(&mons[0], 144.0, 0.5).is_err(),
            "the base rate itself is the advertised mode"
        );
        assert!(
            extended_mode(&mons[0], 40.0, 0.5)
                .unwrap_err()
                .contains("OutOfRange"),
            "below the panel's 48 Hz floor"
        );
        assert!(extended_mode(&mons[0], 165.0, 0.5)
            .unwrap_err()
            .contains("AboveBase"));
        assert_eq!(Edid::parse(&[0u8; 128]), None, "not an EDID");
        assert_eq!(mode_dims("modeline 1 2 3"), None);
    }

    #[test]
    fn the_way_back_is_never_a_mode_the_output_does_not_advertise() {
        let mut dp3 = monitors(true).remove(0);
        dp3.edid = Some(dp3_edid());
        // advertised and shown: exact
        assert_eq!(
            restorable_mode(&dp3, None, "preferred"),
            Restore {
                mode: "1920x1080@144.00".into(),
                exact: true
            }
        );
        let mut at60 = dp3.clone();
        at60.refresh = 60.0;
        assert_eq!(
            restorable_mode(&at60, None, "preferred"),
            Restore {
                mode: "1920x1080@60.00".into(),
                exact: true
            }
        );
        // D1: DP-3 on the apply script's confirmed 90 Hz modeline (hyprctl reports 90.01037), set by someone else
        let mut on90 = dp3.clone();
        on90.refresh = 90.01037;
        let pre_fix = mode_string(on90.width, on90.height, on90.refresh);
        assert_eq!(
            pre_fix, "1920x1080@90.01",
            "negative control: the pre-fix capture"
        );
        assert!(
            !on90.modes.iter().any(|m| (m.2 - 90.01).abs() < 1.0),
            "...is no advertised mode: Hyprland would invent a CVT timing for it"
        );
        let r = restorable_mode(&on90, None, "preferred");
        assert_eq!(
            r,
            Restore {
                mode: "1920x1080@144.00".into(),
                exact: false
            },
            "the rule's mode: preferred = the EDID's first timing (144)"
        );
        assert!(
            on90.modes
                .iter()
                .any(|m| same_mode(&r.mode, &mode_string(m.0, m.1, m.2))),
            "an advertised mode"
        );
        assert_eq!(
            restorable_mode(&on90, None, "highrr").mode,
            "1920x1080@144.00"
        );
        let mut no_edid = on90.clone();
        no_edid.edid = None;
        assert_eq!(
            restorable_mode(&no_edid, None, "preferred").mode,
            "1920x1080@144.00",
            "no EDID: the fastest advertised mode"
        );
        // the daemon's own modeline: it knows the exact string
        assert_eq!(
            restorable_mode(&on90, Some(DP3_90), "preferred"),
            Restore {
                mode: DP3_90.into(),
                exact: true
            }
        );
        assert_eq!(
            restorable_mode(&dp3, Some(DP3_90), "preferred").mode,
            "1920x1080@144.00",
            "a stale `set` (not shown any more) is ignored"
        );
        // a virtual output advertises nothing: its shown mode is the only name it has
        let rdp = &monitors(false)[1];
        assert_eq!(
            restorable_mode(rdp, None, "preferred"),
            Restore {
                mode: "1170x2532@90.00".into(),
                exact: true
            }
        );
        // a custom mode at a size with no advertised mode: the rule's named mode, never a WxH@Hz
        let mut odd = on90.clone();
        odd.width = 1600;
        odd.height = 900;
        assert_eq!(
            restorable_mode(&odd, None, "preferred"),
            Restore {
                mode: "preferred".into(),
                exact: false
            }
        );
        // a guessed way back is not exempt from the confirmation guard; a shown one is
        let none = ModeSets::new();
        assert!(!needs_confirm(
            15,
            &dp3.identity,
            "1920x1080@144.00",
            Some("1920x1080@144.00"),
            &none
        ));
        assert!(needs_confirm(
            15,
            &dp3.identity,
            "1920x1080@144.00",
            r.exact.then_some(r.mode.as_str()),
            &none
        ));
    }

    #[test]
    fn nearest_mode_breaks_ties_upwards_and_stays_at_the_resolution() {
        let m = &monitors(false)[0];
        assert_eq!(
            nearest_mode(m, 90.0, None).as_deref(),
            Some("1920x1080@99.93")
        );
        assert_eq!(
            nearest_mode(m, 1000.0, None).as_deref(),
            Some("1920x1080@144.00")
        );
        assert_eq!(
            nearest_mode(m, 1.0, None).as_deref(),
            Some("1920x1080@50.00"),
            "never the 720p mode"
        );
        let mut two = m.clone();
        two.modes = vec![(1920, 1080, 60.0), (1920, 1080, 120.0), (1280, 720, 90.0)];
        assert_eq!(
            nearest_mode(&two, 90.0, None).as_deref(),
            Some("1920x1080@120.00"),
            "a tie goes to the higher rate"
        );
        two.modes.retain(|x| x.0 == 1280);
        assert_eq!(
            nearest_mode(&two, 90.0, None),
            None,
            "no mode at the current resolution: no switch"
        );
    }

    #[test]
    fn visual_caps_reach_plugins_and_state_without_mode_changes() {
        let mut p = policy();
        p.covered_wallpaper_fps = Some(5);
        p.gaming_glass_fps = Some(5);
        let mons = monitors(true);
        let mut e = env(true);
        let c = Consumers {
            pacing: true,
            pacing_wallpaper: true,
            hyprglass: true,
            hypr3d: true,
        };
        let idle = inputs("balanced", false, false);
        let base = plan(&p, &idle, &mons, &e);
        e.covered = true;
        let covered = plan(&p, &idle, &mons, &e);
        let mut expected = base.clone();
        expected.rates.wallpaper_fps = 5;
        assert_eq!(covered, expected);
        e.covered = false;
        let game = inputs("balanced", false, true);
        let active = plan(&p, &game, &mons, &e);
        let lua = rates_lua(&active, &p, c);
        assert!(lua.contains("wallpaper_fps = 5"));
        assert!(lua.contains("layers = {live_resample_fps = 5}, windows = {live_resample_fps = 5}"));
        let room = p.rates("gaming", active.max_hz);
        assert!(lua.contains(&format!("glass_fps = {}}}, world = {{live_fps = 5}}", room.glass_fps)));
        let published = state(&active, &p, &game, c, 42, 1);
        assert_eq!((published.wallpaper_fps, published.glass_fps), (5, 5));
        assert_eq!(plan(&p, &idle, &mons, &e), base);
    }

    #[test]
    fn eval_chunk_sends_only_to_loaded_consumers() {
        let p = policy();
        let pl = plan(
            &p,
            &inputs("power-saver", false, false),
            &monitors(true),
            &env(true),
        );
        let all = rates_lua(
            &pl,
            &p,
            Consumers {
                pacing: true,
                pacing_wallpaper: true,
                hyprglass: true,
                hypr3d: true,
            },
        );
        assert!(
            all.starts_with("(function()\n") && all.ends_with("end)()"),
            "{all}"
        );
        assert!(
            all.contains(
                "mios_pacing = {max_fps = 60, exclude_prefixes = 'HEADLESS-', wallpaper_fps = 12}"
            ),
            "{all}"
        );
        assert!(
            all.contains("layers = {live_resample_fps = 20}, windows = {live_resample_fps = 20}"),
            "{all}"
        );
        assert!(
            all.contains("render = {max_fps = 60, glass_fps = 20}, world = {live_fps = 12}"),
            "{all}"
        );
        assert_eq!(all.matches("pcall(").count(), 3);
        let none = rates_lua(&pl, &p, Consumers::default());
        assert!(
            !none.contains("pcall"),
            "nothing loaded: nothing sent: {none}"
        );
        // negative control: a plugin build without the wallpaper hook never gets (or is said to apply) wallpaper_fps
        let old = Consumers {
            pacing: true,
            pacing_wallpaper: false,
            hyprglass: true,
            hypr3d: true,
        };
        let s = rates_lua(&pl, &p, old);
        assert!(
            s.contains("mios_pacing = {max_fps = 60, exclude_prefixes = 'HEADLESS-'}")
                && !s.contains("wallpaper_fps"),
            "{s}"
        );
        assert!(
            !wallpaper_paced(&pl.rates, old)
                && wallpaper_paced(
                    &pl.rates,
                    Consumers {
                        pacing_wallpaper: true,
                        ..old
                    }
                )
        );
        // W unknown (unlocked before any output is known): the throttle is lifted explicitly, never left at a stale W
        let mut u = p.clone();
        u.unlocked = true;
        let none = plan(&u, &Inputs::default(), &[], &env(true));
        let s = rates_lua(
            &none,
            &u,
            Consumers {
                pacing_wallpaper: true,
                ..old
            },
        );
        assert!(
            none.rates.wallpaper_fps == 0 && s.contains("wallpaper_fps = 0"),
            "{s}"
        );
        let mut u = p.clone();
        u.unlocked = true;
        let pl = plan(&u, &Inputs::default(), &monitors(true), &env(true));
        let s = rates_lua(
            &pl,
            &u,
            Consumers {
                pacing: true,
                pacing_wallpaper: true,
                hyprglass: true,
                hypr3d: true,
            },
        );
        assert!(
            s.contains("max_fps = 0, exclude")
                && s.contains("wallpaper_fps = 144")
                && s.contains("live_resample_fps = 72")
                && s.contains("render = {max_fps = 0, glass_fps = 72}, world = {live_fps = 144}"),
            "{s}"
        );
    }

    #[test]
    fn monitor_rule_keeps_the_layout_and_verification_checks_the_mode() {
        let mut m = monitors(false).remove(0);
        m.scale = 1.25;
        m.x = -1920;
        assert_eq!(monitor_lua(&m, "1920x1080@60.00"), "hl.monitor({output = 'DP-3', mode = '1920x1080@60.00', position = '-1920x0', scale = 1.25, transform = 0})");
        m.refresh = 60.0;
        assert!(verified(Some(&m), "1920x1080@60.00"));
        assert!(!verified(Some(&m), "1920x1080@99.93"));
        m.dpms = false;
        assert!(
            !verified(Some(&m), "1920x1080@60.00"),
            "DPMS off is not verified"
        );
        assert!(
            !verified(None, "1920x1080@60.00"),
            "a vanished output is not verified"
        );
    }

    #[test]
    fn state_carries_the_flat_mode_keys_for_moded_outputs() {
        let p = policy();
        let pl = plan(
            &p,
            &inputs("balanced", false, true),
            &monitors(false),
            &env(false),
        );
        let s = state(
            &pl,
            &p,
            &inputs("balanced", false, true),
            Consumers::default(),
            42,
            1,
        );
        let text = s.to_json();
        assert!(
            text.contains("\"mode.DP-3\": \"1920x1080@119.98\"")
                && text.contains("\"tier\": \"gaming\""),
            "{text}"
        );
        assert!(!text.contains("mode.HEADLESS"), "{text}");
        assert!(
            text.contains("\"wallpaper_paced\": false"),
            "no pacing plugin: the wallpaper keeps its timer: {text}"
        );
        let c = Consumers {
            pacing: true,
            pacing_wallpaper: true,
            ..Default::default()
        };
        assert!(state(&pl, &p, &inputs("balanced", false, true), c, 42, 2).wallpaper_paced);
    }

    #[test]
    fn gaming_holds_after_the_last_client_leaves() {
        let t0 = Instant::now();
        let hold = Duration::from_millis(3000);
        let mut g = GamingHold::default();
        assert_eq!(g.update(false, t0, hold), (false, None));
        assert_eq!(g.update(true, t0, hold), (true, None));
        let (on, wake) = g.update(false, t0 + Duration::from_millis(100), hold);
        assert!(on && wake == Some(t0 + Duration::from_millis(3100)));
        assert_eq!(
            g.update(true, t0 + Duration::from_millis(1000), hold),
            (true, None),
            "re-registered within the hold"
        );
        assert!(g.update(false, t0 + Duration::from_millis(2000), hold).0);
        assert_eq!(
            g.update(false, t0 + Duration::from_millis(5000), hold),
            (false, None)
        );
    }

    #[test]
    fn automatic_modesets_need_confirmation_except_back_to_the_baseline_or_a_confirmed_mode() {
        let id = "LG Electronics|LG 24GL600F|X";
        let mut confirmed = ModeSets::new();
        assert!(
            needs_confirm(
                15,
                id,
                "1920x1080@99.93",
                Some("1920x1080@144.00"),
                &confirmed
            ),
            "a new mode: confirm or revert"
        );
        assert!(needs_confirm(15, id, "1920x1080@99.93", None, &confirmed));
        assert!(
            !needs_confirm(
                15,
                id,
                "1920x1080@144.00",
                Some("1920x1080@143.998"),
                &confirmed
            ),
            "back to the baseline is the revert"
        );
        assert!(
            !needs_confirm(0, id, "1920x1080@99.93", None, &confirmed),
            "confirmation off"
        );
        confirmed
            .entry(id.into())
            .or_default()
            .insert("1920x1080@99.93".into());
        assert!(
            !needs_confirm(15, id, "1920x1080@99.93", None, &confirmed),
            "confirmed on this panel before"
        );
        assert!(
            needs_confirm(15, "Other|Panel|Y", "1920x1080@99.93", None, &confirmed),
            "a confirmation is per panel"
        );
        assert!(
            needs_confirm(15, id, "1920x1080@60.00", None, &confirmed),
            "and per mode"
        );
        assert!(
            same_mode("1920x1080@143.998", "1920x1080@144.00Hz")
                && !same_mode("1920x1080@60", "1280x720@60")
                && !same_mode("x", "x")
        );
        let t0 = Instant::now();
        let p = PendingMode {
            output: "DP-3".into(),
            identity: id.into(),
            mode: "1920x1080@99.93".into(),
            previous: "1920x1080@144.00".into(),
            restore_lua: String::new(),
            deadline: t0 + Duration::from_secs(15),
        };
        assert!(!p.due(t0 + Duration::from_secs(14)) && p.due(t0 + Duration::from_secs(15)));
        assert_eq!((p.left(t0), p.left(t0 + Duration::from_secs(20))), (15, 0));
    }

    #[test]
    fn a_declined_panel_gets_no_more_automatic_modesets() {
        let p = policy();
        let mut e = env(true);
        e.declined.insert("LG Electronics|LG 24GL600F|X".into());
        let pl = plan(
            &p,
            &inputs("performance", false, false),
            &monitors(false),
            &e,
        );
        assert_eq!(
            pl.outputs["DP-3"].mech,
            Mech::Uncapped("mode switch not confirmed")
        );
        // the VRR cap needs no modeset, so a declined panel keeps it
        assert_eq!(
            plan(
                &p,
                &inputs("performance", false, false),
                &monitors(true),
                &e
            )
            .outputs["DP-3"]
                .mech,
            Mech::VrrCap
        );
    }

    #[test]
    fn test_modes_reach_only_virtual_outputs() {
        let mut mons = monitors(false);
        mons[1].modes.clear();
        inject_test_modes(&mut mons, "DP-3=1920x1080@30;HEADLESS-MIOS-RDP=1170x2532@60,1170x2532@120,bad; HEADLESS-X=1x1@1;eDP-1=1x1@1");
        assert_eq!(
            mons[0].modes.len(),
            10,
            "a real panel's EDID list is never replaced"
        );
        assert_eq!(mons[1].modes, vec![(1170, 2532, 60.0), (1170, 2532, 120.0)]);
        let mut again = mons.clone();
        inject_test_modes(
            &mut again,
            "HEADLESS-MIOS-RDP=1170x2532@30,1170x2532@60.001",
        );
        assert_eq!(
            again[1].modes,
            vec![(1170, 2532, 60.0), (1170, 2532, 120.0), (1170, 2532, 30.0)],
            "added once, the listed ones kept"
        );
    }

    #[test]
    fn modesets_wait_for_a_stable_tier_and_are_spaced() {
        let t0 = Instant::now();
        let (hold, gap) = (Duration::from_secs(5), Duration::from_secs(30));
        let mut g = ModesetGate::default();
        assert_eq!(
            g.decide("DP-3", "a", false, t0, hold, gap),
            (false, Some(t0 + hold))
        );
        assert_eq!(
            g.decide("DP-3", "b", false, t0 + Duration::from_secs(3), hold, gap)
                .1,
            Some(t0 + Duration::from_secs(8)),
            "a new target restarts the hold"
        );
        assert_eq!(
            g.decide("DP-3", "b", false, t0 + Duration::from_secs(8), hold, gap),
            (true, None)
        );
        let (now, wake) = g.decide("DP-3", "c", false, t0 + Duration::from_secs(14), hold, gap);
        assert!(
            !now && wake == Some(t0 + Duration::from_secs(38)),
            "at least 30 s after the last modeset"
        );
        assert_eq!(
            g.decide("DP-3", "c", true, t0 + Duration::from_secs(15), hold, gap),
            (false, None),
            "already showing it"
        );
    }
}
