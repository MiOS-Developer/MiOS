// AI-hint: Restarts failed systemd units after reading their journal, at most three times in 15 minutes, never writing under /usr.
// AI-related: usr/lib/systemd/system/mios-self-heal.service, usr/libexec/mios/ai/self_heal.py
use crate::support::{self, Finished, Json};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("self_heal.py", main)];

const MAX_ATTEMPTS: usize = 3;
const WINDOW: f64 = 900.0;
const JOURNAL_LINES: usize = 100;
const USAGE: &str = "usage: self_heal.py [-h] [--unit UNIT] [--run-once] [--daemon]
                    [--interval INTERVAL] [--status]
                    [--reset-circuit-breaker [RESET_CIRCUIT_BREAKER]]
                    [--log-file LOG_FILE] [--json]";
const HELP: &str = "
MiOS Autonomous Self-Healing Code Remediation Agent

options:
  -h, --help            show this help message and exit
  --unit UNIT           Process and remediate specific failed systemd unit
  --run-once            Scan and remediate all failed units once
  --daemon              Run continuously in background monitor mode
  --interval INTERVAL   Daemon poll interval in seconds
  --status              Show circuit breaker and quarantine status
  --reset-circuit-breaker [RESET_CIRCUIT_BREAKER]
                        Reset circuit breaker for unit or all
  --log-file LOG_FILE   Custom RCA log file path
  --json                Format output as JSON";

type Run = fn(&[&str], Option<&[u8]>, Option<Duration>) -> std::io::Result<Finished>;

fn log(level: &str, message: &str) {
    let at = chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f");
    // The daemon outlives a closed stderr.
    let _ = writeln!(std::io::stderr(), "{at} [{level}] {message}");
}

fn now() -> f64 {
    chrono::Utc::now().timestamp_micros() as f64 / 1e6
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

/// Restart attempts per unit. A successful start still counts: it may fail again at once.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Breaker {
    attempts: BTreeMap<String, Vec<f64>>,
    quarantined: BTreeMap<String, f64>,
    #[serde(skip)]
    file: PathBuf,
}

impl Breaker {
    fn load(file: PathBuf) -> Self {
        let loaded = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        };
        let breaker = loaded.unwrap_or_else(|e| {
            log(
                "WARNING",
                &format!("Failed to load circuit breaker state: {e}"),
            );
            Self::default()
        });
        Self { file, ..breaker }
    }

    fn save(&self) {
        if self.file.as_os_str().is_empty() {
            return;
        }
        let write = || -> support::Outcome<()> {
            fs::create_dir_all(self.file.parent().unwrap_or(Path::new("")))?;
            Ok(fs::write(&self.file, serde_json::to_string_pretty(self)?)?)
        };
        if let Err(e) = write() {
            log(
                "WARNING",
                &format!("Failed to save circuit breaker state: {e}"),
            );
        }
    }

    /// How many attempts are still inside the window.
    fn recent(&mut self, unit: &str, now: f64) -> usize {
        let Some(times) = self.attempts.get_mut(unit) else {
            return 0;
        };
        times.retain(|t| *t >= now - WINDOW);
        let count = times.len();
        if count == 0 {
            self.attempts.remove(unit);
        }
        count
    }

    fn is_quarantined(&mut self, unit: &str, now: f64) -> bool {
        let held = |since: &f64| now - since < WINDOW * 2.0;
        let quarantined = self.quarantined.get(unit).is_some_and(held);
        if !quarantined {
            self.quarantined.remove(unit);
        }
        quarantined
    }

    /// False, with the unit quarantined, once its attempts are spent. Asking again does not extend a quarantine.
    fn admit(&mut self, unit: &str, now: f64) -> bool {
        if self.is_quarantined(unit, now) {
            return false;
        }
        if self.recent(unit, now) < MAX_ATTEMPTS {
            return true;
        }
        self.quarantined.insert(unit.into(), now);
        self.save();
        false
    }

    fn record(&mut self, unit: &str, success: bool, now: f64) {
        self.recent(unit, now);
        let times = self.attempts.entry(unit.into()).or_default();
        times.push(now);
        if !success && times.len() >= MAX_ATTEMPTS {
            self.quarantined.insert(unit.into(), now);
        }
        self.save();
    }

    fn reset(&mut self, unit: Option<&str>) {
        self.attempts
            .retain(|name, _| unit.is_some_and(|u| u != name));
        self.quarantined
            .retain(|name, _| unit.is_some_and(|u| u != name));
        self.save();
    }

    fn status(&mut self, unit: Option<&str>, now: f64) -> Json {
        let mut rows = match unit {
            Some(unit) => vec![
                ("unit_name", text(unit)),
                ("quarantined", Json::Bool(self.is_quarantined(unit, now))),
                ("recent_attempts", Json::Int(self.recent(unit, now) as i64)),
            ],
            None => {
                let held = self.quarantined.iter();
                let held = held.map(|(unit, since)| (unit.as_str(), Json::Float(*since)));
                let tried = self.attempts.iter();
                let tried = tried.map(|(unit, t)| (unit.as_str(), Json::Int(t.len() as i64)));
                vec![
                    ("quarantined_units", dict(held.collect())),
                    ("active_attempts", dict(tried.collect())),
                ]
            }
        };
        rows.push(("max_attempts", Json::Int(MAX_ATTEMPTS as i64)));
        rows.push(("window_seconds", Json::Float(WINDOW)));
        dict(rows)
    }
}

