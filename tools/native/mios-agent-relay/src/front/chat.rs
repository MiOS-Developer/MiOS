// AI-hint: The mios command's chat: AI settings, per-terminal sessions, streaming answers with grouped thinking, and local tools.
// AI-related: usr/bin/mios
use super::common::*;
use crate::obj;
use mios_resolver::{db_overlay, emit, expand, layers, names, ports};
use mios_runtime::support::{self, Json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, IsTerminal, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{
            fs::{OpenOptionsExt, PermissionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const LIB: &str = "/usr/lib/mios";
const LIBEXEC: &str = "/usr/libexec/mios/tools";
/// The most one event, header block or error page may hold.
const HELD_MAX: usize = 64 << 20;
const TOO_LARGE: &str = "ValueError: the gateway's response is too large";
/// The most of a request one line of curl's settings holds; curl refuses a line over 10 MB.
const LINE_MAX: usize = 1 << 20;

/// The [ai] table and every export, with this process's MIOS_* inputs laid over them.
pub struct AiConfig {
    ai: Json,
    location: String,
    pub exports: BTreeMap<String, String>,
}

/// These layers merged. As in Python, one that is broken or that this account may not read
/// (a host's file of secrets is root's and the services') is left out, not an error.
fn usable_layers(mut paths: Vec<PathBuf>) -> Option<toml::Value> {
    if let Ok((merged, _)) = layers::merge_readable_layer_files(&paths) {
        return Some(merged);
    }
    paths.retain(|path| layers::merge_layer_files(&[path]).is_ok());
    layers::merge_layer_files(&paths).ok()
}

pub fn ai_configuration() -> Res<AiConfig> {
    let resolve = || {
        let mut merged = usable_layers(layers::resolve_layer_paths(None))?;
        db_overlay::maybe_apply_db_overlay(&mut merged, false);
        ports::derive_ports(&mut merged);
        names::overlay_inputs(&mut merged, |name| std::env::var(name).ok()).ok()?;
        let offset = mios_resolver::stack_offset_of(&merged);
        let mut exports = emit::build_exports_map(&merged, offset);
        emit::resolve_cross_references(&mut exports);
        let location = support::at(&merged, "identity.location").map(from_toml);
        Some(AiConfig {
            ai: merged.get("ai").map_or(Json::Null, from_toml),
            location: location
                .as_ref()
                .and_then(Json::as_str)
                .unwrap_or_default()
                .trim()
                .into(),
            exports,
        })
    };
    resolve().ok_or_else(|| "canonical AI configuration could not be resolved".into())
}

/// Where and how one chat asks.
struct Gateway {
    endpoint: String,
    port: Option<u16>,
    model: String,
    key: String,
    retries: u32,
    timeout: Duration,
    connect: Duration,
}

impl AiConfig {
    fn export(&self, name: &str) -> Option<&str> {
        self.exports.get(name).map(String::as_str)
    }

    /// VALUE with its ${MIOS_*} references filled in.
    fn expanded(&self, name: &str, value: Option<&str>) -> Res<String> {
        let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
            return fail(format!("{name} must be a nonempty string"));
        };
        let value = expand::expand(value, &self.exports).text;
        if value.contains("${") || value.chars().any(|c| c.is_ascii_control()) {
            return fail(format!(
                "{name} contains unresolved references or control characters"
            ));
        }
        Ok(value)
    }

    fn need_text(&self, key: &str) -> Res<()> {
        match self.ai.get(key) {
            Some(Json::Str(_)) => Ok(()),
            _ => fail(format!("ai.{key} must be a string")),
        }
    }

    fn gateway(&self) -> Res<Gateway> {
        let given = env("MIOS_AI_ENDPOINT");
        if given.is_none() {
            self.need_text("endpoint")?;
        }
        let endpoint = given.as_deref().or(self.export("MIOS_AI_ENDPOINT"));
        let endpoint = self.expanded("MIOS_AI_ENDPOINT", endpoint)?;
        let Some(port) = endpoint_port(&endpoint) else {
            return fail("MIOS_AI_ENDPOINT must be an absolute HTTP(S) base URL without credentials or query parameters");
        };
        let given = env("MIOS_AI_GATEWAY_MODEL").or_else(|| env("MIOS_AI_MODEL"));
        let (key, export) = match self.ai.get("agent_model") {
            None | Some(Json::Null) => ("model", "MIOS_AI_MODEL"),
            Some(Json::Str(text)) if text.is_empty() => ("model", "MIOS_AI_MODEL"),
            Some(_) => ("agent_model", "MIOS_AI_AGENT_MODEL"),
        };
        if given.is_none() {
            self.need_text(key)?;
        }
        let model = given.as_deref().or(self.export(export));
        let model = self.expanded("MIOS_AI_GATEWAY_MODEL", model)?;
        if model != model.trim() {
            return fail("MIOS_AI_GATEWAY_MODEL must not have surrounding whitespace");
        }
        Ok(Gateway {
            endpoint,
            port,
            model,
            key: self.key()?,
            retries: self.retries()?,
            timeout: self.seconds("timeout_s")?,
            connect: self.seconds("connect_timeout_s")?,
        })
    }

    fn key(&self) -> Res<String> {
        let mut key = env("MIOS_AI_KEY");
        if key.is_none() {
            if !matches!(self.ai.get("api_key"), None | Some(Json::Null)) {
                self.need_text("api_key")?;
            }
            key = ["MIOS_AI_API_KEY", "MIOS_AI_KEY"]
                .iter()
                .filter_map(|name| self.export(name))
                .find(|key| !key.is_empty())
                .map(str::to_owned);
        }
        let key = key
            .or_else(|| {
                ["/etc/mios/install.env", "/etc/mios/hermes/api.env"]
                    .iter()
                    .find_map(|path| key_in(&text(&fs::read(path).ok()?)))
            })
            .unwrap_or_else(|| "sk-noop".into());
        let key = self.expanded("MIOS_AI_KEY", Some(&key))?;
        if key.contains(char::is_whitespace) {
            return fail("MIOS_AI_KEY must not contain whitespace");
        }
        Ok(key)
    }

    /// `[ai.cli].KEY`, or its MIOS_AI_CLI_* override.
    fn limit(&self, key: &str) -> Res<Json> {
        let Some(table @ Json::Dict(_)) = self.ai.get("cli") else {
            return fail("ai.cli must declare the interactive request policy");
        };
        let name = format!("MIOS_AI_CLI_{}", key.to_uppercase());
        match std::env::var(&name).map(Json::Str) {
            Ok(Json::Str(value)) => self.expanded(&name, Some(&value)).map(Json::Str),
            _ => match table.get(key) {
                Some(Json::Str(value)) => self.expanded(&name, Some(value)).map(Json::Str),
                other => Ok(other.cloned().unwrap_or(Json::Null)),
            },
        }
    }

    fn retries(&self) -> Res<u32> {
        let count = match self.limit("max_retries")? {
            Json::Int(count) if count >= 0 => Some(u32::try_from(count).unwrap_or(u32::MAX)),
            Json::Str(count) if matches("[0-9]+", &count) => {
                Some(count.parse().unwrap_or(u32::MAX))
            }
            _ => None,
        };
        count.ok_or_else(|| "ai.cli.max_retries must be a non-negative integer".into())
    }

    fn seconds(&self, key: &str) -> Res<Duration> {
        let value = match self.limit(key)? {
            Json::Str(value) => value.trim().parse().ok(),
            value => value.number(),
        };
        value
            .filter(|value| value.is_finite() && *value > 0.0)
            // A socket refuses a zero timeout, and std a longer one than it can count.
            .map(|value| Duration::from_secs_f64(value.clamp(1e-3, 1e9)))
            .ok_or_else(|| format!("ai.cli.{key} must be finite positive seconds").into())
    }
}

/// The port of an absolute HTTP(S) base URL, or nothing when it is not one this client may use.
fn endpoint_port(url: &str) -> Option<Option<u16>> {
    let (scheme, rest) = url.split_once("://")?;
    let known = ["http", "https"]
        .iter()
        .any(|name| name.eq_ignore_ascii_case(scheme));
    if !known || url.contains(|c: char| c.is_whitespace() || "?#\\".contains(c)) {
        return None;
    }
    let host = rest.split('/').next()?;
    let (name, port) = match host.strip_prefix('[') {
        Some(inner) => {
            let (name, port) = inner.split_once(']')?;
            (
                name,
                port.strip_prefix(':').or(port.is_empty().then_some(""))?,
            )
        }
        None => host.split_once(':').unwrap_or((host, "")),
    };
    if name.is_empty() || host.contains('@') || !matches("[0-9]*", port) {
        return None;
    }
    if port.is_empty() {
        return Some(None);
    }
    port.parse().ok().filter(|port| *port > 0).map(Some)
}

/// The first gateway key an env file sets.
fn key_in(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        let known = ["API_SERVER_KEY", "MIOS_AI_KEY", "OPENAI_API_KEY"].contains(&name.trim_end());
        let value = value.trim_start();
        let value = value.strip_prefix('"').unwrap_or(value);
        let value = value.split('"').next()?.trim();
        (known && !value.is_empty()).then(|| value.to_owned())
    })
}

