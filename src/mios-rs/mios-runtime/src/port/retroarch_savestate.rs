// AI-hint: retroarch_savestate.py: asks the running emulator over two private FIFOs to save its state, checks the answer and the file, and keeps the newest few copies for each game.
// AI-related: usr/libexec/mios/ps5/retroarch_savestate.py, usr/share/mios/mios.toml [ps5.retroarch.savestate]
//! The emulator's own network commands are refused. What the emulator answers does not name the core
//! or the state file, so a trusted responder beside it has to add them, in the same session, next to
//! the emulator's untouched answer; the settings name that responder. Nothing is started here.
use crate::{
    port::{
        mios_game_catalogue::{resolved, strip, whole},
        mios_rdp_data::shown,
    },
    support::Json,
};
use regex::Regex;
use std::{
    fmt::Display,
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("retroarch_savestate.py", main)];

const USAGE: &str = "usage: retroarch_savestate.py [-h] [--config CONFIG] [--once | --watch]";
const HELP: &str = "
RetroArch rolling savestate snapshot

options:
  -h, --help       show this help message and exit
  --config CONFIG
  --once           capture one snapshot; caller schedules interval_s
  --watch          snapshot every interval_s while content remains active";
const REPLY_LIMIT: usize = 64 * 1024;
/// How long the emulator may take for one answer.
const ANSWER: Duration = Duration::from_secs(12);
/// How often a wait looks whether it has to stop.
const LOOK: Duration = Duration::from_millis(250);
const MCP_VERSION: &str = "2026-07-28";

/// Set by SIGINT and SIGTERM.
static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_signal: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}
fn stopped() -> bool {
    STOP.load(Ordering::Relaxed)
}
/// Waits, and says whether it has to stop.
fn pause(time: Duration) -> bool {
    let end = Instant::now() + time;
    while !stopped() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return false;
        }
        std::thread::sleep(left.min(LOOK));
    }
    true
}