/// Whether a repair may touch `path`: never /usr, only /etc, /var, /run or a temporary directory.
fn is_path_safe(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let mut path = path.trim();
    if let Some((colon, ':')) = path.char_indices().nth(1) {
        path = &path[colon + 1..];
    }
    if path.split('/').find(|part| !part.is_empty()) == Some("usr") {
        return false;
    }
    let path = format!("{}{path}", if path.starts_with('/') { "" } else { "/" });
    let lower = path.to_lowercase();
    ["/etc/", "/var/", "/run/"].iter().any(|p| path.contains(p))
        || ["temp", "tmp", "appdata"].iter().any(|p| lower.contains(p))
}

struct Diagnosis {
    failure: &'static str,
    cause: String,
    target: Option<String>,
    action: &'static str,
}

fn diagnose(logs: &str) -> Diagnosis {
    let find = |pattern: &str| {
        let found = Regex::new(pattern).ok()?.captures(logs)?;
        Some(found.get(1)?.as_str().to_owned())
    };
    let lower = logs.to_lowercase();
    let any = |text: &str, words: &[&str]| words.iter().any(|word| text.contains(word));
    let found = |failure, cause, target, action| Diagnosis {
        failure,
        cause,
        target,
        action,
    };

    if any(
        logs,
        &[
            "Read-only file system",
            "Permission denied",
            "cannot modify",
        ],
    ) {
        if let Some(path) = find(r"(/usr/[\w./-]+)") {
            return found(
                "IMMUTABLE_PATH_TARGET",
                format!("Unit attempted unauthorized modification of immutable path: {path}"),
                Some(path),
                "quarantine",
            );
        }
    }
    let missing =
        find(r"(?i)(?:No such file or directory|directory does not exist)[^\n:]*?[:\s]+([^\n\r]+)")
            .or_else(|| find(r"(?i)failed to open [^\n]*?([^\n:]+): No such file"))
            .or_else(|| find(r"(/var/[\w./-]+)"));
    if let Some(path) = missing {
        let path = path.trim().trim_matches(['\'', '"']);
        if any(&path.to_lowercase(), &["var", "data", "store"]) {
            return found(
                "MISSING_VAR_DIRECTORY",
                format!("Required state directory or path missing: {path}"),
                Some(path.into()),
                "create_var_dir",
            );
        }
    }
    if any(
        &lower,
        &[
            "syntax error",
            "failed to parse",
            "invalid key",
            "error parsing",
        ],
    ) {
        if let Some(path) = find(r"(/etc/[\w./-]+\.(?:toml|yaml|yml|json|conf|ini|env))") {
            return found(
                "CONFIG_SYNTAX_ERROR",
                format!("Syntax or parsing error in configuration file: {path}"),
                Some(path),
                "patch_config",
            );
        }
    }
    if any(logs, &["Address already in use", "EADDRINUSE"]) {
        let port = find(r":(\d{2,5})\b").unwrap_or_else(|| "unknown".into());
        return found(
            "PORT_CONFLICT",
            format!("Port collision detected on port {port}"),
            None,
            "restart_with_backoff",
        );
    }
    if logs.contains("Connection refused") || any(&lower, &["timed out", "temporarily unavailable"])
    {
        return found(
            "TRANSIENT_TIMEOUT",
            "Transient upstream dependency or socket timeout.".into(),
            None,
            "restart",
        );
    }
    found(
        "PROCESS_NONZERO_EXIT",
        "Process exited with non-zero status 1.".into(),
        None,
        "restart",
    )
}

/// Which failure of a unit was seen: when its state last changed, and its invocation.
type Generation = (String, Option<String>);

enum Stop {
    /// The failure is not one to repair, or no longer current.
    Skip(String),
    Fail(String),
}

struct Report {
    unit: String,
    action: &'static str,
    success: bool,
    quarantined: bool,
    message: String,
    timestamp: f64,
}

impl Report {
    fn skip(&mut self, why: String) {
        self.action = "skip";
        self.message = why;
    }

