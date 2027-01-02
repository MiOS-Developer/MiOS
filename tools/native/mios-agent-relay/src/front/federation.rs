// AI-hint: Caller-owned MCP servers run as the caller and re-exported under their namespace, with cached catalogs and bounded restarts.
// AI-related: tools/native/mios-agent-relay/src/front/observe.rs, usr/share/mios/mios.toml [mcp.federation], usr/share/doc/mios/blender-mcp.md
//! A server id that any system layer declares belongs to the shared agent service and never runs here.
//! One declared only in the caller's own layers runs as the caller, with a minimal environment.
//! Members start on a listing without a cached catalog or on a call, never on a timer.
use super::{client::Client, common::*};
use crate::{arr, obj};
use mios_resolver::{layers, merge::deep_merge};
use mios_runtime::support::Json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{pipe, PipeReader, Read, Write},
    net::Ipv4Addr,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::{atomic::AtomicBool, Arc, Mutex},
    thread::{self, Thread},
    time::{Duration, Instant},
};

/// [mcp.federation] numbers: least, most, whole. All are required.
const NUMBERS: [(&str, f64, f64, bool); 6] = [
    ("startup_timeout_s", 1.0, 600.0, false),
    ("call_timeout_s", 1.0, 3600.0, false),
    ("restart_backoff_s", 0.0, 3600.0, false),
    ("max_tools_per_server", 1.0, 1024.0, true),
    ("idle_stop_s", 0.0, 86400.0, false),
    ("max_restarts", 1.0, 100.0, true),
];
const BACKOFF_CAP_S: f64 = 3600.0;
/// How long close() waits for a member that is still starting or stopping.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
/// How long a member that close() terminates while it starts has before it is killed.
const TERM_WAIT: Duration = Duration::from_secs(2);
/// What a member inherits besides its declared env table; everything else stays in this process.
pub(super) const INHERITED: [&str; 6] = ["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"];

struct Policy {
    enabled: bool,
    serve_http: bool,
    catalog_cache: bool,
    startup_s: f64,
    call: Duration,
    backoff_s: f64,
    max_tools: usize,
    idle: Duration,
    max_restarts: u32,
    log_directory: String,
}

fn policy(table: Option<&Json>) -> Res<Policy> {
    let table = match table {
        Some(table @ Json::Dict(_)) => table,
        _ => return fail("[mcp.federation] is missing from the SSOT"),
    };
    let flag = |key: &str| match table.get(key) {
        Some(Json::Bool(value)) => Ok(*value),
        _ => fail(format!("[mcp.federation].{key} must be true or false")),
    };
    let (enabled, serve_http) = (flag("enabled")?, flag("serve_http")?);
    let catalog_cache = flag("catalog_cache")?;
    if table.has("tailnet_discover") {
        flag("tailnet_discover")?;
    }
    let mut numbers = [0.0; NUMBERS.len()];
    for (slot, (key, low, high, whole)) in numbers.iter_mut().zip(NUMBERS) {
        let value = table
            .get(key)
            .filter(|v| !whole || matches!(v, Json::Int(_)));
        let Some(value) = value.and_then(Json::number) else {
            return fail(format!("[mcp.federation].{key} must be a number"));
        };
        if !(low..=high).contains(&value) {
            return fail(format!(
                "[mcp.federation].{key} must be within {low}..{high}"
            ));
        }
        *slot = value;
    }
    let [startup_s, call, backoff_s, max_tools, idle, max_restarts] = numbers;
    let log_directory = table.s("log_directory");
    if log_directory.is_empty()
        || log_directory.starts_with('/')
        || log_directory.split('/').any(|part| part == "..")
    {
        return fail(
            "[mcp.federation].log_directory must be a relative path under $XDG_STATE_HOME",
        );
    }
    Ok(Policy {
        enabled,
        serve_http,
        catalog_cache,
        startup_s,
        call: Duration::from_secs_f64(call),
        backoff_s,
        max_tools: max_tools as usize,
        idle: Duration::from_secs_f64(idle),
        max_restarts: max_restarts as u32,
        log_directory: log_directory.into(),
    })
}

/// These layer files merged in order. A layer that is broken or not readable by this account counts as empty.
fn merge(paths: &[PathBuf]) -> toml::Value {
    let mut merged = toml::Value::Table(toml::Table::new());
    for path in paths {
        if let Ok(layer) = layers::merge_layer_files(&[path]) {
            deep_merge(&mut merged, layer);
        }
    }
    merged
}
fn servers(merged: &toml::Value) -> toml::Table {
    let table = merged.get("mcp").and_then(|mcp| mcp.get("servers"));
    table
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default()
}

pub struct Spec {
    pub id: String,
    pub allowed_tools: Vec<String>,
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    namespace: String,
    label: String,
}

fn spec(id: &str, cfg: &toml::Table) -> Res<Spec> {
    fn strings(value: Option<&toml::Value>, key: &str) -> Res<Vec<String>> {
        let Some(value) = value else {
            return Ok(Vec::new());
        };
        let rows = value.as_array().and_then(|rows| {
            let texts = rows.iter().map(|row| row.as_str().map(str::to_owned));
            texts.collect()
        });
        rows.ok_or_else(|| Fail::Other(format!("{key} must be a list of strings")))
    }
    let filled = |key: &str| cfg.get(key).filter(|value| from_toml(value).truthy());
    if !matches(r"[A-Za-z0-9][A-Za-z0-9_-]{0,31}", id) {
        return fail("server id must be 1-32 letters, digits, '_' or '-'");
    }
    if let Some(transport) = cfg.get("transport").filter(|t| t.as_str() != Some("stdio")) {
        let named = transport.as_str().map(|text| format!("'{text}'"));
        return fail(format!(
            "transport {} is not federated; only stdio servers run as the caller",
            named.unwrap_or_else(|| transport.to_string())
        ));
    }
    let Some(command) = filled("command").and_then(toml::Value::as_str) else {
        return fail("command is required");
    };
    let Some(resolved) = which(command) else {
        return fail(format!("command is not an executable file: {command}"));
    };
    let args = strings(cfg.get("args"), "args")?;
    let mut env = BTreeMap::new();
    let empty = toml::Value::Table(toml::Table::new());
    let declared = cfg.get("env").unwrap_or(&empty).as_table();
    for (key, value) in declared.ok_or("env must be a table of scalar values")? {
        let text = match value {
            toml::Value::String(text) => text.clone(),
            toml::Value::Float(number) if number.is_infinite() => number.to_string(),
            toml::Value::Float(number) if number.is_nan() => "nan".into(),
            toml::Value::Integer(_) | toml::Value::Float(_) | toml::Value::Boolean(_) => {
                from_toml(value).dumps(false, true)
            }
            _ => return fail("env must be a table of scalar values"),
        };
        env.insert(key.clone(), text);
    }
    let cwd = cfg.get("cwd").map(|value| match value.as_str() {
        Some(dir) if dir.starts_with('/') && Path::new(dir).is_dir() => Ok(dir.to_owned()),
        named => fail(format!(
            "cwd must be an existing absolute directory: {}",
            named.map_or_else(|| value.to_string(), str::to_owned)
        )),
    });
    let cwd = cwd.transpose()?;
    let namespace = match filled("namespace") {
        Some(value) => value.as_str().unwrap_or_default().to_owned(),
        None => id.replace('-', "_") + "_",
    };
    if !matches(r"[A-Za-z][A-Za-z0-9_]{0,31}", &namespace) {
        return fail("namespace must start with a letter and use letters, digits or '_'");
    }
    let allowed_tools = strings(cfg.get("allowed_tools"), "allowed_tools")?;
    let label = filled("label").map(|value| match value.as_str() {
        Some(text) => text.to_owned(),
        None => value.to_string(),
    });
    Ok(Spec {
        id: id.into(),
        allowed_tools,
        command: resolved.to_string_lossy().into_owned(),
        args,
        env,
        cwd,
        namespace,
        label: label.unwrap_or_else(|| id.into()),
    })
}

