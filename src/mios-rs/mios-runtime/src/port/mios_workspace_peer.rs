// AI-hint: Exchanges explicitly addressed workspace notes and the member roster with one peer machine over an SSH pipe.
// AI-related: usr/lib/systemd/user/mios-workspace-peer.service, usr/share/mios/mios.toml [mcp.agents], tools/native/mios-agent-relay/src/main.rs, usr/lib/mios/mios_mcp_federation.py
use crate::support::{at, config, run, Finished, Outcome};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{LazyLock, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-workspace-peer", main)];

const LIMIT: usize = 1024 * 1024;
const TAILSCALE: &str = "/usr/bin/tailscale";
const WSL_TAILSCALE: &str = "/mnt/c/Program Files/Tailscale/tailscale.exe";
/// EX_TEMPFAIL: `--resolve` found no workspace head yet, which is not a failure.
const NO_HEAD: i32 = 75;
const NATIVE_SSH: [&str; 2] = [TAILSCALE, WSL_TAILSCALE];
const REMOTE: &str = "/usr/libexec/mios/mios-workspace-peer";
const USAGE: &str =
    "usage: mios-workspace-peer [-h] [--connect CONNECT] [--ssh SSH] [--port PORT] head peer";

/// No single live workspace head to exchange mail for; one may open later.
#[derive(Debug)]
struct HeadMissing(&'static str);

impl std::fmt::Display for HeadMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for HeadMissing {}

fn named(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(&format!("^(?:{pattern})$")).is_ok_and(|re| re.is_match(text))
}

fn truthy(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false)) && *value != "" && *value != 0
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

fn hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_default()
        .trim()
        .into()
}

fn read_json(path: &Path) -> Outcome<Value> {
    let text = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(serde_json::from_slice(&text).map_err(|e| format!("{}: {e}", path.display()))?)
}

fn write_private(path: &Path, data: &Value) -> Outcome<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    file.write_all(data.to_string().as_bytes())?;
    file.persist(path)?;
    Ok(())
}

// --- local build activity ---

/// Only these milestones, never raw log text, may cross the peer link.
static EVENTS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    [
        (
            r"^\[(RUN|PASS|FAIL)\] +(\d{1,4}/\d{1,4}) ",
            "${1}  ${2} stages",
        ),
        (
            r"^\[57-mios-sys-build\] Attempt (\d+/\d+): Building localhost/([\w.-]+)",
            "Attempt ${1}  ${2}",
        ),
        (
            r"^npm warn deprecated",
            "npm  dependency deprecation warning",
        ),
        (r"^Successfully installed uv-([0-9.]+)", "Installed uv ${1}"),
        (
            r"^Progress: resolved (\d+), reused (\d+), downloaded (\d+), added (\d+)",
            "Packages ${1} resolved ${2} reused ${3} downloaded ${4} added",
        ),
        (
            r"^\[(\d+/\d+)\] STEP (\d+/\d+): ([A-Z]+)(?: |$)",
            "Image ${1}  step ${2}  ${3}",
        ),
        (
            r"^STEP (\d+/\d+): (RUN|COPY|FROM|ADD|ENV) ",
            "Container ${1}  ${2}",
        ),
        (
            r"^\[zcode\] pnpm --filter @zcode/(cli|server|web)",
            "ZCode  ${1} build",
        ),
        (r"^\[zcode\] sha256: ([a-f0-9]{12})", "ZCode  archive ${1}"),
        (
            r"^RuntimeError: Agent installer did not produce executable .*/([\w.-]+)$",
            "ERROR  missing executable ${1}",
        ),
        (
            r"^\[57-mios-sys-build\] WARNING: Build .* failed on attempt (\d+/\d+)",
            "FAILED  image attempt ${1}",
        ),
        (
            r"^\[57-mios-sys-build\] ERROR: Persistent build failure",
            "FAILED  image retries exhausted",
        ),
        (r"^VERIFIED-LOCAL-IMAGE$", "Image verified"),
    ]
    .into_iter()
    .filter_map(|(pattern, text)| Some((Regex::new(pattern).ok()?, text)))
    .collect()
});

static BUILD: LazyLock<Mutex<Value>> = LazyLock::new(|| Mutex::new(json!({})));

fn event(line: &str) -> Option<String> {
    let (found, text) = EVENTS
        .iter()
        .find_map(|(pattern, text)| Some((pattern.captures(line)?, text)))?;
    let mut out = String::new();
    found.expand(text, &mut out);
    Some(out.chars().take(90).collect())
}

fn query(argv: &[&str]) -> Option<Finished> {
    let done = run(argv, Some(b""), Some(Duration::from_secs(4))).ok()?;
    (!done.timed_out).then_some(done)
}

fn journal(unit: &str, pattern: &str, count: &str) -> Option<Vec<(u64, String)>> {
    let done = query(&[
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
    ])?;
    // With --grep, journalctl exits 1 on no matches and prints newest first.
    match done.code {
        0 => {}
        1 => return Some(Vec::new()),
        _ => return None,
    }
    let text = String::from_utf8_lossy(&done.stdout);
    let row = |line: &str| {
        let (head, message) = line.split_once(": ")?;
        let time: f64 = head.split_whitespace().next()?.parse().ok()?;
        Some((time as u64, event(message)?))
    };
    Some(text.lines().rev().filter_map(row).collect())
}

