// AI-hint: The read-only status and goals view, GET /portal/status and /portal/status.js, built from producer snapshots, the configuration, /.git, the goal record and the task ledger.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, src/mios-rs/mios-agent-pipe/src/portal_spec.rs, usr/lib/mios/schemas/portal_status.schema.json, usr/share/mios/portal/status.js
use crate::{
    app::{App, Part},
    kernel::config::{self, TierDirs},
    portal_spec::{self, opt, pattern, safe_rel, text, StatusConfig, SPEC_SCHEMA},
    py,
    routing::{portal::portal_authed, portal_assets::read_portal_asset, vision::splitlines},
    scheduler::blades::local_blade_name,
};
use axum::{
    http::{
        header::{CACHE_CONTROL, CONTENT_TYPE},
        request::Parts,
        StatusCode,
    },
    response::{IntoResponse, Response},
    routing::get,
    Json,
};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{File, Metadata, OpenOptions},
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

const AGENTS_SCHEMA: &str = "mios.agents.observation.v1";
const SOURCES: [&str; 6] = ["agents", "spec", "goal", "goals", "tasks", "services"];

// Fixed reason vocabulary: a detail is never an error's own text or a path.
const D_FRESH: &str = "snapshot fresh";
const D_STALE: &str = "snapshot stale";
const D_PARTIAL: &str = "some snapshots refused or stale";
const D_SQUAT: &str = "squatted snapshot refused; valid snapshot read";
const D_NO_SNAPSHOT: &str = "no snapshot";
const D_UNREADABLE: &str = "snapshot unreadable";
const D_OWNER: &str = "snapshot owner mismatch";
const D_WORLD: &str = "snapshot world-writable";
const D_GROUP: &str = "snapshot group-writable";
const D_NOT_FILE: &str = "snapshot not a regular file";
const D_OVERSIZE: &str = "snapshot over byte budget";
const D_SCHEMA: &str = "snapshot schema mismatch";
const D_DIR: &str = "snapshot directory unreadable";
const D_CONFIG: &str = "configuration missing or invalid";
const D_FAILED: &str = "collector failed";
const D_READ: &str = "read";
const D_NO_GOAL: &str = "no goal record";
const D_GOAL_BAD: &str = "goal record unreadable";
const D_NO_DOCS: &str = "no goal documents";
const D_NO_LEDGER: &str = "task ledger absent";
const D_INVALID: &str = "task ledger has invalid lines";
const D_NO_TOOL: &str = "task tool unavailable";
const D_NO_SYSTEMCTL: &str = "systemctl unavailable";

static HEX: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:[0-9a-f]{40}|[0-9a-f]{64})$"));

const STATUS_KEYS: [&str; 5] = [
    "pending",
    "in_progress",
    "completed",
    "incomplete",
    "cancelled",
];
const SMALL: u64 = 1 << 16;
// Fixed safety bounds on record sizes, not display choices (task_rows and agent_rows are settings).
const MAX_DOCS: usize = 16;
const MAX_LIST: usize = 32;
const MAX_ROWS: usize = 64;

// ---- state -----------------------------------------------------------------------------------

/// When a file was last written, in nanoseconds, and its size; None when it cannot be read.
type Stamp = Option<(i64, u64)>;
type Layers = Vec<(PathBuf, Stamp)>;

/// The merged configuration and the layer files it came from.
struct Ssot(Mutex<Option<(Layers, Arc<Value>)>>);

impl Part for Ssot {
    fn build(_app: &App) -> Self {
        Ssot(Mutex::default())
    }
}

/// The view's script as it was when the server started, so it always fits the answers this server gives.
pub struct Script(String);

impl Part for Script {
    fn build(app: &App) -> Self {
        Script(String::from_utf8_lossy(&read_portal_asset(app, "status.js")).into_owned())
    }
}

/// The last answer and what it cost to read. One aggregate is built at a time; the rest wait for it.
struct Board {
    /// The one user trusted to write spec.json: its writer runs as root.
    spec_uid: u64,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    answer: Option<(Arc<Value>, Instant, Duration)>,
    ledger: Option<((PathBuf, Stamp), Ledger)>,
    tool: Option<(ToolKey, TaskTool)>,
}

#[derive(Clone)]
struct Ledger {
    counts: Map<String, Value>,
    invalid: u64,
    active: Vec<Value>,
}

/// The program, the work tree, the row limit, and the ledger's and its document's stamps.
type ToolKey = (PathBuf, String, usize, Stamp, Stamp);

#[derive(Clone, Default)]
struct TaskTool {
    ready: Vec<Value>,
    overrides: Option<i64>,
}

impl Part for Board {
    fn build(_app: &App) -> Self {
        Board {
            spec_uid: 0,
            held: Mutex::default(),
        }
    }
}

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

fn stamp_of(info: &Metadata) -> Stamp {
    Some((mtime_ns(info), info.size()))
}

fn stamp(path: &Path) -> Stamp {
    stamp_of(&std::fs::metadata(path).ok()?)
}

fn mtime_ns(info: &Metadata) -> i64 {
    info.mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(info.mtime_nsec())
}

/// The merged configuration with `portal_spec::pins` in place, re-read when a layer file or mios.d
/// directory changes. Reads files, so call it off the async threads.
pub fn ssot(app: &Arc<App>) -> Arc<Value> {
    let tiers = TierDirs::of(app);
    let mut layers = tiers.layer_paths();
    layers.extend([tiers.vendor_d, tiers.host_d, tiers.user_d]);
    let key: Layers = layers
        .into_iter()
        .map(|path| {
            let stamp = stamp(&path);
            (path, stamp)
        })
        .collect();
    let part = app.part::<Ssot>();
    let mut held = lock(&part.0);
    match &*held {
        Some((from, doc)) if *from == key => doc.clone(),
        _ => {
            let doc = Arc::new(portal_spec::pin(
                &config::reload_files(app),
                &portal_spec::pins(app),
            ));
            *held = Some((key, doc.clone()));
            doc
        }
    }
}

// ---- reading files ---------------------------------------------------------------------------

