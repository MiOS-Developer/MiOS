// AI-hint: What every front-door module uses: errors with blocker codes, Json building and access, the cached SSOT, commands, tmux and private files.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs, src/mios-rs/mios-runtime/src/support.rs
use mios_runtime::support::{self, Finished, Json};
use regex::Regex;
use std::{
    collections::BTreeMap,
    fmt,
    io::{Read, Write},
    os::unix::{
        fs::MetadataExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Why a call failed. `Blocked` carries a stable code callers act on.
#[derive(Clone, Debug, PartialEq)]
pub enum Fail {
    Blocked(String),
    /// A command or server gave no answer in its time.
    Timeout(String),
    Other(String),
}
pub type Res<T> = Result<T, Fail>;

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let (Fail::Blocked(text) | Fail::Timeout(text) | Fail::Other(text)) = self;
        f.write_str(text)
    }
}
impl std::error::Error for Fail {}
impl From<std::io::Error> for Fail {
    fn from(error: std::io::Error) -> Fail {
        Fail::Other(error.to_string())
    }
}
impl From<Box<dyn std::error::Error + Send + Sync>> for Fail {
    fn from(error: Box<dyn std::error::Error + Send + Sync>) -> Fail {
        Fail::Other(error.to_string())
    }
}
impl From<String> for Fail {
    fn from(text: String) -> Fail {
        Fail::Other(text)
    }
}
impl From<&str> for Fail {
    fn from(text: &str) -> Fail {
        Fail::Other(text.into())
    }
}
/// `raise Blocked(code)`
pub fn blocked<T>(code: &str) -> Res<T> {
    Err(Fail::Blocked(code.into()))
}
/// JSON from another program or a file. Unlike `Json::parse` it refuses NaN and half a surrogate pair, which would
/// not leave this program as they came in.
pub fn strict_json(text: &str) -> support::Outcome<Json> {
    Ok(serde_json::from_str(text)?)
}
/// `raise ValueError(text)`
pub fn fail<T>(text: impl Into<String>) -> Res<T> {
    Err(Fail::Other(text.into()))
}

/// A JSON-RPC error answer.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Json>,
}
pub fn rpc_error(code: i64, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
        data: None,
    }
}

/// `obj! { "key" => value, … }`: a dict in this order; values are anything `Into`-like through `ToJson`.
#[macro_export]
macro_rules! obj {
    ($($key:expr => $value:expr),* $(,)?) => {
        mios_runtime::support::Json::Dict(vec![$(($key.to_string(), $crate::front::common::ToJson::to_json(&$value))),*])
    };
}
/// `arr![a, b]`: a list.
#[macro_export]
macro_rules! arr {
    ($($value:expr),* $(,)?) => {
        mios_runtime::support::Json::List(vec![$($crate::front::common::ToJson::to_json(&$value)),*])
    };
}

pub trait ToJson {
    fn to_json(&self) -> Json;
}
impl ToJson for Json {
    fn to_json(&self) -> Json {
        self.clone()
    }
}
impl ToJson for bool {
    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }
}
impl ToJson for str {
    fn to_json(&self) -> Json {
        Json::Str(self.into())
    }
}
impl ToJson for String {
    fn to_json(&self) -> Json {
        Json::Str(self.clone())
    }
}
impl ToJson for f64 {
    fn to_json(&self) -> Json {
        Json::Float(*self)
    }
}
macro_rules! whole {
    ($($kind:ty),*) => {$(impl ToJson for $kind {
        fn to_json(&self) -> Json { i64::try_from(*self).map_or(Json::Float(*self as f64), Json::Int) }
    })*};
}
whole!(i32, i64, u16, u32, u64, usize);
impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}
impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Json {
        self.as_ref().map_or(Json::Null, ToJson::to_json)
    }
}
impl<T: ToJson> ToJson for [T] {
    fn to_json(&self) -> Json {
        Json::List(self.iter().map(ToJson::to_json).collect())
    }
}
impl<T: ToJson, const N: usize> ToJson for [T; N] {
    fn to_json(&self) -> Json {
        self[..].to_json()
    }
}
impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Json {
        self[..].to_json()
    }
}