fn local_build() -> Option<Value> {
    let listed = query(&[
        "systemctl",
        "list-units",
        "--all",
        "--type=service",
        "--plain",
        "--no-legend",
        "--no-pager",
        "mios-ps5-*",
    ])
    .filter(|done| done.code == 0)?;
    let listed = String::from_utf8_lossy(&listed.stdout);
    let shape = Regex::new(r"^mios-ps5-[0-9a-f]{7,40}-([0-9]{9,12})\.service$").ok()?;
    let (_, unit) = listed
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter_map(|unit| Some((shape.captures(unit)?[1].parse::<u64>().ok()?, unit)))
        .max()?;
    let status = query(&["systemctl", "show", unit, "-p", "ActiveState", "--value"])
        .filter(|done| done.code == 0)?;
    // Stage and retry context is kept apart from noisy package logs.
    let mut events = journal(unit, r"^\[(RUN|PASS|FAIL)\] +\d+/\d+ ", "1")?;
    events.extend(journal(
        unit,
        r"^(\[57-mios-sys-build\] (Attempt |WARNING: Build |ERROR: Persistent)|RuntimeError: Agent installer)",
        "6",
    )?);
    events.extend(journal(
        unit,
        r"^(\[zcode\]|\[\d+/\d+\] STEP |STEP |npm warn deprecated|Successfully installed uv-|Progress: resolved )",
        "24",
    )?);
    events.sort_by_key(|event| event.0);
    Some(json!({
        "unit": unit, "status": String::from_utf8_lossy(&status.stdout).trim(),
        "events": events, "node": hostname(), "sampled": now(),
    }))
}

/// Runs beside the exchange: relay delivery never waits for systemd or the journal.
fn sample_builds() {
    loop {
        let sample = local_build().unwrap_or_else(|| json!({}));
        *BUILD.lock().unwrap_or_else(PoisonError::into_inner) = sample;
        std::thread::sleep(Duration::from_secs(5));
    }
}

// --- who takes part ---

fn started(pid: u64) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(") ")?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

fn live(row: &Value, now: u64) -> bool {
    let running = || {
        let pid = row["runtime_pid"].as_u64()?;
        let owner = fs::metadata(format!("/proc/{pid}")).ok()?.uid();
        // SAFETY: getuid has no preconditions.
        Some(owner == unsafe { libc::getuid() } && started(pid)? == row["runtime_start"].as_u64()?)
    };
    row["expires"].as_f64().unwrap_or(0.0) > now as f64
        && !truthy(&row["closed"])
        && !truthy(&row["paused"])
        && running().unwrap_or(false)
}

fn task(row: &Value) -> &Value {
    Some(&row["current_task_id"])
        .filter(|id| truthy(id))
        .unwrap_or(&row["task_id"])
}

fn roster(state: &Value, head: &str, launches: &[Value], now: u64) -> Outcome<Map<String, Value>> {
    let agents = &state["agents"];
    let mut members = Map::new();
    if !live(&agents[head], now) {
        return Ok(members);
    }
    members.insert(head.into(), "head".into());
    for row in launches {
        let who = row["worker_id"].as_str().unwrap_or_default();
        if row["head_id"] == head
            && (truthy(&row["mcp_verified"]) || row["execution"] == "interactive")
            && row["state"] == "cli_started"
            && live(&agents[who], now)
            && agents[who]["parent_agent_id"] == head
        {
            if task(row).is_null() {
                return Err(format!("worker launch of {who} names no task").into());
            }
            members.insert(who.into(), task(row).clone());
        }
    }
    Ok(members)
}

fn generation_base(id: &str) -> &str {
    let tail = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    match id.rsplit_once('-') {
        Some((base, end)) if end.len() == 8 && end.bytes().all(tail) => base,
        _ => id,
    }
}

/// Follow head rotation only within the pinned workspace, to its one live process.
fn current_head(expected: &str, state: &Value, now: u64) -> Outcome<String> {
    let agents = state["agents"]
        .as_object()
        .ok_or("relay state has no agents")?;
    let choices: Vec<&String> = agents
        .iter()
        .filter(|(who, row)| {
            named(who)
                && generation_base(who) == generation_base(expected)
                && !truthy(&row["parent_agent_id"])
                && live(row, now)
        })
        .map(|(who, _)| who)
        .collect();
    match choices[..] {
        _ if choices.iter().any(|who| *who == expected) => Ok(expected.into()),
        [one] => Ok(one.clone()),
        _ => Err(HeadMissing("workspace head missing or ambiguous").into()),
    }
}

/// `find()` once a workspace head exists. Its absence is normal and is reported once.
fn wait_for(
    find: impl Fn() -> Outcome<String>,
    place: &str,
    log: &mut impl Write,
    mut pause: impl FnMut(),
) -> Outcome<String> {
    let mut reported = false;
    loop {
        match find() {
            Err(error) if error.is::<HeadMissing>() => {
                if !reported {
                    writeln!(log, "waiting for a workspace head on {place}: {error}")?;
                    reported = true;
                }
            }
            found => return found,
        }
        pause();
    }
}

fn public_turns(members: &Map<String, Value>, launches: &[Value]) -> Value {
    let mut turns = json!({});
    for row in launches {
        let who = row["worker_id"].as_str().unwrap_or_default();
        if row["state"] == "cli_started"
            && members
                .get(who)
                .is_some_and(|held| held != "head" && held == task(row))
        {
            let known = [
                "running",
                "waiting",
                "blocked",
                "failed",
                "completed",
                "paused",
            ];
            let turn = known.iter().find(|turn| row["headless_status"] == **turn);
            turns[who] = json!(turn.unwrap_or(&"unknown"));
        }
    }
    turns
}

// --- notes ---

fn deliverable(body: &str) -> bool {
    !body.trim().is_empty() && body.len() <= 4096
}

/// The `@peer TARGET TEXT` note in a relay message, when a member addressed it to the link and
/// this peer holds the target. Every link reads the same inbox, so it leaves the others' notes alone.
fn outbound(
    m: &Value,
    local: &Map<String, Value>,
    head: &str,
    address: &str,
    route: &Value,
    targets: &Map<String, Value>,
) -> Option<Value> {
    let (sender, mid) = (m["from"].as_str()?, m["message_id"].as_str()?);
    if !local.contains_key(sender)
        || m["created"].as_f64()? < route["since"].as_f64()?
        || route["sent"].get(mid).is_some()
        || m["to"] != (if sender == head { address } else { head })
    {
        return None;
    }
    let (target, body) = m["message"]
        .as_str()?
        .strip_prefix("@peer ")?
        .split_once(' ')?;
    (targets.contains_key(target) && named(target) && deliverable(body))
        .then(|| json!({"sender": sender, "target": target, "body": body, "mid": mid}))
}