/// What `read_bounded` found.
#[derive(Clone, Debug, PartialEq)]
pub struct Bounded {
    /// None unless `state` is "ok".
    pub raw: Option<Vec<u8>>,
    /// "ok", "absent", "refused" or "unavailable".
    pub state: &'static str,
    /// Fixed wording, never a path or an error's own text.
    pub detail: &'static str,
    /// Whole seconds since the epoch.
    pub mtime: Option<i64>,
}

/// Why a source gave nothing: its state and its detail.
type Refusal = (&'static str, &'static str);

/// At most `budget` bytes of a regular file, never through a final symlink. With `expect_uid` the file
/// must belong to that user and not be group- or world-writable. Blocking.
pub fn read_bounded(path: &Path, budget: u64, expect_uid: Option<u32>) -> Bounded {
    match read_stamped(path, budget, expect_uid.map(u64::from)) {
        Ok((raw, mtime_ns)) => Bounded {
            raw: Some(raw),
            state: "ok",
            detail: D_READ,
            mtime: Some(mtime_ns.div_euclid(1_000_000_000)),
        },
        Err((state, detail)) => Bounded {
            raw: None,
            state,
            detail,
            mtime: None,
        },
    }
}

/// The bytes and the time of writing in nanoseconds. A snapshot's file name can state a user id no user can have.
fn read_stamped(
    path: &Path,
    budget: u64,
    expect_uid: Option<u64>,
) -> Result<(Vec<u8>, i64), Refusal> {
    const UNREADABLE: Refusal = ("unavailable", D_UNREADABLE);
    let owned = |info: &Metadata| match expect_uid {
        _ if !info.is_file() => Err(("refused", D_NOT_FILE)),
        Some(uid) if u64::from(info.uid()) != uid => Err(("refused", D_OWNER)),
        _ => Ok(()),
    };
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(error) => {
            return Err(match error.raw_os_error() {
                Some(libc::ENOENT) => ("absent", D_NO_SNAPSHOT),
                Some(libc::ELOOP) => ("refused", D_NOT_FILE),
                // The reader cannot open another user's private file, but can say whose it is.
                Some(libc::EACCES | libc::EPERM) if expect_uid.is_some() => {
                    let info = std::fs::symlink_metadata(path).map_err(|_| UNREADABLE)?;
                    owned(&info).err().unwrap_or(UNREADABLE)
                }
                _ => UNREADABLE,
            });
        }
    };
    let info = file.metadata().map_err(|_| UNREADABLE)?;
    owned(&info)?;
    if expect_uid.is_some() && info.mode() & 0o002 != 0 {
        return Err(("refused", D_WORLD));
    }
    // The directory's group holds other writers.
    if expect_uid.is_some() && info.mode() & 0o020 != 0 {
        return Err(("refused", D_GROUP));
    }
    let mut raw = Vec::new();
    if info.size() <= budget {
        file.take(budget + 1)
            .read_to_end(&mut raw)
            .map_err(|_| UNREADABLE)?;
    }
    if info.size() > budget || raw.len() as u64 > budget {
        return Err(("refused", D_OVERSIZE));
    }
    Ok((raw, mtime_ns(&info)))
}

/// JSON a program or a file gave; a byte order mark before it is no error.
pub(crate) fn parse(raw: &[u8]) -> Option<Value> {
    serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw)).ok()
}

/// A producer snapshot that belongs to `uid`, and when it was written.
fn read_snapshot(path: &Path, uid: u64, budget: u64) -> Result<(Value, i64), Refusal> {
    let (raw, mtime_ns) = read_stamped(path, budget, Some(uid))?;
    let doc = parse(&raw).ok_or(("corrupt", D_UNREADABLE))?;
    if doc["ts"].as_i64().is_none() {
        return Err(("corrupt", D_SCHEMA));
    }
    Ok((doc, mtime_ns))
}

fn read_text(path: &Path, limit: u64) -> Option<String> {
    let mut raw = Vec::new();
    let file = File::open(path).ok()?;
    file.take(limit).read_to_end(&mut raw).ok()?;
    Some(String::from_utf8_lossy(&raw).into_owned())
}

// ---- programs --------------------------------------------------------------------------------

fn which(app: &App, name: &str) -> Option<PathBuf> {
    let path = app
        .env()
        .get("PATH")
        .map_or("/bin:/usr/bin", String::as_str);
    std::env::split_paths(path)
        .map(|folder| folder.join(name))
        .find(|file| {
            std::fs::metadata(file)
                .is_ok_and(|info| info.is_file() && info.permissions().mode() & 0o111 != 0)
        })
}