/// Set Hermes's web-tool endpoints from the SSOT, leaving what the caller set.
/// Only for the single-threaded moment before that program replaces this one.
pub fn configure_hermes_environment() {
    let wanted = ["SEARXNG_URL", "FIRECRAWL_API_URL", "MIOS_CRAWL_SERVICE_URL"];
    if wanted.iter().all(|name| env(name).is_some()) {
        return;
    }
    let Ok(config) = ai_configuration() else {
        return;
    };
    for (name, value) in wanted.iter().zip(hermes_urls(&config.exports)) {
        if env(name).is_none() && value.starts_with("http") && !value.ends_with(':') {
            std::env::set_var(name, value);
        }
    }
}

fn hermes_urls(exports: &BTreeMap<String, String>) -> [String; 3] {
    let export = |name| exports.get(name).map(|value| value.trim());
    let local = |port| match (export("MIOS_NETWORK_LOOPBACK"), export(port)) {
        (Some(host), Some(port)) if !host.is_empty() && !port.is_empty() => {
            format!("http://{host}:{port}")
        }
        _ => String::new(),
    };
    [
        export("MIOS_URLS_SEARXNG").unwrap_or_default().into(),
        local("MIOS_PORTS_FIRECRAWL"),
        local("MIOS_PORTS_CRAWL4AI"),
    ]
}

fn whole(value: Option<String>, default: i64) -> i64 {
    value
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(default)
}
/// The end of ROWS a session keeps and replays; a setting of 0 keeps them all.
fn recent(rows: &[Json]) -> &[Json] {
    let turns = usize::try_from(whole(env("MIOS_CLI_SESSION_TURNS"), 12)).unwrap_or(12);
    let keep = turns.saturating_mul(2);
    let cut = if keep == 0 {
        0
    } else {
        rows.len().saturating_sub(keep)
    };
    &rows[cut..]
}

fn state_dir() -> PathBuf {
    let base = env("XDG_STATE_HOME").map_or_else(|| home().join(".local/state"), PathBuf::from);
    let dir = base.join("mios/cli-sessions");
    if fs::create_dir_all(&dir).is_ok() {
        return dir;
    }
    let dir = PathBuf::from(format!("/tmp/mios-cli-{}", uid()));
    let _ = fs::create_dir_all(&dir);
    dir
}

/// Names this terminal, so every turn typed into it shares one session; a caller without
/// one is grouped by the session it names, else by its shell.
fn tty_token() -> String {
    let on = [
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
        std::io::stderr().is_terminal(),
    ];
    (0..3)
        .filter(|fd| on[*fd])
        .filter_map(|fd| fs::read_link(format!("/proc/self/fd/{fd}")).ok())
        .find(|path| path.exists())
        .map(|path| {
            let name = path.to_string_lossy().replace('/', "_");
            name.trim_matches('_').to_owned()
        })
        .or_else(|| env("MIOS_CLI_SESSION_ID").map(|id| format!("env_{id}")))
        .unwrap_or_else(|| format!("ppid_{}", std::os::unix::process::parent_id()))
}

fn session_path() -> PathBuf {
    let name: String = Sha256::digest(tty_token())[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    state_dir().join(format!("{name}.json"))
}

/// This terminal's conversation id, its recent turns and the last launched app. A gap
/// longer than the TTL starts a new conversation, and a negative TTL always does.
pub fn load_session() -> Json {
    load_from(&session_path(), whole(env("MIOS_CLI_SESSION_TTL"), 1800))
}
fn load_from(path: &Path, ttl: i64) -> Json {
    let held = fs::read_to_string(path)
        .ok()
        .and_then(|text| Json::parse(&text).ok())
        .unwrap_or(Json::Null);
    let last = held.get("updated").and_then(Json::number).unwrap_or(0.0);
    let fresh = now() - last <= ttl as f64;
    let mut session = if fresh && held.get("id").is_some_and(Json::truthy) {
        held
    } else {
        let id = token_hex(8).unwrap_or_else(|_| format!("{:016x}", now_ns()));
        obj! { "id" => format!("mios-cli-{id}"), "history" => Json::List(vec![]), "last_app" => Json::Null }
    };
    if !matches!(session.get("history"), Some(Json::List(_))) {
        session.put("history", Json::List(vec![]));
    }
    session
}

pub fn save_session(session: Json) {
    save_to(&session_path(), session);
}
fn save_to(path: &Path, mut session: Json) {
    session.put("updated", now());
    let kept = recent(session.list("history")).to_vec();
    if session.has("history") {
        session.put("history", kept);
    }
    let beside = path.with_extension("tmp");
    let write = || -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&beside)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(session.dumps(false, true).as_bytes())?;
        fs::rename(&beside, path)
    };
    // A chat goes on without its memory.
    let _ = write();
}

/// Every prompt layer present, the most specific last.
fn system_prompt() -> String {
    let share = env("MIOS_SHARE_DIR").unwrap_or_else(|| "/usr/share/mios".into());
    let layers = [
        Some(Path::new(&share).join("ai/system.md")),
        Some("/etc/mios/ai/system-prompt.md".into()),
        Some(home().join(".config/mios/system-prompt.md")),
        env("MIOS_AI_SYSTEM_PROMPT").map(PathBuf::from),
    ];
    let texts: Vec<String> = layers
        .iter()
        .flatten()
        .filter_map(|path| fs::read_to_string(path).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .collect();
    if texts.is_empty() {
        return "You are the MiOS local agent.".into();
    }
    texts.join("\n\n---\n\n")
}

fn load_tools(dir: &Path) -> Vec<Json> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.ends_with(".json") && !name.starts_with('.')
        })
        .collect();
    paths.sort();
    let read = |path: &PathBuf| Json::parse(&fs::read_to_string(path)?);
    paths
        .iter()
        .filter_map(|path| {
            read(path)
                .map_err(|e| {
                    tell(&format!(
                        "[mios] WARN: skipping malformed tool {}: {e}",
                        path.display()
                    ))
                })
                .ok()
        })
        .collect()
}

