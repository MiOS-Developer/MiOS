// AI-hint: Every setting agent-pipe reads: the merged mios.toml (cached), environment overrides, ports, the lane constants, and the Portal's checked save of a person's settings.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py, usr/lib/mios/mios_toml.py, src/mios-rs/mios-agent-pipe/src/app.rs
use crate::{
    app::{App, Part},
    errors::MiosConfigError,
    py,
};
use mios_runtime::shared::mios_credentials;
use mios_runtime::shared::mios_db_config;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    fmt,
    io::Write,
    num::IntErrorKind,
    ops::Range,
    path::{Path, PathBuf},
    sync::{
        mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError},
        Arc, LazyLock, Mutex, MutexGuard, PoisonError,
    },
    time::{Duration, Instant},
};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

// ---- environment -----------------------------------------------------------------------------

/// A variable without the quotes an EnvironmentFile may leave around it; `default`, verbatim, only when it is unset.
pub fn env_str(app: &App, key: &str, default: &str) -> String {
    match app.env().get(key) {
        Some(value) => value.trim_matches(['\'', '"']).to_owned(),
        None => default.to_owned(),
    }
}

/// `env_str(key) or None`
pub fn env_set(app: &App, key: &str) -> Option<String> {
    Some(env_str(app, key, "")).filter(|value| !value.is_empty())
}

/// A variable, where blank and an unexpanded `${...}` placeholder count as unset ("").
pub fn effective_env(app: &App, key: &str) -> String {
    static UNEXPANDED: LazyLock<Regex> = LazyLock::new(|| regex(r"^\$\{[^}]+\}$"));
    let value = env_str(app, key, "").trim().to_owned();
    if UNEXPANDED.is_match(&value) {
        return String::new();
    }
    value
}