    fn json(&self) -> Json {
        let mut rows = vec![
            ("unit_name", text(&self.unit)),
            ("action", text(self.action)),
            ("success", Json::Bool(self.success)),
            ("quarantined", Json::Bool(self.quarantined)),
            ("message", text(&self.message)),
            ("timestamp", Json::Float(self.timestamp)),
        ];
        if self.action == "skip" {
            rows.push(("skipped", Json::Bool(true)));
        }
        dict(rows)
    }
}

struct Healer {
    breaker: Breaker,
    log_file: PathBuf,
    run: Run,
}

impl Healer {
    fn call(&self, argv: &[&str], seconds: u64, check: bool) -> Result<String, String> {
        let done = (self.run)(argv, None, Some(Duration::from_secs(seconds)))
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        if done.timed_out {
            return Err(format!(
                "'{}' timed out after {seconds} seconds",
                argv.join(" ")
            ));
        }
        if check && done.code != 0 {
            return Err(format!(
                "'{}' returned exit status {}",
                argv.join(" "),
                done.code
            ));
        }
        Ok(String::from_utf8_lossy(&done.stdout).into_owned())
    }

    /// An instance of an Accept=yes socket serves one connection and cannot be started by hand.
    fn is_accept_instance(&self, unit: &str) -> bool {
        let Some((prefix, _)) = unit.split_once('@') else {
            return false;
        };
        if prefix.is_empty() || !unit.ends_with(".service") || unit.ends_with("@.service") {
            return false;
        }
        let socket = format!("{prefix}.socket");
        let accept = "--property=Accept";
        let show = ["systemctl", "show", "--no-pager", accept, "--", &socket];
        self.call(&show, 10, true)
            .is_ok_and(|shown| shown.lines().any(|line| line.trim() == "Accept=yes"))
    }