/// The JSON text a tool reads for the arguments the model wrote.
fn tool_input(given: &str) -> String {
    match given {
        "" => "{}".into(),
        _ => match Json::parse(given) {
            // A longer integer than Json holds would round, so the model's own text goes.
            Ok(_) if matches("(?s).*[0-9]{19}.*", given) => given.trim().into(),
            Ok(args) => args.dumps(false, true),
            Err(_) => obj! { "_raw" => given }.dumps(false, true),
        },
    }
}

/// Run one local tool; what it printed, or a JSON object saying why there is no result.
fn dispatch_tool(dir: &Path, name: &str, input: &str) -> Res<String> {
    let exe = dir.join(name);
    // The model wrote NAME: it picks a tool here, never a path elsewhere.
    if name.contains('/') || !executable(&exe) {
        return Ok(obj! {
            "error" => format!("tool '{name}' not implemented at {}", exe.display()),
            "hint" => format!("create /usr/libexec/mios/tools/{name} (chmod +x)"),
        }
        .dumps(false, true));
    }
    let done = match capture(
        Command::new(exe),
        Some(input.as_bytes()),
        Duration::from_secs(120),
    ) {
        Err(Fail::Timeout(_)) => {
            let error = format!("tool '{name}' timed out after 120s");
            return Ok(obj! { "error" => error }.dumps(false, true));
        }
        done => done?,
    };
    let end = |bytes: &[u8]| -> String {
        let all = text(bytes);
        let all = all.trim();
        let skip = all.chars().count().saturating_sub(2000);
        all.chars().skip(skip).collect()
    };
    if done.code != 0 {
        return Ok(obj! {
            "error" => format!("tool '{name}' exited {}", done.code),
            "stderr" => end(&done.stderr),
            "stdout" => end(&done.stdout),
        }
        .dumps(false, true));
    }
    if done.stdout.is_empty() {
        return Ok(obj! { "ok" => true }.dumps(false, true));
    }
    Ok(text(&done.stdout))
}

/// The thinking of many models at once, readable in one terminal.
///
/// One model's thinking prints live. The others wait and print whole, each under its own
/// heading, when they finish or when the live one does; nothing is dropped and the pieces
/// of one model keep their order. agent-pipe tags every piece with mios_participant.id.
struct ThinkingView<'a> {
    out: &'a mut dyn Write,
    live: Option<String>,
    shown: Option<String>,
    open: bool,
    waiting: Vec<(Option<String>, String)>,
    headings: BTreeMap<String, String>,
}

impl<'a> ThinkingView<'a> {
    fn new(out: &'a mut dyn Write) -> Self {
        ThinkingView {
            out,
            live: None,
            shown: None,
            open: false,
            waiting: vec![],
            headings: BTreeMap::new(),
        }
    }

    fn take(&mut self, who: &Json, mut text: &str) {
        let id = who.get("id").and_then(Json::as_str).map(str::to_owned);
        if !text.is_empty() {
            if let Some(id) = &id {
                // agent-pipe's own short heading: this view shows one fuller heading per block.
                let found = text
                    .trim_start()
                    .strip_prefix('[')
                    .and_then(|rest| rest.split_once(']'))
                    .filter(|(name, _)| !name.contains('\n'));
                if let Some((_, rest)) = found {
                    text = rest.strip_prefix(' ').unwrap_or(rest);
                }
                self.headings.entry(id.clone()).or_insert_with(|| {
                    let agent = who.s("agent");
                    let agent = agent.strip_prefix("node:").unwrap_or(agent);
                    let mut parts = vec![];
                    for part in [who.s("processor"), who.s("machine"), agent, who.s("model")] {
                        if !part.is_empty() && !parts.contains(&part) {
                            parts.push(part);
                        }
                    }
                    if parts.is_empty() {
                        parts.push(found.map_or(id, |(name, _)| name));
                    }
                    parts.join(" · ")
                });
            }
            if self.live.is_none() {
                self.live = id.clone();
            }
            if id == self.live {
                self.write(id.clone(), text);
            } else {
                match self.waiting.iter_mut().find(|row| row.0 == id) {
                    Some(row) => row.1.push_str(text),
                    None => self.waiting.push((id.clone(), text.into())),
                }
            }
        }
        if id.is_some() && ["done", "error"].contains(&who.s("kind")) {
            if id == self.live {
                self.live = None;
                self.promote();
            } else if let Some(at) = self.waiting.iter().position(|row| row.0 == id) {
                self.block(at);
            }
        }
    }

    fn write(&mut self, id: Option<String>, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut line = String::new();
        if !self.open {
            line.push_str("\x1b[2m\u{1f4ad} ");
            self.open = true;
        }
        if let Some(id) = id.as_ref().filter(|_| id != self.shown) {
            let heading = self.headings.get(id).unwrap_or(id);
            line.push_str(&format!("\n[{heading}] "));
        }
        self.shown = id;
        line.push_str(text);
        self.print(&line);
    }

    fn print(&mut self, line: &str) {
        let _ = self.out.write_all(line.as_bytes());
        let _ = self.out.flush();
    }

    fn block(&mut self, at: usize) {
        let (id, text) = self.waiting.remove(at);
        self.write(id, &text);
    }

    /// The longest waiting one becomes live, the earliest of equals.
    fn promote(&mut self) {
        let sizes = self.waiting.iter().map(|row| row.1.chars().count());
        if let Some((at, _)) = sizes.enumerate().max_by_key(|(at, size)| (*size, !at)) {
            self.live = self.waiting[at].0.clone();
            self.block(at);
        }
    }

    /// The answer speaks: close the thinking line; waiting blocks stay for later.
    fn pause(&mut self) {
        if self.open {
            self.print("\x1b[0m\n");
        }
        self.open = false;
        self.shown = None;
    }

    fn close(&mut self) {
        while !self.waiting.is_empty() {
            self.block(0);
        }
        self.pause();
    }
}