/// The runnable caller-owned servers, and a status row for every declaration that does not run.
fn caller_servers(system: &toml::Value, caller: &toml::Value) -> (Vec<Spec>, Vec<Json>) {
    let owned = servers(system);
    let declared: BTreeMap<_, _> = servers(caller).into_iter().collect();
    let (mut specs, mut rows) = (Vec::new(), Vec::new());
    for (id, cfg) in &declared {
        let mut skip = |status: &str, error: Option<&str>| {
            let mut row = obj! { "id" => id, "status" => status };
            if let Some(error) = error {
                row.put("error", error);
            }
            rows.push(row);
        };
        if owned.contains_key(id) {
            let why = "declared by a system tier; the shared agent-pipe owns it";
            skip("system-owned", Some(why));
            continue;
        }
        let Some(cfg) = cfg.as_table() else {
            skip("config-error", Some("declaration must be a table"));
            continue;
        };
        if cfg
            .get("enabled")
            .is_some_and(|on| on.as_bool() != Some(true))
        {
            skip("disabled", None);
            continue;
        }
        match spec(id, cfg) {
            Ok(spec) => specs.push(spec),
            Err(error) => skip("config-error", Some(&error.to_string())),
        }
    }
    (specs, rows)
}

/// The cache key: the declaration and the command's identity. Only this digest is stored, because env may hold secrets.
fn fingerprint(spec: &Spec) -> String {
    let identity = fs::metadata(&spec.command).ok();
    let identity = identity.map(|m| arr![m.size(), m.mtime() * 1_000_000_000 + m.mtime_nsec()]);
    let env: Vec<Json> = spec.env.iter().map(|(k, v)| arr![k, v]).collect();
    let mut allowed = spec.allowed_tools.clone();
    allowed.sort();
    let material = arr![
        spec.command,
        identity,
        spec.args,
        env,
        spec.cwd,
        spec.namespace,
        allowed
    ];
    let digest = Sha256::digest(material.dumps(true, true));
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

type Tools = Arc<Vec<Json>>;

pub struct Member {
    pub spec: Spec,
    log_path: PathBuf,
    cache_path: PathBuf,
    fingerprint: String,
    /// Held while the child starts or stops; taken before `state`.
    gate: Mutex<()>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    status: &'static str,
    error: Option<String>,
    server_info: Option<Json>,
    tools: Tools,
    cached: Option<Tools>,
    client: Option<Arc<Client>>,
    /// Gives the pid of the child being started, once.
    starting: Option<PipeReader>,
    started: Option<Instant>,
    last_used: Option<Instant>,
    inflight: usize,
    /// Consecutive unexpected ends.
    failures: u32,
    spawns: u32,
    closed: bool,
}

impl Member {
    fn new(spec: Spec, policy: &Policy, log_dir: &Path) -> Member {
        let member = Member {
            log_path: log_dir.join(format!("{}.log", spec.id)),
            cache_path: log_dir.join(format!("{}.tools.json", spec.id)),
            fingerprint: fingerprint(&spec),
            spec,
            gate: Mutex::default(),
            state: Mutex::default(),
        };
        let mut state = lock(&member.state);
        state.status = "idle";
        state.cached = policy.catalog_cache.then(|| member.read_cache()).flatten();
        drop(state);
        member
    }
    fn read_cache(&self) -> Option<Tools> {
        let data = strict_json(&fs::read_to_string(&self.cache_path).ok()?).ok()?;
        if data.s("fingerprint") != self.fingerprint {
            return None;
        }
        let Json::List(tools) = data.get("tools")? else {
            return None;
        };
        let named = |tool: &&Json| tool.get("name").is_some_and(|name| name.as_str().is_some());
        Some(Arc::new(tools.iter().filter(named).cloned().collect()))
    }
    /// Atomic and private, so a torn cache is never read back as a catalog.
    fn write_cache(&self, server_info: &Json, tools: &Tools) -> bool {
        let data = obj! {
            "fingerprint" => self.fingerprint, "server_info" => server_info, "tools" => **tools,
        };
        let mut tmp = self.cache_path.clone().into_os_string();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let written = private(Path::new(&tmp))
            .and_then(|mut file| Ok(file.write_all(data.dumps(false, true).as_bytes())?))
            .and_then(|()| Ok(fs::rename(&tmp, &self.cache_path)?));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written.is_ok()
    }
    /// Tool rows: the live listing while running, else the valid cache.
    pub fn catalog(&self) -> Tools {
        lock(&self.state).catalog()
    }
    /// Whether a catalog is at hand without starting the server.
    pub fn listed(&self) -> bool {
        let state = lock(&self.state);
        state.cached.is_some() || !state.tools.is_empty()
    }
    fn needs_start(&self, live: bool) -> bool {
        let state = lock(&self.state);
        state.client.is_none() && (live || state.cached.is_none())
    }
    /// Time until the running server counts as idle; None when it does not run.
    fn idle_in(&self, idle: Duration) -> Option<Duration> {
        let state = lock(&self.state);
        state.client.as_ref()?;
        match state.last_used {
            Some(at) if state.inflight == 0 => Some(idle.saturating_sub(at.elapsed())),
            _ => Some(idle),
        }
    }
    fn stop_if_idle(&self, idle: Duration) {
        let due = || self.idle_in(idle) == Some(Duration::ZERO);
        if !due() {
            return;
        }
        // A call that arrives now waits at the gate and gets a fresh server, not a closing one.
        let _gate = lock(&self.gate);
        if due() {
            let client = lock(&self.state).unpublish("idle-stopped");
            client.inspect(|client| client.close());
        }
    }
    fn close(&self) {
        let starting = {
            let mut state = lock(&self.state);
            state.closed = true;
            state.starting.take()
        };
        // A start only ends once its child answers or exits, so the child is ended here.
        let mut raw = [0; 4];
        let group = starting
            .and_then(|mut pid| pid.read_exact(&mut raw).ok())
            .map(|()| i32::from_ne_bytes(raw));
        let signal = |signal| {
            let own = |pid: &i32| {
                proc_stat((*pid).into()).is_ok_and(|p| p.1 == i64::from(std::process::id()))
            };
            if let Some(group) = group.filter(own) {
                // SAFETY: kill has no memory preconditions; the group is that of this process's own child.
                unsafe { libc::kill(-group, signal) };
            }
        };
        signal(libc::SIGTERM);
        let (start, mut killed) = (Instant::now(), false);
        let mut gate = self.gate.try_lock();
        while gate.is_err() && start.elapsed() < CLOSE_WAIT {
            if !killed && start.elapsed() >= TERM_WAIT {
                signal(libc::SIGKILL);
                killed = true;
            }
            thread::sleep(Duration::from_millis(10));
            gate = self.gate.try_lock();
        }
        let client = lock(&self.state).unpublish("stopped");
        client.inspect(|client| client.close());
    }
    fn row(&self) -> Json {
        let state = lock(&self.state);
        let catalog = match (state.tools.is_empty(), &state.cached) {
            (false, _) => "live",
            (true, Some(_)) => "cached",
            (true, None) => "none",
        };
        let mut row = obj! {
            "id" => self.spec.id, "label" => self.spec.label, "status" => state.status,
            "namespace" => self.spec.namespace, "tools_count" => state.catalog().len(),
            "catalog" => catalog, "spawns" => state.spawns, "failures" => state.failures,
        };
        if let Some(error) = &state.error {
            row.put("error", error);
        }
        if let Some(info) = state.server_info.as_ref().filter(|info| info.truthy()) {
            row.put("serverInfo", info);
        }
        row
    }
}
impl State {
    fn catalog(&self) -> Tools {
        match &self.cached {
            Some(cached) if self.tools.is_empty() => cached.clone(),
            _ => self.tools.clone(),
        }
    }
    /// Take the running server out of use; the caller closes it.
    fn unpublish(&mut self, status: &'static str) -> Option<Arc<Client>> {
        let client = self.client.take()?;
        self.tools = Tools::default();
        self.status = status;
        Some(client)
    }
}

fn private(path: &Path) -> Res<File> {
    let mut how = OpenOptions::new();
    how.write(true).create(true).truncate(true).mode(0o600);
    how.open(path)
        .map_err(|error| Fail::Other(format!("{}: {error}", path.display())))
}

#[derive(Default)]
struct Routes {
    /// Exported name -> (member index, the server's own name).
    names: BTreeMap<String, (usize, String)>,
    collisions: Vec<Json>,
}

pub struct Federation {
    pub members: Arc<[Member]>,
    /// Status rows of the declarations that do not run.
    pub skipped: Vec<Json>,
    policy: Policy,
    log_dir: PathBuf,
    routes: Mutex<Routes>,
    /// The one thread that stops idle members, while any member runs.
    reaper: Arc<Mutex<Option<Thread>>>,
}
impl Federation {
    fn new(policy: Policy, specs: Vec<Spec>, skipped: Vec<Json>, state_home: &Path) -> Federation {
        let log_dir = state_home.join(&policy.log_directory);
        Federation {
            members: specs
                .into_iter()
                .map(|spec| Member::new(spec, &policy, &log_dir))
                .collect(),
            skipped,
            policy,
            log_dir,
            routes: Mutex::default(),
            reaper: Arc::default(),
        }
    }
    /// The caller's federation, or None when it is off or nothing is runnable. A bad declaration is named on stderr.
    pub fn from_ssot() -> Res<Option<Arc<Federation>>> {
        let (vendor, vendor_d, host, host_d, mut user, mut user_d) =
            layers::resolve_tier_dirs(None);
        if user.as_os_str().is_empty() {
            // An empty MIOS_USER_TOML means the default, never mios.d in the current directory.
            let own = env("XDG_CONFIG_HOME").map_or_else(|| home().join(".config"), Into::into);
            user = own.join("mios/mios.toml");
            user_d = env("MIOS_USER_TOML_D").map_or_else(|| own.join("mios/mios.d"), Into::into);
        }
        let tier = |file, dir: &Path| [vec![file], layers::fragments(dir)].concat();
        let system = merge(&[tier(vendor, &vendor_d), tier(host, &host_d)].concat());
        let caller = merge(&tier(user, &user_d));
        let mut merged = system.clone();
        deep_merge(&mut merged, caller.clone());
        let table = merged.get("mcp").and_then(|mcp| mcp.get("federation"));
        let policy = policy(table.map(from_toml).as_ref())?;
        if !policy.enabled {
            return Ok(None);
        }
        let (specs, skipped) = caller_servers(&system, &caller);
        for row in skipped.iter().filter(|r| r.s("status") == "config-error") {
            eprintln!(
                "[mios-mcp] federation skipped {}: {}",
                row.s("id"),
                row.s("error")
            );
        }
        let state = env("XDG_STATE_HOME").map_or_else(|| home().join(".local/state"), Into::into);
        Ok((!specs.is_empty()).then(|| Arc::new(Federation::new(policy, specs, skipped, &state))))
    }
    pub fn serves(&self, http: bool) -> bool {
        !http || self.policy.serve_http
    }
    /// Whether NAME carries a member's namespace; its route may not be known yet.
    pub fn may_own(&self, name: &str) -> bool {
        self.members
            .iter()
            .any(|member| name.starts_with(&member.spec.namespace))
    }
    pub fn owns(&self, name: &str) -> bool {
        lock(&self.routes).names.contains_key(name)
    }
    /// Learn the catalogs no cache holds, without delaying the handshake.
    pub fn start_background(self: &Arc<Self>) {
        if self.members.iter().any(|member| member.needs_start(false)) {
            let own = self.clone();
            let _ = thread::Builder::new().spawn(move || own.ensure_all(false));
        }
    }
    fn ensure_all(&self, live: bool) {
        thread::scope(|scope| {
            for member in self.members.iter().filter(|m| m.needs_start(live)) {
                scope.spawn(|| self.ensure(member));
            }
        });
    }
    /// Start MEMBER unless it runs, gave up or waits out its backoff.
    pub fn ensure(&self, member: &Member) {
        let _gate = lock(&member.gate);
        {
            let mut state = lock(&member.state);
            if state.client.is_some() || state.closed {
                return;
            }
            if state.failures >= self.policy.max_restarts {
                state.status = "gave-up";
                return;
            }
            let wait = self.backoff_s(state.failures);
            if state
                .started
                .is_some_and(|at| at.elapsed().as_secs_f64() < wait)
            {
                return;
            }
            state.started = Some(Instant::now());
            state.spawns += 1;
            (state.status, state.error) = ("starting", None);
        }
        let outcome = self.start(member);
        let mut state = lock(&member.state);
        state.starting = None;
        match outcome {
            Ok((client, tools)) if !state.closed => {
                let info = client.server_info();
                if self.policy.catalog_cache && member.write_cache(&info, &tools) {
                    state.cached = Some(tools.clone());
                }
                state.server_info = Some(info);
                state.tools = tools;
                state.client = Some(Arc::new(client));
                state.last_used = Some(Instant::now());
                state.status = "ready";
                drop(state);
                self.watch();
            }
            Ok((client, _)) => {
                state.status = "stopped";
                drop(state);
                client.close();
            }
            Err(_) if state.closed => state.status = "stopped",
            Err(error) => {
                state.failures += 1;
                (state.status, state.error) = match error {
                    Fail::Timeout(_) => (
                        "startup-timeout",
                        Some(format!(
                            "no initialize/tools/list within {}s",
                            self.policy.startup_s
                        )),
                    ),
                    error => ("failed", Some(error.to_string())),
                };
            }
        }
    }
    fn backoff_s(&self, failures: u32) -> f64 {
        match failures {
            0 => 0.0,
            n => (self.policy.backoff_s * 2f64.powi(n as i32 - 1)).min(BACKOFF_CAP_S),
        }
    }
    fn start(&self, member: &Member) -> Res<(Client, Tools)> {
        let end = Instant::now() + Duration::from_secs_f64(self.policy.startup_s);
        if let Some(parent) = self.log_dir.parent() {
            fs::create_dir_all(parent)?;
        }
        if !self.log_dir.is_dir() {
            // Another front door may create it first.
            let made = DirBuilder::new().mode(0o700).create(&self.log_dir);
            made.or_else(|e| {
                if self.log_dir.is_dir() {
                    Ok(())
                } else {
                    Err(e)
                }
            })?;
        }
        let spec = &member.spec;
        // The rest of such a name would become part of the value.
        if spec.env.keys().any(|name| name.contains('=')) {
            return fail("illegal environment variable name");
        }
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .env_clear()
            // A value that starts like this is an exported shell function.
            .envs(INHERITED.iter().filter_map(|name| {
                let value = std::env::var_os(name)?;
                (!value.as_encoded_bytes().starts_with(b"()")).then_some((name, value))
            }))
            .envs(&spec.env)
            .stderr(private(&member.log_path)?);
        if let Some(cwd) = &spec.cwd {
            cmd.current_dir(cwd);
        }
        let (pid, mut named) = pipe()?;
        // SAFETY: between fork and exec this only writes four bytes to a pipe, which is async-signal-safe.
        unsafe { cmd.pre_exec(move || named.write_all(&std::process::id().to_ne_bytes())) };
        {
            let mut state = lock(&member.state);
            if state.closed {
                return fail("not running");
            }
            state.starting = Some(pid);
        }
        let left = || end.saturating_duration_since(Instant::now());
        let client = Client::connect(cmd, left())?;
        let mut tools = client.list_tools(left())?;
        if !spec.allowed_tools.is_empty() {
            tools.retain(|tool| spec.allowed_tools.iter().any(|name| name == tool.s("name")));
        }
        Ok((client, Arc::new(tools)))
    }
    /// Have the reaper thread running, unless members never stop when idle.
    fn watch(&self) {
        let idle = self.policy.idle;
        let mut held = lock(&self.reaper);
        if idle.is_zero() || held.is_some() {
            return;
        }
        let (members, reaper) = (self.members.clone(), self.reaper.clone());
        let thread = thread::Builder::new().spawn(move || loop {
            let next = {
                let mut held = lock(&reaper);
                let next = members.iter().filter_map(|m| m.idle_in(idle)).min();
                if next.is_none() {
                    *held = None;
                }
                next
            };
            let Some(next) = next else { return };
            thread::park_timeout(next);
            members.iter().for_each(|member| member.stop_if_idle(idle));
        });
        *held = thread.ok().map(|handle| handle.thread().clone());
    }
    /// Tool rows of every member, live or from its cache; a RESERVED name always wins. LIVE starts every member.
    pub fn tool_rows(&self, reserved: &BTreeSet<String>, live: bool) -> Vec<Json> {
        self.ensure_all(live);
        let (mut routes, mut rows) = (Routes::default(), Vec::new());
        for (index, member) in self.members.iter().enumerate() {
            let spec = &member.spec;
            for tool in member.catalog().iter().take(self.policy.max_tools) {
                let upstream = tool.s("name");
                let name = format!("{}{upstream}", spec.namespace);
                if !matches(r"[A-Za-z0-9_-]{1,64}", &name)
                    || reserved.contains(&name)
                    || routes.names.contains_key(&name)
                {
                    routes
                        .collisions
                        .push(obj! { "server" => spec.id, "tool" => upstream, "name" => name });
                    continue;
                }
                let about = Some(tool.s("description")).filter(|text| !text.is_empty());
                let about = format!("[{}] {}", spec.label, about.unwrap_or(upstream));
                rows.push(
                    tool.clone()
                        .with(&obj! { "name" => name, "description" => about }),
                );
                routes.names.insert(name, (index, upstream.into()));
            }
        }
        *lock(&self.routes) = routes;
        rows
    }
    /// One call of a member's own tool, starting the member if needed: its result, or why there is none.
    pub fn ask(&self, member: &Member, tool: &str, args: &Json) -> Res<Json> {
        self.converse(member, tool, args, &AtomicBool::new(false))
            .map_or_else(|| fail("not running"), |(_, result)| result)
    }
    fn converse(
        &self,
        member: &Member,
        tool: &str,
        args: &Json,
        cancelled: &AtomicBool,
    ) -> Option<(Arc<Client>, Res<Json>)> {
        self.ensure(member);
        let client = {
            let mut state = lock(&member.state);
            let client = state.client.clone()?;
            state.inflight += 1;
            client
        };
        let result = client.call_tool_until(tool, args, Some(self.policy.call), cancelled);
        let mut state = lock(&member.state);
        state.inflight -= 1;
        state.last_used = Some(Instant::now());
        drop(state);
        Some((client, result))
    }
    /// A tool result for a routed NAME. Any failed call ends its server, which may have died or hung; one that ends
    /// because CANCELLED was set says nothing about its server.
    pub fn call(&self, name: &str, args: &Json, cancelled: &AtomicBool) -> Json {
        let refuse = |text: String| {
            let content = arr![obj! { "type" => "text", "text" => text }];
            obj! { "content" => content, "isError" => true }
        };
        let route = lock(&self.routes).names.get(name).cloned();
        let Some((member, upstream)) =
            route.and_then(|(index, tool)| Some((self.members.get(index)?, tool)))
        else {
            return refuse(format!("{name} is not a federated tool"));
        };
        let label = &member.spec.label;
        match self.converse(member, &upstream, args, cancelled) {
            None => {
                let state = lock(&member.state);
                let why = state.error.as_deref().unwrap_or("not running");
                refuse(format!("{label} MCP server is {}: {why}", state.status))
            }
            Some((_, Ok(result))) => {
                lock(&member.state).failures = 0;
                result
            }
            Some((_, Err(Fail::Blocked(why)))) => refuse(why),
            Some((client, Err(error))) => {
                let _gate = lock(&member.gate);
                let mut state = lock(&member.state);
                state.failures += 1;
                // Another failed call may have replaced this server already.
                if state
                    .client
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(c, &client))
                {
                    state.unpublish("failed");
                    state.error = Some(error.to_string());
                }
                drop(state);
                client.close();
                refuse(format!("{label} MCP call failed: {error}"))
            }
        }
    }
    pub fn status(&self) -> Json {
        let members = self.members.iter().map(Member::row);
        let rows: Vec<Json> = members.chain(self.skipped.iter().cloned()).collect();
        obj! {
            "servers" => rows,
            "collisions" => lock(&self.routes).collisions,
            "log_directory" => self.log_dir.to_string_lossy().as_ref(),
        }
    }
    /// Stop every member for good.
    pub fn close(&self) {
        thread::scope(|scope| {
            for member in self.members.iter() {
                scope.spawn(|| member.close());
            }
        });
        if let Some(reaper) = &*lock(&self.reaper) {
            reaper.unpark();
        }
    }
}
/// Python's _federation(http): a broken policy is reported on stderr and gives None.
pub fn open(http: bool) -> Option<Arc<Federation>> {
    match Federation::from_ssot() {
        Ok(federation) => federation.filter(|federation| federation.serves(http)),
        Err(error) => {
            eprintln!("[mios-mcp] federation disabled: {error}");
            None
        }
    }
}

