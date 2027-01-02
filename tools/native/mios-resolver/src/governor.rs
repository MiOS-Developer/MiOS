// AI-hint: Adaptive rendering governor (tasks 3896-3899, 3903, 3904): a frame budget per view, a gate that only lets fresh
//          evidence decide, hysteresis, the order in which quality is given up (background, glass, scene last), the
//          difference between a busy GPU and a stalled host, and the split of one GPU between live views and exports.
//          Pure: the caller passes the clock and the `hyprctl mios-pacing status` document. miosd applies what
//          `in_force` returns when the policy's mode is `auto`, and only reports it in `shadow`.
// AI-related: src/mios-rs/miosd/src/framerate.rs, tools/native/mios-resolver/src/framerate.rs,
// AI-related: tools/native/mios-resolver/src/pressure.rs, usr/share/doc/mios/framerate.md
//! The steps only name background work, glass and the 3D scene. The shell, text and the display mode are never a step.

use std::collections::{BTreeMap, VecDeque};

use serde::Serialize;
use serde_json::Value as Json;

use crate::framerate::Adaptive;
use crate::pressure::{Reading, Stall};

// ---------------------------------------------------------------- budget (3896)

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Budget {
    /// what the display scans out at; never changed by a budget
    pub refresh_hz: f64,
    /// what the view is paced at
    pub paced_hz: f64,
    /// the time one frame of the view may take
    pub frame_ms: f64,
}

impl Budget {
    /// `requested_hz` 0 = as fast as the display. None without a usable refresh rate.
    pub fn new(refresh_hz: f64, requested_hz: f64) -> Option<Budget> {
        if !refresh_hz.is_finite() || refresh_hz <= 0.0 || !requested_hz.is_finite() {
            return None;
        }
        let paced_hz = if requested_hz > 0.0 {
            requested_hz.min(refresh_hz)
        } else {
            refresh_hz
        };
        Some(Budget {
            refresh_hz,
            paced_hz,
            frame_ms: 1000.0 / paced_hz,
        })
    }
}

// ---------------------------------------------------------------- evidence (3897)

/// What one observation of one output measured.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Evidence {
    /// serial of the newest timed frame
    pub serial: u64,
    pub age_ms: f64,
    pub gpu_p95_ms: f64,
    /// frames that could be on time or late
    pub judged: u64,
    pub gpu_late: u64,
    pub other_late: u64,
}

