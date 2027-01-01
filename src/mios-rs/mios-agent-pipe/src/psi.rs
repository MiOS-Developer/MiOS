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
    let (warning, critical) = (limits.warning, limits.critical);
    if !(0.0 <= warning && warning < critical && critical.is_finite()) {
        return Err("[psi] thresholds must be finite with 0 <= warning < critical".into());
    }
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
/// is only about `enable` or the range of a threshold, which leave the server running.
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
        let (mut limits, problem) = match Limits::read(app) {
            Ok(limits) => (limits, None),
            Err(why) => (Limits::none(), Some(why)),
        };
        // These turn the sampler off; only an unreadable number keeps the server from starting.
        let enabled = problem.is_none()
            && switched_on(app, &limits).unwrap_or_else(|why| {
                crate::warning!("Linux PSI monitor is off: {why}");
                limits = Limits::none(); // nothing is over a limit that is refused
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

    /// Critical pressure until the next sample, whatever this host measures.
    #[cfg(test)]
    pub fn hold_critical(&self) {
        let mut state = lock(&self.state);
        self.latest(&mut state);
        state.level = CRITICAL;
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
    use crate::scheduler::vram::over_global_ceiling;

    const PSI: &str = "[psi]\nenable = true\nsample_interval_ms = 2000\nwarning_threshold = 40.0\n\
        critical_threshold = 70.0\ncpu_busy_threshold_pct = 90.0\nclear_margin_pct = 10.0\nthrottle_status = 429\n";

    /// Captured from the Python sampler, one new sampler for each run: avg10 of cpu, memory and io, the
    /// stat file; then the level, the worst resource and its avg10, the CPU use, whether CPU stalls count
    /// as critical, the shed reason after SHED, and the message of the event after what its level says.
    const RUNS: &str = r#"{
        "hysteresis": [
            [95.0, 0.0, 0.0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95.0, 0.0, 0.0, "cpu 536 0 0 864 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 38.285714285714285, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING)"],
            [95.0, 0.0, 0.0, "cpu 631 0 0 869 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, 95.0, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95.0, 0.0, 0.0, "cpu 716 0 0 884 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, 85.0, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95.0, 0.0, 0.0, "cpu 796 0 0 904 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 80.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING)"],
            [95.0, 0.0, 0.0, "cpu 885 0 0 915 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 89.0, false, null, null],
            [95.0, 0.0, 0.0, "cpu 975 0 0 925 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, 90.0, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95.0, 75.0, 0.0, "cpu 995 0 0 955 50 0 0 0 20 0\n", "CRITICAL", "cpu", 95.0, 20.0, false, "stall detected on memory (some.avg10=75.0% > 70.0%)", "cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=75.0% > 70.0% (CRITICAL)"],
            [95.0, 65.25, 20.0, "cpu 1005 0 0 1045 50 0 0 0 20 0\n", "CRITICAL", "cpu", 95.0, 10.0, false, "state held on memory (some.avg10=65.2%; hysteresis clears at 60.0%)", "cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=65.2% > 40.0% (WARNING)"],
            [95.0, 60.0, 0.0, "cpu 1015 0 0 1135 50 0 0 0 20 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=60.0% > 40.0% (WARNING)"],
            [95.0, 0.0, 0.0, "bad\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95.0, 0.0, 0.0, "cpu 1 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95.0, 0.0, 0.0, "cpu 1 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [30.0, 30.0, 0.0, "cpu -1 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 30.0, null, true, "state awaiting recovery sample", ""],
            [30.0, 31.0, 0.0, null, "WARNING", "memory", 31.0, null, true, null, ""],
            [30.0, 30.0, 0.0, null, "WARNING", "cpu", 30.0, null, true, null, null],
            [30.0, 0.0, 30.0, null, "NORMAL", "cpu", 30.0, null, true, null, null],
            [40.0, 0.0, 0.0, null, "NORMAL", "cpu", 40.0, null, true, null, null],
            [40.1, 0.0, 0.0, null, "WARNING", "cpu", 40.1, null, true, null, null],
            [35.0, 70.0, 0.0, null, "WARNING", "memory", 70.0, null, true, null, null],
            [5.0, 0.0, 0.0, null, "WARNING", "cpu", 5.0, null, true, null, null],
            [5.0, 0.0, 0.0, null, "NORMAL", "cpu", 5.0, null, true, null, null],
            [-10.0, 0.0, 0.0, null, "NORMAL", null, 0.0, null, true, null, null],
            [0.0, 0.0, 85.0, null, "CRITICAL", "io", 85.0, null, true, "stall detected on io (some.avg10=85.0% > 70.0%)", "io some.avg10=85.0% > 70.0% (CRITICAL)"],
            [65.0, 0.0, 0.0, null, "CRITICAL", "cpu", 65.0, null, true, "state held on cpu (some.avg10=65.0%; hysteresis clears at 60.0%)", "cpu some.avg10=65.0% > 40.0% (WARNING)"],
            [0.0, 0.0, 50.0, null, "WARNING", "io", 50.0, null, true, null, "io some.avg10=50.0% > 40.0% (WARNING)"]],
        "low": [[12.5, 25, 5, null, "NORMAL", "memory", 25.0, null, true, null, null]],
        "at the warning limit": [[40, 20, 10, null, "NORMAL", "cpu", 40.0, null, true, null, null]],
        "cpu over it": [[40.1, 10, 10, null, "WARNING", "cpu", 40.1, null, true, null, null]],
        "memory over it": [[10, 55, 10, null, "WARNING", "memory", 55.0, null, true, null, null]],
        "io over it": [[10, 10, 68, null, "WARNING", "io", 68.0, null, true, null, null]],
        "at the critical limit": [[70, 0, 0, null, "WARNING", "cpu", 70.0, null, true, null, null]],
        "cpu over that": [[70.1, 0, 0, null, "CRITICAL", "cpu", 70.1, null, true, "stall detected on cpu (some.avg10=70.1% > 70.0%)", "cpu some.avg10=70.1% > 70.0% (CRITICAL)"]],
        "memory over that": [[0, 85, 0, null, "CRITICAL", "memory", 85.0, null, true, "stall detected on memory (some.avg10=85.0% > 70.0%)", "memory some.avg10=85.0% > 70.0% (CRITICAL)"]],
        "io over that": [[0, 0, 92, null, "CRITICAL", "io", 92.0, null, true, "stall detected on io (some.avg10=92.0% > 70.0%)", "io some.avg10=92.0% > 70.0% (CRITICAL)"]],
        "full does not count": [[0, 20, 0, null, "NORMAL", "memory", 20.0, null, true, null, null]],
        "below zero": [[-10, 0, 0, null, "NORMAL", null, 0.0, null, true, null, null]],
        "recovery": [
            [80, 0, 0, null, "CRITICAL", "cpu", 80.0, null, true, "stall detected on cpu (some.avg10=80.0% > 70.0%)", "cpu some.avg10=80.0% > 70.0% (CRITICAL)"],
            [10, 0, 0, null, "CRITICAL", "cpu", 10.0, null, true, "state awaiting recovery sample", ""],
            [10, 0, 0, null, "NORMAL", "cpu", 10.0, null, true, null, ""],
            [10, 0, 0, null, "NORMAL", "cpu", 10.0, null, true, null, null]],
        "memory and io shed on an idle host": [
            [95, 0, 0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 75, 0, "cpu 10 0 0 90 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, 10.0, false, "stall detected on memory (some.avg10=75.0% > 70.0%)", "cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=75.0% > 70.0% (CRITICAL)"],
            [95, 65, 0, "cpu 20 0 0 180 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, 10.0, false, "state held on memory (some.avg10=65.0%; hysteresis clears at 60.0%)", "cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=65.0% > 40.0% (WARNING)"],
            [95, 60, 0, "cpu 30 0 0 270 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING), memory some.avg10=60.0% > 40.0% (WARNING)"],
            [95, 0, 75, "cpu 40 0 0 360 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, 10.0, false, "stall detected on io (some.avg10=75.0% > 70.0%)", "cpu some.avg10=95.0% > 40.0% (WARNING), io some.avg10=75.0% > 70.0% (CRITICAL)"],
            [95, 0, 65, "cpu 50 0 0 450 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, 10.0, false, "state held on io (some.avg10=65.0%; hysteresis clears at 60.0%)", "cpu some.avg10=95.0% > 40.0% (WARNING), io some.avg10=65.0% > 40.0% (WARNING)"],
            [95, 0, 60, "cpu 60 0 0 540 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING), io some.avg10=60.0% > 40.0% (WARNING)"]],
        "counters that tell nothing relax nothing": [
            [95, 0, 0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 10 0 0 90 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING)"],
            [95, 0, 0, null, "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 10 0 0 90 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING)"],
            [95, 0, 0, "bad\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 10 0 0 90 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING)"],
            [95, 0, 0, "cpu -1 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 10 0 0 90 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING)"],
            [95, 0, 0, "cpu 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"],
            [95, 0, 0, "cpu 10 0 0 90 0 0 0 0 0 0\n", "WARNING", "cpu", 95.0, 10.0, false, null, "cpu some.avg10=95.0% > 40.0% (WARNING)"],
            [95, 0, 0, "cpu 10 0 0 90 0 0 0 0 0 0\n", "CRITICAL", "cpu", 95.0, null, true, "stall detected on cpu (some.avg10=95.0% > 70.0%)", "cpu some.avg10=95.0% > 70.0% (CRITICAL)"]],
        "a busy host alone is fine": [
            [20, 0, 0, "cpu 0 0 0 0 0 0 0 0 0 0\n", "NORMAL", "cpu", 20.0, null, true, null, null],
            [20, 0, 0, "cpu 100 0 0 0 0 0 0 0 0 0\n", "NORMAL", "cpu", 20.0, 100.0, true, null, null]]
    }"#;
    const SHED: &str = "Linux PSI critical pressure ";
    /// By level: the name of the signal, the type of its event and the start of its message.
    #[rustfmt::skip]
    const SAYS: [(&str, (&str, &str, &str)); 3] = [
        (CRITICAL, ("throttling", "psi_throttling", "PSI CRITICAL pressure detected (throttling active): ")),
        (WARNING, ("psi_pressure", "psi_warning", "PSI WARNING elevated pressure detected: ")),
        (NORMAL, ("psi_pressure", "psi_normal", "PSI pressure normalized (recovered from CRITICAL)")),
    ];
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
    fn readings_levels_reasons_and_events_match_the_python() {
        let stall = |avg10, avg60, avg300, total| Stall {
            avg10,
            avg60,
            avg300,
            total,
        };
        for (text, some, full) in [
            (
                "some avg10=2.50 avg60=1.20 avg300=0.80 total=123456",
                stall(2.5, 1.2, 0.8, 123_456),
                None,
            ),
            (
                "some avg10=15.40 avg60=8.20 avg300=2.10 total=987654\n\
                 full avg10=5.10 avg60=2.00 avg300=0.50 total=12345\n",
                stall(15.4, 8.2, 2.1, 987_654),
                Some(stall(5.1, 2.0, 0.5, 12_345)),
            ),
            (
                "some avg60=1\nFULL AVG10=5 total=x avg60\n# c\n\
                 some avg10=2 avg10=z avg300=-1 total=9\nother avg10=9\n",
                stall(2.0, 0.0, -1.0, 9),
                Some(stall(5.0, 0.0, 0.0, 0)),
            ),
        ] {
            let (resource, want) = ("io", (some, full));
            let read = parse(text, resource);
            assert_eq!((read.some, read.full), want, "{text:?}");
            assert_eq!(read.resource, resource);
        }
        for line in [
            "",
            "   \n",
            "# comment line",
            "unknown avg10=10.0 avg60=5.0 avg300=1.0 total=0",
            "total avg10=10.0",
            "some avg10=corrupted avg60=12.5 avg300=NaN_val total=notanint",
            "some avg60=5.0 avg300=2.0 total=1000",
        ] {
            assert_eq!(parse_line(line), None, "{line:?}");
        }

        let runs: Value = serde_json::from_str(RUNS).unwrap();
        for (run, steps) in runs.as_object().unwrap() {
            let host = Host::new(&[]);
            let sampler = host.app.part::<PsiSampler>();
            for (number, step) in steps.as_array().unwrap().iter().enumerate() {
                let at = format!("{run}, step {number}");
                host.set([0, 1, 2].map(|n| step[n].as_f64().unwrap()));
                let stat = host.root.path().join("stat");
                match step[3].as_str() {
                    Some(text) => fs::write(stat, text).unwrap(),
                    None => drop(fs::remove_file(stat)),
                }
                let event = sampler.sample_and_signal();
                let level = step[4].as_str().unwrap();
                let (name, kind, says) = SAYS.into_iter().find(|s| s.0 == level).unwrap().1;
                let critical = level == CRITICAL;
                let told = event.map(|(called, data)| {
                    let event = &data["event"];
                    let seen = json!([called, data["throttled"], data["level"], event["type"]]);
                    assert_eq!(seen, json!([name, critical, level, kind]), "{at}");
                    let cpu = [&event["cpu_busy_pct"], &event["cpu_critical_eligible"]];
                    assert_eq!(cpu, [&step[7], &step[8]], "{at}");
                    if at == "hysteresis, step 0" {
                        assert_eq!(at_fixed_time(event.clone()), FIRST_EVENT);
                    }
                    let over = event["message"].as_str().unwrap().strip_prefix(says);
                    over.expect(&at).to_owned()
                });
                let why = sampler.get_shed_reason();
                let why = why.map(|why| why.strip_prefix(SHED).expect(&at).to_owned());
                let last = lock(&sampler.state).history.back().unwrap().to_json();
                let PsiSample {
                    highest_resource,
                    highest_avg10,
                } = sampler.latest_metrics();
                let (busy, eligible) = (&last["cpu_busy_pct"], &last["cpu_critical_eligible"]);
                let level = sampler.current_level();
                let seen = json!([
                    level,
                    highest_resource,
                    highest_avg10,
                    busy,
                    eligible,
                    why,
                    told
                ]);
                assert_eq!(
                    seen.as_array().unwrap(),
                    &step.as_array().unwrap()[4..],
                    "{at}"
                );
                assert_eq!(sampler.is_critical(), critical, "{at}");
                assert_eq!(over_global_ceiling(&host.app), critical, "{at}");
            }
            if run == "hysteresis" {
                assert_eq!(metrics(&sampler), (LAST_METRICS.to_owned(), HISTORY));
            }
            // A limit itself is not over the limit; no event tells of these samples.
            let last = lock(&sampler.state).history.back().unwrap().triggers_json();
            match run.as_str() {
                "at the warning limit" => assert_eq!(last, json!([]), "{run}"),
                "at the critical limit" => assert_eq!(
                    last,
                    json!([{"resource": "cpu", "metric": "some.avg10", "value": 70.0,
                        "threshold": 40.0, "level": WARNING}]),
                    "{run}"
                ),
                _ => {}
            }
        }
    }

    #[tokio::test]
    async fn settings_decide_whether_it_samples_and_the_task_signals_until_stopped() {
        let host = Host::new(&[]);
        let sampler = host.app.part::<PsiSampler>();
        assert_eq!(metrics(&sampler), (NO_PRESSURE_FILES.to_owned(), 1));
        let (enable, busy) = ("MIOS_PSI_ENABLE", "MIOS_PSI_CPU_BUSY_THRESHOLD_PCT");
        let warning = "MIOS_PSI_WARNING_THRESHOLD";
        let critical = "MIOS_PSI_CRITICAL_THRESHOLD";
        for (key, value, samples) in [
            (enable, "Off", false),
            (enable, "0", false),
            (enable, "yes", true),
            (busy, "0", false),
            (busy, "-1", false),
            (busy, "101", false),
            (busy, "inf", false),
            (busy, "nan", false),
            (busy, "100", true),
            (warning, "0", true),
            (warning, "69.9", true),
            (warning, "70", false),
            (warning, "90", false),
            (warning, "-1", false),
            (warning, "nan", false),
            (warning, "-inf", false),
            (critical, "40", false),
            (critical, "inf", false),
            (critical, "nan", false),
        ] {
            let host = Host::new(&[(key, value)]);
            host.set([95.0; 3]);
            let sampler = host.app.part::<PsiSampler>();
            let row = format!("{key}={value}");
            assert_eq!(sampler.available(), samples, "{row}");
            let worst = sampler.latest_metrics().highest_resource;
            assert_eq!(worst, samples.then_some("cpu"), "{row}");
            assert_eq!(sampler.get_shed_reason().is_some(), samples, "{row}");
            assert_eq!(
                sampler.get_metrics_dict()["triggers"] != json!([]),
                samples,
                "{row}"
            );
        }

        let wrong = [
            ("MIOS_PSI_CLEAR_MARGIN_PCT", "x"),
            ("MIOS_PSI_THROTTLE_STATUS", "503"),
        ];
        for (toml, env, status, why) in [
            (
                "",
                &[][..],
                None,
                "[psi].sample_interval_ms is not set in mios.toml",
            ),
            (
                PSI,
                &wrong,
                Some(503),
                "[psi].clear_margin_pct is not a number",
            ),
        ] {
            let app = App::for_test(toml, env);
            assert_eq!(throttle_status(&app).ok(), status, "{why}");
            assert_eq!(start(&app).await.unwrap_err(), why);
            assert!(!app.part::<PsiSampler>().available(), "{why}");
        }

        let host = Host::new(&[("MIOS_PSI_SAMPLE_INTERVAL_MS", "10")]);
        host.set([95.0, 0.0, 0.0]);
        let sampler = host.app.part::<PsiSampler>();
        let mut client = host.app.part::<AgentEventHub>().register(None);
        start(&host.app).await.unwrap();
        start(&host.app).await.unwrap();
        assert_eq!(lock(&sampler.state).history.len(), 1, "one task");
        host.set([15.0, 0.0, 0.0]);
        // Every sample while throttled is told, then the end of it.
        for (sample, kind, throttled, level) in [
            ("first", "throttling", true, CRITICAL),
            ("held", "throttling", true, CRITICAL),
            ("cleared", "psi_pressure", false, NORMAL),
        ] {
            let message = tokio::time::timeout(Duration::from_secs(5), client.messages.recv());
            let message: Value = serde_json::from_str(&message.await.unwrap().unwrap()).unwrap();
            let (told, data) = (&message["params"]["type"], &message["params"]["data"]);
            assert_eq!(
                json!([
                    told,
                    data["throttled"],
                    data["level"],
                    data["event"]["level"]
                ]),
                json!([kind, throttled, level, level]),
                "{sample}"
            );
        }
        stop(&host.app).await;
        let last = || lock(&sampler.state).history.back().unwrap().at;
        let ended = last();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(last(), ended, "stopped");
        assert_eq!(sampler.latest_metrics().highest_resource, Some("cpu"));
    }
}
