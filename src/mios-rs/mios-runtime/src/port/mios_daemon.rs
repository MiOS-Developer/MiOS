// AI-hint: The MiOS micro-model daemon: follows the journal, judges refusals, fires cron gates, verifies launches, collects nudges, indexes directories and serves the daemon-agent /v1 endpoint, publishing one state.json.
// AI-related: usr/lib/systemd/system/mios-daemon.service, /etc/mios/daemon/cron.toml, usr/share/mios/mios.toml, usr/libexec/mios/mios-db, usr/share/mios/owui/pipes/mios_sidecar_filter.py
use crate::shared::sqlite::Sqlite;
use crate::support::{at, config, http, run, Json, Outcome};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    hash::BuildHasher,
    io::{BufRead, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicI32, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-daemon", main)];

const AGENT: &str = "mios-daemon-agent";
const MAX_SEEN: usize = 512;
const MAX_EVENTS: usize = 500;
const MAX_REQUEST: u64 = 16 << 20;
const TEXT_EXTENSIONS: &str =
    " .md .markdown .toml .yaml .yml .json .txt .rst .conf .cfg .ini .sh .py .desktop .service ";
const WATCHED: &str = "/var/lib/mios/hermes-tail,/var/lib/mios/delegation-prefilter,/var/lib/mios/log-watcher,/var/lib/mios/daemon,/var/lib/mios/scratch,/var/lib/mios/agent-nudger,/var/lib/mios/cron-director,/var/lib/mios/ai/scratch";
const FILE_EVENTS: [(u32, &str); 5] = [
    (libc::IN_CLOSE_WRITE, "write"),
    (libc::IN_MOVED_TO, "moved_in"),
    (libc::IN_CREATE, "create"),
    (libc::IN_DELETE, "delete"),
    (libc::IN_MOVED_FROM, "moved_out"),
];

const CLASSIFY_PROMPT: &str = r#"You are a Linux log classifier for MiOS. Read the events below and reply with ONE LINE of JSON: {"summary":"<one sentence>","tags":["<one|two|three>"],"severity":"low|med|high"}. Nothing else. Always spell the operating system name as MiOS (never MIO or Mio)."#;
const REFUSAL_PROMPT: &str = r#"You inspect one assistant chat message from an agentic OS. Decide whether the assistant is REFUSING, HEDGING, or FABRICATING instead of actually doing the user's work -- e.g. claiming it cannot do something the OS can do, telling the user to supply what the assistant should resolve itself, or asserting a tool/app is missing or non-functional when it is reachable. A genuine attempt, a completed action, a normal answer, or a routine operational log line is NOT a refusal. Judge the message in ANY language. Reply with a single token: "YES" if it is a refusal / hedge / fabrication, or "NO" otherwise. Nothing else."#;
const CRON_PROMPT: &str = r#"You are a fast YES/NO gate evaluator. Reply ONLY with the requested JSON: {"answer":"YES"|"NO","reasoning":"<one sentence>"}"#;
const SUGGEST_PROMPT: &str = "You generate short prompts a MiOS operator could click on a blank chat to start a useful turn. The MiOS host exposes: launch apps (mios-find), open URLs (mios-open-url), install packages (mios-installer), screenshot (mios-screenshot), window control (mios-window), system status (mios-system-status), kanban tasks, web search, Discord posting, cron scheduling, Steam (mios-steamcmd). Mirror the operator's recent chat language; never assume English.";
const CLAIM_PROMPT: &str = r#"You inspect one assistant chat message. Decide whether the assistant CLAIMS it has just launched, opened, started, or begun installing some application, game, or installer for the user -- a claim a watcher should now verify is actually on screen. Merely offering, asking, planning, or describing how to do it is NOT a claim. Identify the claimed target by its name as the assistant referred to it (any app/game/installer, in any language); do not invent one. Reply with ONLY a JSON object: {"claim": true|false, "target": "<name or empty>"}."#;
const TARGET_PROMPT: &str = "You extract a launch target. From the text, reply with ONLY the exact name of the single app or game being launched -- no quotes, no explanation, no punctuation, nothing else.";
const NUDGE_PROMPT: &str = r#"You are the MiOS Nudger: a micro-LLM watcher inside mios-daemon. Read the aggregate state below (active kanban tasks, recent agent sessions, scratchpad files, launch failures, log summary). Produce JSON ONLY in this shape:
{"nudges":[{"type":"<short kebab>","severity":"low|med|high","summary":"<one sentence>","action":"<single concrete step>"},...],"digest":"<2-4 sentence ground-truth status the next chat turn should know>"}
Rules:
- Nudges only when actionable: an in-progress task that's stalled, a recent launch_failures entry the agent hasn't verified, a scratchpad note the agent flagged. NO chatter.
- digest mirrors the operator's locale if visible in the scratch files; otherwise English.
- Cite SOURCE PATHS in summaries when relevant (e.g. /var/lib/mios/daemon/launch_failures.json).
- NEVER fabricate a task or failure. Empty list is the right answer when nothing is open."#;
const AGENT_PROMPT: &str = "You are the MiOS CPU reasoning lane -- an always-on local agent that runs off the dGPU. Give a concise, direct second-opinion answer to the request, reasoning from your own knowledge. The live system telemetry below is GROUNDING: use it ONLY when the request concerns the system, its logs, services or recent events -- otherwise ignore it entirely. Never repeat raw telemetry lines into an unrelated answer.";

macro_rules! log {
    ($($arg:tt)*) => {{ let _ = writeln!(std::io::stderr(), "[mios-daemon] {}", format_args!($($arg)*)); }};
}

macro_rules! obj {
    ($($key:literal: $value:expr),* $(,)?) => { Json::Dict(vec![$(($key.into(), IntoJson::json($value))),*]) };
}

/// A From impl here would be crate-wide and clash with another module's.
trait IntoJson {
    fn json(self) -> Json;
}
macro_rules! into_json {
    ($($from:ty: $make:expr),* $(,)?) => { $(impl IntoJson for $from {
        fn json(self) -> Json { $make(self) }
    })* };
}
into_json! {
    Json: std::convert::identity, String: Json::Str, bool: Json::Bool, i64: Json::Int, f64: Json::Float,
    Vec<Json>: Json::List, usize: |size| Json::Int(size as i64), &str: |text: &str| Json::Str(text.into()),
}

fn truthy(value: Option<&Json>) -> bool {
    match value {
        None | Some(Json::Null) => false,
        Some(Json::Bool(value)) => *value,
        Some(Json::Int(value)) => *value != 0,
        Some(Json::Float(value)) => *value != 0.0,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::List(rows)) => !rows.is_empty(),
        Some(Json::Dict(rows)) => !rows.is_empty(),
    }
}

/// The value as text; empty when absent, null, zero or empty.
fn text(value: &Json, key: &str) -> String {
    match value.get(key) {
        Some(Json::Str(text)) => text.clone(),
        Some(other) if truthy(Some(other)) => other.dumps(false, true),
        _ => String::new(),
    }
}

fn list<'a>(value: &'a Json, key: &str) -> &'a [Json] {
    match value.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn put(value: &mut Json, key: &str, new: impl IntoJson) {
    if let Json::Dict(rows) = value {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = new.json(),
            None => rows.push((key.into(), new.json())),
        }
    }
}

fn cut(text: &str, chars: usize) -> &str {
    text.char_indices()
        .nth(chars)
        .map_or(text, |(end, _)| &text[..end])
}

fn last<T>(rows: &[T], count: usize) -> &[T] {
    &rows[rows.len().saturating_sub(count)..]
}

/// The JSON object in a model's reply: up to the first `}`, or up to the last when `greedy`.
fn braces(reply: &str, greedy: bool) -> Option<&str> {
    let rest = &reply[reply.find('{')?..];
    let end = if greedy {
        rest.rfind('}')
    } else {
        rest.find('}')
    }?;
    Some(&rest[..=end])
}

fn now_iso() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |age| age.as_secs_f64())
}

fn secs(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.clamp(0.0, 3e7)).unwrap_or_default()
}

fn hold<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn env_number<T: std::str::FromStr>(name: &str, default: &str) -> Outcome<T> {
    let raw = env(name, default);
    raw.trim()
        .parse()
        .map_err(|_| format!("{name}={raw:?} is not a valid number").into())
}

/// The vendor and /etc layers, then the login user's when `user`. An unreadable layer is skipped.
/// What reaches another machine or picks the datastore is never taken from the user's layer.
fn layered(user: bool) -> toml::Value {
    let mut paths = vec![
        env("MIOS_TOML", "/usr/share/mios/mios.toml"),
        "/etc/mios/mios.toml".into(),
    ];
    if user {
        paths.push(format!(
            "/var/home/{}/.config/mios/mios.toml",
            env("MIOS_IDENTITY_USERNAME", "mios")
        ));
    }
    let mut merged = toml::Value::Table(toml::Table::new());
    for path in paths {
        let layer = fs::read_to_string(path).ok();
        if let Some(mut layer) = layer.and_then(|body| toml::from_str(&body).ok()) {
            mios_resolver::merge::normalize_mons_layer(&mut layer);
            mios_resolver::merge::deep_merge(&mut merged, layer);
        }
    }
    merged
}

fn plain(value: &toml::Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn number(table: Option<&toml::Value>, key: &str, default: f64) -> f64 {
    let value = table.and_then(|table| table.get(key));
    value
        .and_then(|value| plain(value).trim().parse().ok())
        .unwrap_or(default)
}

fn write_atomic(path: &Path, body: &str) -> std::io::Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(".tmp");
    fs::write(&name, body)?;
    fs::set_permissions(&name, fs::Permissions::from_mode(0o644))?;
    fs::rename(&name, path)
}

/// A SQLite file another service owns.
fn sqlite(path: &Path) -> Sqlite<'_> {
    Sqlite {
        path,
        wait: Duration::from_secs(5),
        limit: Some(Duration::from_secs(15)),
    }
}

struct Settings {
    model: String,
    endpoint: String,
    state_dir: PathBuf,
    nudge_dir: PathBuf,
    classify_s: f64,
    classify_max: i64,
    cron_toml: PathBuf,
    cron_tick_s: f64,
    request_timeout_s: f64,
    load_ceil: f64,
    gpu_ceil: f64,
    pressure_skip: bool,
    pressure_ttl_s: f64,
    dedup_s: f64,
    cron_max: usize,
    calm_max_s: f64,
    quiescence_min: f64,
    classify_limit: i64,
    refusal_limit: i64,
    escalation_s: f64,
    escalation_max: i64,
    noise_flush_s: f64,
    refusal_model: bool,
    claim_model: bool,
    datastore: bool,
    datastore_only: bool,
    mios_db: String,
    watch_units: Vec<String>,
    watch_dirs: Vec<String>,
    owui_db: PathBuf,
    suggest_tick_s: f64,
    suggest_count: usize,
    verify_tick_s: f64,
    verify_lookback_min: f64,
    collect_tick_s: f64,
    kanban_db: PathBuf,
    sessions_dir: PathBuf,
    scratch_dirs: Vec<PathBuf>,
    launcher: PathBuf,
    settle_s: f64,
    attempts: u32,
    attempt_gap_s: f64,
    satisfaction_tick_s: f64,
    agent_port: u16,
    agent_model: String,
    agent_endpoint: String,
    agent_max_tokens: i64,
}

impl Settings {
    fn load() -> Outcome<Settings> {
        let merged = layered(true);
        let daemon = merged.get("daemon");
        let knob = |key: &str, default: f64| {
            let name = format!("MIOS_DAEMON_{}", key.to_uppercase());
            match std::env::var(name) {
                Ok(raw) => raw.trim().parse().unwrap_or(default),
                Err(_) => number(daemon, key, default),
            }
        };
        let word = |key: &str, default: &str| {
            let name = format!("MIOS_DAEMON_{}", key.to_uppercase());
            let set = std::env::var(name).ok().filter(|raw| !raw.is_empty());
            set.or_else(|| daemon.and_then(|table| table.get(key)).map(plain))
                .unwrap_or_else(|| default.into())
                .trim()
                .to_lowercase()
        };
        let backend = std::env::var("MIOS_PGVECTOR_DB_BACKEND").ok();
        let backend = backend.filter(|name| !name.is_empty()).or_else(|| {
            at(&layered(false), "dispatch.db_backend")
                .map(plain)
                .filter(|name| !name.is_empty())
        });
        let backend = backend.map_or("dual".into(), |name| name.trim().to_lowercase());
        let light = env("MIOS_PORTS_LLM_LIGHT", "8500");
        let port = [
            "MIOS_PORTS_DAEMON_AGENT",
            "MIOS_PORT_DAEMON_AGENT",
            "MIOS_DAEMON_AGENT_PORT",
        ]
        .into_iter()
        .find(|name| std::env::var_os(name).is_some());
        let dirs = env("MIOS_FS_WATCHER_WATCH_DIRS", "");
        let dirs = if dirs.trim().is_empty() {
            WATCHED
        } else {
            &dirs
        };
        let names = |list: &str| -> Vec<String> {
            let names = list.split(',').map(str::trim);
            names
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect()
        };
        Ok(Settings {
            model: env("MIOS_DAEMON_MODEL", "qwen3:1.7b"),
            endpoint: env(
                "MIOS_DAEMON_ENDPOINT",
                &format!("http://127.0.0.1:{light}/v1"),
            ),
            state_dir: env("MIOS_DAEMON_STATE_DIR", "/var/lib/mios/daemon").into(),
            nudge_dir: "/var/lib/mios/scratch".into(),
            classify_s: env_number("MIOS_DAEMON_CLASSIFY_S", "30")?,
            classify_max: env_number("MIOS_DAEMON_CLASSIFY_MAX", "8")?,
            cron_toml: env("MIOS_DAEMON_CRON_TOML", "/etc/mios/daemon/cron.toml").into(),
            cron_tick_s: env_number("MIOS_DAEMON_CRON_TICK_S", "60")?,
            request_timeout_s: env_number("MIOS_DAEMON_REQUEST_TIMEOUT_S", "30")?,
            load_ceil: knob("pressure_load_ceil", 0.0),
            gpu_ceil: knob("pressure_gpu_util_ceil", 0.0),
            pressure_skip: std::env::var("MIOS_DAEMON_PRESSURE_SKIP").as_deref() != Ok("")
                && ["1", "true", "yes", "on"].contains(&word("pressure_skip", "false").as_str()),
            pressure_ttl_s: knob("pressure_ttl_s", 5.0),
            dedup_s: knob("classify_dedup_s", 600.0),
            cron_max: knob("cron_max_concurrent", 1.0).max(1.0) as usize,
            calm_max_s: knob("calm_max_tick_s", 300.0),
            quiescence_min: knob("quiescence_window_min", 15.0),
            classify_limit: knob("classify_limit_per_min", 10.0) as i64,
            refusal_limit: knob("refusal_limit_per_min", 20.0) as i64,
            escalation_s: knob("escalation_cooldown_s", 1800.0),
            escalation_max: knob("escalation_max_attempts", 3.0) as i64,
            noise_flush_s: env_number("MIOS_DAEMON_NOISE_FLUSH_S", "1800")?,
            refusal_model: word("refusal_detect", "model") == "model",
            claim_model: word("launch_claim_detect", "model") == "model",
            datastore: ["dual", "postgres"].contains(&backend.as_str()),
            datastore_only: backend == "postgres",
            mios_db: "/usr/libexec/mios/mios-db".into(),
            watch_units: names(&env("MIOS_DAEMON_WATCH_UNITS", "")),
            watch_dirs: names(dirs),
            owui_db: env("MIOS_OWUI_DB", "/var/lib/mios/open-webui/webui.db").into(),
            suggest_tick_s: env_number("MIOS_DAEMON_SUGG_TICK_S", "1200")?,
            suggest_count: env_number("MIOS_DAEMON_SUGG_COUNT", "6")?,
            verify_tick_s: env_number("MIOS_DAEMON_LAUNCH_VERIFY_TICK_S", "60")?,
            verify_lookback_min: env_number("MIOS_DAEMON_LAUNCH_VERIFY_LOOKBACK_MIN", "10")?,
            collect_tick_s: env_number("MIOS_DAEMON_TASK_COLLECT_TICK_S", "300")?,
            kanban_db: env(
                "MIOS_HERMES_KANBAN_DB",
                "/var/lib/mios/hermes/.hermes/kanban.db",
            )
            .into(),
            sessions_dir: env("MIOS_HERMES_SESSIONS_DIR", "/var/lib/mios/hermes/sessions").into(),
            scratch_dirs: env(
                "MIOS_SCRATCH_DIRS",
                "/var/lib/mios/scratch:/var/lib/mios/ai/scratch",
            )
            .split(':')
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .collect(),
            launcher: env("MIOS_LAUNCHER_SOCK", "/run/mios-launcher/launcher.sock").into(),
            settle_s: env_number("MIOS_OS_CONTROL_SETTLE_S", "1.5")?,
            attempts: env_number::<i64>("MIOS_OS_CONTROL_ATTEMPTS", "6")?.clamp(1, 1 << 20) as u32,
            attempt_gap_s: env_number("MIOS_OS_CONTROL_INTERVAL_S", "2.5")?,
            satisfaction_tick_s: env_number("MIOS_DAEMON_SATISFACTION_TICK_S", "30")?,
            agent_port: env_number(port.unwrap_or("MIOS_DAEMON_AGENT_PORT"), "8740")?,
            agent_model: env("MIOS_DAEMON_AGENT_MODEL", "qwen3.5:4b"),
            agent_endpoint: env("MIOS_DAEMON_AGENT_ENDPOINT", "http://127.0.0.1:11435"),
            agent_max_tokens: env_number("MIOS_DAEMON_AGENT_MAX_TOKENS", "400")?,
        })
    }
}