impl Evidence {
    /// From one entry of `outputs` in the pacing plugin's status. None when the GPU timer has no current sample.
    pub fn of_output(out: &Json) -> Option<Evidence> {
        let gpu = out.get("gpu")?.get("render")?;
        let n = |name: &str| out.get("timeline")?.get(name)?.as_u64();
        let (on_time, gpu_late, other_late) = (n("on_time")?, n("gpu_late")?, n("other_late")?);
        Some(Evidence {
            serial: gpu.get("frame")?.as_u64()?,
            age_ms: gpu.get("age_ms")?.as_f64()?,
            gpu_p95_ms: gpu.get("total")?.get("p95_ms")?.as_f64()?,
            judged: on_time.checked_add(gpu_late)?.checked_add(other_late)?,
            gpu_late,
            other_late,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Gate {
    Fresh,
    /// no timer, no sample, or nothing was rendered lately
    Missing,
    Expired,
    /// the same frame as last time: nothing new was measured
    Repeated,
    /// the serial went back: the plugin was reloaded, so this sample only sets the new start
    Restarted,
    /// no refresh rate to measure against
    NoBudget,
}

fn gate(last: Option<u64>, e: Option<&Evidence>, max_age_ms: u64) -> Gate {
    match e {
        None => Gate::Missing,
        Some(e) if !(0.0..=max_age_ms as f64).contains(&e.age_ms) => Gate::Expired,
        Some(e) => match last {
            Some(l) if e.serial == l => Gate::Repeated,
            Some(l) if e.serial < l => Gate::Restarted,
            _ => Gate::Fresh,
        },
    }
}

// ---------------------------------------------------------------- pressure and host stalls (3898, 3903)

/// A stall share above this is worth naming as the cause of late frames.
const STALLED: f64 = 0.10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Pressure {
    /// not judged
    Unknown,
    Healthy,
    /// fits, without the margin recovery needs
    Tight,
    /// the GPU work does not fit the budget
    Gpu,
    /// frames are late while the GPU work is cheap, and the host was stalled
    Host(Resource),
    /// frames are late while the GPU work is cheap, for a reason that was not measured
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Resource {
    Cpu,
    Memory,
    Io,
}

/// The most stalled resource above the threshold.
fn stalled(load: Option<&Reading>) -> Option<Resource> {
    let load = load?;
    let some = |s: &Option<Stall>| s.as_ref().map_or(0.0, |s| s.some);
    [
        (Resource::Io, some(&load.io)),
        (Resource::Memory, some(&load.memory)),
        (Resource::Cpu, some(&load.cpu)),
    ]
    .into_iter()
    .filter(|(_, share)| *share >= STALLED)
    .reduce(|best, next| if next.1 > best.1 { next } else { best })
    .map(|(resource, _)| resource)
}

pub fn classify(a: &Adaptive, b: &Budget, e: &Evidence, load: Option<&Reading>) -> Pressure {
    // The timeline judges a frame against the next refresh. A view paced below the refresh may miss that and still be
    // on time for its own rate, so there only the GPU time costs quality.
    let at_refresh = b.frame_ms * b.refresh_hz <= 1000.0 * 1.05;
    let share = |n: u64| {
        if e.judged == 0 {
            0.0
        } else {
            n as f64 / e.judged as f64
        }
    };
    if e.gpu_p95_ms > b.frame_ms || (at_refresh && share(e.gpu_late) >= a.miss_fraction) {
        return Pressure::Gpu;
    }
    if share(e.other_late) >= a.miss_fraction {
        return stalled(load).map_or(Pressure::Other, Pressure::Host);
    }
    if e.gpu_p95_ms <= b.frame_ms * a.gpu_budget_fraction
        && (!at_refresh || share(e.gpu_late + e.other_late) <= a.recover_fraction)
    {
        Pressure::Healthy
    } else {
        Pressure::Tight
    }
}

// ---------------------------------------------------------------- what is given up, in order (3899)

/// The ceilings of one step; None = untouched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Actions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wallpaper_ceiling_hz: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glass_ceiling_hz: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glass_scale: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scene_scale: Option<f64>,
}

/// From native to cheapest. Every step keeps what the one before it gave up. The scene gives way only when the operator
/// allowed a reduced scene, in two steps that each leave the same share of its pixels.
pub fn ladder(a: &Adaptive, scene: bool) -> Vec<Actions> {
    let background = |i: usize| Actions {
        wallpaper_ceiling_hz: Some(a.wallpaper_ceiling_hz[i]),
        ..Actions::default()
    };
    let glass = |i: usize| Actions {
        glass_ceiling_hz: Some(a.glass_ceiling_hz[i]),
        glass_scale: Some(a.glass_scale[i]),
        ..background(i)
    };
    let mut steps = vec![Actions::default(), background(0), glass(0), glass(1)];
    if let Some(scale) = a.scene_min_scale.filter(|s| scene && *s < 1.0) {
        for scale in crate::scale::render_steps(scale) {
            steps.push(Actions {
                scene_scale: Some(scale),
                ..glass(1)
            });
        }
    }
    steps
}

// ---------------------------------------------------------------- one view

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Transition {
    pub at_ms: u64,
    pub from: usize,
    pub to: usize,
    pub serial: u64,
    pub gpu_p95_ms: f64,
    pub frame_ms: f64,
}

const TRACE: usize = 16;
/// A recovery that did not last doubles the next wait, up to this factor.
const MAX_BACKOFF: u32 = 8;

#[derive(Clone, Debug, Default)]
struct ViewGovernor {
    step: usize,
    serial: Option<u64>,
    over: u32,
    healthy_since: Option<u64>,
    changed: Option<u64>,
    raised: Option<u64>,
    backoff: u32,
    trace: VecDeque<Transition>,
}

/// One observation, as the state file shows it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Decision {
    pub output: String,
    /// seen over the network, not on this machine
    pub remote: bool,
    pub gate: Gate,
    pub pressure: Pressure,
    pub step: usize,
    pub steps: usize,
    pub actions: Actions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<Budget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
    /// oldest first
    pub trace: Vec<Transition>,
}

impl ViewGovernor {
    fn observe(
        &mut self,
        a: &Adaptive,
        // the time, and whether the last look came late
        (now_ms, late): (u64, bool),
        budget: Option<&Budget>,
        e: Option<&Evidence>,
        load: Option<&Reading>,
        top: usize,
    ) -> (Gate, Pressure) {
        self.step = self.step.min(top);
        let mut gate = gate(self.serial, e, a.observation_ms);
        if let (Gate::Fresh | Gate::Restarted, Some(e)) = (gate, e) {
            self.serial = Some(e.serial);
        }
        if gate == Gate::Fresh && budget.is_none() {
            gate = Gate::NoBudget;
        }
        let (Gate::Fresh, Some(b), Some(e)) = (gate, budget, e) else {
            self.over = 0;
            self.healthy_since = None;
            return (gate, Pressure::Unknown);
        };
        if late {
            // the daemon itself was held up: what it missed in between is not known to be healthy or bad
            self.over = 0;
            self.healthy_since = None;
        }
        let pressure = classify(a, b, e, load);
        let held = self
            .changed
            .is_none_or(|t| now_ms.saturating_sub(t) >= a.allocation_hold_ms);
        let hold = a
            .recover_hold_ms
            .saturating_mul(u64::from(self.backoff.max(1)));
        let to = match pressure {
            Pressure::Gpu => {
                self.healthy_since = None;
                self.over = self.over.saturating_add(1);
                (held && self.over >= a.fast_degrade_windows && self.step < top)
                    .then(|| self.step + 1)
            }
            Pressure::Healthy => {
                self.over = 0;
                let since = *self.healthy_since.get_or_insert(now_ms);
                (held && self.step > 0 && now_ms.saturating_sub(since) >= hold)
                    .then(|| self.step - 1)
            }
            _ => {
                self.over = 0;
                self.healthy_since = None;
                None
            }
        };
        if let Some(to) = to {
            if to > self.step {
                let relapsed = self
                    .raised
                    .take()
                    .is_some_and(|t| now_ms.saturating_sub(t) < hold);
                self.backoff = if relapsed {
                    (self.backoff.max(1) * 2).min(MAX_BACKOFF)
                } else {
                    1
                };
            } else {
                self.raised = Some(now_ms);
            }
            self.trace.push_back(Transition {
                at_ms: now_ms,
                from: self.step,
                to,
                serial: e.serial,
                gpu_p95_ms: e.gpu_p95_ms,
                frame_ms: b.frame_ms,
            });
            if self.trace.len() > TRACE {
                self.trace.pop_front();
            }
            self.step = to;
            self.changed = Some(now_ms);
            self.over = 0;
            self.healthy_since = None;
        }
        (gate, pressure)
    }
}

// ---------------------------------------------------------------- one GPU, several views (3904)

/// What one consumer of the GPU asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Demand {
    pub name: String,
    /// someone looks at it on this machine; otherwise it is an export
    pub interactive: bool,
    pub frame_ms: f64,
    pub hz: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Grant {
    pub name: String,
    pub interactive: bool,
    /// share of the GPU it asks for, 0..
    pub demand: f64,
    pub hz: f64,
    pub limited: bool,
}

/// An export is never starved completely.
const MIN_EXPORT_HZ: f64 = 1.0;

/// Interactive views keep their own rate whatever the others ask. `reserve` of the GPU is kept free for them, and the
/// exports share the rest: the cheapest ones are served first, so one slow client cannot take the share of another.
/// When nobody is at this machine, the remote views are the interactive ones.
pub fn arbitrate(demands: &[Demand], reserve: f64) -> Vec<Grant> {
    let share = |d: &Demand| {
        if d.frame_ms.is_finite() && d.hz.is_finite() {
            (d.frame_ms * d.hz / 1000.0).max(0.0)
        } else {
            0.0
        }
    };
    let used: f64 = demands.iter().filter(|d| d.interactive).map(share).sum();
    let mut left = (1.0 - reserve.clamp(0.0, 1.0) - used).max(0.0);
    let mut grants: Vec<Grant> = demands
        .iter()
        .map(|d| Grant {
            name: d.name.clone(),
            interactive: d.interactive,
            demand: share(d),
            hz: d.hz,
            limited: false,
        })
        .collect();
    let mut exports: Vec<usize> = (0..demands.len())
        .filter(|i| !demands[*i].interactive)
        .collect();
    exports.sort_by(|a, b| grants[*a].demand.total_cmp(&grants[*b].demand));
    let mut waiting = exports.len();
    for i in exports {
        let fair = left / waiting as f64;
        let given = grants[i].demand.min(fair);
        if given < grants[i].demand {
            let hz = given * 1000.0 / demands[i].frame_ms;
            grants[i].hz = hz.max(MIN_EXPORT_HZ.min(demands[i].hz));
            grants[i].limited = true;
        }
        left -= given;
        waiting -= 1;
    }
    grants
}

/// The demands of one compositor, which renders every output on one GPU. `remote` outputs and the capture copies of
/// local ones are exports while a local output is on.
fn demands(status: &Json, remote: impl Fn(&str) -> bool) -> Vec<Demand> {
    /// the plugin's statistics window
    const WINDOW_S: f64 = 2.0;
    let mut all = Vec::new();
    for out in status
        .get("outputs")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = out.get("name").and_then(Json::as_str) else {
            continue;
        };
        let cost = |kind: &str| {
            let g = out.get("gpu")?.get(kind)?;
            Some((
                g.get("total")?.get("p50_ms")?.as_f64()?,
                g.get("frames")?.as_f64()? / WINDOW_S,
            ))
        };
        for (kind, interactive) in [("render", !remote(name)), ("export", false)] {
            if let Some((frame_ms, hz)) = cost(kind) {
                all.push(Demand {
                    name: if kind == "render" {
                        name.to_owned()
                    } else {
                        format!("{name}/export")
                    },
                    interactive,
                    frame_ms,
                    hz,
                });
            }
        }
    }
    if !all.iter().any(|d| d.interactive) {
        for d in &mut all {
            d.interactive = !d.name.ends_with("/export");
        }
    }
    all
}

// ---------------------------------------------------------------- the service

#[derive(Clone, Debug, Default)]
pub struct Governor {
    views: BTreeMap<String, ViewGovernor>,
    last: Option<u64>,
    decisions: Vec<Decision>,
    grants: Vec<Grant>,
}

/// What the governor needs besides the status document.
pub struct Context<'a> {
    pub policy: &'a Adaptive,
    /// the rate the desktop is paced at, 0 = the display's own
    pub requested_hz: u32,
    /// the operator allowed a scene below native resolution and the 3D room is loaded
    pub scene: bool,
    /// fresh host and GPU engine shares
    pub load: Option<&'a Reading>,
}

impl Governor {
    /// Judge every output of one `hyprctl mios-pacing status` document. Returns the outputs whose step changed.
    pub fn observe(
        &mut self,
        cx: &Context,
        now_ms: u64,
        status: &Json,
        remote: impl Fn(&str) -> bool,
    ) -> Vec<(String, Transition)> {
        // half an interval of scheduling noise is normal
        let late = self
            .last
            .is_some_and(|t| now_ms.saturating_sub(t) > cx.policy.observation_ms * 3 / 2);
        self.last = Some(now_ms);
        let steps = ladder(cx.policy, cx.scene);
        let mut changed = Vec::new();
        self.decisions.clear();
        let mut live = Vec::new();
        for out in status
            .get("outputs")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
        {
            let Some(name) = out.get("name").and_then(Json::as_str) else {
                continue;
            };
            live.push(name.to_owned());
            let budget = out
                .get("refresh")
                .and_then(Json::as_f64)
                .and_then(|hz| Budget::new(hz, f64::from(cx.requested_hz)));
            let evidence = Evidence::of_output(out);
            let view = self.views.entry(name.to_owned()).or_default();
            let before = view.step;
            let (gate, pressure) = view.observe(
                cx.policy,
                (now_ms, late),
                budget.as_ref(),
                evidence.as_ref(),
                cx.load,
                steps.len() - 1,
            );
            if view.step != before {
                if let Some(t) = view.trace.back().filter(|t| t.at_ms == now_ms) {
                    changed.push((name.to_owned(), t.clone()));
                }
            }
            self.decisions.push(Decision {
                output: name.to_owned(),
                remote: remote(name),
                gate,
                pressure,
                step: view.step,
                steps: steps.len() - 1,
                actions: steps[view.step],
                budget,
                evidence,
                trace: view.trace.iter().cloned().collect(),
            });
        }
        self.views.retain(|name, _| live.contains(name));
        self.grants = arbitrate(
            &demands(status, remote),
            1.0 - cx.policy.gpu_budget_fraction,
        );
        changed
    }