/// One curl transfer: its response arrives on a socket, whose reads a signal ends.
struct Transfer<'a> {
    child: Child,
    pipe: UnixStream,
    held: Vec<u8>,
    /// The longest silence allowed.
    quiet: Duration,
    stop: &'a AtomicBool,
}
impl Drop for Transfer<'_> {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Transfer<'_> {
    /// More bytes into `held`; false at the end of a whole response.
    fn more(&mut self) -> Res<bool> {
        let mut bytes = [0; 16384];
        let start = Instant::now();
        loop {
            let left = self.quiet.saturating_sub(start.elapsed());
            if left.is_zero() {
                return Err(Fail::Timeout("timed out".into()));
            }
            // A signal that lands just before the read does not end it, so look again each second.
            let nap = left.clamp(Duration::from_millis(1), Duration::from_secs(1));
            self.pipe.set_read_timeout(Some(nap))?;
            let read = self.pipe.read(&mut bytes);
            if self.stop.load(Ordering::Relaxed) {
                return fail("KeyboardInterrupt");
            }
            match read {
                Ok(0) => {
                    return match self.child.wait()?.code() {
                        Some(0) => Ok(false),
                        Some(28) => Err(Fail::Timeout("timed out".into())),
                        _ => fail("connection lost"),
                    }
                }
                Ok(size) => {
                    self.held.extend_from_slice(&bytes[..size]);
                    if self.held.len() > HELD_MAX {
                        return fail(TOO_LARGE);
                    }
                    return Ok(true);
                }
                Err(e) if [ErrorKind::Interrupted, ErrorKind::WouldBlock].contains(&e.kind()) => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// The next line without its end; an unfinished last line is not one.
    fn line(&mut self) -> Res<Option<String>> {
        let mut seen = 0;
        loop {
            if let Some(at) = self.held[seen..].iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.held.drain(..=seen + at).collect();
                return Ok(Some(text(&line).trim_end_matches(['\r', '\n']).into()));
            }
            seen = self.held.len();
            if !self.more()? {
                return Ok(None);
            }
        }
    }

    /// The final response's status and headers, past interim responses and redirects.
    fn head(&mut self) -> Res<(u16, BTreeMap<String, String>)> {
        loop {
            let first = self.line()?.unwrap_or_default();
            let status = first.split(' ').nth(1).and_then(|code| code.parse().ok());
            let status = status.ok_or("connection lost")?;
            let mut headers = BTreeMap::new();
            loop {
                let line = self.line()?.ok_or("connection lost")?;
                if line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
                }
            }
            if status >= 200 && !(300..400).contains(&status) {
                return Ok((status, headers));
            }
            if status >= 300 && !headers.contains_key("location") {
                return Ok((status, headers));
            }
        }
    }

    /// The data of the next server-sent event.
    fn event(&mut self) -> Res<Option<String>> {
        let mut data: Vec<String> = vec![];
        let mut size = 0;
        while let Some(line) = self.line()? {
            if line.is_empty() && !data.is_empty() {
                return Ok(Some(data.join("\n")));
            }
            if let Some(value) = line.strip_prefix("data:") {
                size += value.len();
                if size > HELD_MAX {
                    return fail(TOO_LARGE);
                }
                data.push(value.strip_prefix(' ').unwrap_or(value).into());
            }
        }
        Ok(None)
    }
}

impl Gateway {
    /// curl holds one request. Its settings, with the key and the prompt, go through stdin,
    /// so neither reaches the process list or a file.
    fn send<'a>(&self, body: &str, stop: &'a AtomicBool) -> Res<Transfer<'a>> {
        let quoted = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
        let mut settings = format!(
            "url = \"{}/chat/completions\"\nheader = \"Authorization: Bearer {}\"\n\
             header = \"Content-Type: application/json\"\nheader = \"Accept: application/json\"\n\
             header = \"x-mios-reasoning-ok: true\"\nheader = \"Expect:\"\n",
            quoted(self.endpoint.strip_suffix('/').unwrap_or(&self.endpoint)),
            quoted(&self.key),
        );
        for piece in pieces(body) {
            settings.push_str(&format!("json = \"{}\"\n", quoted(&piece)));
        }
        let (pipe, theirs) = UnixStream::pair()?;
        let mut curl = Command::new("curl");
        if let Some(proxy) = capital_proxy(env) {
            curl.env("http_proxy", proxy);
        }
        let parent = std::process::id();
        // SAFETY: prctl and getppid are async-signal-safe and touch no memory of ours.
        unsafe {
            // However this program ends, the gateway sees it hang up and stops working.
            curl.pre_exec(move || {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                if libc::getppid() as u32 != parent {
                    return Err(ErrorKind::BrokenPipe.into());
                }
                Ok(())
            });
        }
        let mut child = curl
            .args([
                "-q",
                "-sNig",
                "-L",
                "--http1.1",
                "--suppress-connect-headers",
            ])
            .args(["--max-redirs", "20", "--connect-timeout"])
            .arg(format!("{:.3}", self.connect.as_secs_f64()))
            .args(["-K", "-"])
            .stdin(Stdio::piped())
            .stdout(OwnedFd::from(theirs))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| Fail::Other(format!("OSError: curl: {e}")))?;
        let feed = child.stdin.take();
        let transfer = Transfer {
            child,
            pipe,
            held: vec![],
            quiet: self.timeout + self.connect,
            stop,
        };
        if let Some(mut feed) = feed {
            // A curl that died early shows in its exit code.
            let _ = feed.write_all(settings.as_bytes());
        }
        Ok(transfer)
    }

    /// The answer to BODY once its stream begins, asked again only as [ai.cli].max_retries allows.
    fn ask<'a>(&self, body: &str, stop: &'a AtomicBool) -> Res<Transfer<'a>> {
        let mut tried = 0;
        loop {
            let mut transfer = self.send(body, stop)?;
            let (error, again, wait) = match transfer.head() {
                Ok((200..=299, _)) => {
                    transfer.quiet = self.timeout;
                    return Ok(transfer);
                }
                Ok((status, headers)) => {
                    // A page cut short still says something.
                    while transfer.more().unwrap_or(false) {}
                    let again = match headers.get("x-should-retry").map(String::as_str) {
                        Some("true") => true,
                        Some("false") => false,
                        _ => matches!(status, 408 | 409 | 429 | 500..),
                    };
                    let after = |name, unit: f64| {
                        let value: f64 = headers.get(name)?.parse().ok()?;
                        Some(value / unit)
                    };
                    let wait = after("retry-after-ms", 1e3).or(after("retry-after", 1.0));
                    (status_error(status, &transfer.held), again, wait)
                }
                Err(Fail::Timeout(_)) => ("APITimeoutError: Request timed out.".into(), true, None),
                Err(_) => ("APIConnectionError: Connection error.".into(), true, None),
            };
            drop(transfer);
            if !again || tried == self.retries || stop.load(Ordering::Relaxed) {
                return Err(Fail::Other(error));
            }
            let wait = wait
                .filter(|wait| *wait > 0.0 && *wait <= 60.0)
                .unwrap_or_else(|| (0.5 * 2f64.powi(tried.min(9) as i32)).min(8.0));
            tried += 1;
            // Nobody writes here: the read ends with the time or a signal.
            let (mut idle, _open) = UnixStream::pair()?;
            idle.set_read_timeout(Some(Duration::from_secs_f64(wait.max(1e-3))))?;
            let _ = idle.read(&mut [0]);
            if stop.load(Ordering::Relaxed) {
                return fail("KeyboardInterrupt");
            }
        }
    }
}

/// HTTP_PROXY, when only that spelling is set: Python's client took both, curl does not.
fn capital_proxy(given: impl Fn(&str) -> Option<String>) -> Option<String> {
    given("HTTP_PROXY").filter(|_| given("http_proxy").is_none())
}

/// The JSON text BODY in the pieces curl joins again. One that began with @ would name a
/// file to curl, so each @ goes as its escape.
fn pieces(body: &str) -> Vec<String> {
    let body = body.replace('@', "\\u0040");
    let mut pieces = vec![];
    let mut rest = body.as_str();
    while !rest.is_empty() {
        let mut end = rest.len().min(LINE_MAX);
        while !rest.is_char_boundary(end) {
            end += 1;
        }
        let (piece, after) = rest.split_at(end);
        pieces.push(piece.to_owned());
        rest = after;
    }
    pieces
}

fn status_error(status: u16, page: &[u8]) -> String {
    let kind = match status {
        400 => "BadRequestError",
        401 => "AuthenticationError",
        403 => "PermissionDeniedError",
        404 => "NotFoundError",
        409 => "ConflictError",
        422 => "UnprocessableEntityError",
        429 => "RateLimitError",
        500.. => "InternalServerError",
        _ => "APIStatusError",
    };
    let page = text(page);
    match (Json::parse(&page), page.trim()) {
        (Ok(body), _) => format!(
            "{kind}: Error code: {status} - {}",
            body.dumps(false, false)
        ),
        (_, "") => format!("{kind}: Error code: {status}"),
        (_, page) => format!("{kind}: {page}"),
    }
}