    fn failed_state(&self, unit: &str) -> Result<Generation, Stop> {
        let skip = |why: &str| Err(Stop::Skip(format!("Skipping '{unit}': {why}")));
        if self.is_accept_instance(unit) {
            return skip("per-connection Accept=yes socket instance cannot be started directly.");
        }
        let wanted = "--property=LoadState,ActiveState,SubState,InvocationID,StateChangeTimestampMonotonic,Job,Transient";
        let show = ["systemctl", "show", "--no-pager", wanted, "--", unit];
        let shown = self.call(&show, 10, true).map_err(Stop::Fail)?;
        let state: HashMap<_, _> = shown.lines().filter_map(|l| l.split_once('=')).collect();
        let is = |key, value| state.get(key) == Some(&value);
        // Transient units belong to whoever launched them, with their own limits.
        if !is("Transient", "no") {
            return skip("unit is transient or persistence is unverified.");
        }
        let changed = state
            .get("StateChangeTimestampMonotonic")
            .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()));
        match changed {
            Some(changed)
                if is("LoadState", "loaded")
                    && is("ActiveState", "failed")
                    && state.get("Job").is_none_or(|job| job.is_empty()) =>
            {
                let invocation = state.get("InvocationID").map(|id| id.to_string());
                Ok((changed.to_string(), invocation))
            }
            _ => skip("unit is not an idle, verified failed unit."),
        }
    }

    fn still_failed(&self, unit: &str, seen: &Option<Generation>) -> Result<(), Stop> {
        if Some(self.failed_state(unit)?) == *seen {
            return Ok(());
        }
        Err(Stop::Skip(format!(
            "Skipping '{unit}': failure changed since observation."
        )))
    }

    fn harvest(&self, unit: &str) -> String {
        let count = JOURNAL_LINES.to_string();
        let mut read = vec!["journalctl", "-u", unit, "-n", &count];
        read.extend(["--no-pager", "-o", "short-iso"]);
        let journal = self.call(&read, 10, false).unwrap_or_default();
        let lines: Vec<_> = journal
            .split(['\n', '\r'])
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        lines[lines.len().saturating_sub(JOURNAL_LINES)..].join("\n")
    }

    fn repair(
        &self,
        unit: &str,
        found: &Diagnosis,
        seen: &Option<Generation>,
    ) -> Result<String, Stop> {
        let mut message = format!("Completed start job for '{unit}'.");
        if let ("create_var_dir", Some(path)) = (found.action, &found.target) {
            let lower = path.replace('\\', "/").to_lowercase();
            if ["/var", "/tmp", "/run", "temp"]
                .iter()
                .any(|p| lower.contains(p))
            {
                fs::create_dir_all(path).map_err(|e| Stop::Fail(format!("{path}: {e}")))?;
            }
            message = format!("Created state directory and completed start job for '{unit}'.");
        }
        self.still_failed(unit, seen)?;
        // `start` does nothing if someone else started the unit since the check, and
        // --job-mode=fail never cancels a stop or start already queued.
        let start = ["systemctl", "--job-mode=fail", "start", "--", unit];
        self.call(&start, 15, true).map_err(Stop::Fail)?;
        Ok(message)
    }

    /// Err when the diagnosis points at a protected path.
    fn process_unit(&mut self, unit: &str) -> Result<Report, String> {
        // Taken before the journal read, which can be slow enough for the unit to recover.
        let seen = self.failed_state(unit).ok();
        let logs = seen.as_ref().map(|_| self.harvest(unit));
        let found = diagnose(&logs.unwrap_or_default());
        let mut report = Report {
            unit: unit.into(),
            action: found.action,
            success: false,
            quarantined: false,
            message: String::new(),
            timestamp: now(),
        };
        let mut refused = false;
        match self.still_failed(unit, &seen) {
            Err(Stop::Skip(why)) => report.skip(why),
            Err(Stop::Fail(e)) => report.message = format!("Cannot verify failure state: {e}"),
            Ok(()) if !self.breaker.admit(unit, now()) => {
                report.quarantined = true;
                report.message = format!("Circuit breaker tripped for '{unit}'. Exceeded max restarts within window. Quarantined.");
            }
            Ok(()) => match found.target.as_ref().filter(|path| !is_path_safe(path)) {
                Some(path) => {
                    refused = true;
                    report.message = format!("Remediation aborted: target '{path}' violates immutability rules (/usr protected).");
                    self.breaker.record(unit, false, now());
                }
                None => match self.repair(unit, &found, &seen) {
                    Ok(message) => {
                        report.success = true;
                        report.message = message;
                        self.breaker.record(unit, true, now());
                    }
                    Err(Stop::Skip(why)) => report.skip(why),
                    Err(Stop::Fail(e)) => {
                        report.message = format!("Remediation failed: {e}");
                        self.breaker.record(unit, false, now());
                        log("ERROR", &format!("Remediation execution error: {e}"));
                    }
                },
            },
        }
        self.log_rca(&found, &report);
        if refused {
            return Err(report.message);
        }
        Ok(report)
    }

    fn log_rca(&self, found: &Diagnosis, report: &Report) {
        let at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let record = dict(vec![
            ("timestamp", Json::Str(at)),
            ("unit_name", text(&report.unit)),
            ("failure_type", text(found.failure)),
            ("root_cause", text(&found.cause)),
            ("action_taken", text(report.action)),
            ("success", Json::Bool(report.success)),
            ("quarantined", Json::Bool(report.quarantined)),
            ("message", text(&report.message)),
        ]);
        let write = || -> std::io::Result<()> {
            fs::create_dir_all(self.log_file.parent().unwrap_or(Path::new("")))?;
            let mut options = fs::OpenOptions::new();
            let mut file = options.append(true).create(true).open(&self.log_file)?;
            file.write_all((record.dumps(false, true) + "\n").as_bytes())
        };
        if let Err(e) = write() {
            log("WARNING", &format!("Failed to write self-heal log: {e}"));
        }
    }

    /// Repair every failed unit; one that points at a protected path ends the pass.
    fn run_once(&mut self) -> Result<Vec<Json>, String> {
        let list = ["systemctl", "--failed", "--plain", "--no-legend"];
        let failed = self.call(&list, 10, false).unwrap_or_default();
        failed
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|unit| {
                [".service", ".timer", ".socket"]
                    .iter()
                    .any(|kind| unit.ends_with(kind))
            })
            .map(|unit| Ok(self.process_unit(unit)?.json()))
            .collect()
    }
}

#[derive(Default)]
struct Args {
    unit: Option<String>,
    daemon: bool,
    interval: Duration,
    status: bool,
    reset: Option<String>,
    log_file: Option<String>,
    json: bool,
    help: bool,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut parsed = Args {
        interval: Duration::from_secs(30),
        ..Args::default()
    };
    let mut unknown = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        let (name, attached) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        if [
            "--unit",
            "--interval",
            "--log-file",
            "--reset-circuit-breaker",
        ]
        .contains(&name)
        {
            let value = attached.or_else(|| args.next_if(|next| !next.starts_with('-')).cloned());
            let needed = || {
                value
                    .clone()
                    .ok_or(format!("argument {name}: expected one argument"))
            };
            match name {
                "--unit" => parsed.unit = Some(needed()?),
                "--log-file" => parsed.log_file = Some(needed()?),
                "--interval" => {
                    let given = needed()?;
                    let seconds = given.trim().parse().ok();
                    parsed.interval = seconds
                        .and_then(|s| Duration::try_from_secs_f64(s).ok())
                        .ok_or(format!(
                            "argument --interval: invalid float value: '{given}'"
                        ))?;
                }
                _ => parsed.reset = Some(value.unwrap_or_else(|| "ALL".into())),
            }
            continue;
        }
        match arg.as_str() {
            "--daemon" => parsed.daemon = true,
            "--status" => parsed.status = true,
            "--json" => parsed.json = true,
            "--run-once" => {}
            "-h" | "--help" => {
                parsed.help = true;
                break;
            }
            other => unknown.push(other),
        }
    }
    if !parsed.help && !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    parsed.unit = parsed.unit.filter(|unit| !unit.is_empty());
    parsed.reset = parsed.reset.filter(|unit| !unit.is_empty());
    Ok(parsed)
}