pub trait JsonExt {
    /// The string at `key`, or "".
    fn s(&self, key: &str) -> &str;
    /// The integer at `key`; a bool or float is not one.
    fn int(&self, key: &str) -> Option<i64>;
    /// `row.get(key) is True`
    fn is_true(&self, key: &str) -> bool;
    /// The list at `key`, or nothing.
    fn list(&self, key: &str) -> &[Json];
    /// The value at `a.b.c`.
    fn at(&self, dotted: &str) -> Option<&Json>;
    fn has(&self, key: &str) -> bool;
    /// Dict rows, or nothing.
    fn rows(&self) -> &[(String, Json)];
    /// Set `key` in place, or append it, as in a Python dict.
    fn put(&mut self, key: &str, value: impl ToJson);
    fn take(&mut self, key: &str) -> Option<Json>;
    /// `{**self, **other}`
    fn with(self, other: &Json) -> Json;
    /// Python truthiness.
    fn truthy(&self) -> bool;
    fn number(&self) -> Option<f64>;
}
impl JsonExt for Json {
    fn s(&self, key: &str) -> &str {
        self.get(key).and_then(Json::as_str).unwrap_or_default()
    }
    fn int(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Json::Int(value)) => Some(*value),
            _ => None,
        }
    }
    fn is_true(&self, key: &str) -> bool {
        self.get(key) == Some(&Json::Bool(true))
    }
    fn list(&self, key: &str) -> &[Json] {
        match self.get(key) {
            Some(Json::List(rows)) => rows,
            _ => &[],
        }
    }
    fn at(&self, dotted: &str) -> Option<&Json> {
        dotted.split('.').try_fold(self, |node, key| node.get(key))
    }
    fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }
    fn rows(&self) -> &[(String, Json)] {
        match self {
            Json::Dict(rows) => rows,
            _ => &[],
        }
    }
    fn put(&mut self, key: &str, value: impl ToJson) {
        if let Json::Dict(rows) = self {
            let value = value.to_json();
            match rows.iter_mut().find(|row| row.0 == key) {
                Some(row) => row.1 = value,
                None => rows.push((key.into(), value)),
            }
        }
    }
    fn take(&mut self, key: &str) -> Option<Json> {
        match self {
            Json::Dict(rows) => {
                let at = rows.iter().position(|row| row.0 == key)?;
                Some(rows.remove(at).1)
            }
            _ => None,
        }
    }
    fn with(mut self, other: &Json) -> Json {
        for (key, value) in other.rows() {
            self.put(key, value);
        }
        self
    }
    fn truthy(&self) -> bool {
        match self {
            Json::Null => false,
            Json::Bool(value) => *value,
            Json::Int(value) => *value != 0,
            Json::Float(value) => *value != 0.0,
            Json::Str(value) => !value.is_empty(),
            Json::List(rows) => !rows.is_empty(),
            Json::Dict(rows) => !rows.is_empty(),
        }
    }
    fn number(&self) -> Option<f64> {
        match self {
            Json::Int(value) => Some(*value as f64),
            Json::Float(value) => Some(*value),
            _ => None,
        }
    }
}

pub fn from_toml(value: &toml::Value) -> Json {
    match value {
        toml::Value::String(text) => Json::Str(text.clone()),
        toml::Value::Integer(value) => Json::Int(*value),
        toml::Value::Float(value) => Json::Float(*value),
        toml::Value::Boolean(value) => Json::Bool(*value),
        toml::Value::Datetime(value) => Json::Str(value.to_string()),
        toml::Value::Array(rows) => Json::List(rows.iter().map(from_toml).collect()),
        toml::Value::Table(rows) => Json::Dict(
            rows.iter()
                .map(|(key, value)| (key.clone(), from_toml(value)))
                .collect(),
        ),
    }
}

/// A lock another thread's panic cannot poison for everyone.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|held| held.into_inner())
}

/// The merged sections a long-lived server keeps; the rest of mios.toml is megabytes it never reads.
const KEPT: [&str; 11] = [
    "agent_cli",
    "ai",
    "colors",
    "keybindings",
    "mcp",
    "network",
    "passport",
    "ports",
    "shared_login",
    "terminal",
    "workspace",
];
static CONFIG: Mutex<Option<Arc<Json>>> = Mutex::new(None);

/// Every layer that reads. A broken or refused layer counts as empty, as in Python: one typo in an overlay must not
/// stop the front door.
pub fn merged() -> Res<toml::Value> {
    if let Ok(data) = support::config() {
        return Ok(data);
    }
    let mut data = toml::Value::Table(toml::Table::new());
    for path in mios_resolver::layers::resolve_layer_paths(None) {
        if let Ok(layer) = mios_resolver::layers::merge_layer_files(&[path]) {
            mios_resolver::merge::deep_merge(&mut data, layer);
        }
    }
    mios_resolver::db_overlay::maybe_apply_db_overlay(&mut data, false);
    mios_resolver::ports::derive_ports(&mut data);
    Ok(data)
}

