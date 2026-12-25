// AI-hint: Samples the kernel's pressure stall information (CPU, memory, I/O), decides with hysteresis when requests must be shed, and announces throttling to event subscribers.
// AI-related: usr/lib/mios/agent-pipe/mios_psi.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs, src/mios-rs/mios-agent-pipe/src/events.rs
use crate::{
    app::{App, Part},
    ctx,
    events::AgentEventHub,
    kernel::config,
    py,
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

const PRESSURE_DIR: &str = "/proc/pressure"; // kernel ABI, not a setting
const RESOURCES: [&str; 3] = ["cpu", "memory", "io"];
const NORMAL: &str = "NORMAL";
const WARNING: &str = "WARNING";
const CRITICAL: &str = "CRITICAL";
/// How many samples `/v1/system/psi` lists.
const HISTORY: usize = 10;

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `round(value, 2)`
fn round2(value: f64) -> f64 {
    format!("{value:.2}").parse().unwrap_or(value)
}

// ---- settings ---------------------------------------------------------------------------------

/// `[psi].<key>` as text: its MIOS_PSI_* variable, else mios.toml, also where the
/// configuration database decides. There is no
/// fallback: a sampler with invented thresholds is worse than none.
fn setting(app: &App, key: &str) -> Result<String, String> {
    let name = format!("MIOS_PSI_{}", key.to_uppercase());
    if let Some(text) = app.env().get(&name).filter(|text| !text.is_empty()) {
        return Ok(text.clone());
    }
    match &config::files(app)["psi"][key] {
        Value::Null => Err(format!("[psi].{key} is not set in mios.toml")),
        Value::Bool(on) => Ok(on.to_string()),
        value => Ok(py::str(value)),
    }
}

fn number(app: &App, key: &str) -> Result<f64, String> {
    py::float(&Value::String(setting(app, key)?))
        .ok_or_else(|| format!("[psi].{key} is not a number"))
}

/// Percentages of `some avg10`, but `cpu_busy`, which is the host's CPU use.
struct Limits {
    interval_s: f64,
    warning: f64,
    critical: f64,
    cpu_busy: f64,
    clear: f64,
    critical_clear: f64,
}

impl Limits {
    fn read(app: &App) -> Result<Limits, String> {
        let interval_s = number(app, "sample_interval_ms")? / 1000.0;
        let warning = number(app, "warning_threshold")?;
        let critical = number(app, "critical_threshold")?;
        let cpu_busy = number(app, "cpu_busy_threshold_pct")?;
        let margin = number(app, "clear_margin_pct")?;
        Ok(Limits {
            interval_s: interval_s.max(0.01),
            warning,
            critical,
            cpu_busy,
            clear: warning - margin,
            critical_clear: critical - margin,
        })
    }

    fn none() -> Limits {
        Limits {
            interval_s: f64::NAN,
            warning: f64::NAN,
            critical: f64::NAN,
            cpu_busy: f64::NAN,
            clear: f64::NAN,
            critical_clear: f64::NAN,
        }
    }
}

/// Whether to sample, or why sampling cannot be used.
fn switched_on(app: &App, limits: &Limits) -> Result<bool, String> {
    if !(limits.cpu_busy > 0.0 && limits.cpu_busy <= 100.0) {
        return Err("[psi].cpu_busy_threshold_pct must be finite and in (0, 100]".into());
    }
    let text = setting(app, "enable")?.to_lowercase();
    Ok(!matches!(text.as_str(), "false" | "0" | "no" | "off"))
}

// ---- one sample -------------------------------------------------------------------------------

/// The share of time (%) stalled over three windows, and the total in microseconds.
#[derive(Clone, Debug, Default, PartialEq)]
struct Stall {
    avg10: f64,
    avg60: f64,
    avg300: f64,
    total: i64,
}

impl Stall {
    fn to_json(&self) -> Value {
        json!({
            "avg10": round2(self.avg10),
            "avg60": round2(self.avg60),
            "avg300": round2(self.avg300),
            "total": self.total,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Pressure {
    resource: &'static str,
    some: Stall,
    full: Option<Stall>,
}

impl Pressure {
    /// No pressure, for a host without this file.
    fn zero(resource: &'static str) -> Pressure {
        Pressure {
            resource,
            some: Stall::default(),
            full: (resource != "cpu").then(Stall::default),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "resource": self.resource,
            "some": self.some.to_json(),
            "full": self.full.as_ref().map(Stall::to_json),
        })
    }
}

/// `some avg10=0.00 avg60=0.00 avg300=0.00 total=0`, or the same for `full`. A field that does not
/// read counts as 0, but without avg10 the line says nothing.
fn parse_line(line: &str) -> Option<(String, Stall)> {
    let mut parts = line.split_whitespace();
    let kind = parts.next()?.to_lowercase();
    if kind != "some" && kind != "full" {
        return None;
    }
    let mut stall = Stall::default();
    let mut avg10 = None;
    for (key, value) in parts.filter_map(|part| part.split_once('=')) {
        let value = Value::from(value);
        match key.to_lowercase().as_str() {
            "avg10" => avg10 = py::float(&value).or(avg10),
            "avg60" => stall.avg60 = py::float(&value).unwrap_or(stall.avg60),
            "avg300" => stall.avg300 = py::float(&value).unwrap_or(stall.avg300),
            "total" => stall.total = py::int(&value).unwrap_or(stall.total),
            _ => {}
        }
    }
    stall.avg10 = avg10?;
    Some((kind, stall))
}

fn parse(text: &str, resource: &'static str) -> Pressure {
    let mut found = Pressure {
        resource,
        some: Stall::default(),
        full: None,
    };
    for (kind, stall) in text.lines().filter_map(parse_line) {
        if kind == "some" {
            found.some = stall;
        } else {
            found.full = Some(stall);
        }
    }
    found
}

/// A resource above a threshold.
#[derive(Clone)]
struct Trigger {
    resource: &'static str,
    value: f64,
    threshold: f64,
    level: &'static str,
}

impl Trigger {
    const METRIC: &'static str = "some.avg10";

    fn to_json(&self) -> Value {
        json!({
            "resource": self.resource,
            "metric": Self::METRIC,
            "value": round2(self.value),
            "threshold": round2(self.threshold),
            "level": self.level,
        })
    }
}

#[derive(Clone)]
struct Sample {
    at: f64,
    /// In the order of RESOURCES.
    pressures: [Pressure; 3],
    level: &'static str,
    triggers: Vec<Trigger>,
    available: bool,
    worst: PsiSample,
    cpu_busy_pct: Option<f64>,
    cpu_critical_eligible: bool,
}

impl Sample {
    fn throttled(&self) -> bool {
        self.level == CRITICAL
    }

    fn triggers_json(&self) -> Value {
        self.triggers.iter().map(Trigger::to_json).collect()
    }

    fn resources_json(&self) -> Value {
        let rows = self.pressures.iter();
        Value::Object(rows.map(|p| (p.resource.into(), p.to_json())).collect())
    }

    fn to_json(&self) -> Value {
        let [cpu, memory, io] = &self.pressures;
        json!({
            "available": self.available,
            "timestamp": self.at,
            "level": self.level,
            "throttled": self.throttled(),
            "highest_resource": self.worst.highest_resource,
            "highest_avg10": round2(self.worst.highest_avg10),
            "cpu_busy_pct": self.cpu_busy_pct,
            "cpu_critical_eligible": self.cpu_critical_eligible,
            "triggers": self.triggers_json(),
            "resources": self.resources_json(),
            "cpu": cpu.to_json(),
            "memory": memory.to_json(),
            "io": io.to_json(),
        })
    }

    /// What subscribers are told about this sample.
    fn event(&self, previous: &str) -> Value {
        let throttled = self.throttled();
        let over: Vec<_> = self
            .triggers
            .iter()
            .map(|t| {
                format!(
                    "{} {}={:.1}% > {:.1}% ({})",
                    t.resource,
                    Trigger::METRIC,
                    t.value,
                    t.threshold,
                    t.level
                )
            })
            .collect();
        let over = over.join(", ");
        let (kind, message) = match self.level {
            CRITICAL => (
                "psi_throttling",
                format!("PSI CRITICAL pressure detected (throttling active): {over}"),
            ),
            WARNING => (
                "psi_warning",
                format!("PSI WARNING elevated pressure detected: {over}"),
            ),
            _ => (
                "psi_normal",
                format!("PSI pressure normalized (recovered from {previous})"),
            ),
        };
        json!({
            "type": kind,
            "level": self.level,
            "throttled": throttled,
            "timestamp": self.at,
            "triggers": self.triggers_json(),
            "resources": self.resources_json(),
            "cpu_busy_pct": self.cpu_busy_pct,
            "cpu_critical_eligible": self.cpu_critical_eligible,
            "previous_level": previous,
            "state_changed": previous != self.level,
            "throttling_changed": (previous == CRITICAL) != throttled,
            "message": message,
        })
    }
}

// ---- the sampler ------------------------------------------------------------------------------

/// The worst resource of one sample; None when nothing is stalled.
#[derive(Clone, Debug, PartialEq)]
pub struct PsiSample {
    pub highest_resource: Option<&'static str>,
    pub highest_avg10: f64,
}

struct State {
    level: &'static str,
    /// Samples in a row low enough to clear the level; two clear it.
    low_samples: u8,
    cpu_times: Option<[u128; 8]>,
    cpu_busy_high: bool,
    /// The newest last.
    history: VecDeque<Sample>,
}

/// `get_psi_monitor()` is `app.part::<PsiSampler>()`.
/// With an unset or invalid `[psi]` it never reports pressure. `start` returns the error, unless it
/// is only about `enable` or the range of `cpu_busy_threshold_pct`, which leave the server running.
pub struct PsiSampler {
    dir: PathBuf,
    enabled: bool,
    limits: Limits,
    /// Why the server must not start.
    problem: Option<String>,
    state: Mutex<State>,
    task: Mutex<Option<ctx::Owned<()>>>,
}

impl Part for PsiSampler {
    fn build(app: &App) -> Self {
        Self::reading(app, PRESSURE_DIR.into())
    }
}

impl PsiSampler {
    /// `dir` holds the pressure files, and its parent the `stat` file that goes with them.
    fn reading(app: &App, dir: PathBuf) -> Self {
        let (limits, problem) = match Limits::read(app) {
            Ok(limits) => (limits, None),
            Err(why) => (Limits::none(), Some(why)),
        };
        // These two turn the sampler off; only an unreadable number keeps the server from starting.
        let enabled = problem.is_none()
            && switched_on(app, &limits).unwrap_or_else(|why| {
                crate::warning!("Linux PSI monitor is off: {why}");
                false
            });
        PsiSampler {
            dir,
            enabled,
            limits,
            problem,
            state: Mutex::new(State {
                level: NORMAL,
                low_samples: 0,
                cpu_times: None,
                cpu_busy_high: false,
                history: VecDeque::new(),
            }),
            task: Mutex::default(),
        }
    }

    /// Sampling is enabled and this host has pressure files.
    pub fn available(&self) -> bool {
        self.enabled && RESOURCES.iter().any(|name| self.dir.join(name).is_file())
    }

    /// "NORMAL", "WARNING" or "CRITICAL".
    pub fn current_level(&self) -> &'static str {
        lock(&self.state).level
    }

    /// The last sample; takes one when there is none yet.
    pub fn latest_metrics(&self) -> PsiSample {
        self.latest(&mut lock(&self.state)).worst
    }

    pub fn is_critical(&self) -> bool {
        self.current_level() == CRITICAL
    }

    /// Why requests are shed now; None below critical pressure.
    pub fn get_shed_reason(&self) -> Option<String> {
        let state = lock(&self.state);
        if state.level != CRITICAL {
            return None;
        }
        let sample = state.history.back()?;
        let mut triggers = sample
            .triggers
            .iter()
            .filter(|t| t.resource != "cpu" || sample.cpu_critical_eligible);
        if let Some(t) = triggers.clone().find(|t| t.level == CRITICAL) {
            return Some(format!(
                "Linux PSI critical pressure stall detected on {} ({}={:.1}% > {:.1}%)",
                t.resource,
                Trigger::METRIC,
                t.value,
                t.threshold
            ));
        }
        let first = triggers.next();
        let worst = first.map(|t| triggers.fold(t, |a, b| if b.value > a.value { b } else { a }));
        Some(worst.map_or_else(
            || "Linux PSI critical pressure state awaiting recovery sample".into(),
            |t| {
                format!(
                    "Linux PSI critical pressure state held on {} ({}={:.1}%; hysteresis clears at {:.1}%)",
                    t.resource,
                    Trigger::METRIC,
                    t.value,
                    self.limits.critical_clear
                )
            },
        ))
    }

    /// The JSON body of `/v1/system/psi`.
    pub fn get_metrics_dict(&self) -> Value {
        let mut state = lock(&self.state);
        let mut body = self.latest(&mut state).to_json();
        body["thresholds"] = json!({
            "warning": self.limits.warning,
            "critical": self.limits.critical,
            "cpu_busy_threshold_pct": self.limits.cpu_busy,
            "hysteresis_clear": self.limits.clear,
            "hysteresis_crit_clear": self.limits.critical_clear,
            "sample_interval_s": self.limits.interval_s,
        });
        body["available"] = self.available().into();
        body["history"] = state.history.iter().map(Sample::to_json).collect();
        body
    }

    fn latest(&self, state: &mut State) -> Sample {
        match state.history.back() {
            Some(sample) => sample.clone(),
            None => self.sample(state),
        }
    }

    fn read(&self, resource: &'static str) -> Pressure {
        let bytes = self.enabled.then(|| fs::read(self.dir.join(resource)));
        match bytes {
            Some(Ok(bytes)) => parse(&String::from_utf8_lossy(&bytes), resource),
            _ => Pressure::zero(resource),
        }
    }

    fn sample(&self, state: &mut State) -> Sample {
        let limits = &self.limits;
        let available = self.available();
        let cpu_busy_pct = if available {
            cpu_busy_pct(&self.dir, &mut state.cpu_times)
        } else {
            None
        };
        if let Some(busy) = cpu_busy_pct {
            let margin = limits.critical - limits.critical_clear;
            if busy >= limits.cpu_busy {
                state.cpu_busy_high = true;
            } else if busy <= (limits.cpu_busy - margin).max(0.0) {
                state.cpu_busy_high = false;
            }
        }
        // Tasks held back by a CPU quota stall while the host still has idle cores, so CPU stalls
        // are critical only on a busy host. Without a reading they stay critical.
        let cpu_critical_eligible = cpu_busy_pct.is_none() || state.cpu_busy_high;

        let pressures = RESOURCES.map(|name| self.read(name));
        let mut worst = PsiSample {
            highest_resource: None,
            highest_avg10: 0.0,
        };
        let mut critical_avg10 = 0.0_f64;
        let mut triggers = Vec::new();
        for pressure in &pressures {
            let (resource, value) = (pressure.resource, pressure.some.avg10);
            if value > worst.highest_avg10 {
                worst = PsiSample {
                    highest_resource: Some(resource),
                    highest_avg10: value,
                };
            }
            let eligible = resource != "cpu" || cpu_critical_eligible;
            if eligible {
                critical_avg10 = critical_avg10.max(value);
            }
            let (threshold, level) = if value > limits.critical && eligible {
                (limits.critical, CRITICAL)
            } else if value > limits.warning {
                (limits.warning, WARNING)
            } else {
                continue;
            };
            triggers.push(Trigger {
                resource,
                value,
                threshold,
                level,
            });
        }

        let mut low_samples = 0;
        let level = if !available {
            NORMAL
        } else if state.level != CRITICAL && critical_avg10 > limits.critical {
            CRITICAL
        } else if state.level == NORMAL {
            if worst.highest_avg10 > limits.warning {
                WARNING
            } else {
                NORMAL
            }
        } else if worst.highest_avg10 <= limits.clear {
            if state.low_samples >= 1 {
                NORMAL
            } else {
                low_samples = 1;
                state.level
            }
        } else if critical_avg10 <= limits.critical_clear {
            WARNING
        } else {
            state.level
        };
        state.level = level;
        state.low_samples = low_samples;

        let sample = Sample {
            at: py::now(),
            pressures,
            level,
            triggers,
            available,
            worst,
            cpu_busy_pct,
            cpu_critical_eligible,
        };
        if state.history.len() == HISTORY {
            state.history.pop_front();
        }
        state.history.push_back(sample.clone());
        sample
    }

    /// Take a sample. Every change of the throttling, and every sample while throttled, gives the
    /// name and data of an event.
    fn sample_and_signal(&self) -> Option<(&'static str, Value)> {
        let (previous, sample) = {
            let mut state = lock(&self.state);
            (state.level, self.sample(&mut state))
        };
        let throttled = sample.throttled();
        if !throttled && previous != CRITICAL {
            return None;
        }
        let name = if throttled {
            "throttling"
        } else {
            "psi_pressure"
        };
        let data = json!({
            "throttled": throttled,
            "level": sample.level,
            "event": sample.event(previous),
        });
        Some((name, data))
    }
}

fn sample_and_broadcast(app: &App, sampler: &PsiSampler) {
    if let Some((name, data)) = sampler.sample_and_signal() {
        app.part::<AgentEventHub>().broadcast(name, &data, None);
    }
}

/// The host's CPU use since the last call, without idle time and I/O wait. None, so that nothing is
/// relaxed on it, for the first reading, an unreadable one, and counters that stood still or went back.
fn cpu_busy_pct(pressure_dir: &Path, last: &mut Option<[u128; 8]>) -> Option<f64> {
    let current = cpu_times(&pressure_dir.with_file_name("stat"));
    let previous = std::mem::replace(last, current)?;
    let mut spent = current?;
    for (now, before) in spent.iter_mut().zip(previous) {
        *now = now.checked_sub(before)?;
    }
    let total: u128 = spent.iter().sum();
    (total > 0).then(|| 100.0 * (total - spent[3] - spent[4]) as f64 / total as f64)
}

/// The first eight counters of the `cpu` line: the guest counters after them are already in user and nice.
fn cpu_times(stat: &Path) -> Option<[u128; 8]> {
    let mut line = String::new();
    BufReader::new(fs::File::open(stat).ok()?)
        .read_line(&mut line)
        .ok()?;
    let mut fields = line.split_whitespace();
    if fields.next() != Some("cpu") {
        return None;
    }
    let mut times = [0; 8];
    for time in &mut times {
        *time = fields.next()?.parse::<u64>().ok()?.into();
    }
    Some(times)
}

/// `[psi].throttle_status` as configured. Read it once at start, where an error must stop the
/// server; the caller replaces anything but 429 and 503 with 429.
pub fn throttle_status(app: &Arc<App>) -> Result<i64, String> {
    py::int(&Value::String(setting(app, "throttle_status")?))
        .ok_or_else(|| "[psi].throttle_status is not a whole number".into())
}

/// Take a first sample and start the sampling task, once. Throttling changes, and every sample
/// while throttled, go to the event hub (server.py's `_signal_inference_throttling`).
/// An error means a number in `[psi]` is unset or does not read, and must stop the server.
pub fn start<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<(), String>> {
    Box::pin(async move {
        let sampler = app.part::<PsiSampler>();
        if let Some(why) = &sampler.problem {
            return Err(why.clone());
        }
        let mut task = lock(&sampler.task);
        if task.as_ref().is_some_and(|task| !task.is_finished()) {
            return Ok(());
        }
        sample_and_broadcast(app, &sampler);
        let limits = &sampler.limits;
        crate::info!(
            "Starting PSI sampler loop (interval={:.2}s, warn={:.1}%, crit={:.1}%, proc_dir={})",
            limits.interval_s,
            limits.warning,
            limits.critical,
            sampler.dir.display()
        );
        let pause = Duration::try_from_secs_f64(limits.interval_s).unwrap_or(Duration::MAX);
        // The sampler owns the task, so the task must not own the sampler.
        let app = Arc::downgrade(app);
        *task = Some(ctx::spawn_owned(async move {
            while let Some(app) = app.upgrade() {
                sample_and_broadcast(&app, &app.part::<PsiSampler>());
                drop(app);
                tokio::time::sleep(pause).await;
            }
        }));
        Ok(())
    })
}

/// Cancel the sampling task and wait for it to end.
pub fn stop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let task = lock(&app.part::<PsiSampler>().task).take();
        if let Some(task) = task {
            task.cancel();
            let _ = task.await;
            crate::info!("PSI sampler loop cancelled");
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PSI: &str = "[psi]\nenable = true\nsample_interval_ms = 2000\nwarning_threshold = 40.0\n\
        critical_threshold = 70.0\ncpu_busy_threshold_pct = 90.0\nclear_margin_pct = 10.0\nthrottle_status = 429\n";

    /// Captured from the Python sampler, sample by sample: avg10 of cpu, memory and io, the stat
    /// file; then the level, the CPU use, the shed reason, and the type and message of the event.
    const STEPS: &str = r#"[
        [95.0, 0.0, 0.0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", null, "Linux PSI critical pressure stall detected on cpu (some.avg10=95.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        [95.0, 0.0, 0.0, "cpu 536 0 0 864 0 0 0 0 0 0\n", "WARNING", 38.285714285714285, null, ["psi_warning", "PSI WARNING elevated pressure detected: cpu some.avg10=95.0% > 40.0% (WARNING)"]],
        [95.0, 0.0, 0.0, "cpu 631 0 0 869 0 0 0 0 0 0\n", "CRITICAL", 95.0, "Linux PSI critical pressure stall detected on cpu (some.avg10=95.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        [95.0, 0.0, 0.0, "cpu 716 0 0 884 0 0 0 0 0 0\n", "CRITICAL", 85.0, "Linux PSI critical pressure stall detected on cpu (some.avg10=95.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        [95.0, 0.0, 0.0, "cpu 796 0 0 904 0 0 0 0 0 0\n", "WARNING", 80.0, null, ["psi_warning", "PSI WARNING elevated pressure detected: cpu some.avg10=95.0% > 40.0% (WARNING)"]],
        [95.0, 0.0, 0.0, "cpu 885 0 0 915 0 0 0 0 0 0\n", "WARNING", 89.0, null, null],
        [95.0, 0.0, 0.0, "cpu 975 0 0 925 0 0 0 0 0 0\n", "CRITICAL", 90.0, "Linux PSI critical pressure stall detected on cpu (some.avg10=95.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        [95.0, 75.0, 0.0, "cpu 995 0 0 955 50 0 0 0 20 0\n", "CRITICAL", 20.0, "Linux PSI critical pressure stall detected on memory (some.avg10=75.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=75.0% > 70.0% (CRITICAL)"]],
        [95.0, 65.25, 20.0, "cpu 1005 0 0 1045 50 0 0 0 20 0\n", "CRITICAL", 10.0, "Linux PSI critical pressure state held on memory (some.avg10=65.2%; hysteresis clears at 60.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=65.2% > 40.0% (WARNING)"]],
        [95.0, 60.0, 0.0, "cpu 1015 0 0 1135 50 0 0 0 20 0\n", "WARNING", 10.0, null, ["psi_warning", "PSI WARNING elevated pressure detected: cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=60.0% > 40.0% (WARNING)"]],
        [95.0, 0.0, 0.0, "bad\n", "CRITICAL", null, "Linux PSI critical pressure stall detected on cpu (some.avg10=95.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        [95.0, 0.0, 0.0, "cpu 1 0 0 0 0 0 0 0\n", "CRITICAL", null, "Linux PSI critical pressure stall detected on cpu (some.avg10=95.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        [95.0, 0.0, 0.0, "cpu 1 0 0 0 0 0 0 0\n", "CRITICAL", null, "Linux PSI critical pressure stall detected on cpu (some.avg10=95.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        [30.0, 30.0, 0.0, "cpu -1 0 0 0 0 0 0 0\n", "CRITICAL", null, "Linux PSI critical pressure state awaiting recovery sample", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): "]],
        [30.0, 31.0, 0.0, null, "WARNING", null, null, ["psi_warning", "PSI WARNING elevated pressure detected: "]],
        [30.0, 30.0, 0.0, null, "WARNING", null, null, null],
        [30.0, 0.0, 30.0, null, "NORMAL", null, null, null],
        [40.0, 0.0, 0.0, null, "NORMAL", null, null, null],
        [40.1, 0.0, 0.0, null, "WARNING", null, null, null],
        [35.0, 70.0, 0.0, null, "WARNING", null, null, null],
        [5.0, 0.0, 0.0, null, "WARNING", null, null, null],
        [5.0, 0.0, 0.0, null, "NORMAL", null, null, null],
        [-10.0, 0.0, 0.0, null, "NORMAL", null, null, null],
        [0.0, 0.0, 85.0, null, "CRITICAL", null, "Linux PSI critical pressure stall detected on io (some.avg10=85.0% > 70.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): io some.avg10=85.0% > 70.0% (CRITICAL)"]],
        [65.0, 0.0, 0.0, null, "CRITICAL", null, "Linux PSI critical pressure state held on cpu (some.avg10=65.0%; hysteresis clears at 60.0%)", ["psi_throttling", "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=65.0% > 40.0% (WARNING)"]],
        [0.0, 0.0, 50.0, null, "WARNING", null, null, ["psi_warning", "PSI WARNING elevated pressure detected: io some.avg10=50.0% > 40.0% (WARNING)"]]
    ]"#;
    const FIRST_EVENT: &str = r#"{"type": "psi_throttling", "level": "CRITICAL", "throttled": true, "timestamp": 1.5, "triggers": [{"resource": "cpu", "metric": "some.avg10", "value": 95.0, "threshold": 70.0, "level": "CRITICAL"}], "resources": {"cpu": {"resource": "cpu", "some": {"avg10": 95.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}, "memory": {"resource": "memory", "some": {"avg10": 0.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}, "io": {"resource": "io", "some": {"avg10": 0.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}}, "cpu_busy_pct": null, "cpu_critical_eligible": true, "previous_level": "NORMAL", "state_changed": true, "throttling_changed": true, "message": "PSI CRITICAL pressure detected (throttling active): cpu some.avg10=95.0% > 70.0% (CRITICAL)"}"#;
    const LAST_METRICS: &str = r#"{"available": true, "timestamp": 1.5, "level": "WARNING", "throttled": false, "highest_resource": "io", "highest_avg10": 50.0, "cpu_busy_pct": null, "cpu_critical_eligible": true, "triggers": [{"resource": "io", "metric": "some.avg10", "value": 50.0, "threshold": 40.0, "level": "WARNING"}], "resources": {"cpu": {"resource": "cpu", "some": {"avg10": 0.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}, "memory": {"resource": "memory", "some": {"avg10": 0.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}, "io": {"resource": "io", "some": {"avg10": 50.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}}, "cpu": {"resource": "cpu", "some": {"avg10": 0.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}, "memory": {"resource": "memory", "some": {"avg10": 0.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}, "io": {"resource": "io", "some": {"avg10": 50.0, "avg60": 1.0, "avg300": 0.5, "total": 7}, "full": {"avg10": 85.0, "avg60": 0.0, "avg300": 0.0, "total": 3}}, "thresholds": {"warning": 40.0, "critical": 70.0, "cpu_busy_threshold_pct": 90.0, "hysteresis_clear": 30.0, "hysteresis_crit_clear": 60.0, "sample_interval_s": 2.0}}"#;
    const NO_PRESSURE_FILES: &str = r#"{"available": false, "timestamp": 1.5, "level": "NORMAL", "throttled": false, "highest_resource": null, "highest_avg10": 0.0, "cpu_busy_pct": null, "cpu_critical_eligible": true, "triggers": [], "resources": {"cpu": {"resource": "cpu", "some": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}, "full": null}, "memory": {"resource": "memory", "some": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}, "full": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}}, "io": {"resource": "io", "some": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}, "full": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}}}, "cpu": {"resource": "cpu", "some": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}, "full": null}, "memory": {"resource": "memory", "some": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}, "full": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}}, "io": {"resource": "io", "some": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}, "full": {"avg10": 0.0, "avg60": 0.0, "avg300": 0.0, "total": 0}}, "thresholds": {"warning": 40.0, "critical": 70.0, "cpu_busy_threshold_pct": 90.0, "hysteresis_clear": 30.0, "hysteresis_crit_clear": 60.0, "sample_interval_s": 2.0}}"#;

    struct Host {
        root: tempfile::TempDir,
        app: Arc<App>,
    }

    impl Host {
        fn new(env: &[(&str, &str)]) -> Host {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("pressure")).unwrap();
            let app = App::for_test(PSI, env);
            let sampler = PsiSampler::reading(&app, root.path().join("pressure"));
            assert!(app.preset(sampler));
            Host { root, app }
        }

        fn set(&self, avg10: [f64; 3]) {
            for (name, value) in RESOURCES.iter().zip(avg10) {
                let text = format!(
                    "some avg10={value:.2} avg60=1.00 avg300=0.50 total=7\n\
                     full avg10=85.00 avg60=0.00 avg300=0.00 total=3\n"
                );
                fs::write(self.root.path().join("pressure").join(name), text).unwrap();
            }
        }
    }

    /// As text, so that the order of the keys counts too.
    fn at_fixed_time(mut value: Value) -> String {
        value["timestamp"] = 1.5.into();
        py::dumps(&value)
    }

    fn metrics(sampler: &PsiSampler) -> (String, usize) {
        let mut body = sampler.get_metrics_dict();
        let history = body.as_object_mut().unwrap().shift_remove("history");
        (
            at_fixed_time(body),
            history.unwrap().as_array().unwrap().len(),
        )
    }

    #[test]
    fn levels_reasons_and_events_match_the_python() {
        let host = Host::new(&[]);
        let sampler = host.app.part::<PsiSampler>();
        let steps: Vec<Value> = serde_json::from_str(STEPS).unwrap();
        for (number, step) in steps.iter().enumerate() {
            host.set([0, 1, 2].map(|n| step[n].as_f64().unwrap()));
            let stat = host.root.path().join("stat");
            match step[3].as_str() {
                Some(text) => fs::write(stat, text).unwrap(),
                None => drop(fs::remove_file(stat)),
            }
            let event = sampler.sample_and_signal();
            let cpu_busy_pct = lock(&sampler.state).history.back().unwrap().cpu_busy_pct;
            let seen = json!([
                sampler.current_level(),
                cpu_busy_pct,
                sampler.get_shed_reason(),
                event
                    .as_ref()
                    .map(|(_, data)| [&data["event"]["type"], &data["event"]["message"]]),
            ]);
            assert_eq!(
                seen.as_array().unwrap(),
                &step.as_array().unwrap()[4..],
                "step {number}"
            );
            assert_eq!(sampler.is_critical(), step[4] == CRITICAL);
            if let Some((name, data)) = event {
                let throttled = step[4] == CRITICAL;
                assert_eq!(
                    name,
                    if throttled {
                        "throttling"
                    } else {
                        "psi_pressure"
                    }
                );
                assert_eq!(
                    (&data["throttled"], &data["level"]),
                    (&json!(throttled), &step[4])
                );
                if number == 0 {
                    assert_eq!(at_fixed_time(data["event"].clone()), FIRST_EVENT);
                }
            }
        }
        assert_eq!(metrics(&sampler), (LAST_METRICS.to_owned(), HISTORY));
    }

    #[test]
    fn a_host_without_pressure_files_or_with_sampling_off_reports_none() {
        let host = Host::new(&[]);
        let sampler = host.app.part::<PsiSampler>();
        assert_eq!(metrics(&sampler), (NO_PRESSURE_FILES.to_owned(), 1));
        for env in [
            ("MIOS_PSI_ENABLE", "Off"),
            ("MIOS_PSI_CPU_BUSY_THRESHOLD_PCT", "101"),
        ] {
            let host = Host::new(&[env]);
            host.set([95.0; 3]);
            let sampler = host.app.part::<PsiSampler>();
            assert!(!sampler.available());
            assert_eq!(sampler.latest_metrics().highest_resource, None);
            assert_eq!(sampler.get_shed_reason(), None);
        }
    }

    #[test]
    fn lines_that_do_not_read_are_passed_over() {
        let text = "some avg60=1\nFULL AVG10=5 total=x avg60\n# c\n\
            some avg10=2 avg10=z avg300=-1 total=9\nother avg10=9\n";
        let stall = |avg10, avg300, total| Stall {
            avg10,
            avg60: 0.0,
            avg300,
            total,
        };
        let want = Pressure {
            resource: "io",
            some: stall(2.0, -1.0, 9),
            full: Some(stall(5.0, 0.0, 0)),
        };
        assert_eq!(parse(text, "io"), want);
    }

    #[tokio::test]
    async fn missing_or_wrong_settings_stop_the_start() {
        let bare = App::for_test("", &[]);
        assert!(throttle_status(&bare).is_err());
        let why = start(&bare).await.unwrap_err();
        assert_eq!(why, "[psi].sample_interval_ms is not set in mios.toml");
        assert!(!bare.part::<PsiSampler>().available());
        let wrong = App::for_test(
            PSI,
            &[
                ("MIOS_PSI_CLEAR_MARGIN_PCT", "x"),
                ("MIOS_PSI_THROTTLE_STATUS", "503"),
            ],
        );
        assert_eq!(throttle_status(&wrong), Ok(503));
        assert_eq!(
            start(&wrong).await.unwrap_err(),
            "[psi].clear_margin_pct is not a number"
        );
    }

    #[tokio::test]
    async fn the_task_samples_until_it_is_stopped() {
        let host = Host::new(&[("MIOS_PSI_SAMPLE_INTERVAL_MS", "10")]);
        host.set([15.0, 0.0, 0.0]);
        let sampler = host.app.part::<PsiSampler>();
        let count = || lock(&sampler.state).history.len();
        start(&host.app).await.unwrap();
        start(&host.app).await.unwrap();
        assert_eq!(count(), 1);
        tokio::time::timeout(Duration::from_secs(5), async {
            while count() < 4 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        stop(&host.app).await;
        let ended = count();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(count(), ended);
        assert_eq!(sampler.latest_metrics().highest_resource, Some("cpu"));
    }
}