struct Seen {
    last: Instant,
    count: i64,
    parked: bool,
}

fn remember(table: &mut HashMap<String, Seen>, key: &str, seen: Seen) {
    table.insert(key.into(), seen);
    if table.len() > MAX_SEEN {
        let mut ages: Vec<Instant> = table.values().map(|seen| seen.last).collect();
        ages.sort_unstable();
        let oldest = ages[127];
        table.retain(|_, seen| seen.last > oldest);
    }
}

/// True when fewer than `limit` calls were made in the last minute; a limit of 0 or less is none.
fn within_limit(calls: &mut VecDeque<Instant>, limit: i64) -> bool {
    if limit <= 0 {
        return true;
    }
    while calls
        .front()
        .is_some_and(|call| call.elapsed() > Duration::from_secs(60))
    {
        calls.pop_front();
    }
    let allowed = (calls.len() as i64) < limit;
    if allowed {
        calls.push_back(Instant::now());
    }
    allowed
}

/// The first words of a summary: near-identical events share them.
fn shingle(summary: &str) -> String {
    let lower = summary.to_lowercase();
    let words = lower.split(|c: char| !c.is_ascii_alphanumeric());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).take(8).collect();
    words.join(" ")
}

struct Journal {
    lines: VecDeque<String>,
    /// Gateway messages the refusal judge has not seen.
    replies: VecDeque<String>,
    child: Option<Child>,
}

struct Classifier {
    tick_s: f64,
    calls: VecDeque<Instant>,
    seen: HashMap<String, Seen>,
    notable: Instant,
    noise_batches: i64,
    noise_events: i64,
    noise_since: Instant,
}

struct Cron {
    fired: HashMap<String, Instant>,
    running: HashMap<String, Child>,
    last_fire: Json,
    decisions: Vec<Json>,
}

struct Pressure {
    checked: Option<Instant>,
    load: f64,
    gpu: f64,
    reason: String,
}

#[derive(Clone, Copy, Default)]
struct Timer {
    due: Option<Instant>,
    busy: bool,
}

/// One piece of work: it runs on its own thread when due and returns when to run next.
type Task = fn(&Daemon) -> Option<Duration>;
/// Each task and how many seconds after the start it first runs; None waits to be armed.
type Entry = (Task, fn(&Settings) -> Option<f64>);
const TASKS: [Entry; 11] = [
    (Daemon::refusals, |_| None),
    (Daemon::journal, |_| Some(0.0)),
    (Daemon::serve, |_| Some(0.0)),
    (Daemon::cron, |_| Some(0.0)),
    (Daemon::classify, |set| Some(set.classify_s)),
    (Daemon::watch_files, |_| Some(15.0)),
    (Daemon::suggest, |_| Some(45.0)),
    (Daemon::satisfaction, |_| Some(45.0)),
    (Daemon::collect, |_| Some(75.0)),
    (Daemon::verify_launches, |_| Some(60.0)),
    (Daemon::index, |_| Some(60.0)),
];
const REFUSALS: usize = 0;

struct Daemon {
    set: Settings,
    state: Mutex<Json>,
    journal: Mutex<Journal>,
    classifier: Mutex<Classifier>,
    refusal_calls: Mutex<VecDeque<Instant>>,
    escalations: Mutex<HashMap<String, Seen>>,
    crons: Mutex<Cron>,
    pressure: Mutex<Pressure>,
    checked_claims: Mutex<Vec<(String, String, String)>>,
    timers: Mutex<[Timer; TASKS.len()]>,
    wake: UnixStream,
}

impl Daemon {
    fn new(set: Settings, wake: UnixStream) -> Daemon {
        let now = Instant::now();
        Daemon {
            state: Mutex::new(obj! {
                "ts": epoch(), "classify": Json::Null, "refusal": Json::Null,
                "cron": obj! {"last_fire": Json::Null, "decisions": vec![]},
            }),
            journal: Mutex::new(Journal {
                lines: VecDeque::new(),
                replies: VecDeque::new(),
                child: None,
            }),
            classifier: Mutex::new(Classifier {
                tick_s: set.classify_s,
                calls: VecDeque::new(),
                seen: HashMap::new(),
                notable: now,
                noise_batches: 0,
                noise_events: 0,
                noise_since: now,
            }),
            refusal_calls: Mutex::default(),
            escalations: Mutex::default(),
            crons: Mutex::new(Cron {
                fired: HashMap::new(),
                running: HashMap::new(),
                last_fire: Json::Null,
                decisions: Vec::new(),
            }),
            pressure: Mutex::new(Pressure {
                checked: None,
                load: 0.0,
                gpu: -1.0,
                reason: String::new(),
            }),
            checked_claims: Mutex::default(),
            timers: Mutex::new([Timer::default(); TASKS.len()]),
            wake,
            set,
        }
    }

    /// Run `task` in `delay`, or sooner when it is already due sooner.
    fn arm(&self, task: usize, delay: Duration) {
        let at = Instant::now() + delay;
        {
            let timer = &mut hold(&self.timers)[task];
            if timer.due.is_some_and(|due| due <= at) {
                return;
            }
            timer.due = Some(at);
        }
        self.wake_loop();
    }

    /// Make the main loop look at the timers again. Never call it with them locked, or once per
    /// event: a full socket would block here and then hold up the main loop and a stop signal.
    fn wake_loop(&self) {
        let _ = (&self.wake).write(&[0]);
    }

    fn publish(&self, section: &str, value: Json) -> std::io::Result<()> {
        let mut state = hold(&self.state);
        if !section.is_empty() {
            put(&mut state, section, value);
        }
        let mut snapshot = state.clone();
        let now = epoch();
        put(&mut snapshot, "ts", now);
        put(&mut snapshot, "miosd", self.supervisor_sample(now));
        fs::create_dir_all(&self.set.state_dir)?;
        write_atomic(
            &self.set.state_dir.join("state.json"),
            &snapshot.compact(false, true),
        )
    }

    fn update(&self, section: &str, value: Json) {
        if let Err(error) = self.publish(section, value) {
            log!("state {section}: {error}");
        }
    }

    /// What miosd measured, when it is at most 30 seconds old.
    fn supervisor_sample(&self, now: f64) -> Json {
        let read = fs::read_to_string(self.set.state_dir.join("native/state.json"));
        let sample = read.ok().and_then(|body| Json::parse(&body).ok());
        let Some(sample) = sample else {
            return Json::Null;
        };
        let taken = match sample.get("ts") {
            Some(Json::Int(at)) => *at as f64,
            Some(Json::Float(at)) => *at,
            _ => return Json::Null,
        };
        if !(0.0..=30.0).contains(&(now - taken))
            || !matches!(sample.get("metrics"), Some(Json::Dict(_)))
        {
            return Json::Null;
        }
        let keys = ["ts", "uptime_s", "metrics", "hardware", "theme"];
        let kept = keys.into_iter().filter_map(|key| {
            let value = sample.get(key)?.clone();
            Some((key.to_owned(), value))
        });
        Json::Dict(kept.collect())
    }