/// The MCP gateways of online tailnet peers, from STATUS_JSON or `tailscale status --json`.
pub fn discover_tailnet_upstreams(port: u16, status_json: Option<&str>) -> Vec<Json> {
    let asked = || output(&["tailscale", "status", "--json"], Duration::from_secs(5)).ok();
    let text = status_json.map(str::to_owned).or_else(asked);
    let data = text.and_then(|text| strict_json(&text).ok());
    let peers = data.as_ref().and_then(|data| data.get("Peer"));
    let mut found: Vec<Json> = Vec::new();
    for (_, peer) in peers.map(JsonExt::rows).unwrap_or_default() {
        if !peer.get("Online").is_some_and(Json::truthy) {
            continue;
        }
        let named = ["HostName", "DNSName"].map(|key| peer.s(key));
        let name = named.into_iter().find(|name| !name.is_empty());
        let name = name
            .unwrap_or("blade")
            .split('.')
            .next()
            .unwrap_or_default();
        let word = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
        let slug = name.chars().map(word).collect::<String>().to_lowercase();
        let slug = match slug.trim_matches('_') {
            "" => "blade".into(),
            slug if slug.starts_with(|c: char| c.is_ascii_digit()) => format!("blade_{slug}"),
            slug => slug.to_owned(),
        };
        // Only the tailnet's own range: a peer never points this host at loopback, metadata or a LAN.
        let tailnet = |ip: &&str| {
            ip.parse::<Ipv4Addr>()
                .is_ok_and(|ip| matches!(ip.octets(), [100, 64..=127, ..]))
        };
        let new = |ip: &&str| !found.iter().any(|row| row.s("ip") == *ip);
        let ips = peer.list("TailscaleIPs").iter().filter_map(Json::as_str);
        if let Some(ip) = ips.map(str::trim).filter(tailnet).find(new) {
            found.push(obj! {
                "id" => slug, "name" => slug, "ip" => ip,
                "url" => format!("http://{ip}:{port}/mcp"),
                "namespace" => format!("remote__{slug}__"),
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each start appends its pid to $MARK. CRASH, HANG: how it fails to start. STUBBORN: it ignores SIGTERM and the end of its input.
    const SERVER: &str = r#"#!/bin/bash
[ "$STUBBORN" = 1 ] && trap '' TERM
[ -n "$MARK" ] && echo $$ >> "$MARK"
[ "$CRASH" = 1 ] && exit 3
say() { printf '%s\n' "$1"; }
ok() { say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":$1}"; }
txt() { ok "{\"content\":[{\"type\":\"text\",\"text\":\"$1\"}]}"; }
while IFS= read -r line; do
  id=${line#*\"id\":}; id=${id%%,*}; id=${id%%\}*}
  case $line in
  *'"initialize"'*) [ "$HANG" = 1 ] && continue; ok '{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"s","version":"1"}}' ;;
  *tools/list*) ok '{"tools":[{"name":"pid","inputSchema":{"type":"object"}},{"name":"env","title":null,"description":"é keys","inputSchema":{"type":"object"}},{"name":"bad name","inputSchema":{"type":"object"}},{"name":"taken","inputSchema":{"type":"object"}},{"name":"err","inputSchema":{"type":"object"}},{"name":"slow","inputSchema":{"type":"object"}},{"name":"exit","inputSchema":{"type":"object"}}]}' ;;
  *'"name":"pid"'*) txt $$ ;;
  *'"name":"env"'*) txt "$(compgen -e | sort | tr '\n' ,)" ;;
  *'"name":"err"'*) say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32000,\"message\":\"bad\"}}" ;;
  *'"name":"exit"'*) exit 3 ;;
  esac
