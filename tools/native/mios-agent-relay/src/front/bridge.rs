// AI-hint: One private or desktop terminal bridge per MCP session over the upstream tmux server.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::{client::Client, common::*, desk::human_tmux_context, panes::Desktop, relay};
use crate::{arr, obj};
use mios_runtime::support::{Finished, Json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions},
    io::ErrorKind,
    os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

/// Upstream tools that may open the slot they name.
const CREATORS: [&str; 6] = [
    "open-pane",
    "execute-command",
    "send-keys",
    "run-in-repl",
    "start-and-watch",
    "write-to-display",
];
/// The caller's variables a private terminal keeps. tmux needs every locale name: a client that is
/// not UTF-8 turns the tabs of -F output into "_", and upstream then finds no panes.
const INHERITED: [&str; 13] = [
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "MIOS_AGENT_NATIVE_PATHS",
    "MIOS_TOML",
    "MIOS_TOML_ROOT",
    "MIOS_VENDOR_TOML",
    "MIOS_VENDOR_TOML_D",
    "MIOS_HOST_TOML",
    "MIOS_HOST_TOML_D",
    "MIOS_USER_TOML",
    "MIOS_USER_TOML_D",
];
const OWNER_LOCK: &str = ".owner.lock";
const SOCKET_NAME: &str = "mcp-headless";
const CONNECT: Duration = Duration::from_secs(30);
const PROBE: Duration = Duration::from_secs(10);
/// tmux refuses a command of 16 KiB; settings are sent in parts well below it.
const TMUX_BATCH: usize = 8 << 10;
/// How often a waiting call looks whether its request was cancelled.
const WATCH: Duration = Duration::from_millis(50);
const CANCELLED: &str = "Request cancelled";

thread_local! {
    /// The cancellation mark of the request this thread works on.
    static REQUEST: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}
/// Run F for a request that ends once CANCELLED is set: its terminal call then returns at once, and the
/// pane of an unfinished command is closed. Without it, a call runs to its own end.
pub fn for_request<T>(cancelled: &Arc<AtomicBool>, f: impl FnOnce() -> T) -> T {
    struct Before(Option<Arc<AtomicBool>>);
    impl Drop for Before {
        fn drop(&mut self) {
            REQUEST.set(self.0.take());
        }
    }
    let _before = Before(REQUEST.replace(Some(cancelled.clone())));
    f()
}

/// Terminal access has the caller's own permissions; the tool list is not a sandbox for shell code.
pub struct Bridge {
    pub config: Json,
    /// Whether this session may bind the caller's desktop pane.
    pub wants_desktop: bool,
    /// Set by `start` when a desktop pane is bound; read it through `desktop()`.
    pub desktop: OnceLock<Desktop>,
    pub owner_id: String,
    slots: Vec<Mutex<()>>,
    allocation: Mutex<()>,
    live: OnceLock<Result<Live, String>>,
    retention: Mutex<Retention>,
    wake: Condvar,
}
/// What `start` leaves running.
struct Live {
    client: Client,
    /// (upstream name, exported row)
    tools: Vec<(String, Json)>,
    private: Mutex<Option<Private>>,
}
#[derive(Default)]
struct Retention {
    stopped: bool,
    running: bool,
    waiting: BTreeMap<i64, Due>,
}
struct Due {
    at: Instant,
    idle_since: Option<Instant>,
}

/// This session's own tmux server and directories; dropping it ends both.
struct Private {
    env: Vec<(String, String)>,
    sockets: TempDir,
    home: TempDir,
    _owner: [File; 2],
}
impl Private {
    fn new() -> Res<Private> {
        let (base, sockets) = runtime_directory()?;
        let home = private_directory(&base, "mios-tmux-")?;
        let owner = [
            claim_private_directory(sockets.path())?,
            claim_private_directory(home.path())?,
        ];
        sweep_orphan_bridges(&base);
        Ok(Private {
            env: Vec::new(),
            sockets,
            home,
            _owner: owner,
        })
    }
    fn tmux(&self, args: &[&str]) -> Res<Finished> {
        let mut cmd = Command::new("tmux");
        cmd.args(["-u", "-L", SOCKET_NAME, "-f", "/dev/null"])
            .args(args)
            .env_clear()
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null());
        capture(cmd, None, PROBE)
    }
    fn must(&self, args: &[&str]) -> Res<String> {
        let done = self.tmux(args)?;
        if done.code != 0 {
            return fail(text(&done.stderr));
        }
        Ok(text(&done.stdout))
    }
}
impl Drop for Private {
    fn drop(&mut self) {
        if !self.env.is_empty() {
            let _ = self.tmux(&["kill-server"]);
        }
        for directory in [&self.sockets, &self.home] {
            if let Err(error) = remove_private_directory(directory.path(), Duration::from_secs(5)) {
                eprintln!("[mios-mcp] private terminal directory was not removed: {error}");
            }
        }
    }
}

fn private_directory(base: &Path, prefix: &str) -> std::io::Result<TempDir> {
    tempfile::Builder::new()
        .prefix(prefix)
        .rand_bytes(8)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(base)
}
/// The first runtime directory of the caller's own that takes a new socket directory.
/// A shared service directory may be writable but owned by another account, so the search goes on;
/// some agents refuse a private HOME under /tmp, so that comes last.
fn runtime_directory() -> Res<(PathBuf, TempDir)> {
    let uid = uid();
    let named = |name| env(name).unwrap_or_default();
    let candidates = [
        named("MIOS_TMUX_RUNTIME_DIR"),
        named("RUNTIME_DIRECTORY"),
        "/run/mios-tmux".into(),
        named("XDG_RUNTIME_DIR"),
        format!("/run/user/{uid}"),
        format!("/tmp/mios-tmux-{uid}"),
    ];
    for candidate in &candidates {
        let base = Path::new(candidate.split(':').next().unwrap_or_default());
        // The socket path below it has to fit sun_path.
        if !base.is_absolute() || base.as_os_str().len() > 40 {
            continue;
        }
        let made = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(base);
        let own = made
            .and_then(|()| base.symlink_metadata())
            .is_ok_and(|node| node.is_dir() && node.uid() == uid);
        if own {
            if let Ok(sockets) = private_directory(base, &format!("uid-{uid}-")) {
                return Ok((base.into(), sockets));
            }
        }
    }
    fail("tmux runtime directory must exist and be writable by the caller")
}
/// Remove PATH once its shells are gone. A pane shell's own exit can still write into its HOME
/// during the walk, so a directory that refills is retried for BUDGET.
fn remove_private_directory(path: &Path, budget: Duration) -> std::io::Result<()> {
    retry_removal(path, budget, || fs::remove_dir_all(path))
}
fn retry_removal(
    path: &Path,
    budget: Duration,
    mut remove: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let end = Instant::now() + budget;
    let mut opened = false;
    loop {
        match remove() {
            Err(error) if error.kind() == ErrorKind::PermissionDenied && !opened => {
                // Tools leave read-only directories in a HOME; chmod -R follows no link inside it.
                opened = true;
                let mut chmod = Command::new("chmod");
                chmod.args(["-R", "u+rwX", "--"]).arg(path);
                capture(chmod, None, PROBE).map_err(std::io::Error::other)?;
            }
            Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty && Instant::now() < end => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => return Ok(()),
        }
    }
}
/// Hold a lock in a bridge's private directory for as long as this process lives; the kernel drops
/// it however the process ends. It is taken before the file gets its name, so a sweep never sees
/// it unlocked.
fn claim_private_directory(path: &Path) -> Res<File> {
    let draft = path.join(".owner.lock.new");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&draft)?;
    file.try_lock()
        .map_err(|error| Fail::Other(error.to_string()))?;
    fs::rename(draft, path.join(OWNER_LOCK))?;
    Ok(file)
}
/// Stop the private tmux servers whose bridge died before its own cleanup: tmux daemonizes, so they
/// would run for good. Only this account's directories with a free owner lock go; one without a
/// lock has an unknown owner and stays.
fn sweep_orphan_bridges(base: &Path) -> usize {
    let uid = uid();
    let own = format!("uid-{uid}-");
    let mut swept = 0;
    for entry in fs::read_dir(base).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let known = name.starts_with(&own) || name.starts_with("mios-tmux-");
        if !known
            || !entry
                .metadata()
                .is_ok_and(|node| node.is_dir() && node.uid() == uid)
        {
            continue;
        }
        let path = entry.path();
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.join(OWNER_LOCK));
        let Ok(lock) = lock else { continue };
        if lock.try_lock().is_err() {
            continue;
        }
        let socket = path.join(format!("tmux-{uid}/{SOCKET_NAME}"));
        if socket.symlink_metadata().is_ok() {
            let mut kill = Command::new("tmux");
            kill.arg("-S").arg(&socket).arg("kill-server");
            kill.stdin(Stdio::null());
            if capture(kill, None, PROBE).is_err() {
                continue;
            }
            swept += 1;
        }
        let _ = remove_private_directory(&path, Duration::ZERO);
    }
    swept
}