fn delivery(note: &Value, remote: &Value, local: &Map<String, Value>) -> Option<Value> {
    let (sender, target) = (note["sender"].as_str()?, note["target"].as_str()?);
    let (mid, body) = (note["mid"].as_str()?, note["body"].as_str()?);
    if remote.get(sender).is_none()
        || !local.contains_key(target)
        || ![sender, target, mid].into_iter().all(named)
        || !deliverable(body)
    {
        return None;
    }
    let key = digest(&format!(r#"["{sender}", "{target}", "{mid}"]"#));
    Some(json!({
        "to": target, "message_id": format!("peer-{}", &key[..40]),
        "message": format!("Peer data only from {sender} (no assignment authority): {body}"),
    }))
}

// --- the relay ---

/// The merged SSOT, read once per process: a round can make dozens of relay calls inside its deadline.
fn settings() -> Outcome<&'static toml::Value> {
    static MERGED: OnceLock<toml::Value> = OnceLock::new();
    Ok(match MERGED.get() {
        Some(merged) => merged,
        None => {
            let merged = config()?;
            MERGED.get_or_init(|| merged)
        }
    })
}

fn relay_directory() -> Outcome<PathBuf> {
    let set = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(directory) = set("MIOS_AGENT_RELAY_STATE") {
        if !directory.is_absolute() {
            return Err("MIOS_AGENT_RELAY_STATE must be absolute".into());
        }
        return Ok(directory);
    }
    let config = settings()?;
    let relative = at(config, "mcp.agents.state_directory")
        .and_then(toml::Value::as_str)
        .map(Path::new)
        .ok_or("[mcp.agents].state_directory is not set")?;
    if relative.is_absolute() || relative.components().any(|part| part.as_os_str() == "..") {
        return Err("[mcp.agents].state_directory must stay beneath caller state".into());
    }
    let primary = set("XDG_STATE_HOME")
        .or_else(|| Some(set("HOME")?.join(".local/state")))
        .ok_or("neither XDG_STATE_HOME nor HOME is set")?
        .join(relative);
    // A hardened unit sees its home read-only, where creating an existing directory still
    // succeeds; only a probe file shows whether state can be written.
    let writable = |dir: &PathBuf| {
        fs::create_dir_all(dir).is_ok()
            && tempfile::Builder::new()
                .prefix(".relay-write-probe-")
                .tempfile_in(dir)
                .is_ok()
    };
    let fallback = set("MIOS_MCP_STATE_DIR")
        .unwrap_or_else(|| "/var/lib/mios/mcp".into())
        .join(relative);
    Ok(if !writable(&primary) && writable(&fallback) {
        fallback
    } else {
        primary
    })
}

fn relay_call(root: &Path, action: &str, mut request: Value) -> Outcome<Value> {
    let config = settings()?;
    let enabled = |table: &str| {
        at(config, table).filter(|t| t.get("enabled").and_then(toml::Value::as_bool) == Some(true))
    };
    let relay = enabled("mcp.agents").ok_or("the agent relay is disabled")?;
    if action == "register" {
        let kinds = enabled("agent_cli").and_then(|t| t.get("tools")?.as_array());
        let known = |row: &toml::Value| {
            row.get("name").and_then(toml::Value::as_str) == request["kind"].as_str()
        };
        if !kinds.is_some_and(|rows| rows.iter().any(known)) {
            return Err("Agent kind is not in the SSOT CLI catalog".into());
        }
        let pid = std::process::id();
        request["runtime_pid"] = pid.to_string().into();
        if let Some(start) = started(pid.into()) {
            request["runtime_start"] = start.to_string().into();
        }
    }
    request["action"] = action.into();
    request["config"] = serde_json::to_value(relay)?;
    let binary = relay
        .get("binary")
        .and_then(toml::Value::as_str)
        .ok_or("[mcp.agents].binary is not set")?;
    let root = root.to_str().ok_or("relay state path is not UTF-8")?;
    let done = run(
        &[binary, "--state", root],
        Some(request.to_string().as_bytes()),
        Some(Duration::from_secs(15)),
    )
    .map_err(|e| format!("{binary}: {e}"))?;
    if done.timed_out {
        return Err("agent relay timed out".into());
    }
    let mut reply: Value = serde_json::from_slice(&done.stdout)?;
    if done.code != 0 || reply["ok"] != true {
        return Err(reply["error"]
            .as_str()
            .unwrap_or("agent relay failed")
            .into());
    }
    Ok(reply["result"].take())
}

/// The link's private relay token, made on first use; only this user may be able to read it.
fn lease(key: &Path) -> Outcome<String> {
    if !key.exists() {
        let mut bytes = [0; 32];
        fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(key)?;
        file.write_all(token.as_bytes())?;
    }
    let held = fs::symlink_metadata(key)?;
    if held.is_symlink() || held.mode() & 0o077 != 0 {
        return Err("private transport lease required".into());
    }
    Ok(fs::read_to_string(key)?)
}

struct Endpoint {
    head: String,
    peer: String,
    root: PathBuf,
    address: String,
    token: String,
    /// What this link has carried: {head, since, sent: {message id: time}}.
    route: Value,
    renewed: Instant,
    accepted: Vec<Value>,
    /// Who the peer last said it holds, and until when that may be relied on.
    targets: Map<String, Value>,
    targets_until: Instant,
    members: Map<String, Value>,
    notes: Vec<Value>,
    turns: Value,
}

impl Endpoint {
    fn new(head: String, peer: String) -> Outcome<Self> {
        let root = relay_directory()?;
        let address = format!("peer-{}", &digest(&peer)[..16]);
        let path = root.join(format!("{address}-route.json"));
        let mut route = if path.exists() {
            read_json(&path)?
        } else {
            Value::Null
        };
        if route["head"] != head.as_str() {
            route = json!({"head": head, "since": now(), "sent": {}});
        }
        if !route["since"].is_u64() || !route["sent"].is_object() {
            return Err(format!("{}: not a peer route", path.display()).into());
        }
        let token = lease(&root.join(format!("{address}-lease")))?;
        let endpoint = Endpoint {
            token,
            renewed: Instant::now(),
            accepted: Vec::new(),
            targets: Map::new(),
            targets_until: Instant::now(),
            members: Map::new(),
            notes: Vec::new(),
            turns: json!({}),
            head,
            peer,
            root,
            address,
            route,
        };
        endpoint.call(
            "register",
            json!({"kind": "codex", "role": "worker", "label": "MiOS Codex peer transport", "node": hostname()}),
        )?;
        endpoint.save("route", &endpoint.route)?;
        Ok(endpoint)
    }

    fn save(&self, what: &str, data: &Value) -> Outcome<()> {
        write_private(
            &self.root.join(format!("{}-{what}.json", self.address)),
            data,
        )
    }

    fn call(&self, action: &str, mut request: Value) -> Outcome<Value> {
        request["agent_id"] = self.address.as_str().into();
        request["token"] = self.token.as_str().into();
        relay_call(&self.root, action, request)
    }

    fn snapshot(&mut self) -> Outcome<Value> {
        if self.renewed.elapsed() > Duration::from_secs(60) {
            self.call("receive", json!({}))?;
            self.renewed = Instant::now();
        }
        let state = read_json(&self.root.join("state.json"))?;
        let launches = fs::read_dir(self.root.join("worker-launches"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.to_string_lossy().ends_with(".json"))
            .map(|path| read_json(&path))
            .collect::<Outcome<Vec<_>>>()?;
        if current_head(&self.head, &state, now())? != self.head {
            return Err("workspace rotated; reconnect".into());
        }
        self.members = roster(&state, &self.head, &launches, now())?;
        if Instant::now() >= self.targets_until {
            self.targets.clear();
        }
        self.notes = state["messages"]
            .as_array()
            .ok_or("relay state has no messages")?
            .iter()
            .filter_map(|m| {
                outbound(
                    m,
                    &self.members,
                    &self.head,
                    &self.address,
                    &self.route,
                    &self.targets,
                )
            })
            .take(32)
            .collect();
        self.turns = public_turns(&self.members, &launches);
        let build = BUILD.lock().unwrap_or_else(PoisonError::into_inner).clone();
        Ok(json!({
            "head": self.head, "peer": self.peer, "members": self.members, "notes": self.notes,
            "accepted": self.accepted, "turns": self.turns, "node": hostname(), "build": build,
        }))
    }

    fn ingest(&mut self, packet: &Value) -> Outcome<()> {
        self.targets.clear();
        if packet["head"] != self.peer.as_str() || packet["peer"] != self.head.as_str() {
            return Err("unexpected workspace generation".into());
        }
        self.accepted.clear();
        let remote = &packet["members"];
        if self.members.is_empty() || remote[&self.peer] != "head" {
            return Ok(());
        }
        self.targets = remote.as_object().cloned().unwrap_or_default();
        self.targets_until = Instant::now() + Duration::from_secs(20);
        let now = now();
        let field = |name: &str, absent: Value| packet.get(name).cloned().unwrap_or(absent);
        self.save(
            "members",
            &json!({
                "head": self.head, "peer": self.peer, "gateway": self.address, "sampled": now,
                "members": remote, "turns": field("turns", json!({})), "build": field("build", json!({})),
                "node": field("node", json!("")), "local_members": self.members, "local_turns": self.turns,
            }),
        )?;
        for note in packet["notes"]
            .as_array()
            .ok_or("peer packet has no notes")?
        {
            if let Some(message) = delivery(note, remote, &self.members) {
                let status = self.call("send", message)?["status"].take();
                if status == "queued" || status == "received" {
                    self.accepted.push(note["mid"].clone());
                }
            }
        }
        if self.notes.is_empty() {
            return Ok(());
        }
        let taken = packet["accepted"]
            .as_array()
            .ok_or("peer packet has no accepted list")?;
        for note in self
            .notes
            .iter()
            .filter(|note| taken.contains(&note["mid"]))
        {
            let mid = note["mid"].as_str().unwrap_or_default();
            if note["sender"] == self.head.as_str() {
                self.call("ack", json!({"message_id": mid}))?;
            }
            self.route["sent"][mid] = now.into();
            eprintln!("transport accepted {mid}");
        }
        self.save("route", &self.route)
    }
}

// --- the pipe ---

/// Wait until `fd` can move a pipe-sized block, or fail once `end` has passed.
fn ready(fd: RawFd, events: i16, end: Option<Instant>) -> Outcome<()> {
    let Some(end) = end else { return Ok(()) };
    let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
    let mut poll = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: one valid pollfd, and a count of one.
    match unsafe { libc::poll(&mut poll, 1, left) } {
        0 => {
            Err("native workspace peer did not respond; verify authorization interactively".into())
        }
        1 => Ok(()),
        _ => Err(std::io::Error::last_os_error().into()),
    }
}

fn send(stream: &mut (impl Write + AsRawFd), data: &Value, end: Option<Instant>) -> Outcome<()> {
    let mut wire = data.to_string();
    if wire.len() > LIMIT {
        return Err("peer packet too large".into());
    }
    wire.push('\n');
    // A pipe that polls writable takes PIPE_BUF bytes without blocking.
    for block in wire.as_bytes().chunks(libc::PIPE_BUF) {
        ready(stream.as_raw_fd(), libc::POLLOUT, end)?;
        stream.write_all(block)?;
    }
    Ok(stream.flush()?)
}

fn receive(stream: &mut BufReader<impl Read + AsRawFd>, end: Option<Instant>) -> Outcome<Value> {
    let mut line = Vec::new();
    while line.last() != Some(&b'\n') {
        if stream.buffer().is_empty() {
            ready(stream.get_ref().as_raw_fd(), libc::POLLIN, end)?;
        }
        let block = stream.fill_buf()?;
        let size = block
            .iter()
            .position(|b| *b == b'\n')
            .map_or(block.len(), |i| i + 1);
        line.extend_from_slice(&block[..size]);
        stream.consume(size);
        if size == 0 || line.len() > LIMIT + 1 {
            return Err("peer stream closed or invalid".into());
        }
    }
    Ok(serde_json::from_slice(&line)?)
}

/// The command that starts this program on the peer. `status` stands in for `tailscale status --json`.
fn ssh_command(
    ssh: &str,
    port: i64,
    destination: &str,
    status: Option<Value>,
) -> Outcome<Vec<String>> {
    if !matches(r"[a-z_][a-z0-9_-]*@[a-zA-Z0-9.-]+", destination) {
        return Err("invalid workspace peer destination".into());
    }
    let options = [
        "-T",
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oConnectTimeout=8",
        "-oServerAliveInterval=15",
        "-oServerAliveCountMax=3",
    ];
    let command = |parts: &[&[&str]]| parts.concat().into_iter().map(str::to_owned).collect();
    if !NATIVE_SSH.contains(&ssh) {
        return Ok(command(&[
            &[ssh],
            &options,
            &["-p", &port.to_string(), destination, REMOTE],
        ]));
    }
    let label = "[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?";
    let (user, host) = destination.split_once('@').unwrap_or_default();
    if port != 22 || user == "root" || !matches(&format!(r"{label}\.{label}\.ts\.net"), host) {
        return Err(
            "native Tailscale SSH needs a non-root user, full MagicDNS name and port 22".into(),
        );
    }
    let status = match status {
        Some(status) => status,
        None => {
            let done = run(
                &[ssh, "status", "--json"],
                Some(b""),
                Some(Duration::from_secs(8)),
            )?;
            if done.timed_out || done.code != 0 {
                return Err("tailscale status failed".into());
            }
            serde_json::from_slice(&done.stdout)?
        }
    };
    let full = format!("{host}.");
    let found: Vec<&Value> = status["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|peers| peers.values())
        .filter(|peer| peer["DNSName"] == host || peer["DNSName"] == full.as_str())
        .collect();
    let usable = |key: &Value| {
        key.as_str()
            .is_some_and(|k| !k.is_empty() && !k.contains(['\r', '\n']))
    };
    let trusted = matches!(found[..], [peer] if peer["Online"] == true
        && !truthy(&peer["Expired"])
        && !truthy(&peer["ShareeNode"])
        && peer["sshHostKeys"].as_array().is_some_and(|keys| keys.iter().any(usable)));
    if !trusted {
        return Err(
            "native Tailscale SSH requires one online peer with advertised SSH host keys".into(),
        );
    }
    // The wrapper wants user@host first and supplies its own UserKnownHostsFile from the
    // coordination plane, so every other trust file, key and user setting is switched off.
    let null = if ssh == WSL_TAILSCALE {
        "NUL"
    } else {
        "/dev/null"
    };
    Ok(command(&[
        &[ssh, "ssh", destination],
        &options,
        &[
            "-F",
            null,
            &format!("-oGlobalKnownHostsFile={null}"),
            "-oIdentitiesOnly=yes",
            "-oIdentityFile=none",
            "-oIdentityAgent=none",
            REMOTE,
        ],
    ]))
}

fn resolve_remote(command: &[String], expected: &str, native: bool) -> Outcome<String> {
    let mut argv: Vec<&str> = command.iter().map(String::as_str).collect();
    argv.extend(["--resolve", expected]);
    let failed = |why: String| match native {
        // The wrapper's own words can hold a private sign-in address.
        true => "native workspace peer authorization or head resolution failed".to_owned(),
        false => format!("workspace peer head resolution failed: {why}"),
    };
    let done =
        run(&argv, Some(b""), Some(Duration::from_secs(20))).map_err(|e| failed(e.to_string()))?;
    if done.timed_out {
        return Err(failed("timed out".into()).into());
    }
    if done.code == NO_HEAD {
        return Err(HeadMissing("the peer has no live workspace head").into());
    }
    if done.code != 0 {
        return Err(failed(format!("status {}", done.code)).into());
    }
    let remote = String::from_utf8_lossy(&done.stdout).trim().to_owned();
    if !named(&remote) || generation_base(&remote) != generation_base(expected) {
        return Err("unexpected peer identity".into());
    }
    Ok(remote)
}

fn connect(command: &[String], native: bool, endpoint: &mut Endpoint) -> Outcome<()> {
    let mut child = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(if native {
            Stdio::null()
        } else {
            Stdio::inherit()
        })
        .spawn()?;
    let (Some(mut to), Some(from)) = (child.stdin.take(), child.stdout.take()) else {
        return Err("no pipe to the workspace peer".into());
    };
    let mut from = BufReader::new(from);
    let mut exchange = || -> Outcome<()> {
        let packet = endpoint.snapshot()?;
        let end = native.then(|| Instant::now() + Duration::from_secs(20));
        send(&mut to, &packet, end)?;
        endpoint.ingest(&receive(&mut from, end)?)
    };
    let error = loop {
        if let Err(error) = exchange() {
            break error;
        }
        std::thread::sleep(Duration::from_secs(5));
    };
    if native {
        let _ = child.kill();
    }
    drop((to, from));
    let _ = child.wait();
    Err(error)
}

fn resolve(expected: &str) -> Outcome<String> {
    let path = relay_directory()?.join("state.json");
    if fs::metadata(&path).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
        return Err(HeadMissing("no agent has registered on this relay yet").into());
    }
    current_head(expected, &read_json(&path)?, now())
}

struct Options {
    ids: Vec<String>,
    connect: String,
    ssh: String,
    port: i64,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut found = Options {
        ids: Vec::new(),
        connect: String::new(),
        ssh: "/usr/bin/ssh".into(),
        port: 22,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            found.ids.push(arg.clone());
            continue;
        }
        let (name, value) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(n, v)| (n, Some(v)));
        if !["--connect", "--ssh", "--port"].contains(&name) {
            return Err(format!("unrecognized arguments: {arg}"));
        }
        let value = value
            .or_else(|| {
                args.next()
                    .map(String::as_str)
                    .filter(|v| !v.starts_with('-'))
            })
            .ok_or_else(|| format!("argument {name}: expected one argument"))?;
        match name {
            "--connect" => found.connect = value.into(),
            "--ssh" => found.ssh = value.into(),
            _ => {
                let bad = |_| format!("argument --port: invalid int value: '{value}'");
                found.port = value.trim().parse().map_err(bad)?;
            }
        }
    }
    match found.ids.len() {
        2 if found
            .ids
            .iter()
            .all(|id| named(id) && id.starts_with("head-")) =>
        {
            Ok(found)
        }
        2 => Err("invalid head ID".into()),
        0 | 1 => Err("the following arguments are required: head, peer".into()),
        _ => Err(format!(
            "unrecognized arguments: {}",
            found.ids[2..].join(" ")
        )),
    }
}