/// `mios_toml.load_merged()` limited to KEPT, cached until `clear_config()`.
/// Tables are in key order, not file order; lists keep their order.
pub fn config() -> Res<Arc<Json>> {
    let mut cache = lock(&CONFIG);
    if let Some(held) = &*cache {
        return Ok(held.clone());
    }
    let merged = merged()?;
    let held = Arc::new(Json::Dict(
        KEPT.iter()
            .filter_map(|name| Some((name.to_string(), from_toml(merged.get(name)?))))
            .collect(),
    ));
    *cache = Some(held.clone());
    Ok(held)
}
pub fn clear_config() {
    *lock(&CONFIG) = None;
}
/// `load_merged()[a][b]…`: the value, or an error naming the missing key.
pub fn need<'a>(table: &'a Json, dotted: &str) -> Res<&'a Json> {
    table
        .at(dotted)
        .ok_or_else(|| Fail::Other(format!("[{dotted}] is missing from mios.toml")))
}
/// [mcp.tmux.workspace] with the geometry of [terminal.desktop.layout.workspace] over it: what the relay core reads.
pub fn workspace_table(data: &Json) -> Res<Json> {
    let layout = need(data, "terminal.desktop.layout.workspace")?;
    Ok(need(data, "mcp.tmux.workspace")?.clone().with(layout))
}
/// `mios_toml.emit_exports()`: every MIOS_* name rendered from the SSOT.
pub fn exports() -> Res<BTreeMap<String, String>> {
    let merged = merged()?;
    let offset = mios_resolver::stack_offset_of(&merged);
    let mut map = mios_resolver::emit::build_exports_map(&merged, offset);
    mios_resolver::emit::resolve_cross_references(&mut map);
    Ok(map)
}
/// `mios_toml.colors(data)`
pub fn colors() -> Res<Json> {
    let palette = mios_resolver::palette::resolve(&merged()?);
    Ok(Json::Dict(
        palette
            .into_iter()
            .map(|(k, v)| (k, Json::Str(v)))
            .collect(),
    ))
}
/// Python's `_agent_cli_config()`: the [agent_cli] table once its rows hold.
pub fn agent_cli_config() -> Res<Json> {
    let data = config()?;
    let table = need(&data, "agent_cli")?;
    if !table.get("enabled").is_some_and(Json::truthy) {
        return fail("[agent_cli].enabled is false");
    }
    let mut seen = std::collections::BTreeSet::new();
    for row in table.list("tools") {
        if !matches(r"[a-z][a-z0-9-]*", row.s("name")) || !seen.insert(row.s("name")) {
            return fail("invalid or duplicate SSOT agent CLI name");
        }
    }
    for row in table.list("tools") {
        for key in ["launch_template", "status_template", "result_template"] {
            if row.get(key).is_some_and(Json::truthy) {
                super::trust::assert_safe_command_template(row.s(key))?;
            }
        }
        let bad = match row.get("env") {
            None => false,
            Some(Json::Dict(rows)) => rows
                .iter()
                .any(|(k, v)| !matches(r"[A-Z][A-Z0-9_]*", k) || v.as_str().is_none()),
            Some(_) => true,
        };
        if bad {
            return fail(format!(
                "[agent_cli].tools {}: env must map UPPER_CASE names to strings",
                row.s("name")
            ));
        }
    }
    Ok(table.clone())
}

static WITNESS: Mutex<Option<String>> = Mutex::new(None);
/// Python's `_VERIFIED_WORKSPACE`: "workspace_head" or "workspace_worker" once this stdio session proved it.
pub fn verified_workspace() -> Option<String> {
    lock(&WITNESS).clone()
}
pub fn set_verified_workspace(role: Option<String>) {
    *lock(&WITNESS) = role;
}

/// `re.fullmatch(pattern, text)`, compiled once per pattern.
pub fn matches(pattern: &'static str, text: &str) -> bool {
    static SEEN: OnceLock<Mutex<BTreeMap<&'static str, Option<Regex>>>> = OnceLock::new();
    let mut seen = lock(SEEN.get_or_init(Default::default));
    seen.entry(pattern)
        .or_insert_with(|| Regex::new(&format!(r"\A(?:{pattern})\z")).ok())
        .as_ref()
        .is_some_and(|re| re.is_match(text))
}
/// worker_launch ID, HEX and PANE.
pub fn is_id(text: &str) -> bool {
    matches(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}", text)
}
pub fn is_hex(text: &str) -> bool {
    matches(r"[0-9a-f]{64}", text)
}
pub fn is_pane(text: &str) -> bool {
    matches(r"%[0-9]+", text)
}