/// What a program prints, whatever its exit code; None when it does not start, does not end in time or prints no text.
fn output(program: &Path, args: &[&str], limit: Duration) -> Option<String> {
    let end = Instant::now() + limit;
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let (done, printed) = mpsc::channel();
    if let Some(mut pipe) = child.stdout.take() {
        // On its own thread: a grandchild can hold the pipe open after the program is killed.
        std::thread::spawn(move || {
            let mut raw = Vec::new();
            let read = pipe.read_to_end(&mut raw).map(|_| raw);
            let _ = done.send(read);
        });
    }
    let raw = printed.recv_timeout(limit).ok().and_then(Result::ok);
    while raw.is_some() && Instant::now() < end {
        if let Ok(Some(_)) = child.try_wait() {
            return String::from_utf8(raw?).ok();
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

/// A user's id. A static binary sees only the file; getent also knows the accounts of nsswitch.conf's other sources.
fn user_id(app: &App, name: &str, limit: Duration) -> Option<u64> {
    let find = |table: String| {
        table.lines().find_map(|line| {
            let mut record = line.split(':');
            (record.next() == Some(name)).then(|| record.nth(1)?.parse().ok())?
        })
    };
    std::fs::read_to_string("/etc/passwd")
        .ok()
        .and_then(find)
        .or_else(|| {
            find(output(
                &which(app, "getent")?,
                &["passwd", "--", name],
                limit,
            )?)
        })
}

// ---- the collectors --------------------------------------------------------------------------

/// What a collector found: its value and its line in `sources`.
struct Seen<T> {
    value: T,
    state: &'static str,
    detail: &'static str,
    age: Option<i64>,
}

impl<T> Seen<T> {
    fn new(value: T, state: &'static str, detail: &'static str, age: Option<i64>) -> Seen<T> {
        Seen {
            value,
            state,
            detail,
            age,
        }
    }
}

fn ident(value: &Value) -> Option<String> {
    static IDENT: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^[A-Za-z0-9][A-Za-z0-9_.:@-]{0,95}$"));
    Some(text(value, 96)).filter(|name| IDENT.is_match(name))
}

/// The rows of a list a producer wrote; a value of another type has none.
fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn age(now: i64, then: i64) -> i64 {
    now.saturating_sub(then).max(0)
}

struct Agents {
    /// The `agents` part of the answer.
    view: Value,
    /// Federation members that contributed rows.
    contributors: Vec<String>,
}

fn no_agents(state: &str) -> Agents {
    Agents {
        view: json!({"state": state, "age_s": null, "total": 0, "online": 0, "pending": 0, "rows": [], "sources": []}),
        contributors: Vec::new(),
    }
}

/// One publisher's newest observation.
struct Frame {
    uid: u64,
    doc: Value,
    /// Too old: its rows lose their online flag.
    dead: bool,
}

fn reserved(source: &str) -> bool {
    matches!(source, "local" | "unknown")
}

/// "local" for the publisher's own relay (a state path, or "local" once reduced), a member id its
/// trusted frame declared, else "unknown": an undeclared head is never passed through.
fn row_source(raw: &Value, members: &HashSet<String>) -> String {
    let raw = raw.as_str().unwrap_or_default();
    if raw.is_empty() || raw == "local" || raw.starts_with('/') {
        return "local".into();
    }
    let head = raw.split('/').next().unwrap_or_default();
    if members.contains(head) {
        head
    } else {
        "unknown"
    }
    .into()
}

/// Publishers whose federation sources are believed: root and the relay owner ([identity].username).
/// Any other publisher's frame still shows its own relay's agents, never peers or nodes.
fn trusted_uids(app: &App, doc: &Value, limit: Duration) -> HashSet<u64> {
    let name = doc["identity"]["username"].as_str();
    let owner = name
        .filter(|name| !name.is_empty())
        .and_then(|name| user_id(app, name, limit));
    owner.into_iter().chain([0]).collect()
}

/// Re-whitelist registrations, reported subagents and tmux-slot subagents field by field.
/// Rows are keyed by (publisher, source, agent id). Member ids, presence, node cards and a row's
/// online flag and node come only from a trusted publisher; a member is present when ready, partial
/// or contributing rows.
fn project_agents(frames: &[Frame], cap: usize, trusted: &HashSet<u64>) -> Agents {
    static PANE: LazyLock<Regex> = LazyLock::new(|| pattern("^%[0-9]{1,9}$"));
    let pane = |value: &Value| Some(text(value, 12)).filter(|pane| PANE.is_match(pane));

    let mut members: HashMap<u64, HashSet<String>> = HashMap::new();
    let mut presence: BTreeMap<String, &str> = BTreeMap::new();
    for frame in frames {
        let ids = members.entry(frame.uid).or_default();
        for row in rows(&frame.doc["sources"])
            .iter()
            .filter(|row| row.is_object())
        {
            if row["kind"] != "mcp" {
                presence.insert("local".into(), "local");
                continue;
            }
            // An untrusted claim, or a plain MCP server that is no relay peer, counts for nothing.
            let state = &row["state"];
            let Some(name) = ident(&row["source"]).filter(|name| {
                trusted.contains(&frame.uid) && !reserved(name) && state != "unsupported"
            }) else {
                continue;
            };
            ids.insert(name.clone());
            if state == "ready" {
                presence.insert(name, "reachable");
            } else if state == "partial" {
                presence.entry(name).or_insert("unknown");
            }
        }
    }

    let mut found: Vec<Value> = Vec::new();
    let mut seen = HashSet::new();
    let (mut total, mut online, mut pending) = (0, 0, 0i64);
    for frame in frames {
        let ids = &members[&frame.uid];
        for row in rows(&frame.doc["agents"]) {
            let agent_id = text(&row["agent_id"], 96);
            let source = row_source(&row["source"], ids);
            if agent_id.is_empty() || !seen.insert((frame.uid, source.clone(), agent_id.clone())) {
                continue;
            }
            let count = row["pending"].as_i64().unwrap_or(0).max(0);
            let vouched = trusted.contains(&frame.uid) && source != "unknown";
            let is_online = (vouched && !frame.dead && !py::truthy(&row["stale"]))
                .then(|| row["online"] == true);
            total += 1;
            online += i64::from(is_online == Some(true));
            pending = pending.saturating_add(count);
            let parent = opt(&row["parent_agent_id"], 96);
            found.push(json!({
                "agent_id": agent_id,
                "kind": text(&row["kind"], 64),
                "label": text(&row["label"], 160),
                "online": is_online,
                "pending": count,
                "parent_agent_id": parent,
                "node": opt(&row["node"], 96).filter(|_| vouched),
                "session_name": opt(&row["session_name"], 96),
                "source": source,
                "subagent": parent.is_some(),
            }));
        }
        for row in rows(&frame.doc["subagents"]) {
            // One with an agent id is already a registration above.
            let Some(pane_id) = pane(&row["pane"]).filter(|_| !py::truthy(&row["agent_id"])) else {
                continue;
            };
            let agent_id = format!("pane:{pane_id}");
            let source = row_source(&row["source"], ids);
            if !seen.insert((frame.uid, source.clone(), agent_id.clone())) {
                continue;
            }
            found.push(json!({
                "agent_id": agent_id,
                "kind": opt(&row["agent_kind"], 64).unwrap_or_else(|| "tmux".into()),
                "label": opt(&row["role"], 32).unwrap_or_else(|| "slot".into()),
                "online": null,
                "pending": 0,
                "parent_agent_id": pane(&row["parent_pane"]).map(|parent| format!("pane:{parent}")),
                "node": null,
                "session_name": opt(&row["session_name"], 96),
                "source": source,
                "subagent": true,
            }));
        }
    }
    found.sort_by_cached_key(|row| {
        let name = row["agent_id"].as_str().unwrap_or_default().to_owned();
        (row["online"] != true, row["subagent"] == true, name)
    });
    let contributors: BTreeSet<String> = found
        .iter()
        .filter_map(|row| row["source"].as_str())
        .filter(|source| !reserved(source))
        .map(str::to_owned)
        .collect();
    for name in &contributors {
        presence.entry(name.clone()).or_insert("unknown"); // an unavailable peer's cached rows too
    }
    found.truncate(cap);
    let sources: Vec<Value> = presence
        .iter()
        .map(|(name, presence)| json!({"source": name, "presence": presence}))
        .collect();
    Agents {
        view: json!({"state": "ok", "age_s": null, "total": total, "online": online, "pending": pending,
                     "rows": found, "sources": sources}),
        contributors: contributors.into_iter().collect(),
    }
}

fn agents(app: &App, doc: &Value, cfg: &StatusConfig, now: i64) -> Seen<Agents> {
    static FILE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"^agents-([0-9]{1,10})(?:-[0-9a-f]{16,64})?\.json$"));
    let nothing = |state, detail| Seen::new(no_agents(state), state, detail, None);
    let listed = std::fs::read_dir(&cfg.snapshot_dir).and_then(|folder| {
        folder
            .map(|entry| Ok(entry?.file_name()))
            .collect::<std::io::Result<Vec<_>>>()
    });
    let mut names: Vec<String> = match listed {
        Ok(names) => names
            .into_iter()
            .filter_map(|n| n.into_string().ok())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return nothing("absent", D_NO_SNAPSHOT)
        }
        Err(_) => return nothing("unavailable", D_DIR),
    };
    names.sort();

    // Each publisher's newest snapshot, by its own time, then the file's, then the name.
    let mut best: BTreeMap<u64, ((i64, i64, String), Value)> = BTreeMap::new();
    let mut rejected: Vec<(u64, Refusal)> = Vec::new();
    for name in names {
        let Some(uid) = FILE.captures(&name).and_then(|found| found[1].parse().ok()) else {
            continue;
        };
        let path = Path::new(&cfg.snapshot_dir).join(&name);
        let read = read_snapshot(&path, uid, cfg.max_state_bytes).and_then(|(frame, mtime_ns)| {
            if frame["schema"] != AGENTS_SCHEMA || !frame["agents"].is_array() {
                return Err(("corrupt", D_SCHEMA));
            }
            Ok((frame, mtime_ns))
        });
        match read {
            Ok((frame, mtime_ns)) => {
                let rank = (frame["ts"].as_i64().unwrap_or(0), mtime_ns, name);
                if best.get(&uid).is_none_or(|(held, _)| rank > *held) {
                    best.insert(uid, (rank, frame));
                }
            }
            Err(refusal) => rejected.push((uid, refusal)),
        }
    }
    let squatted = rejected.iter().any(|(uid, refusal)| {
        best.contains_key(uid)
            && matches!(*refusal, ("refused", detail) if detail == D_OWNER || detail == D_NOT_FILE)
    });
    // The oldest frame sets the age.
    let Some(oldest) = best.values().map(|((ts, ..), _)| age(now, *ts)).max() else {
        let (state, detail) = ["refused", "corrupt", "unavailable", "absent"]
            .iter()
            .find_map(|state| rejected.iter().find(|(_, refusal)| refusal.0 == *state))
            .map_or(("absent", D_NO_SNAPSHOT), |(_, refusal)| *refusal);
        return nothing(state, detail);
    };
    let frames: Vec<Frame> = best
        .into_iter()
        .map(|(uid, ((ts, ..), doc))| Frame {
            uid,
            doc,
            dead: age(now, ts) > cfg.stale_after_s as i64,
        })
        .collect();
    let any_dead = frames.iter().any(|frame| frame.dead);
    let all_dead = frames.iter().all(|frame| frame.dead);
    let trusted = trusted_uids(app, doc, Duration::from_secs(cfg.request_timeout_s));
    let mut value = project_agents(&frames, cfg.agent_rows.min(cfg.max_agents), &trusted);
    value.view["age_s"] = oldest.into();
    let detail = if squatted {
        D_SQUAT
    } else if !rejected.is_empty() || (any_dead && !all_dead) {
        D_PARTIAL
    } else if any_dead {
        D_STALE
    } else {
        D_FRESH
    };
    let state = if any_dead { "stale" } else { "ok" };
    Seen::new(value, state, detail, Some(oldest))
}

