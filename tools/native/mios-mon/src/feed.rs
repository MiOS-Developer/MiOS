// AI-hint: Collects the agents, system, build and flash rows the workspace monitor draws, in the same process.
// AI-related: usr/libexec/mios/mios-mon.py, tools/native/mios-mon/src/workspace.rs, tools/native/mios-mon/src/logs.rs, tools/native/mios-mon/src/sys/mod.rs
use crate::{
    at, logs,
    sys::{self, stop_signal, Halt, Stop},
    theme::Theme,
};
use chrono::{DateTime, Local};
use mios_resolver::{layers, resolve_merged_tolerant, stack_offset_of};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed},
        mpsc::{sync_channel, Receiver, SyncSender},
        Arc, Mutex, PoisonError,
    },
    thread::{Builder, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Collectors behind one monitor view. Dropping it stops them and reaps the observation process.
pub struct Feed {
    pub frames: Receiver<Value>,
    /// How the pages' logs are collected.
    pub logs: logs::Settings,
    /// The colours of its frames.
    pub colors: Value,
    pub wish: Arc<Wish>,
    // Apart from the fields a caller moves out, so its Drop still runs then.
    _guard: Guard,
}
/// What a view asks of its collectors while they run.
#[derive(Debug)]
pub struct Wish {
    /// Collect everything now instead of at the next turn.
    pub now: AtomicBool,
    /// Milliseconds between two frames.
    pub every: AtomicU64,
    /// The number of the page on screen. What changes slowly is collected for that one only, for 0 all of it.
    pub page: AtomicU8,
}
impl Default for Wish {
    fn default() -> Self {
        Wish {
            now: AtomicBool::new(false),
            every: AtomicU64::new(1000),
            page: AtomicU8::new(0),
        }
    }
}
/// Stops THREADS and waits for them when dropped.
pub(crate) struct Guard {
    stop: Option<Stop>,
    pub(crate) threads: Vec<JoinHandle<()>>,
}
impl Guard {
    pub(crate) fn new(stop: Stop) -> Self {
        Guard {
            stop: Some(stop),
            threads: Vec::new(),
        }
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.stop = None;
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// REQUEST is the --monitor-request document of mios-mcp-server. Without its observation part only the agent rows
/// are missing: they stay stale, and the local rows need no relay. PAGE is the first one, see `Wish`.
pub fn start(request: &Value, page: u8) -> io::Result<Feed> {
    let relay = &request["observation_request"];
    let command: Option<Vec<String>> = request["observation_command"]
        .as_array()
        .filter(|args| !args.is_empty())
        .and_then(|args| args.iter().map(|a| a.as_str().map(str::to_owned)).collect());
    let observer = command.zip(relay["config"]["max_state_bytes"].as_u64());
    let (stop, halt) = stop_signal()?;
    let shared = Arc::new(Mutex::new(Observed {
        state: observer.is_some().then_some("pending"),
        ..Default::default()
    }));
    let wish = Arc::new(Wish {
        page: page.into(),
        ..Wish::default()
    });
    let collector = Collector::new(
        halt.try_clone()?,
        shared.clone(),
        request,
        matches!(page, 0 | 3),
    );
    interval(&collector.config, "logs", 30.0)
        .ok_or_else(|| io::Error::other("terminal.desktop.views.logs.poll_s must be positive"))?;
    let logs = logs::Settings::of(&collector.config);
    let (tx, frames) = sync_channel(1);
    let colors = colors(request, &collector.config);
    let clients = rows(&request["agents"])
        .map(|a| {
            json!({"id": clean(&text(&a["name"]), 100), "name": clean(&text(&a["name"]), 100), "kind": "Client",
                "state": if truthy(&a["installed"]) { "installed" } else { "missing" },
                "task": if truthy(&a["mcp"]) { "MCP" } else { "" }})
        })
        .collect();
    let mut guard = Guard::new(stop);
    if let Some((command, max)) = observer {
        guard.threads.push(
            Builder::new()
                .name("observation".into())
                .spawn(move || observe_stream(&halt, &command, max as usize, &shared))?,
        );
    }
    let (asked, inks) = (wish.clone(), colors.clone());
    guard.threads.push(
        Builder::new()
            .name("collector".into())
            .spawn(move || collector.run(&tx, &asked, &inks, clients))?,
    );
    Ok(Feed {
        frames,
        logs,
        colors,
        wish,
        _guard: guard,
    })
}

/// The colours REQUEST names, the others from the settings.
pub fn colors(request: &Value, config: &toml::Value) -> Value {
    let mut colors = Theme::resolve(config, false).colors();
    let given = request["colors"].as_object().into_iter().flatten();
    for (role, color) in given.filter(|(_, color)| truthy(color)) {
        colors[role] = color.clone();
    }
    if !truthy(&request["colors"]["primary_surface"]) {
        colors["primary_surface"] = colors["success"].clone();
    }
    colors
}
/// Seconds between two relay observations; a fraction counts, less than one second does not.
fn refresh(relay: &Value) -> Duration {
    let seconds = relay["observation"]["refresh_s"].as_f64().unwrap_or(2.0);
    Duration::from_secs_f64(seconds.clamp(1.0, 1e9))
}

const FIELDS: [&str; 5] = ["agents", "messages", "panes", "sessions", "subagents"];
/// The last valid frame of the observation process and its state: None without one, else pending, ready or unavailable.
#[derive(Default)]
pub struct Observed {
    latest: Option<Value>,
    state: Option<&'static str>,
}
/// Ends with the stream, its first invalid or oversized line, or the feed.
fn observe_stream(halt: &Halt, command: &[String], max: usize, shared: &Mutex<Observed>) {
    if let Ok(mut observer) = sys::in_guest(halt, &command[0]) {
        let _ = halt.follow(observer.args(&command[1..]), false, max, |line| {
            let Some(data) = serde_json::from_slice::<Value>(line).ok().filter(|d| {
                FIELDS
                    .iter()
                    .chain(&["sources", "errors"])
                    .all(|k| d[*k].is_array())
            }) else {
                return false;
            };
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = Observed {
                latest: Some(data),
                state: Some("ready"),
            };
            true
        });
    }
    let mut observed = shared.lock().unwrap_or_else(PoisonError::into_inner);
    observed.state = Some("unavailable");
}
/// Add the observed remote rows to the local relay snapshot; rows of an ended stream are stale.
fn merge_observed(local: &mut Value, observed: &Observed) {
    let Some(state) = observed.state else {
        return;
    };
    let ended = state == "unavailable";
    let own: HashSet<String> = rows(&local["sources"])
        .map(|r| text(&r["source"]))
        .collect();
    let mut sources: Vec<Value> = match &observed.latest {
        None => vec![json!({"source": "global observer", "kind": "mcp", "state": state})],
        Some(latest) => rows(&latest["sources"])
            .filter(|r| !own.contains(&text(&r["source"])))
            .cloned()
            .collect(),
    };
    let remote = |row: &&Value| {
        let source = row["source"].as_str().unwrap_or("");
        sources.iter().any(|r| {
            let rest = source.strip_prefix(&text(&r["source"]));
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };
    for key in FIELDS.iter().chain(&["errors"]) {
        let mut merged: Vec<Value> = rows(&local[*key]).cloned().collect();
        let theirs = observed.latest.iter().flat_map(|l| rows(&l[*key]));
        for mut row in theirs.filter(remote).cloned() {
            if ended {
                row["stale"] = true.into();
            }
            merged.push(row);
        }
        if ended && *key == "errors" {
            merged.push(json!({"source": "global observer"}));
        }
        local[*key] = merged.into();
    }
    if ended {
        sources
            .iter_mut()
            .for_each(|r| r["state"] = "unavailable".into());
    }
    let all: Vec<Value> = rows(&local["sources"]).cloned().chain(sources).collect();
    local["sources"] = all.into();
}
/// Rebuild the workspace rows from the peers' current receipts, so a dropped peer cannot stay green.
fn merge_workspace(frame: &mut Value, directory: &Path, node: &str, now: f64) {
    // In reading order: two peers may name the same agent, and the first keeps it in every frame.
    let mut latest: Vec<(String, Value)> = Vec::new();
    for path in listed(directory, "peer-", "-members.json") {
        let Some(row) = private_json(&path) else {
            continue;
        };
        let (Some(head), Some(peer), Some(sampled)) = (
            row["head"].as_str(),
            row["peer"].as_str(),
            row["sampled"].as_i64(),
        ) else {
            continue;
        };
        let gateway = format!("peer-{}", &sha256_hex(peer.as_bytes())[..16]);
        if ![head, peer]
            .iter()
            .all(|h| h.strip_prefix("head-").is_some_and(|h| wordy(h, ".-", 123)))
            || row["gateway"] != gateway.as_str()
            || path.file_name() != Some(format!("{gateway}-members.json").as_ref())
            || sampled as f64 > now + 2.0
        {
            continue;
        }
        let key = peer
            .rsplit_once('-')
            .filter(|(_, id)| {
                id.len() == 8
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })
            .map_or(peer, |(stem, _)| stem);
        match latest.iter_mut().find(|r| r.0 == key) {
            None => latest.push((key.to_owned(), row)),
            Some((_, old)) if old["sampled"].as_i64() < Some(sampled) => *old = row,
            Some(_) => (),
        }
    }
    let independent = |row: &&Value| !text(&row["source"]).starts_with("workspace/");
    let mut agents: Vec<Value> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for row in rows(&frame["agents"]).filter(independent) {
        let id = text(&row["agent_id"]);
        if !truthy(&row["agent_id"]) {
            continue;
        }
        match index.get(&id) {
            Some(i) => agents[*i] = row.clone(),
            None => {
                index.insert(id, agents.len());
                agents.push(row.clone());
            }
        }
    }
    let live: HashSet<String> = agents
        .iter()
        .filter(|a| a["online"] == true && !truthy(&a["stale"]))
        .map(|a| text(&a["agent_id"]))
        .collect();
    let mut partial = latest.is_empty();
    let mut members: HashSet<String> = HashSet::new();
    let [mut sources, mut errors] = ["sources", "errors"]
        .map(|key| -> Vec<Value> { rows(&frame[key]).filter(independent).cloned().collect() });
    for (_, row) in &latest {
        let (head, peer) = (text(&row["head"]), text(&row["peer"]));
        let age = now - row["sampled"].as_f64().unwrap_or(0.0);
        let source = format!("workspace/{peer}");
        let ready =
            (0.0..=20.0).contains(&age) && live.contains(&head) && row["members"][&peer] == "head";
        let state = if ready { "ready" } else { "unavailable" };
        sources.push(json!({"source": source, "kind": "mcp", "state": state}));
        if !ready {
            partial = true;
            errors.push(json!({"source": source}));
            continue;
        }
        for local in [true, false] {
            let (head, roster, turns, node) = if local {
                (
                    &head,
                    row.get("local_members"),
                    row.get("local_turns"),
                    json!(node),
                )
            } else {
                let node = Some(&row["node"]).filter(|n| truthy(n));
                (
                    &peer,
                    row.get("members"),
                    row.get("turns"),
                    node.cloned().unwrap_or(json!(peer)),
                )
            };
            let usable = |v: Option<&Value>| v.is_none_or(Value::is_object);
            let Some(node) = node.as_str().filter(|_| usable(roster) && usable(turns)) else {
                partial = true;
                continue;
            };
            for (who, task) in roster.and_then(Value::as_object).into_iter().flatten() {
                let Some(task) = task.as_str().filter(|t| t.chars().count() <= 180) else {
                    continue;
                };
                if !wordy(who, ".-", 128)
                    || live.contains(who) != local
                    || (!local && members.contains(who))
                {
                    continue;
                }
                let turn = turns.and_then(|t| t[who].as_str()).filter(|t| {
                    matches!(
                        *t,
                        "running" | "waiting" | "blocked" | "failed" | "completed" | "paused"
                    )
                });
                let role = if who == head { "head" } else { "worker" };
                if !local {
                    let label = if role == "worker" { task } else { who };
                    let agent = json!({"agent_id": who, "online": true, "label": label, "source": source,
                        "kind": "agent", "pending": 0});
                    match index.get(who) {
                        Some(i) => agents[*i] = agent,
                        None => {
                            index.insert(who.clone(), agents.len());
                            agents.push(agent);
                        }
                    }
                }
                let agent = &mut agents[index[who]];
                agent["node"] = node.chars().take(128).collect::<String>().into();
                agent["workspace_role"] = role.into();
                agent["task_id"] = task.into();
                agent["turn"] = turn.unwrap_or("unknown").into();
                agent["workspace_local"] = local.into();
                agent["parent_agent_id"] = if role == "worker" { head.as_str() } else { "" }.into();
                members.insert(who.clone());
            }
        }
    }
    let member = |row: &&Value| members.contains(&text(&row["agent_id"]));
    let workers = agents
        .iter()
        .filter(member)
        .filter(|a| a["workspace_role"] == "worker");
    let subagents: Vec<Value> = rows(&frame["subagents"])
        .filter(|row| independent(row) && !member(row))
        .chain(workers)
        .cloned()
        .collect();
    frame["sources"] = sources.into();
    frame["errors"] = errors.into();
    frame["agents"] = agents.into();
    frame["subagents"] = subagents.into();
    frame["workspace_partial"] = partial.into();
}
/// Whether ROW calls itself old. Only a plain false, or nothing said, means that it is not.
pub fn is_stale(row: &Value) -> bool {
    row.get("stale").is_some_and(|stale| *stale != false)
}
/// What the agent inventory and the top bar show of a snapshot: public fields as clean text, and errors only by number.
/// A list or an object in place of a value stays as null: said, but nothing that proves anything.
fn inventory(snapshot: &Value, workers: &Map<String, Value>) -> Value {
    const SHOWN: [&str; 30] = [
        "agent_id",
        "agent_kind",
        "command",
        "created",
        "dead",
        "evidence",
        "from",
        "kind",
        "label",
        "message_id",
        "online",
        "pane",
        "parent_agent_id",
        "parent_pane",
        "parent_pid",
        "pending",
        "pid",
        "review",
        "role",
        "session_id",
        "session_name",
        "socket",
        "source",
        "state",
        "status",
        "to",
        "turn",
        "turn_verified",
        "verified",
        "workspace_role",
    ];
    let public = |row: &Value| -> Value {
        let shown = SHOWN.iter().filter_map(|key| {
            let value = match row.get(key)? {
                Value::String(s) => clean(s, 1000).into(),
                Value::Array(_) | Value::Object(_) => Value::Null,
                plain => plain.clone(),
            };
            Some(((*key).to_owned(), value))
        });
        let mut shown: Map<_, _> = shown.collect();
        if is_stale(row) {
            shown.insert("stale".into(), true.into());
        }
        let turn = row["turn"].as_str();
        if turn.is_some_and(|turn| clean(turn, 24) != turn) {
            shown.insert("turn_verified".into(), false.into());
        }
        shown.into()
    };
    let mut shown = json!({"stale": is_stale(snapshot), "errors": rows(&snapshot["errors"]).count(),
        "at": snapshot.get("at").or(snapshot.get("sampled_at")), "labels": {}});
    for key in FIELDS.iter().chain(&["sources"]) {
        shown[*key] = rows(&snapshot[*key]).map(public).collect();
    }
    for (id, label) in workers {
        shown["labels"][id] = json!({"name": label["name"], "state": label["state"], "peer_mail": label["peer_mail"],
            "mcp_status": label["mcp_status"]});
    }
    shown
}
/// Only display-safe public metadata and selected local receipt fields reach the view.
fn workspace_frame(
    snapshot: &Value,
    workers: &Map<String, Value>,
    titles: &HashMap<String, String>,
    host: &str,
) -> Value {
    let stale = is_stale(snapshot);
    let mut items: Vec<Value> = Vec::new();
    let mut online = 0;
    for row in rows(&snapshot["agents"]) {
        let key = text(&row["agent_id"]);
        let live = row["online"] == true && !is_stale(row) && !stale;
        online += usize::from(live);
        let label = clean(
            &first(row, &["label", "session_name"]).unwrap_or(key.clone()),
            100,
        );
        let mut item = json!({"id": clean(&key, 100), "name": label, "kind": "Agent",
            "state": if live { "online" } else { "offline" }});
        let role = row["workspace_role"].as_str().unwrap_or("");
        // Both ends count the same turn sample. Pane receipts only supply local controls.
        let shared = role == "worker";
        let local = !shared || row["workspace_local"] == true;
        let receipt = workers.get(&key).filter(|_| local);
        if live && (shared || receipt.is_some()) {
            let receipt = receipt.unwrap_or(&Value::Null);
            for (k, v) in receipt.as_object().into_iter().flatten() {
                item[k] = v.clone();
            }
            let (told, task, state) = match shared {
                true => (row, "task_id", "turn"),
                false => (receipt, "task", "state"),
            };
            let task = first(told, &[task]).unwrap_or_default();
            let title = titles.get(&task).unwrap_or(&task);
            let title = if title.is_empty() { &label } else { title };
            let own = first(receipt, &["name"]).unwrap_or(label.clone());
            let mut name = if shared || own.starts_with("task_") {
                title.clone()
            } else {
                own
            };
            let mut state = first(told, &[state]);
            if let Some(status) = first(receipt, &["mcp_status"]) {
                let kind = first(row, &["kind"]).unwrap_or("agent".into());
                name = format!("{} · {name}", clean(&kind, 12).to_uppercase());
                state = state.filter(|state| state != "unknown").or(Some(status));
            }
            item["name"] = clean(&name, 150).into();
            item["task"] = match (shared, task == *title) {
                (true, true) => "".into(),
                (true, false) => clean(&task, 100).into(),
                (false, _) => clean(title, 100).into(),
            };
            item["kind"] = "Worker".into();
            item["state"] = clean(&state.unwrap_or("unknown".into()), 100).into();
            item["remote"] = (!local).into();
        }
        let head = role == "head" || key.starts_with("head-");
        if live && (head || !role.is_empty() || item["kind"] == "Worker") {
            let node = clean(&first(row, &["node"]).unwrap_or(host.into()), 48);
            if head {
                item["kind"] = "Head".into();
                item["name"] = "Head".into();
            }
            item["name"] = format!("{node}  ›  {}", text(&item["name"])).into();
        }
        items.push(item);
    }
    items.sort_by_cached_key(|r| {
        (
            r["kind"] != "Worker",
            r["state"] == "offline",
            text(&r["name"]),
        )
    });
    let known: HashSet<String> = items.iter().map(|r| text(&r["id"])).collect();
    for group in ["sessions", "subagents", "panes"] {
        let kind = &group[..group.len() - 1];
        for row in rows(&snapshot[group]) {
            let Some(key) = first(row, &["session_id", "agent_id", "pane", "id"]) else {
                continue;
            };
            if row["agent_id"]
                .as_str()
                .is_some_and(|id| known.contains(id))
            {
                continue;
            }
            let label = first(row, &["label", "title", "session_name", "command"]);
            let source = row.get("source").map(text).unwrap_or_default();
            items.push(json!({"id": clean(&format!("{group}:{source}:{key}"), 100),
                "name": clean(&label.unwrap_or(key), 100), "kind": kind,
                "state": if truthy(&row["dead"]) { "exited" } else { kind }}));
        }
    }
    let count = |k: &str, v: &str| items.iter().filter(|r| r[k] == v).count();
    json!({"online": online, "heads": count("kind", "Head"), "workers": count("kind", "Worker"),
        "running": count("state", "running"), "partial": truthy(&snapshot["workspace_partial"]), "stale": stale,
        "queued": rows(&snapshot["messages"]).filter(|m| m["status"] == "queued").count(), "rows": items})
}

/// The steps of a running build, for a view that finds no log of it.
pub struct Milestones {
    pub name: String,
    /// When the last step was.
    pub at: Option<SystemTime>,
    pub lines: Vec<String>,
}
struct Build {
    unit: String,
    node: String,
    status: String,
    events: Vec<(i64, String)>,
}
/// Second-resolution start stamp of a build unit; None for every other name.
fn build_stamp(unit: &str) -> Option<u64> {
    let (revision, stamp) = unit
        .strip_prefix("mios-ps5-")?
        .strip_suffix(".service")?
        .split_once('-')?;
    ((7..=40).contains(&revision.len())
        && revision
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && (9..=12).contains(&stamp.len())
        && stamp.bytes().all(|b| b.is_ascii_digit()))
    .then(|| stamp.parse().ok())?
}
impl Build {
    fn journal(self) -> Milestones {
        let revision = self.unit.split('-').nth(2).unwrap_or("");
        let stage = self.events.iter().find(|(_, message)| {
            ["RUN ", "PASS ", "FAIL "]
                .iter()
                .any(|s| message.starts_with(s))
        });
        let last = self.events.len().saturating_sub(1);
        let line = |(i, (at, message)): (usize, &(i64, String))| {
            // The stage stays in sight after noisier steps.
            let stage = stage.filter(|(_, stage)| i == last && !message.ends_with(stage));
            let stage = stage.map_or(String::new(), |(_, stage)| format!("{stage} / "));
            format!("{}  step: {stage}{message}", clock(*at))
        };
        Milestones {
            name: format!("PS5-{}-{revision}.journal", self.node),
            at: self.events.last().map(|e| moment(e.0)),
            lines: self.events.iter().enumerate().map(line).collect(),
        }
    }
}
fn moment(seconds: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds as u64)
}
fn clock(at: i64) -> String {
    local_time(moment(at), "%H:%M:%S")
}
/// Milestone lines and what the monitor shows for them. In a pattern `~` skips to the last following literal, a final
/// `$` is the end of the line, and {..} captures: N digits, F a fraction, F4 one of at most four digits a side,
/// W a name, V a version, X twelve hex digits, U a capitalised word before a space or the end, or one of A|B.
const EVENTS: [(&str, &str); 13] = [
    ("[{RUN|PASS|FAIL}] {F4} ", "{}  {} stages"),
    (
        "[57-mios-sys-build] Attempt {F}: Building localhost/{W}",
        "Attempt {}  {}",
    ),
    ("npm warn deprecated", "npm  dependency deprecation warning"),
    ("Successfully installed uv-{V}", "Installed uv {}"),
    (
        "Progress: resolved {N}, reused {N}, downloaded {N}, added {N}",
        "Packages {} resolved {} reused {} downloaded {} added",
    ),
    ("[{F}] STEP {F}: {U}", "Image {}  step {}  {}"),
    ("STEP {F}: {RUN|COPY|FROM|ADD|ENV} ", "Container {}  {}"),
    (
        "[zcode] pnpm --filter @zcode/{cli|server|web}",
        "ZCode  {} build",
    ),
    ("[zcode] sha256: {X}", "ZCode  archive {}"),
    (
        "RuntimeError: Agent installer did not produce executable ~/{W}$",
        "ERROR  missing executable {}",
    ),
    (
        "[57-mios-sys-build] WARNING: Build ~ failed on attempt {F}",
        "FAILED  image attempt {}",
    ),
    (
        "[57-mios-sys-build] ERROR: Persistent build failure",
        "FAILED  image retries exhausted",
    ),
    ("VERIFIED-LOCAL-IMAGE$", "Image verified"),
];
pub fn event(line: &str) -> Option<String> {
    EVENTS.iter().find_map(|(pattern, template)| {
        let mut out = String::new();
        let mut found = scan(pattern, line)?.into_iter();
        for (i, part) in template.split("{}").enumerate() {
            if i > 0 {
                out += found.next()?;
            }
            out += part;
        }
        Some(out.chars().take(90).collect())
    })
}
fn scan<'a>(mut pattern: &str, mut line: &'a str) -> Option<Vec<&'a str>> {
    let run = |s: &str, ok: fn(char) -> bool| s.len() - s.trim_start_matches(ok).len();
    let digits = |s: &str| run(s, |c| c.is_ascii_digit());
    let mut found = Vec::new();
    while !pattern.is_empty() {
        if pattern == "$" {
            return line.is_empty().then_some(found);
        }
        if let Some(rest) = pattern.strip_prefix('~') {
            let next = &rest[..rest.find('{')?];
            let tail = line
                .rmatch_indices(next)
                .find_map(|(i, _)| scan(rest, &line[i..]))?;
            found.extend(tail);
            return Some(found);
        } else if let Some((token, rest)) =
            pattern.strip_prefix('{').and_then(|p| p.split_once('}'))
        {
            let len = match token {
                "N" => digits(line),
                "F" | "F4" => {
                    let above = digits(line);
                    let below = digits(line[above..].strip_prefix('/')?);
                    if above == 0 || below == 0 || (token == "F4" && above.max(below) > 4) {
                        return None;
                    }
                    above + 1 + below
                }
                "W" => run(line, |c| c.is_alphanumeric() || "_.-".contains(c)),
                "V" => run(line, |c| c.is_ascii_digit() || c == '.'),
                "X" => {
                    Some(12).filter(|n| run(line, |c| matches!(c, '0'..='9' | 'a'..='f')) >= *n)?
                }
                "U" => {
                    let len = run(line, |c| c.is_ascii_uppercase());
                    Some(len).filter(|n| matches!(line.as_bytes().get(*n), None | Some(b' ')))?
                }
                choices => choices.split('|').find(|c| line.starts_with(c))?.len(),
            };
            if len == 0 {
                return None;
            }
            found.push(&line[..len]);
            line = &line[len..];
            pattern = rest;
            if token == "RUN|PASS|FAIL" {
                // The stage counter is padded with any number of spaces.
                pattern = pattern.strip_prefix("] ")?;
                line = line.strip_prefix("] ")?.trim_start_matches(' ');
            }
        } else {
            let end = pattern.find(['{', '~', '$']).unwrap_or(pattern.len());
            line = line.strip_prefix(&pattern[..end])?;
            pattern = &pattern[end..];
        }
    }
    Some(found)
}
fn peer_builds() -> Vec<Build> {
    let now = epoch();
    let peers = state_home().join("mios/agent-relay");
    let peers = listed(&peers, "peer-", "-members.json");
    peers
        .iter()
        .filter_map(|p| peer_build(&private_json(p)?, now))
        .collect()
}
/// A peer's build sample, accepted only when it can carry nothing but milestones.
fn peer_build(peer: &Value, now: f64) -> Option<Build> {
    let item = &peer["build"];
    let unit = item["unit"].as_str().filter(|u| build_stamp(u).is_some())?;
    let node = item["node"].as_str().filter(|n| wordy(n, ".-", 64))?;
    let status = item["status"].as_str().filter(|s| {
        matches!(
            *s,
            "active" | "failed" | "inactive" | "deactivating" | "activating"
        )
    })?;
    let events = item["events"].as_array().filter(|e| e.len() <= 32)?;
    if !(0.0..25.0).contains(&(now - peer["sampled"].as_f64()?))
        || peer["members"][peer["peer"].as_str()?] != "head"
        || peer["node"] != node
    {
        return None;
    }
    let events = events.iter().map(|e| {
        let [stamp, message] = e.as_array()?.as_slice() else {
            return None;
        };
        let stamp = stamp.as_i64().filter(|t| (1..4102444800).contains(t))?;
        let message = message.as_str().filter(|m| wordy(m, " ./-", 90))?;
        Some((stamp, message.to_owned()))
    });
    Some(Build {
        unit: unit.into(),
        node: node.into(),
        status: status.into(),
        events: events.collect::<Option<_>>()?,
    })
}

pub const GIT_LOADING: &str = "Git state loading...";
const GIT_UNAVAILABLE: &str = "[dim]Git state unavailable[/]";
/// What the local views show. Its programs end with HALT.
pub struct Collector {
    halt: Halt,
    observed: Arc<Mutex<Observed>>,
    binary: Option<String>,
    state: String,
    relay: String,
    refresh: Duration,
    system: bool,
    node: String,
    stamps: Vec<(Option<(SystemTime, u64)>, PathBuf)>,
    pub config: toml::Value,
    titles: HashMap<String, String>,
    titles_at: Option<SystemTime>,
    git: (String, Option<Instant>),
    engine: (bool, Option<Instant>),
}
impl Collector {
    pub fn new(halt: Halt, observed: Arc<Mutex<Observed>>, request: &Value, system: bool) -> Self {
        let relay = &request["observation_request"];
        let mut collector = Collector {
            halt,
            observed,
            binary: relay["config"]["binary"].as_str().map(str::to_owned),
            state: text(&request["state"]),
            relay: relay.to_string(),
            refresh: refresh(relay),
            system,
            node: sys::hostname(),
            stamps: Vec::new(),
            config: toml::Value::Table(Default::default()),
            titles: HashMap::new(),
            titles_at: None,
            git: (GIT_LOADING.into(), None),
            engine: (false, None),
        };
        collector.reload();
        collector
    }
    fn run(mut self, tx: &SyncSender<Value>, wish: &Wish, colors: &Value, clients: Value) {
        let mut latest = json!({"rows": [], "stale": true});
        let mut sampled = json!({});
        let start = Instant::now();
        let (mut observe_at, mut sample_at) = (start, start);
        let (mut cpu, mut history) = (sys::cpu_times(), Vec::new());
        let mut cores = sys::cores();
        let mut shown = wish.page.load(Relaxed);
        loop {
            if Instant::now() >= observe_at {
                match self.observe() {
                    Some(frame) => latest = frame,
                    None => latest["stale"] = true.into(),
                }
                observe_at = Instant::now() + self.refresh;
                // A wish made while observing is met by this answer.
                wish.now.store(false, Relaxed);
            }
            let page = wish.page.load(Relaxed);
            if Instant::now() >= sample_at || page != shown {
                shown = page;
                for (key, value) in self.sample(page).as_object_mut().into_iter().flatten() {
                    sampled[key] = value.take();
                }
                sample_at = Instant::now() + Duration::from_secs(10);
            }
            let now = sys::cpu_times();
            let spent = now
                .zip(cpu)
                .map(|(now, cpu)| percent((now.0 - cpu.0, now.1 - cpu.1)));
            cpu = now;
            history.push(spent.unwrap_or(0));
            history.drain(..history.len().saturating_sub(120));
            let mut frame = latest.clone();
            for (key, value) in sampled.as_object().into_iter().flatten() {
                frame[key] = value.clone();
            }
            frame["colors"] = colors.clone();
            frame["clients"] = clients.clone();
            frame["cpu"] = spent.into();
            frame["ram"] = sys::memory().map(percent).into();
            frame["history"] = json!(history);
            frame["at"] = epoch().into();
            frame["psi"] = sys::cpu_pressure().into();
            frame["net"] = sys::network_up().into();
            frame["load"] = load().into();
            if matches!(page, 0 | 3) {
                let now = sys::cores();
                let spent = now.iter().zip(&cores);
                let spent: Vec<u64> = spent
                    .map(|(now, old)| percent((now.0 - old.0, now.1 - old.1)))
                    .collect();
                cores = now;
                frame["cores"] = spent.into();
                frame["memory"] = json!([sys::memory(), sys::swap()]);
                frame["traffic"] = json!(sys::network());
            }
            if tx.send(frame).is_err() {
                return;
            }
            let sent = Instant::now();
            loop {
                let every = Duration::from_millis(wish.every.load(Relaxed));
                let left = every.saturating_sub(sent.elapsed());
                if self.halt.wait(left.min(Duration::from_millis(100))) {
                    return;
                }
                if wish.now.swap(false, Relaxed) {
                    let now = Instant::now();
                    (observe_at, sample_at) = (now, now);
                    break;
                }
                if left.is_zero() || wish.page.load(Relaxed) != shown {
                    break;
                }
            }
        }
    }
    /// What changes slowly on PAGE: services and disk on each, build and flash activity on theirs, the rest on the
    /// system page.
    fn sample(&mut self, page: u8) -> Value {
        self.reload();
        let units = self.units();
        let services: Map<_, _> = units
            .iter()
            .map(
                |(label, state)| match (*state == "disabled by preset", self.system) {
                    (true, true) => (format!("{label} (preset)"), "disabled".into()),
                    (true, false) => (label.clone(), "disabled".into()),
                    _ => (label.clone(), state.clone()),
                },
            )
            .collect();
        let mut sampled =
            json!({"units": units, "services": services, "disk": sys::disk("/").map(percent)});
        if matches!(page, 0 | 4 | 5) {
            let (build, flash) = self.jobs();
            (sampled["build"], sampled["flash"]) = (build.into(), flash.into());
        }
        if !matches!(page, 0 | 3) {
            return sampled;
        }
        let user = ["USER", "USERNAME"]
            .iter()
            .find_map(|k| std::env::var(k).ok());
        let up = sys::uptime().unwrap_or_default().as_secs();
        let identity = format!(
            "{}@{}  ·  up {}h {}m",
            user.as_deref().unwrap_or("mios"),
            if self.node.is_empty() {
                "localhost"
            } else {
                &self.node
            },
            up / 3600,
            up % 3600 / 60
        );
        let mut git = self.git_status();
        for tag in [
            "[green]",
            "[dim]",
            "[yellow]",
            "[/green]",
            "[/dim]",
            "[/yellow]",
            "[/]",
            "[]",
        ] {
            git = git.replace(tag, "");
        }
        sampled["listeners"] = self.listeners().into();
        sampled["identity"] = clean(&identity, 100).into();
        sampled["git"] = clean(&git, 180).into();
        sampled["kernel"] = sys::kernel_release().into();
        sampled["model"] = sys::cpu_model().into();
        sampled["second_disk"] = sys::disk("/mnt/m").map(percent).into();
        sampled
    }
    pub fn call(&self, args: &[&str], seconds: u64) -> Option<(i32, String)> {
        self.halt.output(
            Command::new(args[0]).args(&args[1..]),
            "",
            Duration::from_secs(seconds),
        )
    }
    /// stdout of a command that succeeded.
    pub fn stdout(&self, args: &[&str], seconds: u64) -> Option<String> {
        self.call(args, seconds).filter(|r| r.0 == 0).map(|r| r.1)
    }
    /// Re-read the layered SSOT only after one of its files changed.
    pub fn reload(&mut self) {
        let root = sys::root();
        let paths = layers::resolve_layer_paths(root.as_deref());
        let stamp = |p: &PathBuf| {
            Some(fs::metadata(p).ok()?).and_then(|m| Some((m.modified().ok()?, m.len())))
        };
        let stamps: Vec<_> = paths.into_iter().map(|p| (stamp(&p), p)).collect();
        if stamps == self.stamps {
            return;
        }
        if let Ok(merged) = resolve_merged_tolerant(root.as_deref()) {
            self.config = merged;
            self.stamps = stamps;
        }
    }
    fn observe(&mut self) -> Option<Value> {
        let binary = self.binary.clone()?;
        let workers = self.workspace_labels();
        // A task list that cannot be read keeps the titles already known.
        let _ = self.read_titles(Path::new("tasks.jsonl"));
        let (code, out) = self.halt.output(
            sys::in_guest(&self.halt, &binary)
                .ok()?
                .args(["--state", &self.state, "--observe"]),
            &self.relay,
            Duration::from_secs(10),
        )?;
        let mut receipt: Value = serde_json::from_str(&out).ok().filter(|_| code == 0)?;
        let mut snapshot = receipt.get_mut("result")?.take();
        if receipt["ok"] != true
            || !["agents", "panes", "messages", "errors"]
                .iter()
                .all(|k| snapshot[*k].is_array())
        {
            return None;
        }
        merge_observed(
            &mut snapshot,
            &self.observed.lock().unwrap_or_else(PoisonError::into_inner),
        );
        let mut merged = snapshot.clone();
        merge_workspace(&mut merged, Path::new(&self.state), &self.node, epoch());
        let mut frame = workspace_frame(&merged, &workers, &self.titles, &self.node);
        // Without a workspace peer the inventory keeps every row, also those of one agent in several relays.
        let peers = rows(&merged["sources"]).any(|r| text(&r["source"]).starts_with("workspace/"));
        frame["inventory"] = inventory(if peers { &merged } else { &snapshot }, &workers);
        Some(frame)
    }
    fn read_titles(&mut self, path: &Path) -> io::Result<()> {
        let meta = fs::metadata(path)?;
        let stamp = Some(meta.modified()?);
        if stamp == self.titles_at || meta.len() >= 64 << 20 {
            return Ok(());
        }
        let mut titles = HashMap::new();
        for line in BufReader::new(File::open(path)?).lines() {
            let task: Value = serde_json::from_str(&line?)?;
            if truthy(&task["title"]) {
                let title = format!("#{} {}", text(&task["number"]), text(&task["title"]));
                titles.insert(text(&task["id"]), clean(&title, 200));
            }
        }
        (self.titles, self.titles_at) = (titles, stamp);
        Ok(())
    }
    /// Join visible worker panes to their own current launch receipts only.
    fn workspace_labels(&self) -> Map<String, Value> {
        let format = "#{pane_id}\t#{@mios-worker-launch-id}\t#{@mios-task-caption}\t#{pane_title}";
        let mut labels = Map::new();
        let panes = self.call(&["tmux", "list-panes", "-a", "-F", format], 1);
        for line in panes
            .iter()
            .filter(|_| !self.state.is_empty())
            .flat_map(|p| p.1.lines())
        {
            if let [pane, launch, caption, title] = line.splitn(4, '\t').collect::<Vec<_>>()[..] {
                let named = launch.len() == 64
                    && launch
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                let path = Path::new(&self.state)
                    .join("worker-launches")
                    .join(format!("{launch}.json"));
                if let Some(receipt) = Some(path)
                    .filter(|p| named && fs::metadata(p).is_ok_and(|m| m.len() <= 65536))
                    .and_then(|p| serde_json::from_str(&fs::read_to_string(p).ok()?).ok())
                {
                    labels.extend(worker_label(&receipt, pane, launch, caption, title));
                }
            }
        }
        labels
    }
    /// The state of every service of this system, in the service manager's words or by its preset.
    fn units(&self) -> Map<String, Value> {
        let mut result = Map::new();
        for (scope, units) in [
            (
                None,
                &[
                    ("Daemon", "mios-daemon.service"),
                    ("miosd", "miosd.service"),
                    ("AI", "mios-ai-pod.service"),
                    ("Pipe", "mios-agent-pipe.service"),
                ][..],
            ),
            (
                Some("--user"),
                &[("Dispatch", "mios-workspace-dispatch.service")][..],
            ),
        ] {
            let mut args = vec!["systemctl"];
            args.extend(scope);
            args.extend([
                "show",
                "--no-pager",
                "-p",
                "Id,ActiveState,UnitFileState,UnitFilePreset",
            ]);
            args.extend(units.iter().map(|u| u.1));
            let states = service_states(&self.call(&args, 1).unwrap_or_default().1);
            for (label, unit) in units {
                let state = states.get(*unit).map_or("unknown", String::as_str);
                result.insert((*label).to_owned(), state.into());
            }
        }
        result
    }
    fn log_rows(paths: &[PathBuf]) -> Vec<Value> {
        let found: Vec<_> = paths
            .iter()
            .filter_map(|p| Some((p, fs::metadata(p).ok().filter(|m| m.is_file())?)))
            .collect();
        let row = |(path, meta): &(&PathBuf, fs::Metadata)| {
            let changed = meta.modified().map(|t| local_time(t, "%b %d %H:%M"));
            json!({"id": logs::row_id(path), "kind": "Log",
                "name": clean(&path.file_name().unwrap_or_default().to_string_lossy(), 100),
                "task": format!("{} KiB", meta.len() / 1024), "state": changed.unwrap_or_default()})
        };
        found.iter().map(row).collect()
    }
    /// Build logs of [monitor.build] and the explicit overrides, oldest first.
    pub fn build_logs(&self) -> Vec<PathBuf> {
        let own = ["MIOS_UNIFIED_LOG", "MIOS_BUILD_LOG"]
            .into_iter()
            .filter_map(variable);
        let directories = variable("MIOS_LOG_DIR")
            .into_iter()
            .chain(self.strings("monitor.build.log_dirs"));
        let patterns = self.strings("monitor.build.patterns");
        let logs =
            directories.flat_map(|d| patterns.iter().flat_map(move |p| glob(&format!("{d}/{p}"))));
        by_age(own.map(PathBuf::from).chain(logs))
    }
    /// Installer and flash logs the launchers leave in the temporary and log directories, newest first.
    pub fn flash_logs(&self) -> Vec<PathBuf> {
        let temp = ["TMPDIR", "TEMP", "TMP"]
            .into_iter()
            .filter_map(variable)
            .find(|d| Path::new(d).is_dir());
        // The Windows installer also runs as an administrator, whose own directory is the system's.
        let system = variable("SystemRoot").map(|root| format!("{root}/Temp"));
        let temp = [
            variable("TEMP"),
            Some(temp.unwrap_or("/tmp".into())),
            system,
        ];
        let fixed = temp.into_iter().flatten().flat_map(|directory| {
            ["field-install", "field-flash", "cat-install", "cat-flash"]
                .map(|name| format!("{directory}/mios-{name}.log"))
        });
        let kept = self
            .strings("monitor.build.log_dirs")
            .into_iter()
            .flat_map(|directory| {
                [
                    "mios-install-live.log",
                    "mios-field-*.log",
                    "MiOS-Field*.log",
                    "mios-cat-*.log",
                    "flash-*.log",
                ]
                .map(|name| format!("{directory}/{name}"))
            });
        let kept = kept.flat_map(|pattern| glob(&pattern));
        let mut found = by_age(fixed.map(PathBuf::from).chain(kept));
        found.reverse();
        found
    }
    fn strings(&self, key: &str) -> Vec<String> {
        let list = at(&self.config, key).and_then(toml::Value::as_array);
        let texts = list.into_iter().flatten().filter_map(toml::Value::as_str);
        texts.map(str::to_owned).collect()
    }
    /// The first running build: the mirror of its log here, else its steps.
    pub fn active_build(&self) -> Option<Result<PathBuf, Milestones>> {
        let active = |status: &str| status == "active";
        let local = self.local_unit().filter(|unit| active(&unit.1));
        let build = match local {
            Some((unit, _)) => Err(unit),
            None => Ok(peer_builds().into_iter().find(|b| active(&b.status))?),
        };
        let unit = build.as_ref().map_or_else(|unit| unit, |build| &build.unit);
        let mirror = state_home()
            .join("mios/build-journals")
            .join(format!("{unit}.log"));
        if fs::symlink_metadata(&mirror).is_ok_and(|m| m.is_file() && sys::owned(&m)) {
            return Some(Ok(mirror));
        }
        let build = build.or_else(|unit| self.steps(unit, "active".into()).ok_or(()));
        Some(Err(build.ok()?.journal()))
    }
    /// Build and flash activity as metadata, never log bodies or command lines.
    fn jobs(&self) -> (Vec<Value>, Vec<Value>) {
        let mut logs = self.build_logs();
        logs.reverse();
        let (mut builds, mut flash) = (Self::log_rows(&logs), Self::log_rows(&self.flash_logs()));
        let args = [
            "systemctl",
            "list-units",
            "--state=running",
            "--type=service",
            "--no-legend",
            "--plain",
            "--no-pager",
            "mios-*",
        ];
        for line in self.call(&args, 2).iter().flat_map(|r| r.1.lines()) {
            let unit = line.split_whitespace().next().unwrap_or("");
            if unit.starts_with("mios-")
                && (unit.contains("flash")
                    || unit.contains("build")
                    || unit.starts_with("mios-ps5-"))
            {
                let group = if unit.contains("flash") {
                    &mut flash
                } else {
                    &mut builds
                };
                let unit = clean(unit, 100);
                group.insert(
                    0,
                    json!({"id": unit, "name": unit, "state": "running", "kind": "Unit"}),
                );
            }
        }
        let local = self
            .local_unit()
            .and_then(|(unit, status)| self.steps(unit, status));
        for item in local.into_iter().chain(peer_builds()) {
            let events = item.events.iter().rev();
            let events = events.map(|(at, message)| format!("{}  {message}", clock(*at)));
            let events: Vec<String> = events.collect();
            builds.retain(|row| row["id"] != item.unit);
            let mut rows = vec![
                json!({"id": item.unit, "name": format!("PS5 · {}", item.node), "kind": "Build",
                "state": if item.status == "active" { "running" } else { &item.status },
                "task": events.first().map_or("", String::as_str)}),
            ];
            for (i, line) in events.iter().enumerate() {
                let failed = line.contains("FAIL") || line.contains("ERROR");
                rows.push(
                    json!({"id": format!("{}/{i}", item.unit), "name": line, "kind": "Event",
                    "state": if failed { "failed" } else { "" }}),
                );
            }
            builds.splice(..0, rows);
        }
        (builds, flash)
    }
    /// The newest build unit here and its state.
    fn local_unit(&self) -> Option<(String, String)> {
        let units = self.stdout(
            &[
                "systemctl",
                "list-units",
                "--all",
                "--type=service",
                "--plain",
                "--no-legend",
                "--no-pager",
                "mios-ps5-*",
            ],
            4,
        )?;
        let unit = units
            .lines()
            .rev()
            .filter_map(|l| l.split_whitespace().next())
            .max_by_key(|u| build_stamp(u))
            .filter(|u| build_stamp(u).is_some())?;
        let status = self.stdout(
            &["systemctl", "show", unit, "-p", "ActiveState", "--value"],
            4,
        )?;
        Some((unit.into(), status.trim().into()))
    }
    /// Structured milestones of the build UNIT here.
    fn steps(&self, unit: String, status: String) -> Option<Build> {
        // Stage and retry context is kept apart from noisy package logs.
        let mut events = self.milestones(&unit, r"^\[(RUN|PASS|FAIL)\] +\d+/\d+ ", "1")?;
        events.extend(self.milestones(&unit, r"^(\[57-mios-sys-build\] (Attempt |WARNING: Build |ERROR: Persistent)|RuntimeError: Agent installer)", "6")?);
        events.extend(self.milestones(&unit, r"^(\[zcode\]|\[\d+/\d+\] STEP |STEP |npm warn deprecated|Successfully installed uv-|Progress: resolved )", "24")?);
        events.sort_by_key(|e| e.0);
        events.drain(..events.len().saturating_sub(32));
        Some(Build {
            unit,
            node: self.node.clone(),
            status,
            events,
        })
    }
    fn milestones(&self, unit: &str, pattern: &str, count: &str) -> Option<Vec<(i64, String)>> {
        // With --grep and -n, journalctl returns newest first and exits 1 on no matches.
        let (code, out) = self.call(
            &[
                "journalctl",
                "-b",
                "-u",
                unit,
                "-n",
                count,
                "-o",
                "short-unix",
                "--no-pager",
                "--grep",
                pattern,
            ],
            4,
        )?;
        let parse = |line: &str| {
            let (prefix, message) = line.split_once(": ")?;
            let stamp: f64 = prefix.split_whitespace().next()?.parse().ok()?;
            Some((stamp as i64, event(message)?))
        };
        match code {
            0 => Some(out.lines().rev().filter_map(parse).collect()),
            1 => Some(Vec::new()),
            _ => None,
        }
    }
    /// Every [ports] row in the order of the settings, then the two engines, which have port 0.
    pub fn services_up(&mut self) -> Vec<Service> {
        let offset = stack_offset_of(&self.config);
        let listening = sys::tcp_listeners();
        let ports = at(&self.config, "ports").and_then(toml::Value::as_table);
        let ports = ports.into_iter().flatten().filter_map(|(name, port)| {
            let port = port.as_integer().filter(|_| name != "stack_id")?;
            let port = if port == 53 {
                port
            } else {
                port.saturating_add(offset)
            };
            let open =
                |p: &HashSet<u16>| u16::try_from(port).is_ok_and(|n| n > 0 && p.contains(&n));
            Some(Service {
                name: name.clone(),
                port,
                up: listening.as_ref().map(open),
            })
        });
        let mut rows: Vec<_> = ports.collect();
        let wsl = sys::wsl(&self.halt);
        if self
            .engine
            .1
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            let info = self
                .stdout(&["podman", "info", "--format", "json"], 2)
                .unwrap_or_default();
            self.engine = (engine_ready(&info), Some(Instant::now()));
        }
        let engines = [("wsl-engine", wsl), ("podman-machine", self.engine.0)];
        rows.extend(engines.map(|(name, up)| Service {
            name: name.into(),
            port: 0,
            up: Some(up),
        }));
        rows
    }
    fn listeners(&mut self) -> Vec<String> {
        let mut rows = self.services_up();
        let key = |r: &Service| (r.port != 0, r.up != Some(true));
        rows.sort_by(|a, b| (key(a), &a.name).cmp(&(key(b), &b.name)));
        listener_rows(&rows, sys::udp_ports().as_ref())
    }
    /// Root-tree status, scanned at most once per [terminal.desktop.views.logs].poll_s for all dashboards.
    pub fn git_status(&mut self) -> String {
        let ttl = interval(&self.config, "logs", 30.0);
        if let Some(ttl) = ttl.filter(|ttl| self.git.1.is_none_or(|t| t.elapsed() >= *ttl)) {
            // While another dashboard scans with nothing published yet, keep this line and ask again next pass.
            if let Some(value) = git_state(&self.halt, ttl) {
                self.git = (value, Some(Instant::now()));
            }
        }
        self.git.0.clone()
    }
}
/// Whether `podman info` described its host.
fn engine_ready(info: &str) -> bool {
    let info: Value = serde_json::from_str(info).unwrap_or_default();
    info["host"].is_object() && truthy(&info["host"])
}
/// How often [terminal.desktop.views] asks VIEW to be read; None when it is not a positive number of seconds.
pub fn interval(config: &toml::Value, view: &str, default: f64) -> Option<Duration> {
    let value = at(config, &format!("terminal.desktop.views.{view}.poll_s"));
    let seconds = value.map_or(Some(default), |v| {
        v.as_float().or(v.as_integer().map(|i| i as f64))
    });
    let seconds = seconds.filter(|s| *s > 0.0)?;
    Duration::try_from_secs_f64(seconds).ok()
}
/// Branch and change counts of the root tree with rich-style tags, or None while another dashboard makes the first scan.
pub fn git_state(halt: &Halt, ttl: Duration) -> Option<String> {
    let roots = [
        std::env::var_os("MIOS_ROOT")
            .filter(|r| !r.is_empty())
            .map(PathBuf::from),
        std::env::current_dir().ok(),
        sys::root(),
    ];
    let fixed = [
        "/workspaces/MiOS",
        "/",
        "/mnt/m",
        r"C:\MiOS",
        r"C:\mios-bootstrap",
    ];
    let mut roots = roots
        .into_iter()
        .chain(fixed.map(|p| Some(p.into())))
        .flatten();
    let root = roots.find(|r| r.join(".git").exists());
    // Not canonicalize: on Windows that gives a \\?\ path, which git may refuse to work in.
    let Some(root) = root.and_then(|r| std::path::absolute(r).ok()) else {
        return Some("[dim]Git repo not found[/]".into());
    };
    let id = sha256_hex(root.as_os_str().as_encoded_bytes());
    let name = format!("git-status-{}", &id[..16]);
    let scan = || {
        let mut git = Command::new("git");
        git.args(["--no-optional-locks", "status", "--porcelain", "-b"])
            .current_dir(&root);
        match halt.output(&mut git, "", Duration::from_secs(2)) {
            Some((0, out)) => git_line(&out).into(),
            _ => GIT_UNAVAILABLE.into(),
        }
    };
    let shown = shared_probe(halt, probe_directory(), &name, ttl, scan)?;
    shown.as_str().map(str::to_owned)
}
/// Run one probe per INTERVAL for all of this user's dashboards. The winner of a non-blocking lock publishes its
/// result in the private runtime directory; the others reuse it, or the last one (None before the first). A null
/// result is a failure and is not published.
pub fn shared_probe(
    halt: &Halt,
    directory: Option<PathBuf>,
    name: &str,
    interval: Duration,
    produce: impl Fn() -> Value,
) -> Option<Value> {
    let Some(directory) = directory else {
        return Some(produce());
    };
    let path = directory.join(format!("{name}.json"));
    let published = |max_age: Option<Duration>| -> Option<Value> {
        let mut file = File::open(&path).ok()?;
        let (meta, link) = (file.metadata().ok()?, fs::symlink_metadata(&path).ok()?);
        let age = meta.modified().ok()?.elapsed().unwrap_or_default();
        if link.is_symlink()
            || sys::file_id(&meta) != sys::file_id(&link)
            || max_age.is_some_and(|m| age >= m)
        {
            return None;
        }
        let mut body = String::new();
        file.read_to_string(&mut body).ok()?;
        serde_json::from_str::<Value>(&body)
            .ok()?
            .get_mut("value")
            .map(Value::take)
    };
    if let Some(value) = published(Some(interval)) {
        return Some(value);
    }
    let lock = directory.join(format!("{name}.json.lock"));
    let linked = fs::symlink_metadata(&lock).is_ok_and(|m| m.is_symlink());
    let mut options = sys::private_file();
    options.create(true).truncate(true);
    let Some(lock) = (!linked).then(|| options.open(lock).ok()).flatten() else {
        return Some(produce());
    };
    if lock.try_lock().is_err() {
        return published(None);
    }
    if let Some(value) = published(Some(interval)) {
        return Some(value);
    }
    let value = produce();
    if halt.wait(Duration::ZERO) {
        return None;
    }
    if value.is_null() {
        return Some(value);
    }
    let tmp = directory.join(format!("{name}.json.{}.0.tmp", std::process::id()));
    let written = sys::private_file().create_new(true).open(&tmp);
    let written =
        written.and_then(|mut f| f.write_all(json!({"value": value}).to_string().as_bytes()));
    if written.is_err() || fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
    // Closing alone leaves the lock with a child that is just being started.
    let _ = lock.unlock();
    Some(value)
}
/// This user's private probe cache, or None without a trustworthy runtime directory.
pub fn probe_directory() -> Option<PathBuf> {
    probe_directory_in(std::env::var_os("XDG_RUNTIME_DIR")?.as_ref())
}
fn probe_directory_in(base: &Path) -> Option<PathBuf> {
    if !base.is_absolute() || !base.is_dir() {
        return None;
    }
    let directory = base.join("mios-mon");
    let _ = sys::create_private_dir(&directory);
    let meta = fs::symlink_metadata(&directory).ok()?;
    (meta.is_dir() && sys::private(&meta)).then_some(directory)
}
fn git_line(out: &str) -> String {
    let mut lines = out.lines();
    let branch = lines
        .next()
        .map_or("unknown".into(), |l| l.replace("##", ""));
    let (mut staged, mut modified, mut untracked) = (0, 0, 0);
    for line in lines.filter(|l| l.len() > 1) {
        let state = line.as_bytes();
        if state.starts_with(b"??") {
            untracked += 1;
            continue;
        }
        staged += usize::from(!matches!(state[0], b' ' | b'?'));
        modified += usize::from(state[1] != b' ');
    }
    format!(
        "Branch: {} | [green]{staged} staged[/] | [yellow]{modified} mod[/] | [dim]{untracked} untracked[/]",
        branch.trim()
    )
}
fn worker_label(
    receipt: &Value,
    pane: &str,
    launch: &str,
    caption: &str,
    title: &str,
) -> Option<(String, Value)> {
    if receipt["launch_id"] != launch || receipt["pane"] != pane {
        return None;
    }
    let task = first(receipt, &["current_task_id"]).unwrap_or_else(|| text(&receipt["task_id"]));
    let prefix = format!(
        "{}:",
        &sha256_hex(format!("{launch}:{task}").as_bytes())[..20]
    );
    let label = caption.strip_prefix(&prefix).unwrap_or(title);
    let worker = receipt["worker_id"]
        .as_str()
        .filter(|_| !label.is_empty())?;
    let field = |key: &str, limit| clean(&first(receipt, &[key]).unwrap_or_default(), limit);
    let mut row = json!({"name": clean(label, 48), "kind": "Worker", "task": clean(&task, 100), "pane": pane,
        "launch": launch, "goal": field("native_goal", 40), "checkout": field("checkout_status", 40),
        "checkpoint": field("checkpoint_revision", 16), "worktree": field("worktree", 180),
        "blocker": field("blocker", 160),
        "state": clean(&first(receipt, &["headless_status"]).unwrap_or("unknown".into()), 18)});
    let started = receipt["state"] == "cli_started";
    let cli = json!([
        receipt["cli_pid"],
        receipt["cli_start"],
        receipt["generation"]
    ]);
    let goal = text(&receipt["native_goal"]).to_lowercase();
    let halted = ["paused", "blocked", "usagelimited", "budgetlimited"]
        .contains(&goal.rsplit('_').next().unwrap_or(""));
    // An interactive program reports no turn; its use of the relay is the only thing seen of it.
    if started
        && receipt["agent"] == "agy"
        && receipt["execution"] == "interactive"
        && cli.as_array().is_some_and(|parts| parts.iter().all(truthy))
        && receipt["interactive_mcp_cli"] == cli
        && receipt["interactive_mcp_evidence"] == "context_receive_send_observed"
        && !halted
        && first(receipt, &["paused", "blocker", "headless_status"]).is_none()
    {
        (row["state"], row["mcp_status"]) = ("".into(), "MCP observed".into());
    }
    // Only broker-owned receipt enums are displayable; leaving the queue is never called an acknowledgment.
    let mail = match receipt["peer_wake_status"].as_str() {
        Some("submitted") => "Peer mail: turn submitted",
        Some("terminal_unacked") => "Peer mail: still unacked",
        Some("terminal_not_in_queue") => "Peer mail: no longer queued",
        _ => "",
    };
    if started && !mail.is_empty() {
        row["peer_mail"] = mail.into();
    }
    Some((worker.into(), row))
}
fn service_states(show: &str) -> HashMap<String, String> {
    show.trim()
        .split("\n\n")
        .map(|block| {
            let fields: HashMap<_, _> = block.lines().filter_map(|l| l.split_once('=')).collect();
            let get = |key: &str| fields.get(key).copied().unwrap_or("");
            let state = match (
                get("ActiveState"),
                get("UnitFileState"),
                get("UnitFilePreset"),
            ) {
                ("inactive", "disabled", "disabled") => "disabled by preset",
                ("inactive", "disabled", _) => "disabled",
                (state, ..) if fields.contains_key("ActiveState") => state,
                _ => "unknown",
            };
            (get("Id").to_owned(), state.to_owned())
        })
        .collect()
}
/// One row of the settings' ports or an engine (port 0); `up` is None where the system does not tell.
pub struct Service {
    pub name: String,
    pub port: i64,
    pub up: Option<bool>,
}
/// Local observations, not health conclusions for remote services.
fn listener_rows(rows: &[Service], udp: Option<&HashSet<u16>>) -> Vec<String> {
    let line = |Service { name, port, up }: &Service| {
        let bound = u16::try_from(*port).unwrap_or(0);
        let (label, up) = match (name.as_str(), *up) {
            (_, up) if *port == 0 => (
                if up == Some(true) {
                    "online"
                } else {
                    "offline"
                },
                up,
            ),
            (name, _) if name.ends_with("_internal") => ("container port", Some(false)),
            ("node", _) if udp.is_some_and(|p| p.contains(&bound)) => ("UDP bound", Some(true)),
            (_, None) => ("unknown", None),
            ("registry", Some(false)) if registry_responding(bound) => ("registry API", Some(true)),
            (_, Some(true)) => ("TCP listen", Some(true)),
            _ => ("no local TCP", Some(false)),
        };
        let port = if *port == 0 {
            "engine".into()
        } else {
            port.to_string()
        };
        let mark = up.map_or('?', |up| if up { '●' } else { '○' });
        format!("{mark} {name}  {port}  {label}")
    };
    rows.iter().map(line).collect()
}
/// Rootful Podman can publish a registry via NAT without a host socket.
fn registry_responding(port: u16) -> bool {
    let ask = || -> io::Result<bool> {
        let limit = Duration::from_millis(400);
        let mut stream =
            TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), limit)?;
        let until = Instant::now() + limit;
        stream.set_write_timeout(Some(limit))?;
        // In one piece: a server may answer and close after its first read.
        let request = format!(
            "HEAD /v2/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept-Encoding: identity\r\n\r\n"
        );
        stream.write_all(request.as_bytes())?;
        let (mut reply, mut chunk) = (Vec::new(), [0; 1024]);
        while !reply.windows(4).any(|w| w == b"\r\n\r\n") && reply.len() < 65536 {
            // A zero timeout is an error, which ends the wait at the deadline.
            stream.set_read_timeout(Some(until.saturating_duration_since(Instant::now())))?;
            match stream.read(&mut chunk)? {
                0 => break,
                n => reply.extend_from_slice(&chunk[..n]),
            }
        }
        let reply = String::from_utf8_lossy(&reply);
        let mut lines = reply.lines();
        let status = lines.next().unwrap_or("");
        Ok(status.starts_with("HTTP/")
            && matches!(status.split_whitespace().nth(1), Some("200" | "401"))
            && lines
                .take_while(|l| !l.is_empty())
                .filter_map(|l| l.split_once(':'))
                .any(|(k, v)| {
                    k.eq_ignore_ascii_case("Docker-Distribution-Api-Version")
                        && v.trim() == "registry/2.0"
                }))
    };
    port > 0 && ask().unwrap_or(false)
}
pub fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}
/// The regular files among PATHS, oldest first.
fn by_age(paths: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let paths: BTreeSet<PathBuf> = paths.collect();
    let aged = paths.into_iter().filter_map(|path| {
        let meta = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
        Some((meta.modified().ok()?, path))
    });
    let mut found: Vec<_> = aged.collect();
    found.sort();
    found.into_iter().map(|f| f.1).collect()
}
pub fn percent((part, whole): (f64, f64)) -> u64 {
    if whole <= 0.0 {
        return 0;
    }
    ((part / whole * 1000.0).round() / 10.0)
        .round_ties_even()
        .clamp(0.0, 100.0) as u64
}
/// The load average of the last minute, "-" where the system keeps none.
pub fn load() -> String {
    sys::load_average().map_or("-".into(), |l| format!("{:.2}", l[0]))
}
pub fn local_time(at: SystemTime, format: &str) -> String {
    DateTime::<Local>::from(at).format(format).to_string()
}
pub fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
pub fn state_home() -> PathBuf {
    let set = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    set("XDG_STATE_HOME").unwrap_or_else(|| {
        let home = std::env::home_dir().unwrap_or_default();
        home.join(".local/state")
    })
}
pub fn listed(directory: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let entries = fs::read_dir(directory).into_iter().flatten().flatten();
    let named = |name: &str| {
        name.strip_prefix(prefix)
            .is_some_and(|rest| rest.ends_with(suffix))
    };
    entries
        .filter(|e| e.file_name().to_str().is_some_and(named))
        .map(|e| e.path())
        .collect()
}
/// A JSON file of at most 1 MiB that only this user can read or replace.
pub fn private_json(path: &Path) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.is_symlink() || !sys::private(&meta) || meta.len() > 1 << 20 {
        return None;
    }
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}
/// The root PATTERN starts at, "" for a relative one, and the rest. A Windows path may use either slash.
fn rooted(pattern: &str, windows: bool) -> (PathBuf, String) {
    let pattern = if windows {
        pattern.replace('\\', "/")
    } else {
        pattern.into()
    };
    let drive = usize::from(windows && pattern.get(1..3) == Some(":/")) * 2;
    let root = drive + usize::from(pattern[drive..].starts_with('/'));
    (pattern[..root].into(), pattern[root..].into())
}
/// Shell-style paths matching PATTERN; `*` never crosses a slash or matches a leading dot.
pub fn glob(pattern: &str) -> Vec<PathBuf> {
    let (root, pattern) = rooted(pattern, cfg!(windows));
    let mut found = vec![root];
    for part in pattern.split('/').filter(|p| !p.is_empty()) {
        if !part.contains(['*', '?', '[']) {
            found.iter_mut().for_each(|p| p.push(part));
            continue;
        }
        let glyphs: Vec<char> = part.chars().collect();
        let entries = found.iter().flat_map(|p| {
            let here = if p.as_os_str().is_empty() {
                Path::new(".")
            } else {
                p
            };
            fs::read_dir(here)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let hidden = name.starts_with('.') && !part.starts_with('.');
                    (!hidden && wild(&glyphs, &name.chars().collect::<Vec<_>>()))
                        .then(|| p.join(name))
                })
        });
        found = entries.collect();
    }
    found.retain(|p| fs::symlink_metadata(p).is_ok());
    found
}
fn wild(pattern: &[char], name: &[char]) -> bool {
    let Some((glyph, rest)) = pattern.split_first() else {
        return name.is_empty();
    };
    if *glyph == '*' {
        return (0..=name.len()).any(|i| wild(rest, &name[i..]));
    }
    let Some((c, after)) = name.split_first() else {
        return false;
    };
    let negated = usize::from(rest.first() == Some(&'!'));
    let end = rest
        .iter()
        .skip(negated + 1)
        .position(|c| *c == ']')
        .map(|i| i + negated + 1);
    if let Some(end) = end.filter(|_| *glyph == '[') {
        let (mut set, mut hit) = (&rest[negated..end], false);
        while let Some(low) = set.first() {
            let range = set.len() > 2 && set[1] == '-';
            let high = if range { &set[2] } else { low };
            hit |= (low..=high).contains(&c);
            set = &set[if range { 3 } else { 1 }..];
        }
        return hit != (negated == 1) && wild(&rest[end + 1..], after);
    }
    (*glyph == '?' || glyph == c) && wild(rest, after)
}

