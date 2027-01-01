// AI-hint: Reads the kernel's pressure stall information (CPU, memory, I/O) and decides with hysteresis how loaded this host is: the governor of the agent-pipe and of the log streamer.
// AI-related: usr/lib/mios/agent-pipe/mios_psi.py, src/mios-rs/mios-agent-pipe/src/psi.rs, src/mios-rs/mios-runtime/src/port/mios_log_streamer.rs, usr/share/mios/mios.toml [psi]
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const PRESSURE_DIR: &str = "/proc/pressure"; // kernel ABI, not a setting
pub const RESOURCES: [&str; 3] = ["cpu", "memory", "io"];
pub const NORMAL: &str = "NORMAL";
pub const WARNING: &str = "WARNING";
pub const CRITICAL: &str = "CRITICAL";

/// `round(value, 2)`
fn round2(value: f64) -> f64 {
    format!("{value:.2}").parse().unwrap_or(value)
}

/// Percentages of `some avg10`, but `cpu_busy`, which is the host's CPU use.
#[derive(Clone, Copy)]
pub struct Limits {
    pub interval_s: f64,
    pub warning: f64,
    pub critical: f64,
    pub cpu_busy: f64,
    pub clear: f64,
    pub critical_clear: f64,
}

impl Limits {
    /// `number` returns `[psi].<key>`.
    pub fn read(number: impl Fn(&str) -> Result<f64, String>) -> Result<Limits, String> {
        let interval_s = number("sample_interval_ms")? / 1000.0;
        let warning = number("warning_threshold")?;
        let critical = number("critical_threshold")?;
        let cpu_busy = number("cpu_busy_threshold_pct")?;
        let margin = number("clear_margin_pct")?;
        Ok(Limits {
            interval_s: interval_s.max(0.01),
            warning,
            critical,
            cpu_busy,
            clear: warning - margin,
            critical_clear: critical - margin,
        })
    }