fn spec(cfg: &StatusConfig, uid: u64, now: i64) -> Seen<Option<Value>> {
    let path = Path::new(&cfg.snapshot_dir).join("spec.json");
    let snapshot = match read_snapshot(&path, uid, cfg.max_state_bytes) {
        Ok((snapshot, _)) => snapshot,
        Err((state, detail)) => return Seen::new(None, state, detail, None),
    };
    let known = matches!(
        snapshot["bootc"]["state"].as_str(),
        Some("booted" | "not-bootc" | "unavailable")
    );
    let dirty = &snapshot["git_dirty"];
    if snapshot["schema"] != SPEC_SCHEMA || !known || !(dirty.is_null() || dirty.is_i64()) {
        return Seen::new(None, "corrupt", D_SCHEMA, None);
    }
    let age = age(now, snapshot["ts"].as_i64().unwrap_or(0));
    let (state, detail) = if age <= cfg.stale_after_s as i64 {
        ("ok", D_FRESH)
    } else {
        ("stale", D_STALE)
    };
    Seen::new(Some(snapshot), state, detail, Some(age))
}

/// The commit and the branch of a work tree from its .git files; no git process.
fn git_head(root: &Path) -> (Option<String>, Option<String>) {
    static BRANCH: LazyLock<Regex> = LazyLock::new(|| pattern("^[A-Za-z0-9._/-]{1,200}$"));
    let read = |path: PathBuf| read_text(&path, SMALL).map(|text| text.trim().to_owned());
    let mut git = root.join(".git");
    if git.is_file() {
        let Some(to) =
            read(git).and_then(|line| Some(line.strip_prefix("gitdir:")?.trim().to_owned()))
        else {
            return (None, None);
        };
        git = root.join(to);
    }
    let common = match git.join("commondir") {
        file if file.is_file() => read(file).map(|to| git.join(to)),
        _ => Some(git.clone()),
    };
    let (Some(common), Some(head)) = (common, read(git.join("HEAD"))) else {
        return (None, None);
    };
    if HEX.is_match(&head) {
        return (Some(head), None);
    }
    let branch = head
        .strip_prefix("ref: refs/heads/")
        .filter(|branch| BRANCH.is_match(branch) && !branch.contains(".."));
    let Some(branch) = branch else {
        return (None, None);
    };
    let name = format!("refs/heads/{branch}");
    let loose = [&git, &common]
        .iter()
        .filter_map(|base| read(base.join(&name)))
        .find(|sha| HEX.is_match(sha));
    let sha = loose.or_else(|| {
        let packed = read_text(&common.join("packed-refs"), 1 << 24)?;
        let mut lines = splitlines(&packed)
            .into_iter()
            .filter_map(|line| line.split_once(' '));
        lines
            .find(|(sha, of)| of.trim() == name && HEX.is_match(sha))
            .map(|(sha, _)| sha.to_owned())
    });
    (sha, Some(branch.to_owned()))
}