pub fn items(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array().into_iter().flatten()
}
pub fn rows(list: &Value) -> impl Iterator<Item = &Value> {
    items(list).filter(|r| r.is_object())
}
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}
/// The text Python's str() shows for a JSON scalar.
pub fn text(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
/// The first of KEYS that ROW sets to something.
pub fn first(row: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().map(|k| &row[*k]).find(|v| truthy(v)).map(text)
}
/// One to MAX word characters or EXTRA ones.
fn wordy(s: &str, extra: &str, max: usize) -> bool {
    (1..=max).contains(&s.chars().count())
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || extra.contains(c))
}
/// Peer metadata as literal text: no control, format (bidi, joiners, tags) or private-use characters.
pub fn clean(value: &str, limit: usize) -> String {
    let hidden = |c: &char| {
        c.is_control()
            || matches!(c, '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{890}' | '\u{891}'
                | '\u{8e2}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}'
                | '\u{e000}'..='\u{f8ff}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
                | '\u{13430}'..='\u{1343f}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e007f}' | '\u{f0000}'..='\u{10ffff}')
    };
    value.chars().filter(|c| !hidden(c)).take(limit).collect()
}
fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn put(path: PathBuf, body: &str, mode: u32) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
    }
    fn receipt(sampled: i64) -> String {
        json!({"head": "head-one-11111111", "peer": "head-two-22222222", "gateway": "peer-545fd5aaf5cc17b6",
            "sampled": sampled, "node": "blade2", "token": "never-export",
            "local_members": {"head-one-11111111": "head", "w-one": "task_1", "gone": "x"},
            "members": {"head-two-22222222": "head", "r-one": "task_2", "r-two": "free text"},
            "local_turns": {"w-one": "waiting"}, "turns": {"r-one": "running", "r-two": "weird"}})
        .to_string()
    }

    /// Does nothing by itself: `monitor_frame` runs it with the fixture's environment.
    #[test]
    #[ignore = "child process of live_probes_and_the_monitor_frame"]
    fn probe() {
        let Some(path) = std::env::var_os("MIOS_FEED_PROBE") else {
            return;
        };
        let request = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        let feed = start(&request, 0).unwrap();
        println!();
        let take = || feed.frames.recv_timeout(Duration::from_secs(20)).unwrap();
        for _ in 0..3 {
            take();
        }
        println!("frame {}", take());
    }

    /// The frame must equal the one the Python monitor built from the same fixture.
    fn monitor_frame() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_str().unwrap();
        let at = |name: &str| dir.path().join(name);
        let launch = "a".repeat(64);
        let cap = &sha256_hex(format!("{launch}:task_1").as_bytes())[..20];
        let launched = format!("relay/worker-launches/{launch}.json");
        for (name, body) in [
            ("panes", format!("%1\t{launch}\t{cap}:cap one\ttitle\n%3\t\t\tplain\n")),
            (&launched, json!({"launch_id": launch, "pane": "%1",
            "task_id": "task_0", "current_task_id": "task_1", "worker_id": "w-one", "headless_status": "running",
            "state": "cli_started", "peer_wake_status": "submitted"}).to_string()),
            ("relay/peer-545fd5aaf5cc17b6-members.json", receipt(epoch() as i64)),
            ("cwd/tasks.jsonl", "{\"id\":\"task_1\",\"number\":1,\"title\":\"First\\u0007 task\"}\n".into()),
            ("receipt", json!({"ok": true, "result": {"agents": [
                {"agent_id": "head-one-11111111", "online": true}, {"agent_id": "w-one", "online": true},
                {"agent_id": "off", "label": "Off"}, {"agent_id": "ghost", "online": true, "source": "workspace/x"}],
            "panes": [{"pane": "%9", "title": "T", "dead": true}], "messages": [{"status": "queued"}],
            "errors": [], "sources": [{"source": "local"}]}}).to_string()),
            ("global", "{\"agents\":[{\"agent_id\":\"sys\",\"source\":\"system/root\",\"online\":true}],\"messages\":[],\"panes\":[],\"sessions\":[],\"subagents\":[],\"sources\":[{\"source\":\"system\"}],\"errors\":[]}\n".into()),
            ("logs/mios-a-build/build-1.log", "x".repeat(3000)),
            ("mios.toml", format!("[monitor.build]\nlog_dirs = ['{d}/logs/mios-*-build']\npatterns = ['build*.log']\n[ports]\nstack_id = 1\ndns = 53\nweb_internal = 99\n")),
            ("request", json!({"observation_command": [at("bin/observer")], "state": at("relay"),
            "colors": {"success": "#00ff00", "accent": ""}, "agents": [{"name": "cli", "installed": true, "mcp": true}],
            "observation_request": {"action": "observe", "observation": {"refresh_s": 1},
                "config": {"binary": at("bin/relay"), "max_state_bytes": 65536}}}).to_string()),
        ] {
            put(at(name), &body, 0o600);
        }
        File::options()
            .write(true)
            .open(at("logs/mios-a-build/build-1.log"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_797_000_000))
            .unwrap();
        for (name, body) in [
            ("relay", &*format!("cat > {d}/relay.in; cat {d}/receipt")),
            ("observer", &format!("echo $$ > {d}/pid; cat {d}/global; exec sleep 60")),
            ("tmux", &format!("cat {d}/panes")),
            ("podman", "exit 125"),
            ("git", "printf '## main...origin/main [ahead 1]\\nM  a\\n M b\\n?? c\\nMM d\\n'"),
            ("systemctl", "case \"$*\" in *--user*) exit 1;; *\"show mios-ps5\"*) echo active;;
            *mios-ps5-*) echo 'mios-ps5-abcdef1234-1797456833.service loaded'; echo 'mios-ps5-bad.service x';;
            *list-units*) echo 'mios-flash.service l'; echo 'mios-web.service l';;
            *) printf 'Id=miosd.service\\nActiveState=inactive\\nUnitFileState=disabled\\nUnitFilePreset=disabled\\n\\nId=mios-daemon.service\\nActiveState=active\\n';; esac"),
            ("journalctl", "case \"$*\" in *'-n 1 '*) echo '100.5 host bash[1]: [RUN]   44/84  52%';;
            *'-n 6 '*) echo '300.1 host b[1]: RuntimeError: Agent installer did not produce executable /a/b/tool.x';;
            *) exit 1;; esac"),
        ] {
            put(at("bin").join(name), &format!("#!/bin/sh\n{body}\n"), 0o755);
        }
        // None of these is a build log, whatever the pattern says; the one named outright is.
        let logs = at("logs/mios-a-build");
        put(logs.join("credentials.txt"), "never", 0o600);
        fs::create_dir(logs.join("build-directory.log")).unwrap();
        std::os::unix::fs::symlink("gone", logs.join("build-dead.log")).unwrap();
        put(at("custom.log"), "", 0o600);
        File::open(at("custom.log"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_796_000_000))
            .unwrap();
        fs::create_dir(at("cwd/.git")).unwrap();
        fs::create_dir(at("run")).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "feed::tests::probe", "--ignored", "--nocapture"])
            .current_dir(at("cwd"))
            .env_clear()
            .envs([
                ("PATH", format!("{d}/bin:/usr/bin:/bin")),
                ("USER", "me".into()),
                ("TZ", "UTC-3".into()),
            ])
            .envs(
                [
                    "HOME",
                    "XDG_STATE_HOME",
                    "TMPDIR",
                    "MIOS_HOST_TOML",
                    "MIOS_VENDOR_TOML_D",
                ]
                .map(|k| (k, at("none"))),
            )
            .envs([
                ("XDG_RUNTIME_DIR", at("run")),
                // An empty root is no root: the working directory is next.
                ("MIOS_ROOT", PathBuf::new()),
                ("MIOS_VENDOR_TOML", at("mios.toml")),
                ("MIOS_FEED_PROBE", at("request")),
                ("MIOS_BUILD_LOG", at("custom.log")),
            ])
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        let line = |key: &str| {
            out.lines()
                .find_map(|l| l.strip_prefix(key))
                .unwrap_or_else(|| panic!("{out}"))
        };
        let [log, custom] =
            ["logs/mios-a-build/build-1.log", "custom.log"].map(|l| at(l).display().to_string());
        let mut frame: Value = serde_json::from_str(line("frame ")).unwrap();
        for name in ["model", "second_disk"] {
            frame.as_object_mut().unwrap().remove(name).unwrap();
        }
        for sampled in [
            "cpu", "ram", "disk", "identity", "kernel", "load", "cores", "memory", "traffic",
        ] {
            assert!(!frame
                .as_object_mut()
                .unwrap()
                .remove(sampled)
                .unwrap()
                .is_null());
        }
        assert_eq!(
            frame["history"].as_array_mut().unwrap().drain(..).count(),
            4
        );
        let mut take = |key: &str| frame.as_object_mut().unwrap().remove(key).unwrap();
        assert!((0.0..20.0).contains(&(epoch() - take("at").as_f64().unwrap())));
        for (key, known) in [
            ("psi", sys::cpu_pressure().is_some()),
            ("net", sys::network_up().is_some()),
        ] {
            assert_ne!(take(key).is_null(), known, "{key}");
        }
        assert_eq!(take("units")["miosd"], "disabled by preset");
        // The settings give the colours that the request leaves out.
        let colors = take("colors");
        for role in ["success", "primary_surface"] {
            assert_eq!(colors[role], "#00ff00", "{role}");
        }
        assert!(colors["accent"].as_str().unwrap().starts_with('#'));
        let mut shown = take("inventory");
        let (turn, mail) = ("waiting", "Peer mail: turn submitted");
        assert_eq!(
            shown["labels"],
            json!({"w-one": {"name": "cap one", "state": "running", "peer_mail": mail, "mcp_status": null}})
        );
        assert_eq!(
            shown["agents"][1],
            json!({"agent_id": "w-one", "online": true, "turn": turn,
            "workspace_role": "worker", "parent_agent_id": "head-one-11111111"})
        );
        assert_eq!(
            rows(&shown["subagents"])
                .map(|r| r["agent_id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["w-one", "r-one", "r-two"]
        );
        assert_eq!(
            shown["sources"].take(),
            json!([{"source": "local"}, {"source": "system"},
            {"source": "workspace/head-two-22222222", "kind": "mcp", "state": "ready"}])
        );
        assert_eq!(
            (&shown["errors"], &shown["stale"]),
            (&json!(0), &json!(false))
        );
        let unit = "mios-ps5-abcdef1234-1797456833.service";
        let host = sys::hostname();
        assert_eq!(
            frame,
            json!({
                "online": 6, "heads": 2, "workers": 3, "running": 1, "queued": 1, "partial": false, "stale": false,
                "history": [],
                "clients": [{"id": "cli", "name": "cli", "kind": "Client", "state": "installed", "task": "MCP"}],
                "git": "Branch: main...origin/main [ahead 1] | 2 staged | 2 mod | 1 untracked",
                "services": {"Daemon": "active", "miosd (preset)": "disabled", "AI": "unknown", "Pipe": "unknown", "Dispatch": "unknown"},
                "listeners": ["○ podman-machine  engine  offline", "○ wsl-engine  engine  offline",
                    "○ dns  53  no local TCP", "○ web_internal  10099  container port"],
                "flash": [{"id": "mios-flash.service", "name": "mios-flash.service", "state": "running", "kind": "Unit"}],
                "build": [
                    {"id": unit, "name": format!("PS5 · {host}"), "kind": "Build", "state": "running", "task": "03:05:00  ERROR  missing executable tool.x"},
                    {"id": format!("{unit}/0"), "name": "03:05:00  ERROR  missing executable tool.x", "kind": "Event", "state": "failed"},
                    {"id": format!("{unit}/1"), "name": "03:01:40  RUN  44/84 stages", "kind": "Event", "state": ""},
                    {"id": log, "name": "build-1.log", "kind": "Log", "task": "2 KiB", "state": "Dec 11 17:40"},
                    {"id": custom, "name": "custom.log", "kind": "Log", "task": "0 KiB", "state": "Nov 30 03:53"}],
                "rows": [
                    {"id": "r-two", "kind": "Worker", "name": "blade2  ›  free text", "remote": true, "state": "unknown", "task": ""},
                    {"id": "r-one", "kind": "Worker", "name": "blade2  ›  task_2", "remote": true, "state": "running", "task": ""},
                    {"id": "w-one", "kind": "Worker", "name": format!("{host}  ›  #1 First task"), "remote": false, "state": "waiting",
                        "task": "task_1", "pane": "%1", "launch": launch, "goal": "", "checkout": "", "checkpoint": "",
                        "worktree": "", "blocker": "", "peer_mail": "Peer mail: turn submitted"},
                    {"id": "head-two-22222222", "kind": "Head", "name": "blade2  ›  Head", "state": "online"},
                    {"id": "sys", "kind": "Agent", "name": "sys", "state": "online"},
                    {"id": "head-one-11111111", "kind": "Head", "name": format!("{host}  ›  Head"), "state": "online"},
                    {"id": "off", "kind": "Agent", "name": "Off", "state": "offline"},
                    {"id": "panes::%9", "kind": "pane", "name": "T", "state": "exited"}],
            })
        );
        // The probe dropped its feed: the observation process is gone, and the git probe was shared privately.
        let pid = fs::read_to_string(at("pid")).unwrap();
        assert!(!Path::new("/proc").join(pid.trim()).exists());
        let probes = fs::read_dir(at("run/mios-mon")).unwrap().flatten();
        assert!(probes
            .map(|p| p.metadata().unwrap().mode() & 0o777)
            .eq([0o600, 0o600]));
    }

    #[test]
    fn requests_receipts_and_lines_are_read_strictly() {
        for (pattern, windows, root, rest) in [
            (
                r"C:\MiOS\logs/build*.log",
                true,
                "C:/",
                "MiOS/logs/build*.log",
            ),
            (
                r"C:\MiOS\logs/build*.log",
                false,
                "",
                r"C:\MiOS\logs/build*.log",
            ),
            ("C:/x", false, "", "C:/x"),
            ("/var/log", true, "/", "var/log"),
            ("var/log", false, "", "var/log"),
            ("é:/x", true, "", "é:/x"),
        ] {
            let got = rooted(pattern, windows);
            assert_eq!(got, (root.into(), rest.into()), "{pattern}");
        }

        // Without a relay the view opens, with stale agents, this machine's rows and readable colours.
        for request in [
            json!({}),
            json!({"observation_command": [], "colors": {"success": "#010203", "accent": "#040506"}}),
            json!({"observation_command": ["true"]}),
        ] {
            let feed = start(&request, 0).unwrap();
            let frame = feed.frames.recv_timeout(Duration::from_secs(60)).unwrap();
            assert_eq!(frame["stale"], true, "{request}");
            assert!(frame["listeners"].is_array(), "{request}");
            let [good, accent] =
                ["primary_surface", "accent"].map(|k| frame["colors"][k].as_str().unwrap());
            assert_eq!(good, frame["colors"]["success"], "{request}");
            assert!(accent.starts_with('#'), "{request}");
        }
        for (given, seconds) in [
            (json!(2.5), 2.5),
            (json!(5), 5.0),
            (json!(0), 1.0),
            (Value::Null, 2.0),
        ] {
            let relay = json!({"observation": {"refresh_s": given}});
            assert_eq!(refresh(&relay).as_secs_f64(), seconds, "{relay}");
        }
        for (info, ready) in [
            (r#"{"host":{"arch":"amd64"}}"#, true),
            (r#"{"host":{}}"#, false),
            ("{}", false),
            ("[]", false),
            ("invalid", false),
        ] {
            assert_eq!(engine_ready(info), ready, "{info}");
        }
        for (poll, seconds) in [
            ("45", Some(45.0)),
            ("0.5", Some(0.5)),
            ("0", None),
            ("-1", None),
            ("inf", None),
            ("nan", None),
            ("'x'", None),
        ] {
            let text = format!("terminal.desktop.views.logs.poll_s = {poll}");
            let config = toml::from_str(&text).unwrap();
            let got = interval(&config, "logs", 30.0).map(|t| t.as_secs_f64());
            assert_eq!(got, seconds, "{poll}");
            assert!(interval(&config, "agents", 30.0).is_some());
        }
        for (message, now, kept) in [
            ("FAILED  image attempt 1/3", 110.0, true),
            ("FAILED  image attempt 1/3", 125.0, false),
            ("echo $SECRET", 110.0, false),
        ] {
            let peer = json!({"build": {"unit": "mios-ps5-1234567-999999999.service", "node": "b2", "status": "failed",
                "events": [[500, message]]}, "sampled": 100, "node": "b2", "peer": "p", "members": {"p": "head"}});
            assert_eq!(peer_build(&peer, now).is_some(), kept, "{message} at {now}");
        }
        for (line, shown) in [
            (
                "[57-mios-sys-build] Attempt 3/3: Building localhost/mios-base:latest",
                Some("Attempt 3/3  mios-base"),
            ),
            (
                "[2/3] STEP 8/21: ARG PRIVATE=hidden",
                Some("Image 2/3  step 8/21  ARG"),
            ),
            ("STEP 1/8: RUN echo password", Some("Container 1/8  RUN")),
            (
                "[57-mios-sys-build] WARNING: Build x failed on attempt 1/3 failed on attempt z",
                Some("FAILED  image attempt 1/3"),
            ),
            ("[RUN] 12345/2 x", None),
            ("VERIFIED-LOCAL-IMAGE x", None),
            ("[2/3] stage unrelated", None),
        ] {
            assert_eq!(event(line).as_deref(), shown, "{line}");
        }
        for (pattern, name, hit) in [
            ("dep[k-m]oy*.log", "deploy-1.log", true),
            ("[!a]?", "ab", false),
            ("[", "[", true),
        ] {
            let [p, n] = [pattern, name].map(|s| s.chars().collect::<Vec<_>>());
            assert_eq!(wild(&p, &n), hit, "{pattern}");
        }
        assert_eq!(
            clean("a\u{202e}b\u{7}e\u{301}\u{200d}c\u{e000} d", 6),
            "abe\u{301}c "
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        // An interactive program that used the relay says so in place of a turn; any doubt takes that back.
        let seen = json!({"launch_id": "l", "pane": "%1", "task_id": "t", "worker_id": "w", "state": "cli_started",
            "agent": "agy", "execution": "interactive", "cli_pid": 7, "cli_start": 8, "generation": 9,
            "interactive_mcp_cli": [7, 8, 9], "interactive_mcp_evidence": "context_receive_send_observed"});
        for (change, state) in [
            (json!({}), ""),
            (
                json!({"native_goal": "in_progress", "paused": false, "blocker": ""}),
                "",
            ),
            (json!({"state": "exited"}), "unknown"),
            (json!({"agent": "other"}), "unknown"),
            (json!({"execution": "headless"}), "unknown"),
            (
                json!({"generation": 0, "interactive_mcp_cli": [7, 8, 0]}),
                "unknown",
            ),
            (json!({"cli_pid": 6}), "unknown"),
            (json!({"interactive_mcp_evidence": "context"}), "unknown"),
            (json!({"native_goal": "goal_usageLimited"}), "unknown"),
            (json!({"native_goal": "Paused"}), "unknown"),
            (json!({"paused": true}), "unknown"),
            (json!({"blocker": "x"}), "unknown"),
            (json!({"headless_status": "running"}), "running"),
        ] {
            let mut receipt = seen.clone();
            for (key, value) in change.as_object().unwrap() {
                receipt[key] = value.clone();
            }
            let (worker, label) = worker_label(&receipt, "%1", "l", "", "title").unwrap();
            assert_eq!(
                (&*worker, label["state"].as_str()),
                ("w", Some(state)),
                "{change}"
            );
            let status = label["mcp_status"].as_str();
            assert_eq!(
                status,
                state.is_empty().then_some("MCP observed"),
                "{change}"
            );
        }

        // A worker of the workspace shows the turn its row tells; its receipt only counts on its own machine.
        let titles = HashMap::from([("task_1".to_owned(), "#1 First".to_owned())]);
        for (row, receipt, name, state, task) in [
            (
                json!({"workspace_role": "worker", "workspace_local": true, "task_id": "task_1", "turn": "waiting"}),
                json!({"name": "cap", "state": "running", "task": "task_9"}),
                "#1 First",
                "waiting",
                "task_1",
            ),
            (
                json!({"workspace_role": "worker", "task_id": "task_2", "kind": "agy"}),
                json!({"name": "cap", "state": "running", "mcp_status": "MCP observed"}),
                "task_2",
                "unknown",
                "",
            ),
            (
                json!({"workspace_role": "worker", "workspace_local": true, "task_id": "task_1", "turn": "unknown", "kind": "agy"}),
                json!({"name": "cap", "mcp_status": "MCP observed"}),
                "AGY · #1 First",
                "MCP observed",
                "task_1",
            ),
            (
                json!({"workspace_role": "worker", "workspace_local": true, "turn": "failed"}),
                json!({"name": "cap", "mcp_status": "MCP observed"}),
                "AGENT · Label",
                "failed",
                "",
            ),
            (
                json!({}),
                json!({"name": "cap", "state": "running", "task": "task_1"}),
                "cap",
                "running",
                "#1 First",
            ),
            (
                json!({}),
                json!({"name": "task_1", "state": "", "task": "task_1"}),
                "#1 First",
                "unknown",
                "#1 First",
            ),
            (
                json!({"stale": null}),
                json!({"name": "cap", "state": "running"}),
                "Label",
                "offline",
                "",
            ),
        ] {
            let mut row = row;
            (row["agent_id"], row["label"], row["online"]) =
                ("w".into(), "Label".into(), true.into());
            let workers = Map::from_iter([("w".to_owned(), receipt)]);
            let frame = workspace_frame(&json!({ "agents": [row] }), &workers, &titles, "n");
            let shown = &frame["rows"][0];
            let ahead = if state == "offline" { "" } else { "n  ›  " };
            assert_eq!(shown["name"], format!("{ahead}{name}"), "{row}");
            assert_eq!(
                (&shown["state"], shown["task"].as_str().unwrap_or("")),
                (&state.into(), task),
                "{row}"
            );
        }

        let merged = |dir: &Path, head: &str, now: f64| {
            let mut frame = json!({"agents": [{"agent_id": head, "online": true}]});
            merge_workspace(&mut frame, dir, "here", now);
            assert!(!frame.to_string().contains("never-export"));
            frame
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer-545fd5aaf5cc17b6-members.json");
        let good = receipt(100);
        for (case, body, mode, now, agents, partial) in [
            ("fresh", &good, 0o600, 101.0, 4, false),
            ("old", &good, 0o600, 121.0, 1, true),
            ("from the future", &good, 0o600, 97.0, 1, true),
            ("not private", &good, 0o644, 101.0, 1, true),
            (
                "other gateway",
                &good.replace("peer-54", "peer-55"),
                0o600,
                101.0,
                1,
                true,
            ),
        ] {
            put(path.clone(), body, mode);
            let frame = merged(dir.path(), "head-one-11111111", now);
            assert_eq!(rows(&frame["agents"]).count(), agents, "{case}");
            assert_eq!(frame["workspace_partial"] == true, partial, "{case}");
            // Only a peer's own receipt is a source; an old one is named as missing coverage.
            let state = frame["sources"][0]["state"].as_str();
            let expected = if partial { "unavailable" } else { "ready" };
            assert_eq!(
                state,
                (case == "fresh" || case == "old").then_some(expected),
                "{case}"
            );
            assert_eq!(
                rows(&frame["errors"]).count(),
                usize::from(case == "old"),
                "{case}"
            );
        }
        fs::rename(&path, dir.path().join("moved")).unwrap();
        std::os::unix::fs::symlink("moved", &path).unwrap();
        assert!(private_json(&path).is_none());

        // An agent that several peers name stays with one of them.
        let dir = tempfile::tempdir().unwrap();
        let write = |peer: &str, change: &dyn Fn(&mut Value)| {
            let gateway = format!("peer-{}", &sha256_hex(peer.as_bytes())[..16]);
            let mut row = json!({"head": "head-one", "peer": peer, "gateway": gateway, "sampled": 100, "node": peer,
                "members": {peer: "head", "shared": "task"}});
            change(&mut row);
            let path = dir.path().join(format!("{gateway}-members.json"));
            put(path, &row.to_string(), 0o600);
        };
        for n in 0..6 {
            write(&format!("head-peer{n}"), &|_| ());
        }
        let first = merged(dir.path(), "head-one", 101.0);
        assert_eq!(first["workspace_partial"], false);
        assert_eq!(rows(&first["agents"]).count(), 8);
        for _ in 0..20 {
            assert_eq!(merged(dir.path(), "head-one", 101.0), first);
        }
        // An absent roster is an empty one; a null roster is a broken receipt.
        write("head-peer0", &|row| row["local_members"] = Value::Null);
        assert_eq!(
            merged(dir.path(), "head-one", 101.0)["workspace_partial"],
            true
        );
    }

    #[test]
    fn live_probes_and_the_monitor_frame() {
        monitor_frame();

        // A lost or invalid observation keeps its rows as stale.
        let (_stop, halt) = stop_signal().unwrap();
        let shared = Mutex::new(Observed::default());
        let watch = |script: &str| {
            observe_stream(
                &halt,
                &["sh".into(), "-c".into(), script.into()],
                1024,
                &shared,
            );
        };
        watch("head -c 2048 /dev/zero; exec sleep 30");
        watch("echo '{}'; exec sleep 30");
        assert!(shared.lock().unwrap().latest.is_none());
        let frame = json!({"agents": [{"agent_id": "system", "source": "system/root", "online": true},
            {"agent_id": "local", "source": "local", "online": true}, {"agent_id": "x", "source": "systemic"}],
            "messages": [], "panes": [], "sessions": [], "subagents": [], "errors": [],
            "sources": [{"source": "local"}, {"source": "system"}]});
        watch(&format!("echo '{frame}'"));
        let mut local = json!({"agents": [{"agent_id": "local", "source": "local"}], "sources": [{"source": "local"}]});
        merge_observed(&mut local, &shared.lock().unwrap());
        assert_eq!(
            local["agents"],
            json!([{"agent_id": "local", "source": "local"},
            {"agent_id": "system", "source": "system/root", "online": true, "stale": true}])
        );

        // What the global observer has not told, or no longer tells, is named as missing coverage.
        let (named, lost) = (json!({"source": "global observer"}), "unavailable");
        for (state, latest, sources, errors) in [
            (None, None, json!([{"source": "local"}]), json!([])),
            (
                Some("pending"),
                None,
                json!([{"source": "local"}, {"source": "global observer", "kind": "mcp", "state": "pending"}]),
                json!([]),
            ),
            (
                Some(lost),
                None,
                json!([{"source": "local"}, {"source": "global observer", "kind": "mcp", "state": lost}]),
                json!([named]),
            ),
            (
                Some("ready"),
                Some(()),
                json!([{"source": "local"}, {"source": "system", "state": "ready"}]),
                json!([{"source": "system/a", "error": "x"}]),
            ),
            (
                Some(lost),
                Some(()),
                json!([{"source": "local"}, {"source": "system", "state": lost}]),
                json!([{"source": "system/a", "error": "x", "stale": true}, named]),
            ),
        ] {
            let mut latest = latest.map(|()| frame.clone());
            if let Some(latest) = &mut latest {
                latest["sources"][1]["state"] = "ready".into();
                latest["errors"] = json!([{"source": "system/a", "error": "x"}, {"source": "local", "error": "x"}]);
            }
            let mut local = json!({"sources": [{"source": "local"}], "errors": []});
            merge_observed(&mut local, &Observed { latest, state });
            assert_eq!(
                (&local["sources"], &local["errors"]),
                (&sources, &errors),
                "{state:?}"
            );
        }
        // Only public fields leave, as clean text; errors by number.
        let row = json!({"agent_id": "a\u{1b}", "token": "never", "pending": 2, "label": {"never": 1}, "stale": null,
                "turn": "run\u{7}ning", "verified": ["never"]});
        let mut shown = inventory(
            &json!({"agents": [row], "errors": [{"error": "never"}], "at": 7}),
            &Map::new(),
        );
        assert_eq!(
            shown["agents"].take(),
            json!([{"agent_id": "a", "pending": 2, "label": null, "stale": true, "turn": "running",
                "turn_verified": false, "verified": null}])
        );
        assert_eq!((&shown["errors"], &shown["at"]), (&json!(1), &json!(7)));

        // Asked to hurry, the collector does not wait for its next turn. An agent in two relays keeps both rows, and
        // when the relay fails the last ones stay, marked as old.
        let dir = tempfile::tempdir().unwrap();
        let (relay, calls) = (dir.path().join("relay"), dir.path().join("calls"));
        let agents = ["one", "two"].map(|s| json!({"agent_id": "a", "online": true, "source": s}));
        let answer = json!({"ok": true, "result": {"agents": agents, "panes": [], "messages": [], "errors": []}});
        let script = format!(
            "#!/bin/sh\necho >> {0}\n[ $(wc -l < {0}) -gt 1 ] || echo '{answer}'\n",
            calls.display()
        );
        put(relay.clone(), &script, 0o755);
        let relay = json!({"observation_request": {"observation": {"refresh_s": 600}, "config": {"binary": relay}}});
        let feed = start(&relay, 3).unwrap();
        for (asked, stale) in [(1, false), (2, true)] {
            let next = || feed.frames.recv_timeout(Duration::from_secs(60)).unwrap();
            let [_, _, frame] = [next(), next(), next()];
            assert_eq!(fs::read_to_string(&calls).unwrap().len(), asked);
            assert_eq!(frame["stale"], stale);
            assert_eq!(frame["inventory"]["agents"], json!(agents));
            assert!(frame["listeners"].is_array());
            feed.wish.now.store(true, Relaxed);
        }

        // Probes are shared only through a directory of this user alone.
        let dir = tempfile::tempdir().unwrap();
        let shared = dir.path().join("mios-mon");
        for base in ["", "relative/runtime", "/nonexistent"] {
            assert_eq!(probe_directory_in(base.as_ref()), None, "{base}");
        }
        assert_eq!(probe_directory_in(dir.path()), Some(shared.clone()));
        let mode = fs::metadata(&shared).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(probe_directory_in(dir.path()), None);
        fs::rename(&shared, dir.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink("elsewhere", &shared).unwrap();
        assert_eq!(probe_directory_in(dir.path()), None);

        // Dashboards share one probe per interval.
        let dir = tempfile::tempdir().unwrap();
        let runs = std::cell::Cell::new(0);
        let probe = |seconds| {
            shared_probe(
                &halt,
                Some(dir.path().into()),
                "p",
                Duration::from_secs(seconds),
                || {
                    runs.set(runs.get() + 1);
                    match runs.get() {
                        4 => Value::Null,
                        n => format!("value-{n}").into(),
                    }
                },
            )
        };
        let lock = File::create(dir.path().join("p.json.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(probe(60), None);
        lock.unlock().unwrap();
        assert_eq!(
            (probe(60), probe(60)),
            (Some(json!("value-1")), Some(json!("value-1")))
        );
        lock.lock().unwrap();
        assert_eq!(probe(0), Some(json!("value-1")));
        lock.unlock().unwrap();
        assert_eq!(probe(0), Some(json!("value-2")));
        // A link in place of the result is not followed.
        fs::rename(dir.path().join("p.json"), dir.path().join("q")).unwrap();
        std::os::unix::fs::symlink("q", dir.path().join("p.json")).unwrap();
        assert_eq!(probe(60), Some(json!("value-3")));
        // A failure is told once and leaves the last result.
        assert_eq!(probe(0), Some(Value::Null));
        assert_eq!(probe(60), Some(json!("value-3")));

        // Listeners tell sockets, containers and a forwarded registry apart.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let answers = std::thread::spawn(move || {
            for version in ["registry/2.0", "other"] {
                let mut stream = server.accept().unwrap().0;
                let _ = stream.read(&mut [0; 512]);
                write!(
                    stream,
                    "HTTP/1.1 401 No\r\ndocker-distribution-api-version: {version}\r\n\r\n"
                )
                .unwrap();
            }
        });
        let row = |name: &str, port: u16| Service {
            name: name.into(),
            port: port.into(),
            up: Some(false),
        };
        let hidden = Service {
            up: None,
            ..row("registry", port)
        };
        let shown = listener_rows(
            &[
                row("node", 8650),
                row("registry", port),
                row("pgvector_internal", 5432),
                row("other", 8650),
                hidden,
            ],
            Some(&HashSet::from([8650])),
        );
        assert_eq!(
            shown,
            [
                "● node  8650  UDP bound".to_owned(),
                format!("● registry  {port}  registry API"),
                "○ pgvector_internal  5432  container port".into(),
                "○ other  8650  no local TCP".into(),
                format!("? registry  {port}  unknown")
            ]
        );
        assert!(!registry_responding(port));
        answers.join().unwrap();
        assert!(!registry_responding(port));
    }
}