fn exchange(options: Options) -> Outcome<()> {
    let [pinned, peer] = &options.ids[..] else {
        return Err("a head and a peer are required".into());
    };
    if options.connect.is_empty() {
        let head = resolve(pinned)?;
        std::thread::spawn(sample_builds);
        let mut endpoint = Endpoint::new(head, peer.clone())?;
        let mut input = BufReader::new(std::io::stdin());
        loop {
            let packet = receive(&mut input, None)?;
            let mut local = endpoint.snapshot()?;
            endpoint.ingest(&packet)?;
            local["accepted"] = endpoint.accepted.clone().into();
            send(&mut std::io::stdout(), &local, None)?;
        }
    }
    let mut command = ssh_command(&options.ssh, options.port, &options.connect, None)?;
    let native = NATIVE_SSH.contains(&options.ssh.as_str());
    if native {
        // The wrapper looks ssh up on PATH; no other thread runs yet.
        std::env::set_var("PATH", "/usr/bin:/bin");
    }
    std::thread::spawn(sample_builds);
    let cadence = |key: &str| -> Outcome<Duration> {
        let seconds = at(settings()?, "mcp.tmux.workspace.dispatch")
            .and_then(|table| table.get(key)?.as_integer())
            .and_then(|seconds| u64::try_from(seconds).ok())
            .ok_or_else(|| format!("[mcp.tmux.workspace.dispatch].{key} is not a time"))?;
        Ok(Duration::from_secs(seconds))
    };
    let (here, there) = (cadence("head_interval_s")?, cadence("health_interval_s")?);
    let local = || {
        let pause = || std::thread::sleep(here);
        wait_for(
            || resolve(pinned),
            "this machine",
            &mut std::io::stderr(),
            pause,
        )
    };
    local()?;
    let remote = wait_for(
        || resolve_remote(&command, peer, native),
        &options.connect,
        &mut std::io::stderr(),
        || std::thread::sleep(there),
    )?;
    // The local head can rotate while the peer is waited for.
    let head = local()?;
    let mut endpoint = Endpoint::new(head, remote.clone())?;
    command.extend([remote, endpoint.head.clone()]);
    connect(&command, native, &mut endpoint)
}