fn os_version() -> Option<String> {
    let release = ["/etc/os-release", "/usr/lib/os-release"]
        .iter()
        .find_map(|path| read_text(Path::new(path), SMALL))?;
    let rows: HashMap<&str, &str> = splitlines(&release)
        .into_iter()
        .filter_map(|l| l.split_once('='))
        .collect();
    let value = ["PRETTY_NAME", "VERSION_ID"]
        .iter()
        .find_map(|key| rows.get(key).filter(|value| !value.is_empty()))?;
    opt(&value.trim().trim_matches(['"', '\'']).into(), 120)
}

/// [blades] members plus the federation sources that contributed agent rows.
fn remote_names(doc: &Value, contributors: &[String], local: &str) -> Vec<String> {
    let blades: BTreeMap<&String, &Value> =
        doc["blades"].as_object().into_iter().flatten().collect();
    let named = blades
        .into_iter()
        .filter(|(_, table)| {
            table
                .get("vram_budget_mb")
                .or(table.get("load_ceil"))
                .is_some()
        })
        .filter_map(|(name, _)| ident(&name.as_str().into()));
    let mut names: Vec<String> = Vec::new();
    for name in named.chain(contributors.iter().cloned()) {
        if name != local && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

fn unknown_node(name: &str, local: bool) -> Value {
    json!({"name": name, "local": local, "state": "unknown", "mios_version": null, "image_ref": null,
           "image_branch": null, "profile": null, "os_version": null, "git_head": null, "git_branch": null,
           "git_dirty": null, "bootc_state": "unknown", "booted_image": null, "booted_digest": null,
           "staged_image": null, "rollback_image": null, "spec_age_s": null})
}

/// This node from the configuration, /.git and spec.json; peers stay "unknown" (no authenticated feed).
fn nodes(
    doc: &Value,
    cfg: &StatusConfig,
    local: &str,
    spec: &Seen<Option<Value>>,
    contributors: &[String],
) -> Vec<Value> {
    let (head, branch) = git_head(Path::new(&cfg.repo_root));
    let mut node = unknown_node(local, true);
    if matches!(spec.state, "ok" | "stale") {
        node["state"] = spec.state.into();
    }
    node["mios_version"] = opt(&doc["meta"]["mios_version"], 32).into();
    node["image_ref"] = opt(&doc["image"]["ref"], 200).into();
    node["image_branch"] = opt(&doc["image"]["branch"], 64).into();
    node["profile"] = opt(&doc["profiles"]["default"], 64).into();
    node["os_version"] = os_version().into();
    node["git_head"] = head.into();
    node["git_branch"] = branch.into();
    if let Some(snapshot) = &spec.value {
        let bootc = &snapshot["bootc"];
        node["git_dirty"] = snapshot["git_dirty"].clone();
        node["bootc_state"] = bootc["state"].clone();
        node["spec_age_s"] = spec.age.into();
        for (key, limit) in [
            ("booted_image", 300),
            ("booted_digest", 100),
            ("staged_image", 300),
            ("rollback_image", 300),
        ] {
            node[key] = opt(&bootc[key], limit).into();
        }
    }
    let remote = remote_names(doc, contributors, local);
    let remote = remote.iter().map(|name| unknown_node(name, false));
    std::iter::once(node).chain(remote).collect()
}

/// The recorded goal; its criteria are never run from here.
fn goal(cfg: &StatusConfig, now: i64) -> Seen<Option<Value>> {
    let path = Path::new(&cfg.repo_root).join(&cfg.goal_state);
    let read = read_bounded(&path, cfg.max_state_bytes, None);
    let Some(raw) = read.raw else {
        let detail = if read.state == "absent" {
            D_NO_GOAL
        } else {
            D_GOAL_BAD
        };
        return Seen::new(None, read.state, detail, None);
    };
    let Some(record) = parse(&raw).filter(|record| record["objective"].is_string()) else {
        return Seen::new(None, "corrupt", D_GOAL_BAD, None);
    };
    let criteria: Vec<Value> = rows(&record["criteria"])
        .iter()
        .take(MAX_ROWS)
        .filter(|row| row.is_object())
        .map(|row| {
            // Until it is evaluated a criterion is recorded as passed false with no details.
            let passed = row["passed"]
                .as_bool()
                .filter(|_| !row["details"].is_null());
            json!({
                "id": text(&row["id"], 32),
                "criterion_type": text(&row["criterion_type"], 32),
                "description": text(&row["description"], 400),
                "passed": passed,
                "details": opt(&row["details"], 300),
            })
        })
        .collect();
    let non_goals: Vec<String> = rows(&record["non_goals"])
        .iter()
        .take(MAX_LIST)
        .filter(|goal| goal.is_string())
        .map(|goal| text(goal, 300))
        .collect();
    let value = json!({
        "path": cfg.goal_state,
        "objective": text(&record["objective"], 1200),
        "stopping_condition": text(&record["stopping_condition"], 600),
        "status": opt(&record["status"], 32).unwrap_or_else(|| "UNKNOWN".into()),
        "created_at": opt(&record["created_at"], 40),
        "completed_at": opt(&record["completed_at"], 40),
        "evaluated": "recorded",
        "criteria": criteria,
        "non_goals": non_goals,
    });
    Seen::new(
        Some(value),
        "ok",
        D_READ,
        read.mtime.map(|then| age(now, then)),
    )
}

/// The cells of a Markdown table row; `\|` is part of a cell.
fn cells(line: &str) -> Vec<String> {
    let mut cells = vec![String::new()];
    let mut before = None;
    for c in line.trim().trim_matches('|').chars() {
        if c == '|' && before != Some('\\') {
            cells.push(String::new());
        } else if let Some(cell) = cells.last_mut() {
            cell.push(c);
        }
        before = Some(c);
    }
    cells.iter().map(|cell| cell.trim().to_owned()).collect()
}

fn goal_doc(raw: &[u8], rel: &str) -> Value {
    static ROW: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\|\s*[A-Z]{1,4}-\d{1,4}\s*\|"));
    let document = String::from_utf8_lossy(raw);
    let lines = splitlines(&document);
    let title = lines.iter().find_map(|line| line.strip_prefix("# "));
    let title = title.map(|title| text(&title.into(), 160));
    let conditions: Vec<Value> = lines
        .into_iter()
        .filter(|line| ROW.is_match(line))
        .filter_map(|line| match cells(line).as_slice() {
            [id, condition, ..] if !condition.is_empty() => {
                let condition = condition.replace("\\|", "|").replace("**", "");
                Some(json!({"id": id, "condition": text(&condition.into(), 600)}))
            }
            _ => None,
        })
        .take(MAX_ROWS)
        .collect();
    let title = title.filter(|title| !title.is_empty());
    json!({"path": rel, "title": title.unwrap_or_else(|| rel.to_owned()), "conditions": conditions})
}

/// Whether a file name matches one part of a shell pattern: `*`, `?` and `[...]`.
fn name_matches(part: &str, name: &str) -> bool {
    if name.starts_with('.') && !part.starts_with('.') {
        return false;
    }
    let mut re = String::from("(?s)^");
    let mut rest = part;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        // The first character of a set may be `]` or, after `!`, too.
        let first = usize::from(rest.starts_with('!'));
        let set = rest
            .char_indices()
            .skip(first + 1)
            .find(|(_, c)| *c == ']')
            .map(|(at, _)| at);
        match (c, set) {
            ('*', _) => re.push_str(".*"),
            ('?', _) => re.push('.'),
            ('[', Some(end)) => {
                let inner = &rest[first..end];
                re.push_str(if first == 1 { "[^" } else { "[" });
                for c in inner.chars() {
                    if matches!(c, '\\' | '[' | ']' | '^' | '&' | '~') {
                        re.push('\\');
                    }
                    re.push(c);
                }
                re.push(']');
                rest = &rest[end + 1..];
            }
            _ => re.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    re.push('$');
    Regex::new(&re).is_ok_and(|re| re.is_match(name))
}

/// The files under `root` that a relative shell pattern names, sorted; `**` is an ordinary `*`.
fn glob(root: &Path, pattern: &str) -> Vec<String> {
    let mut found = vec![String::new()];
    for part in pattern.split('/').filter(|part| !matches!(*part, "" | ".")) {
        let magic = part.contains(['*', '?', '[']);
        found = found
            .into_iter()
            .flat_map(|base| {
                let names: Vec<String> = if magic {
                    std::fs::read_dir(root.join(&base))
                        .into_iter()
                        .flatten()
                        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                        .filter(|name| name_matches(part, name))
                        .collect()
                } else {
                    vec![part.to_owned()]
                };
                names.into_iter().map(move |name| match base.as_str() {
                    "" => name,
                    base => format!("{base}/{name}"),
                })
            })
            .filter(|rel| root.join(rel).symlink_metadata().is_ok())
            .collect();
    }
    found.sort();
    found
}

fn goals(cfg: &StatusConfig, now: i64) -> Seen<Vec<Value>> {
    let root = Path::new(&cfg.repo_root);
    let mut docs = Vec::new();
    let mut newest = None;
    let named = glob(root, &cfg.goal_docs).into_iter().take(MAX_DOCS);
    for rel in named.filter(|rel| safe_rel(rel)) {
        let read = read_bounded(&root.join(&rel), cfg.max_state_bytes, None);
        if let Some(raw) = read.raw {
            docs.push(goal_doc(&raw, &rel));
            newest = newest.max(read.mtime);
        }
    }
    match newest {
        Some(newest) => Seen::new(docs, "ok", D_READ, Some(age(now, newest))),
        None => Seen::new(docs, "absent", D_NO_DOCS, None),
    }
}

fn no_counts() -> Map<String, Value> {
    let keys = STATUS_KEYS.into_iter().chain(["other"]);
    keys.map(|key| (key.to_owned(), 0.into())).collect()
}

fn no_tasks(state: &str) -> Value {
    json!({"state": state, "total": 0, "by_status": no_counts(), "overrides": null, "invalid_lines": 0,
           "in_progress": [], "ready": []})
}

fn task_row(row: &Value) -> Value {
    json!({"id": text(&row["id"], 64), "number": row["number"].as_i64(), "title": text(&row["title"], 200),
           "priority": opt(&row["priority"], 8), "owner": opt(&row["owner"], 64)})
}

fn priority_key(row: &Value) -> (u8, i64) {
    let rank = match row["priority"].as_str().map(str::as_bytes) {
        Some([b'P', digit]) if digit.is_ascii_digit() => digit - b'0',
        _ => 9,
    };
    (rank, row["number"].as_i64().unwrap_or(1 << 30))
}

/// How many tasks have each status, and the rows in progress.
fn read_ledger(path: &Path) -> std::io::Result<Ledger> {
    let mut counts = [0u64; STATUS_KEYS.len() + 1];
    let (mut invalid, mut active) = (0, Vec::new());
    for line in BufReader::new(File::open(path)?).split(b'\n') {
        let line = line?;
        if line.trim_ascii().is_empty() {
            continue;
        }
        let Some(row) = parse(&line).filter(Value::is_object) else {
            invalid += 1;
            continue;
        };
        let known = STATUS_KEYS.iter().position(|key| row["status"] == *key);
        counts[known.unwrap_or(STATUS_KEYS.len())] += 1;
        if row["status"] == "in_progress" {
            active.push(task_row(&row));
        }
    }
    active.sort_by_key(priority_key);
    let mut by_status = no_counts();
    for (slot, count) in by_status.values_mut().zip(counts) {
        *slot = count.into();
    }
    Ok(Ledger {
        counts: by_status,
        invalid,
        active,
    })
}

/// The ready rows and the override count from mios-task; none when it is unavailable. It runs again only after the
/// ledger or its document changed.
fn task_tool(app: &App, held: &mut Held, cfg: &StatusConfig, stamps: (Stamp, Stamp)) -> TaskTool {
    let Some(program) = which(app, "mios-task") else {
        return TaskTool::default();
    };
    let root = cfg.repo_root.as_str();
    let key = (program, root.to_owned(), cfg.task_rows, stamps.0, stamps.1);
    if let Some((_, value)) = held.tool.as_ref().filter(|(of, _)| *of == key) {
        return value.clone();
    }
    let ask = |args: &[&str]| {
        let limit = Duration::from_secs(cfg.request_timeout_s);
        serde_json::from_str::<Value>(&output(&key.0, args, limit)?).ok()
    };
    let limit = cfg.task_rows.to_string();
    let next = ask(&["next", "--json", "--limit", &limit, "--root", root]).unwrap_or_default();
    let ready = rows(&next).iter().filter(|row| row.is_object());
    let value = TaskTool {
        ready: ready.take(cfg.task_rows).map(task_row).collect(),
        overrides: ask(&["check", "--json", "--root", root])
            .and_then(|report| report["overrides"].as_i64()),
    };
    held.tool = Some((key, value.clone()));
    value
}

/// None when the ledger is there but cannot be read.
fn tasks(
    app: &App,
    held: &mut Held,
    doc: &Value,
    cfg: &StatusConfig,
    now: i64,
) -> Option<Seen<Value>> {
    let store = &doc["tasks"]["store"];
    let rel = |key: &str| store[key].as_str().filter(|rel| safe_rel(rel));
    let root = Path::new(&cfg.repo_root);
    let Some(ledger) = rel("path") else {
        return Some(Seen::new(
            no_tasks("unavailable"),
            "unavailable",
            D_CONFIG,
            None,
        ));
    };
    let path = root.join(ledger);
    let info = match std::fs::metadata(&path) {
        Ok(info) => info,
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
            return Some(Seen::new(no_tasks("absent"), "absent", D_NO_LEDGER, None));
        }
        Err(_) => return None,
    };
    let key = (path, stamp_of(&info));
    let ledger = match &held.ledger {
        Some((of, ledger)) if *of == key => ledger.clone(),
        _ => {
            let ledger = read_ledger(&key.0).ok()?;
            held.ledger = Some((key.clone(), ledger.clone()));
            ledger
        }
    };
    let total: u64 = ledger.counts.values().filter_map(Value::as_u64).sum();
    let state = if total > 0 || ledger.invalid == 0 {
        "ok"
    } else {
        "corrupt"
    };
    let rendered = rel("doc").and_then(|rel| stamp(&root.join(rel)));
    let tool = task_tool(app, held, cfg, (key.1, rendered));
    let detail = match tool.overrides {
        _ if ledger.invalid > 0 => D_INVALID,
        None => D_NO_TOOL,
        Some(_) => D_READ,
    };
    let active: Vec<Value> = ledger.active.into_iter().take(cfg.task_rows).collect();
    let value = json!({"state": state, "total": total, "by_status": ledger.counts, "overrides": tool.overrides,
                       "invalid_lines": ledger.invalid, "in_progress": active, "ready": tool.ready});
    Some(Seen::new(
        value,
        state,
        detail,
        Some(age(now, info.mtime())),
    ))
}

/// Whether each unit behind [greenboot].critical_services is active.
fn services(app: &App, doc: &Value, cfg: &StatusConfig) -> Seen<Vec<Value>> {
    static UNIT: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"^[A-Za-z0-9][A-Za-z0-9:_.@-]{0,200}\.(?:service|socket|target|timer|path|mount)$")
    });
    static ACTIVE: [&str; 5] = ["active", "inactive", "failed", "activating", "deactivating"];
    let greenboot = &doc["greenboot"];
    let probe = |name: &str| Some(&greenboot["probe"][name]).filter(|probe| py::truthy(probe));
    let units: Vec<(&str, String)> = rows(&greenboot["critical_services"])
        .iter()
        .take(MAX_LIST)
        .filter(|name| ident(name).as_deref() == name.as_str())
        .filter_map(|name| {
            let name = name.as_str()?;
            let probe = probe(&name.replace('-', "_")).or_else(|| probe(name));
            let unit = probe.and_then(|probe| probe["unit"].as_str());
            let unit = unit.map_or_else(|| format!("mios-{name}.service"), str::to_owned);
            UNIT.is_match(&unit).then_some((name, unit))
        })
        .collect();
    let view = |answers: Option<&[&str]>| -> Vec<Value> {
        let active = |place: usize| {
            let answer = answers.and_then(|answers| answers.get(place));
            let known = answer.filter(|answer| ACTIVE.contains(answer));
            known.map_or("unknown", |answer| *answer)
        };
        let rows = units.iter().enumerate();
        rows.map(
            |(place, (name, unit))| json!({"name": name, "unit": unit, "active": active(place)}),
        )
        .collect()
    };
    if units.is_empty() {
        return Seen::new(Vec::new(), "ok", D_READ, Some(0));
    }
    let mut args = vec!["is-active"];
    args.extend(units.iter().map(|(_, unit)| unit.as_str()));
    let limit = Duration::from_secs(cfg.request_timeout_s);
    let printed = which(app, "systemctl").and_then(|program| output(&program, &args, limit));
    let answers: Vec<&str> = printed
        .iter()
        .flat_map(|text| splitlines(text))
        .map(str::trim)
        .collect();
    // Without a bus (a container) it is one answer for each unit, or nothing at all.
    if answers.len() != units.len() {
        return Seen::new(view(None), "unavailable", D_NO_SYSTEMCTL, None);
    }
    Seen::new(view(Some(&answers)), "ok", D_READ, Some(0))
}