/// An environment value that is set and not empty.
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}
pub fn uid() -> u32 {
    // SAFETY: getuid cannot fail and has no preconditions.
    unsafe { libc::getuid() }
}
/// `Path.home()`
pub fn home() -> PathBuf {
    env("HOME").map_or_else(account_home, PathBuf::from)
}
/// This account's home in the user database, whatever HOME says.
pub fn account_home() -> PathBuf {
    support::run(
        &["getent", "passwd", &uid().to_string()],
        None,
        Some(Duration::from_secs(5)),
    )
    .ok()
    .and_then(|done| {
        let text = String::from_utf8(done.stdout).ok()?;
        text.trim_end().split(':').nth(5).map(PathBuf::from)
    })
    .unwrap_or_else(|| PathBuf::from("/"))
}
/// `shutil.which(name)`
pub fn which(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        return executable(Path::new(name)).then(|| name.into());
    }
    let path = env("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    path.split(':')
        .map(|dir| Path::new(dir).join(name))
        .find(|path| executable(path))
}
/// A file this process may run.
pub fn executable(path: &Path) -> bool {
    let Ok(text) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    // SAFETY: `text` is a valid C string for the whole call.
    path.is_file() && unsafe { libc::access(text.as_ptr(), libc::X_OK) == 0 }
}
/// `secrets.token_hex(bytes)`
pub fn token_hex(bytes: usize) -> Res<String> {
    let mut raw = vec![0; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}
/// `time.time()`
pub fn now() -> f64 {
    since_epoch().as_secs_f64()
}
/// `time.time_ns()`
pub fn now_ns() -> i64 {
    since_epoch().as_nanos() as i64
}
fn since_epoch() -> Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}
/// (state, parent pid, start time) from /proc/PID/stat, whoever owns it.
pub fn proc_stat(pid: i64) -> Res<(char, i64, u64)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let rest = text.rsplit_once(") ").ok_or("malformed process stat")?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let parsed = || {
        Some((
            fields.first()?.chars().next()?,
            fields.get(1)?.parse().ok()?,
            fields.get(19)?.parse().ok()?,
        ))
    };
    parsed().ok_or_else(|| "malformed process stat".into())
}
/// The process's start time, refused for another owner's process or a zombie.
pub fn own_proc_start(pid: i64) -> Res<u64> {
    if std::fs::metadata(format!("/proc/{pid}"))?.uid() != uid() {
        return fail("process ownership changed");
    }
    match proc_stat(pid)? {
        ('Z', _, _) => fail("process exited"),
        (_, _, start) => Ok(start),
    }
}

/// How another program starts this one: (`python`, `adapter`) of the relay's workspace request.
/// The relay runs `python adapter ARGS`, so env stands where the interpreter stood.
pub fn server_command() -> (String, String) {
    let named = std::env::args()
        .next()
        .filter(|name| name.starts_with('/') && name.ends_with("/mios-mcp-server"));
    (
        "/usr/bin/env".into(),
        named.unwrap_or_else(|| "/usr/libexec/mios/mios-mcp-server".into()),
    )
}

/// Probes inference and renders provider settings.
pub const AI_CONFIG: &str = "/usr/bin/mios-ai-config";
/// The native program beside this server, else the INSTALLED one.
pub fn native_helper(installed: &str) -> PathBuf {
    let name = installed.rsplit('/').next().unwrap_or(installed);
    let beside = Path::new(&server_command().1).with_file_name(name);
    if beside.is_file() {
        beside
    } else {
        installed.into()
    }
}