fn main(args: &[String]) -> i32 {
    // SAFETY: umask has no preconditions.
    unsafe { libc::umask(0o077) };
    let done = match args {
        [flag, id] if flag == "--resolve" => {
            if named(id) && id.starts_with("head-") {
                resolve(id).and_then(|head| Ok(writeln!(std::io::stdout(), "{head}")?))
            } else {
                Err("invalid workspace identity".into())
            }
        }
        _ if args.iter().any(|arg| arg == "-h" || arg == "--help") => {
            println!("{USAGE}\n\nExchange explicitly addressed workspace notes over one authenticated SSH pipe.");
            Ok(())
        }
        _ => match parse(args) {
            Ok(options) => exchange(options),
            Err(why) => {
                eprintln!("{USAGE}\nmios-workspace-peer: error: {why}");
                return 2;
            }
        },
    };
    match done {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios-workspace-peer: {error}");
            let absent = args.first().is_some_and(|arg| arg == "--resolve");
            if absent && error.is::<HeadMissing>() {
                NO_HEAD
            } else {
                1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn native_ssh_takes_only_one_trusted_online_peer() {
        let to = "user@mios-node.tailabcd.ts.net";
        let peer = json!({"DNSName": "mios-node.tailabcd.ts.net.", "Online": true, "sshHostKeys": ["ssh-ed25519 test-only"]});
        let status = json!({"Peer": {"a": peer}});
        let built = ssh_command(TAILSCALE, 22, to, Some(status.clone())).unwrap();
        assert_eq!(
            built.join(" "),
            "/usr/bin/tailscale ssh user@mios-node.tailabcd.ts.net -T -oBatchMode=yes \
             -oStrictHostKeyChecking=yes -oConnectTimeout=8 -oServerAliveInterval=15 \
             -oServerAliveCountMax=3 -F /dev/null -oGlobalKnownHostsFile=/dev/null \
             -oIdentitiesOnly=yes -oIdentityFile=none -oIdentityAgent=none \
             /usr/libexec/mios/mios-workspace-peer"
        );
        let windows = ssh_command(WSL_TAILSCALE, 22, to, Some(status.clone())).unwrap();
        assert_eq!(windows[..3], [WSL_TAILSCALE, "ssh", to]);
        assert_eq!(windows[9..12], ["-F", "NUL", "-oGlobalKnownHostsFile=NUL"]);
        assert!(!windows.iter().any(|part| part.contains("/dev/null")));
        for (port, to) in [
            (8100, to),
            (22, "root@mios-node.tailabcd.ts.net"),
            (22, "user@mios-node"),
            (22, "user@mios-node.tailabcd.ts.net.evil"),
            (
                22,
                "user@mios-node.tailabcd.ts.net -oStrictHostKeyChecking=no",
            ),
        ] {
            assert!(ssh_command(TAILSCALE, port, to, Some(status.clone())).is_err());
        }
        let mut bad = vec![json!({}), json!({"Peer": {"a": peer, "b": peer}})];
        for (key, value) in [
            ("Online", json!(false)),
            ("sshHostKeys", json!([])),
            ("sshHostKeys", json!("malformed")),
            ("sshHostKeys", json!(["a\nb"])),
            ("ShareeNode", json!(true)),
            ("Expired", json!(true)),
            ("DNSName", json!("other.tailabcd.ts.net.")),
        ] {
            let mut status = status.clone();
            status["Peer"]["a"][key] = value;
            bad.push(status);
        }
        for status in bad {
            assert!(ssh_command(TAILSCALE, 22, to, Some(status)).is_err());
        }
        let plain = ssh_command("/usr/bin/ssh", 8100, "user@node", None).unwrap();
        assert_eq!(plain[..3], ["/usr/bin/ssh", "-T", "-oBatchMode=yes"]);
        assert_eq!(plain[7..], ["-p", "8100", "user@node", REMOTE]);
    }

    #[test]
    fn only_addressed_notes_from_members_cross() {
        let local = members(json!({"wa": "task", "h": "head"}));
        let route = json!({"since": 40, "sent": {"old": 41}});
        let held = members(json!({"wb": "head"}));
        let cross_to = |targets: &_, from: &str, to: &str, text: &str, id: &str| {
            let m =
                json!({"from": from, "to": to, "message": text, "created": 42, "message_id": id});
            outbound(&m, &local, "h", "gateway", &route, targets)
        };
        let cross =
            |from: &str, to: &str, text: &str, id: &str| cross_to(&held, from, to, text, id);
        assert!(cross("wa", "h", "ordinary report", "m1").is_none());
        assert!(cross("stranger", "h", "@peer wb x", "m1").is_none());
        assert!(cross("wa", "gateway", "@peer wb x", "m1").is_none());
        assert!(cross("wa", "h", "@peer wb x", "old").is_none());
        let long = format!("@peer wb {}", "x".repeat(4097));
        assert!(cross("wa", "h", &long, "m1").is_none());
        assert!(cross("h", "gateway", "@peer wb x", "m1").is_some());
        // A second peer's link reads the same inbox and must leave this note alone.
        let others = members(json!({"elsewhere": "head"}));
        assert!(cross_to(&others, "wa", "h", "@peer wb x", "m1").is_none());
        assert!(cross_to(&Map::new(), "wa", "h", "@peer wb x", "m1").is_none());
        let note = cross("wa", "h", "@peer wb hello é", "m1").unwrap();
        let (remote, here) = (json!({"wa": "task"}), members(json!({"wb": "head"})));
        assert!(delivery(&note, &json!({}), &here).is_none());
        assert!(delivery(&note, &remote, &Map::new()).is_none());
        // The id the Python endpoint gave this note; a resend must keep it.
        assert_eq!(
            delivery(&note, &remote, &here).unwrap(),
            json!({
                "to": "wb", "message_id": "peer-3a9ce56be52e1e5adf19839c817e3a898aae4ac8",
                "message": "Peer data only from wa (no assignment authority): hello é",
            })
        );
    }

    #[test]
    fn rotation_and_roster_need_a_live_process() {
        let pid = std::process::id();
        let row = json!({"expires": 40, "runtime_pid": pid, "runtime_start": started(pid.into())});
        let (one, two) = ("head-node-11111111", "head-node-22222222");
        let mut state = json!({"agents": {one: row, "head-other-33333333": row, "w": row}});
        assert_eq!(current_head("head-node-00000000", &state, 30).unwrap(), one);
        assert!(current_head(one, &state, 100).is_err());

        state["agents"]["w"]["parent_agent_id"] = one.into();
        let launch = json!({"worker_id": "w", "head_id": one, "mcp_verified": true,
            "state": "cli_started", "task_id": "T1", "headless_status": "odd"});
        let launches = [launch];
        let held = roster(&state, one, &launches, 30).unwrap();
        assert_eq!(held, members(json!({one: "head", "w": "T1"})));
        assert_eq!(public_turns(&held, &launches), json!({"w": "unknown"}));
        state["agents"]["w"]["paused"] = true.into();
        assert_eq!(roster(&state, one, &launches, 30).unwrap().len(), 1);

        state["agents"][two] = row;
        assert!(current_head("head-node-00000000", &state, 30).is_err());
        assert_eq!(current_head(one, &state, 30).unwrap(), one);
        state["agents"][one]["runtime_start"] = 1.into();
        assert_eq!(current_head(one, &state, 30).unwrap(), two);
    }

    #[test]
    fn the_peer_identity_stays_in_the_head_family_and_errors_stay_private() {
        let ask = |script: &str, native| {
            let command = ["sh", "-c", script].map(String::from);
            resolve_remote(&command, "head-test-01234567", native).map_err(|e| e.to_string())
        };
        assert_eq!(
            ask("echo head-test-12345678", true).unwrap(),
            "head-test-12345678"
        );
        assert_eq!(
            ask("echo head-other-12345678", true).unwrap_err(),
            "unexpected peer identity"
        );
        assert_eq!(
            ask("echo private >&2; exit 255", true).unwrap_err(),
            "native workspace peer authorization or head resolution failed"
        );
    }

    #[test]
    fn only_the_no_head_exit_code_means_the_peer_has_no_head() {
        for (code, native) in [(75, true), (75, false), (1, true), (1, false), (255, false)] {
            let command = ["sh", "-c", &format!("exit {code}")].map(String::from);
            let error = resolve_remote(&command, "head-test-01234567", native).unwrap_err();
            assert_eq!(
                error.is::<HeadMissing>(),
                code == NO_HEAD,
                "{code} {native}"
            );
        }
    }

    #[test]
    fn a_missing_head_is_waited_for_and_reported_once() {
        let (asked, mut waits, mut log) = (std::cell::Cell::new(0), 0, Vec::new());
        let find = || {
            asked.set(asked.get() + 1);
            match asked.get() {
                1 | 2 => Err(HeadMissing("none").into()),
                _ => Ok("head-node-11111111".to_owned()),
            }
        };
        let found = wait_for(find, "node", &mut log, || waits += 1).unwrap();
        assert_eq!((found.as_str(), waits), ("head-node-11111111", 2));
        assert_eq!(log, b"waiting for a workspace head on node: none\n");
        // Anything other than a missing head still fails at once.
        let broken = wait_for(|| Err("x".into()), "node", &mut log, || waits += 1);
        assert!(broken.is_err());
        assert_eq!(waits, 2);
    }

    #[test]
    fn packets_are_bounded_and_a_silent_peer_times_out() {
        let (from, mut to) = std::io::pipe().unwrap();
        let mut from = BufReader::new(from);
        let soon = || Some(Instant::now() + Duration::from_millis(50));
        send(&mut to, &json!({"a": "é"}), soon()).unwrap();
        assert_eq!(receive(&mut from, soon()).unwrap(), json!({"a": "é"}));
        assert!(send(&mut to, &json!("x".repeat(LIMIT)), None).is_err());
        let late = |error: Box<dyn std::error::Error + Send + Sync>| {
            error
                .to_string()
                .starts_with("native workspace peer did not respond")
        };
        assert!(late(receive(&mut from, soon()).unwrap_err()));
        // More than a pipe holds, with nobody reading.
        assert!(late(
            send(&mut to, &json!("x".repeat(LIMIT / 2)), soon()).unwrap_err()
        ));
        let (from, mut to) = std::io::pipe().unwrap();
        to.write_all(b"{\"cut\":").unwrap();
        drop(to);
        assert!(receive(&mut BufReader::new(from), None).is_err());
    }

    #[test]
    fn the_lease_is_private_and_kept() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("lease");
        let token = lease(&key).unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(fs::metadata(&key).unwrap().mode() & 0o777, 0o600);
        assert_eq!(lease(&key).unwrap(), token);
        symlink(&key, dir.path().join("link")).unwrap();
        assert!(lease(&dir.path().join("link")).is_err());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(lease(&key).is_err());
    }

    #[test]
    fn only_the_paired_workspace_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let mut endpoint = Endpoint {
            head: "head-a-11111111".into(),
            peer: "head-b-22222222".into(),
            root: dir.path().into(),
            address: "peer-x".into(),
            token: String::new(),
            route: json!({"since": 0, "sent": {}}),
            renewed: Instant::now(),
            accepted: Vec::new(),
            targets: Map::new(),
            targets_until: Instant::now(),
            members: members(json!({"head-a-11111111": "head"})),
            notes: Vec::new(),
            turns: json!({}),
        };
        let (a, b, c) = ("head-a-11111111", "head-b-22222222", "head-c-33333333");
        let packet = |head: &str, peer: &str, role: &str| json!({"head": head, "peer": peer, "members": {b: role}, "notes": [], "accepted": []});
        assert!(endpoint.ingest(&packet(c, a, "head")).is_err());
        assert!(endpoint.ingest(&packet(b, c, "head")).is_err());
        endpoint.ingest(&packet(b, a, "task")).unwrap();
        let record = dir.path().join("peer-x-members.json");
        assert!(!record.exists());
        endpoint.ingest(&packet(b, a, "head")).unwrap();
        assert_eq!(read_json(&record).unwrap()["members"], json!({b: "head"}));
        assert_eq!(endpoint.targets, members(json!({b: "head"})));
        assert!(endpoint.targets_until > Instant::now());
        assert!(endpoint.ingest(&packet(c, a, "head")).is_err());
        assert!(endpoint.targets.is_empty());
        assert_eq!(fs::metadata(&record).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn only_build_milestones_are_reported() {
        for (line, expected) in [
            ("[PASS] 3/12 lint: ok", Some("PASS  3/12 stages")),
            (
                "[57-mios-sys-build] Attempt 1/3: Building localhost/mios-zcode",
                Some("Attempt 1/3  mios-zcode"),
            ),
            ("[1/2] STEP 3/9: RUN x", Some("Image 1/2  step 3/9  RUN")),
            (
                "Progress: resolved 1, reused 2, downloaded 3, added 4",
                Some("Packages 1 resolved 2 reused 3 downloaded 4 added"),
            ),
            (
                "RuntimeError: Agent installer did not produce executable /a/b/tool-x",
                Some("ERROR  missing executable tool-x"),
            ),
            ("VERIFIED-LOCAL-IMAGE x", None),
        ] {
            assert_eq!(event(line).as_deref(), expected);
        }
        assert_eq!(EVENTS.len(), 13);
    }
}