    /// The one set of ceilings for the compositor: its glass and wallpaper rates are shared by every output, so the
    /// local view that gave up the most decides. Remote views decide only while no local one is on.
    pub fn in_force(&self) -> (usize, Actions) {
        let local = self.decisions.iter().any(|d| !d.remote);
        self.decisions
            .iter()
            .filter(|d| d.remote != local)
            .max_by_key(|d| d.step)
            .map_or((0, Actions::default()), |d| (d.step, d.actions))
    }

    /// For the state file. `shadow`: nothing acts on it.
    pub fn report(&self, shadow: bool) -> Json {
        serde_json::json!({
            "version": 1,
            "shadow": shadow,
            "views": self.decisions,
            "gpu_shares": self.grants,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn policy() -> Adaptive {
        let doc: toml::Value = toml::from_str(
            r#"
            enabled = true
            mode = "auto"
            observation_ms = 500
            fast_degrade_windows = 3
            recover_hold_ms = 5000
            allocation_hold_ms = 1000
            miss_fraction = 0.1
            recover_fraction = 0.02
            scene_min_scale = 0.667
            glass_scale = [0.5, 0.25]
            glass_ceiling_hz = [30, 15]
            wallpaper_ceiling_hz = [15, 5]
            preserve_native_shell = true
            direct_scanout = "preserve"
            "#,
        )
        .unwrap();
        doc.try_into().unwrap()
    }

    fn output(name: &str, refresh: f64, serial: u64, p95: f64, late: (u64, u64)) -> Json {
        json!({
            "name": name, "refresh": refresh,
            "gpu": {"render": {"frame": serial, "age_ms": 8.0, "frames": 180, "total": {"p50_ms": p95 / 2.0, "p95_ms": p95}},
                    "export": null},
            "timeline": {"on_time": 180 - late.0 - late.1, "gpu_late": late.0, "other_late": late.1},
        })
    }

    struct Run {
        g: Governor,
        a: Adaptive,
        now: u64,
        serial: u64,
        scene: bool,
    }
    impl Run {
        fn new() -> Run {
            Run {
                g: Governor::default(),
                a: policy(),
                now: 0,
                serial: 0,
                scene: true,
            }
        }
        /// one observation of a 144 Hz output paced at 90
        fn see(&mut self, p95: f64, late: (u64, u64), load: Option<&Reading>) -> Decision {
            self.serial += 45;
            self.raw(
                json!({"outputs": [output("DP-1", 144.0, self.serial, p95, late)]}),
                load,
            )
        }
        fn raw(&mut self, status: Json, load: Option<&Reading>) -> Decision {
            self.now += 500;
            let cx = Context {
                policy: &self.a,
                requested_hz: 90,
                scene: self.scene,
                load,
            };
            self.g.observe(&cx, self.now, &status, |_| false);
            self.g.decisions[0].clone()
        }
        fn seconds(&mut self, s: u64, p95: f64) -> usize {
            (0..s * 2)
                .map(|_| self.see(p95, (0, 0), None).step)
                .last()
                .unwrap()
        }
    }

    #[test]
    fn a_90_fps_view_gets_its_own_budget_on_a_144_hz_display() {
        let b = Budget::new(144.0, 90.0).unwrap();
        assert!((b.frame_ms - 11.111).abs() < 0.001 && b.refresh_hz == 144.0);
        assert!((Budget::new(144.0, 0.0).unwrap().frame_ms - 6.944).abs() < 0.001);
        assert_eq!(
            Budget::new(60.0, 90.0).unwrap().paced_hz,
            60.0,
            "never faster than the display"
        );
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(Budget::new(bad, 90.0), None);
        }
        // 9 ms does not fit 144 Hz, but fits what was asked for
        assert_eq!(Run::new().see(9.0, (0, 0), None).pressure, Pressure::Tight);
    }

    #[test]
    fn missing_a_faster_refresh_is_no_pressure_on_a_slower_view() {
        // as measured: 90 asked for on a 144 Hz display, 11% of frames behind its refresh, the GPU inside 11.1 ms
        let mut r = Run::new();
        for _ in 0..40 {
            let d = r.see(9.953, (20, 8), None);
            assert_eq!((d.pressure, d.step), (Pressure::Tight, 0));
        }
        let mut r = Run::new();
        for _ in 0..3 {
            r.serial += 45;
            let at_rate = output("DP-1", 90.0, r.serial, 9.953, (20, 8));
            let d = r.raw(json!({"outputs": [at_rate]}), None);
            assert_eq!(
                d.pressure,
                Pressure::Gpu,
                "at its own rate a late frame counts"
            );
        }
    }

    #[test]
    fn only_new_evidence_decides() {
        let mut r = Run::new();
        r.seconds(6, 20.0);
        let low = r.g.decisions[0].step;
        assert!(low > 0);
        // healthy, but never new, old or absent: quality stays where it is
        let same = json!({"outputs": [output("DP-1", 144.0, r.serial, 1.0, (0, 0))]});
        let mut old = output("DP-1", 144.0, 1_000_000, 1.0, (0, 0));
        old["gpu"]["render"]["age_ms"] = json!(501.0);
        let old = json!({"outputs": [old]});
        let none =
            json!({"outputs": [{"name": "DP-1", "refresh": 144.0, "gpu": {"render": null}}]});
        for (status, gate) in [
            (same, Gate::Repeated),
            (old, Gate::Expired),
            (none, Gate::Missing),
        ] {
            for _ in 0..60 {
                let d = r.raw(status.clone(), None);
                assert_eq!((d.gate, d.pressure, d.step), (gate, Pressure::Unknown, low));
            }
        }
        // a gap in between starts the healthy time again
        r.seconds(4, 1.0);
        r.raw(
            json!({"outputs": [{"name": "DP-1", "refresh": 144.0}]}),
            None,
        );
        assert_eq!(r.seconds(4, 1.0), low);
        assert_eq!(r.seconds(2, 1.0), low - 1);
    }

    #[test]
    fn a_reloaded_plugin_starts_over_instead_of_never_deciding_again() {
        let mut r = Run::new();
        r.serial = 1_000_000;
        r.seconds(1, 1.0);
        r.serial = 0;
        assert_eq!(r.see(1.0, (0, 0), None).gate, Gate::Restarted);
        assert_eq!(r.see(1.0, (0, 0), None).gate, Gate::Fresh);
    }

    #[test]
    fn stepping_down_needs_consecutive_pressure_and_recovery_needs_longer() {
        let mut r = Run::new();
        assert_eq!(r.see(20.0, (0, 0), None).step, 0);
        assert_eq!(r.see(20.0, (0, 0), None).step, 0);
        assert_eq!(r.see(20.0, (0, 0), None).step, 1);
        assert_eq!(r.seconds(4, 2.0), 1);
        assert_eq!(r.seconds(2, 2.0), 0);
        // at the display's own rate late frames count as pressure even when p95 fits
        for _ in 0..3 {
            r.serial += 45;
            let late = output("DP-1", 90.0, r.serial, 5.0, (30, 0));
            r.raw(json!({"outputs": [late]}), None);
        }
        assert_eq!(r.g.decisions[0].step, 1);
    }

    #[test]
    fn alternating_load_does_not_oscillate() {
        let mut r = Run::new();
        for i in 0..400 {
            assert_eq!(
                r.see(if i % 2 == 0 { 20.0 } else { 2.0 }, (0, 0), None)
                    .step,
                0
            );
        }
        // a load that only fits while reduced: each failed recovery waits longer than the one before
        let mut r = Run::new();
        for _ in 0..2400 {
            let p95 = if r.g.decisions.first().is_some_and(|d| d.step > 0) {
                5.0
            } else {
                20.0
            };
            r.see(p95, (0, 0), None);
        }
        let ups: Vec<u64> = r.g.views["DP-1"]
            .trace
            .iter()
            .filter(|t| t.to < t.from)
            .map(|t| t.at_ms)
            .collect();
        let gaps: Vec<u64> = ups.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.windows(2).all(|w| w[0] <= w[1]), "{gaps:?}");
        assert!(*gaps.last().unwrap() >= 40_000, "{gaps:?}");
        assert!(r.g.views["DP-1"].trace.len() <= TRACE);
    }

    #[test]
    fn effects_go_before_the_scene_and_the_scene_only_with_consent() {
        let a = policy();
        let steps = ladder(&a, true);
        assert_eq!(steps[0], Actions::default());
        assert!(steps[1].wallpaper_ceiling_hz.is_some() && steps[1].glass_scale.is_none());
        assert_eq!(steps[2].glass_scale, Some(0.5));
        assert!(steps[..4].iter().all(|s| s.scene_scale.is_none()));
        assert_eq!(
            [steps[4].scene_scale, steps[5].scene_scale],
            [Some(0.769), Some(0.667)]
        );
        assert_eq!(steps.len(), 6);
        assert_eq!(ladder(&a, false).len(), 4);

        let mut r = Run::new();
        assert_eq!(
            r.seconds(60, 20.0),
            5,
            "one step at a time, down to the last"
        );
        let trace = &r.g.decisions[0].trace;
        assert_eq!(
            trace.iter().map(|t| (t.from, t.to)).collect::<Vec<_>>(),
            [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)]
        );
        assert!(trace
            .iter()
            .all(|t| t.gpu_p95_ms == 20.0 && t.frame_ms < 11.2));
        r.scene = false; // consent withdrawn
        assert_eq!(r.see(20.0, (0, 0), None).actions.scene_scale, None);
    }