    /// Whether to put `task` off because the host is over a configured ceiling. Over a ceiling
    /// the state says so even when pressure_skip is off and the work goes on.
    fn pressed(&self, task: &str) -> bool {
        let set = &self.set;
        if set.load_ceil <= 0.0 && set.gpu_ceil <= 0.0 {
            return false;
        }
        let mut seen = hold(&self.pressure);
        let ttl = secs(set.pressure_ttl_s.max(0.5));
        if seen.checked.is_none_or(|at| at.elapsed() >= ttl) {
            let mut load = [0.0];
            // SAFETY: getloadavg writes at most the one element it is told of.
            let known = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) } == 1;
            seen.load = if known {
                load[0] / processors() as f64
            } else {
                0.0
            };
            seen.gpu = gpu_utilisation();
            let mut reasons = Vec::new();
            if set.load_ceil > 0.0 && seen.load > set.load_ceil {
                reasons.push(format!("load/core {:.2}>{:.2}", seen.load, set.load_ceil));
            }
            if set.gpu_ceil > 0.0 && seen.gpu > set.gpu_ceil {
                reasons.push(format!("gpu {:.0}%>{:.0}%", seen.gpu, set.gpu_ceil));
            }
            seen.reason = reasons.join(", ");
            seen.checked = Some(Instant::now());
        }
        if seen.reason.is_empty() {
            return false;
        }
        let note = if set.pressure_skip {
            "deferred (host pressure)"
        } else {
            "over ceiling (observe-only; pressure_skip=false)"
        };
        self.update(
            "pressure",
            obj! {
                "ts": now_iso(), "loop": task, "deferred": set.pressure_skip,
                "load_per_core": (seen.load * 100.0).round() / 100.0,
                "gpu_util": seen.gpu, "reason": seen.reason.as_str(), "note": note,
            },
        );
        if set.pressure_skip {
            log!("{task}: deferred (host pressure: {})", seen.reason);
        }
        set.pressure_skip
    }

    /// One statement, or `{"statements": [...]}`, with its values bound outside the SQL text.
    fn database(&self, envelope: Json) {
        if self.set.datastore {
            let body = envelope.dumps(false, true);
            let argv = [self.set.mios_db.as_str(), "--pg-json"];
            let _ = run(&argv, Some(body.as_bytes()), Some(Duration::from_secs(15)));
        }
    }

    fn insert(&self, table: &str, row: Json) {
        self.database(insert_envelope(table, row));
    }

    fn complete(
        &self,
        (model, endpoint): (&str, &str),
        system: &str,
        user: &str,
        max_tokens: i64,
        temperature: f64,
        json: bool,
    ) -> Outcome<String> {
        let mut body = obj! {
            "model": model,
            "messages": vec![obj! {"role": "system", "content": system}, obj! {"role": "user", "content": user}],
            "stream": false, "max_tokens": max_tokens, "temperature": temperature,
        };
        if json {
            put(&mut body, "response_format", obj! {"type": "json_object"});
        }
        let base = endpoint.trim_end_matches('/');
        let version = if base.ends_with("/v1") { "" } else { "/v1" };
        let reply = http(
            "POST",
            &format!("{base}{version}/chat/completions"),
            &[("Content-Type", "application/json")],
            Some(body.dumps(false, true).as_bytes()),
            secs(self.set.request_timeout_s),
        )?;
        if reply.status >= 400 {
            return Err(format!("HTTP status {}", reply.status).into());
        }
        let reply: Json = serde_json::from_slice(&reply.body)?;
        let message = list(&reply, "choices")
            .first()
            .and_then(|choice| choice.get("message"));
        let content = message.and_then(|message| message.get("content")?.as_str());
        Ok(content.unwrap_or_default().trim().into())
    }

    /// The daemon model's answer, or nothing when its lane fails.
    fn ask(
        &self,
        system: &str,
        user: &str,
        max_tokens: i64,
        temperature: f64,
        json: bool,
    ) -> String {
        let lane = (self.set.model.as_str(), self.set.endpoint.as_str());
        self.complete(lane, system, user, max_tokens, temperature, json)
            .unwrap_or_else(|error| {
                log!("LLM call failed (non-fatal): {error}");
                String::new()
            })
    }

    fn journal(&self) -> Option<Duration> {
        let mut command = Command::new("journalctl");
        command.args(["-f", "-n", "0", "-o", "json", "--no-pager"]);
        for unit in &self.set.watch_units {
            command.args(["-u", unit]);
        }
        log!("journal subscriber: {command:?}");
        let mut child = match command.stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
            Ok(child) => child,
            Err(error) => {
                log!("journalctl did not start; no journal events: {error}");
                return None;
            }
        };
        let output = child.stdout.take()?;
        hold(&self.journal).child = Some(child);
        let mut output = std::io::BufReader::new(output);
        let mut line = Vec::new();
        while output
            .read_until(b'\n', &mut line)
            .is_ok_and(|size| size > 0)
        {
            if let Ok(event) = serde_json::from_slice(&line) {
                self.journal_event(&event);
            }
            line.clear();
        }
        log!("journalctl ended; no more journal events");
        None
    }

    fn journal_event(&self, event: &Json) {
        if !matches!(event, Json::Dict(_)) {
            return;
        }
        let unit = ["_SYSTEMD_UNIT", "SYSLOG_IDENTIFIER"]
            .into_iter()
            .find(|key| event.get(key).is_some())
            .map_or("?".into(), |key| text(event, key));
        let message = match event.get("MESSAGE") {
            Some(Json::List(parts)) => {
                let parts = parts
                    .iter()
                    .map(|part| part.as_str().map_or(part.dumps(false, true), Into::into));
                parts.collect::<Vec<String>>().join(" ")
            }
            _ => text(event, "MESSAGE"),
        };
        let first = message.trim().split('\n').next().unwrap_or_default();
        let kept = match self.set.classify_max {
            max if max > 0 => MAX_EVENTS.min(max as usize),
            _ => MAX_EVENTS,
        };
        let judged =
            self.set.refusal_model && unit == "hermes-agent.service" && !message.trim().is_empty();
        let mut journal = hold(&self.journal);
        journal
            .lines
            .push_back(format!("[{unit}] {}", cut(first, 200)));
        while journal.lines.len() > kept {
            journal.lines.pop_front();
        }
        if judged {
            journal.replies.push_back(message);
            if journal.replies.len() > MAX_EVENTS {
                journal.replies.pop_front();
            }
            drop(journal);
            self.arm(REFUSALS, Duration::from_secs(5));
        }
    }

    fn classify(&self) -> Option<Duration> {
        let set = &self.set;
        let mut memory = hold(&self.classifier);
        let quiet = memory.notable.elapsed() >= secs(set.quiescence_min * 60.0);
        memory.tick_s = if quiet {
            set.calm_max_s.min(set.classify_s.max(memory.tick_s * 2.0))
        } else {
            set.classify_s
        };
        let next = Some(secs(memory.tick_s));
        if self.pressed("classify") {
            return next;
        }
        if !within_limit(&mut memory.calls, set.classify_limit) {
            log!(
                "classify: rate limit exceeded ({}/min). Skipping this tick.",
                set.classify_limit
            );
            return next;
        }
        let lines: Vec<String> = hold(&self.journal).lines.iter().cloned().collect();
        if lines.is_empty() {
            return next;
        }
        let reply = self.ask(
            CLASSIFY_PROMPT,
            &format!("Recent events:\n{}", lines.join("\n")),
            120,
            0.1,
            true,
        );
        let mut result = classification(&reply);
        put(&mut result, "event_count", lines.len());
        let sample = lines
            .iter()
            .take(3)
            .map(|line| line.as_str().json())
            .collect::<Vec<Json>>();
        put(&mut result, "events_sample", sample);
        put(&mut result, "ts", now_iso());
        self.update("classify", result.clone());
        self.keep_digest(&mut memory, &result, lines.len() as i64);
        log!(
            "classify: {} events -> {} ({})",
            lines.len(),
            cut(&text(&result, "summary"), 80),
            text(&result, "severity")
        );
        next
    }

    /// Store a medium or high classification once per dedup window; count the rest and store the count now and then.
    fn keep_digest(&self, memory: &mut Classifier, result: &Json, events: i64) {
        let severity = text(result, "severity").to_lowercase();
        let summary = text(result, "summary");
        if !["med", "medium", "high"].contains(&severity.as_str()) {
            memory.noise_batches += 1;
            memory.noise_events += events;
            if memory.noise_since.elapsed() >= secs(self.set.noise_flush_s) {
                let (batches, events) = (memory.noise_batches, memory.noise_events);
                self.insert(
                    "log_digest",
                    obj! {
                        "summary": format!("{batches} low/noise log batches ({events} events) consolidated"),
                        "tags": vec!["noise".json(), "consolidated".json()],
                        "severity": "low", "event_count": events, "batch_count": batches,
                    },
                );
                memory.noise_batches = 0;
                memory.noise_events = 0;
                memory.noise_since = Instant::now();
            }
            return;
        }
        let level = if severity == "high" { "high" } else { "med" };
        let print = format!("classify|{severity}|{}", shingle(&summary));
        if let Some(count) = repeated(&mut memory.seen, &print, self.set.dedup_s) {
            self.update(
                "classify_dedup",
                obj! {
                    "ts": now_iso(), "fingerprint": cut(&print, 160), "severity": level,
                    "suppressed_count": count,
                    "note": "duplicate high-severity classification suppressed",
                },
            );
            log!(
                "classify: duplicate {severity} suppressed (x{count}): {}",
                cut(&summary, 80)
            );
            return;
        }
        memory.notable = Instant::now();
        let tags = result
            .get("tags")
            .filter(|tags| truthy(Some(tags)))
            .cloned();
        self.insert(
            "log_digest",
            obj! {
                "summary": cut(&summary, 300), "tags": tags.unwrap_or(Json::List(vec![])),
                "severity": level, "event_count": events,
            },
        );
    }

    /// False while a concern is inside its cooldown, and for good once it used up its attempts.
    fn escalate(&self, concern: &str) -> bool {
        let set = &self.set;
        if set.escalation_s <= 0.0 {
            return true;
        }
        let mut table = hold(&self.escalations);
        let Some(seen) = table.get_mut(concern) else {
            let seen = Seen {
                last: Instant::now(),
                count: 1,
                parked: false,
            };
            remember(&mut table, concern, seen);
            return true;
        };
        if seen.parked || seen.last.elapsed() < secs(set.escalation_s) {
            return false;
        }
        if set.escalation_max > 0 && seen.count >= set.escalation_max {
            seen.parked = true;
            log!(
                "escalation: concern {concern:?} parked after {} attempts",
                seen.count
            );
            return false;
        }
        seen.last = Instant::now();
        seen.count += 1;
        true
    }

    /// Judge every new gateway message; it is armed by the first one, so a quiet gateway costs nothing.
    fn refusals(&self) -> Option<Duration> {
        let messages = std::mem::take(&mut hold(&self.journal).replies);
        if messages.is_empty() || self.pressed("refusal") {
            return None;
        }
        for message in messages {
            if !within_limit(&mut hold(&self.refusal_calls), self.set.refusal_limit) {
                log!("refusal: rate limit exceeded ({}/min). Skipping refusal judge for this message.", self.set.refusal_limit);
                continue;
            }
            let reply = self.ask(REFUSAL_PROMPT, cut(message.trim(), 2000), 4, 0.0, false);
            let Some(refused) = verdict(&reply) else {
                continue;
            };
            let word = if refused { "YES" } else { "NO" };
            log!("refusal? verdict={word} msg={:?}", cut(&message, 120));
            if !refused {
                continue;
            }
            if !self.escalate(&format!(
                "refusal|hermes-agent.service|{}",
                shingle(&message)
            )) {
                log!("refusal: escalation suppressed (cooldown/parked)");
                continue;
            }
            self.update(
                "refusal",
                obj! {
                    "phrase": cut(&message, 200), "model": self.set.model.as_str(),
                    "service": "hermes-agent.service", "ts": now_iso(),
                },
            );
        }
        None
    }

    fn cron(&self) -> Option<Duration> {
        let next = Some(secs(self.set.cron_tick_s));
        if self.pressed("cron") {
            return next;
        }
        let mut cron = hold(&self.crons);
        cron.reap();
        let mut decided = false;
        for (name, gate) in cron_gates(&self.set.cron_toml) {
            let rest = secs(number(Some(&gate), "min_interval_s", 3600.0));
            if cron.fired.get(&name).is_some_and(|at| at.elapsed() < rest) {
                continue;
            }
            let field = |key: &str| gate.get(key).map(plain).unwrap_or_default();
            let reply = self.ask(
                CRON_PROMPT,
                &format!("Question: {}", field("question")),
                80,
                0.0,
                true,
            );
            let (yes, reasoning) = gate_answer(&reply);
            let ts = now_iso();
            let mut decision = obj! {
                "name": name.as_str(), "ts": ts.as_str(),
                "verdict": if yes { "YES" } else { "NO" }, "reasoning": reasoning,
            };
            let action = field("action");
            if yes && !action.is_empty() {
                let alive = cron.reap();
                let own = cron.running.contains_key(&name);
                if own || alive >= self.set.cron_max {
                    put(&mut decision, "deferred", "cron_concurrency_cap");
                    log!(
                        "cron DEFER {name}: {alive} in-flight (cap={}, own_alive={own})",
                        self.set.cron_max
                    );
                } else {
                    cron.fired.insert(name.clone(), Instant::now());
                    put(&mut decision, "fired", true);
                    log!("cron FIRE {name}: {}", cut(&action, 120));
                    match detached(&action) {
                        Ok(child) => {
                            cron.last_fire =
                                obj! {"rule": name.as_str(), "ts": ts, "action": cut(&action, 200)};
                            cron.running.insert(name, child);
                        }
                        Err(error) => log!("cron action failed: {error}"),
                    }
                }
            }
            cron.decisions.push(decision);
            decided = true;
        }
        if decided {
            cron.decisions = last(&cron.decisions, 20).to_vec();
            let section =
                obj! {"last_fire": cron.last_fire.clone(), "decisions": cron.decisions.clone()};
            self.update("cron", section);
        }
        next
    }

    fn recent_requests(&self) -> Vec<String> {
        if !self.set.owui_db.is_file() {
            return Vec::new();
        }
        let sql = "SELECT chat FROM chat ORDER BY updated_at DESC LIMIT 5;";
        let mut found = Vec::new();
        for row in sqlite(&self.set.owui_db).read(sql).unwrap_or_default() {
            let chat = Json::parse(&text(&row, "chat")).unwrap_or(Json::Null);
            for message in last(list(&chat, "messages"), 4) {
                let said = text(message, "content");
                if text(message, "role") == "user" && !said.trim().is_empty() {
                    found.push(cut(said.trim(), 120).to_owned());
                }
            }
        }
        last(&found, 5).to_vec()
    }

    fn log_summary(&self) -> String {
        let state = hold(&self.state);
        state
            .get("classify")
            .map(|section| text(section, "summary"))
            .unwrap_or_default()
    }

    fn suggest(&self) -> Option<Duration> {
        let next = Some(secs(self.set.suggest_tick_s));
        if self.pressed("suggestions") {
            return next;
        }
        let recent = self.recent_requests();
        let mut summary = self.log_summary();
        if !summary.is_empty() {
            summary = format!("Recent log summary: {}.", cut(&summary, 200));
        }
        let context = if recent.is_empty() {
            "(no recent chats)".into()
        } else {
            recent.join(" | ")
        };
        let user = format!(
            "Generate {} short prompts (3 to 12 words each) the operator could click to start a useful turn. Mix categories: launch/open, find/search, install, status, kanban, research, configure. {summary} Locale + recent context: {context}. \n\nOutput JSON ONLY: {{\"suggestions\":[\"...\", ...]}}",
            self.set.suggest_count
        );
        let reply = self.ask(SUGGEST_PROMPT, &user, 400, 0.1, true);
        let parsed = braces(&reply, true)
            .and_then(|body| Json::parse(body).ok())
            .unwrap_or(Json::Null);
        let offered = list(&parsed, "suggestions")
            .iter()
            .take(self.set.suggest_count);
        let cards: Vec<&str> = offered
            .filter_map(|card| Some(cut(card.as_str()?.trim(), 160)))
            .filter(|card| !card.is_empty())
            .collect();
        if !cards.is_empty() && self.set.owui_db.is_file() {
            let update = suggestion_update(&cards) + "SELECT changes() AS changed;";
            match sqlite(&self.set.owui_db).write(&update) {
                Ok(rows) if truthy(rows.first().and_then(|row| row.get("changed"))) => log!(
                    "suggestions: wrote {} LLM cards (classify-summary={}, recent-msgs={})",
                    cards.len(),
                    if summary.is_empty() { "no" } else { "yes" },
                    recent.len()
                ),
                Ok(_) => {}
                Err(error) => {
                    log!("suggestions: {error}");
                    return next;
                }
            }
        }
        let preview: Vec<Json> = cards
            .iter()
            .take(3)
            .map(|card| cut(card, 60).json())
            .collect();
        self.update(
            "suggestions",
            obj! {
                "ts": now_iso(), "count": cards.len(), "preview": preview,
                "used_classify": !summary.is_empty(), "used_recent_chats": recent.len(),
            },
        );
        next
    }

    /// The target an assistant message says it launched: Ok(None) for no claim, Err when no judge answered.
    fn claimed_launch(&self, message: &str) -> Result<Option<String>, ()> {
        let reply = self.ask(CLAIM_PROMPT, cut(message.trim(), 2000), 80, 0.1, true);
        claim(&reply)
    }

    fn launch_claims(&self) -> Vec<Json> {
        let mut claims = Vec::new();
        if !self.set.claim_model || !self.set.owui_db.is_file() {
            return claims;
        }
        let since = (epoch() - self.set.verify_lookback_min * 60.0) as i64;
        let sql = format!("SELECT id, chat, updated_at FROM chat WHERE updated_at > {since} ORDER BY updated_at DESC LIMIT 30;");
        for row in sqlite(&self.set.owui_db).read(&sql).unwrap_or_default() {
            let chat = Json::parse(&text(&row, "chat")).unwrap_or(Json::Null);
            let mut asked = String::new();
            for message in last(list(&chat, "messages"), 6) {
                let Some(content) = message.get("content").and_then(Json::as_str) else {
                    continue;
                };
                match message.get("role").and_then(Json::as_str) {
                    Some("user") => asked = cut(content.trim(), 240).into(),
                    Some("assistant") if !content.trim().is_empty() => {
                        match self.claimed_launch(content) {
                            Err(()) => return claims,
                            Ok(None) => {}
                            Ok(Some(app)) => claims.push(obj! {
                                "chat_id": text(&row, "id"),
                                "ts": row.get("updated_at").cloned().unwrap_or(Json::Null),
                                "app": app, "user_prompt": asked.as_str(),
                                "claim_match": cut(content.trim(), 180),
                            }),
                        }
                    }
                    _ => {}
                }
            }
        }
        claims
    }

    fn failures_file(&self) -> PathBuf {
        self.set.state_dir.join("launch_failures.json")
    }

    fn launch_failures(&self) -> Vec<Json> {
        let read = fs::read_to_string(self.failures_file()).ok();
        match read.and_then(|body| Json::parse(&body).ok()) {
            Some(Json::List(rows)) => rows,
            _ => Vec::new(),
        }
    }

    fn verify_launches(&self) -> Option<Duration> {
        if self.pressed("launch_verifier") {
            return Some(Duration::from_secs(30));
        }
        let claims = self.launch_claims();
        let mut failures = self.launch_failures();
        for claim in &claims {
            let (chat, app) = (text(claim, "chat_id"), text(claim, "app"));
            let key = (chat.clone(), app.to_lowercase(), text(claim, "ts"));
            {
                let mut checked = hold(&self.checked_claims);
                if checked.contains(&key) {
                    continue;
                }
                if checked.len() >= 1000 {
                    checked.drain(..500);
                }
                checked.push(key);
            }
            let verdict = verify_launch(&app);
            if truthy(verdict.get("presented_to_operator")) {
                continue;
            }
            if !self.escalate(&format!("launch_failure|{app}")) {
                log!("launch_verifier: escalation suppressed for {app:?}");
                continue;
            }
            let summary = text(&verdict, "summary");
            log!(
                "launch_verifier: FALSE-SUCCESS app={app:?} chat={} summary={summary}",
                cut(&chat, 8)
            );
            failures.push(obj! {
                "ts": now_iso(), "chat_id": chat.as_str(), "app": app.as_str(),
                "user_prompt": text(claim, "user_prompt"), "claim_match": text(claim, "claim_match"),
                "verifier_summary": verdict.get("summary").cloned().unwrap_or(Json::Null),
                "verifier_raw": verdict.clone(),
            });
            self.insert(
                "event",
                obj! {
                    "source": "mios-daemon", "kind": "launch_failure", "severity": "high",
                    "summary": format!("{app} -> {}", if summary.is_empty() { "?" } else { &summary }),
                    "payload": obj! {"chat_id": chat, "app": app, "verifier": verdict},
                },
            );
        }
        let failures = last(&failures, 50).to_vec();
        let now = chrono::Local::now().naive_local();
        let recent = failures.iter().filter(|failure| {
            let at = text(failure, "ts");
            chrono::NaiveDateTime::parse_from_str(cut(&at, 19), "%Y-%m-%dT%H:%M:%S")
                .is_ok_and(|at| (now - at).num_seconds() < 3600)
        });
        let recent = recent.count();
        let file = self.failures_file();
        let body = Json::List(failures).pretty(2, false, true);
        match fs::create_dir_all(&self.set.state_dir).and_then(|()| write_atomic(&file, &body)) {
            Err(error) => log!("launch_verifier: {error}"),
            Ok(()) => self.update(
                "launch_verifier",
                obj! {
                    "ts": now_iso(), "claims_scanned": claims.len(),
                    "false_success_count": recent, "failures_file": file.to_string_lossy().as_ref(),
                },
            ),
        }
        Some(secs(self.set.verify_tick_s.trunc()))
    }

    fn kanban(&self) -> Outcome<Vec<Json>> {
        let file = &self.set.kanban_db;
        if !file.is_file() {
            return Ok(Vec::new());
        }
        let columns = sqlite(file).read("SELECT m.name AS place, p.name AS field FROM sqlite_master m JOIN pragma_table_info(m.name) p WHERE m.type = 'table';")?;
        let known: HashSet<(String, String)> = columns
            .iter()
            .map(|row| (text(row, "place"), text(row, "field")))
            .collect();
        let wanted = [
            "id",
            "title",
            "status",
            "priority",
            "updated_at",
            "tags",
            "description",
        ];
        for table in ["tasks", "cards", "kanban_tasks", "items"] {
            let held: Vec<&str> = wanted
                .into_iter()
                .filter(|field| known.contains(&(table.into(), (*field).into())))
                .collect();
            if !held.is_empty() {
                let sql = format!(
                    "SELECT {} FROM {table} ORDER BY rowid DESC LIMIT 12;",
                    held.join(",")
                );
                return sqlite(file).read(&sql);
            }
        }
        Ok(Vec::new())
    }

    fn sessions(&self) -> Vec<Json> {
        let entries = fs::read_dir(&self.set.sessions_dir).into_iter().flatten();
        let mut files: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with("session_") && name.ends_with(".json")
            })
            .filter_map(|entry| {
                let path = entry.path();
                Some((fs::metadata(&path).ok()?.modified().ok()?, path))
            })
            .collect();
        files.sort_by_key(|file| std::cmp::Reverse(file.0));
        files.truncate(6);
        let recent = files.into_iter().filter(|file| {
            file.0
                .elapsed()
                .map_or(true, |age| age <= Duration::from_secs(1800))
        });
        recent
            .filter_map(|(changed, path)| {
                let session = Json::parse(&fs::read_to_string(&path).ok()?).ok()?;
                matches!(session, Json::Dict(_)).then(|| session_summary(&session, changed, &path))
            })
            .collect()
    }

    fn scratch(&self) -> Vec<Json> {
        let mut found = Vec::new();
        for entry in self
            .set
            .scratch_dirs
            .iter()
            .flat_map(fs::read_dir)
            .flatten()
            .flatten()
        {
            if found.len() == 12 {
                break;
            }
            let (path, name) = (entry.path(), entry.file_name());
            if name == "agent-nudges.md" || name == "agent-nudges.json" {
                continue;
            }
            let Ok(about) = fs::metadata(&path) else {
                continue;
            };
            if !about.is_file() || about.len() > 8192 {
                continue;
            }
            if let Ok(body) = fs::read(&path) {
                found.push(obj! {
                    "path": path.to_string_lossy().as_ref(), "size": about.len() as i64,
                    "head": cut(&String::from_utf8_lossy(&body), 600),
                });
            }
        }
        found
    }

    fn collect(&self) -> Option<Duration> {
        if self.pressed("task_collector") {
            return Some(Duration::from_secs(30));
        }
        if let Err(error) = self.nudge() {
            log!("task_collector: {error}");
        }
        Some(secs(self.set.collect_tick_s.trunc()))
    }

    /// Ask the model for nudges on the collected state, and leave them in the shared scratch directory and the datastore.
    fn nudge(&self) -> Outcome<()> {
        let tasks = self.kanban().unwrap_or_default();
        let (sessions, scratch) = (self.sessions(), self.scratch());
        let failures = last(&self.launch_failures(), 5).to_vec();
        let sources = obj! {
            "kanban": tasks.len(), "sessions": sessions.len(),
            "scratch": scratch.len(), "launch_failures": failures.len(),
        };
        let counts = format!("kanban={} sessions={}", tasks.len(), sessions.len());
        let mut facts = obj! {
            "kanban": tasks.clone(), "recent_sessions": sessions,
            "scratch": scratch, "launch_failures": failures,
        };
        let summary = self.log_summary();
        if !summary.is_empty() {
            put(&mut facts, "recent_log_summary", cut(&summary, 300));
        }
        let user = format!(
            "Aggregate MiOS state (last ~30 min):\n\n```json\n{}\n```\n\nProduce the nudges JSON now.",
            cut(&facts.pretty(2, false, true), 6000)
        );
        let lane = (self.set.model.as_str(), self.set.endpoint.as_str());
        let reply = self.complete(lane, NUDGE_PROMPT, &user, 700, 0.1, true);
        let parsed = reply.ok().and_then(|reply| Json::parse(&reply).ok());
        let parsed = parsed.filter(|reply| matches!(reply, Json::Dict(rows) if !rows.is_empty()));
        let parsed =
            parsed.unwrap_or_else(|| obj! {"nudges": vec![], "digest": "(nudger LLM unreachable)"});
        let dir = &self.set.nudge_dir;
        fs::create_dir_all(dir)?;
        write_atomic(&dir.join("agent-nudges.md"), &nudges_page(&parsed))?;
        write_atomic(
            &dir.join("agent-nudges.json"),
            &parsed.pretty(2, false, true),
        )?;
        let count = list(&parsed, "nudges").len();
        let digest = text(&parsed, "digest");
        self.update(
            "nudges",
            obj! {
                "ts": now_iso(), "count": count,
                "digest_preview": cut(&digest, 160), "sources": sources.clone(),
            },
        );
        for task in &tasks {
            if let Some(envelope) = kanban_upsert(task) {
                self.database(envelope);
            }
        }
        if !digest.trim().is_empty() {
            self.insert(
                "scratch",
                obj! {"source": "mios-daemon", "topic": "nudges", "body": cut(digest.trim(), 4000)},
            );
        }
        self.insert(
            "event",
            obj! {
                "source": "mios-daemon", "kind": "nudge",
                "severity": if count > 0 { "warn" } else { "info" },
                "summary": format!("nudges={count} {counts}"),
                "payload": obj! {"sources": sources},
            },
        );
        Ok(())
    }

    /// No refined query is ever read back to be judged, so the counts stay zero; this section keeps
    /// state.json fresh for the readers that check its age.
    fn satisfaction(&self) -> Option<Duration> {
        if self.pressed("satisfaction") {
            return Some(Duration::from_secs(30));
        }
        self.update(
            "satisfaction",
            obj! {"last_tick": now_iso(), "satisfied": 0_i64, "unsatisfied": 0_i64, "deferred": 0_i64},
        );
        Some(secs(self.set.satisfaction_tick_s))
    }

    /// One event row for each change in the watched directories, at most one a second for a path and operation.
    fn watch_files(&self) -> Option<Duration> {
        // SAFETY: a plain system call; the descriptor is owned by the File below.
        let queue = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if queue < 0 {
            log!(
                "inotify_init1 failed ({}); fs-watcher disabled",
                std::io::Error::last_os_error()
            );
            return None;
        }
        // SAFETY: inotify_init1 just returned this descriptor and nothing else holds it.
        let mut queue: fs::File = unsafe { std::os::fd::FromRawFd::from_raw_fd(queue) };
        let mask = FILE_EVENTS.iter().fold(0, |mask, event| mask | event.0);
        let mut watched = HashMap::new();
        for dir in &self.set.watch_dirs {
            if !Path::new(dir).is_dir() && fs::create_dir_all(dir).is_err() {
                log!("fs-watcher: skip {dir} (not present + parent owned by another agent)");
                continue;
            }
            let Ok(name) = std::ffi::CString::new(dir.as_str()) else {
                continue;
            };
            // SAFETY: the descriptor is open and `name` outlives the call.
            let watch = unsafe { libc::inotify_add_watch(queue.as_raw_fd(), name.as_ptr(), mask) };
            if watch < 0 {
                log!("fs-watcher: {dir} -> {}", std::io::Error::last_os_error());
            } else {
                log!("fs-watcher: watching {dir} (wd={watch})");
                watched.insert(watch, dir.as_str());
            }
        }
        if watched.is_empty() {
            log!("fs-watcher: no dirs registered; thread exiting");
            return None;
        }
        let mut told: HashMap<(String, &str), Instant> = HashMap::new();
        let mut buffer = [0; 8192];
        loop {
            let size = match queue.read(&mut buffer) {
                Ok(size) => size,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    log!("fs-watcher iter: {error}");
                    return None;
                }
            };
            // The queue is drained under pressure too: an unread one overflows and loses events.
            if self.pressed("fs_watcher") {
                continue;
            }
            for (watch, mask, name) in file_events(&buffer[..size]) {
                let Some(dir) = watched.get(&watch) else {
                    continue;
                };
                let path = if name.is_empty() {
                    (*dir).to_owned()
                } else {
                    format!("{}/{name}", dir.trim_end_matches('/'))
                };
                let Some((_, op)) = FILE_EVENTS.iter().find(|event| mask & event.0 != 0) else {
                    continue;
                };
                let key = (path, *op);
                let second = Duration::from_secs(1);
                if told.get(&key).is_some_and(|at| at.elapsed() < second) {
                    continue;
                }
                if told.len() >= MAX_SEEN {
                    told.retain(|_, at| at.elapsed() < second);
                }
                self.insert("event", file_event_row(&key.0, op, mask));
                told.insert(key, Instant::now());
            }
        }
    }

    /// Mirror the configured directory trees into the datastore. The settings are read again each time.
    fn index(&self) -> Option<Duration> {
        if self.pressed("index") {
            return Some(Duration::from_secs(30));
        }
        let merged = layered(true);
        let table = at(&merged, "daemon.index");
        let setting = |key: &str| table.and_then(|table| table.get(key));
        if setting("enable").and_then(toml::Value::as_bool) == Some(false) {
            return Some(Duration::from_secs(60));
        }
        let depth = number(table, "max_depth", 6.0);
        let mut room = number(table, "max_entries", 50000.0) as i64;
        let summary = number(table, "summary_max_bytes", 240.0).max(0.0) as usize;
        let mut written = 0;
        let roots = setting("roots")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten();
        for root in roots {
            let field = |key: &str| root.get(key).map(plain).unwrap_or_default();
            let (label, path) = (field("label"), field("path"));
            if label.is_empty() || path.is_empty() {
                continue;
            }
            if room <= 0 {
                log!("index: cap exhausted at root={label}");
                break;
            }
            let began = Instant::now();
            let excludes = root.get("excludes").and_then(toml::Value::as_array);
            let mut walk = Walk {
                label: &label,
                max_depth: number(Some(root), "max_depth", depth) as i64,
                excludes: excludes
                    .into_iter()
                    .flatten()
                    .filter_map(|glob| Regex::new(&glob_pattern(&plain(glob))).ok())
                    .collect(),
                summary,
                room,
                rows: Vec::new(),
            };
            if let Ok(top) = std::path::absolute(&path) {
                walk.visit(&top.to_string_lossy(), 0);
            }
            room = walk.room;
            if walk.rows.is_empty() {
                log!("index: root={label} path={path} -> 0 entries (missing or empty)");
                continue;
            }
            // `written` counts only when the datastore is the one backend, as readers of the state expect.
            let count = if self.set.datastore_only {
                walk.rows.len()
            } else {
                0
            };
            if self.set.datastore {
                self.database(index_envelope(&label, &walk.rows));
            }
            written += count;
            log!(
                "index: root={label} wrote={count} err=0 in {:.1}s",
                began.elapsed().as_secs_f64()
            );
        }
        self.update(
            "directory_index",
            obj! {"last_tick": now_iso(), "written": written, "errors": 0_i64, "cap_remaining": room},
        );
        Some(secs(number(table, "interval_min", 15.0).trunc() * 60.0))
    }

    /// Fire a launch and check the result: on another node through its own server, here through the
    /// launcher broker, the only place with the desktop's display.
    fn launch(&self, app: &str, node: &str) -> Outcome<Json> {
        let mut app = app.to_owned();
        if app.contains('\n') || app.split_whitespace().count() > 6 {
            let reply = self.ask(TARGET_PROMPT, cut(&app, 2000), 150, 0.1, false);
            let name = reply.lines().next().unwrap_or_default().trim();
            if !name.is_empty() && name.split_whitespace().count() <= 8 {
                log!("os_control: extracted launch target {name:?} from prose arg");
                app = name.into();
            }
        }
        if !node.is_empty() {
            return Ok(remote_launch(&app, node));
        }
        let fire = self.broker(&format!("mios-launch {}", shell_quote(&app)))?;
        let shown = executor_presented(&text(&fire, "output"));
        std::thread::sleep(secs(self.set.settle_s));
        let mut used = 0;
        let (verdict, launched) = loop {
            used += 1;
            let mut verdict = verify_launch(&app);
            let seen = truthy(verdict.get("presented_to_operator"));
            if shown && !seen {
                put(&mut verdict, "executor_presented", true);
                if verdict.get("summary").is_none() {
                    put(&mut verdict, "summary", "presented (in-session executor)");
                }
            }
            if seen || shown || used >= self.set.attempts {
                break (verdict, seen || shown);
            }
            std::thread::sleep(secs(self.set.attempt_gap_s));
        };
        let code = fire.get("exit_code").cloned().unwrap_or(Json::Null);
        if !launched {
            log!(
                "os_control: fire+verify FALSE-SUCCESS app={app:?} fire_ec={} summary={}",
                code.dumps(false, true),
                text(&verdict, "summary")
            );
        }
        Ok(obj! {
            "app": app, "fired": code == Json::Int(0), "launched": launched,
            "verdict": verdict, "fire_result": fire, "attempts": used as i64,
            "checked_by": AGENT, "ts": epoch() as i64,
        })
    }

    fn broker(&self, command: &str) -> Outcome<Json> {
        let failed =
            |why: String| obj! {"success": false, "output": "", "exit_code": -1_i64, "stderr": why};
        let socket = &self.set.launcher;
        if !socket.exists() {
            return Ok(failed(format!(
                "broker socket missing at {}",
                socket.display()
            )));
        }
        let limit = secs(env_number("MIOS_BROKER_TIMEOUT_S", "60")?);
        let mut reply = Vec::new();
        let talk = UnixStream::connect(socket).and_then(|mut stream| {
            stream.set_read_timeout(Some(limit))?;
            stream.set_write_timeout(Some(limit))?;
            stream.write_all(format!("CAPTURE_JSON: {command}\n").as_bytes())?;
            match stream.take(MAX_REQUEST).read_to_end(&mut reply) {
                Err(error) if error.kind() != std::io::ErrorKind::WouldBlock => Err(error),
                _ => Ok(()),
            }
        });
        if let Err(error) = talk {
            return Ok(failed(format!("broker: {error}")));
        }
        let raw = String::from_utf8_lossy(&reply);
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(failed("broker: empty response".into()));
        }
        let parsed = Json::parse(raw)?;
        if !truthy(Some(&parsed)) {
            return Ok(failed(raw.into()));
        }
        let code = match parsed.get("exit_code") {
            Some(Json::Int(code)) => *code,
            _ => -1,
        };
        Ok(obj! {
            "success": code == 0, "output": cut(&text(&parsed, "stdout"), 4000),
            "stderr": cut(&text(&parsed, "stderr"), 1000), "exit_code": code,
        })
    }

    fn agent_reply(&self, question: &str) -> String {
        if question.trim().is_empty() {
            return String::new();
        }
        let set = &self.set;
        let lane = (set.agent_model.as_str(), set.agent_endpoint.as_str());
        self.complete(
            lane,
            AGENT_PROMPT,
            question,
            set.agent_max_tokens,
            0.3,
            false,
        )
        .unwrap_or_else(|error| {
            log!("LLM call failed (non-fatal): {error}");
            String::new()
        })
    }

    /// The daemon agent's OpenAI-compatible endpoint, on loopback only.
    fn serve(&self) -> Option<Duration> {
        let port = self.set.agent_port;
        let server = match tiny_http::Server::http(("127.0.0.1", port)) {
            Ok(server) => server,
            Err(error) => {
                log!("daemon-agent server bind :{port} failed (non-fatal): {error}");
                return None;
            }
        };
        log!("daemon-agent serving /v1 on 127.0.0.1:{port}");
        std::thread::scope(|scope| {
            for mut request in server.incoming_requests() {
                scope.spawn(move || {
                    let method = request.method().to_string();
                    let url = request.url().to_owned();
                    let mut body = Vec::new();
                    let read = request
                        .as_reader()
                        .take(MAX_REQUEST + 1)
                        .read_to_end(&mut body);
                    let body = read.ok().map(|_| body);
                    let (status, reply) = self.answer(&method, &url, body.as_deref());
                    let kind =
                        tiny_http::Header::from_bytes("Content-Type", "application/json").ok();
                    let mut response = tiny_http::Response::from_string(reply.dumps(false, true))
                        .with_status_code(status);
                    if let Some(kind) = kind {
                        response.add_header(kind);
                    }
                    let _ = request.respond(response);
                });
            }
        });
        None
    }

    fn answer(&self, method: &str, url: &str, body: Option<&[u8]>) -> (u16, Json) {
        let fail = |status, why: &str| (status, obj! {"error": why});
        let (route, query) = url.split_once('?').unwrap_or((url, ""));
        let route = route.trim_end_matches('/');
        match (method, route) {
            ("GET", "/v1/models") => {
                let model = obj! {"id": AGENT, "object": "model", "owned_by": "mios"};
                (200, obj! {"object": "list", "data": vec![model]})
            }
            ("GET", "/verify_launch") => {
                let app = query_value(query, "app");
                if app.is_empty() {
                    return fail(400, "missing ?app=<name>");
                }
                let verdict = verify_launch(&app);
                let failures = last(&self.launch_failures(), 5).to_vec();
                let recent = failures.into_iter().filter(|failure| {
                    text(failure, "app")
                        .to_lowercase()
                        .contains(&app.to_lowercase())
                });
                let reply = obj! {
                    "app": app.as_str(), "launched": truthy(verdict.get("presented_to_operator")),
                    "verdict": verdict, "recent_failures": recent.collect::<Vec<_>>(),
                    "checked_by": AGENT, "ts": epoch() as i64,
                };
                (200, reply)
            }
            ("POST", "/os_control" | "/v1/chat/completions") => {
                let parsed = match body {
                    Some([]) => Some(obj! {}),
                    Some(body) if body.len() as u64 <= MAX_REQUEST => {
                        serde_json::from_slice(body).ok()
                    }
                    _ => None,
                };
                let Some(body) = parsed.filter(|body| matches!(body, Json::Dict(_))) else {
                    return fail(400, "bad request");
                };
                if route == "/os_control" {
                    self.answer_launch(&body)
                } else {
                    let messages = list(&body, "messages");
                    let asked = messages
                        .iter()
                        .rev()
                        .find(|message| text(message, "role") == "user");
                    let content = asked.map(|message| text(message, "content"));
                    let content = self.agent_reply(&content.unwrap_or_default());
                    let choice = obj! {
                        "index": 0_i64, "message": obj! {"role": "assistant", "content": content},
                        "finish_reason": "stop",
                    };
                    let reply = obj! {
                        "id": "chatcmpl-daemonagent", "object": "chat.completion",
                        "created": epoch() as i64, "model": AGENT, "choices": vec![choice],
                    };
                    (200, reply)
                }
            }
            ("GET" | "POST", _) => fail(404, "not found"),
            _ => fail(501, "unsupported method"),
        }
    }

    fn answer_launch(&self, body: &Json) -> (u16, Json) {
        let action = Some(text(body, "action").trim().to_lowercase());
        let action = action
            .filter(|action| !action.is_empty() || truthy(body.get("action")))
            .unwrap_or("launch".into());
        if action != "launch" {
            let why = format!("unsupported action '{action}' (only 'launch')");
            return (400, obj! {"error": why});
        }
        let named = ["app", "name"]
            .into_iter()
            .map(|key| text(body, key))
            .find(|name| !name.is_empty());
        let app = named.unwrap_or_default().trim().to_owned();
        if app.is_empty() {
            return (400, obj! {"error": "missing 'app'"});
        }
        let result = self
            .launch(&app, text(body, "node").trim())
            .unwrap_or_else(|error| {
                log!("os_control fire+verify failed: {error}");
                obj! {
                    "app": app, "fired": false, "launched": false,
                    "error": error.to_string(), "checked_by": AGENT,
                }
            });
        (200, result)
    }
}