// ---- the answer ------------------------------------------------------------------------------

/// The body when nothing can be read. `refresh_s` is 0, so clients stop polling, only for a configuration
/// error; a failed aggregate keeps the configured cadence so a client recovers.
fn degraded(now: i64, node: &str, detail: &str, refresh_s: u64) -> Value {
    let sources = SOURCES
        .map(|name| json!({"name": name, "state": "unavailable", "detail": detail, "age_s": null}));
    json!({"object": "mios.portal.status", "schema_version": "1", "ts": now, "refresh_s": refresh_s,
           "stale_after_s": 0, "node": node, "nodes": [], "agents": no_agents("unavailable").view,
           "goal": null, "goals": [], "tasks": no_tasks("unavailable"), "services": [], "sources": sources})
}

/// The answer and how many seconds it may be reused.
fn aggregate(app: &Arc<App>, held: &mut Held, node: &str, now: i64) -> (Value, u64) {
    let doc = ssot(app);
    let Some(cfg) = portal_spec::cfg(&doc) else {
        return (degraded(now, node, D_CONFIG, 0), 0);
    };
    let mut agents = agents(app, &doc, &cfg, now);
    agents.value.view["state"] = agents.state.into();
    let spec = spec(&cfg, app.part::<Board>().spec_uid, now);
    let goal = goal(&cfg, now);
    let goals = goals(&cfg, now);
    let tasks = tasks(app, held, &doc, &cfg, now).unwrap_or_else(|| {
        crate::warning!("portal status: tasks collector failed");
        Seen::new(no_tasks("unavailable"), "unavailable", D_FAILED, None)
    });
    let services = services(app, &doc, &cfg);
    let nodes = nodes(&doc, &cfg, node, &spec, &agents.value.contributors);
    let line = |name, state, detail, age: Option<i64>| json!({"name": name, "state": state, "detail": detail, "age_s": age});
    let sources = [
        line("agents", agents.state, agents.detail, agents.age),
        line("spec", spec.state, spec.detail, spec.age),
        line("goal", goal.state, goal.detail, goal.age),
        line("goals", goals.state, goals.detail, goals.age),
        line("tasks", tasks.state, tasks.detail, tasks.age),
        line("services", services.state, services.detail, services.age),
    ];
    let body = json!({
        "object": "mios.portal.status",
        "schema_version": "1",
        "ts": now,
        "refresh_s": cfg.refresh_s,
        "stale_after_s": cfg.stale_after_s,
        "node": node,
        "nodes": nodes,
        "agents": agents.value.view,
        "goal": goal.value,
        "goals": goals.value,
        "tasks": tasks.value,
        "services": services.value,
        "sources": sources,
    });
    (body, cfg.cache_s)
}