    #[test]
    fn a_stalled_host_is_named_and_costs_no_quality() {
        let stall = |some| Some(Stall { some, full: None });
        let io = Reading {
            gpu: None,
            cpu: stall(0.12),
            memory: None,
            io: stall(0.4),
        };
        let calm = Reading {
            gpu: None,
            cpu: stall(0.01),
            memory: None,
            io: stall(0.0),
        };
        let mut r = Run::new();
        for _ in 0..40 {
            let d = r.see(3.0, (0, 60), Some(&io));
            assert_eq!((d.pressure, d.step), (Pressure::Host(Resource::Io), 0));
        }
        assert_eq!(r.see(3.0, (0, 60), Some(&calm)).pressure, Pressure::Other);
        assert_eq!(r.see(3.0, (0, 60), None).pressure, Pressure::Other);
        // a stall is no excuse for GPU work that does not fit
        assert_eq!(r.see(20.0, (0, 60), Some(&io)).pressure, Pressure::Gpu);
    }

    fn demand(name: &str, interactive: bool, frame_ms: f64, hz: f64) -> Demand {
        Demand {
            name: name.into(),
            interactive,
            frame_ms,
            hz,
        }
    }

    #[test]
    fn exports_share_what_the_live_views_leave() {
        let got = arbitrate(
            &[
                demand("DP-1", true, 3.0, 144.0),
                demand("phone", false, 1.0, 30.0),
                demand("slow", false, 40.0, 60.0),
            ],
            0.2,
        );
        assert_eq!(
            (got[0].hz, got[0].limited),
            (144.0, false),
            "a slow client never caps the display"
        );
        assert_eq!(
            (got[1].hz, got[1].limited),
            (30.0, false),
            "nor another client"
        );
        assert!(got[2].limited && got[2].hz < 10.0);
        let used: f64 = [(3.0, 0), (1.0, 1), (40.0, 2)]
            .iter()
            .map(|(ms, i)| ms * got[*i].hz / 1000.0)
            .sum();
        assert!(used <= 0.8 + 1e-9, "{used}");
        // nothing left: a trickle, and the live view still keeps its rate
        let got = arbitrate(
            &[
                demand("DP-1", true, 9.0, 144.0),
                demand("slow", false, 40.0, 60.0),
            ],
            0.2,
        );
        assert_eq!((got[0].hz, got[1].hz), (144.0, 1.0));
        assert!(arbitrate(&[], 0.2).is_empty());
    }