/// Add one streamed DELTA to the message so far: text grows, and list entries meet by their index.
fn accumulate(message: &mut Json, delta: &Json) {
    for (key, new) in delta.rows() {
        let whole = ["role", "id", "type", "index"].contains(&key.as_str());
        let Json::Dict(rows) = &mut *message else {
            return;
        };
        let Some((_, held)) = rows.iter_mut().find(|row| row.0 == *key) else {
            // A first list still goes entry by entry: one piece may bring several of one index.
            if let Json::List(entries) = new {
                let mut list = Json::List(vec![]);
                add_entries(&mut list, entries);
                rows.push((key.clone(), list));
            } else {
                rows.push((key.clone(), new.clone()));
            }
            continue;
        };
        match (&mut *held, new) {
            (_, Json::Null) => {}
            (Json::Str(held), Json::Str(new)) if !whole => held.push_str(new),
            (Json::Dict(_), Json::Dict(_)) => accumulate(held, new),
            (Json::List(_), Json::List(entries)) => add_entries(held, entries),
            _ => *held = new.clone(),
        }
    }
}
fn add_entries(list: &mut Json, entries: &[Json]) {
    let Json::List(rows) = list else { return };
    for entry in entries {
        let index = entry.int("index");
        let held = rows
            .iter_mut()
            .find(|row| index.is_some() && row.int("index") == index);
        match held {
            Some(row) => accumulate(row, entry),
            None => rows.push(entry.clone()),
        }
    }
}

fn print(out: &mut dyn Write, text: &str) -> Res<()> {
    let done = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    done.map_err(|error| match error.kind() {
        ErrorKind::BrokenPipe => "BrokenPipeError: [Errno 32] Broken pipe".into(),
        _ => Fail::Other(format!("OSError: {error}")),
    })
}
/// A line for the person; whoever closed stderr does without it.
fn tell(line: &str) {
    let _ = writeln!(std::io::stderr(), "{line}");
}

/// One turn's whole message and why it ended; its text goes to OUT and ANSWER as it comes.
fn read_turn(
    transfer: &mut Transfer,
    view: &mut ThinkingView,
    out: &mut dyn Write,
    answer: &mut String,
) -> Res<(Json, Json)> {
    let mut message = Json::Dict(vec![]);
    let mut reason = None;
    loop {
        let data = match transfer.event() {
            Ok(Some(data)) if !data.starts_with("[DONE]") => data,
            Ok(_) => break,
            Err(Fail::Timeout(_)) => return fail("ReadTimeout: timed out"),
            Err(Fail::Other(text)) if text == "connection lost" => return fail(
                "RemoteProtocolError: peer closed connection without sending complete message body (incomplete chunked read)",
            ),
            Err(error) => return Err(error),
        };
        let chunk = Json::parse(&data).map_err(|e| Fail::Other(format!("JSONDecodeError: {e}")))?;
        if let Some(error) = chunk.get("error").filter(|error| error.truthy()) {
            let said = match error.s("message") {
                "" => "An error occurred during streaming",
                said => said,
            };
            return fail(format!("APIError: {said}"));
        }
        let choice = chunk.list("choices").first().unwrap_or(&Json::Null);
        let delta = choice.get("delta").unwrap_or(&Json::Null);
        let thought = [delta.s("reasoning_content"), delta.s("reasoning")];
        let thought = thought.iter().find(|text| !text.is_empty());
        let who = chunk.get("mios_participant").unwrap_or(&Json::Null);
        view.take(who, thought.unwrap_or(&""));
        if choice == &Json::Null {
            continue;
        }
        if let Some(Json::Str(text)) = delta.get("content") {
            view.pause();
            print(out, text)?;
            answer.push_str(text);
        }
        accumulate(&mut message, delta);
        match choice.get("finish_reason") {
            None | Some(Json::Null) if reason.is_some() => {}
            ended => reason = Some(ended.cloned().unwrap_or(Json::Null)),
        }
    }
    let reason =
        reason.ok_or("RuntimeError: Gateway stream ended without a final assistant response")?;
    Ok((message, reason))
}