/// `subprocess.run(cmd, input=…, capture_output=True, timeout=…)` for a command with its own env or cwd.
/// Without `input`, stdin stays as the caller set it.
pub fn capture(mut cmd: Command, input: Option<&[u8]>, timeout: Duration) -> Res<Finished> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let feed = child.stdin.take().zip(input.map(<[u8]>::to_vec));
    let feed = feed.map(|(mut pipe, bytes)| {
        std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        })
    });
    // Readers report over a channel: a process the command left behind may hold the pipes open for good.
    fn drain(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            let _ = tx.send(bytes);
        });
        rx
    }
    let (stdout, stderr) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let end = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Fail::Timeout(format!("{name} timed out")));
        }
        std::thread::sleep(Duration::from_millis(3));
    };
    let rest = |rx: std::sync::mpsc::Receiver<Vec<u8>>| {
        rx.recv_timeout(end.saturating_duration_since(Instant::now()))
            .map_err(|_| Fail::Timeout(format!("{name} timed out")))
    };
    let (stdout, stderr) = (rest(stdout)?, rest(stderr)?);
    drop(feed);
    Ok(Finished {
        code: status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(0)),
        stdout,
        stderr,
        timed_out: false,
    })
}
/// Become CMD; returns only when that failed, with SIGPIPE ignored again. `exec` puts it back at its default first, and a
/// server or a launch that goes on afterwards must not die of a client that left.
pub fn replace(cmd: &mut Command) -> std::io::Error {
    let error = cmd.exec();
    // SAFETY: SIG_IGN is a valid disposition for this signal.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    error
}
pub fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
/// `subprocess.check_output(argv, text=True, stderr=DEVNULL, timeout=…)`
pub fn output(argv: &[&str], timeout: Duration) -> Res<String> {
    let mut cmd = Command::new(argv.first().ok_or("empty command")?);
    cmd.args(&argv[1..]);
    let done = capture(cmd, None, timeout)?;
    if done.code != 0 {
        return fail(format!("{} exited {}", argv[0], done.code));
    }
    Ok(text(&done.stdout))
}
/// One tmux command on SOCKET within three seconds: its output without the last newline.
pub fn tmux(socket: &str, args: &[&str]) -> Res<String> {
    let argv = [&["tmux", "-u", "-S", socket], args].concat();
    output(&argv, Duration::from_secs(3)).map(|out| out.trim_end_matches('\n').to_owned())
}
/// The same, when a failure is an answer too.
pub fn tmux_try(socket: &str, args: &[&str]) -> Res<Finished> {
    let mut cmd = Command::new("tmux");
    cmd.args(["-u", "-S", socket]).args(args);
    capture(cmd, None, Duration::from_secs(5))
}
/// `shlex.quote`
pub fn sh_quote(word: &str) -> String {
    if matches(r"[A-Za-z0-9_@%+=:,./-]+", word) {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', "'\"'\"'"))
    }
}
/// `shlex.join`
pub fn sh_join(words: &[&str]) -> String {
    words
        .iter()
        .map(|w| sh_quote(w))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Stands where a module is not ported yet.
#[allow(clippy::unimplemented)]
pub fn unported() -> ! {
    unimplemented!("this part of the front door is not ported yet")
}

/// The mios.toml of this checkout.
#[cfg(test)]
pub const VENDOR_TOML: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../usr/share/mios/mios.toml"
);
/// DOTTED in it.
#[cfg(test)]
pub fn vendor(dotted: &str) -> Json {
    let data: toml::Value = std::fs::read_to_string(VENDOR_TOML)
        .unwrap()
        .parse()
        .unwrap();
    need(&from_toml(&data), dotted).unwrap().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dicts_words_and_panes_read_like_the_python_ones() {
        let mut row = obj! { "b" => 1, "a" => arr!["x", 2.0], "n" => None::<i64> };
        row.put("b", true);
        row.put("c", "é");
        assert_eq!(
            row.dumps(false, true),
            r#"{"b": true, "a": ["x", 2.0], "n": null, "c": "\u00e9"}"#
        );
        assert_eq!(row.take("a").map(|v| v.truthy()), Some(true));
        assert!(row.is_true("b") && row.int("b").is_none());
        assert_eq!(row.with(&obj! { "n" => 3 }).int("n"), Some(3));
        assert_eq!(
            sh_join(&["a b", "it's", "", "x=1"]),
            r#"'a b' 'it'"'"'s' '' x=1"#
        );
        for (pane, want) in [("%12", true), ("%12\n", false), ("12", false)] {
            assert_eq!(is_pane(pane), want, "{pane:?}");
        }
    }

    #[test]
    fn a_command_that_holds_its_output_ends_at_the_timeout() {
        // The second leaves a process behind that keeps the pipe open.
        for (argv, ms) in [
            (&["sleep", "9"][..], 40),
            (&["sh", "-c", "sleep 5 & echo done"], 300),
        ] {
            let mut cmd = Command::new(argv[0]);
            cmd.args(&argv[1..]);
            let start = Instant::now();
            let end = capture(cmd, None, Duration::from_millis(ms));
            let timed_out = matches!(end, Err(Fail::Timeout(_)));
            assert!(timed_out && start.elapsed().as_secs() < 3, "{argv:?}");
        }
    }
}