    pub fn none() -> Limits {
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

/// Whether to sample, or why sampling cannot be used. `setting` returns the text of `[psi].<key>`.
pub fn switched_on(
    limits: &Limits,
    setting: impl Fn(&str) -> Result<String, String>,
) -> Result<bool, String> {
    if !(limits.warning >= 0.0 && limits.warning < limits.critical && limits.critical.is_finite()) {
        return Err("[psi] thresholds must be finite with 0 <= warning < critical".into());
    }
    if !(limits.cpu_busy > 0.0 && limits.cpu_busy <= 100.0) {
        return Err("[psi].cpu_busy_threshold_pct must be finite and in (0, 100]".into());
    }
    let text = setting("enable")?.to_lowercase();
    Ok(!matches!(text.as_str(), "false" | "0" | "no" | "off"))
}

/// The share of time (%) stalled over three windows, and the total in microseconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stall {
    pub avg10: f64,
    pub avg60: f64,
    pub avg300: f64,
    pub total: i64,
}

impl Stall {
    pub fn to_json(&self) -> Value {
        json!({
            "avg10": round2(self.avg10),
            "avg60": round2(self.avg60),
            "avg300": round2(self.avg300),
            "total": self.total,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pressure {
    pub resource: &'static str,
    pub some: Stall,
    pub full: Option<Stall>,
}

impl Pressure {
    /// No pressure, for a host without this file.
    pub fn zero(resource: &'static str) -> Pressure {
        Pressure {
            resource,
            some: Stall::default(),
            full: (resource != "cpu").then(Stall::default),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "resource": self.resource,
            "some": self.some.to_json(),
            "full": self.full.as_ref().map(Stall::to_json),
        })
    }
}

/// `some avg10=0.00 avg60=0.00 avg300=0.00 total=0`, or the same for `full`. A field that does not
/// read counts as 0, but without avg10 the line says nothing.
pub fn parse_line(line: &str) -> Option<(String, Stall)> {
    let mut parts = line.split_whitespace();
    let kind = parts.next()?.to_lowercase();
    if kind != "some" && kind != "full" {
        return None;
    }
    let mut stall = Stall::default();
    let mut avg10 = None;
    for (key, value) in parts.filter_map(|part| part.split_once('=')) {
        match key.to_lowercase().as_str() {
            "avg10" => avg10 = value.parse().ok().or(avg10),
            "avg60" => stall.avg60 = value.parse().unwrap_or(stall.avg60),
            "avg300" => stall.avg300 = value.parse().unwrap_or(stall.avg300),
            "total" => stall.total = value.parse().unwrap_or(stall.total),
            _ => {}
        }
    }
    stall.avg10 = avg10?;
    Some((kind, stall))
}

pub fn parse(text: &str, resource: &'static str) -> Pressure {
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
pub struct Trigger {
    pub resource: &'static str,
    pub value: f64,
    pub threshold: f64,
    pub level: &'static str,
}

impl Trigger {
    pub const METRIC: &'static str = "some.avg10";

    pub fn to_json(&self) -> Value {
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
pub struct Sample {
    pub at: f64,
    /// In the order of RESOURCES.
    pub pressures: [Pressure; 3],
    pub level: &'static str,
    pub triggers: Vec<Trigger>,
    pub available: bool,
    pub worst: PsiSample,
    pub cpu_busy_pct: Option<f64>,
    pub cpu_critical_eligible: bool,
}

impl Sample {
    pub fn throttled(&self) -> bool {
        self.level == CRITICAL
    }

    pub fn triggers_json(&self) -> Value {
        self.triggers.iter().map(Trigger::to_json).collect()
    }

    pub fn resources_json(&self) -> Value {
        let rows = self.pressures.iter();
        Value::Object(rows.map(|p| (p.resource.into(), p.to_json())).collect())
    }

    pub fn to_json(&self) -> Value {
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
    pub fn event(&self, previous: &str) -> Value {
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

/// The worst resource of one sample; None when nothing is stalled.
#[derive(Clone, Debug, PartialEq)]
pub struct PsiSample {
    pub highest_resource: Option<&'static str>,
    pub highest_avg10: f64,
}

/// Samples, and holds the level between two samples.
pub struct Governor {
    /// Holds the pressure files, and its parent the `stat` file that goes with them.
    pub dir: PathBuf,
    enabled: bool,
    pub limits: Limits,
    pub level: &'static str,
    /// Samples in a row low enough to clear the level; two clear it.
    low_samples: u8,
    cpu_times: Option<[u128; 8]>,
    cpu_busy_high: bool,
}

impl Governor {
    pub fn new(dir: PathBuf, limits: Limits, enabled: bool) -> Governor {
        Governor {
            dir,
            enabled,
            limits,
            level: NORMAL,
            low_samples: 0,
            cpu_times: None,
            cpu_busy_high: false,
        }
    }

    /// Sampling is enabled and this host has pressure files.
    pub fn available(&self) -> bool {
        self.enabled && RESOURCES.iter().any(|name| self.dir.join(name).is_file())
    }

    fn read(&self, resource: &'static str) -> Pressure {
        let bytes = self.enabled.then(|| fs::read(self.dir.join(resource)));
        match bytes {
            Some(Ok(bytes)) => parse(&String::from_utf8_lossy(&bytes), resource),
            _ => Pressure::zero(resource),
        }
    }

    pub fn sample(&mut self) -> Sample {
        let limits = self.limits;
        let available = self.available();
        let cpu_busy_pct = if available {
            cpu_busy_pct(&self.dir, &mut self.cpu_times)
        } else {
            None
        };
        if let Some(busy) = cpu_busy_pct {
            let margin = limits.critical - limits.critical_clear;
            if busy >= limits.cpu_busy {
                self.cpu_busy_high = true;
            } else if busy <= (limits.cpu_busy - margin).max(0.0) {
                self.cpu_busy_high = false;
            }
        }
        // Tasks held back by a CPU quota stall while the host still has idle cores, so CPU stalls
        // are critical only on a busy host. Without a reading they stay critical.
        let cpu_critical_eligible = cpu_busy_pct.is_none() || self.cpu_busy_high;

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
        } else if self.level != CRITICAL && critical_avg10 > limits.critical {
            CRITICAL
        } else if self.level == NORMAL {
            if worst.highest_avg10 > limits.warning {
                WARNING
            } else {
                NORMAL
            }
        } else if worst.highest_avg10 <= limits.clear {
            if self.low_samples >= 1 {
                NORMAL
            } else {
                low_samples = 1;
                self.level
            }
        } else if critical_avg10 <= limits.critical_clear {
            WARNING
        } else {
            self.level
        };
        self.level = level;
        self.low_samples = low_samples;

        Sample {
            at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |d| d.as_secs_f64()),
            pressures,
            level,
            triggers,
            available,
            worst,
            cpu_busy_pct,
            cpu_critical_eligible,
        }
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