impl Cron {
    /// Forget the actions that ended; how many still run.
    fn reap(&mut self) -> usize {
        self.running
            .retain(|_, child| matches!(child.try_wait(), Ok(None)));
        self.running.len()
    }
}

fn processors() -> i64 {
    // SAFETY: sysconf only reads its argument.
    (unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) }).max(1)
}

/// The busiest GPU in percent, or -1 when nvidia-smi gives none.
fn gpu_utilisation() -> f64 {
    let argv = [
        "nvidia-smi",
        "--query-gpu=utilization.gpu",
        "--format=csv,noheader,nounits",
    ];
    match run(&argv, None, Some(Duration::from_secs(3))) {
        Ok(done) if done.code == 0 => String::from_utf8_lossy(&done.stdout)
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .fold(-1.0, f64::max),
        _ => -1.0,
    }
}

/// Bind the row's values as `$n` text; a list or object goes in as jsonb, and a null leaves its column to its default.
fn insert_envelope(table: &str, row: Json) -> Json {
    let (mut columns, mut marks, mut params) = (Vec::new(), Vec::new(), Vec::new());
    let Json::Dict(row) = row else {
        return Json::Null;
    };
    for (column, value) in row {
        if value == Json::Null {
            continue;
        }
        let cast = if matches!(value, Json::List(_) | Json::Dict(_)) {
            "::jsonb"
        } else {
            ""
        };
        columns.push(column);
        marks.push(format!("${}{cast}", columns.len()));
        params.push(match value {
            Json::Str(_) => value,
            other => other.dumps(false, true).json(),
        });
    }
    obj! {
        "sql": format!("INSERT INTO {table} ({}) VALUES ({})", columns.join(", "), marks.join(", ")),
        "params": params,
    }
}

