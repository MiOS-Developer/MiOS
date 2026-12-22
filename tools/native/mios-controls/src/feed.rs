// AI-hint: Collects the agents, system, build and flash rows the workspace monitor draws, in the same process.
// AI-related: usr/libexec/mios/mios-mon.py, usr/lib/mios/mios_agent_tui.py, usr/lib/mios/mios_build_activity.py, tools/native/mios-controls/src/workspace.rs
use crate::model::at;
use mios_resolver::{layers, ports, stack_offset_of};
use rustix::{
    event::{poll, PollFd, PollFlags},
    process::{getuid, kill_process, pidfd_open, Pid, PidfdFlags, Signal},
};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpStream},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        mpsc::{sync_channel, Receiver, SyncSender},
        Arc, Mutex, PoisonError,
    },
    thread::{Builder, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Collectors behind one monitor view. Dropping it stops them and reaps the observation process.
pub struct Feed {
    pub frames: Receiver<Value>,
    pub journal: Option<PathBuf>,
    // Apart from the fields a caller moves out, so its Drop still runs then.
    _guard: Guard,
}
struct Guard {
    stop: UnixStream,
    threads: Vec<JoinHandle<()>>,
}
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.stop.shutdown(Shutdown::Both);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// REQUEST is the --monitor-request document of mios-mcp-server. Fails when it names no observation command.
pub fn start(request: &Value, system: bool) -> io::Result<Feed> {
    let command = request["observation_command"]
        .as_array()
        .and_then(|args| args.iter().map(|a| a.as_str().map(str::to_owned)).collect())
        .filter(|args: &Vec<String>| !args.is_empty())
        .ok_or_else(|| io::Error::other("the monitor request names no observation command"))?;
    let relay = &request["observation_request"];
    let max = relay["config"]["max_state_bytes"].as_u64().ok_or_else(|| {
        io::Error::other("the monitor request sets no observation max_state_bytes")
    })? as usize;
    let (stop, halt) = UnixStream::pair()?;
    let halt = Halt(halt);
    let shared = Arc::new(Mutex::new(Observed::default()));
    let mut collector = Collector {
        halt: Halt(halt.0.try_clone()?),
        observed: shared.clone(),
        binary: text(&relay["config"]["binary"]),
        state: text(&request["state"]),
        relay: relay.to_string(),
        refresh: refresh(relay),
        system,
        node: hostname(),
        stamps: Vec::new(),
        config: toml::Value::Table(Default::default()),
        titles: HashMap::new(),
        titles_at: None,
        git: ("Git state loading...".into(), None),
        engine: (false, None),
    };
    collector.reload();
    collector.git_ttl()?;
    let journal = collector.build_journal();
    let (tx, frames) = sync_channel(1);
    let mut colors = request["colors"].clone();
    if colors.is_object() && colors["primary_surface"].is_null() {
        colors["primary_surface"] = colors["success"].clone();
    }
    let clients = rows(&request["agents"])
        .map(|a| {
            json!({"id": clean(&text(&a["name"]), 100), "name": clean(&text(&a["name"]), 100), "kind": "Client",
                "state": if truthy(&a["installed"]) { "installed" } else { "missing" },
                "task": if truthy(&a["mcp"]) { "MCP" } else { "" }})
        })
        .collect();
    let mut guard = Guard {
        stop,
        threads: Vec::new(),
    };
    guard.threads.push(
        Builder::new()
            .name("observation".into())
            .spawn(move || observe_stream(&halt, &command, max, &shared))?,
    );
    guard.threads.push(
        Builder::new()
            .name("collector".into())
            .spawn(move || collector.run(&tx, &colors, clients))?,
    );
    Ok(Feed {
        frames,
        journal,
        _guard: guard,
    })
}

/// Seconds between two relay observations; a fraction counts, less than one second does not.
fn refresh(relay: &Value) -> Duration {
    let seconds = relay["observation"]["refresh_s"].as_f64().unwrap_or(2.0);
    Duration::from_secs_f64(seconds.clamp(1.0, 1e9))
}

/// Readable once the feed is dropped.
struct Halt(UnixStream);
/// Any of FDS is ready before UNTIL; None waits without a limit.
fn ready(fds: &mut [PollFd], until: Option<Instant>) -> bool {
    loop {
        let ms = until.map_or(-1, |t| {
            i32::try_from(t.saturating_duration_since(Instant::now()).as_millis())
                .unwrap_or(i32::MAX)
        });
        match poll(fds, ms) {
            Err(rustix::io::Errno::INTR) => (),
            got => return got.is_ok_and(|n| n > 0),
        }
    }
}
fn exited(child: &Child, until: Instant) -> bool {
    pidfd_open(Pid::from_child(child), PidfdFlags::empty())
        .is_ok_and(|fd| ready(&mut [PollFd::new(&fd, PollFlags::IN)], Some(until)))
}
const OUTPUT_LIMIT: usize = 64 << 20;
impl Halt {
    /// True when the feed ended before TIME passed.
    fn wait(&self, time: Duration) -> bool {
        ready(
            &mut [PollFd::new(&self.0, PollFlags::IN)],
            Some(Instant::now() + time),
        )
    }
    /// Exit code and stdout of COMMAND; None when it could not run, outlived LIMIT or the feed ended.
    fn output(&self, command: &mut Command, input: &str, limit: Duration) -> Option<(i32, String)> {
        let until = Instant::now() + limit;
        let mut child = command
            .stdin(if input.is_empty() {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let out = self
            .drain(&mut child, input.as_bytes(), until)
            .filter(|_| exited(&child, until));
        if out.is_none() {
            let _ = child.kill();
        }
        let status = child.wait().ok()?;
        Some((
            status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out?).into_owned(),
        ))
    }
    fn drain(&self, child: &mut Child, mut input: &[u8], until: Instant) -> Option<Vec<u8>> {
        let (mut stdin, mut stdout) = (child.stdin.take(), child.stdout.take()?);
        let (mut out, mut chunk) = (Vec::new(), [0; 16384]);
        loop {
            stdin = stdin.filter(|_| !input.is_empty());
            let mut fds = vec![
                PollFd::new(&self.0, PollFlags::IN),
                PollFd::new(&stdout, PollFlags::IN),
            ];
            fds.extend(stdin.iter().map(|s| PollFd::new(s, PollFlags::OUT)));
            if !ready(&mut fds, Some(until)) || !fds[0].revents().is_empty() {
                return None;
            }
            let readable = !fds[1].revents().is_empty();
            let writable = fds.get(2).is_some_and(|fd| !fd.revents().is_empty());
            drop(fds);
            if let Some(pipe) = stdin.as_mut().filter(|_| writable) {
                // A pipe that polls writable takes a page without blocking.
                let sent = pipe.write(&input[..input.len().min(4096)]);
                input = &input[sent.unwrap_or(input.len())..];
            }
            if readable {
                match stdout.read(&mut chunk).ok()? {
                    0 => return Some(out),
                    n => out.extend_from_slice(&chunk[..n]),
                }
                if out.len() > OUTPUT_LIMIT {
                    return None;
                }
            }
        }
    }
}

const FIELDS: [&str; 5] = ["agents", "messages", "panes", "sessions", "subagents"];
/// The last valid frame of the observation process, and whether that process still runs.
#[derive(Default)]
struct Observed {
    latest: Option<Value>,
    live: bool,
}
fn observe_stream(halt: &Halt, command: &[String], max: usize, shared: &Mutex<Observed>) {
    let child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = child {
        if let Some(out) = child.stdout.take() {
            observe_lines(halt, out, max, shared);
        }
        let _ = kill_process(Pid::from_child(&child), Signal::Term);
        if !exited(&child, Instant::now() + Duration::from_secs(5)) {
            let _ = child.kill();
        }
        let _ = child.wait();
    }
    shared.lock().unwrap_or_else(PoisonError::into_inner).live = false;
}
/// Returns at the end of the stream, its first invalid or oversized line, or the end of the feed.
fn observe_lines(
    halt: &Halt,
    mut out: impl Read + std::os::fd::AsFd,
    max: usize,
    shared: &Mutex<Observed>,
) {
    let accept = |line: &[u8]| {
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
            live: true,
        };
        true
    };
    let (mut line, mut chunk) = (Vec::new(), [0; 65536]);
    loop {
        let mut fds = [
            PollFd::new(&halt.0, PollFlags::IN),
            PollFd::new(&out, PollFlags::IN),
        ];
        if !ready(&mut fds, None) || !fds[0].revents().is_empty() {
            return;
        }
        let Ok(n @ 1..) = out.read(&mut chunk) else {
            accept(&line);
            return;
        };
        for part in chunk[..n].split_inclusive(|b| *b == b'\n') {
            line.extend_from_slice(part);
            if line.len() > max || (part.ends_with(b"\n") && !accept(&line)) {
                return;
            }
            if part.ends_with(b"\n") {
                line.clear();
            }
        }
    }
}
/// Add the observed remote rows to the local relay snapshot; rows of an ended stream are stale.
fn merge_observed(local: &mut Value, observed: &Observed) {
    let Some(latest) = &observed.latest else {
        return;
    };
    let own: HashSet<String> = rows(&local["sources"])
        .map(|r| text(&r["source"]))
        .collect();
    let remote: Vec<String> = rows(&latest["sources"])
        .map(|r| text(&r["source"]))
        .filter(|s| !own.contains(s))
        .collect();
    for key in FIELDS {
        let mut merged: Vec<Value> = rows(&local[key]).cloned().collect();
        for row in rows(&latest[key]) {
            let source = row["source"].as_str().unwrap_or("");
            if remote.iter().any(|r| {
                source
                    .strip_prefix(r.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            }) {
                let mut row = row.clone();
                if !observed.live {
                    row["stale"] = true.into();
                }
                merged.push(row);
            }
        }
        local[key] = merged.into();
    }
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
    for (_, row) in &latest {
        let (head, peer) = (text(&row["head"]), text(&row["peer"]));
        let age = now - row["sampled"].as_f64().unwrap_or(0.0);
        if !(0.0..=20.0).contains(&age) || !live.contains(&head) || row["members"][&peer] != "head"
        {
            partial = true;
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
                    let agent = json!({"agent_id": who, "online": true, "label": label});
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
                members.insert(who.clone());
            }
        }
    }
    let subagents: Vec<Value> = rows(&frame["subagents"])
        .filter(independent)
        .cloned()
        .collect();
    frame["agents"] = agents.into();
    frame["subagents"] = subagents.into();
    frame["workspace_partial"] = partial.into();
}
/// Only display-safe public metadata and selected local receipt fields reach the view.
fn workspace_frame(
    snapshot: &Value,
    workers: &Map<String, Value>,
    titles: &HashMap<String, String>,
    host: &str,
) -> Value {
    let stale = truthy(&snapshot["stale"]);
    let mut items: Vec<Value> = Vec::new();
    let mut online = 0;
    for row in rows(&snapshot["agents"]) {
        let key = text(&row["agent_id"]);
        let live = row["online"] == true && !truthy(&row["stale"]) && !stale;
        online += usize::from(live);
        let label = clean(
            &first(row, &["label", "session_name"]).unwrap_or(key.clone()),
            100,
        );
        let mut item = json!({"id": clean(&key, 100), "name": label, "kind": "Agent",
            "state": if live { "online" } else { "offline" }});
        let receipt = workers.get(&key).and_then(Value::as_object);
        let update = |item: &mut Value| {
            for (k, v) in receipt.into_iter().flatten() {
                item[k] = v.clone();
            }
        };
        let role = row["workspace_role"].as_str().unwrap_or("");
        if live && role == "worker" {
            // Both ends count the same turn sample. Pane receipts only supply local controls.
            let local = row["workspace_local"] == true;
            if local {
                update(&mut item);
            }
            let task = first(row, &["task_id"]).unwrap_or_default();
            let title = titles.get(&task).unwrap_or(&task);
            item["name"] = clean(if title.is_empty() { &label } else { title }, 150).into();
            item["task"] = if *title == task && !task.is_empty() {
                "".into()
            } else {
                clean(&task, 100).into()
            };
            item["kind"] = "Worker".into();
            item["state"] = clean(&first(row, &["turn"]).unwrap_or("unknown".into()), 100).into();
            item["remote"] = (!local).into();
        } else if live && receipt.is_some() {
            update(&mut item);
            let task = text(&item["task"]);
            item["task"] = titles.get(&task).unwrap_or(&task).as_str().into();
            if text(&item["name"]).starts_with("task_") {
                item["name"] = item["task"].clone();
            }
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
fn event(line: &str) -> Option<String> {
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

const GIT_UNAVAILABLE: &str = "[dim]Git state unavailable[/]";
struct Collector {
    halt: Halt,
    observed: Arc<Mutex<Observed>>,
    binary: String,
    state: String,
    relay: String,
    refresh: Duration,
    system: bool,
    node: String,
    stamps: Vec<(PathBuf, Option<(SystemTime, u64)>)>,
    config: toml::Value,
    titles: HashMap<String, String>,
    titles_at: Option<SystemTime>,
    git: (String, Option<Instant>),
    engine: (bool, Option<Instant>),
}
impl Collector {
    fn run(mut self, tx: &SyncSender<Value>, colors: &Value, clients: Value) {
        let mut latest = json!({"rows": [], "stale": true});
        let (mut sampled, mut stream) = (json!({}), json!([]));
        let start = Instant::now();
        let (mut observe_at, mut sample_at, mut stream_at) = (start, start, start);
        let (mut cpu, mut history) = (cpu_times(), Vec::new());
        loop {
            if Instant::now() >= observe_at {
                match self.observe() {
                    Some(frame) => latest = frame,
                    None => latest["stale"] = true.into(),
                }
                observe_at = Instant::now() + self.refresh;
            }
            if Instant::now() >= sample_at {
                sampled = self.sample();
                sample_at = Instant::now() + Duration::from_secs(10);
            }
            if Instant::now() >= stream_at {
                stream = json!(self.stream());
                stream_at = Instant::now() + Duration::from_secs(3);
            }
            let now = cpu_times();
            let spent = percent(now.0 - cpu.0, now.1 - cpu.1);
            cpu = now;
            history.push(spent);
            history.drain(..history.len().saturating_sub(120));
            let mut frame = latest.clone();
            for (key, value) in sampled.as_object().into_iter().flatten() {
                frame[key] = value.clone();
            }
            frame["stream"] = stream.clone();
            frame["colors"] = colors.clone();
            frame["clients"] = clients.clone();
            frame["cpu"] = spent.into();
            frame["ram"] = memory_percent().into();
            frame["history"] = json!(history);
            if tx.send(frame).is_err() || self.halt.wait(Duration::from_secs(1)) {
                return;
            }
        }
    }
    /// What changes slowly: services, build and flash activity, identity, repository, listeners and disk.
    fn sample(&mut self) -> Value {
        self.reload();
        let (build, flash) = self.jobs();
        let user = ["USER", "USERNAME"]
            .iter()
            .find_map(|k| std::env::var(k).ok());
        let up = fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(0.0) as u64;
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
        let disk = self.call(&["df", "-B1", "--output=used,avail", "/"], 2);
        let disk: Vec<f64> = disk
            .iter()
            .flat_map(|(_, out)| out.split_whitespace().filter_map(|n| n.parse().ok()))
            .collect();
        json!({"services": self.services(), "build": build, "flash": flash, "listeners": self.listeners(),
            "identity": clean(&identity, 100), "git": clean(&git, 180),
            "disk": if let [used, free] = disk[..] { percent(used, used + free) } else { 0 }})
    }
    fn call(&self, args: &[&str], seconds: u64) -> Option<(i32, String)> {
        self.halt.output(
            Command::new(args[0]).args(&args[1..]),
            "",
            Duration::from_secs(seconds),
        )
    }
    /// stdout of a command that succeeded.
    fn stdout(&self, args: &[&str], seconds: u64) -> Option<String> {
        self.call(args, seconds).filter(|r| r.0 == 0).map(|r| r.1)
    }
    /// Re-read the layered SSOT only after one of its files changed. A broken layer is left out.
    fn reload(&mut self) {
        let mut paths = layers::resolve_layer_paths(None);
        let stamp = |p: &PathBuf| {
            Some(fs::metadata(p).ok()?).and_then(|m| Some((m.modified().ok()?, m.len())))
        };
        let stamps: Vec<_> = paths.iter().map(|p| (p.clone(), stamp(p))).collect();
        if stamps == self.stamps {
            return;
        }
        let mut merged = layers::merge_layer_files(&paths);
        if merged.is_err() {
            paths.retain(|p| layers::merge_layer_files(&[p]).is_ok());
            merged = layers::merge_layer_files(&paths);
        }
        if let Ok(mut merged) = merged {
            ports::derive_ports(&mut merged);
            self.config = merged;
            self.stamps = stamps;
        }
    }
    fn observe(&mut self) -> Option<Value> {
        let workers = self.workspace_labels();
        // A task list that cannot be read keeps the titles already known.
        let _ = self.read_titles(Path::new("tasks.jsonl"));
        let (code, out) = self.halt.output(
            Command::new(&self.binary).args(["--state", &self.state, "--observe"]),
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
        merge_workspace(&mut snapshot, Path::new(&self.state), &self.node, epoch());
        Some(workspace_frame(
            &snapshot,
            &workers,
            &self.titles,
            &self.node,
        ))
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
    fn services(&self) -> Value {
        let mut result = json!({});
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
                if state != "disabled by preset" {
                    result[*label] = state.into();
                } else if self.system {
                    result[format!("{label} (preset)")] = "disabled".into();
                } else {
                    result[*label] = "disabled".into();
                }
            }
        }
        result
    }
    fn stream(&self) -> Vec<String> {
        let args = [
            "journalctl",
            "-q",
            "--no-pager",
            "-n",
            "24",
            "-o",
            "short-iso",
        ];
        let Some(out) = self.stdout(&args, 1) else {
            return vec!["Journal unavailable".into()];
        };
        let entry = |line: &str| {
            let time: String = line.chars().skip(11).take(8).collect();
            let rest = line.splitn(3, ' ').last().unwrap_or("");
            clean(&format!("{time} {rest}"), 300)
        };
        let lines: Vec<_> = out
            .lines()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .map(entry)
            .collect();
        if lines.is_empty() {
            return vec!["No recent journal entries".into()];
        }
        lines
    }
    /// Local wall-clock text of STAMPS. std has no time zones, so date(1) renders them in one call.
    fn local_times(&self, format: &str, stamps: impl Iterator<Item = i64>) -> Vec<String> {
        let input: String = stamps.map(|t| format!("@{t}\n")).collect();
        if input.is_empty() {
            return Vec::new();
        }
        let mut date = Command::new("date");
        date.env("LC_ALL", "C").args(["-f", "-", format]);
        let out = self.halt.output(&mut date, &input, Duration::from_secs(2));
        out.iter()
            .flat_map(|r| r.1.lines())
            .map(str::to_owned)
            .collect()
    }
    fn log_rows(&self, paths: &[PathBuf]) -> Vec<Value> {
        let found: Vec<_> = paths
            .iter()
            .filter_map(|p| Some((p, fs::metadata(p).ok().filter(|m| m.is_file())?)))
            .collect();
        let times = self.local_times("+%b %d %H:%M", found.iter().map(|f| f.1.mtime()));
        let row = |(i, (path, meta)): (usize, &(&PathBuf, fs::Metadata))| {
            json!({"id": clean(&path.to_string_lossy(), 240), "kind": "Log",
                "name": clean(&path.file_name().unwrap_or_default().to_string_lossy(), 100),
                "task": format!("{} KiB", meta.len() / 1024), "state": times.get(i).map_or("", String::as_str)})
        };
        found.iter().enumerate().map(row).collect()
    }
    /// Build logs of [monitor.build] and the explicit overrides, oldest first.
    fn build_logs(&self) -> Vec<PathBuf> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let list = |key: &str| {
            at(&self.config, key)
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        };
        let mut paths: BTreeSet<PathBuf> = ["MIOS_UNIFIED_LOG", "MIOS_BUILD_LOG"]
            .iter()
            .filter_map(|k| var(k).map(PathBuf::from))
            .collect();
        let patterns = list("monitor.build.patterns");
        for directory in var("MIOS_LOG_DIR")
            .into_iter()
            .chain(list("monitor.build.log_dirs"))
        {
            for pattern in &patterns {
                paths.extend(glob(&format!("{directory}/{pattern}")));
            }
        }
        let mut found: Vec<_> = paths
            .into_iter()
            .filter_map(|p| {
                Some((
                    fs::metadata(&p)
                        .ok()
                        .filter(|m| m.is_file())?
                        .modified()
                        .ok()?,
                    p,
                ))
            })
            .collect();
        found.sort();
        found.into_iter().map(|f| f.1).collect()
    }
    /// The operator's explicit selection, then the newest private local mirror, then the newest build log.
    fn build_journal(&self) -> Option<PathBuf> {
        ["MIOS_BUILD_LOG", "MIOS_UNIFIED_LOG"]
            .iter()
            .find_map(|k| {
                std::env::var_os(k)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                listed(
                    &state_home().join("mios/build-journals"),
                    "",
                    ".service.log",
                )
                .into_iter()
                .filter_map(|p| {
                    let meta = fs::symlink_metadata(&p).ok()?;
                    (meta.is_file() && meta.uid() == getuid().as_raw())
                        .then_some((meta.modified().ok()?, p))
                })
                .max()
                .map(|f| f.1)
            })
            .or_else(|| self.build_logs().pop())
    }
    /// Build and flash activity as metadata, never log bodies or command lines.
    fn jobs(&self) -> (Vec<Value>, Vec<Value>) {
        let mut logs = self.build_logs();
        logs.reverse();
        let (mut builds, mut flash) = (self.log_rows(&logs), self.log_rows(&flash_logs()));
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
        let now = epoch();
        let peers = listed(
            &state_home().join("mios/agent-relay"),
            "peer-",
            "-members.json",
        );
        let peers = peers
            .iter()
            .filter_map(|p| peer_build(&private_json(p)?, now));
        for item in self.local_build().into_iter().chain(peers) {
            let times = self.local_times("+%H:%M:%S", item.events.iter().map(|e| e.0));
            let events = item
                .events
                .iter()
                .enumerate()
                .rev()
                .map(|(i, e)| format!("{}  {}", times.get(i).map_or("", String::as_str), e.1));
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
    /// Structured milestones of the newest build unit here.
    fn local_build(&self) -> Option<Build> {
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
        // Stage and retry context is kept apart from noisy package logs.
        let mut events = self.milestones(unit, r"^\[(RUN|PASS|FAIL)\] +\d+/\d+ ", "1")?;
        events.extend(self.milestones(unit, r"^(\[57-mios-sys-build\] (Attempt |WARNING: Build |ERROR: Persistent)|RuntimeError: Agent installer)", "6")?);
        events.extend(self.milestones(unit, r"^(\[zcode\]|\[\d+/\d+\] STEP |STEP |npm warn deprecated|Successfully installed uv-|Progress: resolved )", "24")?);
        events.sort_by_key(|e| e.0);
        events.drain(..events.len().saturating_sub(32));
        Some(Build {
            unit: unit.into(),
            node: self.node.clone(),
            status: status.trim().into(),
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
    fn listeners(&mut self) -> Vec<String> {
        let offset = stack_offset_of(&self.config);
        let listening = proc_ports(&["/proc/net/tcp", "/proc/net/tcp6"], "0A");
        let mut rows = Vec::new();
        for (name, port) in at(&self.config, "ports")
            .and_then(toml::Value::as_table)
            .into_iter()
            .flatten()
        {
            if let Some(port) = port.as_integer().filter(|_| name != "stack_id") {
                let port = if port == 53 {
                    port
                } else {
                    port.saturating_add(offset)
                };
                let up = u16::try_from(port).is_ok_and(|p| p > 0 && listening.contains(&p));
                rows.push((name.clone(), port, up));
            }
        }
        let kernel = fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        rows.push((
            "wsl-engine".into(),
            0,
            kernel.to_lowercase().contains("microsoft"),
        ));
        if self
            .engine
            .1
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            let info = self
                .stdout(&["podman", "info", "--format", "json"], 2)
                .unwrap_or_default();
            let info: Value = serde_json::from_str(&info).unwrap_or_default();
            self.engine = (
                info["host"].is_object() && truthy(&info["host"]),
                Some(Instant::now()),
            );
        }
        rows.push(("podman-machine".into(), 0, self.engine.0));
        rows.sort_by(|a, b| (a.1 != 0, !a.2, &a.0).cmp(&(b.1 != 0, !b.2, &b.0)));
        listener_rows(&rows, &["/proc/net/udp", "/proc/net/udp6"])
    }
    fn git_ttl(&self) -> io::Result<Duration> {
        let value = at(&self.config, "terminal.monitor.git_poll_s");
        let seconds = value.map_or(Some(30.0), |v| {
            v.as_float().or(v.as_integer().map(|i| i as f64))
        });
        seconds
            .filter(|s| *s > 0.0)
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .ok_or_else(|| io::Error::other("terminal.monitor.git_poll_s must be positive"))
    }
    /// Root-tree status, scanned at most once per [terminal.monitor].git_poll_s for all dashboards.
    fn git_status(&mut self) -> String {
        let Ok(ttl) = self.git_ttl() else {
            return self.git.0.clone();
        };
        if self.git.1.is_none_or(|t| t.elapsed() >= ttl) {
            let roots = [
                std::env::var_os("MIOS_ROOT")
                    .filter(|r| !r.is_empty())
                    .map(PathBuf::from),
                std::env::current_dir().ok(),
            ];
            let fixed = ["/workspaces/MiOS", "/", "/mnt/m"].map(|p| Some(p.into()));
            let root = roots
                .into_iter()
                .chain(fixed)
                .flatten()
                .find(|r| r.join(".git").exists());
            let value = match root.and_then(|r| r.canonicalize().ok()) {
                None => Some("[dim]Git repo not found[/]".into()),
                Some(root) => {
                    let id = sha256_hex(root.as_os_str().as_encoded_bytes());
                    let name = format!("git-status-{}", &id[..16]);
                    shared_probe(&self.halt, probe_directory(), &name, ttl, || {
                        self.git_text(&root)
                    })
                }
            };
            // While another dashboard scans with nothing published yet, keep this line and ask again next pass.
            if let Some(value) = value {
                self.git = (value, Some(Instant::now()));
            }
        }
        self.git.0.clone()
    }
    fn git_text(&self, root: &Path) -> String {
        let mut git = Command::new("git");
        git.args(["--no-optional-locks", "status", "--porcelain", "-b"])
            .current_dir(root);
        match self.halt.output(&mut git, "", Duration::from_secs(2)) {
            Some((0, out)) => git_line(&out),
            _ => GIT_UNAVAILABLE.into(),
        }
    }
}
/// Run one probe per INTERVAL for all of this user's dashboards. The winner of a non-blocking lock publishes its
/// result in the private runtime directory; the others reuse it, or the last one (None before the first).
fn shared_probe(
    halt: &Halt,
    directory: Option<PathBuf>,
    name: &str,
    interval: Duration,
    produce: impl Fn() -> String,
) -> Option<String> {
    let Some(directory) = directory else {
        return Some(produce());
    };
    let path = directory.join(format!("{name}.json"));
    let published = |max_age: Option<Duration>| -> Option<Value> {
        let mut file = File::open(&path).ok()?;
        let (meta, link) = (file.metadata().ok()?, fs::symlink_metadata(&path).ok()?);
        let age = meta.modified().ok()?.elapsed().unwrap_or_default();
        if (meta.dev(), meta.ino()) != (link.dev(), link.ino()) || max_age.is_some_and(|m| age >= m)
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
    let shown = |value: Value| value.as_str().map(str::to_owned);
    if let Some(value) = published(Some(interval)) {
        return shown(value);
    }
    let lock = directory.join(format!("{name}.json.lock"));
    let linked = fs::symlink_metadata(&lock).is_ok_and(|m| m.is_symlink());
    let mut options = File::options();
    options.write(true).create(true).truncate(true).mode(0o600);
    let Some(lock) = (!linked).then(|| options.open(lock).ok()).flatten() else {
        return Some(produce());
    };
    if lock.try_lock().is_err() {
        return published(None).and_then(shown);
    }
    if let Some(value) = published(Some(interval)) {
        return shown(value);
    }
    let value = produce();
    if halt.wait(Duration::ZERO) {
        return None;
    }
    let tmp = directory.join(format!("{name}.json.{}.0.tmp", std::process::id()));
    let written = crate::write_private_new(&tmp, &json!({"value": value}).to_string());
    if written.is_err() || fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
    // Closing alone leaves the lock with a child that is just being started.
    let _ = lock.unlock();
    Some(value)
}
/// This user's private probe cache, or None without a trustworthy runtime directory.
fn probe_directory() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    if !base.is_absolute() || !base.is_dir() {
        return None;
    }
    let directory = base.join("mios-mon");
    let _ = fs::DirBuilder::new().mode(0o700).create(&directory);
    let meta = fs::symlink_metadata(&directory).ok()?;
    (meta.is_dir() && meta.uid() == getuid().as_raw() && meta.mode() & 0o077 == 0)
        .then_some(directory)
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
    // Only broker-owned receipt enums are displayable; leaving the queue is never called an acknowledgment.
    let mail = match receipt["peer_wake_status"].as_str() {
        Some("submitted") => "Peer mail: turn submitted",
        Some("terminal_unacked") => "Peer mail: still unacked",
        Some("terminal_not_in_queue") => "Peer mail: no longer queued",
        _ => "",
    };
    if receipt["state"] == "cli_started" && !mail.is_empty() {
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
/// Local ports of the socket tables PATHS in the given state.
fn proc_ports(paths: &[&str], state: &str) -> HashSet<u16> {
    let port = |line: &str| {
        let fields: Vec<_> = line.split_whitespace().take(4).collect();
        let hex = fields.get(1)?.rsplit_once(':')?.1;
        (fields.get(3) == Some(&state)).then(|| u16::from_str_radix(hex, 16).ok())?
    };
    let tables = paths.iter().filter_map(|p| fs::read_to_string(p).ok());
    tables
        .flat_map(|t| t.lines().skip(1).filter_map(port).collect::<Vec<_>>())
        .collect()
}
/// Local observations, not health conclusions for remote services.
fn listener_rows(rows: &[(String, i64, bool)], udp: &[&str]) -> Vec<String> {
    let udp = proc_ports(udp, "07");
    let line = |(name, port, up): &(String, i64, bool)| {
        let bound = u16::try_from(*port).unwrap_or(0);
        let (label, up) = match (name.as_str(), *up) {
            (_, up) if *port == 0 => (if up { "online" } else { "offline" }, up),
            (name, _) if name.ends_with("_internal") => ("container port", false),
            ("node", _) if udp.contains(&bound) => ("UDP bound", true),
            ("registry", false) if registry_responding(bound) => ("registry API", true),
            (_, true) => ("TCP listen", true),
            _ => ("no local TCP", false),
        };
        let port = if *port == 0 {
            "engine".into()
        } else {
            port.to_string()
        };
        format!("{} {name}  {port}  {label}", if up { '●' } else { '○' })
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
        write!(
            stream,
            "HEAD /v2/ HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept-Encoding: identity\r\n\r\n"
        )?;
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
/// Installer and flash logs the launchers leave in the temporary directories, newest first.
fn flash_logs() -> Vec<PathBuf> {
    let var = |k: &&str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let temp = ["TMPDIR", "TEMP", "TMP"]
        .iter()
        .filter_map(var)
        .find(|p| p.is_dir())
        .unwrap_or("/tmp".into());
    let mut paths = Vec::new();
    for name in [
        "mios-field-install.log",
        "mios-field-flash.log",
        "mios-cat-install.log",
        "mios-cat-flash.log",
    ] {
        paths.extend(var(&"TEMP").map(|t| t.join(name)));
    }
    paths.extend(["mios-field-install.log", "mios-cat-install.log"].map(|n| temp.join(n)));
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    for path in paths {
        if let Some(time) = fs::metadata(&path).ok().and_then(|m| m.modified().ok()) {
            if !found.iter().any(|f| f.1 == path) {
                found.push((time, path));
            }
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found.into_iter().map(|f| f.1).collect()
}

/// Busy and total ticks since boot.
fn cpu_times() -> (f64, f64) {
    let stat = fs::read_to_string("/proc/stat").unwrap_or_default();
    let line = stat.lines().next().unwrap_or("");
    // user nice system idle iowait irq softirq steal; the guest columns after them are already counted in user and nice.
    let ticks: Vec<f64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .filter_map(|n| n.parse().ok())
        .collect();
    let total: f64 = ticks.iter().sum();
    (total - ticks.iter().skip(3).take(2).sum::<f64>(), total)
}
fn memory_percent() -> u64 {
    let info = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let field = |name: &str| {
        let line = info.lines().find_map(|l| l.strip_prefix(name));
        line.and_then(|l| l.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    let total = field("MemTotal:");
    percent(total - field("MemAvailable:"), total)
}
fn percent(part: f64, whole: f64) -> u64 {
    if whole <= 0.0 {
        return 0;
    }
    ((part / whole * 1000.0).round() / 10.0)
        .round_ties_even()
        .clamp(0.0, 100.0) as u64
}
fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_default()
        .trim()
        .to_owned()
}
fn epoch() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn state_home() -> PathBuf {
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
fn listed(directory: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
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
fn private_json(path: &Path) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.is_symlink()
        || meta.uid() != getuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.len() > 1 << 20
    {
        return None;
    }
    serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
}
/// Shell-style paths matching PATTERN; `*` never crosses a slash or matches a leading dot.
fn glob(pattern: &str) -> Vec<PathBuf> {
    let mut found = vec![PathBuf::from(if pattern.starts_with('/') {
        "/"
    } else {
        ""
    })];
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

fn rows(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter(|r| r.is_object())
}
fn truthy(value: &Value) -> bool {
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
fn text(value: &Value) -> String {
    match value {
        Value::Null => "None".into(),
        Value::Bool(b) => if *b { "True" } else { "False" }.into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
/// The first of KEYS that ROW sets to something.
fn first(row: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().map(|k| &row[*k]).find(|v| truthy(v)).map(text)
}
/// One to MAX word characters or EXTRA ones.
fn wordy(s: &str, extra: &str, max: usize) -> bool {
    (1..=max).contains(&s.chars().count())
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || extra.contains(c))
}
/// Peer metadata as literal text: no control, format (bidi, joiners, tags) or private-use characters.
fn clean(value: &str, limit: usize) -> String {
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
/// FIPS 180-4, for the names and captions the relay and the worker panes derive with it.
fn sha256_hex(data: &[u8]) -> String {
    // The constants are the first 32 fractional bits of the roots of the first primes.
    let primes = (2..312u32).filter(|n| (2..*n).all(|d| n % d != 0));
    let bits = |root: f64| (root.fract() * 4294967296.0) as u32;
    let k: Vec<u32> = primes.clone().map(|p| bits(f64::from(p).cbrt())).collect();
    let mut hash = [0u32; 8];
    for (word, prime) in hash.iter_mut().zip(primes) {
        *word = bits(f64::from(prime).sqrt());
    }
    let mut padded = data.to_vec();
    padded.push(0x80);
    padded.resize((data.len() + 9).next_multiple_of(64) - 8, 0);
    padded.extend(((data.len() as u64) * 8).to_be_bytes());
    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let (a, b) = (w[i - 15], w[i - 2]);
            let low = a.rotate_right(7) ^ a.rotate_right(18) ^ (a >> 3);
            let high = b.rotate_right(17) ^ b.rotate_right(19) ^ (b >> 10);
            w[i] = w[i - 16]
                .wrapping_add(low)
                .wrapping_add(w[i - 7])
                .wrapping_add(high);
        }
        let mut s = hash;
        for (k, w) in k.iter().zip(w) {
            let [a, b, c, _, e, f, g, h] = s;
            let one = (e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(h)
                .wrapping_add(*k)
                .wrapping_add(w);
            let two = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
                .wrapping_add((a & b) ^ (a & c) ^ (b & c));
            s.rotate_right(1);
            s[4] = s[4].wrapping_add(one);
            s[0] = one.wrapping_add(two);
        }
        for (sum, part) in hash.iter_mut().zip(s) {
            *sum = sum.wrapping_add(part);
        }
    }
    hash.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn halt() -> (UnixStream, Halt) {
        let (stop, halt) = UnixStream::pair().unwrap();
        (stop, Halt(halt))
    }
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

    /// Does nothing by itself: `frame_matches_the_python_monitor` runs it with the fixture's environment.
    #[test]
    fn probe() {
        let Some(path) = std::env::var_os("MIOS_FEED_PROBE") else {
            return;
        };
        let request = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        let feed = start(&request, true).unwrap();
        println!("\njournal {}", feed.journal.unwrap_or_default().display());
        let take = || feed.frames.recv_timeout(Duration::from_secs(20)).unwrap();
        for _ in 0..3 {
            take();
        }
        println!("frame {}", take());
    }

    #[test]
    fn frame_matches_the_python_monitor() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_str().unwrap();
        let at = |name: &str| dir.path().join(name);
        let stub = |name: &str, body: &str| {
            put(at("bin").join(name), &format!("#!/bin/sh\n{body}\n"), 0o755)
        };
        let launch = "a".repeat(64);
        put(
            at("panes"),
            &format!(
                "%1\t{launch}\t{}:cap one\ttitle\n%3\t\t\tplain\n",
                &sha256_hex(format!("{launch}:task_1").as_bytes())[..20]
            ),
            0o600,
        );
        put(at(&format!("relay/worker-launches/{launch}.json")), &json!({"launch_id": launch, "pane": "%1",
            "task_id": "task_0", "current_task_id": "task_1", "worker_id": "w-one", "headless_status": "running",
            "state": "cli_started", "peer_wake_status": "submitted"}).to_string(), 0o600);
        put(
            at("relay/peer-545fd5aaf5cc17b6-members.json"),
            &receipt(epoch() as i64),
            0o600,
        );
        put(
            at("cwd/tasks.jsonl"),
            "{\"id\":\"task_1\",\"number\":1,\"title\":\"First\\u0007 task\"}\n",
            0o600,
        );
        put(at("receipt"), &json!({"ok": true, "result": {"agents": [
                {"agent_id": "head-one-11111111", "online": true}, {"agent_id": "w-one", "online": true},
                {"agent_id": "off", "label": "Off"}, {"agent_id": "ghost", "online": true, "source": "workspace/x"}],
            "panes": [{"pane": "%9", "title": "T", "dead": true}], "messages": [{"status": "queued"}],
            "errors": [], "sources": [{"source": "local"}]}}).to_string(), 0o600);
        put(at("global"), "{\"agents\":[{\"agent_id\":\"sys\",\"source\":\"system/root\",\"online\":true}],\"messages\":[],\"panes\":[],\"sessions\":[],\"subagents\":[],\"sources\":[{\"source\":\"system\"}],\"errors\":[]}\n", 0o600);
        stub("relay", &format!("cat > {d}/relay.in; cat {d}/receipt"));
        stub(
            "observer",
            &format!("echo $$ > {d}/pid; cat {d}/global; exec sleep 60"),
        );
        stub("tmux", &format!("cat {d}/panes"));
        stub("podman", "exit 125");
        stub(
            "git",
            "printf '## main...origin/main [ahead 1]\\nM  a\\n M b\\n?? c\\nMM d\\n'",
        );
        stub("systemctl", "case \"$*\" in *--user*) exit 1;; *\"show mios-ps5\"*) echo active;;
            *mios-ps5-*) echo 'mios-ps5-abcdef1234-1797456833.service loaded'; echo 'mios-ps5-bad.service x';;
            *list-units*) echo 'mios-flash.service l'; echo 'mios-web.service l';;
            *) printf 'Id=miosd.service\\nActiveState=inactive\\nUnitFileState=disabled\\nUnitFilePreset=disabled\\n\\nId=mios-daemon.service\\nActiveState=active\\n';; esac");
        stub("journalctl", "case \"$*\" in *short-iso*) echo '2026-12-21T10:11:12+0000 host a[1]: hello';;
            *'-n 1 '*) echo '100.5 host bash[1]: [RUN]   44/84  52%';;
            *'-n 6 '*) echo '300.1 host b[1]: RuntimeError: Agent installer did not produce executable /a/b/tool.x';;
            *) exit 1;; esac");
        put(
            at("logs/mios-a-build/build-1.log"),
            &"x".repeat(3000),
            0o600,
        );
        File::options()
            .write(true)
            .open(at("logs/mios-a-build/build-1.log"))
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_797_000_000))
            .unwrap();
        put(at("mios.toml"), &format!("[monitor.build]\nlog_dirs = ['{d}/logs/mios-*-build']\npatterns = ['build*.log']\n[ports]\nstack_id = 1\ndns = 53\nweb_internal = 99\n"), 0o600);
        put(at("request"), &json!({"observation_command": [at("bin/observer")], "state": at("relay"),
            "colors": {"success": "#00ff00"}, "agents": [{"name": "cli", "installed": true, "mcp": true}],
            "observation_request": {"action": "observe", "observation": {"refresh_s": 1},
                "config": {"binary": at("bin/relay"), "max_state_bytes": 65536}}}).to_string(), 0o600);
        fs::create_dir(at("cwd/.git")).unwrap();
        fs::create_dir(at("run")).unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "feed::tests::probe", "--nocapture"])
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
            ])
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        let line = |key: &str| {
            out.lines()
                .find_map(|l| l.strip_prefix(key))
                .unwrap_or_else(|| panic!("{out}"))
        };
        let log = at("logs/mios-a-build/build-1.log").display().to_string();
        assert_eq!(line("journal "), log);
        let mut frame: Value = serde_json::from_str(line("frame ")).unwrap();
        for sampled in ["cpu", "ram", "disk", "identity"] {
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
        let unit = "mios-ps5-abcdef1234-1797456833.service";
        let host = hostname();
        assert_eq!(
            frame,
            json!({
                "online": 6, "heads": 2, "workers": 3, "running": 1, "queued": 1, "partial": false, "stale": false,
                "history": [], "colors": {"success": "#00ff00", "primary_surface": "#00ff00"},
                "clients": [{"id": "cli", "name": "cli", "kind": "Client", "state": "installed", "task": "MCP"}],
                "stream": ["10:11:12 a[1]: hello"],
                "git": "Branch: main...origin/main [ahead 1] | 2 staged | 2 mod | 1 untracked",
                "services": {"Daemon": "active", "miosd (preset)": "disabled", "AI": "unknown", "Pipe": "unknown", "Dispatch": "unknown"},
                "listeners": ["○ podman-machine  engine  offline", "○ wsl-engine  engine  offline",
                    "○ dns  53  no local TCP", "○ web_internal  10099  container port"],
                "flash": [{"id": "mios-flash.service", "name": "mios-flash.service", "state": "running", "kind": "Unit"}],
                "build": [
                    {"id": unit, "name": format!("PS5 · {host}"), "kind": "Build", "state": "running", "task": "03:05:00  ERROR  missing executable tool.x"},
                    {"id": format!("{unit}/0"), "name": "03:05:00  ERROR  missing executable tool.x", "kind": "Event", "state": "failed"},
                    {"id": format!("{unit}/1"), "name": "03:01:40  RUN  44/84 stages", "kind": "Event", "state": ""},
                    {"id": log, "name": "build-1.log", "kind": "Log", "task": "2 KiB", "state": "Dec 11 17:40"}],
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
    fn a_request_without_an_observer_is_refused() {
        for request in [
            json!({}),
            json!({"observation_command": []}),
            json!({"observation_command": ["true"]}),
        ] {
            assert!(start(&request, false).is_err());
        }
    }

    #[test]
    fn commands_end_at_their_limit_or_with_the_feed() {
        let (stop, halt) = halt();
        let start = Instant::now();
        assert!(halt
            .output(
                Command::new("sleep").arg("30"),
                "",
                Duration::from_millis(50)
            )
            .is_none());
        // More input and output than a pipe holds passes through.
        let text = "0123456789abcde\n".repeat(20_000);
        let echoed = halt
            .output(&mut Command::new("cat"), &text, Duration::from_secs(20))
            .unwrap();
        assert!(echoed == (0, text));
        drop(stop);
        assert!(halt
            .output(Command::new("sleep").arg("30"), "", Duration::from_secs(30))
            .is_none());
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_lost_or_invalid_observation_keeps_its_rows_as_stale() {
        let (_stop, halt) = halt();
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
    }

    #[test]
    fn only_fresh_private_peer_receipts_join_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peer-545fd5aaf5cc17b6-members.json");
        let merged = |body: &str, mode: u32, now: f64| {
            put(path.clone(), body, mode);
            let mut frame = json!({"agents": [{"agent_id": "head-one-11111111", "online": true}]});
            merge_workspace(&mut frame, dir.path(), "here", now);
            assert!(!frame.to_string().contains("never-export"));
            (
                rows(&frame["agents"]).count(),
                frame["workspace_partial"] == true,
            )
        };
        assert_eq!(merged(&receipt(100), 0o600, 101.0), (4, false));
        assert_eq!(merged(&receipt(100), 0o600, 121.0), (1, true));
        assert_eq!(merged(&receipt(100), 0o600, 97.0), (1, true));
        assert_eq!(merged(&receipt(100), 0o644, 101.0), (1, true));
        assert_eq!(
            merged(&receipt(100).replace("peer-54", "peer-55"), 0o600, 101.0),
            (1, true)
        );
        fs::rename(&path, dir.path().join("moved")).unwrap();
        std::os::unix::fs::symlink("moved", &path).unwrap();
        assert!(private_json(&path).is_none());
    }

    #[test]
    fn an_agent_two_peers_name_stays_with_one_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let write = |peer: &str, change: &dyn Fn(&mut Value)| {
            let gateway = format!("peer-{}", &sha256_hex(peer.as_bytes())[..16]);
            let mut row = json!({"head": "head-one", "peer": peer, "gateway": gateway, "sampled": 100, "node": peer,
                "members": {peer: "head", "shared": "task"}});
            change(&mut row);
            let path = dir.path().join(format!("{gateway}-members.json"));
            put(path, &row.to_string(), 0o600);
        };
        let merged = || {
            let mut frame = json!({"agents": [{"agent_id": "head-one", "online": true}]});
            merge_workspace(&mut frame, dir.path(), "here", 101.0);
            frame
        };
        for n in 0..6 {
            write(&format!("head-peer{n}"), &|_| ());
        }
        let first = merged();
        assert_eq!(first["workspace_partial"], false);
        assert_eq!(rows(&first["agents"]).count(), 8);
        for _ in 0..20 {
            assert_eq!(merged(), first);
        }
        // An absent roster is an empty one; a null roster is a broken receipt.
        write("head-peer0", &|row| row["local_members"] = Value::Null);
        assert_eq!(merged()["workspace_partial"], true);
    }

    #[test]
    fn a_fractional_refresh_is_kept() {
        for (given, seconds) in [
            (json!(2.5), 2.5),
            (json!(5), 5.0),
            (json!(0), 1.0),
            (Value::Null, 2.0),
        ] {
            let relay = json!({"observation": {"refresh_s": given}});
            assert_eq!(refresh(&relay).as_secs_f64(), seconds);
        }
    }

    #[test]
    fn peer_builds_carry_milestones_only() {
        let peer = |message: &str, sampled: i64| {
            json!({"build": {"unit": "mios-ps5-1234567-999999999.service", "node": "b2", "status": "failed",
                "events": [[500, message]]}, "sampled": sampled, "node": "b2", "peer": "p", "members": {"p": "head"}})
        };
        assert!(peer_build(&peer("FAILED  image attempt 1/3", 100), 110.0).is_some());
        assert!(peer_build(&peer("FAILED  image attempt 1/3", 100), 125.0).is_none());
        assert!(peer_build(&peer("echo $SECRET", 100), 110.0).is_none());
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
        ] {
            assert_eq!(event(line).as_deref(), shown, "{line}");
        }
    }

    #[test]
    fn dashboards_share_one_probe_per_interval() {
        let dir = tempfile::tempdir().unwrap();
        let (_stop, halt) = halt();
        let runs = std::cell::Cell::new(0);
        let probe = |seconds| {
            shared_probe(
                &halt,
                Some(dir.path().into()),
                "p",
                Duration::from_secs(seconds),
                || {
                    runs.set(runs.get() + 1);
                    format!("value-{}", runs.get())
                },
            )
        };
        let lock = File::create(dir.path().join("p.json.lock")).unwrap();
        lock.lock().unwrap();
        assert_eq!(probe(60), None);
        lock.unlock().unwrap();
        assert_eq!(
            (probe(60), probe(60)),
            (Some("value-1".into()), Some("value-1".into()))
        );
        lock.lock().unwrap();
        assert_eq!(probe(0).as_deref(), Some("value-1"));
        lock.unlock().unwrap();
        assert_eq!(probe(0).as_deref(), Some("value-2"));
        // A link in place of the result is not followed.
        fs::rename(dir.path().join("p.json"), dir.path().join("q")).unwrap();
        std::os::unix::fs::symlink("q", dir.path().join("p.json")).unwrap();
        assert_eq!(probe(60).as_deref(), Some("value-3"));
    }

    #[test]
    fn listeners_tell_sockets_containers_and_a_forwarded_registry_apart() {
        let table = tempfile::NamedTempFile::new().unwrap();
        fs::write(&table, "header\n1: 00000000:21CA 00000000:0000 07\n").unwrap();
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
        let row = |name: &str, port: u16| (name.to_owned(), i64::from(port), false);
        let shown = listener_rows(
            &[
                row("node", 8650),
                row("registry", port),
                row("pgvector_internal", 5432),
                row("other", 8650),
            ],
            &[table.path().to_str().unwrap()],
        );
        assert_eq!(
            shown,
            [
                "● node  8650  UDP bound".to_owned(),
                format!("● registry  {port}  registry API"),
                "○ pgvector_internal  5432  container port".into(),
                "○ other  8650  no local TCP".into()
            ]
        );
        assert!(!registry_responding(port));
        answers.join().unwrap();
        assert!(!registry_responding(port));
    }

    #[test]
    fn names_and_patterns_read_as_in_python() {
        assert_eq!(
            clean("a\u{202e}b\u{7}e\u{301}\u{200d}c\u{e000} d", 6),
            "abe\u{301}c "
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        for (pattern, name, hit) in [
            ("dep[k-m]oy*.log", "deploy-1.log", true),
            ("[!a]?", "ab", false),
            ("[", "[", true),
        ] {
            let [pattern, name] = [pattern, name].map(|s| s.chars().collect::<Vec<_>>());
            assert_eq!(wild(&pattern, &name), hit, "{pattern:?}");
        }
    }
}