/// Whether a private terminal has to be given a UTF-8 character type, as Python gives itself one: the
/// caller's locale names none or is not installed. LC_ALL would override it, so then it stays.
fn wants_utf8_ctype() -> bool {
    if env("LC_ALL").is_some() {
        return false;
    }
    let named = env("LC_CTYPE").or_else(|| env("LANG")).unwrap_or_default();
    let named = named.to_ascii_uppercase();
    if !named.contains("UTF-8") && !named.contains("UTF8") {
        return true;
    }
    // SAFETY: "" is a valid C string and the locale object is freed here without being used.
    unsafe {
        let locale = libc::newlocale(libc::LC_CTYPE_MASK, c"".as_ptr(), std::ptr::null_mut());
        if !locale.is_null() {
            libc::freelocale(locale);
        }
        locale.is_null()
    }
}

/// Upstream's child on the private server, or attached to a desktop pane through `pane`.
fn connect(config: &Json, vars: &[(String, String)], pane: Option<(&str, &str)>) -> Res<Client> {
    let mut cmd = Command::new(binary(config));
    cmd.arg("--shell-type=bash").env_clear();
    for name in ["LOGNAME", "SHELL", "USER"] {
        if let Some(value) = env(name).filter(|value| !value.starts_with("()")) {
            cmd.env(name, value);
        }
    }
    cmd.envs(vars.iter().map(|(key, value)| (key, value)));
    if let Some((tmux, pane)) = pane {
        cmd.env("TMUX", tmux).env("TMUX_PANE", pane);
    }
    Client::connect(cmd, CONNECT)
}
fn binary(config: &Json) -> String {
    env("MIOS_TMUX_MCP_BINARY").unwrap_or_else(|| config.s("binary").to_owned())
}
fn render_theme(home: &str) -> Res<()> {
    let installed = "/usr/libexec/mios/mios-gen";
    let beside = Path::new(&server_command().1).with_file_name("mios-gen");
    let mut projector = env("MIOS_GEN").map_or(beside, PathBuf::from);
    if !projector.is_file() {
        projector = installed.into();
    }
    let mut cmd = Command::new(&projector);
    cmd.args(["render-tmux-theme", "--root", "/", "--runtime", home])
        .stdin(Stdio::null());
    let vendor = "/usr/share/mios/mios.toml";
    if env("MIOS_VENDOR_TOML").is_some_and(|named| !Path::new(&named).is_file())
        && Path::new(vendor).is_file()
    {
        cmd.env("MIOS_VENDOR_TOML", vendor);
    }
    let done = capture(cmd, None, Duration::from_secs(60)).map_err(|error| match error {
        Fail::Other(text) => Fail::Other(format!("{}: {text}", projector.display())),
        other => other,
    })?;
    if done.code != 0 {
        let detail = [&done.stderr, &done.stdout]
            .into_iter()
            .find(|bytes| !bytes.is_empty())
            .map(|bytes| text(bytes).trim().to_owned())
            .filter(|detail| !detail.is_empty())
            .map_or_else(String::new, |detail| format!(": {detail}"));
        return fail(format!(
            "render-tmux-theme failed (rc={}){detail}",
            done.code
        ));
    }
    Ok(())
}