/// 1, true, yes or on, whatever the case and the space around it.
pub fn is_on(text: &str) -> bool {
    matches!(
        text.trim().to_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

// ---- the merged configuration ----------------------------------------------------------------

/// The settings in use. All three are one value unless the configuration database decides.
#[derive(Clone)]
struct Loaded {
    /// What mios.toml's layers say.
    files: Arc<Value>,
    /// The database's settings laid over the files.
    merged: Arc<Value>,
    /// Where `toml_section` looks: the database alone, so that a setting removed there is gone.
    sections: Arc<Value>,
    /// When the database, which decides, last gave no answer; None also while a thread asks it again.
    unanswered: Option<Instant>,
}

/// How long a start or a reload waits for the database, and the files stand in for one that was silent before it is
/// asked again.
const ANSWER_LIMIT: Duration = Duration::from_secs(5);
const ASK_AGAIN: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Merged {
    /// Read once and kept until `reload`: mios.toml takes a while to parse.
    loaded: Mutex<Option<Loaded>>,
    /// The question a silent database still has to answer, so that there is never more than one.
    asking: Mutex<Option<Receiver<Option<Value>>>>,
}

impl Part for Merged {
    fn build(app: &App) -> Self {
        Merged {
            loaded: Mutex::new(app.test_toml().cloned().map(Loaded::only)),
            asking: Mutex::default(),
        }
    }
}

impl Merged {
    fn held(&self) -> MutexGuard<'_, Option<Loaded>> {
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The settings `ask` finds in the database, None when it finds none within the limit. The database module
    /// limits only the connecting: a server that falls silent after it would hold us.
    fn database(
        &self,
        limit: Duration,
        ask: impl FnOnce() -> Option<Value> + Send + 'static,
    ) -> Option<Value> {
        let mut asking = self.asking.lock().unwrap_or_else(PoisonError::into_inner);
        // An answer that came meanwhile may be older than the last `clear_cache`.
        let silent = |answer: &Receiver<_>| matches!(answer.try_recv(), Err(TryRecvError::Empty));
        let answer = asking.take().filter(silent).unwrap_or_else(|| {
            let (done, answer) = channel();
            std::thread::spawn(move || done.send(ask()));
            answer
        });
        match answer.recv_timeout(limit) {
            Ok(settings) => settings,
            Err(RecvTimeoutError::Timeout) => {
                *asking = Some(answer);
                None
            }
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

fn read_database() -> Option<Value> {
    Some(from_toml(&*mios_db_config::load_db_config()?))
}

/// What applies after the layers of `data` are merged: the settings only root decides, and the derived ports.
fn finish(mut data: Value, tiers: &TierDirs, database: Option<&Value>) -> Arc<Value> {
    keep_fixed(&mut data, tiers, database);
    derive_ports(&mut data);
    Arc::new(data)
}

/// The settings of the database as they are stored, its ports too, but for those only root decides.
fn stored(mut database: Value, tiers: &TierDirs) -> Arc<Value> {
    let own = database.clone();
    keep_fixed(&mut database, tiers, Some(&own));
    Arc::new(database)
}

impl Loaded {
    fn only(files: Value) -> Loaded {
        let files = Arc::new(files);
        Loaded {
            merged: files.clone(),
            sections: files.clone(),
            files,
            unanswered: None,
        }
    }

    /// Reads files and may wait for the database.
    fn read(app: &App, part: &Merged) -> Loaded {
        let tiers = TierDirs::of(app);
        let raw = read_files(&tiers);
        if !decides(app, &raw) {
            return Loaded::of(&tiers, raw, None);
        }
        let database = part.database(ANSWER_LIMIT, read_database);
        let unanswered = database.is_none().then(Instant::now);
        Loaded {
            unanswered,
            ..Loaded::of(&tiers, raw, database)
        }
    }

    /// Without an answer of the database the files stand in for it.
    fn of(tiers: &TierDirs, raw: Value, database: Option<Value>) -> Loaded {
        let Some(database) = database else {
            let files = finish(raw, tiers, None);
            return Loaded {
                merged: files.clone(),
                sections: files.clone(),
                files,
                unanswered: None,
            };
        };
        let mut merged = raw.clone();
        deep_merge(&mut merged, database.clone());
        Loaded {
            files: finish(raw, tiers, None),
            merged: finish(merged, tiers, Some(&database)),
            sections: stored(database, tiers),
            unanswered: None,
        }
    }
}

/// `MIOS_DB_AUTHORITATIVE`, else `[ai].db_authoritative` of the files: whether the configuration database wins over
/// mios.toml. It does when nobody says.
fn decides(app: &App, files: &Value) -> bool {
    match app.env().get("MIOS_DB_AUTHORITATIVE") {
        Some(text) => matches!(text.to_lowercase().as_str(), "true" | "1" | "yes"),
        None => files["ai"].get("db_authoritative").is_none_or(py::truthy),
    }
}

pub fn db_authoritative(app: &App) -> bool {
    decides(app, &files(app))
}

/// Only the first call waits, which the server makes before it serves.
fn loaded(app: &App) -> Loaded {
    let part = app.part::<Merged>();
    let mut held = part.held();
    let now = held.get_or_insert_with(|| Loaded::read(app, &part));
    if now.unanswered.is_some_and(|at| at.elapsed() >= ASK_AGAIN) {
        now.unanswered = None;
        let (part, tiers, files) = (part.clone(), TierDirs::of(app), now.files.clone());
        std::thread::spawn(move || ask_again(&part, &tiers, &files, read_database));
    }
    now.clone()
}

/// A database that starts late is found: `toml_section` takes its settings, and `merged` stays as it is until `reload`.
fn ask_again(
    part: &Merged,
    tiers: &TierDirs,
    files: &Arc<Value>,
    ask: impl FnOnce() -> Option<Value> + Send + 'static,
) {
    let database = part.database(ANSWER_LIMIT, ask);
    let sections = database.map(|data| stored(data, tiers));
    let mut held = part.held();
    // Settings that were read anew meanwhile have their own answer.
    let Some(now) = held.as_mut().filter(|now| Arc::ptr_eq(&now.files, files)) else {
        return;
    };
    match sections {
        Some(sections) => now.sections = sections,
        None => now.unanswered = Some(Instant::now()),
    }
}

/// `mios_toml.load_merged()`: every layer, highest first, and the database over them when it decides.
pub fn merged(app: &App) -> Arc<Value> {
    loaded(app).merged
}

/// `mios_db_config.load_merged()`: the settings of the database when it decides and answers, else those of the files.
pub fn effective(app: &App) -> Arc<Value> {
    loaded(app).sections
}

/// The layers of mios.toml alone, whether or not the database decides.
pub fn files(app: &App) -> Arc<Value> {
    loaded(app).files
}

/// Read the files and the database again. May wait for the database: not for the async threads.
pub fn reload(app: &App) -> Arc<Value> {
    if app.test_toml().is_none() {
        mios_db_config::clear_cache();
    }
    reload_files(app)
}

/// Read the files again; what the database last answered stays. May wait for one that never answered: not for the async
/// threads.
pub fn reload_files(app: &App) -> Arc<Value> {
    if app.test_toml().is_some() {
        return merged(app);
    }
    let part = app.part::<Merged>();
    let fresh = Loaded::read(app, &part);
    *part.held() = Some(fresh.clone());
    fresh.merged
}

fn read_files(tiers: &TierDirs) -> Value {
    let paths = tiers.layer_paths();
    if !paths.iter().any(|path| read_otherwise(path)) {
        match mios_runtime::support::config() {
            Ok(table) => return from_toml(&table),
            // A broken overlay must not stop the service. The error may quote a line of the file, so it stays unsaid.
            Err(_) => {
                crate::warning!("a settings file cannot be read or parsed and is left out");
            }
        }
    }
    let mut data = merge_layers(paths);
    apply_named_palette(&mut data);
    data
}

/// True for a file that `parse_toml` reads and mios-resolver refuses, or the other way round.
fn read_otherwise(path: &Path) -> bool {
    // Parsing takes a while, so only a file that may hold such a value is parsed here.
    static SUSPECT: LazyLock<Regex> = LazyLock::new(|| {
        regex(r"^\x{feff}|\b0000-|:60\b|\b[0-9][0-9_]{18}|\b0[xob][0-9A-Fa-f_]{16}")
    });
    std::fs::read_to_string(path).is_ok_and(|text| {
        let plain = text.trim_start_matches('\u{feff}');
        SUSPECT.is_match(&text)
            && toml::from_str::<toml::Table>(plain).is_ok() != parse_toml(&text).is_some()
    })
}

/// `[theme].palette_name` lays the palette it names over `[colors]`, and its `dark` and `light` tables over those of
/// `[theme.palette]`. A name without a palette changes nothing.
fn apply_named_palette(data: &mut Value) {
    let name = match data["theme"]["palette_name"].as_str() {
        None | Some("" | "mios") => return,
        Some(name) => name,
    };
    let Some(chosen) = data["theme"]["palettes"][name].as_object().cloned() else {
        return;
    };
    let mut lay = |path: &[&str], over: &mut dyn Iterator<Item = (&String, &Value)>| {
        let mut node = Some(&mut *data);
        for part in path {
            node = node.and_then(Value::as_object_mut).map(|table| {
                let empty = || json!({});
                table.entry(*part).or_insert_with(empty)
            });
        }
        if let Some(table) = node.and_then(Value::as_object_mut) {
            table.extend(over.map(|(key, value)| (key.clone(), value.clone())));
        }
    };
    let mut colors = chosen
        .iter()
        .filter(|(key, value)| value.is_string() && *key != "label");
    lay(&["colors"], &mut colors);
    for variant in ["dark", "light"] {
        if let Some(over) = chosen.get(variant).and_then(Value::as_object) {
            lay(&["theme", "palette", variant], &mut over.iter());
        }
    }
}

/// The table at a dotted path, {} when there is none.
pub fn section(data: &Value, name: &str) -> Value {
    dotted_get(data, name)
        .filter(|found| as_table(found).is_some())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// The `[name]` table of the settings in use, with `$VAR` and `${VAR}` in its text replaced from the environment. A date
/// or a nan is its text, as `str` gives it.
pub fn toml_section(app: &App, name: &str) -> Value {
    toml_section_with(app, name, &|text| text.into())
}

/// `toml_section` with a say in what stands for a date or a nan: `odd` gets its text.
pub fn toml_section_with(app: &App, name: &str, odd: &dyn Fn(String) -> Value) -> Value {
    let mut table = section(&effective(app), name);
    expand(app, &mut table, odd);
    table
}

/// `str` of a date, a time, an infinity or nan that stands so in TOML.
fn python_text(literal: &str) -> String {
    let Ok(at) = literal.parse::<toml::value::Datetime>() else {
        return literal.to_owned();
    };
    let mut parts: Vec<_> = at.date.iter().map(ToString::to_string).collect();
    if let Some(time) = at.time {
        let mut text = format!("{:02}:{:02}:{:02}", time.hour, time.minute, time.second);
        let micros = time.nanosecond / 1000;
        if micros > 0 {
            text += &format!(".{micros:06}");
        }
        text += &match at.offset {
            Some(toml::value::Offset::Z) => "+00:00".into(),
            Some(offset) => offset.to_string(),
            None => String::new(),
        };
        parts.push(text);
    }
    parts.join(" ")
}

fn expand(app: &App, value: &mut Value, odd: &dyn Fn(String) -> Value) {
    static VARIABLE: LazyLock<Regex> = LazyLock::new(|| regex(r"\$([A-Za-z0-9_]+|\{[^}]*\})"));
    if let Some(text) = literal(value) {
        *value = odd(python_text(text));
        return;
    }
    match value {
        Value::String(text) if text.contains('$') => {
            *text = VARIABLE
                .replace_all(text, |found: &regex::Captures| {
                    let name = &found[1];
                    let name = name
                        .strip_prefix('{')
                        .and_then(|name| name.strip_suffix('}'))
                        .unwrap_or(name);
                    app.env()
                        .get(name)
                        .cloned()
                        .unwrap_or_else(|| found[0].to_owned())
                })
                .into_owned();
        }
        Value::Array(rows) => rows.iter_mut().for_each(|row| expand(app, row, odd)),
        Value::Object(rows) => rows.values_mut().for_each(|row| expand(app, row, odd)),
        _ => {}
    }
}

/// True when a client names the MiOS agent itself, under the id or the display name `/v1/models` advertises, and not a
/// model a lane serves. Any other name stays the caller's exact choice.
pub fn is_agent_alias(app: &App, requested: &str) -> bool {
    let slug = |text: &str| {
        text.split(|c: char| c.is_whitespace() || c == '_' || c == '-')
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase()
    };
    let wanted = slug(requested);
    !wanted.is_empty()
        && [("ai", "agent_model"), ("owui", "model_id")]
            .iter()
            .any(|(table, key)| wanted == slug(&py::str_or_empty(&toml_section(app, table)[key])))
}

// ---- typed readers ---------------------------------------------------------------------------

/// A setting's type: how Python's `cast` reads a value, None where it raises.
pub trait Setting: Sized {
    fn cast(value: &Value) -> Option<Self>;
}

impl Setting for i64 {
    fn cast(value: &Value) -> Option<i64> {
        py::int(value)
    }
}

impl Setting for f64 {
    fn cast(value: &Value) -> Option<f64> {
        py::float(value)
    }
}

/// `str(value).lower() in ("1", "true")`, which [dispatch] switches use; `cfg_bool` takes yes and on as well.
impl Setting for bool {
    fn cast(value: &Value) -> Option<bool> {
        Some(matches!(
            py::str(value).to_lowercase().as_str(),
            "1" | "true"
        ))
    }
}

/// The variable, else `table[key]`, else `default`; a value that does not read is passed over and a real 0 is kept.
pub fn cfg_num<T: Setting>(app: &App, table: &Value, env: &str, key: &str, default: T) -> T {
    env_set(app, env)
        .and_then(|text| T::cast(&Value::String(text)))
        .or_else(|| T::cast(table.get(key).filter(|v| !v.is_null())?))
        .unwrap_or(default)
}

/// `cfg_num` over `[dispatch]`.
pub fn dispatch_num<T: Setting>(app: &App, env: &str, key: &str, default: T) -> T {
    cfg_num(app, &app.part::<Config>().dispatch, env, key, default)
}

/// The variable, else `table[key]`, else `default`, as a switch.
pub fn cfg_bool(app: &App, table: &Value, env: &str, key: &str, default: bool) -> bool {
    env_set(app, env)
        .or_else(|| table.get(key).filter(|v| !v.is_null()).map(py::str))
        .map_or(default, |text| is_on(&text))
}

/// `error` with the file that sets its value, the highest one that holds `value`, and the line there.
fn placed(app: &App, error: MiosConfigError, value: &Value) -> MiosConfigError {
    for path in TierDirs::of(app).layer_paths().iter().rev() {
        if !path.is_file() {
            continue;
        }
        let Ok(source) = std::fs::read_to_string(path) else {
            break;
        };
        let layer = section(&parse_toml(&source).unwrap_or_default(), &error.section);
        // `toml_section` gives a date as its text; a nan equals nothing, itself included.
        let date = |found: &Value| {
            let text = literal(found).filter(|text| text.parse::<toml::value::Datetime>().is_ok());
            text.is_some_and(|text| *value == python_text(text))
        };
        if layer
            .get(&error.key)
            .is_some_and(|found| found == value || date(found))
        {
            let source = source.replace("\r\n", "\n");
            return error.found_in(&path.to_string_lossy(), &source);
        }
    }
    error
}

/// A `[ports]` port: its variable, the older name of it, then `[ports].<key>` moved by stack_id * 10000.
pub fn ssot_port(
    app: &App,
    key: &str,
    env_key: &str,
    legacy_env: &str,
) -> Result<u16, MiosConfigError> {
    let valid = |port: i64| u16::try_from(port).ok().filter(|port| *port > 0);
    for name in [env_key, legacy_env] {
        let raw = Value::String(effective_env(app, name));
        if let Some(port) = py::int(&raw).and_then(valid) {
            return Ok(port);
        }
    }
    let ports = toml_section(app, "ports");
    let stack = ports["stack_id"].as_i64().unwrap_or(0).max(0);
    ports[key]
        .as_i64()
        .and_then(|port| port.checked_add(stack.checked_mul(10000)?))
        .and_then(valid)
        .ok_or_else(|| {
            let what = format!("ports.{key} is missing or not a valid TCP port");
            let help = format!("set [ports].{key} in mios.toml or export {env_key}");
            let error = MiosConfigError::new(what, "ports", key, &help);
            placed(app, error, &ports[key])
        })
}

/// agent-pipe's own port.
pub fn agent_pipe_port(app: &App) -> Result<u16, MiosConfigError> {
    ssot_port(
        app,
        "agent_pipe",
        "MIOS_PORTS_AGENT_PIPE",
        "MIOS_PORT_AGENT_PIPE",
    )
}

/// The `host:port` of a URL.
pub fn hostport(url: &str) -> &str {
    let rest = url.rsplit("://").next().unwrap_or_default();
    rest.split('/').next().unwrap_or_default()
}

// ---- the constants ---------------------------------------------------------------------------

/// What the service reads once, when it starts.
pub struct Config {
    /// 0 when it does not resolve; `check` then keeps the server from starting.
    pub port: u16,
    pub mcp_server_port: Option<i64>,
    pub light_base: String,
    pub light_lane: String,
    pub backend: String,
    pub backend_is_light: bool,
    pub backend_model: String,
    pub backend_hostport: String,
    /// Where the backend's key may be sent.
    pub auth_hostports: HashSet<String>,
    /// Host and port of Hermes as a helper agent.
    pub hermes_worker_hostport: String,
    /// The Authorization of each agent's own endpoint; the agent registry rebuilds it on each load.
    pub agent_auth_by_hostport: Mutex<HashMap<String, String>>,
    pub client_tools_passthrough: bool,
    pub tool_backend: String,
    pub tool_backend_model: String,
    pub tool_backend_heavy: String,
    pub tool_backend_heavy_model: String,
    pub heavy_probe_ttl: f64,
    pub ingress_key: String,
    pub stack_model: String,
    pub micro_model: String,
    pub micro_endpoint: String,
    /// TLS on reachability probes. A peer that does not verify reads as down.
    pub probe_verify_tls: bool,
    pub router_enabled: bool,
    pub router_model: String,
    pub router_endpoint: String,
    pub router_timeout_s: i64,
    pub router_max_tokens: i64,
    /// The time limit of each first-layer classify call; None leaves each call its own.
    pub prefilter_classify_timeout_s: Option<f64>,
    /// How much of a turn the classifiers send: half the router's window at one character per token, within bounds.
    pub prefilter_classify_input_chars: usize,
    /// "model" trusts a "chat" verdict to skip the agent pipeline; "off" turns it into "agent".
    pub prefilter_conversational_bypass_mode: String,
    pub planner_enabled: bool,
    pub planner_model: String,
    pub planner_endpoint: String,
    pub planner_timeout_s: i64,
    pub planner_max_tokens: i64,
    pub planner_max_nodes: i64,
    pub planner_reflexion_cap: i64,
    pub refine_enabled: bool,
    pub refine_model: String,
    pub refine_endpoint: String,
    pub refine_timeout_s: i64,
    pub refine_attempts: i64,
    pub refine_max_tokens: i64,
    pub refine_bypass_chars: i64,
    pub judge_examples: String,
    pub polish_enabled: bool,
    pub polish_model: String,
    pub polish_endpoint: String,
    pub polish_timeout_s: i64,
    pub polish_max_tokens: i64,
    pub council_diversity_gate: bool,
    pub council_diversity_threshold: f64,
    pub council_aggregator_bypass: bool,
    pub council_aggregator_bypass_threshold: f64,
    pub drift_monitor_enabled: bool,
    pub drift_monitor_threshold: f64,
    pub drift_monitor_window: i64,
    pub drift_monitor_min_samples: i64,
    pub drift_monitor_axes: Vec<String>,
    pub consensus_enabled: bool,
    pub consensus_threshold: f64,
    pub consensus_min_lanes: i64,
    pub consensus_timeout_s: f64,
    pub consensus_weight_floor: f64,
    /// `{name, endpoint, model, weight}`; an empty endpoint or model means the refine lane's.
    pub consensus_lanes: Vec<Value>,
    pub pg_enabled: bool,
    /// Postgres is the only datastore, so enabled and backed by postgres is primary.
    pub pg_primary: bool,
    pub memory_consolidate_enabled: bool,
    pub memory_consolidate_interval_s: i64,
    pub memory_consolidate_max_groups: i64,
    pub kv_slot_persist: bool,
    /// `[dispatch]`, its `$` references left as they are.
    pub dispatch: Value,
    /// How many conversations the token ledger remembers.
    pub budget_ledger_max: i64,
    pub vision_max_bytes: i64,
    problems: Vec<String>,
}

impl Config {
    /// Err when a value the server cannot run without does not read. Call it once before serving.
    pub fn check(&self) -> Result<(), String> {
        if self.problems.is_empty() {
            return Ok(());
        }
        Err(self.problems.join("\n"))
    }
}

/// The whole number or number in a variable. Set to something else, the server must not start.
fn strict<T: Setting>(app: &App, problems: &mut Vec<String>, key: &str, default: T) -> T {
    let Some(text) = app.env().get(key).map(|_| env_str(app, key, "")) else {
        return default;
    };
    T::cast(&Value::String(text)).unwrap_or_else(|| {
        problems.push(format!("{key} is not a number"));
        default
    })
}

/// `table[key] or None`, as text.
fn text_of(table: &Value, key: &str) -> Option<String> {
    table
        .get(key)
        .filter(|value| py::truthy(value))
        .map(py::str)
}

/// The first usable `[routing].<key>`: its variables, then the table. An unusable value is logged and passed over, so
/// it can neither stop the service nor take effect.
fn routing_value<T>(
    app: &App,
    routing: &Value,
    key: &str,
    names: [&str; 2],
    accept: impl Fn(&Value) -> Option<T>,
) -> Option<T> {
    let set = |name: &str| {
        let text = env_str(app, name, "");
        (!text.trim().is_empty()).then(|| (name.to_owned(), Value::String(text)))
    };
    let table = routing.get(key).filter(|value| !value.is_null());
    let layers = names
        .into_iter()
        .filter_map(set)
        .chain(table.map(|value| (format!("[routing].{key}"), value.clone())));
    for (origin, raw) in layers {
        let value = accept(&raw);
        if value.is_some() {
            return value;
        }
        crate::warning!(
            "routing: rejected {origin}={}; falling back to the next layer or the legacy default",
            py::repr(&raw)
        );
    }
    None
}

fn accept_timeout_s(raw: &Value) -> Option<f64> {
    if raw.is_boolean() {
        return None;
    }
    py::float(raw).filter(|seconds| seconds.is_finite() && *seconds > 0.0)
}

/// A positive whole number of tokens in ASCII digits, as the model router reads the same key.
fn accept_ctx_tokens(raw: &Value) -> Option<i64> {
    match raw {
        Value::Number(count) => count.as_i64(),
        Value::String(text) if text.trim().bytes().all(|b| b.is_ascii_digit()) => {
            text.trim().parse().ok()
        }
        _ => None,
    }
    .filter(|count| *count > 0)
}

fn accept_bypass_mode(raw: &Value) -> Option<String> {
    let mode = raw.as_str()?.trim().to_lowercase();
    matches!(mode.as_str(), "model" | "off").then_some(mode)
}

const ROUTER_CTX_DEFAULT: i64 = 16384;
const CLASSIFY_INPUT_CHARS: (i64, i64) = (256, 2000);

impl Part for Config {
    fn build(app: &App) -> Self {
        let mut problems = Vec::new();
        let p = &mut problems;
        let env = |key: &str, default: &str| env_str(app, key, default);
        let set = |key: &str| env_set(app, key);
        let url = |text: String| text.trim_end_matches('/').to_owned();
        let enabled = |key: &str| {
            !matches!(
                env(key, "true").to_lowercase().as_str(),
                "false" | "0" | "no"
            )
        };
        let table = |name: &str| toml_section(app, name);

        let port = agent_pipe_port(app).unwrap_or_else(|error| {
            p.push(error.to_string());
            0
        });
        let ports = table("ports");
        let mcp_server_port = set("MIOS_PORTS_MCP")
            .and_then(|text| py::int(&Value::String(text)))
            .or_else(|| {
                let raw = ports.get("mcp").filter(|value| !value.is_null())?;
                let port = py::int(raw);
                if port.is_none() {
                    let what = format!("mcp = {} is not a valid int", py::repr(raw));
                    let help = "set [ports].mcp to a int or remove it";
                    let error = MiosConfigError::new(what, "ports", "mcp", help);
                    p.push(placed(app, error, raw).to_string());
                }
                port
            });

        let light_base = format!(
            "http://localhost:{}",
            set("MIOS_PORTS_LLM_LIGHT").unwrap_or_else(|| "8500".into())
        );
        let light_v1 = format!("{light_base}/v1");
        let hermes_v1 = format!("http://localhost:{}/v1", env("MIOS_PORTS_HERMES", "8720"));
        let light_wanted = is_on(&env("MIOS_AGENT_PIPE_BACKEND_LIGHT", ""));
        let named_backend = set("MIOS_AGENT_PIPE_BACKEND");
        let backend_is_light =
            light_wanted && named_backend.as_deref().is_none_or(|b| b.trim().is_empty());
        let backend = url(named_backend.unwrap_or_else(|| {
            if light_wanted {
                light_v1.clone()
            } else {
                hermes_v1.clone()
            }
        }));
        let hermes = set("MIOS_HERMES_ENDPOINT")
            .or_else(|| text_of(&table("hermes"), "endpoint"))
            .unwrap_or_else(|| hermes_v1.clone());
        let hermes_worker = set("MIOS_AGENTS_HERMES_ENDPOINT")
            .or_else(|| text_of(&table("agents")["hermes"], "endpoint"))
            .unwrap_or(hermes_v1);
        let hermes_worker_hostport = hostport(&url(hermes_worker)).to_owned();
        let auth_hostports = [&backend, &url(hermes), &hermes_worker_hostport]
            .into_iter()
            .map(|endpoint| hostport(endpoint).to_owned())
            .collect();

        let ai = table("ai");
        let ai_model = set("MIOS_AI_MODEL");
        let stack_model = set("MIOS_STACK_MODEL")
            .or_else(|| ai_model.clone())
            .unwrap_or_else(|| "granite4.1:8b".into());
        let micro_model = set("MIOS_MICRO_MODEL")
            .or_else(|| text_of(&ai, "micro_model"))
            .unwrap_or_else(|| stack_model.clone());
        let light_lane = url(env("MIOS_LLM_CPU_ENDPOINT", &light_base));

        let routing = table("routing");
        let router_ctx = routing_value(
            app,
            &routing,
            "router_ctx",
            ["MIOS_ROUTING_ROUTER_CTX", "MIOS_ROUTER_CTX"],
            accept_ctx_tokens,
        )
        .unwrap_or(ROUTER_CTX_DEFAULT);
        let (least, most) = CLASSIFY_INPUT_CHARS;

        let council = match table("agent_pipe.council") {
            nested if py::truthy(&nested) => nested,
            _ => table("council"),
        };
        let drift = table("drift_monitor");
        let consensus = table("consensus");
        let memory = table("memory");
        let pgvector = table("pgvector");
        let rows = |table: &Value, key: &str| table[key].as_array().cloned().unwrap_or_default();
        // Counts may be written as 200.0.
        let count = |table: &Value, name: &str, key: &str, default: f64| {
            let value = cfg_num(app, table, name, key, default);
            if value.is_finite() {
                value as i64
            } else {
                default as i64
            }
        };
        let pg_enabled = cfg_bool(app, &pgvector, "MIOS_PGVECTOR_ENABLE", "enable", true);
        let pg_backend = set("MIOS_PG_BACKEND")
            .or_else(|| pgvector.get("db_backend").map(py::str))
            .unwrap_or_else(|| "postgres".into());

        let config = Config {
            port,
            mcp_server_port,
            backend_is_light,
            backend_model: set("MIOS_AGENT_PIPE_BACKEND_MODEL")
                .or(ai_model)
                .unwrap_or_else(|| "hermes-agent".into()),
            backend_hostport: hostport(&backend).to_owned(),
            backend,
            auth_hostports,
            hermes_worker_hostport,
            agent_auth_by_hostport: Mutex::default(),
            client_tools_passthrough: is_on(&env(
                "MIOS_AGENT_PIPE_CLIENT_TOOLS_PASSTHROUGH",
                "true",
            )),
            tool_backend: url(env("MIOS_AGENT_PIPE_TOOL_BACKEND", &light_v1)),
            tool_backend_model: env("MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "granite4.1:8b"),
            tool_backend_heavy: url(set("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY")
                .or_else(|| text_of(&table("nodes")["local-heavy"], "endpoint"))
                .unwrap_or_else(|| {
                    format!(
                        "http://localhost:{}/v1",
                        env("MIOS_PORTS_LLM_HEAVY", "8520")
                    )
                })),
            tool_backend_heavy_model: env("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY_MODEL", "mios-heavy"),
            heavy_probe_ttl: strict(app, p, "MIOS_AGENT_PIPE_HEAVY_PROBE_TTL", 30.0),
            ingress_key: env("MIOS_AGENT_PIPE_INGRESS_KEY", "").trim().to_owned(),
            micro_endpoint: url(set("MIOS_MICRO_ENDPOINT")
                .or_else(|| text_of(&ai, "micro_endpoint"))
                .unwrap_or(light_v1)),
            probe_verify_tls: enabled("MIOS_SECURITY_PROBE_VERIFY_TLS"),
            router_enabled: enabled("MIOS_AGENT_PIPE_ROUTER_ENABLED"),
            router_model: env("MIOS_AGENT_PIPE_ROUTER_MODEL", &micro_model),
            router_endpoint: url(env("MIOS_AGENT_PIPE_ROUTER_ENDPOINT", &light_lane)),
            router_timeout_s: strict(app, p, "MIOS_AGENT_PIPE_ROUTER_TIMEOUT_S", 30),
            router_max_tokens: strict(app, p, "MIOS_AGENT_PIPE_ROUTER_MAX_TOKENS", 200),
            prefilter_classify_timeout_s: routing_value(
                app,
                &routing,
                "prefilter_classify_timeout_s",
                [
                    "MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S",
                    "MIOS_PREFILTER_CLASSIFY_TIMEOUT_S",
                ],
                accept_timeout_s,
            ),
            prefilter_classify_input_chars: (router_ctx / 2).clamp(least, most) as usize,
            prefilter_conversational_bypass_mode: routing_value(
                app,
                &routing,
                "prefilter_conversational_bypass_mode",
                [
                    "MIOS_ROUTING_PREFILTER_CONVERSATIONAL_BYPASS_MODE",
                    "MIOS_PREFILTER_CONVERSATIONAL_BYPASS_MODE",
                ],
                accept_bypass_mode,
            )
            .unwrap_or_else(|| "model".into()),
            planner_enabled: enabled("MIOS_AGENT_PIPE_PLANNER_ENABLED"),
            planner_model: env("MIOS_AGENT_PIPE_PLANNER_MODEL", &stack_model),
            planner_endpoint: url(env("MIOS_AGENT_PIPE_PLANNER_ENDPOINT", &light_base)),
            planner_timeout_s: strict(app, p, "MIOS_AGENT_PIPE_PLANNER_TIMEOUT_S", 30),
            planner_max_tokens: strict(app, p, "MIOS_AGENT_PIPE_PLANNER_MAX_TOKENS", 1536),
            planner_max_nodes: strict(app, p, "MIOS_AGENT_PIPE_PLANNER_MAX_NODES", 8),
            planner_reflexion_cap: strict(app, p, "MIOS_AGENT_PIPE_PLANNER_REFLEXION_CAP", 2),
            refine_enabled: enabled("MIOS_REFINE_ENABLE"),
            refine_model: env("MIOS_REFINE_MODEL", &stack_model),
            refine_endpoint: url(env("MIOS_REFINE_ENDPOINT", &light_base)),
            refine_timeout_s: strict(app, p, "MIOS_REFINE_TIMEOUT_SECONDS", 30),
            refine_attempts: strict(app, p, "MIOS_REFINE_ATTEMPTS", 2),
            refine_max_tokens: strict(app, p, "MIOS_REFINE_MAX_TOKENS", 700),
            refine_bypass_chars: strict(app, p, "MIOS_REFINE_BYPASS_CHARS", 24),
            judge_examples: env(
                "MIOS_REFLECT_JUDGE_EXAMPLES",
                &table("reflect").get("judge_examples").map_or_else(
                    || "a punt, refusal, 'I cannot', or 'where to look'".into(),
                    py::str,
                ),
            ),
            polish_enabled: enabled("MIOS_POLISH_ENABLE"),
            polish_model: env("MIOS_POLISH_MODEL", &stack_model),
            polish_endpoint: url(env("MIOS_POLISH_ENDPOINT", &light_base)),
            budget_ledger_max: strict(app, p, "MIOS_BUDGET_LEDGER_MAX", 1024),
            vision_max_bytes: strict(app, p, "MIOS_VISION_MAX_BYTES", 40 << 20),
            polish_timeout_s: strict(app, p, "MIOS_POLISH_TIMEOUT_SECONDS", 15),
            polish_max_tokens: strict(app, p, "MIOS_POLISH_MAX_TOKENS", 800),
            council_diversity_gate: cfg_bool(
                app,
                &council,
                "MIOS_COUNCIL_DIVERSITY_GATE",
                "diversity_gate",
                false,
            ),
            council_diversity_threshold: cfg_num(
                app,
                &council,
                "MIOS_COUNCIL_DIVERSITY_THRESHOLD",
                "diversity_threshold",
                0.92,
            ),
            council_aggregator_bypass: cfg_bool(
                app,
                &council,
                "MIOS_COUNCIL_AGGREGATOR_BYPASS",
                "aggregator_bypass",
                false,
            ),
            council_aggregator_bypass_threshold: cfg_num(
                app,
                &council,
                "MIOS_COUNCIL_AGGREGATOR_BYPASS_THRESHOLD",
                "aggregator_bypass_threshold",
                0.95,
            ),
            drift_monitor_enabled: cfg_bool(
                app,
                &drift,
                "MIOS_DRIFT_MONITOR_ENABLE",
                "enable",
                false,
            ),
            drift_monitor_threshold: cfg_num(
                app,
                &drift,
                "MIOS_DRIFT_MONITOR_THRESHOLD",
                "threshold",
                0.2,
            ),
            drift_monitor_window: count(&drift, "MIOS_DRIFT_MONITOR_WINDOW", "window", 200.0),
            drift_monitor_min_samples: count(
                &drift,
                "MIOS_DRIFT_MONITOR_MIN_SAMPLES",
                "min_samples",
                30.0,
            ),
            drift_monitor_axes: rows(&drift, "axes").iter().map(py::str).collect(),
            consensus_enabled: cfg_bool(app, &consensus, "MIOS_CONSENSUS_ENABLE", "enable", false),
            consensus_threshold: cfg_num(
                app,
                &consensus,
                "MIOS_CONSENSUS_THRESHOLD",
                "threshold",
                0.5,
            ),
            consensus_min_lanes: count(&consensus, "MIOS_CONSENSUS_MIN_LANES", "min_lanes", 2.0),
            consensus_timeout_s: cfg_num(
                app,
                &consensus,
                "MIOS_CONSENSUS_TIMEOUT_S",
                "timeout_s",
                20.0,
            ),
            consensus_weight_floor: cfg_num(
                app,
                &consensus,
                "MIOS_CONSENSUS_WEIGHT_FLOOR",
                "weight_floor",
                0.1,
            ),
            consensus_lanes: rows(&consensus, "lanes")
                .into_iter()
                .filter(Value::is_object)
                .collect(),
            pg_enabled,
            pg_primary: pg_enabled && pg_backend.trim().to_lowercase() == "postgres",
            memory_consolidate_enabled: cfg_bool(
                app,
                &memory,
                "MIOS_MEMORY_CONSOLIDATE",
                "consolidate",
                true,
            ),
            memory_consolidate_interval_s: count(
                &memory,
                "MIOS_MEMORY_CONSOLIDATE_INTERVAL_S",
                "consolidate_interval_s",
                3600.0,
            ),
            memory_consolidate_max_groups: count(
                &memory,
                "MIOS_MEMORY_CONSOLIDATE_MAX_GROUPS",
                "consolidate_max_groups",
                200.0,
            ),
            kv_slot_persist: matches!(
                env("MIOS_KV_SLOT_PERSIST", "")
                    .trim()
                    .to_lowercase()
                    .as_str(),
                "1" | "true" | "yes"
            ) || memory
                .get("kv_slot_persist")
                .is_none_or(|value| is_on(&py::str(value))),
            dispatch: section(&effective(app), "dispatch"),
            stack_model,
            micro_model,
            light_lane,
            light_base,
            problems,
        };
        for problem in &config.problems {
            crate::error!("{problem}");
        }
        config
    }
}

/// The first-layer router's instructions.
pub const ROUTER_SYSTEM: &str = r#"You are the MiOS router (Agentic-OS layer 1). Classify the user prompt into ONE of three actions and emit JSON ONLY.

Actions:
  "dispatch": the prompt maps to ONE MiOS verb call. Emit
              {"action":"dispatch","tool":"<name>","args":{...},"reason":"<short>"}
  "chat":     conversational (greeting/thanks/question with
              no system effect). Emit
              {"action":"chat","reply":"<your reply>"}
  "agent":    multi-step / research / unclear / needs
              several tools. Emit
              {"action":"agent","reason":"<short>"}

Rules:
- `dispatch` only when ONE verb solves it.
- A WRITE verb is the right pick whenever the user asks for a
  system effect (open/close/focus/move). NEVER pick a READ verb
  when the user clearly wants an effect.
- Position defaults to "default" (golden+16:10 centered); set
  explicitly only when the user named a side.
- `chat` for greetings, thanks, one-sentence clarification.
  REASON -> PLAN -> DELEGATE meta-rule: an 'open / find / install /
  launch / use X' intent NEVER routes to `chat`. The downstream
  agent has to fan out across discovery surfaces before deciding
  if X exists -- pick `agent` so it can do that. Refusing as 'not
  installed' without running any probe first is a defect.
- `agent` for N>1 tools, web research, install, file editing,
  general knowledge questions, conversational follow-through,
  ANY 'open / find / install / launch / use' intent.
  MiOS-Agent is both an Agentic-OS AND a generalized AI agent.
- Write `reply` fields in ENGLISH by default; use another language
  only if the user's own message is clearly written in it.
- Output JSON ONLY -- no preamble, no markdown, no commentary."#;

// ---- the files behind the configuration -------------------------------------------------------

/// Each tier's file and its drop-in folder; the person's own tier wins over the machine's, that over the shipped one.
pub struct TierDirs {
    pub vendor: PathBuf,
    pub vendor_d: PathBuf,
    pub host: PathBuf,
    pub host_d: PathBuf,
    pub user: PathBuf,
    pub user_d: PathBuf,
}

impl TierDirs {
    pub fn of(app: &App) -> TierDirs {
        let env = |key: &str| {
            let value = app.env().get(key).filter(|value| !value.is_empty());
            value.map(PathBuf::from)
        };
        let root = env("MIOS_TOML_ROOT");
        let under = |path: &str| {
            root.as_ref()
                .map_or_else(|| Path::new("/").join(path), |root| root.join(path))
        };
        let beside = |file: &Path| file.with_file_name("mios.d");
        let vendor = env("MIOS_VENDOR_TOML")
            .or_else(|| env("MIOS_TOML"))
            .unwrap_or_else(|| {
                let installed = under("usr/share/mios/mios.toml");
                if root.is_none() && !installed.exists() {
                    return "usr/share/mios/mios.toml".into(); // a source checkout
                }
                installed
            });
        // Set but empty, this one means: no host tier.
        let host = app
            .env()
            .get("MIOS_HOST_TOML")
            .map_or_else(|| under("etc/mios/mios.toml"), PathBuf::from);
        let home = || match app.env().get("HOME") {
            Some(home) => Some(home.clone()),
            None => own_home(),
        };
        let user = env("MIOS_USER_TOML").unwrap_or_else(|| {
            env("XDG_CONFIG_HOME")
                .unwrap_or_else(|| {
                    let home = home().filter(|home| !home.is_empty());
                    PathBuf::from(home.unwrap_or_else(|| "/".into())).join(".config")
                })
                .join("mios/mios.toml")
        });
        TierDirs {
            vendor_d: env("MIOS_VENDOR_TOML_D").unwrap_or_else(|| under("usr/lib/mios/mios.d")),
            host_d: env("MIOS_HOST_TOML_D").unwrap_or_else(|| beside(&host)),
            user_d: env("MIOS_USER_TOML_D").unwrap_or_else(|| beside(&user)),
            vendor,
            host,
            user,
        }
    }

    fn below_user(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.vendor.clone()];
        paths.extend(fragments(&self.vendor_d));
        paths.push(self.host.clone());
        paths.extend(fragments(&self.host_d));
        paths
    }

    /// The person's own file and its drop-ins.
    pub fn own(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.user.clone()];
        paths.extend(fragments(&self.user_d));
        paths
    }

    /// Every file that may hold settings, lowest first, whether it exists or not.
    pub fn layer_paths(&self) -> Vec<PathBuf> {
        let mut paths = self.below_user();
        paths.extend(self.own());
        paths
    }
}

/// The home of the account this process runs as, for a process without HOME.
fn own_home() -> Option<String> {
    let accounts = std::fs::read("/etc/passwd").ok()?;
    // SAFETY: getuid has no arguments and cannot fail.
    home_of(&String::from_utf8_lossy(&accounts), unsafe {
        libc::getuid()
    })
}

fn home_of(accounts: &str, uid: u32) -> Option<String> {
    let uid = uid.to_string();
    let mut accounts = accounts.lines().map(|line| line.split(':'));
    let mut own = accounts.find(|fields| fields.clone().nth(2) == Some(&uid))?;
    own.nth(5).map(str::to_owned)
}

/// The `*.toml` files of a drop-in folder by name; a hidden file is never a layer.
fn fragments(folder: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.') && name.ends_with(".toml")
        })
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

/// One settings file: None when there is none, TiersUnresolved when it cannot be read or parsed.
pub fn read_layer(path: &Path) -> Result<Option<Value>, SaveError> {
    if !path.is_file() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|_| SaveError::TiersUnresolved)?;
    let mut layer = parse_toml(&text).ok_or(SaveError::TiersUnresolved)?;
    rename_former_keys(&mut layer);
    Ok(Some(layer))
}

/// A configuration's text; None when it is no TOML.
pub fn parse_toml(text: &str) -> Option<Value> {
    Some(from_toml(&read_toml(text)?))
}

/// `parse_toml` for a text somebody sent: None as well when its tables and lists are nested past any real setting. The
/// parser limits brackets and dotted keys, but not their product, and every reader of the saved file descends that far.
pub fn parse_posted(text: &str) -> Option<Value> {
    const DEEPEST: usize = 128;
    /// Enough for the deepest text the parser accepts.
    const STACK: usize = 256 << 20;
    fn shallow(value: &toml::Value, left: usize) -> bool {
        let inner = |value| left > 0 && shallow(value, left - 1);
        match value {
            toml::Value::Array(rows) => rows.iter().all(inner),
            toml::Value::Table(rows) => rows.values().all(inner),
            _ => true,
        }
    }
    std::thread::scope(|scope| {
        let parse = || {
            let table = read_toml(text)?;
            shallow(&table, DEEPEST).then(|| from_toml(&table))
        };
        let parser = std::thread::Builder::new().stack_size(STACK);
        parser.spawn_scoped(scope, parse).ok()?.join().ok()?
    })
}

/// What Python's tomllib reads. It refuses a byte order mark, the year 0 and the second 60, and it takes a whole number
/// of any size: one beyond 64 bits becomes the nearest that fits.
fn read_toml(text: &str) -> Option<toml::Value> {
    fn real_dates(value: &toml::Value) -> bool {
        match value {
            toml::Value::Datetime(at) => {
                at.date.is_none_or(|date| date.year > 0)
                    && at.time.is_none_or(|time| time.second < 60)
            }
            toml::Value::Array(rows) => rows.iter().all(real_dates),
            toml::Value::Table(rows) => rows.values().all(real_dates),
            _ => true,
        }
    }
    if text.starts_with('\u{feff}') {
        return None;
    }
    let mut text = Cow::Borrowed(text);
    let mut left = HUGE_NUMBERS;
    let table = loop {
        match toml::from_str::<toml::Table>(&text) {
            Ok(table) => break toml::Value::Table(table),
            Err(why) => {
                left = left.checked_sub(1)?;
                let (at, nearest) = huge_number(&text, why.span()?.start)?;
                text.to_mut().replace_range(at, &nearest.to_string());
            }
        }
    };
    real_dates(&table).then_some(table)
}

/// More than any real file has. Each of them costs one more parse.
const HUGE_NUMBERS: usize = 32;

/// Where the whole number around `at` stands that 64 bits cannot hold, and the nearest one they can.
fn huge_number(text: &str, at: usize) -> Option<(Range<usize>, i64)> {
    static WHOLE: LazyLock<Regex> = LazyLock::new(|| {
        let digits = |first: &str, next: &str| format!("{first}(?:_?{next})*");
        let (dec, hex) = (
            digits("[1-9]", "[0-9]"),
            digits("[0-9A-Fa-f]", "[0-9A-Fa-f]"),
        );
        let (oct, bin) = (digits("[0-7]", "[0-7]"), digits("[01]", "[01]"));
        regex(&format!("^(?:[+-]?{dec}|0x{hex}|0o{oct}|0b{bin})$"))
    });
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-');
    let (before, after) = text.split_at_checked(at)?;
    let start = before.trim_end_matches(part).len();
    let end = text.len() - after.trim_start_matches(part).len();
    if !WHOLE.is_match(&text[start..end]) {
        return None;
    }
    let literal = text[start..end].replace('_', "");
    let (digits, radix) = match literal.get(..2) {
        Some("0x") => (&literal[2..], 16),
        Some("0o") => (&literal[2..], 8),
        Some("0b") => (&literal[2..], 2),
        _ => (literal.as_str(), 10),
    };
    // Python converts no decimal number of more digits.
    if radix == 10 && digits.trim_start_matches(['+', '-']).len() > 4300 {
        return None;
    }
    let nearest = match i64::from_str_radix(digits, radix).err()?.kind() {
        IntErrorKind::PosOverflow => i64::MAX,
        IntErrorKind::NegOverflow => i64::MIN,
        _ => return None,
    };
    Some((start..end, nearest))
}

/// The one key of the object that stands for a TOML value JSON has no form for: a date or time, an infinity or nan.
/// It holds the value's own text, so a save writes it back as it was.
const LITERAL: &str = "$toml";

pub fn from_toml(value: &toml::Value) -> Value {
    match value {
        toml::Value::Datetime(at) => json!({ LITERAL: at.to_string() }),
        toml::Value::Float(number) if !number.is_finite() => {
            json!({ LITERAL: number.to_string().to_lowercase() })
        }
        toml::Value::Array(rows) => rows.iter().map(from_toml).collect(),
        toml::Value::Table(rows) => {
            let rows = rows.iter();
            Value::Object(
                rows.map(|(key, value)| (key.clone(), from_toml(value)))
                    .collect(),
            )
        }
        plain => py::from_toml(plain),
    }
}

/// The text of such a value. A posted table may hold the same key: only a text that is one plain value counts, because
/// it is written as it stands.
fn literal(value: &Value) -> Option<&str> {
    let rows = value.as_object().filter(|rows| rows.len() == 1)?;
    let text = rows.get(LITERAL)?.as_str()?;
    let date = |at: toml::value::Datetime| at.to_string() == text;
    (matches!(text, "inf" | "-inf" | "nan") || text.parse().is_ok_and(date)).then_some(text)
}

/// The rows of a TOML table; None for every other value.
pub fn as_table(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object().filter(|_| literal(value).is_none())
}

/// The layers in `paths` that can be read, merged.
pub fn merge_layers(paths: Vec<PathBuf>) -> Value {
    let mut data = json!({});
    for path in paths {
        if let Ok(Some(layer)) = read_layer(&path) {
            deep_merge(&mut data, layer);
        }
    }
    data
}

/// Lay `src` over `dst`; an empty string never replaces a value below it.
pub fn deep_merge(dst: &mut Value, src: Value) {
    let tables = as_table(dst).is_some() && as_table(&src).is_some();
    match (dst, src) {
        (Value::Object(dst), Value::Object(src)) if tables => {
            for (key, value) in src {
                match dst.get_mut(&key) {
                    Some(below) => deep_merge(below, value),
                    None => {
                        dst.insert(key, value);
                    }
                }
            }
        }
        (dst, src) => {
            if src != "" || dst.is_null() {
                *dst = src;
            }
        }
    }
}

/// `each` on every value a path names; `*` stands for every key of a table.
fn at_each(value: &mut Value, path: &[&str], each: &mut impl FnMut(&mut Value)) {
    let Some((part, rest)) = path.split_first() else {
        return each(value);
    };
    let Some(table) = value.as_object_mut() else {
        return;
    };
    if *part == "*" {
        table
            .values_mut()
            .for_each(|inner| at_each(inner, rest, each));
    } else if let Some(inner) = table.get_mut(*part) {
        at_each(inner, rest, each);
    }
}

/// The game's former name in one raw layer, before it is merged: a higher file with the old name still wins over a
/// lower one with the new. The peer of mios-resolver's `merge::normalize_mons_layer`.
fn rename_former_keys(layer: &mut Value) {
    const NAMES: (&str, &str) = ("tamagotchi", "mons");
    const PROGRAMS: (&str, &str) = ("mios-tamagotchi", "mios-mons");
    const FILES: (&str, &str) = ("/usr/bin/mios-tamagotchi", "/usr/bin/mios-mons");
    const LISTED: [((&str, &str), &str); 11] = [
        (NAMES, "rust.categories.owners.*"),
        (NAMES, "rust.categories.roles.*"),
        (PROGRAMS, "rust.categories.binaries"),
        (PROGRAMS, "rust.categories.*.binary"),
        (PROGRAMS, "rust.categories.*.crates"),
        (NAMES, "generation.walk.excluded_sections"),
        (FILES, "keybindings.global.controller.nav.apps.mon.exe"),
        (PROGRAMS, "build.native.windows_only"),
        (PROGRAMS, "build.native.windows_shared"),
        (PROGRAMS, "build.native.categories.*.binaries"),
        (PROGRAMS, "build.native.aliases.*.binary"),
    ];
    for path in [&[][..], &["rust", "categories"][..]] {
        at_each(layer, path, &mut |table| {
            let Some(table) = table.as_object_mut() else {
                return;
            };
            if let Some(mut former) = table.shift_remove(NAMES.0) {
                if let Some(current) = table.shift_remove(NAMES.1) {
                    deep_merge(&mut former, current);
                }
                table.insert(NAMES.1.into(), former);
            }
        });
    }
    for ((former, name), path) in LISTED {
        let rename = |value: &mut Value| {
            if value == former {
                *value = name.into();
            }
        };
        let path: Vec<&str> = path.split('.').collect();
        at_each(layer, &path, &mut |value| match value {
            Value::Array(rows) => rows.iter_mut().for_each(rename),
            value => rename(value),
        });
    }
    at_each(layer, &["terminal", "popups"], &mut |popups| {
        for (key, value) in popups.as_object_mut().into_iter().flatten() {
            let rest = value.as_str().and_then(|v| v.strip_prefix("tamagotchi."));
            if let Some(rest) = rest.filter(|_| key.ends_with("_source")) {
                *value = format!("mons.{rest}").into();
            }
        }
    });
}

/// Every `[ports]` value from `[ports.categories]`: base + place in `members` * stride, and `pinned` as it is. It runs
/// after the merge, so moving a category in any tier moves its ports.
fn derive_ports(data: &mut Value) {
    let Some(ports) = data.get_mut("ports").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(Value::Object(categories)) = ports.get("categories").cloned() else {
        return;
    };
    let categories: BTreeMap<String, Value> = categories.into_iter().collect();
    for category in categories.values().filter(|category| category.is_object()) {
        let number = |key: &str, default| category.get(key).map_or(Some(default), py::int);
        let (Some(base), Some(stride)) = (number("base", 0), number("stride", 1)) else {
            continue;
        };
        for (place, member) in (0i64..).zip(category["members"].as_array().into_iter().flatten()) {
            if let Some(name) = member.as_str().filter(|name| !name.is_empty()) {
                let port = base.saturating_add(place.saturating_mul(stride));
                ports.insert(name.into(), port.into());
            }
        }
        for (name, port) in category["pinned"].as_object().into_iter().flatten() {
            if let Some(port) = py::int(port) {
                ports.insert(name.clone(), port.into());
            }
        }
    }
}

/// Settings that widen what a service may run or who may reach it (`[settings_page].fixed`) stay as the shipped and the
/// machine's own files have them, whatever a person's own file or the `database` says.
fn keep_fixed(data: &mut Value, tiers: &TierDirs, database: Option<&Value>) {
    fn fixed_paths(data: &Value) -> Vec<String> {
        let named = section(data, "settings_page")["fixed"].clone();
        let named = named.as_array().into_iter().flatten();
        std::iter::once("settings_page")
            .chain(named.filter_map(Value::as_str).filter(|n| !n.is_empty()))
            .map(str::to_owned)
            .collect()
    }
    /// The layer sets it, or puts a value in place of a table on the way to it.
    fn touches(layer: &Value, dotted: &str) -> bool {
        let mut node = layer;
        for part in dotted.split('.') {
            match node.as_object().map(|table| table.get(part)) {
                None => return true,
                Some(None) => return false,
                Some(Some(inner)) => node = inner,
            }
        }
        true
    }
    let names = fixed_paths(data);
    let set = |layer: &Value| names.iter().any(|name| touches(layer, name));
    let own = tiers.own();
    let mut own = own.iter().filter_map(|path| read_layer(path).ok()?);
    if !database.is_some_and(set) && !own.any(|layer| set(&layer)) {
        return;
    }
    let trusted = merge_layers(tiers.below_user());
    for dotted in fixed_paths(&trusted) {
        let want = dotted_get(&trusted, &dotted);
        let (parents, leaf) = dotted.rsplit_once('.').unwrap_or(("", &dotted));
        let mut node = Some(&mut *data);
        for part in parents.split('.').filter(|part| !part.is_empty()) {
            node = node.and_then(|table| {
                let table = table.as_object_mut()?;
                if want.is_some() && !table.get(part).is_some_and(Value::is_object) {
                    table.insert(part.into(), json!({}));
                }
                table.get_mut(part)
            });
        }
        let Some(table) = node.and_then(Value::as_object_mut) else {
            continue;
        };
        match want {
            Some(value) => {
                table.insert(leaf.into(), value.clone());
            }
            None => {
                table.shift_remove(leaf);
            }
        }
    }
}

fn dotted_get<'a>(data: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted
        .split('.')
        .try_fold(data, |node, part| node.as_object()?.get(part))
}

fn dotted_table<'a>(
    data: &'a mut Value,
    dotted: &str,
) -> Option<(&'a mut Map<String, Value>, String)> {
    let (parents, leaf) = match dotted.rsplit_once('.') {
        Some((parents, leaf)) => (Some(parents), leaf),
        None => (None, dotted),
    };
    let node = parents
        .into_iter()
        .flat_map(|parents| parents.split('.'))
        .try_fold(data, |node, part| node.as_object_mut()?.get_mut(part))?;
    Some((node.as_object_mut()?, leaf.to_owned()))
}

// ---- TOML text --------------------------------------------------------------------------------

fn quote_key(key: &str) -> String {
    let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if !key.is_empty() && key.chars().all(bare) {
        return key.to_owned();
    }
    quote(key)
}

fn quote(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            c if c != '\t' && c.is_ascii_control() => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A value in TOML's inline syntax.
pub fn toml_inline(value: &Value) -> String {
    if let Some(text) = literal(value) {
        return text.to_owned();
    }
    match value {
        Value::Null => "nan".into(), // a number the configuration cannot hold
        Value::Bool(on) => on.to_string(),
        Value::Number(_) => py::repr(value),
        Value::String(text) => quote(text),
        Value::Array(rows) => {
            let rows: Vec<_> = rows.iter().map(toml_inline).collect();
            format!("[{}]", rows.join(", "))
        }
        Value::Object(rows) => {
            let rows: Vec<_> = rows
                .iter()
                .map(|(key, value)| format!("{} = {}", quote_key(key), toml_inline(value)))
                .collect();
            format!("{{ {} }}", rows.join(", "))
        }
    }
}

/// A configuration as TOML, keys in order: plain values, then tables, then arrays of tables.
pub fn to_toml(data: &Value) -> String {
    fn write(data: &Value, prefix: &str) -> String {
        let sorted: BTreeMap<&String, &Value> = data.as_object().into_iter().flatten().collect();
        let is_table = |value: &Value| as_table(value).is_some();
        let of_tables = |value: &Value| {
            let rows = value.as_array().filter(|rows| !rows.is_empty());
            rows.is_some_and(|rows| rows.iter().all(is_table))
        };
        let name = |key: &str| match prefix {
            "" => quote_key(key),
            prefix => format!("{prefix}.{}", quote_key(key)),
        };
        let mut lines = Vec::new();
        for (key, value) in &sorted {
            if !is_table(value) && !value.is_null() && !of_tables(value) {
                lines.push(format!("{} = {}", quote_key(key), toml_inline(value)));
            }
        }
        for (key, value) in sorted.iter().filter(|(_, value)| is_table(value)) {
            let name = name(key);
            lines.push(format!("\n[{name}]"));
            lines.push(write(value, &name));
        }
        for (key, value) in sorted.iter().filter(|(_, value)| of_tables(value)) {
            let name = name(key);
            for row in value.as_array().into_iter().flatten() {
                lines.push(format!("\n[[{name}]]"));
                lines.push(write(row, &name));
            }
        }
        lines.join("\n")
    }
    write(data, "")
}

// ---- checking a posted configuration -----------------------------------------------------------

/// Why this TOML must not replace the settings; empty when it may.
pub fn validate_config(app: &App, toml_text: &str, live: Option<&Value>) -> Vec<String> {
    let limit = py::int(&section(&merged(app), "portal")["config_max_body_bytes"]);
    let Some(limit) = limit.and_then(|limit| usize::try_from(limit).ok()) else {
        crate::warning!("Portal configuration safety cap unavailable");
        return vec!["[portal].config_max_body_bytes did not resolve".into()];
    };
    if toml_text.len() > limit {
        return vec![format!(
            "Config too large: {} bytes exceeds the {limit}-byte safety cap ([portal].config_max_body_bytes).",
            toml_text.len()
        )];
    }
    let Some(parsed) = parse_toml(toml_text) else {
        crate::warning!("Configuration TOML parse failed");
        return vec!["Invalid TOML syntax".into()];
    };
    let filled = |data: &Value, name: &str| as_table(&data[name]).is_some_and(|t| !t.is_empty());
    let mut errors = Vec::new();
    for name in ["identity", "ports"] {
        if live.is_some_and(|live| filled(live, name)) && !filled(&parsed, name) {
            errors.push(format!(
                "Refusing to drop critical [{name}] section -- it is present in the live config and losing it bricks \
                 the deploy."
            ));
        }
    }
    let user = parsed["identity"].get("mios_user");
    if user.is_some_and(|user| user.as_str().is_none_or(|user| user.trim().is_empty())) {
        errors.push("[identity].mios_user must be a non-empty string.".into());
    }
    for (key, value) in parsed["ports"].as_object().into_iter().flatten() {
        if key == "stack_id" || as_table(value).is_some() || value.is_array() {
            continue;
        }
        match value.as_i64() {
            None => errors.push(format!("[ports].{key} must be an integer 1-65535.")),
            Some(1..=65535) => {}
            Some(_) => errors.push(format!("[ports].{key} is out of the valid 1-65535 range.")),
        }
    }
    errors
}

/// `section.key` -> the line, from 1, that sets it.
fn key_lines(toml_text: &str) -> HashMap<String, usize> {
    static HEADER: LazyLock<Regex> =
        LazyLock::new(|| regex(r"^\[\[?\s*([^\]]+?)\s*\]\]?\s*(#.*)?$"));
    static KEY: LazyLock<Regex> = LazyLock::new(|| regex(r#"^([A-Za-z0-9_.\-"]+)\s*="#));
    let (mut lines, mut table) = (HashMap::new(), String::new());
    for (number, line) in (1..).zip(toml_text.lines()) {
        let line = line.trim();
        if let Some(found) = HEADER.captures(line) {
            table = found[1].replace(['"', ' '], "");
            lines.entry(table.clone()).or_insert(number);
        } else if let Some(found) = KEY.captures(line) {
            let key = found[1].replace('"', "");
            let path = if table.is_empty() {
                key
            } else {
                format!("{table}.{key}")
            };
            lines.entry(path).or_insert(number);
        }
    }
    lines
}

/// Every value of the wrong type or range, as `{field, line, message}`: a port is 1-65535, `[identity].mios_user` is not
/// empty, and any other plain value keeps the type of the one it replaces.
pub fn config_field_errors(toml_text: &str, live: Option<&Value>) -> Vec<Value> {
    fn kind(value: &Value) -> Option<&'static str> {
        match value {
            Value::Bool(_) => Some("boolean"),
            Value::Number(number) if number.is_f64() => Some("number"),
            Value::Number(_) => Some("integer"),
            Value::String(_) => Some("string"),
            // An infinity or nan; a date has no kind.
            value if literal(value)?.ends_with(['f', 'n']) => Some("number"),
            _ => None,
        }
    }
    fn walk(node: &Value, live: Option<&Value>, prefix: &str, wrong: &mut Vec<(String, String)>) {
        for (key, value) in node.as_object().into_iter().flatten() {
            let path = match prefix {
                "" => key.clone(),
                prefix => format!("{prefix}.{key}"),
            };
            let old = live.and_then(|live| live.as_object()?.get(key));
            if as_table(value).is_some() {
                walk(value, old, &path, wrong);
                continue;
            }
            let (is, was) = (kind(value), old.and_then(kind));
            let message = if prefix == "ports" && path != "ports.stack_id" && !value.is_array() {
                match value.as_i64() {
                    None => "must be an integer 1-65535".into(),
                    Some(1..=65535) => continue,
                    Some(_) => "is out of the valid 1-65535 range".into(),
                }
            } else if path == "identity.mios_user" {
                if value.as_str().is_some_and(|user| !user.trim().is_empty()) {
                    continue;
                }
                "must be a non-empty string".into()
            } else {
                match (is, was) {
                    (Some("integer"), Some("number")) => continue,
                    (Some(is), Some(was)) if is != was => format!("must be a {was}, not a {is}"),
                    _ => continue,
                }
            };
            wrong.push((path, message));
        }
    }
    let Some(parsed) = parse_toml(toml_text) else {
        return Vec::new(); // validate_config refuses the syntax
    };
    let lines = key_lines(toml_text);
    let mut wrong = Vec::new();
    walk(&parsed, live, "", &mut wrong);
    wrong
        .into_iter()
        .map(|(field, message)| {
            let above = field.rsplit_once('.').map_or(field.as_str(), |(at, _)| at);
            let line = lines.get(&field).or_else(|| lines.get(above));
            json!({"field": field, "line": line, "message": message})
        })
        .collect()
}

/// The TOML of a posted configuration: the body itself, or `{"toml": "<text>"}`; None when it is neither.
pub fn portal_post_toml(content_type: &str, body: &[u8]) -> Option<String> {
    let kind = content_type.split(';').next().unwrap_or_default().trim();
    if !kind.eq_ignore_ascii_case("application/json") {
        return String::from_utf8(body.to_vec()).ok();
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(envelope) => Some(envelope.get("toml")?.as_str()?.to_owned()),
        Err(error) => {
            crate::warning!("Invalid JSON posted to /portal/config: {error}");
            None
        }
    }
}

// ---- secrets in a served configuration ----------------------------------------------------------

/// What stands in place of a secret in a served configuration.
pub const REDACTED: &str = "<redacted>";

/// A copy with every secret hidden: the known keys, each `[security.secret_keys].paths` path, then every key named in
/// its `keys`.
pub fn redact_secrets(data: &Value) -> Value {
    /// An array of tables on the way applies the rest of the path to each row; nothing is created.
    fn hide_path(node: &mut Value, dotted: &str) {
        if let Value::Array(rows) = node {
            return rows.iter_mut().for_each(|row| hide_path(row, dotted));
        }
        let (part, rest) = match dotted.split_once('.') {
            Some((part, rest)) => (part, Some(rest)),
            None => (dotted, None),
        };
        match (node.as_object_mut().and_then(|t| t.get_mut(part)), rest) {
            (Some(inner), Some(rest)) => hide_path(inner, rest),
            (Some(inner), None) => *inner = REDACTED.into(),
            (None, _) => {}
        }
    }
    fn hide_keys(node: &mut Value, secret: &[&str]) {
        match node {
            Value::Array(rows) => rows.iter_mut().for_each(|row| hide_keys(row, secret)),
            Value::Object(rows) => {
                for (key, value) in rows {
                    let named = |name: &&str| {
                        let short = name.strip_prefix("MIOS_");
                        name.eq_ignore_ascii_case(key)
                            || short.is_some_and(|short| short.eq_ignore_ascii_case(key))
                    };
                    if key == "keys" && value.is_array() {
                        continue; // the list of names itself
                    }
                    if secret.iter().any(named) {
                        *value = REDACTED.into();
                    } else {
                        hide_keys(value, secret);
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = data.clone();
    let named = section(data, "security.secret_keys");
    let texts = |key: &str| -> Vec<&str> {
        let rows = named[key].as_array().into_iter().flatten();
        rows.filter_map(Value::as_str).collect()
    };
    for (table, key) in [
        ("portal", "password"),
        ("portal", "secret"),
        ("ai", "api_key"),
    ] {
        if data[table].is_object() {
            hide_path(&mut out, &format!("{table}.{key}"));
        }
    }
    for path in texts("paths").into_iter().filter(|path| !path.is_empty()) {
        hide_path(&mut out, path);
    }
    hide_keys(&mut out, &texts("keys"));
    out
}

fn has_redacted(value: &Value) -> bool {
    match value {
        Value::Object(rows) => rows.values().any(has_redacted),
        Value::Array(rows) => rows.iter().any(has_redacted),
        value => value == REDACTED,
    }
}

/// An array with a hidden value must come back exactly as it was served: after an edit its places no longer say which
/// secret belongs where.
fn redacted_arrays_match(posted: &Value, served: Option<&Value>) -> bool {
    match posted {
        Value::Array(_) => !has_redacted(posted) || served == Some(posted),
        Value::Object(rows) => rows.iter().all(|(key, value)| {
            redacted_arrays_match(
                value,
                served.and_then(|served| served.as_object()?.get(key)),
            )
        }),
        _ => true,
    }
}

/// Every hidden value takes back the one at its path in `live`; None, to be left out, where there is none.
fn restore_redacted(posted: Value, live: Option<&Value>) -> Option<Value> {
    Some(match posted {
        Value::Object(rows) => rows
            .into_iter()
            .filter_map(|(key, value)| {
                let below = live.and_then(|live| live.as_object()?.get(&key));
                Some((key, restore_redacted(value, below)?))
            })
            .collect(),
        Value::Array(rows) => (0..)
            .zip(rows)
            .filter_map(|(place, value)| {
                restore_redacted(
                    value,
                    live.and_then(|live| live.as_array()?.get::<usize>(place)),
                )
            })
            .collect(),
        value if value == REDACTED => return live.cloned(),
        value => value,
    })
}

// ---- the operator's switches ---------------------------------------------------------------------

/// `{dotted: bool}`: the `[security.operator_tier]` switches as root acts on them, from the file root publishes; empty
/// while it cannot be read.
pub fn operator_toggles_view(data: &Value) -> Map<String, Value> {
    let path = py::str_or_empty(&section(data, "paths")["run_operator_toggles"]);
    let view = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let Some(Value::Object(mut view)) = view else {
        return Map::new();
    };
    view.retain(|_, value| value.is_boolean());
    view
}

/// A copy that shows each published switch wherever its table exists.
pub fn overlay_operator_toggles(data: &Value) -> Value {
    let mut out = data.clone();
    for (dotted, value) in operator_toggles_view(data) {
        if let Some((table, leaf)) = dotted_table(&mut out, &dotted) {
            table.insert(leaf, value);
        }
    }
    out
}

/// The dotted keys a pattern names where `base` has their tables; `*` stands for every table there.
fn expand_toggle(base: &Value, pattern: &str) -> Vec<String> {
    let (parents, leaf) = pattern.rsplit_once('.').unwrap_or(("", pattern));
    let mut found = vec![(String::new(), base)];
    for part in parents.split('.').filter(|_| !parents.is_empty()) {
        found = found
            .into_iter()
            .flat_map(|(prefix, node)| {
                let mut tables: Vec<_> = node
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(name, inner)| inner.is_object() && (part == "*" || *name == part))
                    .map(|(name, inner)| (format!("{prefix}{name}."), inner))
                    .collect();
                tables.sort_by(|a, b| a.0.cmp(&b.0));
                tables
            })
            .collect();
    }
    found
        .into_iter()
        .map(|(prefix, _)| format!("{prefix}{leaf}"))
        .collect()
}

/// The `[security.operator_tier]` keys this save changes, for the root helper. A typed credential is taken out of
/// `data`, so it never lands in this account's own file. A switch counts when it differs from what root acts on, and
/// stays, so the Portal shows what was saved. The shipped and the machine's files alone say which keys these are.
fn take_operator_tier(
    data: &mut Value,
    base: &Value,
    live: Option<&Value>,
) -> BTreeMap<String, Value> {
    let policy = section(base, "security.operator_tier");
    let listed = |key: &str| -> Vec<String> {
        let rows = policy[key].as_array().into_iter().flatten();
        rows.map(py::str).collect()
    };
    let mut updates = BTreeMap::new();
    for dotted in listed("values") {
        let typed = dotted_table(data, &dotted).and_then(|(table, leaf)| table.shift_remove(&leaf));
        if let Some(Value::String(text)) = typed {
            if !text.is_empty() && text != REDACTED {
                updates.insert(dotted, text.into());
            }
        }
    }
    let Some(live) = live else {
        return updates;
    };
    let acted = operator_toggles_view(base);
    for dotted in listed("toggles")
        .iter()
        .flat_map(|pattern| expand_toggle(base, pattern))
    {
        let value = dotted_get(data, &dotted).filter(|value| value.is_boolean());
        if value.is_some() && value != acted.get(&dotted).or_else(|| dotted_get(live, &dotted)) {
            updates.extend(value.cloned().map(|value| (dotted, value)));
        }
    }
    updates
}

/// `mios_credentials.inbox_submit()`: queue the keys for the root helper, proved by the Portal's login.
fn inbox_submit(
    base: &Value,
    updates: &BTreeMap<String, Value>,
    proof: &str,
) -> Result<String, String> {
    let toml = |value: &Value| toml::Value::try_from(value).map_err(|e| e.to_string());
    let paths = toml(&json!({ "paths": section(base, "paths") }))?;
    let updates = updates
        .iter()
        .map(|(key, value)| Ok((key.clone(), toml(value)?)))
        .collect::<Result<_, String>>()?;
    mios_credentials::inbox_submit(&paths, &updates, proof).map_err(|e| e.to_string())
}

// ---- saving a person's settings -------------------------------------------------------------------

/// Why a save was refused; nothing was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    /// The files a save is compared with, or takes its hidden values from, did not resolve.
    TiersUnresolved,
    /// An array with hidden values was edited.
    AmbiguousRedactedArray,
    Failed(String),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SaveError::TiersUnresolved => {
                "Refusing the save: the current config did not resolve, so it cannot be diffed or its <redacted> \
                 markers restored; nothing was written"
            }
            SaveError::AmbiguousRedactedArray => {
                "Refusing the save: a redacted array was edited or cannot be matched to its destination layer. Reload \
                 or supply explicit values; nothing was written."
            }
            SaveError::Failed(why) => why,
        })
    }
}

impl std::error::Error for SaveError {}

/// What applies without the person's own files. An error rather than a gap: an empty base would copy every tier upward.
pub fn lower_tiers(tiers: &TierDirs) -> Result<Value, SaveError> {
    let mut base = json!({});
    for path in tiers.below_user() {
        if let Some(layer) = read_layer(&path)? {
            deep_merge(&mut base, layer);
        }
    }
    derive_ports(&mut base); // the posted ports are derived as well
    Ok(base)
}

/// What `new` sets that `base` does not have or has otherwise.
fn difference(new: &Value, base: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in new.as_object().into_iter().flatten() {
        match base.get(key) {
            Some(below) if as_table(value).is_some() && as_table(below).is_some() => {
                let inner = difference(value, below);
                if !inner.is_empty() {
                    out.insert(key.clone(), inner.into());
                }
            }
            Some(below) if below == value => {}
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    out
}

/// `delta` without the values that are in use already and come from elsewhere (the environment, a drop-in): saving the
/// whole configuration would copy them into the person's file.
fn only_saved_here(
    delta: Map<String, Value>,
    live: Option<&Value>,
    own: Option<&Value>,
) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in delta {
        let used = live.and_then(|live| live.as_object()?.get(&key));
        let mine = own.and_then(|own| own.as_object()?.get(&key));
        let table = as_table(&value).is_some();
        match value {
            Value::Object(inner) if table && used.and_then(as_table).is_some() => {
                let inner = only_saved_here(inner, used, mine);
                if !inner.is_empty() {
                    out.insert(key, inner.into());
                }
            }
            value if mine.is_some() || used != Some(&value) => {
                out.insert(key, value);
            }
            _ => {}
        }
    }
    out
}

/// Write what `data` changes over the shipped and the machine's settings to the person's own file, in one step.
///
/// Hidden values come back from the tiers below plus that file, so each secret stays in its own layer. `live` is the
/// configuration in use, None when it did not load. A changed operator credential or switch is queued for the root
/// helper, proved by `proof`, the password the Portal session signed in with; a queue that fails refuses the whole save.
/// It reads and parses files: not for the async threads. One save at a time: the caller holds the lock under which it
/// compared the settings with what the person had loaded.
pub fn write_user_config(
    app: &App,
    data: &Value,
    live: Option<&Value>,
    proof: &str,
) -> Result<(), SaveError> {
    let tiers = TierDirs::of(app);
    let base = lower_tiers(&tiers)?;
    let own = read_layer(&tiers.user);
    let mut data = data.clone();
    let queued = take_operator_tier(&mut data, &base, live);
    if has_redacted(&data) {
        let unread = tiers.own().iter().any(|path| read_layer(path).is_err());
        if live.is_none() || unread {
            return Err(SaveError::TiersUnresolved);
        }
        let mut kept = base.clone();
        if let Ok(Some(own)) = &own {
            deep_merge(&mut kept, own.clone());
        }
        if !redacted_arrays_match(&data, Some(&redact_secrets(&kept))) {
            return Err(SaveError::AmbiguousRedactedArray);
        }
        data = restore_redacted(data, Some(&kept)).unwrap_or_default();
    }
    let own = own.ok().flatten();
    let delta = only_saved_here(difference(&data, &base), live, own.as_ref());

    let failed = |error: std::io::Error| SaveError::Failed(error.to_string());
    let folder = tiers.user.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(folder).map_err(failed)?;
    // Mode 0600 from the start, and removed again unless it takes the place of the settings.
    let mut file = tempfile::NamedTempFile::new_in(folder).map_err(failed)?;
    file.write_all(to_toml(&delta.into()).as_bytes())
        .map_err(failed)?;
    if !queued.is_empty() {
        let keys = queued.keys().cloned().collect::<Vec<_>>().join(", ");
        match inbox_submit(&base, &queued, proof) {
            Ok(name) => crate::info!("Queued {keys} for the operator tier (request {name})"),
            Err(why) => {
                crate::error!(
                    "Refusing the save: the operator-tier keys ({keys}) could not be queued for the root helper"
                );
                return Err(SaveError::Failed(why));
            }
        }
    }
    file.persist(&tiers.user).map_err(|e| failed(e.error))?;
    reload(app);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTS: &str = "[ports]\nagent_pipe = 8640\nhermes = 9\nstack_id = 1\nmcp = 8650\n";
    const SECRET: &str = "sentinel-9f3c7a1e";

    /// The shipped settings as they are in the source tree.
    fn shipped() -> Value {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        parse_toml(&text).unwrap()
    }

    /// Runs only in the process the next test starts, because the database login comes from the environment.
    #[test]
    #[ignore = "started by settings_are_read_checked_and_shown_as_in_python"]
    fn ask_a_silent_database() {
        if std::env::var_os("MIOS_TEST_SILENT").is_none() {
            return;
        }
        let app = App::from_process();
        let ask = || {
            let begun = Instant::now();
            assert_eq!(toml_section(&app, "ai")["model"], "file");
            begun.elapsed()
        };
        assert!(ask() > Duration::from_secs(1));
        for _ in 0..2 {
            std::thread::sleep(ASK_AGAIN);
            assert!(ask() < ASK_AGAIN / 4);
        }
        // The files are kept as they were read until somebody asks for a new look.
        let own = TierDirs::of(&app).user;
        std::fs::create_dir_all(own.parent().unwrap()).unwrap();
        std::fs::write(own, "[ai]\nmodel = 'mine'\ndb_authoritative = false\n").unwrap();
        assert_eq!(merged(&app)["ai"]["model"], "file");
        assert_eq!(reload(&app)["ai"]["model"], "mine");
        assert_eq!(toml_section(&app, "ai")["model"], "mine");
    }

    #[test]
    fn settings_are_read_checked_and_shown_as_in_python() {
        // The home of a process without HOME is that of its account.
        let accounts =
            "root:x:0:0:root:/root:/bin/sh\nbad\nmios-ai:x:990:991::/var/lib/mios:/bin/sh\n";
        for (uid, home) in [(990, Some("/var/lib/mios")), (991, None)] {
            assert_eq!(home_of(accounts, uid).as_deref(), home, "{uid}");
        }
        let homeless = TierDirs::of(&App::for_test("", &[("HOME", "")]));
        assert_eq!(homeless.user, Path::new("/.config/mios/mios.toml"));

        // Text: the quotes of a variable go when it is read, and a default stays verbatim.
        for (raw, read) in [
            ("http://localhost:8500/v1", "http://localhost:8500/v1"),
            ("\"quoted\"", "quoted"),
            ("'single'", "single"),
            ("", ""),
            ("\"\"", ""),
            ("a\"b", "a\"b"),
        ] {
            let app = App::for_test("", &[("SET", raw)]);
            for default in ["", "dflt", "'d'"] {
                assert_eq!(env_str(&app, "SET", default), read, "{raw}");
                assert_eq!(env_str(&app, "UNSET", default), default);
            }
            assert_eq!(app.env()["SET"], raw, "the environment itself is unchanged");
        }

        // A section, its variables filled in.
        let app = App::for_test(
            "[t]\na = 0\nurl = '${HOST}/$HOST/${NONE}'\n[dispatch]\nn = 0\n",
            &[("HOST", "h"), ("RAW", " ${X} "), ("ELEVEN", "11")],
        );
        assert_eq!(effective_env(&app, "RAW"), "");
        let filled = json!({"a": 0, "url": "h/h/${NONE}"});
        for (name, table) in [("t", filled), ("t.a", json!({})), ("none", json!({}))] {
            assert_eq!(toml_section(&app, name), table, "{name}");
        }
        let mut dated = parse_toml(
            "d = 2026-01-02\nm = 2026-01-02T03:04:05.12Z\n\
             h = { n = nan, t = [07:32:00, -inf, 2026-01-02t03:04:05-00:00, 07:32:00.0] }",
        )
        .unwrap();
        for name in ["d", "m"] {
            assert_eq!(section(&dated, name), json!({}), "{name}");
        }
        expand(&app, &mut dated, &|text| text.into());
        let list = json!(["07:32:00", "-inf", "2026-01-02 03:04:05+00:00", "07:32:00"]);
        let texts = json!({"d": "2026-01-02", "m": "2026-01-02 03:04:05.120000+00:00", "h": {"n": "nan", "t": list}});
        assert_eq!(dated, texts);

        // Numbers and switches: the variable, the table, the default.
        for (name, key, default, read) in [
            ("ELEVEN", "none", 4, 11),
            ("NONE", "none", 4, 4),
            ("NONE", "none", 0, 0),
            ("NONE", "n", 4, 0),
        ] {
            assert_eq!(dispatch_num(&app, name, key, default), read, "{name} {key}");
        }
        for (env, table, default, read) in [
            (Some("5"), json!({"k": 3}), 1, 5),
            (Some("'7'"), json!({"k": 0}), 5, 7),
            (None, json!({"k": 3}), 1, 3),
            (None, json!({}), 7, 7),
            (None, json!({"k": 0}), 7, 0),
            (None, json!({}), 0, 0),
            (None, json!({"k": "x"}), 5, 5),
            (Some("notanumber"), json!({"k": 9}), 1, 9),
            (Some("x"), json!({"k": 0}), 5, 0),
        ] {
            let set: Vec<_> = env.map(|text| ("E", text)).into_iter().collect();
            let got = cfg_num(&App::for_test("", &set), &table, "E", "k", default);
            assert_eq!(got, read, "{env:?} {table}");
        }
        let empty = App::for_test("", &[("E", "")]);
        for (text, read) in [("1.5", 1.5), ("2.5", 2.5)] {
            assert_eq!(cfg_num(&empty, &json!({"k": text}), "E", "k", 0.0), read);
        }
        let on = json!({"on": "yes"});
        assert!(
            cfg_bool(&app, &on, "NONE", "on", false) && !cfg_num(&app, &on, "NONE", "on", true)
        );

        // agent-pipe's own port.
        let (ports, legacy) = ("MIOS_PORTS_AGENT_PIPE", "MIOS_PORT_AGENT_PIPE");
        #[rustfmt::skip]
        let cases = [
            ("agent_pipe = 9700", &[][..], 9700),
            ("agent_pipe = 8700\nstack_id = 1", &[], 18700),
            ("agent_pipe = 9701\nstack_id = -1", &[], 9701),
            ("agent_pipe = 9702", &[(ports, "${MIOS_PORTS_AGENT_PIPE}")], 9702),
            ("agent_pipe = 9702", &[(ports, "${X}"), (legacy, "9100")], 9100),
            ("agent_pipe = 9702", &[(ports, "8650"), (legacy, "9100")], 8650),
            ("agent_pipe = 9703", &[(ports, "99999"), (legacy, "notaport")], 9703),
            ("agent_pipe = 8640\nstack_id = 1", &[(ports, "${X}"), (legacy, "70000")], 18640),
            ("agent_pipe = 8640\nstack_id = 1", &[(legacy, "81")], 81),
        ];
        for (toml, env, port) in cases {
            let app = App::for_test(&format!("[ports]\n{toml}"), env);
            assert_eq!(agent_pipe_port(&app), Ok(port), "{toml} {env:?}");
        }
        assert_eq!(
            agent_pipe_port(&App::for_test("", &[])).unwrap_err().to_string(),
            "error: ports.agent_pipe is missing or not a valid TCP port\n  --> mios.toml [ports].agent_pipe\n  help: \
             set [ports].agent_pipe in mios.toml or export MIOS_PORTS_AGENT_PIPE"
        );

        // A wrong number names the file that sets it, the highest one with this value, and shows the line.
        let root = tempfile::tempdir().unwrap();
        let (host, own) = (root.path().join("mios.toml"), root.path().join("own.toml"));
        let at = |path: &Path| path.to_str().unwrap().to_owned();
        let env = [
            ("MIOS_TOML_ROOT", at(root.path())),
            ("MIOS_HOST_TOML", at(&host)),
            ("MIOS_USER_TOML", at(&own)),
        ];
        let env: Vec<_> = env.iter().map(|(key, path)| (*key, &**path)).collect();
        let word = "[ports]\r\nagent_pipe = 1\r\nmcp = 'x'  # n\r\n";
        let high = "[ports]\nagent_pipe = 70000\nmcp = 1\n";
        let date = "[ports]\nagent_pipe = 2024-01-02\nmcp = 1\n";
        let mcp = "mcp = 'x' is not a valid int";
        let port = "ports.agent_pipe is missing or not a valid TCP port";
        for (host_text, own_text, wrong, place) in [
            (word, "", mcp, Some((&host, "[ports].mcp\n  = span: bytes 29..32, line 3\n   3 | mcp = 'x'  # n\n     |       ^^^\n"))),
            (word, "ports = { mcp = 'x' }", mcp, Some((&own, "[ports].mcp\n  help"))),
            ("[ports]\nmcp = 'y'", "[ports\nmcp = 'x'", mcp, None),
            (word, "#\u{fffd}", mcp, None),
            (high, "", port, Some((&host, "[ports].agent_pipe\n  = span: bytes 21..26, line 2\n   2 | agent_pipe = 70000\n     |              ^^^^^\n"))),
            (date, "", port, Some((&host, "[ports].agent_pipe\n  = span: bytes 21..31, line 2\n   2 | agent_pipe = 2024-01-02\n     |              ^^^^^^^^^^\n"))),
            (high, "a folder", port, Some((&host, "[ports].agent_pipe\n  = span: bytes 21..26"))),
        ] {
            std::fs::write(&host, host_text).unwrap();
            // U+FFFD stands for a byte that is not UTF-8.
            let own_bytes: Vec<u8> = match own_text.strip_suffix('\u{fffd}') {
                Some(text) => [text.as_bytes(), b"\xff"].concat(),
                None => own_text.into(),
            };
            if own_text == "a folder" {
                std::fs::remove_file(&own).unwrap();
                std::fs::create_dir(&own).unwrap();
            } else {
                std::fs::write(&own, own_bytes).unwrap();
            }
            let used = if wrong == mcp { "[ports]\nagent_pipe = 1\nmcp = 'x'" } else { host_text };
            let said = App::for_test(used, &env).part::<Config>().check().unwrap_err();
            let (path, line) = place.map_or(("mios.toml".into(), "[ports].mcp\n  help"), |(path, line)| (at(path), line));
            assert!(said.starts_with(&format!("error: {wrong}\n  --> {path} {line}")), "{host_text} {own_text}: {said}");
        }

        for (toml, said) in [
            (
                "[ports]\nagent_pipe = 1\nmcp = 'abc'",
                Err("error: mcp = 'abc' is not a valid int\n  --> mios.toml [ports].mcp\n  help: set [ports].mcp to a int or remove it"),
            ),
            ("[ports]\nagent_pipe = 1", Ok(())),
        ] {
            let checked = App::for_test(toml, &[]).part::<Config>().check();
            assert_eq!(checked, said.map_err(str::to_owned), "{toml}");
        }

        // The database decides unless somebody says no.
        for (toml, env, decides) in [
            ("", None, true),
            ("[ai]\ndb_authoritative = true", None, true),
            ("[ai]\ndb_authoritative = false", None, false),
            ("[ai]\ndb_authoritative = ''", None, false),
            ("[ai]\ndb_authoritative = 0", None, false),
            ("[ai]\ndb_authoritative = false", Some("Yes"), true),
            ("", Some("no"), false),
            ("", Some(""), false),
        ] {
            let env: Vec<_> = env
                .map(|text| ("MIOS_DB_AUTHORITATIVE", text))
                .into_iter()
                .collect();
            assert_eq!(
                db_authoritative(&App::for_test(toml, &env)),
                decides,
                "{toml} {env:?}"
            );
        }

        // The constants, first as they are without any setting.
        let config = App::for_test("[ports]\nagent_pipe = 8640\n", &[]).part::<Config>();
        assert_eq!((config.port, config.mcp_server_port), (8640, None));
        assert!(!config.backend_is_light && config.client_tools_passthrough);
        assert!(config.agent_auth_by_hostport.lock().unwrap().is_empty());
        assert_eq!(
            config.auth_hostports,
            HashSet::from(["localhost:8720".into()])
        );
        assert_eq!(config.heavy_probe_ttl, 30.0);
        #[rustfmt::skip]
        let cases = [
            ("light_base", &config.light_base, "http://localhost:8500"),
            ("backend", &config.backend, "http://localhost:8720/v1"),
            ("backend_hostport", &config.backend_hostport, "localhost:8720"),
            ("backend_model", &config.backend_model, "hermes-agent"),
            ("tool_backend", &config.tool_backend, "http://localhost:8500/v1"),
            ("tool_backend_model", &config.tool_backend_model, "granite4.1:8b"),
            ("ingress_key", &config.ingress_key, ""),
            ("stack_model", &config.stack_model, "granite4.1:8b"),
            ("micro_model", &config.micro_model, "granite4.1:8b"),
            ("micro_endpoint", &config.micro_endpoint, "http://localhost:8500/v1"),
        ];
        for (name, value, read) in cases {
            assert_eq!(value, read, "{name}");
        }
        let named = [
            ("MIOS_AGENT_PIPE_BACKEND", "http://b:1/v1//"),
            ("MIOS_MICRO_ENDPOINT", "http://m:2/v1/"),
        ];
        let config = App::for_test(PORTS, &named).part::<Config>();
        assert_eq!(
            (&*config.backend, &*config.backend_hostport),
            ("http://b:1/v1", "b:1")
        );
        assert_eq!(
            config.auth_hostports,
            HashSet::from(["b:1", "localhost:8720"].map(String::from))
        );
        assert_eq!(config.micro_endpoint, "http://m:2/v1");
        let app = App::for_test(
            &format!("{PORTS}[routing]\nrouter_ctx = 1000\nprefilter_conversational_bypass_mode = 'off'\n[ai]\nagent_model = 'MiOS AI'\n"),
            &[
                ("MIOS_AI_MODEL", "m"),
                ("MIOS_PORTS_LLM_LIGHT", "81"),
                ("MIOS_AGENT_PIPE_BACKEND_LIGHT", "on"),
                ("MIOS_ROUTER_CTX", "many"),
                ("MIOS_REFINE_ENDPOINT", "http://r/"),
            ],
        );
        let config = app.part::<Config>();
        assert_eq!(config.check(), Ok(()));
        assert_eq!((config.port, config.mcp_server_port), (18640, Some(8650)));
        assert_eq!(
            (&*config.backend, config.backend_is_light),
            ("http://localhost:81/v1", true)
        );
        assert_eq!((&*config.refine_model, &*config.router_model), ("m", "m"));
        assert_eq!(config.refine_endpoint, "http://r");
        assert_eq!(config.prefilter_classify_input_chars, 500);
        assert_eq!(config.prefilter_conversational_bypass_mode, "off");
        let hosts = ["localhost:81", "localhost:8720"].map(String::from);
        assert_eq!(config.auth_hostports, HashSet::from(hosts));
        assert!(is_agent_alias(&app, "mios_ai") && !is_agent_alias(&app, "m"));
        for (toml, env) in [(PORTS, &[("MIOS_REFINE_ATTEMPTS", "two")][..]), ("", &[])] {
            assert!(
                App::for_test(toml, env).part::<Config>().check().is_err(),
                "{toml}"
            );
        }

        // What tomllib reads, with a number beyond 64 bits brought to the nearest.
        for (text, read) in [
            (
                "9223372036854775807000 = 1\na = 99999999999999999999 # n\nb = [-1_0000_0000_0000_0000_0000, 7]\n[t]\n\
                 c = { d = 0xFFFF_FFFF_FFFF_FFFF, e = 0b1, f = 'x 99999999999999999999' }",
                json!({"9223372036854775807000": 1, "a": i64::MAX, "b": [i64::MIN, 7],
                    "t": {"c": {"d": i64::MAX, "e": 1, "f": "x 99999999999999999999"}}}),
            ),
            (
                "a = 0001-01-01\nb = 23:59:59\nc = ':60'",
                json!({"a": {LITERAL: "0001-01-01"}, "b": {LITERAL: "23:59:59"}, "c": ":60"}),
            ),
        ] {
            assert_eq!(parse_toml(text), Some(read), "{text}");
        }
        for text in [
            "\u{feff}a = 1",
            "a = 0000-01-01",
            "[t]\na = [{b = 0000-01-01T00:00:00Z}]",
            "a = 23:59:60",
            "a = 2020-01-01T23:59:60Z",
            "a = 099999999999999999999",
            "a = 99999999999999999999x",
            "a = 9999999999__9999999999",
            "a = 99999999999999999999_",
            "a = 1 99999999999999999999",
            &format!("a = {}", "9".repeat(4301)),
            &"a = 1\n".repeat(2),
        ] {
            assert_eq!(parse_toml(text), None, "{text}");
            assert_eq!(parse_posted(text), None, "{text}");
        }
        // A posted text nested past any setting is refused.
        let keys = ["a"; 70].join(".");
        for (tables, taken) in [(100, false), (2, false), (1, true)] {
            let open = format!("{keys} = {{").repeat(tables);
            let text = format!("{open}b = 1{}", "}".repeat(tables));
            let read = parse_posted(&text);
            assert_eq!(read.is_some(), taken, "{tables}");
            assert!(!taken || read == parse_toml(&text), "{tables}");
        }

        // Settings written as text read back the same.
        let shipped = shipped();
        assert!(
            parse_toml(&to_toml(&shipped)).as_ref() == Some(&shipped),
            "the shipped settings"
        );
        for data in [
            json!({"a": {"rows": [[1, 2], ["x", {"k": "v", "n": [1]}]], "q": "a\"b\\c\nd"}}),
            json!({"time": {LITERAL: "2026-07-18T12:00:00Z"}}),
        ] {
            assert_eq!(parse_toml(&to_toml(&data)), Some(data));
        }
        for text in [
            "a = \"q\\\"\\\\\\n\\u0007\"\nf = 1e+16\n\n[t]\nl = [[1, 2.5], [{ \"b c\" = true }]]\n\n[t.u]\n\n\n[[r]]\nn = 1\n\n[[r]]\n",
            "\n[meta]\nmios_version = \"0.3.0\"\n\n[test_section]\nkey = \"val\"\n\n[[test_section.arr]]\na = 1\n\n[[test_section.arr]]\nb = 2",
            // A table that only looks like a date stays a table.
            "\n[x]\n\"$toml\" = \"1\\n[serve.web]\\nenabled = true\"",
        ] {
            assert_eq!(to_toml(&parse_toml(text).unwrap()), text);
        }
        // A date and a table replace each other whole, and an empty text replaces nothing.
        let mut data = parse_toml("a = 2024-01-02\nb = { x = 1 }\nc = 'kept'").unwrap();
        deep_merge(
            &mut data,
            parse_toml("a = { x = 1 }\nb = inf\nc = ''").unwrap(),
        );
        assert_eq!(to_toml(&data), "b = inf\nc = \"kept\"\n\n[a]\nx = 1");

        // A posted configuration is checked, and no answer repeats a value of it.
        let app = App::for_test("[portal]\nconfig_max_body_bytes = 4096\n", &[]);
        let live = json!({"identity": {"mios_user": "u"}, "ports": {"a": 1}});
        let lost = |name| {
            format!(
                "Refusing to drop critical [{name}] section -- it is present in the live config and losing it bricks \
                 the deploy."
            )
        };
        let (user, port) = (
            "[identity]\nmios_user = 'operator'\n",
            "[ports]\nagent_pipe = 8640\n",
        );
        let no_user = "[identity].mios_user must be a non-empty string.";
        let no_port = "[ports].agent_pipe must be an integer 1-65535.";
        #[rustfmt::skip]
        let cases = [
            (format!("{user}{port}hermes = 8642\n"), Some(&live), vec![]),
            (port.into(), Some(&live), vec![lost("identity")]),
            (user.into(), Some(&live), vec![lost("ports")]),
            (String::new(), Some(&live), vec![lost("identity"), lost("ports")]),
            // A date is no section either.
            ("identity = 2024-01-01\n[ports]\na = 1".into(), Some(&live), vec![lost("identity")]),
            ("[misc]\nfoo = 1\n".into(), None, vec![]),
            (format!("{user}[ports]\nagent_pipe = 70000\n"), None, vec!["[ports].agent_pipe is out of the valid 1-65535 range.".into()]),
            (format!("{user}[ports]\nagent_pipe = '8640'\n"), None, vec![no_port.into()]),
            (format!("[identity]\nmios_user = '   '\n{port}"), None, vec![no_user.into()]),
            ("this is = = not toml [[[".into(), None, vec!["Invalid TOML syntax".into()]),
            ("a = [".into(), None, vec!["Invalid TOML syntax".into()]),
            (format!("[portal]\npassword = \"{SECRET}\"\n[broken\n"), Some(&live), vec!["Invalid TOML syntax".into()]),
            (format!("[identity]\nmios_user = \"\"\ndefault_password = \"{SECRET}\"\n[ports]\nagent_pipe = \"not-a-port\"\n[portal]\npassword = \"{SECRET}\"\n"),
             Some(&live), vec![no_user.into(), no_port.into()]),
        ];
        for (posted, live, errors) in cases {
            assert_eq!(validate_config(&app, &posted, live), errors, "{posted}");
            let fields = Value::from(config_field_errors(&posted, live)).to_string();
            assert!(!fields.contains(SECRET), "{fields}");
        }
        let small = App::for_test("[portal]\nconfig_max_body_bytes = 99\n", &[]);
        assert_eq!(validate_config(&small, &" ".repeat(99), None), [""; 0]);
        let large = validate_config(&small, &" ".repeat(100), None);
        assert!(large[0].starts_with("Config too large: 100"), "{large:?}");
        assert_eq!(validate_config(&App::for_test("", &[]), "", None).len(), 1);
        // Each wrong value has its line.
        let live =
            json!({"identity": {"mios_user": "u"}, "ports": {"a": 1}, "x": {"on": true, "f": 1.5}});
        let posted = "[identity]\nmios_user = ' '\n[ports]\na = 0\nb = true\nstack_id = 0\n[x]\non = 1\nf = 2\n";
        assert_eq!(
            validate_config(&app, posted, Some(&live)),
            [
                no_user,
                "[ports].a is out of the valid 1-65535 range.",
                "[ports].b must be an integer 1-65535."
            ]
        );
        let numbers = parse_toml("n = 1\nf = 1.5\nd = 1").unwrap();
        for (posted, live, wrong) in [
            (
                posted,
                &live,
                json!([
                    {"field": "identity.mios_user", "line": 2, "message": "must be a non-empty string"},
                    {"field": "ports.a", "line": 4, "message": "is out of the valid 1-65535 range"},
                    {"field": "ports.b", "line": 5, "message": "must be an integer 1-65535"},
                    {"field": "x.on", "line": 8, "message": "must be a boolean, not a integer"}
                ]),
            ),
            (
                "n = inf\nf = nan\nd = 2024-01-02",
                &numbers,
                json!([{"field": "n", "line": 1, "message": "must be a integer, not a number"}]),
            ),
        ] {
            assert_eq!(
                Value::from(config_field_errors(posted, Some(live))),
                wrong,
                "{posted}"
            );
        }
        for (kind, body, toml) in [
            ("text/plain", "a = 1", Some("a = 1")),
            ("application/toml", "a = 1", Some("a = 1")),
            ("Application/JSON; q", r#"{"toml": "a"}"#, Some("a")),
            ("application/json", r#"{"toml": 5}"#, None),
            ("application/json", "not json", None),
            ("application/json", r#"{"config": {"a": 1}}"#, None),
            ("application/json", r#"["toml", "a = 1"]"#, None),
        ] {
            assert_eq!(
                portal_post_toml(kind, body.as_bytes()).as_deref(),
                toml,
                "{body}"
            );
        }

        // What a served configuration hides.
        let paths = [
            "auth.password",
            "auth.luks_passphrase",
            "field.sysrescue.password",
            "autounattend.accounts.password",
            "autounattend.service.svc_password",
            "absent.table.key",
        ];
        for (label, data, hidden) in [
            (
                "named keys at any depth",
                json!({"portal": {"password": "", "secret": "s", "user": "op"}, "ai": {"api_key": "k", "endpoint": "e"},
                    "security": {"secret_keys": {"keys": ["MIOS_GITHUB_TOKEN", "Webhook_Secret", 7]}},
                    "a": {"b": {"c": {"github_token": "t1", "GitHub_Token": "t2", "mios_github_token": "n"}}},
                    "remotes": [{"name": "o", "GITHUB_TOKEN": "t3"}, [{"webhook_secret": "t4"}]],
                    "svc": {"webhook_secret": {"nested": "whole-table"}, "keys": ["github_token"]},
                    "list": ["github_token"]}),
                &[
                    "/portal/password",
                    "/portal/secret",
                    "/ai/api_key",
                    "/a/b/c/github_token",
                    "/a/b/c/GitHub_Token",
                    "/a/b/c/mios_github_token",
                    "/remotes/0/GITHUB_TOKEN",
                    "/remotes/1/0/webhook_secret",
                    "/svc/webhook_secret",
                ][..],
            ),
            (
                "the fixed paths alone",
                json!({"x": {"github_token": "t"}, "ai": {"endpoint": "e"}}),
                &["/ai/api_key"],
            ),
            (
                "paths, through each row of an array",
                json!({"auth": {"password": "a", "luks_passphrase": "l", "policy": "plain"},
                    "field": {"sysrescue": {"username": "kept", "password": "s"}},
                    "autounattend": {"accounts": [{"name": "one", "password": "1"}, {"name": "two", "password": "2"}, "row"],
                        "service": {"svc_password": "svc"}},
                    "security": {"secret_keys": {"keys": [], "paths": paths}}}),
                &[
                    "/auth/password",
                    "/auth/luks_passphrase",
                    "/field/sysrescue/password",
                    "/autounattend/accounts/0/password",
                    "/autounattend/accounts/1/password",
                    "/autounattend/service/svc_password",
                ],
            ),
        ] {
            let mut served = data.clone();
            for path in hidden {
                if let Some(value) = served.pointer_mut(path) {
                    *value = REDACTED.into();
                }
            }
            assert_eq!(redact_secrets(&data), served, "{label}");
        }
        // The shipped paths hide what the machine's own file fills in, and without them it would be served.
        let mut filled = shipped;
        let own = [
            ("pgvector.pass", "fixture-pg"),
            ("field.sysrescue.wipe_passphrase", "fixture-wipe"),
            ("adguard.admin_password_bcrypt", "$2b$fixture"),
        ];
        for (dotted, value) in own {
            let (table, key) = dotted_table(&mut filled, dotted).unwrap();
            table.insert(key, value.into());
        }
        let served = |data: &Value| {
            let text = redact_secrets(data).to_string();
            own.map(|(_, value)| text.contains(value))
        };
        assert_eq!(served(&filled), [false; 3]);
        let paths = filled["security"]["secret_keys"]["paths"]
            .as_array_mut()
            .unwrap();
        paths.retain(|path| own.iter().all(|(dotted, _)| path != dotted));
        assert_eq!(served(&filled), [true; 3]);

        // A hidden value that comes back takes the one in use, or goes.
        assert_eq!(REDACTED, "<redacted>");
        let live = json!({"portal": {"password": "live-pw", "user": "op"}, "env": {"list": ["x"]},
            "remotes": [{"name": "a", "github_token": "ghp_a"}, {"name": "b", "github_token": "ghp_b"}]});
        let posted = json!({"portal": {"password": REDACTED, "secret": REDACTED, "user": "edited"},
            "remotes": [{"name": "a", "github_token": REDACTED}, {"name": "b", "github_token": REDACTED},
                {"name": "c", "github_token": REDACTED}],
            "env": {"list": [REDACTED, REDACTED, "kept"]}, "ai": {"api_key": REDACTED}});
        let restored = json!({"portal": {"password": "live-pw", "user": "edited"},
            "remotes": [{"name": "a", "github_token": "ghp_a"}, {"name": "b", "github_token": "ghp_b"}, {"name": "c"}],
            "env": {"list": ["x", "kept"]}, "ai": {}});
        assert!(has_redacted(&posted) && !has_redacted(&restored));
        assert_eq!(restore_redacted(posted, Some(&live)), Some(restored));
        let posted = json!({"ai": {"api_key": REDACTED, "endpoint": "e"}});
        assert_eq!(
            restore_redacted(posted, None),
            Some(json!({"ai": {"endpoint": "e"}}))
        );

        // A silent database is asked once and given up.
        let part = Merged::default();
        let (speak, words) = channel::<Value>();
        let limit = Duration::from_millis(50);
        assert_eq!(part.database(limit, move || words.recv().ok()), None);
        // The first question is still open, so this one is not asked.
        assert_eq!(part.database(limit, || Some(json!("second"))), None);
        speak.send(json!("late")).unwrap();
        let late = std::iter::repeat_with(|| part.database(limit, || Some(json!("new"))))
            .find(Option::is_some)
            .flatten();
        assert!(late == Some(json!("late")) || late == Some(json!("new")));
        assert_eq!(part.database(limit, || None), None);
        // One that starts late gives the sections.
        let app = App::for_test("[ai]\nmodel = 'file'", &[("MIOS_TOML_ROOT", "/nowhere")]);
        let (part, tiers) = (app.part::<Merged>(), TierDirs::of(&app));
        let data = files(&app);
        ask_again(&part, &tiers, &data, || None);
        assert!(part.held().as_ref().unwrap().unanswered.is_some());
        let stored = || Some(json!({"ai": {"model": "stored"}}));
        // An answer to files that are no longer in use changes nothing.
        ask_again(&part, &tiers, &Arc::new(json!({})), stored);
        assert_eq!(toml_section(&app, "ai")["model"], "file");
        ask_again(&part, &tiers, &data, stored);
        assert_eq!(toml_section(&app, "ai")["model"], "stored");
        assert_eq!(merged(&app)["ai"]["model"], "file");
        // One that accepts and says nothing holds only the start.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let root = tempfile::tempdir().unwrap();
        let vendor = root.path().join("usr/share/mios");
        std::fs::create_dir_all(&vendor).unwrap();
        let text = "[ai]\nmodel = 'file'\ndb_authoritative = true\n";
        std::fs::write(vendor.join("mios.toml"), text).unwrap();
        let port = silent.local_addr().unwrap().port().to_string();
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "kernel::config::tests::ask_a_silent_database",
            ])
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap())
            .env("MIOS_TOML_ROOT", root.path())
            .env("XDG_CONFIG_HOME", root.path().join("home"))
            .env("MIOS_PGVECTOR_HOST", "127.0.0.1")
            .env("MIOS_PORTS_PGVECTOR", port)
            .env("MIOS_TEST_SILENT", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && said.contains("1 passed"), "{said}");
    }

    const VENDOR: &str = r#"
[identity]
username = "user"
default_password = "shipped"
[portal]
password = "shipped-pw"
[ai]
api_key = ""
endpoint = "vendor"
[ports.categories.agent]
base = 8700
stride = 10
members = ["agent_pipe", "prefilter"]
[security.secret_keys]
keys = ["MIOS_GITHUB_TOKEN", "Webhook_Secret"]
paths = ["identity.default_password", "absent.table.key", 7]
[security.operator_tier]
values = ["identity.default_password"]
toggles = ["serve.*.enabled"]
[settings_page]
fixed = ["security.secret_keys"]
[serve.web]
enabled = false
[section]
key1 = "vendor_val"
key2 = "vendor_val2"
[deep.unknown.nested]
github_token = "s4"
label = "kept"
curve = [[0, 30], [80, {at = 100}]]
[svc.webhook_secret]
value = "s5"
[matrix]
rows = [[{name = "north", github_token = "s3"}]]
[[remotes]]
name = "a"
github_token = "s1"
[[remotes]]
name = "b"
GITHUB_TOKEN = "s2"
enabled = true
[tamagotchi]
zoom = 1
"#;
    const HOST: &str =
        "[portal]\nsecret = 'host-cookie'\n[section]\nkey2 = 'host_val2'\nkey3 = 'host_val3'\n";
    const OWN: &str = "[portal]\npassword = \"mine\"\n[ai]\napi_key = \"my-key\"\n";

    struct Place {
        folder: tempfile::TempDir,
        app: Arc<App>,
    }

    /// The shipped file above, the machine's and a person's own.
    fn install(own: &str) -> Place {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        let env = [
            ("MIOS_VENDOR_TOML", file("vendor.toml")),
            ("MIOS_VENDOR_TOML_D", file("vendor.d")),
            ("MIOS_HOST_TOML", file("host.toml")),
            ("MIOS_HOST_TOML_D", file("host.d")),
            ("MIOS_USER_TOML", file("own.toml")),
            ("MIOS_USER_TOML_D", file("own.d")),
        ];
        let env = env.each_ref().map(|(key, value)| (*key, value.as_str()));
        let app = App::for_test("", &env);
        let place = Place { folder, app };
        for (name, text) in [
            ("vendor.toml", VENDOR),
            ("host.toml", HOST),
            ("own.toml", own),
        ] {
            place.put(name, text);
        }
        place
    }

    impl Place {
        fn at(&self, name: &str) -> PathBuf {
            self.folder.path().join(name)
        }
        fn put(&self, name: &str, text: &str) {
            std::fs::create_dir_all(self.at(name).parent().unwrap()).unwrap();
            std::fs::write(self.at(name), text).unwrap();
        }
        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.at(name)).unwrap()
        }
        fn in_use(&self) -> Value {
            let tiers = TierDirs::of(&self.app);
            let loaded = Loaded::of(&tiers, merge_layers(tiers.layer_paths()), None);
            loaded.merged.as_ref().clone()
        }
        fn save(&self, posted: &Value, proof: &str) -> Result<(), SaveError> {
            write_user_config(&self.app, posted, Some(&self.in_use()), proof)
        }
        /// What the inbox holds, each request as its text, readable by this account alone.
        fn queued(&self) -> Vec<String> {
            use std::os::unix::fs::PermissionsExt;
            let entries = std::fs::read_dir(self.at("inbox")).into_iter().flatten();
            entries
                .map(|entry| {
                    let entry = entry.unwrap();
                    assert!(entry.file_name().to_str().unwrap().ends_with(".toml"));
                    let mode = entry.metadata().unwrap().permissions().mode();
                    assert_eq!(mode & 0o777, 0o600);
                    std::fs::read_to_string(entry.path()).unwrap()
                })
                .collect()
        }
    }

    #[test]
    fn a_save_keeps_what_a_person_changed_and_each_secret_in_its_file() {
        use std::os::unix::fs::PermissionsExt;
        // The layers, highest last, with the database over them when it decides.
        let place = install(
            "[mons]\nzoom = 2\n[portal]\npassword = 'mine'\n[section]\nkey3 = 'user_val3'\nkey4 = 'user_val4'\n\
             [security.secret_keys]\nkeys = []\npaths = []\n",
        );
        let tiers = TierDirs::of(&place.app);
        let files = || merge_layers(tiers.layer_paths());
        let database = json!({
            "mons": {"zoom": 7},
            "settings_page": {"fixed": []},
            "security": {"secret_keys": {"keys": []}},
            "agents": {"dbonly": {"model": "m"}},
            "section": {"key3": "db_val3", "key4": "db_val4"},
            "ports": {"categories": {"own": {"base": 5, "members": ["moved"]}}, "moved": 9},
        });
        let loaded = Loaded::of(&tiers, files(), Some(database));
        assert_eq!(loaded.files["mons"]["zoom"], 2);
        let secret_keys = parse_toml(VENDOR).unwrap()["security"]["secret_keys"].clone();
        for data in [&loaded.merged, &loaded.sections] {
            assert_eq!(data["mons"]["zoom"], 7);
            assert_eq!(data["agents"]["dbonly"]["model"], "m");
            // Only root decides which names are secret.
            assert_eq!(data["security"]["secret_keys"], secret_keys);
        }
        assert_eq!(loaded.merged["portal"]["password"], "mine");
        assert_eq!(loaded.merged["ports"]["prefilter"], 8710);
        assert_eq!(loaded.merged["ports"]["moved"], 5);
        assert_eq!(loaded.sections["ports"]["moved"], 9);
        assert!(loaded.sections.get("portal").is_none());
        let live = place.in_use();
        for (data, key3, key4) in [
            (&live, "user_val3", "user_val4"),
            (&*loaded.merged, "db_val3", "db_val4"),
        ] {
            let section =
                json!({"key1": "vendor_val", "key2": "host_val2", "key3": key3, "key4": key4});
            assert_eq!(data["section"], section);
        }
        assert_eq!(live["security"]["secret_keys"], secret_keys);
        assert_eq!(
            (&live["mons"], &live["ports"]["prefilter"]),
            (&json!({"zoom": 2}), &json!(8710))
        );
        let on = json!({"ai": {"db_authoritative": true}});
        for (switch, files, decided) in [
            (Some("Yes"), &json!({}), true),
            (Some("on"), &on, false),
            (None, &on, true),
            (None, &json!({}), true),
        ] {
            let env: Vec<_> = switch
                .map(|text| ("MIOS_DB_AUTHORITATIVE", text))
                .into_iter()
                .collect();
            assert_eq!(
                decides(&App::for_test("", &env), files),
                decided,
                "{switch:?}"
            );
        }

        // A file the resolver reads otherwise is read here.
        let place = install("huge = 99999999999999999999\n[theme]\npalette_name = 'night'\n");
        let tiers = TierDirs::of(&place.app);
        place.put("host.d/marked.toml", "\u{feff}[mons]\nzoom = 9\n");
        for (file, otherwise) in [
            ("own.toml", true),
            ("vendor.toml", false),
            ("host.d/marked.toml", true),
        ] {
            assert_eq!(read_otherwise(&place.at(file)), otherwise, "{file}");
        }
        place.put(
            "host.d/palette.toml",
            "[colors]\nbg = '#000000'\nfg = '#ffffff'\n[theme.palettes.night]\nlabel = 'Night'\nbg = '#111111'\n\
             [theme.palettes.night.dark]\naccent = '#222222'\n",
        );
        let data = read_files(&tiers);
        assert_eq!(data["huge"], i64::MAX);
        assert_ne!(data["mons"]["zoom"], 9);
        assert_eq!(data["colors"], json!({"bg": "#111111", "fg": "#ffffff"}));
        assert_eq!(data["theme"]["palette"]["dark"]["accent"], "#222222");
        assert_eq!(data["theme"]["palette"].get("light"), None);

        // Exactly the secrets are hidden from the page, and without the list of paths one of them is served.
        let mut live = install(OWN).in_use();
        let mut served = live.clone();
        for path in [
            "/portal/password",
            "/portal/secret",
            "/ai/api_key",
            "/identity/default_password",
            "/deep/unknown/nested/github_token",
            "/svc/webhook_secret",
            "/matrix/rows/0/0/github_token",
            "/remotes/0/github_token",
            "/remotes/1/GITHUB_TOKEN",
        ] {
            *served.pointer_mut(path).unwrap() = REDACTED.into();
        }
        assert_eq!(redact_secrets(&live), served);
        assert_eq!(parse_toml(&to_toml(&served)).unwrap(), served);
        live["security"]["secret_keys"]["paths"].take();
        assert_eq!(
            redact_secrets(&live)["identity"]["default_password"],
            "shipped"
        );

        // What the page sends back, edited, over a person's file and a drop-in above it: the file afterwards, or why
        // it stays as it was.
        const OPAQUE: Result<Value, SaveError> = Err(SaveError::AmbiguousRedactedArray);
        let mine = |more: Value| {
            let mut own = parse_toml(OWN).unwrap();
            deep_merge(&mut own, more);
            Ok(own)
        };
        let renamed = json!({"identity": {"username": "new"}});
        let own_row = format!("{OWN}[[remotes]]\nname = 'mine'\ngithub_token = 'own-row'\n");
        let above = "[portal]\npassword = 'd-pw'\nsecret = 'd-cookie'\n";
        let same_rows = "[[remotes]]\nname = 'a'\ngithub_token = 'd1'\n[[remotes]]\nname = 'b'\nGITHUB_TOKEN = 'd2'\nenabled = true\n";
        let typed = json!([{"name": "a", "github_token": "s1"}, {"name": "b", "GITHUB_TOKEN": "s2", "enabled": 1}]);
        let shipped_rows = json!([{"name": "a", "github_token": "s1"}, {"name": "b", "GITHUB_TOKEN": "s2", "enabled": true}]);
        let fresh = json!([{"name": "new", "github_token": "explicit"}]);
        type Edit<'a> = &'a dyn Fn(&mut Value);
        /// Label, the person's file, the drop-in, the edit, the file afterwards.
        type Echo<'a> = (
            &'a str,
            &'a str,
            &'a str,
            Edit<'a>,
            Result<Value, SaveError>,
        );
        /// Label, the person's file, the switches root published, the edit, the login, the requests and the file.
        type Queue<'a> = (
            &'a str,
            &'a str,
            &'a str,
            Edit<'a>,
            &'a str,
            Option<(Vec<String>, Value)>,
        );
        let rename: Edit = &|p| p["identity"]["username"] = "new".into();
        #[rustfmt::skip]
        let cases: [Echo; 19] = [
            ("nothing", "", "", &|_| {}, Ok(json!({}))),
            ("a value", "", "", rename, Ok(renamed.clone())),
            ("each secret stays where it is", OWN, "", rename, mine(renamed.clone())),
            ("a drop-in's secrets stay there", OWN, above, rename, mine(renamed.clone())),
            ("values of a lower file are not copied", "", "", &|p| p["section"] = json!({"key1": "vendor_val", "key2": "host_val2", "key3": "user_val3", "key4": "new_val"}),
             Ok(json!({"section": {"key3": "user_val3", "key4": "new_val"}}))),
            ("a hidden value of no secret is dropped", "", "", &|p| {
                p["deep"]["unknown"]["other"] = json!({"github_token": REDACTED, "note": "new"});
                p["orphan"] = json!({"github_token": REDACTED, "n": 1, "list": ["kept"]});
            }, Ok(json!({"deep": {"unknown": {"other": {"note": "new"}}}, "orphan": {"n": 1, "list": ["kept"]}}))),
            ("but not out of a list", OWN, "", &|p| p["orphan"] = json!({"list": [REDACTED, "kept"]}), OPAQUE),
            ("a row edited", OWN, "", &|p| p["remotes"][0]["name"] = "renamed".into(), OPAQUE),
            ("rows reordered", OWN, "", &|p| p["remotes"].as_array_mut().unwrap().reverse(), OPAQUE),
            ("a row inserted", OWN, "", &|p| p["remotes"].as_array_mut().unwrap().insert(0, json!({"name": "new", "github_token": "explicit"})), OPAQUE),
            ("a row removed", OWN, "", &|p| drop(p["remotes"].as_array_mut().unwrap().remove(0)), OPAQUE),
            ("a nested row edited", OWN, "", &|p| p["matrix"]["rows"][0][0]["name"] = "south".into(), OPAQUE),
            ("true made 1 in a row", OWN, "", &|p| p["remotes"][1]["enabled"] = 1.into(), OPAQUE),
            ("rows typed anew", OWN, "", &|p| p["remotes"] = fresh.clone(), mine(json!({"remotes": fresh}))),
            ("typed rows keep their types", OWN, "", &|p| p["remotes"] = typed.clone(), mine(json!({"remotes": typed}))),
            ("the shipped rows typed out", &own_row, "", &|p| p["remotes"] = shipped_rows.clone(), mine(json!({}))),
            ("a person's own rows stay", &own_row, "", rename, mine(json!({"identity": {"username": "new"}, "remotes": [{"name": "mine", "github_token": "own-row"}]}))),
            ("other rows of a drop-in", OWN, "[[remotes]]\nname = 'higher'\ngithub_token = 'd1'\n", &|_| {}, OPAQUE),
            ("like rows of a drop-in stay there", OWN, same_rows, rename, mine(renamed.clone())),
        ];
        for (label, own, above, edit, saved) in cases {
            let place = install(own);
            if !above.is_empty() {
                place.put("own.d/20-above.toml", above);
            }
            let before = place.in_use();
            let mut posted = redact_secrets(&before);
            edit(&mut posted);
            let done = place.save(&posted, "login").map(|()| {
                let mode = std::fs::metadata(place.at("own.toml"))
                    .unwrap()
                    .permissions();
                assert_eq!(mode.mode() & 0o777, 0o600, "{label}");
                place.read("own.toml")
            });
            if done.is_err() {
                assert_eq!(place.read("own.toml"), own, "{label}");
            }
            assert_eq!(done, saved.map(|saved| to_toml(&saved)), "{label}");
            for table in ["portal", "ai"] {
                assert_eq!(place.in_use()[table], before[table], "{label}");
            }
            if !above.is_empty() {
                assert_eq!(place.read("own.d/20-above.toml"), above, "{label}");
            }
            let left = 3 + usize::from(!above.is_empty());
            assert_eq!(
                std::fs::read_dir(place.folder.path()).unwrap().count(),
                left,
                "{label}"
            );
        }

        // A file that cannot be read refuses the save and stays as it is; once it reads, the same save goes through.
        let broken = format!("[portal]\npassword = \"{SECRET}\n");
        for (file, hidden) in [
            ("own.toml", true),
            ("own.d/10-broken.toml", true),
            ("host.toml", false),
            ("vendor.toml", false),
        ] {
            let place = install(OWN);
            let mut posted = if hidden {
                redact_secrets(&place.in_use())
            } else {
                json!({})
            };
            posted["identity"] = json!({"username": "new"});
            let good = std::fs::read_to_string(place.at(file)).unwrap_or_default();
            place.put(file, &broken);
            let own = place.read("own.toml");
            let entries = || std::fs::read_dir(place.folder.path()).unwrap().count();
            let count = entries();
            let refused = place.save(&posted, "login").unwrap_err();
            assert_eq!(refused, SaveError::TiersUnresolved, "{file}");
            assert_eq!(entries(), count, "{file}");
            let why = refused.to_string();
            assert!(
                why.contains("nothing was written") && !why.contains(SECRET),
                "{why}"
            );
            assert_eq!(
                (place.read(file), place.read("own.toml")),
                (broken.clone(), own),
                "{file}"
            );
            place.put(file, &good);
            assert_eq!(place.save(&posted, "login"), Ok(()), "{file}");
            let saved = parse_toml(&place.read("own.toml")).unwrap();
            assert_eq!(saved["identity"]["username"], "new", "{file}");
        }
        // Without the settings in use, nothing can take the place of a hidden value.
        let place = install(OWN);
        let hidden = redact_secrets(&place.in_use());
        for (posted, saved) in [
            (&hidden, Err(SaveError::TiersUnresolved)),
            (&renamed, Ok(())),
        ] {
            let refused = saved.is_err();
            assert_eq!(write_user_config(&place.app, posted, None, "login"), saved);
            assert_eq!(
                place.read("own.toml") == OWN,
                refused,
                "without settings in use"
            );
        }

        // The file is the one the environment names, else the one in the person's home.
        for (named, file) in [
            (Some("elsewhere/mios.toml"), "elsewhere/mios.toml"),
            (None, ".config/mios/mios.toml"),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let root = folder.path().to_str().unwrap();
            let named = named.map(|name| format!("{root}/{name}"));
            let mut env = vec![("HOME", root), ("MIOS_TOML_ROOT", root)];
            env.extend(named.as_deref().map(|name| ("MIOS_USER_TOML", name)));
            let app = App::for_test("", &env);
            assert_eq!(
                write_user_config(&app, &renamed, Some(&json!({})), ""),
                Ok(())
            );
            let saved = std::fs::read_to_string(folder.path().join(file)).unwrap();
            assert_eq!(parse_toml(&saved).as_ref(), Some(&renamed), "{file}");
            assert_eq!(std::fs::read_dir(root).unwrap().count(), 1, "{file}");
        }

        // What JSON cannot hold is saved as it was.
        let text =
            "at = 2024-01-02T03:04:05Z\nday = 2024-01-02\nlist = [1.0, inf, nan]\nlow = -inf\n\
                    mixed = [{ a = 1 }, 1]\n\n[t]\ntimes = [03:04:05]";
        let place = install(text);
        assert_eq!(to_toml(&parse_toml(text).unwrap()), text);
        let mut posted = redact_secrets(&place.in_use());
        posted["zoom"] = 2.into();
        assert_eq!(place.save(&posted, "login"), Ok(()));
        assert_eq!(
            place.read("own.toml").trim_end(),
            text.replace("\n\n[t]", "\nzoom = 2\n\n[t]")
        );

        // A typed credential or a changed switch is queued for root with the proof of the login, and the credential
        // never lands in the person's own file. A switch counts against what root acts on, published for this account.
        let request =
            |row: &str, proof: &str| vec![format!("{row}\nrequest.proof = \"{proof}\"\n")];
        let typed = request(
            "identity.default_password = \"typed\"",
            "ef67a482bf80d7da8ab90a6c61b0eed0391356589475258334b4c7a921d64fca",
        );
        let off = request(
            "serve.web.enabled = false",
            "b65616b8b2858121bd9c0f99603ddcffeca00134978d5bd1289cb7d1937d4f62",
        );
        let on = request(
            "serve.web.enabled = true",
            "5673d51b2f359994a35b503bb051b6d8540e9ed14e55d0cb8caeacd8721bd735",
        );
        let stale = "[identity]\ndefault_password = 'stale'\n";
        let shown_on = json!({"serve": {"web": {"enabled": true}}});
        let published = r#"{"serve.web.enabled": true, "no.table": true, "x": 1}"#;
        let type_in: Edit = &|p| p["identity"]["default_password"] = "typed".into();
        let switch = |on: bool| move |p: &mut Value| p["serve"]["web"]["enabled"] = on.into();
        #[rustfmt::skip]
        let cases: [Queue; 9] = [
            ("nothing", "", "", &|_| {}, "login", Some((vec![], json!({})))),
            ("a typed credential", "", "", type_in, "login", Some((typed, json!({})))),
            ("one without a login", "", "", type_in, "", None),
            ("one without an inbox", "no inbox", "", type_in, "login", None),
            ("the switch as root has it", "", published, &|_| {}, "login", Some((vec![], shown_on.clone()))),
            ("switched off", "", published, &switch(false), "login", Some((off, json!({})))),
            ("off as this account alone sees it", "", "", &switch(false), "login", Some((vec![], json!({})))),
            ("switched on, over a credential left here", stale, "", &switch(true), "login", Some((on.clone(), shown_on))),
            ("switched on without a login", "", "", &switch(true), "", None),
        ];
        for (label, own, published, edit, proof, saved) in cases {
            let place = install(if own == "no inbox" { "" } else { own });
            if own != "no inbox" {
                std::fs::create_dir(place.at("inbox")).unwrap();
            }
            let (inbox, toggles) = (place.at("inbox"), place.at("toggles.json"));
            let paths = json!({"paths": {"run_credential_inbox_dir": inbox, "run_operator_toggles": toggles}});
            place.put("host.toml", &format!("{HOST}{}", to_toml(&paths)));
            if !published.is_empty() {
                place.put("toggles.json", published);
            }
            let mut posted = overlay_operator_toggles(&redact_secrets(&place.in_use()));
            assert_eq!(
                posted["serve"]["web"]["enabled"],
                !published.is_empty(),
                "{label}"
            );
            assert!(posted.get("no").is_none());
            edit(&mut posted);
            let before = place.read("own.toml");
            let entries = || std::fs::read_dir(place.folder.path()).unwrap().count();
            let count = entries();
            let done = place.save(&posted, proof);
            assert_eq!(entries(), count, "{label}");
            match saved {
                Some((queued, own)) => {
                    assert_eq!(done, Ok(()), "{label}");
                    assert_eq!(place.queued(), queued, "{label}");
                    assert_eq!(parse_toml(&place.read("own.toml")), Some(own), "{label}");
                }
                None => {
                    assert!(
                        matches!(&done, Err(SaveError::Failed(why)) if !why.contains("typed")),
                        "{label}"
                    );
                    assert_eq!(place.queued(), [""; 0], "{label}");
                    assert_eq!(place.read("own.toml"), before, "{label}");
                }
            }
        }
        // Several keys are one request, in order.
        let folder = tempfile::tempdir().unwrap();
        let base = json!({"paths": {"run_credential_inbox_dir": folder.path()}});
        let updates = BTreeMap::from([
            ("portal.password".to_owned(), json!("a \"b\"")),
            ("serve.web.enabled".to_owned(), json!(true)),
        ]);
        assert!(inbox_submit(&base, &updates, "").is_err());
        let name = inbox_submit(&base, &updates, "login").unwrap();
        assert_eq!(
            std::fs::read_to_string(folder.path().join(name)).unwrap(),
            "portal.password = \"a \\\"b\\\"\"\nserve.web.enabled = true\n\
             request.proof = \"86cb426d8eb6c36bb0441f68dc7b4cebe40e9779d88f34f2146c5c454733ecdb\"\n"
        );
    }
}