fn main(args: &[String]) -> i32 {
    let args = match parse(args) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("{USAGE}\nself_heal.py: error: {e}");
            return 2;
        }
    };
    // Only once the work is done: a closed pipe must not end a repair before it is recorded.
    let say = |line: String| {
        support::quiet_pipe();
        println!("{line}");
    };
    if args.help {
        say(format!("{USAGE}\n{HELP}"));
        return 0;
    }
    let state = std::env::var_os("MIOS_SELF_HEAL_STATE")
        .unwrap_or_else(|| "/var/lib/mios/self-heal/circuit.json".into());
    let mut healer = Healer {
        breaker: Breaker::load(state.into()),
        log_file: args
            .log_file
            .or_else(|| std::env::var("MIOS_SELF_HEAL_LOG").ok())
            .filter(|path| !path.is_empty())
            .unwrap_or_else(|| "/var/log/mios/self-heal.log".into())
            .into(),
        run: support::run,
    };
    let unit = args.unit.as_deref();
    let failed = |e: String| {
        log("ERROR", &e);
        1
    };

    if args.status {
        let status = healer.breaker.status(unit, now()).pretty(2, false, true);
        let title = if args.json {
            ""
        } else {
            "Circuit Breaker Status:\n"
        };
        say(format!("{title}{status}"));
        return 0;
    }
    if let Some(target) = args.reset {
        healer.breaker.reset((target != "ALL").then_some(&target));
        say(format!("Reset circuit breaker for: {target}"));
        return 0;
    }
    if let Some(unit) = unit {
        return match healer.process_unit(unit) {
            Ok(report) => {
                if args.json {
                    say(report.json().pretty(2, false, true));
                } else {
                    say(format!("Remediation result for {unit}: {}", report.message));
                }
                i32::from(!report.success)
            }
            Err(e) => failed(e),
        };
    }
    if args.daemon {
        let seconds = args.interval.as_secs_f64();
        log(
            "INFO",
            &format!("Starting Self-Healing daemon (poll interval: {seconds:.1}s)"),
        );
        loop {
            if let Err(e) = healer.run_once() {
                log("ERROR", &format!("Error during self-heal scan cycle: {e}"));
            }
            std::thread::sleep(args.interval);
        }
    }
    match healer.run_once() {
        Ok(results) => {
            if args.json {
                say(Json::List(results).pretty(2, false, true));
            } else {
                say(format!(
                    "Scanned failed units. Processed {} units.",
                    results.len()
                ));
            }
            0
        }
        Err(e) => failed(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn diagnoses_match_the_captured_ones() {
        for (logs, failure, cause, target, action) in [
            (
                "FATAL: data directory does not exist: /var/lib/pg/data\nexit 1",
                "MISSING_VAR_DIRECTORY",
                "Required state directory or path missing: /var/lib/pg/data",
                "/var/lib/pg/data",
                "create_var_dir",
            ),
            (
                "open: No such file or directory: '/var/a b' ",
                "MISSING_VAR_DIRECTORY",
                "Required state directory or path missing: /var/a b",
                "/var/a b",
                "create_var_dir",
            ),
            (
                "failed to open the store /var/s/x: No such file",
                "MISSING_VAR_DIRECTORY",
                "Required state directory or path missing: the store /var/s/x",
                "the store /var/s/x",
                "create_var_dir",
            ),
            (
                "x: No such file or directory\nnext var line: y",
                "MISSING_VAR_DIRECTORY",
                "Required state directory or path missing: next var line: y",
                "next var line: y",
                "create_var_dir",
            ),
            (
                "No such file or directory: /opt/x\nbind :8642 Address already in use",
                "PORT_CONFLICT",
                "Port collision detected on port 8642",
                "",
                "restart_with_backoff",
            ),
            (
                "Failed to parse /etc/mios/g.toml: syntax error",
                "CONFIG_SYNTAX_ERROR",
                "Syntax or parsing error in configuration file: /etc/mios/g.toml",
                "/etc/mios/g.toml",
                "patch_config",
            ),
            (
                "/var/lib/x is odd",
                "MISSING_VAR_DIRECTORY",
                "Required state directory or path missing: /var/lib/x",
                "/var/lib/x",
                "create_var_dir",
            ),
            (
                "EADDRINUSE",
                "PORT_CONFLICT",
                "Port collision detected on port unknown",
                "",
                "restart_with_backoff",
            ),
            (
                "read TIMED OUT",
                "TRANSIENT_TIMEOUT",
                "Transient upstream dependency or socket timeout.",
                "",
                "restart",
            ),
            (
                "/usr/bin/x: Permission denied /var/x",
                "IMMUTABLE_PATH_TARGET",
                "Unit attempted unauthorized modification of immutable path: /usr/bin/x",
                "/usr/bin/x",
                "quarantine",
            ),
            (
                "invalid key",
                "PROCESS_NONZERO_EXIT",
                "Process exited with non-zero status 1.",
                "",
                "restart",
            ),
            (
                "\u{1b}[31mFATAL: /var/lib/m directory does not exist\u{1b}[0m",
                "MISSING_VAR_DIRECTORY",
                "Required state directory or path missing: /var/lib/m",
                "/var/lib/m",
                "create_var_dir",
            ),
            (
                &format!(
                    "\0{} /etc/mios/config.toml syntax error",
                    "A".repeat(50_000)
                ),
                "CONFIG_SYNTAX_ERROR",
                "Syntax or parsing error in configuration file: /etc/mios/config.toml",
                "/etc/mios/config.toml",
                "patch_config",
            ),
            (
                "",
                "PROCESS_NONZERO_EXIT",
                "Process exited with non-zero status 1.",
                "",
                "restart",
            ),
        ] {
            let found = diagnose(logs);
            let target = Some(target.to_owned()).filter(|t| !t.is_empty());
            assert_eq!(
                (
                    found.failure,
                    found.cause.as_str(),
                    found.target,
                    found.action
                ),
                (failure, cause, target, action),
                "{logs}"
            );
        }
    }

    #[derive(Default)]
    struct Stub {
        /// How each `systemctl show` in turn differs from a repairable failure; the last one repeats.
        /// "Job=5" replaces that line, and "Job" leaves it out.
        shows: Vec<&'static str>,
        journal: String,
        calls: Vec<String>,
    }

    thread_local! {
        static STUB: RefCell<Stub> = RefCell::default();
    }

    fn stub(argv: &[&str], _: Option<&[u8]>, _: Option<Duration>) -> std::io::Result<Finished> {
        let stdout = STUB.with_borrow_mut(|stub| {
            stub.calls.push(argv.join(" "));
            match argv {
                ["systemctl", "--failed", ..] => "usr.service x\nb.mount x\nc.timer x\n".into(),
                ["systemctl", "show", _, "--property=Accept", ..] => "Accept=yes\n".into(),
                ["systemctl", "show", ..] => {
                    let change = match stub.shows.len() {
                        0 => "",
                        1 => stub.shows[0],
                        _ => stub.shows.remove(0),
                    };
                    let key = change.split('=').next().unwrap_or_default();
                    "LoadState=loaded\nActiveState=failed\nInvocationID=old\nStateChangeTimestampMonotonic=9\nJob=\nTransient=no"
                        .lines()
                        .filter(|line| line.split('=').next() != Some(key))
                        .chain([change].into_iter().filter(|line| line.contains('=')))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
                ["journalctl", "-u", "usr.service", ..] => {
                    "cp: /usr/bin/x: Read-only file system".into()
                }
                ["journalctl", ..] => stub.journal.clone(),
                _ => String::new(),
            }
        });
        let unit = argv[argv.len() - 1];
        let starting = argv.contains(&"start");
        if starting && unit == "missing.service" {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(Finished {
            code: i32::from(starting && unit == "broken.service"),
            stdout: stdout.into_bytes(),
            stderr: vec![],
            timed_out: starting && unit == "slow.service" || unit == "unreadable.service",
        })
    }

    fn healer(dir: &Path) -> Healer {
        STUB.set(Stub::default());
        Healer {
            breaker: Breaker::load(dir.join("state/circuit.json")),
            log_file: dir.join("log/heal.log"),
            run: stub,
        }
    }

    fn calls(word: &str) -> Vec<String> {
        STUB.with_borrow(|stub| {
            let calls = stub.calls.iter().filter(|call| call.contains(word));
            calls.cloned().collect()
        })
    }

    fn starts() -> usize {
        calls(" start ").len()
    }

    /// One log per recommended action; the first names a missing directory.
    fn journals(missing: &Path) -> [String; 4] {
        [
            format!("No such file or directory: {}", missing.display()),
            "exit 1".into(),
            "bind :8642 Address already in use".into(),
            "Failed to parse /etc/mios/g.toml".into(),
        ]
    }

    #[test]
    fn every_kind_of_failure_is_started_once_and_logged() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("var/lib/store");
        for journal in journals(&missing) {
            let mut healer = healer(dir.path());
            healer.breaker.reset(None);
            STUB.with_borrow_mut(|stub| stub.journal = journal);
            assert!(healer.process_unit("a.service").unwrap().success);
            assert_eq!(
                calls(" start "),
                ["systemctl --job-mode=fail start -- a.service"]
            );
            assert_eq!(healer.breaker.attempts["a.service"].len(), 1);
        }
        assert!(missing.is_dir());
        let log = fs::read_to_string(dir.path().join("log/heal.log")).unwrap();
        let first: serde_json::Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
        assert_eq!(first["unit_name"], "a.service");
        assert_eq!(first["failure_type"], "MISSING_VAR_DIRECTORY");
        assert_eq!(first["success"], true);
    }

    #[test]
    fn a_start_that_fails_is_reported_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let mut healer = healer(dir.path());
        for unit in ["broken.service", "slow.service", "missing.service"] {
            let report = healer.process_unit(unit).unwrap();
            assert!(!report.success, "{unit}");
            assert!(report.message.starts_with("Remediation failed: "), "{unit}");
            assert_eq!(healer.breaker.attempts[unit].len(), 1, "{unit}");
        }
        assert_eq!(starts(), 3);
    }

    #[test]
    fn a_unit_whose_state_cannot_be_read_is_not_started_or_counted() {
        let dir = tempfile::tempdir().unwrap();
        let mut healer = healer(dir.path());
        let report = healer.process_unit("unreadable.service").unwrap();
        assert!(!report.success);
        assert!(report.message.starts_with("Cannot verify failure state: "));
        assert_eq!((starts(), healer.breaker.attempts.len()), (0, 0));
    }

    #[test]
    fn attempts_and_quarantine_are_counted_per_unit_and_expire() {
        let mut breaker = Breaker::default();
        for success in [true, false] {
            breaker.reset(None);
            for at in [100.0, 200.0, 300.0] {
                assert!(breaker.admit("a.service", at));
                breaker.record("a.service", success, at);
            }
            assert_eq!(breaker.is_quarantined("a.service", 300.0), !success);
            if success {
                assert_eq!(breaker.recent("a.service", 1000.0), 3);
                assert_eq!(breaker.recent("a.service", 1001.0), 2);
                assert!(breaker.admit("a.service", 1001.0));
                assert_eq!(breaker.recent("a.service", 1201.0), 0);
                assert!(!breaker.attempts.contains_key("a.service"));
            } else {
                for i in 0..97 {
                    assert!(!breaker.admit("a.service", 300.0 + f64::from(i) / 1000.0));
                }
            }
        }

        breaker.reset(None);
        for (unit, failures) in [("one", 1), ("two", 2), ("three", 3)] {
            for _ in 0..failures {
                breaker.record(unit, false, 50.0);
            }
        }
        assert!(!breaker.admit("three", 50.0));
        for unit in ["one", "two", "none"] {
            assert!(!breaker.is_quarantined(unit, 50.0) && breaker.admit(unit, 50.0));
        }
        assert_eq!(
            breaker.status(Some("two"), 951.0).dumps(false, true),
            "{\"unit_name\": \"two\", \"quarantined\": false, \"recent_attempts\": 0, \"max_attempts\": 3, \"window_seconds\": 900.0}"
        );
    }

    #[test]
    fn a_reset_restores_the_budget_of_that_unit_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state/circuit.json");
        let mut breaker = Breaker::load(file.clone());
        for unit in ["a.service", "b.service"] {
            for at in [100.0, 200.0, 300.0] {
                breaker.record(unit, false, at);
            }
        }
        let mut breaker = Breaker::load(file.clone());
        assert!(!breaker.admit("a.service", 301.0));
        breaker.reset(Some("a.service"));
        let mut breaker = Breaker::load(file);
        assert!(breaker.admit("a.service", 301.0));
        assert!(!breaker.admit("b.service", 301.0));
        breaker.reset(None);
        assert!(breaker.admit("b.service", 301.0));
    }

    #[test]
    fn starts_stop_at_three_and_the_budget_survives_a_reload() {
        for unit in ["good.service", "broken.service"] {
            let dir = tempfile::tempdir().unwrap();
            let mut healer = healer(dir.path());
            for _ in 0..3 {
                let report = healer.process_unit(unit).unwrap();
                assert_eq!(report.success, unit == "good.service");
            }
            healer.breaker = Breaker::load(dir.path().join("state/circuit.json"));
            assert!(healer.process_unit(unit).unwrap().quarantined);
            let since = healer.breaker.quarantined[unit];
            assert!(healer.process_unit(unit).unwrap().quarantined);
            assert_eq!(healer.breaker.quarantined[unit], since);
            assert_eq!(starts(), 3);
            assert!(!healer.breaker.is_quarantined(unit, since + 1800.0));
            assert!(healer.breaker.admit(unit, since + 1800.0));
        }
    }

    #[test]
    fn a_failure_that_moved_on_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut healer = healer(dir.path());
        for journal in journals(&dir.path().join("var")) {
            for (change, why) in [
                ("InvocationID=new", "failure changed since observation."),
                (
                    "StateChangeTimestampMonotonic=200",
                    "failure changed since observation.",
                ),
                (
                    "ActiveState=active",
                    "unit is not an idle, verified failed unit.",
                ),
            ] {
                // Changed while the journal was read, then between the check and the start.
                for shows in [vec!["", change], vec!["", "", change]] {
                    STUB.with_borrow_mut(|stub| {
                        stub.shows = shows;
                        stub.journal = journal.clone();
                    });
                    let report = healer.process_unit("a.service").unwrap();
                    assert_eq!(report.action, "skip");
                    assert_eq!(report.message, format!("Skipping 'a.service': {why}"));
                }
            }
        }
        assert_eq!((starts(), healer.breaker.attempts.len()), (0, 0));
    }

    #[test]
    fn only_an_idle_persistent_failed_unit_is_started() {
        let dir = tempfile::tempdir().unwrap();
        let mut healer = healer(dir.path());
        for change in [
            "Transient=yes",
            "Transient=",
            "Transient",
            "LoadState=not-found",
            "ActiveState=active",
            "ActiveState=activating",
            "ActiveState=deactivating",
            "ActiveState=inactive",
            "ActiveState=reloading",
            "Job=5",
            "StateChangeTimestampMonotonic=",
            "StateChangeTimestampMonotonic=9x",
            "StateChangeTimestampMonotonic",
        ] {
            STUB.with_borrow_mut(|stub| stub.shows = vec![change]);
            let report = healer.process_unit("a.service").unwrap();
            assert_eq!(report.action, "skip", "{change}");
        }
        STUB.with_borrow_mut(|stub| stub.shows.clear());
        // The stub's sockets are all Accept=yes.
        let instance = "rdp@1-28695-21372_52793-0.service";
        assert_eq!(healer.process_unit(instance).unwrap().action, "skip");
        assert_eq!((starts(), healer.breaker.attempts.len()), (0, 0));
        assert_eq!(calls("journalctl").len(), 0);
        assert!(healer.process_unit("a.service").unwrap().success);
    }

    #[test]
    fn a_protected_path_ends_the_pass_and_is_logged() {
        let dir = tempfile::tempdir().unwrap();
        let mut healer = healer(dir.path());
        let message = "Remediation aborted: target '/usr/bin/x' violates immutability rules (/usr protected).";
        for _ in 0..3 {
            assert_eq!(healer.run_once().unwrap_err(), message);
        }
        STUB.with_borrow_mut(|stub| stub.journal = "directory does not exist: /usr/data".into());
        assert!(healer.process_unit("a.service").is_err());
        STUB.with_borrow_mut(|stub| stub.journal.clear());
        assert_eq!(starts(), 0);
        // Quarantined now, so the pass reaches the timer behind it.
        assert_eq!((healer.run_once().unwrap().len(), starts()), (2, 1));
        let log = fs::read_to_string(&healer.log_file).unwrap();
        let (at, rest) = log.lines().next().unwrap().split_at(38);
        assert!(at.starts_with("{\"timestamp\": \"20") && at.ends_with("Z\", "));
        assert_eq!(rest, format!("\"unit_name\": \"usr.service\", \"failure_type\": \"IMMUTABLE_PATH_TARGET\", \"root_cause\": \"Unit attempted unauthorized modification of immutable path: /usr/bin/x\", \"action_taken\": \"quarantine\", \"success\": false, \"quarantined\": false, \"message\": \"{message}\"}}"));
    }

    #[test]
    fn only_configuration_state_and_temporary_paths_are_safe() {
        for path in [
            "/usr",
            "/usr/",
            "usr",
            "/usr/share/mios/profile.toml",
            "usr/lib/x",
            "//usr/etc/x",
            "\\usr\\bin",
            "C:\\usr\\bin",
            "D:/usr/share/doc/mios",
            "/srv/data",
            "",
            "é",
        ] {
            assert!(!is_path_safe(path), "{path}");
        }
        for path in [
            "/etc/mios/a.toml",
            "var/lib/x",
            "/var/log/mios/self-heal.log",
            "/run/x",
            "/tmp/x",
            "/tmp/usr/x",
            "C:\\Users\\AppData\\x",
        ] {
            assert!(is_path_safe(path), "{path}");
        }
    }
}