fn node_name(app: &Arc<App>) -> String {
    opt(&local_blade_name(app).into(), 96).unwrap_or_else(|| "unknown".into())
}

fn cached_status(app: &Arc<App>, node: impl Fn(&Arc<App>) -> String) -> Arc<Value> {
    let board = app.part::<Board>();
    let mut held = lock(&board.held);
    if let Some((body, at, ttl)) = &held.answer {
        if at.elapsed() < *ttl {
            return body.clone();
        }
    }
    let (body, cache_s) = aggregate(app, &mut held, &node(app), py::now() as i64);
    let body = Arc::new(body);
    held.answer = Some((body.clone(), Instant::now(), Duration::from_secs(cache_s)));
    body
}

/// [portal.status].refresh_s when the configuration is valid, else 0. Reads files.
fn poll_s(app: &Arc<App>) -> u64 {
    portal_spec::cfg(&ssot(app)).map_or(0, |cfg| cfg.refresh_s)
}

/// The served renderer: a first poll that fails is tried again with a doubling wait of at most
/// `refresh_s` (0, an invalid configuration, tries nothing again).
fn status_js(script: &str, refresh_s: u64) -> String {
    script.replacen(
        "var RETRY_MAX_S=0;",
        &format!("var RETRY_MAX_S={refresh_s};"),
        1,
    )
}