/// Answer MSGS on OUT, running the tools the model calls, until it ends its answer; what it said.
fn chat_streaming(
    gateway: &Gateway,
    request: &Json,
    mut msgs: Vec<Json>,
    tool_dir: &Path,
    stop: &AtomicBool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Res<String> {
    let mut answer = String::new();
    loop {
        let mut body = obj! { "model" => gateway.model, "messages" => msgs, "stream" => true };
        body = body.with(request);
        let mut transfer = gateway.ask(&body.compact(false, true), stop)?;
        let mut view = ThinkingView::new(err);
        let (mut message, reason) = read_turn(&mut transfer, &mut view, out, &mut answer)?;
        drop(transfer);
        match reason.as_str() {
            Some("length") => return fail("LengthFinishReasonError: Could not parse response content as the length limit was reached"),
            Some("content_filter") => return fail("ContentFilterFinishReasonError: Could not parse response content as the request was rejected by the content filter"),
            _ => view.close(),
        }
        let calls = message.list("tool_calls").to_vec();
        if calls.is_empty() {
            if reason.as_str() != Some("stop") || message.s("content").trim().is_empty() {
                let reason = reason
                    .as_str()
                    .map_or("None".into(), |reason| format!("'{reason}'"));
                return fail(format!("RuntimeError: Gateway stream ended without a completed assistant answer (finish_reason={reason})"));
            }
            print(out, "\n")?;
            return Ok(answer);
        }
        if reason.as_str() != Some("tool_calls") {
            return fail("RuntimeError: Gateway stream ended with incomplete tool calls");
        }
        let sent = calls.iter().map(|call| {
            let mut call = call.clone();
            call.take("index");
            call
        });
        message.put("tool_calls", sent.collect::<Vec<_>>());
        if let Json::Dict(rows) = &mut message {
            rows.retain(|row| row.1 != Json::Null);
        }
        msgs.push(message);
        for call in &calls {
            let (name, given) = match call.get("function") {
                Some(function) => (function.s("name"), function.s("arguments")),
                None => ("", ""),
            };
            let input = tool_input(given);
            print(out, &format!("\n[tool] {name}({input})\n"))?;
            let result = dispatch_tool(tool_dir, name, &input)?;
            if stop.load(Ordering::Relaxed) {
                return fail("KeyboardInterrupt");
            }
            msgs.push(
                obj! { "role" => "tool", "tool_call_id" => call.s("id"), "content" => result },
            );
        }
    }
}

/// What the gateway may fill into its prompts about this terminal.
fn client_variables(location: &str) -> Json {
    let mut vars = obj! { "SURFACE" => "mios-cli" };
    if let Ok(dir) = std::env::current_dir() {
        vars.put("CWD", dir.to_string_lossy().as_ref());
    }
    let line = |path: &str| fs::read_to_string(path).map(|text| text.trim().to_owned());
    if let Ok(host) = line("/proc/sys/kernel/hostname") {
        vars.put("HOST", host);
    }
    if let Ok(release) = line("/proc/sys/kernel/osrelease") {
        vars.put("OS", format!("Linux {release}"));
    }
    let mut clock = Command::new("date");
    clock.env("LC_ALL", "C").arg("+%Y-%m-%d%n%H:%M%n%A%n%Z");
    let clock = capture(clock, None, Duration::from_secs(5)).map(|done| text(&done.stdout));
    let clock = clock.unwrap_or_default();
    let mut clock = clock.lines();
    for name in ["CURRENT_DATE", "CURRENT_TIME", "CURRENT_WEEKDAY"] {
        if let Some(value) = clock.next() {
            vars.put(name, value);
        }
    }
    let zone = env("TZ")
        .map(|zone| zone.trim().to_owned())
        .filter(|zone| !zone.is_empty())
        .or_else(|| line("/etc/timezone").ok().filter(|zone| !zone.is_empty()))
        .or_else(|| {
            let path = fs::canonicalize("/etc/localtime").ok()?;
            let (_, zone) = path.to_str()?.split_once("/zoneinfo/")?;
            Some(zone.to_owned())
        })
        .or_else(|| clock.next().map(str::to_owned));
    if let Some(zone) = zone {
        vars.put("CURRENT_TIMEZONE", zone);
    }
    let named = env("MIOS_USER_LOCATION")
        .or_else(|| env("USER_LOCATION"))
        .map(|place| place.trim().to_owned())
        .filter(|place| !place.is_empty());
    let place = named.as_deref().unwrap_or(location);
    if !place.is_empty() {
        vars.put("USER_LOCATION", place);
    }
    vars
}

/// One prompt to the gateway, streamed to the terminal; the exit status. ARGS is the whole argv, as in Python's main.
/// `--tools` launch requests ("open APP") are answered in verbs.rs before this.
pub fn chat_main(args: &[String]) -> i32 {
    let mut words = args.get(1..).unwrap_or_default();
    let mut use_tools = false;
    let mut schema = None;
    match words.first().map(String::as_str) {
        Some("--no-tools" | "--thin") => words = &words[1..],
        Some("--tools") => {
            use_tools = true;
            words = &words[1..];
        }
        Some("--json") => {
            if words.len() < 3 {
                tell("mios --json requires <schema-name> <prompt>");
                return 2;
            }
            let path = format!("{LIB}/schemas/{}.schema.json", words[1]);
            schema = fs::read_to_string(&path)
                .ok()
                .and_then(|text| Json::parse(&text).ok())
                .filter(Json::truthy);
            if schema.is_none() {
                tell(&format!("mios: schema '{}' not found at {path}", words[1]));
                return 2;
            }
            words = &words[2..];
        }
        _ => {}
    }
    let prompt = words.join(" ");
    let prompt = prompt.trim();
    if prompt.is_empty() {
        tell("mios: empty prompt");
        return 2;
    }

    let mut session = load_session();
    let resolved = ai_configuration().and_then(|config| Ok((config.gateway()?, config)));
    let (gateway, config) = match resolved {
        Ok(resolved) => resolved,
        Err(error) => {
            tell(&format!("mios: invalid AI configuration: {error}"));
            return 2;
        }
    };

    let ours = config.export("MIOS_PORTS_AGENT_PIPE").map(str::trim);
    // The orchestrator brings its own system prompt.
    let is_orchestrator = gateway.endpoint.contains("/agent-pipe")
        || gateway
            .port
            .is_some_and(|port| ours == Some(port.to_string().as_str()));
    let mut msgs = vec![];
    if !is_orchestrator {
        msgs.push(obj! { "role" => "system", "content" => system_prompt() });
    }
    let turn = |role: &str, content: &str| obj! { "role" => role, "content" => content };
    if schema.is_none() {
        for row in recent(session.list("history")) {
            if ["user", "assistant"].contains(&row.s("role")) && !row.s("content").is_empty() {
                msgs.push(turn(row.s("role"), row.s("content")));
            }
        }
    }
    msgs.push(turn("user", prompt));

    let id = session.get("id").cloned().unwrap_or(Json::Null);
    let mut request = obj! {};
    if use_tools {
        let tools = load_tools(&Path::new(LIB).join("tools/chat-completions-api"));
        if !tools.is_empty() {
            request = obj! { "tools" => tools, "tool_choice" => "auto" };
        }
    }
    request.put("user", &id);
    if let Some(schema) = &schema {
        request.put("response_format", schema_format(schema));
    }
    let variables = client_variables(&config.location);
    let metadata = obj! { "chat_id" => id, "session_id" => id, "variables" => variables };
    request.put("metadata", metadata);

    let stop = Arc::new(AtomicBool::new(false));
    // The first Ctrl-C ends the answer, a second one the program.
    let sigint = signal_hook::consts::SIGINT;
    if !ignored(sigint) {
        let _ = signal_hook::flag::register_conditional_default(sigint, stop.clone());
        let _ = signal_hook::flag::register(sigint, stop.clone());
    }
    let answered = chat_streaming(
        &gateway,
        &request,
        msgs,
        Path::new(LIBEXEC),
        &stop,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    match answered {
        Ok(answer) => {
            if schema.is_none() {
                let mut history = session.list("history").to_vec();
                history.push(turn("user", prompt));
                let answer: String = answer.trim().chars().take(4000).collect();
                if !answer.is_empty() {
                    history.push(turn("assistant", &answer));
                }
                session.put("history", history);
            }
            save_session(session);
            0
        }
        Err(_) if stop.load(Ordering::Relaxed) => {
            tell("\nmios: interrupted");
            130
        }
        Err(error) => {
            tell(&format!(
                "\nmios: {error}\n  endpoint: {}\n  model: {}",
                gateway.endpoint, gateway.model
            ));
            1
        }
    }
}

/// Whether this process was started with SIGNAL ignored, as a shell starts a background job.
fn ignored(signal: i32) -> bool {
    let mut held = std::mem::MaybeUninit::<libc::sigaction>::zeroed();
    // SAFETY: a null new action only reads the old one into `held`, which all zeroes already makes valid.
    unsafe {
        libc::sigaction(signal, std::ptr::null(), held.as_mut_ptr());
        held.assume_init().sa_sigaction == libc::SIG_IGN
    }
}

fn schema_format(schema: &Json) -> Json {
    let id = schema.get("$id").and_then(Json::as_str);
    let name = id.unwrap_or("mios_structured_output");
    let name = name.rsplit('/').next().unwrap_or(name);
    obj! {
        "type" => "json_schema",
        "json_schema" => obj! {
            "name" => name.replace(".schema.json", ""),
            "schema" => schema,
            "strict" => true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufRead, net::TcpListener, thread::JoinHandle};

    fn chunk(delta: Json, reason: Option<&str>, who: Json) -> String {
        let choice = obj! { "index" => 0, "delta" => delta, "finish_reason" => reason };
        let mut chunk = obj! { "choices" => [choice] };
        if who != Json::Null {
            chunk.put("mios_participant", who);
        }
        format!("data: {}\n\n", chunk.dumps(false, true))
    }
    fn says(content: &str) -> String {
        chunk(
            obj! { "role" => "assistant", "content" => content },
            None,
            Json::Null,
        )
    }
    fn ends(reason: &str) -> String {
        chunk(obj! {}, Some(reason), Json::Null) + "data: [DONE]\n\n"
    }
    fn page(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
    }
    fn ok(body: String) -> String {
        page("200 OK", &body)
    }

    /// A gateway that gives each connection the next of REPLIES, then the request bodies it saw.
    fn serve(replies: Vec<String>) -> (Gateway, JoinHandle<Vec<Json>>) {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let seen = std::thread::spawn(move || {
            let one = |reply: String| {
                let (link, _) = server.accept().unwrap();
                let mut from = std::io::BufReader::new(&link);
                let (mut head, mut size) = (String::new(), 0);
                while !head.ends_with("\r\n\r\n") {
                    let at = head.len();
                    from.read_line(&mut head).unwrap();
                    let line = head[at..].to_ascii_lowercase();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        size = value.trim().parse().unwrap();
                    }
                }
                assert!(head.contains("Authorization: Bearer k\"\\1\r\n"));
                let mut body = vec![0; size];
                from.read_exact(&mut body).unwrap();
                (&link).write_all(reply.as_bytes()).unwrap();
                if reply.contains("length: 9999") {
                    // This one stays silent until the client gives up.
                    let _ = (&link).read(&mut [0]);
                }
                Json::parse(&text(&body)).unwrap()
            };
            replies.into_iter().map(one).collect()
        });
        let gateway = Gateway {
            endpoint: format!("http://127.0.0.1:{port}/v1/"),
            port: Some(port),
            model: "m".into(),
            key: "k\"\\1".into(),
            retries: 0,
            timeout: Duration::from_millis(300),
            connect: Duration::from_millis(300),
        };
        (gateway, seen)
    }
    fn chat(gateway: &Gateway, dir: &Path, stop: &AtomicBool) -> (Res<String>, String, String) {
        let (mut out, mut err) = (vec![], vec![]);
        let request = obj! { "user" => "u" };
        let msgs = vec![obj! { "role" => "user", "content" => "q \"\\\n" }];
        let said = chat_streaming(gateway, &request, msgs, dir, stop, &mut out, &mut err);
        (said, text(&out), text(&err))
    }
    fn failure(replies: Vec<String>) -> String {
        let (gateway, seen) = serve(replies);
        let (said, ..) = chat(&gateway, Path::new("/nowhere"), &AtomicBool::new(false));
        seen.join().unwrap();
        said.unwrap_err().to_string()
    }

    #[test]
    fn thinking_of_many_models_prints_in_whole_blocks() {
        let who = |id: &str, kind: &str| {
            obj! { "id" => id, "kind" => kind, "processor" => "CPU", "machine" => id,
            "agent" => format!("node:{id}-cpu") }
        };
        let c = obj! { "id" => "c", "kind" => "reasoning", "processor" => "", "model" => "mm" };
        let mut out = vec![];
        let mut view = ThinkingView::new(&mut out);
        view.take(&Json::Null, "loose ");
        view.take(&who("a", "reasoning"), "\n[CPU] A1 ");
        view.take(&who("b", "reasoning"), "\n[CPU] B1 ");
        view.take(&c, "C long long");
        view.take(&who("a", "reasoning"), "A2 ");
        view.take(&who("b", "reasoning"), "B2 ");
        view.pause();
        view.take(&who("a", "done"), "");
        view.take(&who("d", "reasoning"), "[x\ny] D");
        view.take(&who("b", "reasoning"), "B3");
        view.take(&who("c", "error"), "");
        view.take(&Json::Null, "loose2");
        view.take(&who("a", "reasoning"), "again");
        view.pause();
        view.close();
        // What the Python printed for the same pieces.
        assert_eq!(
            text(&out),
            "\x1b[2m💭 loose \n[CPU · a · a-cpu] A1 A2 \x1b[0m\n\x1b[2m💭 \n[mm] C long long\n\
             [CPU · b · b-cpu] B1 B2 B3\x1b[0m\n\x1b[2m💭 \n[CPU · d · d-cpu] [x\ny] Dloose2\n\
             [CPU · a · a-cpu] again\x1b[0m\n"
        );
    }

    #[test]
    fn a_tool_runs_and_its_result_goes_back() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("look");
        fs::write(&tool, "#!/bin/sh\ncat; echo done\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let call = |id: Option<&str>, args: &str| {
            let mut call = obj! { "index" => 0, "function" => obj! { "arguments" => args } };
            if let Some(id) = id {
                call = obj! { "index" => 0, "id" => id, "type" => "function",
                "function" => obj! { "name" => "look", "arguments" => args } };
            }
            chunk(
                obj! { "content" => Json::Null, "tool_calls" => [call] },
                None,
                Json::Null,
            )
        };
        let calls = call(Some("c1"), "{\"a\":") + &call(None, "\"é\"}") + &ends("tool_calls");
        let last = says("Hé ") + &says("done.") + &ends("stop");
        let (gateway, seen) = serve(vec![ok(calls), ok(last)]);
        let (said, out, _) = chat(&gateway, dir.path(), &AtomicBool::new(false));
        assert_eq!(said, Ok("Hé done.".into()));
        assert_eq!(out, "\n[tool] look({\"a\": \"\\u00e9\"})\nHé done.\n");
        let seen = seen.join().unwrap();
        assert_eq!(
            seen[1].get("messages").unwrap().dumps(false, false),
            r#"[{"role": "user", "content": "q \"\\\n"}, {"tool_calls": [{"id": "c1", "type": "function", "function": {"name": "look", "arguments": "{\"a\":\"é\"}"}}]}, {"role": "tool", "tool_call_id": "c1", "content": "{\"a\": \"\\u00e9\"}done\n"}]"#
        );
        assert!(seen[0].is_true("stream") && seen[0].s("user") == "u");
    }

    #[test]
    fn a_tool_that_fails_or_is_not_there_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("bad");
        fs::write(&tool, "#!/bin/sh\necho o; echo e >&2; exit 3\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let run = |name: &str| dispatch_tool(dir.path(), name, "{}").unwrap();
        assert_eq!(
            run("bad"),
            r#"{"error": "tool 'bad' exited 3", "stderr": "e", "stdout": "o"}"#
        );
        for name in ["none", "../bad", "/bin/sh"] {
            assert!(run(name).contains("not implemented at"), "{name}");
        }
    }

    #[test]
    fn a_tool_reads_the_numbers_the_model_wrote() {
        let long = "{\"id\": 18446744073709551615}";
        assert_eq!(tool_input(long), long);
        assert_eq!(tool_input("{\"é\":1e2}"), "{\"\\u00e9\": 100.0}");
        assert_eq!(tool_input(""), "{}");
        assert_eq!(tool_input("{x"), "{\"_raw\": \"{x\"}");
    }

    #[test]
    fn an_answer_that_did_not_end_well_is_an_error() {
        let whole = "RuntimeError: Gateway stream ended without a completed assistant answer (finish_reason=";
        let done = "data: [DONE]\n\n";
        assert_eq!(
            failure(vec![ok(says("par") + done)]),
            format!("{whole}None)")
        );
        assert_eq!(
            failure(vec![ok(says(" ") + &ends("stop"))]),
            format!("{whole}'stop')")
        );
        assert!(failure(vec![ok(says("par") + &ends("length"))]).starts_with("LengthFinish"));
        let broke = "data: {\"error\": {\"message\": \"it broke\"}}\n\n";
        assert_eq!(failure(vec![ok(broke.into())]), "APIError: it broke");
        assert_eq!(
            failure(vec![ok(broke.replace("it broke", ""))]),
            "APIError: An error occurred during streaming"
        );
        assert_eq!(
            failure(vec!["HTTP/1.1 200 OK\r\ncontent-type: text".into()]),
            "APIConnectionError: Connection error."
        );
        let begun = |rest| format!("HTTP/1.1 200 OK\r\n{rest}\r\n\r\n{}", says("Part"));
        assert_eq!(
            failure(vec![begun("content-length: 9999")]),
            "ReadTimeout: timed out"
        );
        assert!(failure(vec![begun("content-length: 900")]).starts_with("RemoteProtocolError: "));
        assert_eq!(
            failure(vec![page("503 No", "{\"error\": 1}")]),
            "InternalServerError: Error code: 503 - {\"error\": 1}"
        );
        assert_eq!(failure(vec![page("400 No", "why")]), "BadRequestError: why");
        assert_eq!(
            failure(vec![String::new()]),
            "APIConnectionError: Connection error."
        );
    }

    #[test]
    fn only_a_request_without_an_answer_is_asked_again() {
        let busy = "HTTP/1.1 503 No\r\nretry-after-ms: 5\r\ncontent-length: 0\r\n\r\n";
        let (mut gateway, seen) = serve(vec![busy.into(), ok(says("Yes.") + &ends("stop"))]);
        gateway.retries = 1;
        let (said, ..) = chat(&gateway, Path::new("/nowhere"), &AtomicBool::new(false));
        assert_eq!((said, seen.join().unwrap().len()), (Ok("Yes.".into()), 2));

        let (gateway, seen) = serve(vec![ok(says("Yes.") + &ends("stop"))]);
        let (said, out, _) = chat(&gateway, Path::new("/nowhere"), &AtomicBool::new(true));
        assert!(said.is_err() && out.is_empty());
        // The stopped client may never have connected.
        let _ = std::net::TcpStream::connect(("127.0.0.1", gateway.port.unwrap()));
        drop(seen);
    }

    #[test]
    fn a_request_longer_than_a_line_of_curls_settings_arrives_whole() {
        let body = obj! { "a" => format!("{}é\\\"", "@x".repeat(LINE_MAX)), "b" => "@@" };
        let long = body.compact(false, true);
        assert!(pieces(&long).len() > 5 && pieces("@").concat() == "\\u0040");
        assert!(pieces(&"é".repeat(LINE_MAX)).concat().len() == LINE_MAX * 2);
        let (mut gateway, seen) = serve(vec![ok(ends("stop"))]);
        gateway.timeout = Duration::from_secs(20);
        assert!(gateway.ask(&long, &AtomicBool::new(false)).is_ok());
        assert!(seen.join().unwrap() == [body]);
    }

    #[test]
    fn the_gateway_sees_a_program_that_was_killed_hang_up() {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let (mut gateway, _) = serve(vec![]);
        gateway.endpoint = format!("http://{}", server.local_addr().unwrap());
        let (met, wait) = std::sync::mpsc::channel();
        // A killed program runs no destructor, and its thread is gone.
        let asker = std::thread::spawn(move || {
            let stop = AtomicBool::new(false);
            std::mem::forget(gateway.send("{}", &stop).unwrap());
            wait.recv().unwrap();
        });
        let (mut link, _) = server.accept().unwrap();
        met.send(()).unwrap();
        asker.join().unwrap();
        link.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        link.read_to_end(&mut vec![]).unwrap();
    }

    #[test]
    fn a_layer_nobody_can_use_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let paths = ["vendor", "broken", "user"].map(|name| dir.path().join(name));
        fs::write(&paths[0], "[ai]\nmodel = 'a'\nendpoint = 'b'\n").unwrap();
        fs::write(&paths[1], "[ai\n").unwrap();
        fs::write(&paths[2], "[ai]\nmodel = 'c'\n").unwrap();
        let merged = usable_layers(paths.into()).unwrap();
        assert_eq!(merged["ai"]["model"].as_str(), Some("c"));
        assert_eq!(merged["ai"]["endpoint"].as_str(), Some("b"));
    }

    #[test]
    fn a_proxy_in_capitals_counts_unless_the_small_one_is_set() {
        let given = |names: &'static [&str]| {
            move |name: &str| names.contains(&name).then(|| name.to_owned())
        };
        let capital = Some("HTTP_PROXY".to_owned());
        assert_eq!(capital_proxy(given(&["HTTP_PROXY"])), capital);
        assert_eq!(capital_proxy(given(&["HTTP_PROXY", "http_proxy"])), None);
    }

    #[test]
    fn a_background_job_keeps_ignoring_the_terminal() {
        // Rust starts every program with SIGPIPE ignored.
        assert!(ignored(libc::SIGPIPE) && !ignored(libc::SIGWINCH));
    }

    #[test]
    fn a_session_is_private_bounded_and_rolls_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        let mut first = load_from(&path, 1800);
        assert!(matches("mios-cli-[0-9a-f]{16}", first.s("id")));
        let rows: Vec<Json> = (0..30)
            .map(|n| obj! { "role" => "user", "content" => n })
            .collect();
        first.put("history", rows);
        save_to(&path, first.clone());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!path.with_extension("tmp").exists());
        let mut again = load_from(&path, 1800);
        assert_eq!(
            (again.s("id"), again.list("history").len()),
            (first.s("id"), 24)
        );
        assert_eq!(again.list("history")[0].int("content"), Some(6));
        let ttl = whole(Some(" -1 ".into()), 1800);
        assert_ne!(load_from(&path, ttl).s("id"), first.s("id"));
        again.put("updated", now() - 1e6);
        fs::write(&path, again.dumps(false, true)).unwrap();
        let rolled = load_from(&path, 1800);
        assert!(rolled.s("id") != first.s("id") && rolled.list("history").is_empty());
        fs::write(&path, "[1]").unwrap();
        assert!(load_from(&path, 1800).has("last_app"));
    }

    #[test]
    fn settings_are_checked_before_anything_is_sent() {
        assert_eq!(endpoint_port("http://[::1]:80/v1"), Some(Some(80)));
        assert_eq!(endpoint_port("HTTPS://h/v1"), Some(None));
        for bad in [
            "ftp://h",
            "http:///v1",
            "http://h:0/",
            "http://h:99999",
            "http://h:x",
            "http://u@h/",
            "http://h/?k=1",
            "http://h#x",
            "http://[::1/v1",
            "http://a b/",
            "h/v1",
        ] {
            assert_eq!(endpoint_port(bad), None, "{bad}");
        }
        assert_eq!(
            key_in("# x\nOTHER=1\nMIOS_AI_KEY = \"a b\" # c\nOPENAI_API_KEY=z\n"),
            Some("a b".into())
        );
        let config = |ai: Json| AiConfig {
            ai,
            location: String::new(),
            exports: [("MIOS_X".to_string(), "9".to_string())].into(),
        };
        let cli = |key: &str, value: Json| config(obj! { "cli" => obj! { key => value } });
        assert_eq!(
            cli("max_retries", Json::Str("${MIOS_X}".into())).retries(),
            Ok(9)
        );
        for many in [Json::Int(1 << 40), Json::Str("9".repeat(30))] {
            assert_eq!(cli("max_retries", many).retries(), Ok(u32::MAX));
        }
        for bad in [
            Json::Int(-1),
            Json::Float(1.0),
            Json::Bool(true),
            Json::Null,
            Json::Str("²".into()),
        ] {
            assert!(cli("max_retries", bad).retries().is_err());
        }
        assert_eq!(
            cli("timeout_s", Json::Float(2.5)).seconds("timeout_s"),
            Ok(Duration::from_millis(2500))
        );
        for bad in [
            Json::Int(0),
            Json::Float(f64::NAN),
            Json::Str("inf".into()),
            Json::Bool(true),
        ] {
            assert!(cli("timeout_s", bad).seconds("timeout_s").is_err());
        }
        assert!(config(Json::Null)
            .retries()
            .unwrap_err()
            .to_string()
            .starts_with("ai.cli must"));
        let secret = config(Json::Null).expanded("MIOS_AI_KEY", Some("s3cret${MIOS_NONE}"));
        assert!(!secret.unwrap_err().to_string().contains("s3cret"));
    }

    #[test]
    fn web_tool_urls_come_from_the_ports() {
        let exports = [
            ("MIOS_URLS_SEARXNG", "http://127.0.0.1:8811"),
            ("MIOS_NETWORK_LOOPBACK", "127.0.0.1"),
            ("MIOS_PORTS_CRAWL4AI", "3003"),
        ];
        let exports = exports
            .map(|(name, value)| (name.into(), value.into()))
            .into();
        assert_eq!(
            hermes_urls(&exports),
            ["http://127.0.0.1:8811", "", "http://127.0.0.1:3003"]
        );
    }
}