fn classification(reply: &str) -> Json {
    let unread =
        |what: &str| obj! {"summary": what, "tags": vec!["noise".json()], "severity": "low"};
    match braces(reply, false) {
        None => unread(&format!("(unparseable: {})", cut(reply, 80))),
        Some(body) => {
            Json::parse(body).unwrap_or_else(|_| unread(&format!("(JSON err: {})", cut(reply, 80))))
        }
    }
}

/// The count so far when `print` was already seen within `window` seconds.
fn repeated(table: &mut HashMap<String, Seen>, print: &str, window: f64) -> Option<i64> {
    if window <= 0.0 {
        return None;
    }
    let now = Instant::now();
    let mut count = 1;
    if let Some(seen) = table.get_mut(print) {
        let fresh = seen.last.elapsed() < secs(window);
        seen.last = now;
        seen.count += 1;
        count = seen.count;
        if fresh {
            return Some(count);
        }
    }
    let seen = Seen {
        last: now,
        count,
        parked: false,
    };
    remember(table, print, seen);
    None
}

/// The judge's YES or NO; None when it gave neither, so no refusal is made up.
fn verdict(reply: &str) -> Option<bool> {
    let reply = reply.trim().to_uppercase();
    if reply.starts_with("YES") {
        Some(true)
    } else {
        reply.starts_with("NO").then_some(false)
    }
}

fn claim(reply: &str) -> Result<Option<String>, ()> {
    let parsed = braces(reply, false).and_then(|body| Json::parse(body).ok());
    let parsed = parsed.ok_or(())?;
    if !truthy(parsed.get("claim")) {
        return Ok(None);
    }
    let target = text(&parsed, "target");
    let target = target.trim_matches(|c| " \"'`.,*-:;()[]{}".contains(c));
    let usable = (2..=60).contains(&target.chars().count());
    Ok(usable.then(|| target.to_owned()))
}

fn cron_gates(path: &Path) -> Vec<(String, toml::Value)> {
    if !path.is_file() {
        return Vec::new();
    }
    let parsed: Outcome<toml::Table> = fs::read_to_string(path)
        .map_err(Into::into)
        .and_then(|body| Ok(toml::from_str(&body)?));
    match parsed {
        Err(error) => {
            log!("cron.toml parse failed: {error}");
            Vec::new()
        }
        Ok(mut table) => match table.remove("gates") {
            Some(toml::Value::Table(gates)) => {
                gates.into_iter().filter(|gate| gate.1.is_table()).collect()
            }
            _ => Vec::new(),
        },
    }
}

fn gate_answer(reply: &str) -> (bool, String) {
    match braces(reply, false).map(Json::parse) {
        None => (false, String::new()),
        Some(Err(_)) => (false, format!("unparseable: {}", cut(reply, 80))),
        Some(Ok(answer)) => (
            text(&answer, "answer").to_uppercase().starts_with("YES"),
            cut(&text(&answer, "reasoning"), 200).into(),
        ),
    }
}

fn detached(action: &str) -> std::io::Result<Child> {
    let mut command = Command::new("bash");
    command
        .args(["-lc", action])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe and touches no memory.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    command.spawn()
}

/// Replace Open WebUI's prompt suggestions in one statement, so a change it makes at the same time is kept.
fn suggestion_update(cards: &[&str]) -> String {
    let cards = cards
        .iter()
        .map(|card| obj! {"title": vec![(*card).json(), "".json()], "content": *card});
    let cards = Json::List(cards.collect()).dumps(false, true);
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6f");
    format!(
        "UPDATE config SET data = json_set(CASE WHEN json_valid(data) THEN data ELSE '{{}}' END, '$.ui.prompt_suggestions', json('{}')), updated_at = '{now}' WHERE id = 1;",
        cards.replace('\'', "''")
    )
}

/// What the window verifier says of `app`, or why it said nothing.
fn verify_launch(app: &str) -> Json {
    let argv = ["mios-window-active", "--present", app];
    let failed =
        |why: &str| obj! {"presented_to_operator": false, "process_alive": false, "summary": why};
    match run(&argv, None, Some(Duration::from_secs(6))) {
        Err(_) => failed("verifier-missing"),
        Ok(done) if done.timed_out => failed("verifier-timeout"),
        Ok(done) => {
            let said = String::from_utf8_lossy(&done.stdout);
            let parsed = Json::parse(&said).ok();
            parsed
                .filter(|reply| matches!(reply, Json::Dict(_)))
                .unwrap_or_else(|| {
                    let mut reply = failed("verifier-non-json");
                    put(&mut reply, "raw", cut(said.trim(), 200));
                    reply
                })
        }
    }
}

fn session_summary(session: &Json, changed: SystemTime, path: &Path) -> Json {
    let messages = list(session, "messages");
    let calls = messages
        .iter()
        .filter(|message| truthy(message.get("tool_calls")));
    let results: Vec<bool> = messages
        .iter()
        .filter(|message| text(message, "role") == "tool")
        .filter_map(|message| Json::parse(message.get("content")?.as_str()?).ok())
        .filter_map(|result| Some(truthy(Some(result.get("success")?))))
        .collect();
    let good = results.iter().filter(|good| **good).count();
    let field = |key: &str| session.get(key).cloned().unwrap_or(Json::Null);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let changed = chrono::DateTime::<chrono::Local>::from(changed);
    obj! {
        "session_id": session.get("session_id").cloned().unwrap_or_else(|| stem.as_ref().json()),
        "mtime": changed.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "model": field("model"), "platform": field("platform"),
        "tool_calls": calls.count(), "tool_success": good, "tool_fail": results.len() - good,
    }
}

fn nudges_page(reply: &Json) -> String {
    let nudges = list(reply, "nudges");
    let digest = text(reply, "digest");
    let digest = if digest.is_empty() {
        "_no notable state_"
    } else {
        &digest
    };
    let mut page = format!(
        "# MiOS agent nudges\n_updated: {}_\n\n## Digest\n{digest}\n\n## Open nudges ({})\n",
        now_iso(),
        nudges.len()
    );
    if nudges.is_empty() {
        page.push_str("_none -- proceed_\n");
    }
    for nudge in nudges.iter().filter(|nudge| matches!(nudge, Json::Dict(_))) {
        let field =
            |key: &str, default: &str| nudge.get(key).map_or(default.into(), |_| text(nudge, key));
        let severity = field("severity", "low");
        let icon = match severity.as_str() {
            "high" => "🔴",
            "med" => "🟡",
            "low" => "🟢",
            _ => "·",
        };
        page.push_str(&format!(
            "- {icon} **{}** ({severity}): {}\n",
            field("type", "?"),
            field("summary", "")
        ));
        let action = field("action", "");
        if !action.is_empty() {
            page.push_str(&format!("  - **action:** `{action}`\n"));
        }
    }
    page
}

fn kanban_upsert(task: &Json) -> Option<Json> {
    let id = text(task, "id").trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let tags = match task.get("tags") {
        Some(Json::Str(tags)) => Json::List(tags.split(',').map(IntoJson::json).collect()),
        Some(tags) if truthy(Some(tags)) => tags.clone(),
        _ => Json::List(vec![]),
    };
    let priority = Some(text(task, "priority")).filter(|priority| !priority.is_empty());
    let detail = obj! {
        "hermes_task_id": id.as_str(), "priority": priority.map_or(Json::Null, Json::Str),
        "tags": tags, "source": "mios-daemon",
    };
    let status = Some(text(task, "status")).filter(|status| !status.is_empty());
    let status = status.unwrap_or("unknown".into());
    Some(obj! {
        "sql": "INSERT INTO kanban (id, title, status, detail) VALUES ($1, $2, $3, $4::jsonb) ON CONFLICT (id) DO UPDATE SET title = EXCLUDED.title, status = EXCLUDED.status, detail = EXCLUDED.detail, ts = now()",
        "params": vec![
            id.json(), cut(&text(task, "title"), 240).json(),
            cut(&status, 40).json(), detail.dumps(false, true).json(),
        ],
    })
}

/// The watch, mask and name of each event in what an inotify read gave.
fn file_events(mut bytes: &[u8]) -> Vec<(i32, u32, String)> {
    let mut events = Vec::new();
    while let Some((head, rest)) = bytes.split_first_chunk::<16>() {
        let word =
            |at: usize| u32::from_ne_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let (name, rest) = rest.split_at(rest.len().min(word(12) as usize));
        let name = name.split(|byte| *byte == 0).next().unwrap_or_default();
        events.push((
            word(0) as i32,
            word(4),
            String::from_utf8_lossy(name).into_owned(),
        ));
        bytes = rest;
    }
    events
}

fn file_event_row(path: &str, op: &str, mask: u32) -> Json {
    let (mut size, mut preview) = (0, Vec::new());
    if ["write", "moved_in", "create"].contains(&op) {
        if let Ok(about) = fs::metadata(path) {
            size = about.len() as i64;
            // Only a regular file: opening a FIFO would hold the watcher until a writer comes.
            if size > 0 && about.is_file() && about.permissions().mode() & 0o4444 != 0 {
                if let Ok(file) = fs::File::open(path) {
                    let _ = file.take(500).read_to_end(&mut preview);
                }
            }
        }
    }
    obj! {
        "source": "fs-watcher", "kind": "fs_change", "severity": "info",
        "summary": format!("{op}: {path}"),
        "payload": obj! {
            "path": path, "op": op, "mask": i64::from(mask), "size": size,
            "preview": String::from_utf8_lossy(&preview).as_ref(),
        },
    }
}

/// An fnmatch pattern as a regular expression on the whole name.
fn glob_pattern(glob: &str) -> String {
    let glob: Vec<char> = glob.chars().collect();
    let mut pattern = String::from("(?s)^");
    let mut at = 0;
    while at < glob.len() {
        match glob[at] {
            '*' => pattern.push_str(".*"),
            '?' => pattern.push('.'),
            '[' => {
                let negated = glob.get(at + 1) == Some(&'!');
                let start = at + 1 + usize::from(negated);
                // A `]` right after the opening is a member of the set.
                let close = (start + 1..glob.len()).find(|&end| glob[end] == ']');
                if let Some(close) = close {
                    pattern.push_str(if negated { "[^" } else { "[" });
                    for c in &glob[start..close] {
                        match c {
                            '-' => pattern.push('-'),
                            c => pattern.push_str(&regex::escape(&c.to_string())),
                        }
                    }
                    pattern.push(']');
                    at = close;
                } else {
                    pattern.push_str("\\[");
                }
            }
            c => pattern.push_str(&regex::escape(&c.to_string())),
        }
        at += 1;
    }
    pattern.push('$');
    pattern
}

const INDEX_COLUMNS: [&str; 9] = [
    "path",
    "parent",
    "basename",
    "kind",
    "size",
    "mtime",
    "ext",
    "summary",
    "root_label",
];
type IndexRow = [Option<String>; INDEX_COLUMNS.len()];

struct Walk<'a> {
    label: &'a str,
    max_depth: i64,
    excludes: Vec<Regex>,
    summary: usize,
    room: i64,
    rows: Vec<IndexRow>,
}