    #[test]
    fn a_remote_view_is_an_export_only_while_someone_is_at_the_machine() {
        let remote = |n: &str| n.starts_with("HEADLESS-");
        let mut local = output("DP-1", 144.0, 1, 4.0, (0, 0));
        local["gpu"]["export"] = json!({"frame": 2, "age_ms": 1.0, "frames": 60, "total": {"p50_ms": 1.0, "p95_ms": 1.0}});
        let far = output("HEADLESS-1", 60.0, 1, 4.0, (0, 0));
        let names = |s: Json| -> Vec<(String, bool)> {
            demands(&s, remote)
                .into_iter()
                .map(|d| (d.name, d.interactive))
                .collect()
        };
        assert_eq!(
            names(json!({"outputs": [local, far.clone()]})),
            [
                ("DP-1".into(), true),
                ("DP-1/export".into(), false),
                ("HEADLESS-1".into(), false)
            ]
        );
        assert_eq!(
            names(json!({"outputs": [far]})),
            [("HEADLESS-1".into(), true)]
        );
        assert!(names(json!({})).is_empty());
    }

    #[test]
    fn outputs_are_judged_apart_and_forgotten_when_unplugged() {
        let a = policy();
        let mut g = Governor::default();
        let cx = Context {
            policy: &a,
            requested_hz: 90,
            scene: false,
            load: None,
        };
        let both = |i: u64| json!({"outputs": [output("DP-1", 144.0, i, 20.0, (0, 0)), output("DP-2", 60.0, i, 2.0, (0, 0))]});
        let mut changed = Vec::new();
        for i in 1..=3 {
            changed.extend(g.observe(&cx, i * 500, &both(i), |_| false));
        }
        assert_eq!(changed.len(), 1);
        assert_eq!((changed[0].0.as_str(), changed[0].1.to), ("DP-1", 1));
        assert_eq!(g.decisions[1].step, 0);
        // DP-1 gave something up and decides for both; the same step on a remote view would not
        assert_eq!(g.in_force().0, 1);
        assert_eq!(g.in_force().1.wallpaper_ceiling_hz, Some(15));
        let r = g.report(true);
        assert_eq!(r["shadow"], true);
        assert_eq!(g.report(false)["shadow"], false);
        assert_eq!(r["views"][0]["actions"]["wallpaper_ceiling_hz"], 15);
        assert_eq!(r["views"][0]["pressure"], "gpu");
        // a daemon that was held up does not count the gap as healthy or bad
        g.observe(&cx, 60_000, &both(9), |_| false);
        assert_eq!(g.views["DP-1"].over, 1);
        g.observe(&cx, 60_500, &json!({"outputs": []}), |_| false);
        assert!(g.views.is_empty());
    }
    #[test]
    fn a_remote_view_lowers_quality_only_when_nobody_is_at_the_machine() {
        let a = policy();
        let cx = Context {
            policy: &a,
            requested_hz: 90,
            scene: false,
            load: None,
        };
        let far = |n: &str| n.starts_with("HEADLESS-");
        let mut g = Governor::default();
        assert_eq!(g.in_force(), (0, Actions::default()));
        for i in 1..=3 {
            let both = json!({"outputs": [output("DP-1", 90.0, i, 2.0, (0, 0)), output("HEADLESS-1", 60.0, i, 40.0, (90, 0))]});
            g.observe(&cx, i * 500, &both, far);
        }
        assert_eq!((g.decisions[0].step, g.decisions[1].step), (0, 1));
        assert_eq!(g.in_force(), (0, Actions::default()));
        g.observe(
            &cx,
            2000,
            &json!({"outputs": [output("HEADLESS-1", 60.0, 4, 40.0, (90, 0))]}),
            far,
        );
        assert_eq!(g.in_force().0, 1);
    }