async fn off_loop<T: Send + 'static>(
    app: &Arc<App>,
    work: impl FnOnce(&Arc<App>) -> T + Send + 'static,
) -> Option<T> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || work(&app)).await.ok()
}

fn refused() -> Response {
    let body = json!({"error": "auth required"});
    (StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

async fn portal_status(app: axum::extract::State<Arc<App>>, request: Parts) -> Response {
    if !portal_authed(&app, &request) {
        return refused();
    }
    let body = answer(&app, node_name).await;
    ([(CACHE_CONTROL, "no-store")], Json(&*body)).into_response()
}

async fn answer(app: &Arc<App>, node: fn(&Arc<App>) -> String) -> Arc<Value> {
    if let Some(body) = off_loop(app, move |app| cached_status(app, node)).await {
        return body;
    }
    crate::warning!("portal status: aggregate failed");
    let name = off_loop(app, node).await;
    let refresh_s = off_loop(app, poll_s).await.unwrap_or(0);
    let name = name.as_deref().unwrap_or("unknown");
    Arc::new(degraded(py::now() as i64, name, D_FAILED, refresh_s))
}

/// The one renderer of the view, which the settings page mounts too.
async fn portal_status_js(app: axum::extract::State<Arc<App>>, request: Parts) -> Response {
    if !portal_authed(&app, &request) {
        return refused();
    }
    let script = off_loop(&app, |app| status_js(&app.part::<Script>().0, poll_s(app)));
    let headers = [
        (CONTENT_TYPE, "application/javascript"),
        (CACHE_CONTROL, "no-cache"),
    ];
    (headers, script.await.unwrap_or_default()).into_response()
}

pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route("/portal/status", get(portal_status))
        .route("/portal/status.js", get(portal_status_js))
}

#[cfg(test)]
mod tests;