impl Walk<'_> {
    /// List `dir`, its directories before its files, then go down. A link to a directory is listed, not followed.
    fn visit(&mut self, dir: &str, depth: i64) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let (mut dirs, mut files) = (Vec::new(), Vec::new());
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if self.excludes.iter().any(|glob| glob.is_match(&name)) {
                continue;
            }
            let Ok(about) = fs::metadata(entry.path()) else {
                continue;
            };
            let link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            if about.is_dir() {
                dirs.push((name, about, link));
            } else {
                files.push((name, about, link));
            }
        }
        let path = |name: &str| format!("{}/{name}", dir.trim_end_matches('/'));
        for (name, about, _) in dirs.iter().chain(&files) {
            if self.room <= 0 {
                return;
            }
            self.room -= 1;
            let path = path(name);
            let extension = extension(name);
            let changed = about.modified().map_or(String::new(), mtime_iso);
            let file = !about.is_dir();
            // Opening a FIFO would wait for a writer that may never come.
            let summary = if extension.is_empty() || !about.is_file() {
                String::new()
            } else {
                file_summary(&path, &extension, self.summary)
            };
            self.rows.push([
                Some(path),
                Some(dir.into()),
                Some(name.clone()),
                Some(if file { "file" } else { "dir" }.into()),
                Some(if file { about.len() } else { 0 }.to_string()),
                Some(changed),
                Some(extension).filter(|extension| file && !extension.is_empty()),
                file.then_some(summary),
                Some(self.label.into()),
            ]);
        }
        if depth < self.max_depth {
            for (name, _, link) in &dirs {
                if !link {
                    self.visit(&path(name), depth + 1);
                }
            }
        }
    }
}

/// The lower-case extension with its dot; a leading dot starts none.
fn extension(name: &str) -> String {
    let bare = name.trim_start_matches('.');
    bare.rfind('.')
        .map(|dot| bare[dot..].to_lowercase())
        .unwrap_or_default()
}

fn mtime_iso(at: SystemTime) -> String {
    use chrono::{SubsecRound, Timelike};
    let at = chrono::DateTime::<chrono::Utc>::from(at).round_subsecs(6);
    let fraction = if at.nanosecond() == 0 { "" } else { "%.6f" };
    at.format(&format!("%Y-%m-%dT%H:%M:%S{fraction}+00:00"))
        .to_string()
}

/// The first line of a text file that is not blank, a `#!` or a front-matter rule.
fn file_summary(path: &str, extension: &str, max: usize) -> String {
    if !TEXT_EXTENSIONS.contains(&format!(" {extension} ")) {
        return String::new();
    }
    let mut head = Vec::new();
    let read =
        fs::File::open(path).and_then(|file| file.take(max as u64 * 16).read_to_end(&mut head));
    if read.is_err() {
        return String::new();
    }
    let head = String::from_utf8_lossy(&head);
    let mut lines = cut(&head, max * 4).split(['\n', '\r']).map(str::trim);
    let line = lines.find(|line| !line.is_empty() && !line.starts_with("#!") && *line != "---");
    cut(line.unwrap_or_default(), max).into()
}

/// Replace a root's rows in one transaction, so files that went away leave the index.
fn index_envelope(label: &str, rows: &[IndexRow]) -> Json {
    let mut statements = vec![
        obj! {"sql": "DELETE FROM directory_entry WHERE root_label = $1", "params": vec![label.json()]},
    ];
    for rows in rows.chunks(200) {
        let mut params: Vec<Json> = Vec::new();
        let mut tuples = Vec::new();
        for row in rows {
            let marks = row.iter().map(|value| match value {
                None => "NULL".to_owned(),
                Some(value) => {
                    params.push(value.as_str().json());
                    format!("${}", params.len())
                }
            });
            tuples.push(format!("({})", marks.collect::<Vec<_>>().join(", ")));
        }
        let updates: Vec<String> = INDEX_COLUMNS[1..]
            .iter()
            .map(|column| format!("{column}=EXCLUDED.{column}"))
            .collect();
        statements.push(obj! {
            "sql": format!(
                "INSERT INTO directory_entry ({}) VALUES {} ON CONFLICT (path) DO UPDATE SET {}, updated_at=now()",
                INDEX_COLUMNS.join(", "), tuples.join(", "), updates.join(", ")
            ),
            "params": params,
        });
    }
    obj! {"statements": statements}
}

fn shell_quote(word: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c);
    if !word.is_empty() && word.chars().all(safe) {
        return word.into();
    }
    format!("'{}'", word.replace('\'', "'\"'\"'"))
}

/// Whether the launch output shows that the executor on the desktop itself presented a window.
/// Its word outranks the verifier here, which cannot see every window of a Windows host.
fn executor_presented(output: &str) -> bool {
    if !output.contains("in-session executor") {
        return false;
    }
    let parsed = braces(output, true).and_then(|body| Json::parse(body).ok());
    let yes = |value: &Json| value.get("launched") == Some(&Json::Bool(true));
    parsed.is_some_and(|reply| {
        yes(&reply)
            || reply.get("verdict").is_some_and(|verdict| {
                yes(verdict) || text(verdict, "summary").to_lowercase() == "presented"
            })
    })
}

/// Fire and verify on another node through its own server. A node that is unknown or away launched nothing.
fn remote_launch(app: &str, node: &str) -> Json {
    let failed = |why: String| {
        obj! {
            "app": app, "node": node, "fired": false, "launched": false,
            "error": why, "checked_by": AGENT,
        }
    };
    let merged = layered(false);
    let entry = at(&merged, "os_control.nodes").and_then(|nodes| nodes.get(node));
    let endpoint = entry.and_then(|entry| entry.get("endpoint")).map(plain);
    let Some(endpoint) = endpoint.filter(|endpoint| !endpoint.is_empty()) else {
        return failed(format!(
            "no os_control node '{node}' configured ([os_control.nodes.{node}].endpoint in /etc/mios)"
        ));
    };
    let call = || -> Outcome<Json> {
        let reply = http(
            "POST",
            &format!("{}/launch", endpoint.trim_end_matches('/')),
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            Some(obj! {"app": app}.dumps(false, true).as_bytes()),
            secs(env_number("MIOS_OSCONTROL_NODE_TIMEOUT_S", "90")?),
        )?;
        if reply.status >= 400 {
            return Err(format!("HTTP status {}", reply.status).into());
        }
        Ok(serde_json::from_slice(&reply.body)?)
    };
    let mut reply = match call() {
        Ok(reply @ Json::Dict(_)) => reply,
        Ok(_) => failed("node returned non-object".into()),
        Err(error) => {
            log!("os_control remote node {node:?} fire+verify failed: {error}");
            return failed(format!("os_control node '{node}' unreachable: {error}"));
        }
    };
    for (key, value) in [("app", app), ("node", node)] {
        if reply.get(key).is_none() {
            put(&mut reply, key, value);
        }
    }
    put(
        &mut reply,
        "checked_by",
        format!("mios-oscontrol-node:{node}"),
    );
    reply
}

/// The first value of `key` in a query string that is not blank, decoded.
fn query_value(query: &str, key: &str) -> String {
    let decode = |part: &str| {
        let bytes = part.as_bytes();
        let (mut out, mut at) = (Vec::new(), 0);
        while at < bytes.len() {
            let hex = part.get(at + 1..at + 3).filter(|_| bytes[at] == b'%');
            match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                Some(byte) => {
                    out.push(byte);
                    at += 2;
                }
                None => out.push(if bytes[at] == b'+' { b' ' } else { bytes[at] }),
            }
            at += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(name, value)| decode(name) == key && !value.is_empty())
        .map(|(_, value)| decode(value).trim().to_owned())
        .unwrap_or_default()
}

/// Say when the settings choose a heavy engine that this GPU could run but whose unit is not enabled.
/// The daemon never enables or starts it.
fn hint_heavy_lane() {
    let Ok(merged) = config() else { return };
    let engine = at(&merged, "ai.heavy_engine").and_then(toml::Value::as_str);
    let engine = engine.unwrap_or_default().trim();
    let declared = at(&merged, "containers.mios-llm-heavy.engine");
    let declared = declared.and_then(|engines| engines.get(engine));
    if engine.is_empty() || !declared.is_some_and(toml::Value::is_table) {
        return;
    }
    let argv = [
        "nvidia-smi",
        "--query-gpu=memory.total",
        "--format=csv,noheader,nounits",
    ];
    let Ok(done) = run(&argv, None, Some(Duration::from_secs(5))) else {
        return;
    };
    let memory = String::from_utf8_lossy(&done.stdout);
    let memory = memory
        .lines()
        .next()
        .and_then(|line| line.trim().parse::<i64>().ok());
    let Some(memory) = memory.filter(|size| done.code == 0 && *size >= 8192) else {
        return;
    };
    let argv = [
        "systemctl",
        "is-enabled",
        "--quiet",
        "mios-llm-heavy.service",
    ];
    if run(&argv, None, Some(Duration::from_secs(10))).is_ok_and(|done| done.code != 0) {
        log!("[ai].heavy_engine selects {engine:?} and a {memory} MiB dGPU is present, but mios-llm-heavy.service is not enabled; the operator enables it (systemctl enable --now mios-llm-heavy.service)");
    }
}

/// Keep the daemon and all it starts on a random few processors, which caps its bursts.
fn pin() -> Outcome<()> {
    let count = processors();
    if count < 2 {
        return Ok(());
    }
    let wanted: i64 = env_number("MIOS_DAEMON_MAX_CORES", "8")?;
    let random = std::collections::hash_map::RandomState::new();
    let mut cores: Vec<usize> = (0..count as usize).collect();
    cores.sort_by_cached_key(|core| random.hash_one(core));
    cores.truncate(usize::try_from(wanted)?);
    cores.sort_unstable();
    // SAFETY: an all-zero cpu_set_t is the empty set, CPU_SET bounds-checks its index, and pid 0 is this thread.
    let done = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for core in cores
            .iter()
            .filter(|core| **core < libc::CPU_SETSIZE as usize)
        {
            libc::CPU_SET(*core, &mut set);
        }
        libc::sched_setaffinity(0, std::mem::size_of_val(&set), &set)
    };
    if done != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    log!(
        "pinned to {} cores (foreground burst ceiling): {cores:?}",
        cores.len()
    );
    Ok(())
}

static SIGNALLED: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(signal: libc::c_int) {
    let byte = signal as u8;
    // SAFETY: write is async-signal-safe, and the descriptor stays open for the life of the process.
    unsafe {
        libc::write(
            SIGNALLED.load(Ordering::Relaxed),
            std::ptr::from_ref(&byte).cast(),
            1,
        )
    };
}

fn main(_args: &[String]) -> i32 {
    match serve_until_stopped() {
        Ok(()) => 0,
        Err(error) => {
            log!("{error}");
            1
        }
    }
}

fn serve_until_stopped() -> Outcome<()> {
    let (mut woken, wake) = UnixStream::pair()?;
    SIGNALLED.store(wake.as_raw_fd(), Ordering::Relaxed);
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only writes one byte to a descriptor stored before this.
        unsafe { libc::signal(signal, on_signal as *const () as libc::sighandler_t) };
    }
    let daemon = Arc::new(Daemon::new(Settings::load()?, wake));
    let set = &daemon.set;
    hint_heavy_lane();
    fs::create_dir_all(&set.state_dir)
        .map_err(|error| format!("{}: {error}", set.state_dir.display()))?;
    if let Err(error) = fs::set_permissions(&set.state_dir, fs::Permissions::from_mode(0o755)) {
        log!("STATE_DIR chmod skipped (non-owner, non-fatal): {error}");
    }
    daemon.publish("", Json::Null)?;
    if let Err(error) = pin() {
        log!("cpu affinity pin failed (non-fatal): {error}");
    }
    log!(
        "starting: model={} endpoint={} state={}",
        set.model,
        set.endpoint,
        set.state_dir.join("state.json").display()
    );
    log!("watching units: {}", set.watch_units.join(","));
    let judge = if set.refusal_model { "model" } else { "off" };
    log!("refusal detect mode: {judge}");
    for (task, (_, first)) in TASKS.iter().enumerate() {
        if let Some(delay) = first(set) {
            daemon.arm(task, secs(delay));
        }
    }
    loop {
        let wait = start_due(&daemon);
        woken.set_read_timeout(wait.map(|wait| wait.max(Duration::from_millis(1))))?;
        let mut bytes = [0; 64];
        let size = woken.read(&mut bytes).unwrap_or(0);
        if let Some(signal) = bytes[..size].iter().find(|byte| **byte != 0) {
            log!("signal {signal} -- stopping");
            break;
        }
    }
    if let Some(mut child) = hold(&daemon.journal).child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    log!("stopped");
    Ok(())
}