#[derive(Debug)]
enum Stop {
    Failed(String),
    /// No game is running.
    Inactive(String),
    Cancelled,
}
type Res<T> = Result<T, Stop>;
fn fail<T>(why: impl Display) -> Res<T> {
    Err(Stop::Failed(why.to_string()))
}
fn or<T, E: Display>(result: Result<T, E>, what: impl Display) -> Res<T> {
    result.map_err(|why| Stop::Failed(format!("{what}: {why}")))
}
fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}
/// It belongs to this account and nobody else may use it.
fn is_private(meta: &Metadata) -> bool {
    meta.uid() == euid() && meta.mode() & 0o077 == 0
}
fn is_own_file(meta: &Metadata) -> bool {
    meta.is_file() && meta.uid() == euid()
}
fn is_name(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
}
/// Sixteen random bytes as text.
fn mark() -> std::io::Result<String> {
    let mut bytes = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

struct Settings {
    enabled: bool,
    /// The responder beside the emulator; None talks to the emulator itself.
    responder: Option<String>,
    interval: u64,
    keep: usize,
    slot: i64,
    network: bool,
    cores: Vec<String>,
    folder: PathBuf,
    request: PathBuf,
    response: PathBuf,
    lock: PathBuf,
    emulator: PathBuf,
}
impl Settings {
    fn read(path: &Path) -> Res<Settings> {
        let invalid = "savestate SSOT is missing or invalid";
        let text = or(fs::read_to_string(path), invalid)?;
        let all: Json = or(toml::from_str(&text), invalid)?;
        let own = ["ps5", "retroarch", "savestate"]
            .iter()
            .try_fold(&all, |table, key| table.get(key));
        let Some(own) = own else {
            return fail(format!("{invalid}: no [ps5.retroarch.savestate]"));
        };
        const KEYS: [&str; 13] = [
            "enabled",
            "transport",
            "trusted_responder_id",
            "interval_s",
            "max_snapshots",
            "auto_slot",
            "snapshot_dir",
            "allow_network_cmd",
            "supported_cores",
            "stdin_fifo",
            "response_fifo",
            "operation_lock",
            "retroarch_config",
        ];
        if KEYS.iter().any(|key| own.get(key).is_none()) {
            return fail("savestate SSOT has missing required settings");
        }
        let Some(Json::Bool(enabled)) = own.get("enabled") else {
            return fail("savestate enabled must be a boolean");
        };
        let word = |key: &str| own.get(key).and_then(Json::as_str);
        let transport =
            word("transport").filter(|name| ["mcp-stdio", "trusted-fifo"].contains(name));
        let Some(transport) = transport else {
            return fail("savestate transport must be mcp-stdio or trusted-fifo");
        };
        let Some(responder) = word("trusted_responder_id") else {
            return fail("trusted_responder_id must be a string");
        };
        let (trusted, named) = (transport == "trusted-fifo", !strip(responder).is_empty());
        if trusted && *enabled && !named {
            return fail("enabled trusted-fifo transport requires trusted_responder_id");
        }
        if !trusted && named {
            return fail("mcp-stdio transport cannot also name a trusted FIFO adapter");
        }
        let path = |key: &str| match word(key) {
            Some(path) => Ok(PathBuf::from(path)),
            None => fail(format!("{key} must be a path")),
        };
        let Some(Json::List(cores)) = own.get("supported_cores") else {
            return fail("supported_cores must be a list");
        };
        let mut settings = Settings {
            enabled: *enabled,
            responder: trusted.then(|| responder.to_owned()),
            interval: 0,
            keep: 0,
            slot: 0,
            network: own.get("allow_network_cmd") != Some(&Json::Bool(false)),
            cores: cores
                .iter()
                .map(|core| shown(core).to_lowercase())
                .collect(),
            folder: path("snapshot_dir")?,
            request: path("stdin_fifo")?,
            response: path("response_fifo")?,
            lock: path("operation_lock")?,
            emulator: path("retroarch_config")?,
        };
        // Switched off, it is not looked at any further.
        if *enabled {
            let number = |key: &str, low: i64, high: i64| match whole(own.get(key)) {
                Some(number) if (low..=high).contains(&number) => Ok(number),
                _ => fail(format!(
                    "{key} must be an integer from {low} through {high}"
                )),
            };
            settings.interval = number("interval_s", 30, 86400)?.unsigned_abs();
            settings.keep = number("max_snapshots", 1, 64)?.unsigned_abs() as usize;
            settings.slot = number("auto_slot", 0, 999)?;
        }
        Ok(settings)
    }
}

/// The emulator's own settings must not open its network commands.
fn refuse_network(path: &Path) -> Res<()> {
    let text = match fs::read(path) {
        Ok(text) => String::from_utf8_lossy(&text).into_owned(),
        Err(why) if why.kind() == ErrorKind::NotFound => return Ok(()),
        Err(why) => return fail(format!("cannot inspect RetroArch configuration: {why}")),
    };
    let on = or(
        Regex::new(r#"(?i)^network_cmd_enable\s*=\s*['"]?(true|yes|1|on)['"]?\s*$"#),
        "pattern",
    )?;
    let active = |line: &str| on.is_match(strip(line.split('#').next().unwrap_or_default()));
    if text.split(['\n', '\r']).any(active) {
        return fail("RetroArch network_cmd_enable=true is forbidden");
    }
    Ok(())
}

/// The running game as the responder describes it.
#[derive(Debug, PartialEq)]
struct Running {
    game: String,
    core: String,
    state: PathBuf,
    session: String,
}

struct Client<'a> {
    settings: &'a Settings,
    mark: String,
    asked: u32,
    /// A request went out and its answer is not known: the next answer could belong to it.
    lost: bool,
    session: Option<String>,
}
impl<'a> Client<'a> {
    fn new(settings: &'a Settings) -> Res<Client<'a>> {
        Ok(Client {
            settings,
            mark: or(mark(), "no random number")?,
            asked: 0,
            lost: false,
            session: None,
        })
    }

    fn open(path: &Path, what: &str, options: &mut OpenOptions) -> Res<File> {
        let flags = libc::O_NONBLOCK | libc::O_NOFOLLOW;
        let file = options.custom_flags(flags).open(path);
        let file = or(file, "local RetroArch command failed")?;
        let meta = or(file.metadata(), "local RetroArch command failed")?;
        if !meta.file_type().is_fifo() {
            return fail(format!("not a FIFO: {}", path.display()));
        }
        if !is_private(&meta) {
            return fail(format!("{what} FIFO is not private to the current user"));
        }
        Ok(file)
    }

    /// Sends one line and reads one line.
    fn exchange(&mut self, request: &Json, command: &str) -> Res<Json> {
        if stopped() {
            return Err(Stop::Cancelled);
        }
        let response = &self.settings.response;
        let mut reader = Client::open(response, "response", OpenOptions::new().read(true))?;
        let writer = &self.settings.request;
        let mut writer = Client::open(writer, "request", OpenOptions::new().write(true))?;
        let line = request.compact(false, true) + "\n";
        self.lost = true;
        let sent = or(
            writer.write(line.as_bytes()),
            "local RetroArch command failed",
        )?;
        if sent != line.len() {
            return fail("short write to RetroArch request FIFO");
        }
        drop(writer);
        let (end, mut data) = (Instant::now() + ANSWER, Vec::new());
        let mut block = vec![0; REPLY_LIMIT];
        loop {
            if stopped() {
                return Err(Stop::Cancelled);
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let mut ready = libc::pollfd {
                fd: reader.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let wait = left.min(LOOK).as_millis() as libc::c_int;
            // SAFETY: one live descriptor, and the count says so.
            unsafe { libc::poll(&mut ready, 1, wait) };
            let size = match reader.read(&mut block) {
                Ok(size) => size,
                Err(why)
                    if matches!(why.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
                {
                    continue;
                }
                Err(why) => return fail(format!("local RetroArch command failed: {why}")),
            };
            if size == 0 {
                // Without a writer a FIFO reads as ended at once.
                pause(left.min(Duration::from_millis(10)));
                continue;
            }
            data.extend_from_slice(&block[..size]);
            if data.len() > REPLY_LIMIT {
                return fail("RetroArch FIFO reply exceeds the size limit");
            }
            if let Some(index) = data.iter().position(|byte| *byte == b'\n') {
                if index + 1 < data.len() {
                    return fail("RetroArch FIFO reply contains trailing data");
                }
                if index == 0 {
                    return fail("RetroArch FIFO reply is empty");
                }
                let malformed = "RetroArch FIFO reply is malformed";
                let text = or(std::str::from_utf8(&data[..index]), malformed)?;
                return match or(Json::parse(text), malformed)? {
                    reply @ Json::Dict(_) => Ok(reply),
                    _ => fail("RetroArch response is not a JSON object"),
                };
            }
            if data.len() == REPLY_LIMIT {
                return fail("RetroArch FIFO reply exceeds the size limit");
            }
        }
        if data.is_empty() {
            return fail(format!(
                "timeout waiting for RetroArch response to {command}"
            ));
        }
        fail(format!("unterminated RetroArch FIFO reply for {command}"))
    }

    /// Asks for `command`. The answer, and in it the emulator's own result.
    fn request(&mut self, command: &str) -> Res<(Json, Json)> {
        if self.lost {
            return fail(
                "RetroArch responder session is uncertain after a timed-out or invalid request; restart the client",
            );
        }
        self.asked += 1;
        let id = format!("{}-{}", self.mark, self.asked);
        let word = |text: &str| Json::Str(text.into());
        let row = |items: Vec<(&str, Json)>| {
            let items = items.into_iter().map(|(key, value)| (key.into(), value));
            Json::Dict(items.collect())
        };
        let said =
            |reply: &Json, key: &str| reply.get(key).and_then(Json::as_str).map(str::to_owned);
        let (reply, result) = if let Some(responder) = &self.settings.responder {
            if !is_name(responder) {
                return fail("trusted responder ID is invalid");
            }
            let request = row(vec![
                ("request_id", word(&id)),
                ("responder_id", word(responder)),
                ("command", word(command)),
            ]);
            let reply = self.exchange(&request, command)?;
            if said(&reply, "request_id") != Some(id.clone())
                || said(&reply, "responder_id").as_ref() != Some(responder)
            {
                return fail("trusted responder identity or request ID mismatch");
            }
            let Some(session) = said(&reply, "session_id").filter(|name| is_name(name)) else {
                return fail("trusted responder omitted its RetroArch session ID");
            };
            if *self.session.get_or_insert(session.clone()) != session {
                return fail("trusted responder changed RetroArch session during capture");
            }
            if said(&reply, "command").as_deref() != Some(command) {
                return fail("trusted responder reply is for another command");
            }
            let Some(own @ Json::Dict(_)) = reply.get("mcp_response") else {
                return fail("trusted responder omitted the upstream MCP response");
            };
            let result = result(own, &id)?;
            (reply, result)
        } else {
            let (name, arguments) = match command.strip_prefix("STATE save ") {
                None => (command, row(vec![])),
                Some(_) => (
                    "STATE",
                    row(vec![
                        ("action", word("save")),
                        ("slot", Json::Int(self.settings.slot)),
                    ]),
                ),
            };
            let version = row(vec![(
                "io.modelcontextprotocol/protocolVersion",
                word(MCP_VERSION),
            )]);
            let request = row(vec![
                ("jsonrpc", word("2.0")),
                ("id", word(&id)),
                ("method", word("tools/call")),
                (
                    "params",
                    row(vec![
                        ("name", word(name)),
                        ("arguments", arguments),
                        ("_meta", version),
                    ]),
                ),
            ]);
            let reply = self.exchange(&request, command)?;
            let result = result(&reply, &id)?;
            (reply, result)
        };
        self.lost = false;
        Ok((reply, result))
    }

    /// The running game. The responder's words have to agree with the emulator's own answer.
    fn running(&mut self) -> Res<Running> {
        let (reply, result) = self.request("GET_STATUS")?;
        let said = content(&result);
        if result.get("isError") != Some(&Json::Bool(false)) {
            let said = or_else(said, "MCP result isError was not false");
            return fail(format!("RetroArch GET_STATUS failed: {said}"));
        }
        let Some(own @ Json::Dict(_)) = result.get("structuredContent") else {
            return fail(
                "RetroArch MCP GET_STATUS omitted structured state/system/content identity",
            );
        };
        let word = |key: &str| {
            let word = own.get(key).and_then(Json::as_str);
            word.filter(|word| !word.is_empty())
        };
        let Some(state) = word("state") else {
            return fail("RetroArch MCP GET_STATUS returned invalid state identity");
        };
        if state.to_uppercase() != "PLAYING" {
            return Err(Stop::Inactive(format!(
                "content is not active (RetroArch status is {state})"
            )));
        }
        let (Some(system), Some(playing)) = (word("system"), word("content")) else {
            return fail("RetroArch MCP GET_STATUS returned invalid system/content identity");
        };
        if said != format!("GET_STATUS {state} {system},{playing}") {
            return fail("RetroArch MCP status text and structured session identity disagree");
        }
        let Some(session) = self
            .session
            .clone()
            .filter(|_| self.settings.responder.is_some())
        else {
            return fail(
                "native MCP GET_STATUS omits core ID and state path; an explicit trusted responder is required",
            );
        };
        let Some(status @ Json::Dict(_)) = reply.get("status") else {
            return fail("trusted responder omitted current core/game/state-path status");
        };
        let word = |key: &str| status.get(key).map_or(String::new(), shown);
        let same = |key: &str, own: &str| status.get(key).and_then(Json::as_str) == Some(own);
        if word("status").to_uppercase() != "PLAYING"
            || !same("system", system)
            || !same("content", playing)
        {
            return fail("trusted responder status does not match the upstream MCP session");
        }
        let core = strip(&word("core")).to_owned();
        if core.is_empty() || !self.settings.cores.contains(&core.to_lowercase()) {
            let core = or_else(core, "(unknown)");
            return fail(format!("core lacks declared save-state support: {core}"));
        }
        let game = word("game_id");
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte);
        // A name that starts with a dot would be `..`, or hidden; with a dash an option.
        if !(1..=160).contains(&game.len())
            || game.starts_with(['.', '-'])
            || !game.bytes().all(plain)
        {
            return fail("RetroArch game_id is missing or unsafe");
        }
        let state = PathBuf::from(word("state_path"));
        let kind = state.extension().map(|kind| kind.to_ascii_lowercase());
        let card = kind.is_some_and(|kind| kind == "srm" || kind == "mcr");
        if !state.is_absolute() || card {
            return fail("RetroArch state_path is invalid or points at a memory card");
        }
        match status.get("operation") {
            None | Some(Json::Null) => {}
            Some(Json::Str(word)) if word.is_empty() || word == "idle" => {}
            Some(_) => return fail("RetroArch reports an active operation"),
        }
        if self.settings.lock.exists() {
            return fail("RetroArch operation lock is active");
        }
        Ok(Running {
            game,
            core: core.to_lowercase(),
            state,
            session,
        })
    }
}

/// The typed tool result of the emulator's own answer to request `id`.
fn result(reply: &Json, id: &str) -> Res<Json> {
    let said = |key: &str| reply.get(key).and_then(Json::as_str);
    if said("jsonrpc") != Some("2.0") || said("id") != Some(id) {
        return fail("RetroArch MCP reply has a mismatched JSON-RPC identity");
    }
    if let Some(error) = reply.get("error") {
        let error = shown(error);
        return fail(format!("RetroArch MCP request failed: {error}"));
    }
    match reply.get("result") {
        Some(result) if matches!(result.get("isError"), Some(Json::Bool(_))) => Ok(result.clone()),
        _ => fail("RetroArch MCP reply is missing a typed tool result"),
    }
}
/// The first text of a tool result.
fn content(result: &Json) -> String {
    let Some(Json::List(rows)) = result.get("content") else {
        return String::new();
    };
    let text = rows.first().and_then(|row| row.get("text")?.as_str());
    text.unwrap_or_default().to_owned()
}
fn or_else(text: String, other: &str) -> String {
    if text.is_empty() {
        other.into()
    } else {
        text
    }
}

/// `name` in an open folder, whatever has become of the folder's path since.
fn inside(folder: &File, name: &str) -> PathBuf {
    format!("/proc/self/fd/{}/{name}", folder.as_raw_fd()).into()
}
fn open_folder(path: &Path) -> std::io::Result<File> {
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW;
    OpenOptions::new().read(true).custom_flags(flags).open(path)
}
/// What tells one version of a file from the next.
fn version(meta: &Metadata) -> (u64, u64, u64, i64, i64) {
    let (size, time, part) = (meta.size(), meta.mtime(), meta.mtime_nsec());
    (meta.dev(), meta.ino(), size, time, part)
}

/// Copies the state the emulator wrote to `target` in `folder`: complete, read back, and never in
/// place of another file.
fn publish(source: &Path, folder: &File, target: &str) -> Res<()> {
    let failed = "atomic state publication failed";
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(source);
    let mut file = or(file, failed)?;
    let before = or(file.metadata(), failed)?;
    if !before.is_file() || before.size() == 0 {
        return fail("RetroArch produced an empty or non-regular state");
    }
    if before.uid() != euid() {
        return fail("RetroArch state is not owned by the current account");
    }
    let mut state = Vec::new();
    or(file.read_to_end(&mut state), failed)?;
    let (after, now) = (
        or(file.metadata(), failed)?,
        or(source.symlink_metadata(), failed)?,
    );
    if (before.dev(), before.ino()) != (now.dev(), now.ino()) || !now.is_file() {
        return fail("state file was replaced during verification");
    }
    let changed = |meta: &Metadata| (meta.ctime(), meta.ctime_nsec(), meta.uid());
    if version(&before) != version(&after)
        || changed(&before) != changed(&after)
        || now.uid() != euid()
        || state.len() as u64 != after.size()
    {
        return fail("state file changed during verification");
    }
    if inside(folder, target).symlink_metadata().is_ok() {
        return fail("snapshot timestamp already exists; refusing to replace it");
    }
    let staged = tempfile::Builder::new()
        .prefix(".snapshot-")
        .suffix(".tmp")
        .permissions(fs::Permissions::from_mode(0o600))
        .tempfile_in(inside(folder, ""));
    let mut staged = or(staged, failed)?;
    or(staged.write_all(&state), failed)?;
    or(staged.as_file().sync_all(), failed)?;
    if or(fs::read(staged.path()), failed)? != state {
        return fail("staged state failed read-back verification");
    }
    or(staged.persist_noclobber(inside(folder, target)), failed)?;
    or(folder.sync_all(), failed)
}

/// Removes the oldest snapshots beyond `keep`, `target` included in the count.
fn retain(folder: &File, keep: usize, target: &str) -> Res<()> {
    let unread = "cannot enumerate rolling snapshots";
    let mut old = Vec::new();
    for entry in or(fs::read_dir(inside(folder, "")), unread)? {
        let name = or(entry, unread)?.file_name();
        let name = name.to_string_lossy();
        let number = name
            .strip_prefix("snap-")
            .and_then(|name| name.strip_suffix(".state"));
        let counted = number.is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        });
        if name == target || !counted {
            continue;
        }
        let what = format!("cannot validate rolling snapshot {name}");
        let meta = or(inside(folder, &name).symlink_metadata(), what)?;
        if !meta.is_file() {
            continue;
        }
        if meta.uid() != euid() {
            return fail(format!(
                "rolling snapshot belongs to another account: {name}"
            ));
        }
        old.push((meta.mtime(), meta.mtime_nsec(), name.into_owned()));
    }
    old.sort_by(|a, b| b.cmp(a));
    for (_, _, name) in old.iter().skip(keep - 1) {
        let what = format!("cannot remove expired rolling snapshot {name}");
        or(fs::remove_file(inside(folder, name)), what)?;
    }
    or(folder.sync_all(), unread)
}

/// One snapshot of the running game; where it is.
fn capture(settings: &Settings, client: &mut Client, now: u64) -> Res<PathBuf> {
    if settings.network {
        return fail("network command interface is forbidden");
    }
    refuse_network(&settings.emulator)?;
    let root = &settings.folder;
    let unsafe_root = "snapshot directory is unavailable or unsafe";
    let made = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(root);
    or(made, unsafe_root)?;
    let folder = or(open_folder(root), unsafe_root)?;
    let failed = "snapshot operation failed";
    if !is_private(&or(folder.metadata(), failed)?) {
        return fail("snapshot root must be a private directory owned by the current account");
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(inside(&folder, ".snapshot.lock"));
    let lock = or(lock, failed)?;
    let meta = or(lock.metadata(), failed)?;
    if !meta.is_file() || !is_private(&meta) {
        return fail("snapshot operation lock is not a regular file");
    }
    if lock.try_lock().is_err() {
        return fail("snapshot operation already in progress");
    }
    let game = client.running()?;
    let source = &game.state;
    let above = source.parent().unwrap_or(Path::new("/"));
    let unsure = "cannot verify RetroArch state-store boundary";
    if or(above.canonicalize(), unsure)?.starts_with(or(resolved(root), unsure)?) {
        return fail("RetroArch manual state store overlaps the rolling snapshot directory");
    }
    if client.running()? != game {
        return fail("content or trusted session changed before state save");
    }
    let previous = match source.symlink_metadata() {
        Ok(meta) => Some(meta),
        Err(why) if why.kind() == ErrorKind::NotFound => None,
        Err(why) => return fail(format!("{failed}: {why}")),
    };
    if previous.as_ref().is_some_and(|meta| !is_own_file(meta)) {
        return fail("RetroArch state path is not a regular file owned by the current account");
    }
    let command = format!("STATE save {}", settings.slot);
    let (_, result) = client.request(&command)?;
    let said = content(&result);
    if result.get("isError") != Some(&Json::Bool(false)) || said != command {
        let said = or_else(said, "invalid MCP result");
        return fail(format!(
            "RetroArch rejected or did not confirm {command}: {said}"
        ));
    }
    // The game could have been changed while its state was written.
    if client.running()? != game {
        return fail("content changed during save-state operation");
    }
    let current = or(source.symlink_metadata(), "fresh state file is unavailable")?;
    let old = previous.is_some_and(|previous| version(&previous) == version(&current));
    if !is_own_file(&current) || old {
        return fail("RetroArch state file is stale after save-state command");
    }
    if stopped() {
        return Err(Stop::Cancelled);
    }
    let own = inside(&folder, &game.game);
    match fs::DirBuilder::new().mode(0o700).create(&own) {
        Err(why) if why.kind() != ErrorKind::AlreadyExists => {
            return fail(format!("{failed}: {why}"));
        }
        _ => {}
    }
    let own = or(open_folder(&own), "game snapshot directory is unsafe")?;
    if !is_private(&or(own.metadata(), failed)?) {
        return fail("game snapshot directory must be private to the current account");
    }
    let target = format!("snap-{now}.state");
    publish(source, &own, &target)?;
    retain(&own, settings.keep, &target)?;
    Ok(root.join(game.game).join(target))
}

fn rounds(config: &Path, watch: bool) -> Res<()> {
    let settings = Settings::read(config)?;
    if !settings.enabled {
        eprintln!("retroarch-savestate: disabled by SSOT");
        return Ok(());
    }
    let mut client = Client::new(&settings)?;
    while !stopped() {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |time| time.as_secs());
        match capture(&settings, &mut client, now) {
            Ok(path) => println!("{}", path.display()),
            Err(Stop::Inactive(_)) if watch => {}
            Err(why) => return Err(why),
        }
        if !watch || pause(Duration::from_secs(settings.interval)) {
            break;
        }
    }
    Ok(())
}

fn main(args: &[String]) -> i32 {
    let (mut config, mut once, mut watch) = ("/usr/share/mios/mios.toml".to_owned(), false, false);
    let mut rest = args.iter();
    let mut wrong = None;
    while let Some(arg) = rest.next() {
        match (arg.as_str(), arg.strip_prefix("--config=")) {
            ("-h" | "--help", _) => {
                println!("{USAGE}\n{HELP}");
                return 0;
            }
            (_, Some(path)) => config = path.into(),
            ("--config", _) => match rest.next() {
                Some(path) => config = path.clone(),
                None => wrong = Some("argument --config: expected one argument".into()),
            },
            ("--once", _) => once = true,
            ("--watch", _) => watch = true,
            _ => wrong = Some(format!("unrecognized arguments: {arg}")),
        }
    }
    if once && watch {
        wrong = Some("argument --watch: not allowed with argument --once".into());
    }
    if let Some(why) = wrong {
        eprintln!("{USAGE}\nretroarch_savestate.py: error: {why}");
        return 2;
    }
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only sets a flag.
        unsafe { libc::signal(signal, stop as *const () as libc::sighandler_t) };
    }
    match rounds(Path::new(&config), watch) {
        Ok(()) | Err(Stop::Cancelled) => 0,
        Err(Stop::Failed(why) | Stop::Inactive(why)) => {
            eprintln!("retroarch-savestate: {why}");
            1
        }
    }
}