fn positive(config: &Json, field: &str) -> bool {
    config.int(field).is_some_and(|value| value > 0)
}
fn text_result(text: &str, error: bool) -> Json {
    obj! { "content" => arr![obj! { "type" => "text", "text" => text }], "isError" => error }
}
/// Put DATA in the text blocks of RESULT that hold JSON: every one, or only the first text block.
fn write_text(result: &mut Json, data: &Json, first: bool) {
    let mut blocks = result.list("content").to_vec();
    for block in &mut blocks {
        if block.s("type") == "text" && (first || strict_json(block.s("text")).is_ok()) {
            block.put("text", data.dumps(false, true));
            if first {
                break;
            }
        }
    }
    result.put("content", blocks);
}
fn exit_code(data: &Json) -> Option<i64> {
    data.int("exitCode")
}
fn timed_out(data: &Json) -> bool {
    data.get("timedOut").is_some_and(Json::truthy)
}
fn try_hold(slot: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match slot.try_lock() {
        Ok(held) => Some(held),
        Err(std::sync::TryLockError::Poisoned(held)) => Some(held.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// Only our sleeping foreground bash may take new work: a program that waits for input still
/// occupies its pane. Missing or changing process evidence says no.
fn idle_shell(state: &Json) -> bool {
    let Some(pid) = state.int("panePid").filter(|pid| *pid > 0) else {
        return false;
    };
    let evidence = || -> Option<bool> {
        let process = PathBuf::from(format!("/proc/{pid}"));
        let read = |name: &str| fs::read_to_string(process.join(name)).ok();
        let stat = read("stat")?;
        let stat: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        let own = |at: usize| Some(stat.get(at)?.parse::<i64>().ok()? == pid);
        let channel = read("wchan")?;
        let channel = channel.trim();
        let terminal = fs::read_link(process.join("fd/0")).ok()?;
        Some(
            stat.first() == Some(&"S")
                && own(2)?
                && own(5)?
                && matches(r"/dev/pts/[0-9]+", terminal.to_str()?)
                && fs::read_dir(process.join("task")).ok()?.count() == 1
                && read(&format!("task/{pid}/children"))?.trim().is_empty()
                && (["n_tty_read", "wait_woken", "do_select", "ep_poll"].contains(&channel)
                    || channel.starts_with("poll_schedule_timeout")),
        )
    };
    state.int("foregroundPid") == Some(pid)
        && state.s("foregroundCmd") == "bash"
        && state.is_true("isAlive")
        && evidence().unwrap_or(false)
}

impl Bridge {
    /// Validates the policy like Python's __init__; nothing is started.
    pub fn new(config: Json, desktop: bool) -> Res<Arc<Bridge>> {
        if config.get("enabled").is_some_and(Json::truthy) {
            for field in ["max_slots", "timeout_s", "history_limit"] {
                if !positive(&config, field) {
                    return fail(format!("[mcp.tmux].{field} must be a positive integer"));
                }
            }
            if config.list("allowed_tools").is_empty() {
                return fail("[mcp.tmux].allowed_tools must be a non-empty list");
            }
        }
        if config.has("completed_pane_timeout_s")
            && config.int("completed_pane_timeout_s").is_none_or(|s| s < 0)
        {
            return fail("[mcp.tmux].completed_pane_timeout_s must be a non-negative integer");
        }
        let slots = config.int("max_slots").unwrap_or(0).max(0);
        Ok(Arc::new(Bridge {
            wants_desktop: desktop,
            desktop: OnceLock::new(),
            owner_id: token_hex(16)?,
            slots: (0..slots).map(|_| Mutex::new(())).collect(),
            allocation: Mutex::new(()),
            live: OnceLock::new(),
            retention: Mutex::default(),
            wake: Condvar::new(),
            config,
        }))
    }
    /// Start once; later callers wait for that start and share its outcome.
    pub fn start(&self) -> Res<()> {
        if !self.config.get("enabled").is_some_and(Json::truthy) {
            return Ok(());
        }
        let live = self.live.get_or_init(|| {
            self.open()
                .map_err(|error| format!("tmux-mcp unavailable: {error}"))
        });
        match live {
            Err(error) => fail(error.as_str()),
            Ok(_) if self.stopped() => fail("tmux-mcp session is closed"),
            Ok(_) => Ok(()),
        }
    }
    fn open(&self) -> Res<Live> {
        let config = &self.config;
        let binary = binary(config);
        if !binary.starts_with('/') || !executable(Path::new(&binary)) {
            return fail(format!(
                "[mcp.tmux].binary is missing or not executable: {binary}"
            ));
        }
        if which("tmux").is_none() {
            return fail("native tmux executable is missing");
        }
        let ui = match self.wants_desktop {
            true => human_tmux_context(None, None)?,
            false => None,
        };
        let mut private = Private::new()?;
        let home = private.home.path().to_string_lossy().into_owned();
        render_theme(&home)?;
        let vars = self.environment(&private, &home)?;
        private.env = vars;
        private.must(&[
            "new-session",
            "-d",
            "-s",
            "mios-anchor",
            "-x",
            "200",
            "-y",
            "50",
            "/bin/bash",
            "--noprofile",
            "--norc",
        ])?;
        // A tmux without -L in a private terminal then reaches this server.
        let sockets = private.sockets.path().join(format!("tmux-{}", uid()));
        if sockets.join(SOCKET_NAME).exists() && !sockets.join("default").exists() {
            let _ = symlink(SOCKET_NAME, sockets.join("default"));
        }
        let history = config.int("history_limit").unwrap_or_default().to_string();
        let mut setup = Vec::new();
        for (name, value) in [
            ("history-limit", history.as_str()),
            ("default-shell", "/bin/bash"),
            (
                "default-command",
                "/bin/bash --noprofile --rcfile /usr/share/mios/tmux/mios-bashrc",
            ),
            ("update-environment", ""),
        ] {
            setup.extend(["set-option", "-g", name, value, ";"]);
        }
        // The socket is read back rather than assumed.
        setup.extend([
            "display-message",
            "-p",
            "-t",
            "mios-anchor",
            "#{socket_path}",
        ]);
        let socket = private.must(&setup)?.trim().to_owned();
        private
            .env
            .push(("MIOS_TMUX_PRIVATE_SOCKET".into(), socket));
        // tmux keeps a global and a per-session environment; new sessions start from the global one.
        let mut setup = Vec::new();
        let mut size = 0;
        for (key, value) in &private.env {
            if size + key.len() + value.len() > TMUX_BATCH && !setup.is_empty() {
                private.must(&setup)?;
                setup.clear();
                size = 0;
            }
            size += key.len() + value.len() + 32;
            if !setup.is_empty() {
                setup.push(";");
            }
            setup.extend(["set-environment", "-g", key, value]);
        }
        private.must(&setup)?;
        private.must(&["source-file", &format!("{home}/tmux.conf")])?;
        let pane = ui.as_ref().map(|ui| (ui.s("tmux"), ui.s("pane")));
        let client = connect(config, &private.env, pane)?;
        let allowed: BTreeSet<&str> = config
            .list("allowed_tools")
            .iter()
            .filter_map(Json::as_str)
            .collect();
        let place = match ui {
            Some(_) => "MiOS desktop worker panes. ",
            None => "MiOS private terminal. ",
        };
        let mut tools = Vec::new();
        for mut row in client.list_tools(CONNECT)? {
            let upstream = row.s("name").to_owned();
            if !allowed.contains(upstream.as_str()) {
                continue;
            }
            row.put("name", format!("mios_tmux_{}", upstream.replace('-', "_")));
            row.put("description", format!("{place}{}", row.s("description")));
            let mut schema = row.get("inputSchema").cloned().unwrap_or(obj! {});
            if let Some(mut fields) = schema.get("properties").cloned() {
                fields.take("isolated");
                schema.put("properties", fields);
            }
            schema.put("additionalProperties", false);
            row.put("inputSchema", schema);
            tools.push((upstream, row));
        }
        if tools.is_empty() {
            return fail("[mcp.tmux].allowed_tools selected zero upstream tools");
        }
        if let Some(ui) = ui {
            let _ = self.desktop.set(Desktop {
                ui,
                owner_id: self.owner_id.clone(),
                config: config.clone(),
                env: private.env.clone(),
                slots: Mutex::default(),
            });
        }
        Ok(Live {
            client,
            tools,
            private: Mutex::new(Some(private)),
        })
    }
    /// What every private terminal sees: no inherited keys, shell hooks, TMUX or paste buffers.
    fn environment(&self, private: &Private, home: &str) -> Res<Vec<(String, String)>> {
        let plain = |c: char| (' '..='~').contains(&c) && !"$`\\".contains(c);
        let prompt = self.config.s("helper_prompt");
        if !(1..=40).contains(&prompt.len()) || !prompt.chars().all(plain) {
            return fail("[mcp.tmux].helper_prompt must be short literal ASCII text");
        }
        let term = self.config.s("helper_term");
        if !matches(r"[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}", term) {
            return fail("[mcp.tmux].helper_term must be a terminal name");
        }
        // This pointer is no secret: nested workers share the caller's agent registry, while HOME
        // and credentials stay private.
        let state = relay::agent_relay_directory()?;
        let named = [env("MIOS_AI_ENDPOINT"), env("MIOS_AI_MODEL")];
        let [endpoint, model] = if named.iter().all(Option::is_some) {
            named
        } else {
            let mut rendered = exports()?;
            let [endpoint, model] = named;
            [
                endpoint.or_else(|| rendered.remove("MIOS_AI_ENDPOINT")),
                model.or_else(|| rendered.remove("MIOS_AI_MODEL")),
            ]
        }
        .map(Option::unwrap_or_default);
        if endpoint.is_empty() || model.is_empty() {
            return fail("SSOT AI endpoint and model are required for nested agents");
        }
        let mut vars: BTreeMap<String, String> = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .filter(|(key, _)| {
                INHERITED.contains(&key.as_str()) || key.starts_with("MIOS_AGENT_NATIVE_BIN_")
            })
            .collect();
        for (key, value) in [
            ("HOME", home),
            ("TMUX_TMPDIR", &private.sockets.path().to_string_lossy()),
            ("NO_COLOR", "1"),
            ("TERM", term),
            ("HISTFILE", "/dev/null"),
            ("MIOS_TMUX_HELPER_PROMPT", prompt),
            ("MIOS_THEME_PROJECTED", "1"),
            ("TMUXOS_HELPER", "1"),
            ("MIOS_OMP_THEME", &format!("{home}/mios.omp.json")),
            ("MIOS_AGENT_RELAY_STATE", &state.to_string_lossy()),
            ("MIOS_AI_ENDPOINT", &endpoint),
            ("MIOS_AI_MODEL", &model),
            ("OPENAI_BASE_URL", &endpoint),
            ("OPENAI_API_BASE", &endpoint),
        ] {
            vars.insert(key.into(), value.into());
        }
        if wants_utf8_ctype() {
            vars.insert("LC_CTYPE".into(), "C.UTF-8".into());
        }
        Ok(vars.into_iter().collect())
    }

    fn live(&self) -> Option<&Live> {
        self.live.get()?.as_ref().ok()
    }
    fn stopped(&self) -> bool {
        lock(&self.retention).stopped
    }
    fn client(&self) -> Res<&Client> {
        let live = self.live().filter(|_| !self.stopped());
        Ok(&live.ok_or("tmux-mcp session is closed")?.client)
    }
    pub fn desktop(&self) -> Option<&Desktop> {
        self.desktop.get()
    }
    /// The exported rows; empty before `start` or when disabled.
    pub fn tools(&self) -> Vec<Json> {
        self.live()
            .map(|live| live.tools.iter().map(|tool| tool.1.clone()).collect())
            .unwrap_or_default()
    }
    pub fn visible(&self) -> Option<Json> {
        self.desktop().map(|desktop| desktop.ui.clone())
    }
    /// Whether a call or workflow holds SLOT now.
    pub fn busy(&self, slot: i64) -> bool {
        self.slot(slot).is_some_and(|slot| try_hold(slot).is_none())
    }
    fn slot(&self, slot: i64) -> Option<&Mutex<()>> {
        self.slots.get(usize::try_from(slot).ok()?.checked_sub(1)?)
    }
    /// Close this session's desktop pane of SLOT, or every one, and drop its retention.
    pub fn retire(&self, slot: Option<i64>) -> Res<()> {
        let Some(desktop) = self.desktop() else {
            return Ok(());
        };
        let mut retention = lock(&self.retention);
        match slot {
            Some(slot) => {
                retention.waiting.remove(&slot);
            }
            None => retention.waiting.clear(),
        }
        drop(retention);
        desktop.retire(slot)
    }

    /// Python's `arguments`: the upstream name, its checked arguments and the locked slot.
    fn arguments(&self, name: &str, arguments: &Json) -> Res<(String, Json, Json)> {
        let tool = self
            .live()
            .and_then(|live| live.tools.iter().find(|tool| tool.1.s("name") == name));
        let (upstream, row) = tool.ok_or("unknown or disallowed MiOS tmux tool")?;
        let mut args = arguments.clone();
        let known = row.at("inputSchema.properties");
        let unknown: BTreeSet<&str> = args
            .rows()
            .iter()
            .map(|field| field.0.as_str())
            .filter(|field| known.is_none_or(|known| !known.has(field)))
            .collect();
        if !unknown.is_empty() {
            let unknown: Vec<&str> = unknown.into_iter().collect();
            return fail(format!(
                "unsupported tmux arguments: {}",
                unknown.join(", ")
            ));
        }
        let slot = match upstream.as_str() {
            "list-slots" | "notify" => Json::Null,
            _ => {
                let slot = args.get("slot").cloned().unwrap_or(Json::Int(1));
                if upstream != "close-pane" || slot.as_str() != Some("all") {
                    self.check_slot(&slot)?;
                }
                slot
            }
        };
        for field in ["timeout", "timeoutSeconds"] {
            let limit = self.config.int("timeout_s").unwrap_or_default() as f64;
            if let Some(value) = args.get(field) {
                if !value.number().is_some_and(|s| s > 0.0 && s <= limit) {
                    return fail(format!(
                        "{field} must be positive and <= [mcp.tmux].timeout_s"
                    ));
                }
            }
        }
        if CREATORS.contains(&upstream.as_str()) {
            args.put("slot", &slot);
            args.put("isolated", self.desktop().is_none());
        }
        let limit = match upstream.as_str() {
            "execute-command" => {
                let command = args.s("command");
                if !command.trim().is_empty() {
                    // Upstream trims the command and appends "; }" to its receipt wrapper. A last
                    // line of our own keeps a heredoc end or a comment on its own line, and the
                    // subshell returns the original status without leaving the helper shell.
                    args.put("command", format!("{command}\n(exit $?)"));
                }
                Some("timeoutSeconds")
            }
            "watch-pane" | "start-and-watch" | "run-in-repl" => Some("timeout"),
            _ => None,
        };
        if let Some(field) = limit.filter(|field| !args.has(field)) {
            args.put(field, self.config.int("timeout_s"));
        }
        Ok((upstream.clone(), args, slot))
    }
    fn check_slot(&self, slot: &Json) -> Res<()> {
        match slot {
            Json::Int(slot) if self.slot(*slot).is_some() => Ok(()),
            _ => fail(format!(
                "tmux slot must be an integer in 1..{}",
                self.slots.len()
            )),
        }
    }

    /// A CallToolResult for one mios_tmux_* tool.
    pub fn call(self: &Arc<Self>, name: &str, args: &Json) -> Res<Json> {
        let answer = || {
            self.start()?;
            let (upstream, args, slot) = self.arguments(name, args)?;
            // Closing every slot waits for every call in progress.
            let _held: Vec<_> = match &slot {
                Json::Str(_) => self.slots.iter().map(lock).collect(),
                Json::Int(slot) => self.slot(*slot).map(lock).into_iter().collect(),
                _ => Vec::new(),
            };
            self.call_locked(&upstream, args, &slot)
        };
        Ok(answer().unwrap_or_else(|error: Fail| text_result(&error.to_string(), true)))
    }
    /// `call` for the slot `with_nested_slot` holds; a failure stays an error.
    pub fn call_held(self: &Arc<Self>, name: &str, args: &Json) -> Res<Json> {
        let (upstream, args, slot) = self.arguments(name, args)?;
        self.call_locked(&upstream, args, &slot)
    }
    fn call_locked(self: &Arc<Self>, upstream: &str, args: Json, slot: &Json) -> Res<Json> {
        let number = match slot {
            Json::Int(slot) => Some(*slot),
            _ => None,
        };
        let request = REQUEST.with_borrow(Option::clone);
        if request.as_ref().is_some_and(|mark| mark.load(SeqCst)) {
            return fail(CANCELLED);
        }
        let creator = CREATORS.contains(&upstream);
        let retained =
            number.is_some_and(|slot| lock(&self.retention).waiting.remove(&slot).is_some());
        let close = |slot| self.upstream_call("close-pane", obj! { "slot" => slot }, Some(PROBE));
        let started = Instant::now();
        let limit = Duration::from_secs(
            self.config
                .int("timeout_s")
                .unwrap_or_default()
                .unsigned_abs()
                + 15,
        );
        // A failed or cancelled request cannot certify that its command ended.
        let unproven =
            number.filter(|_| upstream != "close-pane" && (creator || self.desktop().is_some()));
        let called = match request {
            None => self.upstream_call(upstream, args, Some(limit)),
            Some(mark) => self.watched_call(upstream, args, limit, &mark, unproven),
        };
        let mut result = match called {
            Ok(result) => result,
            Err(error) => {
                if let Some(slot) = unproven {
                    let _ = close(slot);
                }
                return Err(error);
            }
        };
        let elapsed = (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        let mut data = Bridge::payload(&result);
        let code = exit_code(&data).filter(|_| upstream == "execute-command");
        if upstream == "execute-command" {
            let Some(code) = code else {
                if result.get("isError").is_some_and(Json::truthy) {
                    return Ok(self.finish(upstream, result, data, number, retained));
                }
                if let Some(slot) = number {
                    close(slot)?;
                }
                return fail("tmux command returned no exit receipt");
            };
            data.put("duration_s", elapsed);
            if timed_out(&data) || code != 0 {
                result.put("isError", true);
            }
            if let Some(slot) = number.filter(|_| timed_out(&data)) {
                close(slot)?;
            }
            write_text(&mut result, &data, true);
        }
        Ok(self.finish(upstream, result, data, number, retained))
    }
    /// `upstream_call` until MARK is set. Upstream may open the slot after the first close, so
    /// UNPROVEN is closed again for a second. A call that has not ended by then is left to its own
    /// limit: upstream waits it out even when the pane is gone.
    fn watched_call(
        self: &Arc<Self>,
        upstream: &str,
        args: Json,
        limit: Duration,
        mark: &AtomicBool,
        unproven: Option<i64>,
    ) -> Res<Json> {
        let (sender, answer) = mpsc::channel();
        let (bridge, upstream) = (self.clone(), upstream.to_owned());
        thread::Builder::new()
            .name("mios-tmux-call".into())
            .spawn(move || {
                let _ = sender.send(bridge.upstream_call(&upstream, args, Some(limit)));
            })?;
        while !mark.load(SeqCst) {
            match answer.recv_timeout(WATCH) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return fail("terminal call failed"),
            }
        }
        if let Some(slot) = unproven {
            let end = Instant::now() + WATCH * 20;
            while Instant::now() < end {
                let _ = self.upstream_call("close-pane", obj! { "slot" => slot }, Some(PROBE));
                match answer.recv_timeout(WATCH * 4) {
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
        }
        fail(CANCELLED)
    }
    /// Keep a used pane for its retention time and put DATA where clients read it.
    fn finish(
        self: &Arc<Self>,
        upstream: &str,
        mut result: Json,
        data: Json,
        slot: Option<i64>,
        retained: bool,
    ) -> Json {
        if let Some(slot) = slot {
            if upstream != "close-pane"
                && (CREATORS.contains(&upstream) || retained)
                && !timed_out(&data)
            {
                let completed = upstream == "execute-command" && exit_code(&data).is_some();
                self.schedule_retirement(slot, completed);
            }
        }
        match data {
            Json::Dict(_) => result.put("structuredContent", data),
            Json::List(_) => drop(result.take("structuredContent")),
            _ => {}
        }
        result
    }

    /// Python's _upstream_call, for nested.rs.
    /// Each head keeps its own slot numbers in a shared desktop window.
    pub fn upstream_call(
        &self,
        upstream: &str,
        mut args: Json,
        limit: Option<Duration>,
    ) -> Res<Json> {
        let Some(desktop) = self.desktop() else {
            return self.client()?.call_tool(upstream, &args, limit);
        };
        let every = args.s("slot") == "all";
        let local = args.int("slot").unwrap_or(1);
        match upstream {
            "close-pane" => {
                self.retire((!every).then_some(local))?;
                return Ok(text_result(r#"{"closed":true}"#, false));
            }
            "list-slots" => return self.own_slots(desktop),
            "notify" => return self.client()?.call_tool(upstream, &args, limit),
            _ => {}
        }
        let client = self.client()?;
        if !CREATORS.contains(&upstream) && !lock(&desktop.slots).contains_key(&local) {
            return fail("desktop helper slot is not open for this head agent");
        }
        args.put("slot", desktop.allocate(local)?);
        let mut anchor = self.anchor(desktop, local)?;
        if anchor.as_deref() == Some("") {
            let witness = desktop.verify_parked(local)?;
            return desktop.call_parked(upstream, local, &args, &witness, limit);
        }
        // Upstream runs long commands of one connection in turn, even for different slots. A
        // connection of its own still attaches to the same witnessed pane.
        if upstream == "execute-command" && anchor.is_none() {
            anchor = Some(desktop.ui.s("pane").to_owned());
        }
        let mut result = match anchor {
            Some(anchor) => {
                let pane = Some((desktop.ui.s("tmux"), anchor.as_str()));
                connect(&self.config, &desktop.env, pane)?.call_tool(upstream, &args, limit)?
            }
            None => client.call_tool(upstream, &args, limit)?,
        };
        let mut data = Bridge::payload(&result);
        match &data {
            Json::Dict(_) => {
                if data.has("slot") {
                    data.put("slot", local);
                }
                result.put("structuredContent", &data);
            }
            Json::List(_) => drop(result.take("structuredContent")),
            _ => return Ok(result),
        }
        write_text(&mut result, &data, false);
        Ok(result)
    }
    fn own_slots(&self, desktop: &Desktop) -> Res<Json> {
        let rows = tmux(
            desktop.ui.s("socket"),
            &[
                "list-panes",
                "-a",
                "-F",
                "#{pane_id}|#{@mios-mcp-owner}|#{pane_dead}|#{pane_pid}",
            ],
        )?;
        let live: BTreeMap<&str, (&str, &str)> = rows
            .lines()
            .filter_map(|row| match row.split('|').collect::<Vec<_>>()[..] {
                [pane, owner, dead, pid] if owner == self.owner_id => Some((pane, (dead, pid))),
                _ => None,
            })
            .collect();
        let slots: Vec<Json> = lock(&desktop.slots)
            .iter()
            .filter_map(|(slot, held)| {
                let (dead, pid) = live.get(held.pane.as_str())?;
                (*pid == held.pid).then(|| {
                    obj! {
                        "slot" => slot, "paneId" => held.pane, "isolated" => false,
                        "origin" => "created", "isAlive" => *dead == "0",
                    }
                })
            })
            .collect();
        Ok(text_result(&Json::List(slots).dumps(false, true), false))
    }
    /// The pane upstream has to stand in to reach LOCAL's worker: None in the head's own window, the
    /// window's witnessed observer or parking anchor elsewhere, "" for a worker parked without one.
    fn anchor(&self, desktop: &Desktop, local: i64) -> Res<Option<String>> {
        let Some(worker) = lock(&desktop.slots).get(&local).map(|s| s.pane.clone()) else {
            return Ok(None);
        };
        let field = |pane: &str, format: &str| {
            let args = ["display-message", "-p", "-t", pane, format];
            tmux(desktop.ui.s("socket"), &args).map(|out| out.trim().to_owned())
        };
        let head = desktop.ui.s("pane");
        let window = field(&worker, "#{window_id}")?;
        if window == field(head, "#{window_id}")? {
            return Ok(None);
        }
        let main = field(head, "#{@mios-workspace-window}")?;
        if !matches(r"@[0-9]+", &main) {
            return fail("worker moved outside its managed workspace");
        }
        for option in ["#{@mios-workspace-observer}", "#{@mios-workspace-resource}"] {
            let candidate = field(&main, option)?;
            if is_pane(&candidate) && field(&candidate, "#{window_id}")? == window {
                return Ok(Some(candidate));
            }
        }
        Ok(Some(String::new()))
    }
    /// The JSON object of a CallToolResult (Python's _payload).
    pub fn payload(result: &Json) -> Json {
        if let Some(data) = result.get("structuredContent") {
            if *data != Json::Null {
                return data.clone();
            }
        }
        result
            .list("content")
            .iter()
            .filter(|block| block.s("type") == "text")
            .find_map(|block| strict_json(block.s("text")).ok())
            .unwrap_or(Json::Null)
    }

    /// Reserve a proven-free slot and run F while its lock is held.
    pub fn with_nested_slot<T>(
        &self,
        requested: Option<i64>,
        f: impl FnOnce(i64) -> Res<T>,
    ) -> Res<T> {
        let (slot, _held) = self.reserve(requested)?;
        f(slot)
    }
    fn reserve(&self, requested: Option<i64>) -> Res<(i64, MutexGuard<'_, ()>)> {
        if let Some(slot) = requested {
            self.check_slot(&Json::Int(slot))?;
        }
        let named = |name| {
            self.live()
                .is_some_and(|live| live.tools.iter().any(|tool| tool.0 == name))
        };
        if !["list-slots", "pane-state", "execute-command"]
            .into_iter()
            .all(named)
        {
            return fail(
                "nested workflow requires allowed slot discovery, state and execution tools",
            );
        }
        let _allocation = lock(&self.allocation);
        let listed = || -> Res<Vec<Json>> {
            let answer = self.upstream_call("list-slots", obj! {}, Some(PROBE))?;
            match Bridge::payload(&answer) {
                Json::List(rows) if !answer.is_true("isError") => Ok(rows),
                _ => fail("cannot verify helper slot availability"),
            }
        };
        let candidates = match requested {
            Some(slot) => vec![slot],
            None => {
                // Unused slots come before a just-finished peer's shell, so that workflows started
                // together do not meet in one slot.
                let rows = listed()?;
                let mut slots: Vec<i64> = (1..=self.slots.len() as i64).collect();
                slots.sort_by_key(|slot| rows.iter().any(|row| row.int("slot") == Some(*slot)));
                slots
            }
        };
        for slot in candidates {
            let Some(held) = self.slot(slot).and_then(try_hold) else {
                continue;
            };
            let rows = listed()?;
            let Some(row) = rows.iter().find(|row| row.int("slot") == Some(slot)) else {
                return Ok((slot, held));
            };
            let args = obj! { "slot" => slot };
            let state = self.upstream_call("pane-state", args, Some(PROBE))?;
            if !state.is_true("isError")
                && row.get("isolated") == Some(&Json::Bool(self.desktop().is_none()))
                && row.s("origin") == "created"
                && idle_shell(&Bridge::payload(&state))
            {
                return Ok((slot, held));
            }
        }
        fail("requested tmux slot is busy or no proven free helper slot is available")
    }

    /// Keep SLOT's output visible for the retention time, then reclaim it if it is an idle shell.
    pub fn schedule_retirement(self: &Arc<Self>, slot: i64, completed: bool) {
        let delay = self.retention_time();
        let mut retention = lock(&self.retention);
        retention.waiting.remove(&slot);
        if delay.is_zero() || retention.stopped {
            return;
        }
        let now = Instant::now();
        let due = Due {
            at: now + delay,
            idle_since: completed.then_some(now),
        };
        retention.waiting.insert(slot, due);
        if !retention.running {
            // One thread serves every waiting slot and ends with the last one.
            let bridge = self.clone();
            retention.running = thread::Builder::new()
                .name("mios-pane-retention".into())
                .spawn(move || bridge.reclaim())
                .is_ok();
        }
    }
    fn retention_time(&self) -> Duration {
        let seconds = self.config.int("completed_pane_timeout_s");
        Duration::from_secs(seconds.unwrap_or_default().unsigned_abs())
    }
    fn reclaim(&self) {
        let mut retention = lock(&self.retention);
        loop {
            let next = retention.waiting.iter().min_by_key(|row| row.1.at);
            let Some((&slot, due)) = next.filter(|_| !retention.stopped) else {
                retention.running = false;
                return;
            };
            let left = due.at.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                let woken = self.wake.wait_timeout(retention, left);
                retention = woken.unwrap_or_else(|held| held.into_inner()).0;
                continue;
            }
            drop(retention);
            let outcome = self.reclaim_slot(slot);
            retention = lock(&self.retention);
            if let Err(error) = outcome {
                // A moved or replaced pane is never eligible for guessed cleanup.
                retention.waiting.remove(&slot);
                if !retention.stopped {
                    let kind = match error {
                        Fail::Blocked(_) => "Blocked",
                        Fail::Timeout(_) => "TimeoutError",
                        Fail::Other(_) => "RuntimeError",
                    };
                    eprintln!("[mios-mcp] pane retention {slot} deferred: {kind}");
                }
            }
        }
    }
    /// Close SLOT's pane if it stayed an idle shell for the whole retention time, or look again later.
    fn reclaim_slot(&self, slot: i64) -> Res<()> {
        let delay = self.retention_time();
        let again = |after: Duration, idle_since: Option<Instant>| {
            if let Some(due) = lock(&self.retention).waiting.get_mut(&slot) {
                due.at = Instant::now() + after;
                due.idle_since = idle_since;
            }
        };
        let since = |slot| {
            let retention = lock(&self.retention);
            retention.waiting.get(&slot).map(|due| due.idle_since)
        };
        let Some(_held) = self.slot(slot).and_then(try_hold) else {
            // The call that holds the slot has dropped this entry, or is only looking.
            again(Duration::from_secs(1), since(slot).flatten());
            return Ok(());
        };
        if since(slot).is_none() {
            return Ok(());
        }
        let args = obj! { "slot" => slot };
        let answer = self.upstream_call("pane-state", args.clone(), Some(PROBE))?;
        let state = Bridge::payload(&answer);
        if !matches!(state, Json::Dict(_)) {
            lock(&self.retention).waiting.remove(&slot);
            return Ok(());
        }
        // Panes are identified again by upstream or the desktop before each action.
        if !idle_shell(&state) {
            again(delay, None);
            return Ok(());
        }
        match since(slot) {
            None => {}
            Some(None) => again(delay, Some(Instant::now())),
            Some(Some(idle)) if idle.elapsed() < delay => again(delay, Some(idle)),
            Some(_) => {
                lock(&self.retention).waiting.remove(&slot);
                self.upstream_call("close-pane", args, Some(PROBE))?;
            }
        }
        Ok(())
    }

    /// End the session: its panes, upstream, the private tmux server and its directories.
    pub fn close(&self) {
        let mut retention = lock(&self.retention);
        retention.stopped = true;
        retention.waiting.clear();
        drop(retention);
        self.wake.notify_all();
        // Waits for a start in progress; a later start finds the session closed.
        let live = self
            .live
            .get_or_init(|| Err("tmux-mcp session is closed".into()));
        if let Ok(live) = live {
            let mut private = lock(&live.private);
            if private.is_some() {
                let _ = self.retire(None);
                live.client.close();
                *private = None;
            }
        }
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        os::unix::process::CommandExt,
    };

    fn sh(script: &str) -> String {
        output(&["sh", "-c", script], Duration::from_secs(30)).unwrap()
    }
    fn gone(pid: i64) -> bool {
        (0..100).any(|_| {
            thread::sleep(Duration::from_millis(20));
            !matches!(proc_stat(pid), Ok((state, _, _)) if state != 'Z')
        })
    }
    fn message(result: &Json) -> &str {
        result.list("content")[0].s("text")
    }
    fn policy() -> Json {
        obj! {
            "enabled" => true, "max_slots" => 4, "timeout_s" => 20, "history_limit" => 900,
            "completed_pane_timeout_s" => 1, "helper_prompt" => "MiOS> ",
            "helper_term" => "tmux-256color", "binary" => "/nonexistent/tmux-mcp",
            "allowed_tools" => ["open-pane", "execute-command", "pane-state", "list-slots", "close-pane"],
        }
    }

    #[test]
    fn a_wrong_policy_is_refused_and_a_disabled_one_starts_nothing() {
        let positive = "must be a positive integer";
        for (field, value, needle) in [
            ("max_slots", Json::Bool(true), positive),
            ("timeout_s", Json::Float(3.0), positive),
            ("allowed_tools", arr![], "must be a non-empty list"),
            (
                "completed_pane_timeout_s",
                Json::Int(-1),
                "must be a non-negative integer",
            ),
        ] {
            let error = Bridge::new(policy().with(&obj! { field => value }), false);
            let error = error.err().unwrap().to_string();
            assert!(error.contains(&format!("{field} {needle}")), "{error}");
        }
        let off = Bridge::new(obj! {}, true).unwrap();
        off.start().unwrap();
        assert!(off.tools().is_empty() && off.visible().is_none());
        let refused = off.call("mios_tmux_list_slots", &obj! {}).unwrap();
        assert_eq!(message(&refused), "unknown or disallowed MiOS tmux tool");

        // Only an object may be structured content; a list stays in the text.
        for (upstream, slot, data) in [
            ("list-slots", None, r#"[{"slot": 1, "isAlive": true}]"#),
            ("list-slots", None, "[]"),
            (
                "close-pane",
                Some(1),
                r#"[{"slot": 1, "action": "killed"}]"#,
            ),
            ("notify", None, r#"[{"slot": 1, "action": "killed"}]"#),
            ("pane-state", Some(1), r#"{"slot": 1, "isAlive": true}"#),
        ] {
            let json = strict_json(data).unwrap();
            let given = text_result(data, false).with(&obj! { "structuredContent" => &json });
            let done = off.finish(upstream, given, json.clone(), slot, false);
            let object = matches!(json, Json::Dict(_));
            assert_eq!(message(&done), data);
            assert_eq!(
                done.get("structuredContent"),
                object.then_some(&json),
                "{data}"
            );
        }
    }

    /// Owns the directory SWEEP_OWNED names until it is killed; its child outlives it.
    #[test]
    #[ignore = "started by only_a_dead_owners_server_is_swept"]
    fn owner() {
        let _held = claim_private_directory(Path::new(&env("SWEEP_OWNED").unwrap())).unwrap();
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        println!("claimed");
        child.wait().unwrap();
    }
    fn only_a_dead_owners_server_is_swept() {
        let base = tempfile::tempdir_in("/tmp").unwrap();
        let server = |name: &str| {
            let path = base.path().join(format!("uid-{}-{name}", uid()));
            fs::create_dir(&path).unwrap();
            let tmux = format!(
                "env -u TMUX TMUX_TMPDIR={} tmux -L {SOCKET_NAME} -f /dev/null",
                path.display()
            );
            let pid = sh(&format!(
                "{tmux} new-session -d cat; {tmux} display -p '#{{pid}}'"
            ));
            (path, pid.trim().parse::<i64>().unwrap())
        };
        let (orphan, owned, unknown) = (server("orphan"), server("owned"), server("nolock"));
        fs::create_dir(orphan.0.join("ro")).unwrap();
        fs::write(orphan.0.join("ro/file"), "").unwrap();
        fs::set_permissions(orphan.0.join("ro"), Permissions::from_mode(0o500)).unwrap();
        drop(claim_private_directory(&orphan.0).unwrap());
        let held = claim_private_directory(&owned.0).unwrap();
        assert_eq!(held.metadata().unwrap().mode() & 0o777, 0o600);
        let links = tempfile::tempdir_in("/tmp").unwrap();
        symlink(&orphan.0, links.path().join(format!("uid-{}-link", uid()))).unwrap();
        assert_eq!(sweep_orphan_bridges(links.path()), 0);
        assert!(proc_stat(orphan.1).is_ok_and(|stat| stat.0 != 'Z'));
        assert_eq!(sweep_orphan_bridges(base.path()), 1);
        assert!(gone(orphan.1) && !orphan.0.exists());

        let killed = server("killed");
        let mut owner = Command::new(std::env::current_exe().unwrap());
        owner.args(["--ignored", "--exact", "--nocapture"]);
        owner.arg("front::bridge::tests::owner");
        owner.env("SWEEP_OWNED", &killed.0).process_group(0);
        let mut owner = owner.stdout(Stdio::piped()).spawn().unwrap();
        let told = BufReader::new(owner.stdout.take().unwrap()).lines();
        assert!(told
            .map_while(Result::ok)
            .any(|line| line.contains("claimed")));
        assert_eq!(sweep_orphan_bridges(base.path()), 0);
        owner.kill().unwrap();
        owner.wait().unwrap();
        let group = format!("-{}", owner.id());
        sh(&format!("kill -0 {group}")); // the child still runs
        assert_eq!(sweep_orphan_bridges(base.path()), 1);
        sh(&format!("kill -9 {group}"));
        assert!(gone(killed.1) && !killed.0.exists());
        for (path, pid) in [&owned, &unknown] {
            assert!(proc_stat(*pid).is_ok() && path.is_dir());
            sh(&format!(
                "tmux -S {}/tmux-{}/{SOCKET_NAME} kill-server",
                path.display(),
                uid()
            ));
        }
    }

    /// A shell that still writes into its HOME is waited out for the budget; no other error is.
    fn a_directory_that_refills_is_retried_for_its_budget() {
        let top = tempfile::tempdir_in("/tmp").unwrap();
        let home = top.path().join("home");
        // An access error gets one more try, after the directory was opened up.
        for (error, times, budget_ms, calls, kind) in [
            (libc::ENOTEMPTY, 2, 5000, 3..=3, None),
            (
                libc::EACCES,
                99,
                5000,
                2..=2,
                Some(ErrorKind::PermissionDenied),
            ),
            (libc::EBUSY, 99, 5000, 1..=1, Some(ErrorKind::ResourceBusy)),
            (
                libc::ENOTEMPTY,
                99,
                200,
                2..=9,
                Some(ErrorKind::DirectoryNotEmpty),
            ),
        ] {
            fs::create_dir_all(&home).unwrap();
            let mut made = 0;
            let done = retry_removal(&home, Duration::from_millis(budget_ms), || {
                made += 1;
                if made <= times {
                    fs::write(home.join(format!("late-{made}")), "history")?;
                    return Err(std::io::Error::from_raw_os_error(error));
                }
                fs::remove_dir_all(&home)
            });
            assert_eq!(done.err().map(|e| e.kind()), kind, "{error} {budget_ms}");
            assert!(calls.contains(&made), "{error} {budget_ms}: {made}");
            assert_eq!(home.exists(), kind.is_some(), "{error} {budget_ms}");
        }
    }

    /// The vendored upstream server drives a real private tmux in a process of its own, because a
    /// bridge reads its directories and settings from the environment.
    #[test]
    fn private_sessions_run_commands_and_clean_up() {
        only_a_dead_owners_server_is_swept();
        a_directory_that_refills_is_retried_for_its_budget();
        let top = tempfile::Builder::new()
            .prefix("bt")
            .tempdir_in("/tmp")
            .unwrap();
        let dir = top.path().display();
        let arch = if cfg!(target_arch = "aarch64") {
            "arm64"
        } else {
            "amd64"
        };
        let bundle = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/vendored/bin.tar"
        );
        sh(&format!(
            "cd {dir}; mkdir run home; tar xOf {bundle} tmux-mcp/tmux-mcp_linux_{arch}.tar.gz | tar xz tmux-mcp;
             printf '%s\n' '#!/bin/sh' '[ -z \"$THEME_FAILS\" ] || {{ echo no theme >&2; exit 3; }}' \
               'for d; do :; done; echo \"set -g @themed yes\" > \"$d/tmux.conf\"' > mios-gen; chmod +x mios-gen"
        ));
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--ignored", "--exact", "--nocapture"]);
        child.arg("front::bridge::tests::private_session");
        let file = |name: &str| top.path().join(name).display().to_string();
        // Together the two long values pass the size of one tmux command.
        let long = "/a".repeat(5000);
        child.envs([
            ("HOME", file("home")),
            ("MIOS_TMUX_RUNTIME_DIR", file("run")),
            ("MIOS_AGENT_RELAY_STATE", file("relay")),
            ("MIOS_GEN", file("mios-gen")),
            ("MIOS_TMUX_MCP_BINARY", file("tmux-mcp")),
            ("MIOS_AI_ENDPOINT", "http://127.0.0.1:1/v1".into()),
            ("MIOS_AI_MODEL", "m".into()),
            ("MIOS_AGENT_NATIVE_PATHS", long.clone()),
            ("MIOS_AGENT_NATIVE_BIN_LONG", long),
            ("MIOS_PLANTED_SECRET", "planted".into()),
            ("LANG", "C".into()),
        ]);
        let unset = "MIOS_TMUX_UI_SOCKET MIOS_TMUX_UI_PANE TMUX TMUX_PANE LC_ALL LC_CTYPE";
        for name in unset.split(' ') {
            child.env_remove(name);
        }
        let done = capture(child, None, Duration::from_secs(90)).unwrap();
        assert_eq!(done.code, 0, "{}{}", text(&done.stdout), text(&done.stderr));
        assert!(text(&done.stdout).contains("1 passed"));
    }
    #[test]
    #[ignore = "started by private_sessions_run_commands_and_clean_up"]
    fn private_session() {
        let run = PathBuf::from(env("MIOS_TMUX_RUNTIME_DIR").unwrap());
        let left = || fs::read_dir(&run).unwrap().count();
        std::env::set_var("THEME_FAILS", "1");
        let broken = Bridge::new(policy(), false).unwrap();
        let error = "tmux-mcp unavailable: render-tmux-theme failed (rc=3): no theme";
        assert_eq!(broken.start(), fail(error));
        assert_eq!((broken.start(), left()), (fail(error), 0));
        std::env::remove_var("THEME_FAILS");

        let bridge = Bridge::new(policy(), true).unwrap();
        let run_in = |slot: i64, command: &str| {
            let args = obj! { "command" => command, "slot" => slot };
            bridge.call("mios_tmux_execute_command", &args).unwrap()
        };
        let good = run_in(1, "cat <<'E'\nA\nE");
        let mut receipt = Bridge::payload(&good);
        assert_eq!(message(&good), receipt.dumps(false, true));
        assert!(receipt
            .take("duration_s")
            .and_then(|s| s.number())
            .is_some());
        assert_eq!(
            receipt.dumps(false, true),
            r#"{"slot": 1, "created": true, "output": "A", "exitCode": 0, "timedOut": false}"#
        );
        assert_eq!(good.get("isError"), Some(&Json::Bool(false)));
        // Without a UTF-8 character type upstream would not find its own pane again.
        let again = Bridge::payload(&run_in(1, "echo $LC_CTYPE"));
        assert_eq!(again.get("created"), Some(&Json::Bool(false)));
        assert_eq!(again.s("output"), "C.UTF-8");
        let bad = run_in(1, "printf bad; exit 23 # why");
        assert_eq!(bad.get("isError"), Some(&Json::Bool(true)));
        assert_eq!(Bridge::payload(&bad).int("exitCode"), Some(23));
        let seen = run_in(
            1,
            "echo ${MIOS_PLANTED_SECRET-unset} $TERM ${#MIOS_AGENT_NATIVE_BIN_LONG}; tmux show -gv @themed; echo $HOME",
        );
        let seen = Bridge::payload(&seen);
        let lines: Vec<&str> = seen.s("output").lines().collect();
        assert_eq!(lines[..2], ["unset tmux-256color 10000", "yes"]);
        let home = Path::new(lines[2]);
        assert_eq!(home.metadata().unwrap().mode() & 0o777, 0o700);
        assert_eq!((home.parent(), left()), (Some(run.as_path()), 2));

        let slot = "tmux slot must be an integer in 1..4";
        let timeout = "timeoutSeconds must be positive and <= [mcp.tmux].timeout_s";
        let extra = "unsupported tmux arguments: isolated, paneId";
        for (args, needle) in [
            (obj! { "slot" => 0 }, slot),
            (obj! { "slot" => true }, slot),
            (obj! { "slot" => "all" }, slot),
            (obj! { "paneId" => "%0", "isolated" => false }, extra),
            (obj! { "timeoutSeconds" => 21 }, timeout),
        ] {
            let args = obj! { "command" => "true" }.with(&args);
            let refused = bridge.call("mios_tmux_execute_command", &args).unwrap();
            assert_eq!(message(&refused), needle, "{args:?}");
            assert!(refused.is_true("isError"), "{args:?}");
        }

        // A slot in use refuses a workflow; another one is found, and its shell is reclaimed.
        let slots = || {
            let listed = bridge.call("mios_tmux_list_slots", &obj! {}).unwrap();
            assert!(!listed.has("structuredContent"));
            let Json::List(rows) = Bridge::payload(&listed) else {
                panic!("{listed:?}")
            };
            rows.iter()
                .filter_map(|row| row.int("slot"))
                .collect::<Vec<_>>()
        };
        let ran = bridge.with_nested_slot(None, |slot| {
            assert!(bridge.busy(slot) && slot == 2);
            let refused = bridge.with_nested_slot(Some(slot), |_| Ok(())).unwrap_err();
            assert!(refused.to_string().contains("busy or no proven free"));
            let args = obj! { "command" => "echo in", "slot" => slot };
            bridge.call_held("mios_tmux_execute_command", &args)
        });
        assert_eq!(Bridge::payload(&ran.unwrap()).s("output"), "in");
        assert!(!bridge.busy(2));
        let timed = obj! { "command" => "sleep 30", "slot" => 3, "timeoutSeconds" => 1 };
        let timed = bridge.call("mios_tmux_execute_command", &timed).unwrap();
        assert!(timed.is_true("isError") && Bridge::payload(&timed).is_true("timedOut"));
        assert!(!slots().contains(&3));
        // A cancelled request returns at once and takes its unfinished command's pane along; one that was
        // cancelled before it ran touches nothing.
        let mark = Arc::new(AtomicBool::new(false));
        let since = Instant::now();
        let ended = thread::scope(|scope| {
            let call = scope.spawn(|| for_request(&mark, || run_in(3, "sleep 15")));
            while !slots().contains(&3) && since.elapsed() < Duration::from_secs(8) {
                thread::sleep(Duration::from_millis(100));
            }
            assert!(bridge.busy(3));
            mark.store(true, SeqCst);
            call.join().unwrap()
        });
        assert_eq!(message(&ended), CANCELLED);
        assert!(since.elapsed() < Duration::from_secs(14) && !bridge.busy(3));
        assert!(!slots().contains(&3));
        run_in(3, "true");
        let ran = run.join("ran").display().to_string();
        let late = for_request(&mark, || run_in(3, &format!("touch {ran}")));
        assert_eq!(message(&late), CANCELLED);
        assert!(!Path::new(&ran).exists());
        assert_eq!(Bridge::payload(&run_in(3, "echo on")).s("output"), "on");
        let pid = Bridge::payload(&run_in(4, "echo $PPID"));
        let server = pid.s("output").trim().parse::<i64>().unwrap();
        // Reading wchan needs a kernel that shows it; without it no shell counts as idle.
        if fs::read_to_string(format!("/proc/{server}/wchan")).is_ok_and(|c| c.trim() != "0") {
            let end = Instant::now() + Duration::from_secs(20);
            while !slots().is_empty() {
                assert!(Instant::now() < end, "{:?}", slots());
                thread::sleep(Duration::from_millis(200));
            }
        }
        let busy = thread::scope(|scope| {
            let busy = scope.spawn(|| run_in(1, "sleep 15"));
            thread::sleep(Duration::from_secs(1));
            bridge.close();
            busy.join().unwrap()
        });
        assert!(busy.is_true("isError"));
        assert_eq!(left(), 0);
        assert_eq!(bridge.start(), fail("tmux-mcp session is closed"));
    }
}