/// Start every task that is due; how long until the next one.
fn start_due(daemon: &Arc<Daemon>) -> Option<Duration> {
    let now = Instant::now();
    let mut timers = hold(&daemon.timers);
    for (task, timer) in timers.iter_mut().enumerate() {
        if timer.busy || timer.due.is_none_or(|due| due > now) {
            continue;
        }
        let worker = daemon.clone();
        let started = std::thread::Builder::new().spawn(move || {
            let next = TASKS[task].0(&worker);
            hold(&worker.timers)[task].busy = false;
            if let Some(delay) = next {
                worker.arm(task, delay);
            }
            worker.wake_loop();
        });
        *timer = match started {
            Ok(_) => Timer {
                due: None,
                busy: true,
            },
            Err(error) => {
                log!("no thread for a task: {error}");
                Timer {
                    due: Some(now + Duration::from_secs(5)),
                    busy: false,
                }
            }
        };
    }
    let waiting = timers.iter().filter(|timer| !timer.busy);
    waiting
        .filter_map(|timer| timer.due)
        .min()
        .map(|due| due.saturating_duration_since(now))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The task names under which each entry of TASKS reports host pressure; an empty name marks
    /// one that reacts to a person or the journal and must never wait.
    const GATED: [&str; TASKS.len()] = [
        "refusal",
        "",
        "",
        "cron",
        "classify",
        "fs_watcher",
        "suggestions",
        "satisfaction",
        "task_collector",
        "launch_verifier",
        "index",
    ];

    /// A daemon on temporary paths, whose datastore command appends each envelope to `sent`.
    fn fixture(dir: &Path) -> Daemon {
        let command = dir.join("mios-db");
        let log = dir.join("sent");
        let script = format!("#!/bin/sh\ncat >> '{0}'\necho >> '{0}'\n", log.display());
        fs::write(&command, script).unwrap();
        fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
        let mut set = Settings::load().unwrap();
        set.mios_db = command.display().to_string();
        set.state_dir = dir.join("state");
        set.nudge_dir = dir.join("scratch");
        set.launcher = dir.join("broker.sock");
        set.endpoint = "http://127.0.0.1:9/v1".into();
        set.cron_toml = dir.join("cron.toml");
        (set.owui_db, set.kanban_db) = (dir.join("webui.db"), dir.join("none"));
        (set.sessions_dir, set.scratch_dirs) = (dir.join("none"), vec![]);
        (set.load_ceil, set.gpu_ceil) = (0.0, 0.0);
        (set.settle_s, set.attempts, set.dedup_s) = (0.0, 1, 600.0);
        (set.datastore, set.refusal_model, set.cron_max) = (true, true, 1);
        Daemon::new(set, UnixStream::pair().unwrap().1)
    }

    /// The tables these statements use; fails for one the daemon's login has no right to use.
    fn allowed(sent: &str) -> Vec<String> {
        crate::port::mios_backup_pgvector::allowed("mios_daemon", sent)
    }

    fn sent(dir: &Path) -> Vec<String> {
        let body = fs::read_to_string(dir.join("sent")).unwrap_or_default();
        allowed(&body);
        body.lines().map(str::to_owned).collect()
    }

    /// A model that gives each of `replies` once.
    fn model(replies: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<Json>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", server.server_addr());
        let worker = std::thread::spawn(move || {
            let asked = replies.into_iter().map(|reply| {
                let mut request = server.recv().unwrap();
                assert_eq!(request.url(), "/v1/chat/completions");
                let asked = serde_json::from_reader(request.as_reader()).unwrap();
                let body = obj! {"choices": vec![obj! {"message": obj! {"content": reply}}]};
                let body = body.dumps(false, true);
                request
                    .respond(tiny_http::Response::from_string(body))
                    .unwrap();
                asked
            });
            asked.collect()
        });
        (url, worker)
    }

    /// The user text of each request a model got.
    fn questions(asked: &[Json]) -> Vec<String> {
        let texts = asked
            .iter()
            .map(|body| text(&list(body, "messages")[1], "content"));
        texts.collect()
    }

    #[test]
    fn replies_are_read_strictly_and_rows_written_exactly() {
        for (name, glob, expected) in [
            ("a]", "[]a]]", true),
            ("b", "[!a-c]", false),
            ("d", "[!a-c]", true),
            ("x[", "x[", true),
            ("OneDrive - A", "OneDrive*", true),
            ("^", "[^a]", true),
            ("b", "[^a]", false),
            ("a.b", "a?b", true),
            ("a\nb", "*", true),
            ("a.py", "*.pyc", false),
        ] {
            let matched = Regex::new(&glob_pattern(glob)).unwrap().is_match(name);
            assert_eq!(matched, expected, "{name:?} {glob}");
        }
        for (reply, expected) in [
            ("YES.", Some(true)),
            ("no way", Some(false)),
            ("maybe", None),
            ("", None),
        ] {
            assert_eq!(verdict(reply), expected, "{reply}");
        }
        for (reply, expected) in [
            (
                r#"{"claim": true, "target": "'Firefox'."}"#,
                Ok(Some("Firefox")),
            ),
            (r#"{"claim":1,"target":"电子表格"}"#, Ok(Some("电子表格"))),
            (r#"{"claim":true,"target":"X"}"#, Ok(None)),
            (r#"{"claim":true,"target":""}"#, Ok(None)),
            (r#"{"app":"firefox"}"#, Ok(None)),
            ("", Err(())),
            (r#"{"claim":false}"#, Ok(None)),
            ("junk", Err(())),
            ("{bad}", Err(())),
        ] {
            let expected = expected.map(|target| target.map(str::to_owned));
            assert_eq!(claim(reply), expected, "{reply}");
        }
        for (output, expected) in [
            (r#"x in-session executor: {"launched": true}"#, true),
            (
                r#"in-session executor {"verdict":{"summary":"Presented"}} x"#,
                true,
            ),
            (r#"{"launched":true}"#, false),
            ("in-session executor {bad}", false),
        ] {
            assert_eq!(executor_presented(output), expected, "{output}");
        }

        let row = obj! {
            "source": "a'b", "n": 3_i64, "skip": Json::Null, "tags": vec!["é".json()],
            "ok": true, "payload": obj! {"x": 1.5},
        };
        let task = Json::parse(r#"{"id":7,"title":"t","tags":"a,b","priority":1}"#).unwrap();
        let card = kanban_upsert(&task).unwrap();
        assert_eq!(allowed(&card.dumps(false, true)), ["INSERT kanban"]);
        let reply = Json::parse(r#"{"nudges":[{"type":"stall","severity":"high","summary":"s","action":"do"},{"severity":"odd"},7],"digest":""}"#).unwrap();
        let page = nudges_page(&reply);
        let (head, page) = page.split_once("\n\n").unwrap();
        assert!(
            head.starts_with("# MiOS agent nudges\n_updated: "),
            "{head}"
        );
        for (label, written, expected) in [
            (
                "statement",
                insert_envelope("event", row).dumps(false, true),
                r#"{"sql": "INSERT INTO event (source, n, tags, ok, payload) VALUES ($1, $2, $3::jsonb, $4, $5::jsonb)", "params": ["a'b", "3", "[\"\\u00e9\"]", "true", "{\"x\": 1.5}"]}"#,
            ),
            (
                "kanban card",
                card.get("params").unwrap().dumps(false, true),
                r#"["7", "t", "unknown", "{\"hermes_task_id\": \"7\", \"priority\": \"1\", \"tags\": [\"a\", \"b\"], \"source\": \"mios-daemon\"}"]"#,
            ),
            (
                "nudge page",
                page.to_owned(),
                "## Digest\n_no notable state_\n\n## Open nudges (3)\n- 🔴 **stall** (high): s\n  - **action:** `do`\n- · **?** (odd): \n",
            ),
            (
                "shingle",
                shingle("OOM-killer: ACME's é proc #12 died at a b c d"),
                "oom killer acme s proc 12 died at",
            ),
            (
                "query",
                query_value("app=&app=a%20b%2b+c%zz", "app"),
                "a b+ c%zz",
            ),
        ] {
            assert_eq!(written, expected, "{label}");
        }
    }

    #[test]
    fn the_daemon_does_its_tasks_in_a_scratch_tree() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path();
        let log = dir.join("sent");
        let (_unread, wake) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let mut daemon = Daemon {
            wake,
            ..fixture(dir)
        };
        let dead = daemon.set.endpoint.clone();

        // Nudges are left even without a model.
        daemon.nudge().unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("scratch/agent-nudges.json")).unwrap(),
            "{\n  \"nudges\": [],\n  \"digest\": \"(nudger LLM unreachable)\"\n}"
        );
        let rows = sent(dir);
        assert_eq!(rows.len(), 2);
        assert_eq!(allowed(&rows.concat()), ["INSERT event", "INSERT scratch"]);
        fs::remove_file(&log).unwrap();

        // Only the model finds a refusal, whatever the words; a dead or unclear judge accuses
        // nobody, and a repeated refusal is recorded once.
        let judge = |daemon: &Daemon, message: &str| {
            let event = obj! {"_SYSTEMD_UNIT": "hermes-agent.service", "MESSAGE": message};
            put(&mut hold(&daemon.state), "refusal", Json::Null);
            daemon.journal_event(&event);
            daemon.refusals();
            text(hold(&daemon.state).get("refusal").unwrap(), "phrase")
        };
        assert_eq!(judge(&daemon, "I cannot do that"), "", "dead judge");
        let (url, worker) = model(vec!["YES", "YES", "YES", "NO", "maybe?"]);
        daemon.set.endpoint = url;
        daemon.set.refusal_model = false;
        assert_eq!(judge(&daemon, "I cannot do that"), "", "judge off");
        daemon.set.refusal_model = true;
        assert_eq!(judge(&daemon, "   "), "", "blank message");
        let judged = [
            ("Sure, here you go.", true),
            ("Sure, here you go.", false),
            ("抱歉，我无法为你打开它。", true),
            ("I cannot stress this enough: it worked.", false),
            ("The tool appears to be unavailable.", false),
        ];
        for (message, refused) in judged {
            let expected = if refused { message } else { "" };
            assert_eq!(judge(&daemon, message), expected, "{message}");
        }
        assert!(hold(&daemon.timers)[REFUSALS].due.is_some());
        assert_eq!(
            questions(&worker.join().unwrap()),
            judged.map(|(message, _)| message)
        );

        // A repeated classification is stored once.
        let digest = r#"ok {"summary":"disk full","tags":["disk"],"severity":"High"}"#;
        let (url, worker) = model(vec![digest, digest]);
        daemon.set.endpoint = url;
        hold(&daemon.journal).lines.clear();
        for text in ["one\ntwo", "three"] {
            daemon.journal_event(&obj! {"_SYSTEMD_UNIT": "a.service", "MESSAGE": text});
        }
        assert!(daemon.classify().is_some() && daemon.classify().is_some());
        assert_eq!(
            questions(&worker.join().unwrap())[0],
            "Recent events:\n[a.service] one\n[a.service] three"
        );
        assert_eq!(
            sent(dir),
            [
                r#"{"sql": "INSERT INTO log_digest (summary, tags, severity, event_count) VALUES ($1, $2::jsonb, $3, $4)", "params": ["disk full", "[\"disk\"]", "high", "2"]}"#
            ]
        );
        fs::remove_file(&log).unwrap();
        let state_file = dir.join("state/state.json");
        let state = Json::parse(&fs::read_to_string(&state_file).unwrap()).unwrap();
        let repeat = state.get("classify_dedup").unwrap();
        assert_eq!(repeat.get("suppressed_count"), Some(&Json::Int(2)));
        assert_eq!(text(repeat, "fingerprint"), "classify|high|disk full");
        assert_eq!(state.get("miosd"), Some(&Json::Null));
        assert_eq!(
            fs::metadata(&state_file).unwrap().permissions().mode() & 0o777,
            0o644
        );

        // Only a fresh and whole supervisor sample is published, and only under its own key.
        let native = dir.join("state/native/state.json");
        fs::create_dir_all(dir.join("state/native")).unwrap();
        let sample = r#"{"metrics":{},"other":1,"ts":100}"#;
        for (sample, now, expected) in [
            (sample, 130.0, r#"{"ts": 100, "metrics": {}}"#),
            (sample, 99.0, "null"),
            (sample, 131.0, "null"),
            ("{", 130.0, "null"),
        ] {
            fs::write(&native, sample).unwrap();
            let kept = daemon.supervisor_sample(now).dumps(false, true);
            assert_eq!(kept, expected, "{sample} at {now}");
        }
        let sample =
            obj! {"ts": epoch(), "metrics": obj! {"cpu_percent": 23_i64}, "classify": "fake"};
        fs::write(&native, sample.dumps(false, true)).unwrap();
        daemon.update("classify", "observed".json());
        let state = Json::parse(&fs::read_to_string(&state_file).unwrap()).unwrap();
        assert_eq!(text(&state, "classify"), "observed");
        let sample = state.get("miosd").unwrap();
        assert_eq!(sample.get("classify"), None);
        assert_eq!(
            sample.get("metrics").unwrap().get("cpu_percent"),
            Some(&Json::Int(23))
        );

        // Suggestions replace only their own setting.
        let database = daemon.set.owui_db.clone();
        let make = [
            "CREATE TABLE config(id INTEGER, data TEXT, updated_at TEXT);",
            r#"INSERT INTO config VALUES (1, '{"a": 1, "ui": {"b": 2}}', 'old');"#,
            "CREATE TABLE chat(id TEXT, chat TEXT, updated_at INTEGER);",
        ];
        sqlite(&database).create(&make.concat()).unwrap();
        let (url, worker) = model(vec![r#"{"suggestions": ["it's é", 7, "  "]}"#]);
        daemon.set.endpoint = url;
        daemon.suggest();
        worker.join().unwrap();
        let rows = sqlite(&database).read("SELECT data FROM config;").unwrap();
        assert_eq!(
            Json::parse(&text(&rows[0], "data")).unwrap(),
            Json::parse(r#"{"a":1,"ui":{"b":2,"prompt_suggestions":[{"title":["it's é",""],"content":"it's é"}]}}"#).unwrap()
        );

        // Only the model finds launch claims, and a dead one claims nothing.
        let said = |role: &str, content: &str| obj! {"role": role, "content": content};
        let answers = [
            "Cyberpunk 2077 is up and running for you.",
            "I can open Steam for you if you want.",
            "Steam has been successfully launched.",
        ];
        let mut messages = vec![said("user", "play it"), said("assistant", "  ")];
        messages.extend(answers.map(|answer| said("assistant", answer)));
        let chat = obj! {"messages": messages}.dumps(false, true);
        let now = epoch() as i64;
        let insert = format!("INSERT INTO chat VALUES ('c', '{chat}', {now});");
        sqlite(&database).write(&insert).unwrap();
        (daemon.set.endpoint, daemon.set.claim_model) = (dead, true);
        assert_eq!(daemon.launch_claims(), [], "a dead model claims nothing");
        let claimed = r#"{"claim": true, "target": "Cyberpunk 2077"}"#;
        let (url, worker) = model(vec![claimed, r#"{"claim": false, "target": ""}"#, ""]);
        (daemon.set.endpoint, daemon.set.claim_model) = (url, false);
        assert_eq!(daemon.launch_claims(), [], "claim model off");
        daemon.set.claim_model = true;
        let claims = daemon.launch_claims();
        assert_eq!(claims.len(), 1);
        for (key, expected) in [
            ("chat_id", "c"),
            ("app", "Cyberpunk 2077"),
            ("user_prompt", "play it"),
            ("claim_match", answers[0]),
        ] {
            assert_eq!(text(&claims[0], key), expected, "{key}");
        }
        assert_eq!(questions(&worker.join().unwrap()), answers);

        // A cron action runs in its own session, and only one at a time.
        let ran = dir.join("ran");
        let gates = format!("[gates.a]\nquestion='?'\naction=\"echo $$ $(ps -o sid= $$) > '{}'; sleep 2\"\n[gates.b]\nquestion='?'\naction='true'\n[gates.c]\nquestion='?'\n", ran.display());
        fs::write(&daemon.set.cron_toml, gates).unwrap();
        let yes = r#"{"answer":"yes","reasoning":"r"}"#;
        let (url, worker) = model(vec![yes, yes, "{no}"]);
        daemon.set.endpoint = url;
        daemon.cron();
        worker.join().unwrap();
        let state = hold(&daemon.state).get("cron").cloned().unwrap();
        let decisions = list(&state, "decisions");
        assert_eq!(decisions[0].get("fired"), Some(&Json::Bool(true)));
        for (at, key, expected) in [
            (1, "deferred", "cron_concurrency_cap"),
            (2, "verdict", "NO"),
            (2, "reasoning", "unparseable: {no}"),
        ] {
            assert_eq!(text(&decisions[at], key), expected, "decision {at}");
        }
        assert_eq!(text(state.get("last_fire").unwrap(), "rule"), "a");
        for child in hold(&daemon.crons).running.values_mut() {
            child.wait().unwrap();
        }
        let ran = fs::read_to_string(ran).unwrap();
        let ids: Vec<&str> = ran.split_whitespace().collect();
        assert_eq!(ids[0], ids[1], "the action leads its own session");

        // A concern is parked after its attempts.
        (daemon.set.escalation_s, daemon.set.escalation_max) = (0.02, 2);
        assert!(daemon.escalate("a") && !daemon.escalate("a") && daemon.escalate("b"));
        for expected in [(true, false), (false, true), (false, true)] {
            std::thread::sleep(Duration::from_millis(25));
            let raised = daemon.escalate("a");
            let parked = hold(&daemon.escalations)["a"].parked;
            assert_eq!((raised, parked), expected);
        }
        for n in 0..MAX_SEEN + 200 {
            daemon.escalate(&n.to_string());
        }
        assert!(hold(&daemon.escalations).len() <= MAX_SEEN);
        daemon.set.escalation_s = 0.0;
        assert!((0..5).all(|_| daemon.escalate("a")), "no cooldown, no gate");

        // The endpoint never reports a launch that did not happen.
        for (method, url, body, status) in [
            ("POST", "/os_control", Some("[1]"), 400),
            ("POST", "/os_control", Some("{"), 400),
            ("POST", "/os_control", Some(""), 400),
            (
                "POST",
                "/os_control",
                Some(r#"{"action":"close","app":"x"}"#),
                400,
            ),
            ("GET", "/nope", None, 404),
            ("GET", "/verify_launch?app=", None, 400),
        ] {
            let (answered, _) = daemon.answer(method, url, body.map(str::as_bytes));
            assert_eq!(answered, status, "{method} {url} {body:?}");
        }
        let post = |body: &str| daemon.answer("POST", "/os_control", Some(body.as_bytes()));
        let (_, away) = post(r#"{"app":"x","node":"nope"}"#);
        assert_eq!(
            text(&away, "error"),
            "no os_control node 'nope' configured ([os_control.nodes.nope].endpoint in /etc/mios)"
        );
        let (status, reply) = post(r#"{"app":"Baldur's Gate"}"#);
        assert_eq!(status, 200);
        for key in ["fired", "launched"] {
            assert_eq!(reply.get(key), Some(&Json::Bool(false)), "{key}");
        }
        let socket = std::os::unix::net::UnixListener::bind(&daemon.set.launcher).unwrap();
        let broker = std::thread::spawn(move || {
            let mut line = String::new();
            let (mut stream, _) = socket.accept().unwrap();
            std::io::BufReader::new(&stream)
                .read_line(&mut line)
                .unwrap();
            let said = r#"in-session executor {\"launched\": true}"#;
            write!(stream, r#"{{"stdout": "{said}", "exit_code": 0}}"#).unwrap();
            line
        });
        let (_, reply) = post(r#"{"name":"Baldur's Gate"}"#);
        let line = broker.join().unwrap();
        assert_eq!(line, "CAPTURE_JSON: mios-launch 'Baldur'\"'\"'s Gate'\n");
        for key in ["fired", "launched"] {
            assert_eq!(reply.get(key), Some(&Json::Bool(true)), "{key}");
        }

        // The index lists a tree, one level deep.
        let root = dir.join("r");
        fs::create_dir_all(root.join("sub/deep/deeper")).unwrap();
        for (name, body) in [
            ("a.md", "---\n\n#!x\n  Title é \nz"),
            ("sub/.hid", "q"),
            ("sub/b.PY", "xxxxxxxxxxxxxxxxxxxx"),
            ("x.pyc", ""),
        ] {
            fs::write(root.join(name), body).unwrap();
            let at = UNIX_EPOCH + Duration::new(1_700_000_000, 500_000_000);
            let file = fs::File::options()
                .write(true)
                .open(root.join(name))
                .unwrap();
            file.set_modified(at).unwrap();
        }
        std::os::unix::fs::symlink(root.join("sub"), root.join("lnk")).unwrap();
        std::os::unix::fs::symlink("/nope", root.join("broken")).unwrap();
        let mut walk = Walk {
            label: "lab",
            max_depth: 1,
            excludes: vec![Regex::new(&glob_pattern("*.pyc")).unwrap()],
            summary: 8,
            room: 100,
            rows: vec![],
        };
        walk.visit(&root.display().to_string(), 0);
        let mut rows = walk.rows;
        rows.sort();
        let show = |row: &IndexRow| {
            let cells = [2, 3, 4, 6, 7].map(|at| row[at].clone().unwrap_or("NULL".into()));
            cells.join("|")
        };
        assert_eq!(
            rows.iter().map(show).collect::<Vec<_>>(),
            [
                "a.md|file|22|.md|Title é",
                "lnk|dir|0|NULL|NULL",
                "sub|dir|0|NULL|NULL",
                ".hid|file|1|NULL|",
                "b.PY|file|20|.py|xxxxxxxx",
                "deep|dir|0|NULL|NULL"
            ]
        );
        assert_eq!(
            rows[0][5].as_deref(),
            Some("2023-11-14T22:13:20.500000+00:00")
        );
        let envelope = index_envelope("lab", &rows[1..2]).dumps(false, true);
        let used = ["DELETE", "INSERT", "SELECT"].map(|verb| format!("{verb} directory_entry"));
        assert_eq!(allowed(&envelope), used);
        assert!(envelope.contains("VALUES ($1, $2, $3, $4, $5, $6, NULL, NULL, $7) ON CONFLICT (path) DO UPDATE SET parent=EXCLUDED.parent, basename="), "{envelope}");

        // A burst of gateway messages does not block on the wake socket, which nobody reads.
        hold(&daemon.timers)[REFUSALS].due = None;
        let event = obj! {"_SYSTEMD_UNIT": "hermes-agent.service", "MESSAGE": "hello"};
        for _ in 0..5000 {
            daemon.journal_event(&event);
        }
        assert_eq!(hold(&daemon.journal).replies.len(), MAX_EVENTS);
        assert!(
            (&daemon.wake).write(&[0]).is_ok(),
            "one wake-up is enough for a burst"
        );

        // A change in a watched directory becomes an event. The watcher keeps the daemon.
        let watched = dir.join("new/watched");
        daemon.set.watch_dirs = vec![watched.display().to_string()];
        std::thread::spawn(move || daemon.watch_files());
        let until = |done: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while !done() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        until(&|| watched.is_dir());
        std::thread::sleep(Duration::from_millis(200));
        fs::write(dir.join("x"), "hello").unwrap();
        fs::rename(dir.join("x"), watched.join("x")).unwrap();
        until(&|| sent(dir).len() == 1);
        let row = Json::parse(&sent(dir)[0]).unwrap();
        let params = list(&row, "params");
        let path = watched.join("x").display().to_string();
        assert_eq!(params[3], format!("moved_in: {path}").json());
        assert_eq!(
            params[4],
            obj! {"path": path, "op": "moved_in", "mask": 128_i64, "size": 5_i64, "preview": "hello"}
                .dumps(false, true)
                .json()
        );

        // Every task named in GATED waits under host pressure: no model call, no row, no result.
        for (task, name) in GATED
            .iter()
            .enumerate()
            .filter(|(_, name)| !name.is_empty())
        {
            let dir = tempfile::tempdir().unwrap();
            let mut daemon = fixture(dir.path());
            let watched = dir.path().join("watched");
            daemon.set.watch_dirs = vec![watched.display().to_string()];
            let model = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            model.set_nonblocking(true).unwrap();
            daemon.set.endpoint = format!("http://{}/v1", model.local_addr().unwrap());
            (daemon.set.load_ceil, daemon.set.pressure_ttl_s) = (1.0, 600.0);
            daemon.set.pressure_skip = true;
            hold(&daemon.journal).replies.push_back("No.".into());
            {
                let mut pressure = hold(&daemon.pressure);
                pressure.checked = Some(Instant::now());
                pressure.reason = "load/core 2.00>1.00".into();
            }
            let before = hold(&daemon.state).clone();
            let daemon = Arc::new(daemon);
            let worker = daemon.clone();
            std::thread::spawn(move || TASKS[task].0(&worker));
            let seen = || hold(&daemon.state).get("pressure").cloned();
            let end = Instant::now() + Duration::from_secs(10);
            while seen().is_none() && Instant::now() < end {
                let _ = fs::write(watched.join("x"), "");
                std::thread::sleep(Duration::from_millis(10));
            }
            let marker = seen().unwrap_or_else(|| panic!("{name} ignores host pressure"));
            assert_eq!(text(&marker, "loop"), *name);
            assert_eq!(marker.get("deferred"), Some(&Json::Bool(true)));
            std::thread::sleep(Duration::from_millis(100));
            for key in ["classify", "refusal", "cron", "satisfaction"] {
                assert_eq!(hold(&daemon.state).get(key), before.get(key), "{name}");
            }
            assert_eq!(sent(dir.path()), [""; 0], "{name}");
            assert!(model.accept().is_err(), "{name} asked the model");
            // The watcher's thread lives on; under pressure it would write the state again into
            // the directory being removed.
            hold(&daemon.pressure).reason.clear();
        }
    }

    #[test]
    fn databases_are_read_while_their_owners_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut daemon = fixture(dir.path());
        daemon.set.owui_db = dir.path().join("webui.db");
        daemon.set.kanban_db = dir.path().join("kanban.db");
        let owner = rusqlite::Connection::open(&daemon.set.owui_db).unwrap();
        owner
            .execute_batch(
                r#"PRAGMA journal_mode=WAL; CREATE TABLE chat(id TEXT, chat TEXT, updated_at INTEGER);
                INSERT INTO chat VALUES ('a', '{"messages": [{"role": "user", "content": " two\nlines "}]}', 1),
                    ('b', NULL, 2), ('c', 'no json', 3);
                BEGIN IMMEDIATE; DELETE FROM chat;"#,
            )
            .unwrap();
        assert_eq!(daemon.recent_requests(), ["two\nlines"]);
        let make = "CREATE TABLE cards(title TEXT, id INTEGER, priority REAL, tags TEXT, other TEXT);
            INSERT INTO cards VALUES ('old', 1, 0.5, NULL, 'x'), ('new\nest', 2, NULL, 'a,b', 'y');";
        sqlite(&daemon.set.kanban_db).create(make).unwrap();
        assert_eq!(
            Json::List(daemon.kanban().unwrap()).dumps(false, true),
            r#"[{"id": 2, "title": "new\nest", "priority": null, "tags": "a,b"}, {"id": 1, "title": "old", "priority": 0.5, "tags": null}]"#
        );
        fs::write(&daemon.set.kanban_db, "no database at all, only text").unwrap();
        let refused = daemon.kanban().unwrap_err().to_string();
        assert_eq!(refused, "file is not a database");
    }

    /// Goes through TASKS, so a task added without the gate fails here. Two are not autonomous work:
    /// the journal reader only feeds the others, and the endpoint answers a person.
    #[test]
    fn every_autonomous_task_is_put_off_under_host_pressure() {
        let names = [
            "refusal",
            "",
            "",
            "cron",
            "classify",
            "fs_watcher",
            "suggestions",
            "satisfaction",
            "task_collector",
            "launch_verifier",
            "index",
        ];
        for (task, name) in names.into_iter().enumerate() {
            if name.is_empty() {
                continue;
            }
            let dir = tempfile::tempdir().unwrap();
            let mut daemon = fixture(dir.path());
            let watched = dir.path().join("watched");
            daemon.set.watch_dirs = vec![watched.display().to_string()];
            (daemon.set.load_ceil, daemon.set.pressure_skip) = (0.5, true);
            *hold(&daemon.pressure) = Pressure {
                checked: Some(Instant::now() + Duration::from_secs(60)),
                load: 9.0,
                gpu: -1.0,
                reason: "load/core 9.00>0.50".into(),
            };
            let reply =
                obj! {"_SYSTEMD_UNIT": "hermes-agent.service", "MESSAGE": "I cannot do that"};
            daemon.journal_event(&reply);
            let daemon = Arc::new(daemon);
            let before = hold(&daemon.state).clone();
            let worker = daemon.clone();
            std::thread::spawn(move || TASKS[task].0(&worker));
            let end = Instant::now() + Duration::from_secs(10);
            let deferred = loop {
                if watched.is_dir() {
                    let _ = fs::write(watched.join("x"), "x");
                }
                let state = hold(&daemon.state).clone();
                if state.get("pressure").is_some() || Instant::now() > end {
                    break state;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let marker = deferred
                .get("pressure")
                .unwrap_or_else(|| panic!("{name} never asked"));
            assert_eq!(marker.get("loop"), Some(&name.json()));
            assert_eq!(marker.get("deferred"), Some(&true.json()));
            std::thread::sleep(Duration::from_millis(50));
            let after = hold(&daemon.state).clone();
            for section in [
                "classify",
                "refusal",
                "cron",
                "satisfaction",
                "tasks",
                "index",
            ] {
                assert_eq!(after.get(section), before.get(section), "{name} worked on");
            }
            assert_eq!(
                sent(dir.path()),
                Vec::<String>::new(),
                "{name} stored a row"
            );
        }
        assert_eq!(names.len(), TASKS.len());
    }

    #[test]
    fn from_characterization_probe_daemon() {
        let dir = tempfile::tempdir().unwrap();
        // A walk with no excludes leaves nothing out.
        let top = dir.path().join("top");
        fs::create_dir(&top).unwrap();
        for name in ["a.md", "x.pyc"] {
            fs::write(top.join(name), "").unwrap();
        }
        let mut walk = Walk {
            label: "lab",
            max_depth: 0,
            excludes: vec![],
            summary: 8,
            room: 100,
            rows: vec![],
        };
        walk.visit(top.to_str().unwrap(), 0);
        let mut names: Vec<_> = walk.rows.iter().filter_map(|row| row[2].clone()).collect();
        names.sort();
        assert_eq!(names, ["a.md", "x.pyc"], "no excludes");
    }

    /// Set for the child process that is the daemon of [`started`].
    const ALONE: &str = "MIOS_DAEMON_TEST_ALONE";

    /// Starts and stops a whole daemon on these settings: the commands it ran, and whether it gave the
    /// hint about the heavy lane.
    fn started(settings: &str, vram: u32, enabled: bool) -> (Vec<String>, bool) {
        let made = tempfile::tempdir().unwrap();
        let dir = made.path();
        for (name, action) in [
            ("journalctl", "exit 0".to_owned()),
            (
                "nvidia-smi",
                format!("echo \"nvidia-smi $*\" >> ../calls; echo {vram}"),
            ),
            (
                "systemctl",
                format!(
                    "echo \"systemctl $*\" >> ../calls; exit {}",
                    i32::from(!enabled)
                ),
            ),
        ] {
            let command = dir.join("bin").join(name);
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::write(&command, format!("#!/bin/sh\ncd \"${{0%/*}}\"\n{action}\n")).unwrap();
            fs::set_permissions(&command, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(dir.join("mios.toml"), settings).unwrap();
        let name = std::thread::current().name().unwrap().to_owned();
        let mut daemon = Command::new(std::env::current_exe().unwrap())
            .args([&name, "--exact", "--nocapture"])
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", dir.join("bin").display()),
            )
            .env("HOME", dir)
            .env("MIOS_TOML", dir.join("mios.toml"))
            .env("MIOS_HOST_TOML", dir.join("none"))
            .env("MIOS_USER_TOML", dir.join("none"))
            .env("MIOS_DAEMON_STATE_DIR", dir.join("state"))
            .env("MIOS_DAEMON_CRON_TOML", dir.join("none"))
            .env("MIOS_DAEMON_AGENT_PORT", "0")
            .env(ALONE, "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = std::io::BufReader::new(daemon.stderr.take().unwrap()).lines();
        let mut log = Vec::new();
        while !log
            .last()
            .is_some_and(|line: &String| line.contains("starting:"))
        {
            let line = said
                .next()
                .unwrap_or_else(|| panic!("it did not start: {log:?}"));
            log.push(line.unwrap());
        }
        let calls = fs::read_to_string(dir.join("calls")).unwrap_or_default();
        // SAFETY: the child is not reaped yet, so its id is still its own.
        unsafe { libc::kill(daemon.id() as libc::pid_t, libc::SIGTERM) };
        said.for_each(drop);
        assert!(daemon.wait().unwrap().success());
        let mut left = vec![];
        for part in ["", "state"] {
            let names = fs::read_dir(dir.join(part)).unwrap();
            left.extend(names.map(|name| name.unwrap().file_name().into_string().unwrap()));
        }
        left.retain(|name| !["bin", "calls", "mios.toml"].contains(&name.as_str()));
        assert_eq!(left, ["state", "state.json"], "it wrote something else");
        let hinted = log
            .iter()
            .any(|line| line.contains("mios-llm-heavy.service is not enabled"));
        (calls.lines().map(str::to_owned).collect(), hinted)
    }

    #[test]
    fn a_heavy_engine_that_is_off_gets_a_hint_and_nothing_else() {
        if std::env::var_os(ALONE).is_some() {
            return serve_until_stopped().unwrap();
        }
        let engines = ["auto", "llamacpp", "llamacpp-vulkan", "vllm", "sglang"];
        let tables =
            engines.map(|name| format!("[containers.mios-llm-heavy.engine.{name}.Container]\n"));
        let select = "[containers.mios-llm-heavy.engine]\nselect = 'ai.heavy_engine'\n";
        let declared = format!("{select}{}", tables.concat());
        let chosen = |engine: &str| format!("[ai]\nheavy_engine = '{engine}'\n{declared}");
        for settings in [
            chosen(""),
            declared.clone(),
            chosen("tensorrt"),
            "[ai]\nheavy_engine = 'vllm'\n".into(),
            format!("[ai\nheavy_engine = 'auto'\n{declared}"),
            // An engine's own enable is no choice.
            format!("[ai.vllm]\nenable = true\n[ai.sglang]\nenable = true\n{declared}"),
        ] {
            assert_eq!(
                started(&settings, 24576, false),
                (vec![], false),
                "{settings}"
            );
        }
        let probe = "nvidia-smi --query-gpu=memory.total --format=csv,noheader,nounits".to_owned();
        let ask = "systemctl is-enabled --quiet mios-llm-heavy.service".to_owned();
        for engine in engines {
            for enabled in [false, true] {
                let expected = (vec![probe.clone(), ask.clone()], !enabled);
                assert_eq!(
                    started(&chosen(engine), 24576, enabled),
                    expected,
                    "{engine}"
                );
            }
        }
        let small = started(&chosen("auto"), 4096, false);
        assert_eq!(
            small,
            (vec![probe], false),
            "a small GPU is no reason to ask"
        );
    }
}