    #[test]
    fn ceilings_lower_rates_and_never_the_desktop() {
        let a = policy();
        let full = crate::framerate::Rates {
            tier: "performance".into(),
            desktop_hz: 90,
            cap_hz: 90,
            glass_fps: 30,
            wallpaper_fps: 45,
        };
        let steps = ladder(&a, false);
        let after = |policy: &Adaptive, from: &crate::framerate::Rates, step: usize| {
            let mut r = from.clone();
            policy.constrain(&mut r, &steps[step]);
            r
        };
        assert_eq!(after(&a, &full, 0), full);
        let one = after(&a, &full, 1);
        assert_eq!(
            (one.glass_fps, one.wallpaper_fps),
            (30, 15),
            "the wallpaper goes first"
        );
        let last = after(&a, &full, 3);
        assert_eq!((last.glass_fps, last.wallpaper_fps), (15, 5));
        assert_eq!((last.desktop_hz, last.cap_hz), (90, 90));
        // a ceiling never raises a lower rate, and an uncapped rate takes it
        let slow = crate::framerate::Rates {
            glass_fps: 5,
            wallpaper_fps: 0,
            ..full.clone()
        };
        let slow = after(&a, &slow, 3);
        assert_eq!((slow.glass_fps, slow.wallpaper_fps), (5, 5));
        // shadow, native and the unlocked tier keep everything
        for mode in ["shadow", "native"] {
            let quiet = Adaptive {
                mode: mode.into(),
                ..a.clone()
            };
            assert_eq!(after(&quiet, &full, 3), full, "{mode}");
        }
        let unlocked = crate::framerate::Rates {
            tier: "unlocked".into(),
            ..full
        };
        assert_eq!(after(&a, &unlocked, 3), unlocked);
    }
}