done
[ "$STUBBORN" = 1 ] && sleep 9
"#;

    fn table() -> Json {
        obj! {
            "enabled" => true, "serve_http" => false, "startup_timeout_s" => 20, "call_timeout_s" => 1,
            "restart_backoff_s" => 0, "max_tools_per_server" => 16, "log_directory" => "m/f",
            "max_restarts" => 3, "catalog_cache" => true, "idle_stop_s" => 0,
        }
    }
    fn read(table: Json) -> Res<Policy> {
        policy(Some(&table))
    }
    /// A federation of the test server, its state in DIR.
    fn federation(dir: &Path, change: Json, env: &str) -> Arc<Federation> {
        let program = dir.join("server.sh");
        if !program.exists() {
            fs::write(&program, SERVER).unwrap();
        }
        let mark = dir.join("mark");
        let caller = dir.join("caller.toml");
        let text = format!(
            "[mcp.servers.one]\ncommand = \"/bin/bash\"\nargs = [{program:?}]\nnamespace = \"fx_\"\nlabel = \"Fix\"\n[mcp.servers.one.env]\nMARK = {mark:?}\n{env}\n"
        );
        fs::write(&caller, text).unwrap();
        let (specs, rows) = caller_servers(&merge(&[]), &merge(&[caller]));
        assert_eq!((specs.len(), rows.len()), (1, 0));
        let policy = read(table().with(&change)).unwrap();
        Arc::new(Federation::new(policy, specs, rows, &dir.join("state")))
    }
    fn starts(dir: &Path) -> usize {
        fs::read_to_string(dir.join("mark")).map_or(0, |text| text.lines().count())
    }
    fn say(federation: &Federation, name: &str) -> String {
        let result = federation.call(name, &obj! {}, &AtomicBool::new(false));
        result.list("content")[0].s("text").to_owned()
    }
    fn first(federation: &Federation) -> Json {
        federation.status().list("servers")[0].clone()
    }
    fn list(federation: &Federation, live: bool) -> usize {
        federation.tool_rows(&BTreeSet::new(), live).len()
    }
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }

    #[test]
    fn declarations_and_peers_are_read_as_in_python() {
        assert!(read(table()).is_ok());
        let relative = "must be a relative path under $XDG_STATE_HOME";
        for (line, text) in [
            ("enabled = [1]", "must be true or false"),
            ("tailnet_discover = 1", "must be true or false"),
            ("catalog_cache = 'yes'", "must be true or false"),
            ("startup_timeout_s = true", "must be a number"),
            ("startup_timeout_s = 0", "must be within 1..600"),
            ("max_restarts = 2.5", "must be a number"),
            ("max_restarts = 0", "must be within 1..100"),
            ("max_tools_per_server = 1.5", "must be a number"),
            ("idle_stop_s = -1", "must be within 0..86400"),
            ("log_directory = 'a/../b'", relative),
            ("log_directory = '/abs'", relative),
        ] {
            let change = from_toml(&toml::from_str(line).unwrap());
            let refused = read(table().with(&change)).err().unwrap().to_string();
            let key = line.split(' ').next().unwrap();
            assert_eq!(refused, format!("[mcp.federation].{key} {text}"), "{line}");
        }
        assert_eq!(
            policy(None).err().unwrap().to_string(),
            "[mcp.federation] is missing from the SSOT"
        );

        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            fs::write(&path, text).unwrap();
            path
        };
        let system = file("system.toml", "[mcp.servers.shared]\ncommand = \"true\"\n");
        let broken = file("broken.toml", "[mcp.servers.a-b\n");
        let caller = file(
            "caller.toml",
            r#"[mcp.servers]
shared = { enabled = true, command = "/bin/true" }
a-b = { command = "/bin/true", label = "", env = { a = true, b = 1.0, c = 1e20, d = 3, e = -inf, f = nan } }
"bad id" = { command = "/bin/true" }
c1 = { transport = "http" }
c2 = { transport = 3 }
c3 = { command = "" }
c4 = { command = "nope-x" }
c5 = { command = "/bin/true", args = [1] }
c6 = { command = "/bin/true", env = { a = [1] } }
c7 = { command = "/bin/true", cwd = "x" }
c8 = { command = "/bin/true", namespace = "1x" }
c9 = { command = "/bin/true", allowed_tools = "x" }
d = 1
e = { enabled = "yes" }
"#,
        );
        let (specs, rows) = caller_servers(&merge(&[broken, system]), &merge(&[caller]));
        let said: Vec<String> = rows
            .iter()
            .map(|row| format!("{} {} {}", row.s("id"), row.s("status"), row.s("error")))
            .collect();
        assert_eq!(
            said,
            [
                "bad id config-error server id must be 1-32 letters, digits, '_' or '-'",
                "c1 config-error transport 'http' is not federated; only stdio servers run as the caller",
                "c2 config-error transport 3 is not federated; only stdio servers run as the caller",
                "c3 config-error command is required",
                "c4 config-error command is not an executable file: nope-x",
                "c5 config-error args must be a list of strings",
                "c6 config-error env must be a table of scalar values",
                "c7 config-error cwd must be an existing absolute directory: x",
                "c8 config-error namespace must start with a letter and use letters, digits or '_'",
                "c9 config-error allowed_tools must be a list of strings",
                "d config-error declaration must be a table",
                "e disabled ",
                "shared system-owned declared by a system tier; the shared agent-pipe owns it",
            ]
        );
        let [spec] = &specs[..] else {
            panic!("{}", specs.len())
        };
        assert_eq!(
            (spec.namespace.as_str(), spec.label.as_str()),
            ("a_b_", "a-b")
        );
        let env: Vec<&str> = spec.env.values().map(String::as_str).collect();
        assert_eq!(env, ["true", "1.0", "1e+20", "3", "-inf", "nan"]);

        // The cache key is the one Python writes.
        let spec = Spec {
            id: "a".into(),
            allowed_tools: vec!["z".into(), "b".into()],
            command: "/dev/null/x".into(),
            args: vec!["é".into()],
            env: [("b", "1"), ("a", "2")]
                .map(|(k, v)| (k.into(), v.into()))
                .into(),
            cwd: None,
            namespace: "n_".into(),
            label: "l".into(),
        };
        assert_eq!(
            fingerprint(&spec),
            "cb634596836500f4fea10a9a9eafcbded499507ef970069d049bc4559ac7c903"
        );

        let status = r#"{"Peer":{
            "1":{"HostName":"mios-blade-01.x","Online":true,"TailscaleIPs":["fd7a::1"," 100.64.0.124 "]},
            "2":{"HostName":"dup","Online":true,"TailscaleIPs":["100.64.0.124"]},
            "3":{"DNSName":"9-é.ts.net.","Online":true,"TailscaleIPs":["100.127.0.1"]},
            "4":{"HostName":"off","Online":false,"TailscaleIPs":["100.64.0.9"]},
            "5":{"HostName":"--","Online":true,"TailscaleIPs":["127.0.0.1","192.168.1.5","169.254.169.254",7,"100.64.0.8"]}}}"#;
        let found = Json::List(discover_tailnet_upstreams(8770, Some(status)));
        assert_eq!(
            found.dumps(false, true),
            r#"[{"id": "mios_blade_01", "name": "mios_blade_01", "ip": "100.64.0.124", "url": "http://100.64.0.124:8770/mcp", "namespace": "remote__mios_blade_01__"}, {"id": "blade_9", "name": "blade_9", "ip": "100.127.0.1", "url": "http://100.127.0.1:8770/mcp", "namespace": "remote__blade_9__"}, {"id": "blade", "name": "blade", "ip": "100.64.0.8", "url": "http://100.64.0.8:8770/mcp", "namespace": "remote__blade__"}]"#
        );
        for text in ["", "[]", "{", r#"{"Peer":[1]}"#] {
            assert!(
                discover_tailnet_upstreams(1, Some(text)).is_empty(),
                "{text}"
            );
        }
    }

    #[test]
    fn live_servers_are_started_called_and_ended() {
        let scenarios: [fn(); 6] = [
            tools_are_namespaced_called_and_listed_again_without_a_start,
            failed_calls_end_the_server_until_it_gives_up,
            failed_starts_are_bounded_and_back_off,
            an_idle_server_stops_once_and_the_next_call_starts_another,
            a_call_while_an_idle_server_closes_gets_a_fresh_one,
            close_ends_a_server_that_is_still_starting,
        ];
        thread::scope(|scope| {
            for scenario in scenarios {
                scope.spawn(scenario);
            }
        });
    }

    fn tools_are_namespaced_called_and_listed_again_without_a_start() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let door = federation(dir, obj! {}, "SECRET = \"s3cr3t\"");
        let reserved = BTreeSet::from(["fx_taken".to_owned()]);
        let rows = Json::List(door.tool_rows(&reserved, false));
        assert_eq!(
            rows.dumps(false, true),
            r#"[{"name": "fx_pid", "inputSchema": {"type": "object"}, "description": "[Fix] pid"}, {"name": "fx_env", "description": "[Fix] \u00e9 keys", "inputSchema": {"type": "object"}}, {"name": "fx_err", "inputSchema": {"type": "object"}, "description": "[Fix] err"}, {"name": "fx_slow", "inputSchema": {"type": "object"}, "description": "[Fix] slow"}, {"name": "fx_exit", "inputSchema": {"type": "object"}, "description": "[Fix] exit"}]"#
        );
        let logs = dir.join("state/m/f");
        assert_eq!(
            door.status().dumps(false, true),
            format!(
                r#"{{"servers": [{{"id": "one", "label": "Fix", "status": "ready", "namespace": "fx_", "tools_count": 7, "catalog": "live", "spawns": 1, "failures": 0, "serverInfo": {{"name": "s", "version": "1"}}}}], "collisions": [{{"server": "one", "tool": "bad name", "name": "fx_bad name"}}, {{"server": "one", "tool": "taken", "name": "fx_taken"}}], "log_directory": "{}"}}"#,
                logs.display()
            )
        );
        assert!(door.may_own("fx_none") && !door.owns("fx_none") && !door.may_own("mios_x"));
        assert!(door.serves(false) && !door.serves(true));
        let seen = say(&door, "fx_env");
        let foreign = |name: &&str| {
            !INHERITED.contains(name) && !["MARK", "SECRET", "PWD", "SHLVL", ""].contains(name)
        };
        assert_eq!(seen.split(',').find(foreign), None);
        let modes = [&logs, &logs.join("one.log"), &logs.join("one.tools.json")].map(|p| mode(p));
        assert_eq!(modes, [0o700, 0o600, 0o600]);
        assert!(!fs::read_to_string(logs.join("one.tools.json"))
            .unwrap()
            .contains("s3cr3t"));
        let pid: i64 = say(&door, "fx_pid").parse().unwrap();
        door.close();
        assert!(proc_stat(pid).is_err());
        assert_eq!(first(&door).s("status"), "stopped");

        let next = federation(dir, obj! {}, "SECRET = \"s3cr3t\"");
        next.start_background();
        assert_eq!(next.tool_rows(&reserved, false).len(), 5);
        assert_eq!((starts(dir), first(&next).s("catalog")), (1, "cached"));
        assert!(say(&next, "fx_pid").parse::<i64>().is_ok());
        assert_eq!(starts(dir), 2);
        next.close();

        for (change, env) in [
            (obj! {}, "SECRET = \"other\""),
            (obj! { "catalog_cache" => false }, "SECRET = \"s3cr3t\""),
        ] {
            assert!(!federation(dir, change, env).members[0].listed(), "{env}");
        }
    }

    fn failed_calls_end_the_server_until_it_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let door = federation(dir.path(), obj! {}, "");
        list(&door, false);
        assert_eq!(say(&door, "fx_err"), "Fix MCP call failed: bad");
        assert_eq!(
            first(&door).dumps(false, true),
            r#"{"id": "one", "label": "Fix", "status": "failed", "namespace": "fx_", "tools_count": 7, "catalog": "cached", "spawns": 1, "failures": 1, "error": "bad", "serverInfo": {"name": "s", "version": "1"}}"#
        );
        // A good call clears the count.
        assert!(say(&door, "fx_pid").parse::<i64>().is_ok());
        assert_eq!(first(&door).int("failures"), Some(0));
        for (name, failures, text) in [
            ("fx_slow", 1, "call failed: Request 'tools/call' timed out"),
            ("fx_exit", 2, "call failed: Connection closed"),
            ("fx_exit", 3, "call failed: Connection closed"),
            ("fx_pid", 3, "server is gave-up: Connection closed"),
        ] {
            let refused = door.call(name, &obj! {}, &AtomicBool::new(false));
            let said = refused.list("content")[0].s("text");
            assert_eq!(said, format!("Fix MCP {text}"), "{name}");
            assert!(refused.is_true("isError"), "{name}");
            assert_eq!(first(&door).int("failures"), Some(failures), "{name}");
        }
        assert_eq!(starts(dir.path()), 4);
        door.close();
    }

    fn failed_starts_are_bounded_and_back_off() {
        let dir = tempfile::tempdir().unwrap();
        let slow = obj! { "restart_backoff_s" => 60 };
        // BEFORE: how often the rows above it started a server.
        for (before, change, env, listings, want) in [
            (
                0,
                obj! {},
                "CRASH = 1",
                &[false; 6][..],
                "gave-up 3 none Connection closed",
            ),
            (
                3,
                obj! {},
                "\"PATH=/x\" = 1",
                &[false],
                "failed 1 none illegal environment variable name",
            ),
            (
                3,
                slow.clone(),
                "CRASH = 1",
                &[false, true],
                "failed 1 none Connection closed",
            ),
            (
                4,
                obj! { "startup_timeout_s" => 1 },
                "HANG = 1",
                &[false],
                "startup-timeout 1 none no initialize/tools/list within 1s",
            ),
        ] {
            assert_eq!(starts(dir.path()), before, "before {env} {want}");
            let door = federation(dir.path(), change, env);
            for live in listings {
                assert_eq!(list(&door, *live), 0, "{env} {want}");
            }
            let row = first(&door);
            let said = ["status", "catalog", "error"].map(|key| row.s(key));
            let failures = row.int("failures").unwrap();
            assert_eq!(
                format!("{} {failures} {} {}", said[0], said[1], said[2]),
                want,
                "{env}"
            );
        }
        let slow = federation(dir.path(), slow, "");
        assert_eq!(
            [0, 1, 3, 40].map(|n| slow.backoff_s(n)),
            [0.0, 60.0, 240.0, 3600.0]
        );
    }

    fn an_idle_server_stops_once_and_the_next_call_starts_another() {
        let dir = tempfile::tempdir().unwrap();
        let door = federation(
            dir.path(),
            obj! { "idle_stop_s" => 1, "call_timeout_s" => 3 },
            "",
        );
        list(&door, false);
        let pid: i64 = say(&door, "fx_pid").parse().unwrap();
        // A call longer than the idle limit is not idle time: it ends by its own timeout.
        assert!(say(&door, "fx_slow").ends_with("timed out"));
        assert!(proc_stat(pid).is_err());
        let pid: i64 = say(&door, "fx_pid").parse().unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while (first(&door).s("status") != "idle-stopped" || lock(&door.reaper).is_some())
            && Instant::now() < end
        {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(proc_stat(pid).is_err() && lock(&door.reaper).is_none());
        let row = first(&door);
        assert_eq!(
            (row.s("status"), row.int("failures")),
            ("idle-stopped", Some(0))
        );
        assert_ne!(say(&door, "fx_pid"), pid.to_string());
        assert_eq!(starts(dir.path()), 3);
        door.close();
    }

    fn a_call_while_an_idle_server_closes_gets_a_fresh_one() {
        let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // Its close takes seconds, so the call below arrives during it.
        let idle = obj! { "idle_stop_s" => 1, "call_timeout_s" => 20 };
        let door = federation(dir.path(), idle, "STUBBORN = 1");
        let kept = federation(other.path(), obj! { "idle_stop_s" => 0 }, "");
        let [old, stays] = [&door, &kept].map(|door| {
            list(door, false);
            say(door, "fx_pid").parse::<i64>().unwrap()
        });
        let end = Instant::now() + Duration::from_secs(20);
        while first(&door).s("status") != "idle-stopped" && Instant::now() < end {
            thread::sleep(Duration::from_millis(1));
        }
        assert!(proc_stat(old).is_ok(), "it had closed before the call");
        let new: i64 = say(&door, "fx_pid").parse().unwrap();
        assert_ne!(new, old);
        let row = first(&door);
        assert_eq!((row.int("spawns"), row.int("failures")), (Some(2), Some(0)));
        // Without an idle limit a server stays.
        assert!(proc_stat(stays).is_ok());
        assert_eq!(first(&kept).s("status"), "ready");
        door.close();
        kept.close();
    }

    fn close_ends_a_server_that_is_still_starting() {
        for (env, least) in [("HANG = 1", 0), ("HANG = 1\nSTUBBORN = 1", 2)] {
            let dir = tempfile::tempdir().unwrap();
            let door = federation(dir.path(), obj! { "startup_timeout_s" => 60 }, env);
            door.start_background();
            let end = Instant::now() + Duration::from_secs(20);
            while starts(dir.path()) == 0 && Instant::now() < end {
                thread::sleep(Duration::from_millis(10));
            }
            let start = Instant::now();
            door.close();
            let took = start.elapsed();
            assert!(
                took >= Duration::from_secs(least) && took < CLOSE_WAIT,
                "{took:?}"
            );
            let pid = fs::read_to_string(dir.path().join("mark")).unwrap();
            assert!(proc_stat(pid.trim().parse().unwrap()).is_err());
            let row = first(&door);
            assert_eq!((row.s("status"), row.int("failures")), ("stopped", Some(0)));
            list(&door, true);
            assert_eq!(starts(dir.path()), 1);
        }
    }
}
