// AI-hint: Exchanges explicitly addressed workspace notes and the member roster with one peer machine over an SSH pipe.
// AI-related: usr/lib/systemd/user/mios-workspace-peer.service, usr/share/mios/mios.toml [mcp.agents], tools/native/mios-agent-relay/src/main.rs, usr/lib/mios/mios_mcp_federation.py
use crate::support::{at, config, run, Finished, Outcome};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{BufRead, BufReader, Read, Write},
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
const NATIVE_SSH: [&str; 2] = [TAILSCALE, WSL_TAILSCALE];
/// EX_TEMPFAIL: --resolve found no workspace head yet, which is not a failure.
const NO_HEAD: i32 = 75;
const UNEXPECTED: &str = "unexpected peer identity";
const REMOTE: &str = "/usr/libexec/mios/mios-workspace-peer";
const USAGE: &str =
    "usage: mios-workspace-peer [-h] [--connect CONNECT] [--ssh SSH] [--port PORT] head peer";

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
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(fs::File::open(path.parent().unwrap_or(Path::new(".")))?.sync_all()?)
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

/// No single live workspace head to exchange mail for; one may open later.
#[derive(Debug)]
struct HeadMissing {
    text: String,
    /// The word the status record gives for it.
    reason: &'static str,
}

fn missing(text: impl Into<String>, reason: &'static str) -> Box<HeadMissing> {
    let text = text.into();
    Box::new(HeadMissing { text, reason })
}

impl std::fmt::Display for HeadMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for HeadMissing {}

/// `find()` once a workspace head exists. Its absence is normal: it is printed once, and `waiting`
/// gets the reason on every round.
fn wait_for<T>(
    mut find: impl FnMut() -> Outcome<T>,
    place: &str,
    pause: Duration,
    mut waiting: impl FnMut(&'static str) -> Outcome<()>,
) -> Outcome<T> {
    let mut reported = false;
    loop {
        let found = find();
        let Some(absent) = found
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<HeadMissing>())
        else {
            return found;
        };
        waiting(absent.reason)?;
        if !reported {
            eprintln!("waiting for a workspace head on {place}: {absent}");
            reported = true;
        }
        std::thread::sleep(pause);
    }
}

/// Follow head rotation only within the pinned workspace, to its one live process.
fn current_head(expected: &str, state: &Value, now: u64) -> Outcome<String> {
    let agents = state["agents"]
        .as_object()
        .ok_or("relay state has no agents")?;
    let base = generation_base(expected);
    let (choices, others): (Vec<&String>, Vec<&String>) = agents
        .iter()
        .filter(|(who, row)| named(who) && !truthy(&row["parent_agent_id"]) && live(row, now))
        .map(|(who, _)| who)
        .partition(|who| generation_base(who) == base);
    match choices[..] {
        _ if choices.iter().any(|who| *who == expected) => Ok(expected.into()),
        [one] => Ok(one.clone()),
        [] => {
            let others = others.iter().filter(|who| who.starts_with("head-"));
            let others: BTreeSet<&str> = others.map(|who| generation_base(who)).collect();
            if others.is_empty() {
                return Err(missing(
                    "workspace head missing or ambiguous",
                    "local_head_missing",
                ));
            }
            let others = others.into_iter().collect::<Vec<_>>().join(", ");
            let text = format!(
                "configured head family {base} does not match live local head family {others}"
            );
            Err(missing(text, "local_head_family_mismatch"))
        }
        _ => Err(missing("workspace head ambiguous", "local_head_ambiguous")),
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

/// The `@peer TARGET TEXT` note in a relay message, when a member addressed it to the link.
fn outbound(
    m: &Value,
    local: &Map<String, Value>,
    head: &str,
    address: &str,
    route: &Value,
    targets: &[String],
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
    (named(target) && targets.iter().any(|known| known == target) && deliverable(body))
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
    members: Map<String, Value>,
    /// The peer's members, and when it last named them.
    targets: Vec<String>,
    targets_from: Instant,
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
            members: Map::new(),
            notes: Vec::new(),
            targets: Vec::new(),
            targets_from: Instant::now(),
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
        // Worker notes all go to the local head, whose inbox every transport reads: keep only
        // those for the members this peer named within the last 20 seconds.
        let known = self.targets_from.elapsed() < Duration::from_secs(20);
        let targets = if known { &self.targets[..] } else { &[] };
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
                    targets,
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

    /// Takes the peer's round. False: one of the two has no live head now.
    fn ingest(&mut self, packet: &Value) -> Outcome<bool> {
        self.targets.clear();
        if packet["head"] != self.peer.as_str() || packet["peer"] != self.head.as_str() {
            return Err("unexpected workspace generation".into());
        }
        self.accepted.clear();
        let remote = &packet["members"];
        let peers = remote.as_object().ok_or("peer packet has no members")?;
        if self.members.is_empty() || remote[&self.peer] != "head" {
            return Ok(false);
        }
        self.targets = peers.keys().cloned().collect();
        self.targets_from = Instant::now();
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
            return Ok(true);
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
        self.save("route", &self.route)?;
        Ok(true)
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

fn check_target(ssh: &str, port: i64, destination: &str) -> Outcome<()> {
    if !ssh.starts_with('/') {
        return Err("workspace peer SSH client must be an absolute path".into());
    }
    if !(1..=65535).contains(&port) {
        return Err("invalid workspace peer SSH port".into());
    }
    if !matches(r"[a-z_][a-z0-9_-]*@[a-zA-Z0-9.-]+", destination) {
        return Err("invalid workspace peer destination".into());
    }
    let label = "[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?";
    let (user, host) = destination.split_once('@').unwrap_or_default();
    let full = || matches(&format!(r"{label}\.{label}\.ts\.net"), host);
    if NATIVE_SSH.contains(&ssh) && (port != 22 || user == "root" || !full()) {
        return Err(
            "native Tailscale SSH needs a non-root user, full MagicDNS name and port 22".into(),
        );
    }
    Ok(())
}

/// The command that starts this program on the peer. `status` stands in for `tailscale status --json`.
fn ssh_command(
    ssh: &str,
    port: i64,
    destination: &str,
    status: Option<Value>,
) -> Outcome<Vec<String>> {
    check_target(ssh, port, destination)?;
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
    let (_, host) = destination.split_once('@').unwrap_or_default();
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
        return Err(missing(
            "the peer has no live workspace head",
            "peer_head_missing",
        ));
    }
    if done.code != 0 {
        return Err(failed(format!("status {}", done.code)).into());
    }
    let remote = String::from_utf8_lossy(&done.stdout).trim().to_owned();
    if !named(&remote) || generation_base(&remote) != generation_base(expected) {
        return Err(UNEXPECTED.into());
    }
    Ok(remote)
}

/// Where a link stands, for the machine's own agent list. It never holds a login name or an error text.
struct Status<'a> {
    directory: &'a Path,
    options: &'a Options,
}

impl Status<'_> {
    fn native(&self) -> bool {
        NATIVE_SSH.contains(&self.options.ssh.as_str())
    }

    fn write(&self, state: &str, reason: &str, local: &str, peer: &str) -> Outcome<()> {
        if !self.directory.exists() {
            return Ok(());
        }
        let family = generation_base(peer);
        let gateway = format!("peer-status-{}", &digest(family)[..16]);
        let host = self.options.connect.split_once('@').map_or("", |to| to.1);
        let record = json!({
            "schema": "mios.workspace.peer_status.v1",
            "gateway": gateway, "state": state, "reason": reason, "sampled": now(),
            "local_family": generation_base(local), "local_head": local,
            "peer_family": family, "peer_head": peer,
            "transport": if self.native() { "tailscale-ssh" } else { "openssh" },
            "destination_host": if host.len() <= 128 { host } else { "" },
            "port": self.options.port, "local_host": hostname(),
        });
        write_private(&self.directory.join(format!("{gateway}.json")), &record)
    }

    /// Records why the link failed. The failure itself is what the caller reports.
    fn failed(&self, error: &(dyn std::error::Error + 'static), local: &str, peer: &str) {
        let (state, reason) = match (error.downcast_ref::<HeadMissing>(), error.to_string()) {
            (Some(absent), _) => ("waiting_local_head", absent.reason),
            (_, text) if text.contains("rotated") => ("reconnecting", "workspace_rotated"),
            (_, text) if text == UNEXPECTED => ("transport_error", "peer_identity_mismatch"),
            _ if self.native() => ("transport_error", "native_ssh_unverified"),
            _ => ("transport_error", "ssh_auth_or_connect_failed"),
        };
        if let Err(error) = self.write(state, reason, local, peer) {
            eprintln!("workspace peer status not written: {error}");
        }
    }
}

fn connect(command: &[String], status: &Status, endpoint: &mut Endpoint) -> Outcome<()> {
    let native = status.native();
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
        let (state, reason) = match endpoint.ingest(&receive(&mut from, end)?)? {
            true => ("ready", "connected"),
            false => ("waiting_peer_head", "peer_head_missing"),
        };
        status.write(state, reason, &endpoint.head, &endpoint.peer)
    };
    let error = loop {
        if let Err(error) = exchange() {
            break error;
        }
        std::thread::sleep(Duration::from_secs(5));
    };
    status.failed(&*error, &endpoint.head, &endpoint.peer);
    if native {
        let _ = child.kill();
    }
    drop((to, from));
    let _ = child.wait();
    Err(error)
}

fn resolve(expected: &str, directory: &Path) -> Outcome<String> {
    let state = directory.join("state.json");
    if !state.try_exists()? {
        return Err(missing(
            "no agent has registered on this relay yet",
            "local_head_missing",
        ));
    }
    current_head(expected, &read_json(&state)?, now())
}

fn cadence(key: &str) -> Outcome<Duration> {
    let path = format!("mcp.tmux.workspace.dispatch.{key}");
    let seconds =
        at(settings()?, &path).and_then(|v| v.as_float().or(v.as_integer().map(|n| n as f64)));
    seconds
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .ok_or_else(|| {
            format!("[mcp.tmux.workspace.dispatch].{key} is not a number of seconds").into()
        })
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
    let (pinned, peer) = (&options.ids[0], &options.ids[1]);
    let directory = relay_directory()?;
    if options.connect.is_empty() {
        std::thread::spawn(sample_builds);
        let mut endpoint = Endpoint::new(resolve(pinned, &directory)?, peer.clone())?;
        let mut input = BufReader::new(std::io::stdin());
        loop {
            let packet = receive(&mut input, None)?;
            let mut local = endpoint.snapshot()?;
            endpoint.ingest(&packet)?;
            local["accepted"] = endpoint.accepted.clone().into();
            send(&mut std::io::stdout(), &local, None)?;
        }
    }
    check_target(&options.ssh, options.port, &options.connect)?;
    let status = Status {
        directory: &directory,
        options: &options,
    };
    if status.native() {
        // The wrapper looks ssh up on PATH; no other thread runs yet.
        std::env::set_var("PATH", "/usr/bin:/bin");
    }
    std::thread::spawn(sample_builds);
    let here = |peer: &str| {
        wait_for(
            || resolve(pinned, &directory),
            "this machine",
            cadence("head_interval_s")?,
            |reason| status.write("waiting_local_head", reason, pinned, peer),
        )
    };
    let local = here(peer)?;
    // The peer is looked up only now: the wait for a local head can take hours.
    let mut command = ssh_command(&options.ssh, options.port, &options.connect, None)
        .inspect_err(|error| status.failed(&**error, &local, peer))?;
    let remote = wait_for(
        || resolve_remote(&command, peer, status.native()),
        &options.connect,
        cadence("health_interval_s")?,
        |reason| status.write("waiting_peer_head", reason, &local, peer),
    )
    .inspect_err(|error| status.failed(&**error, &local, peer))?;
    // The local head can rotate while the peer is waited for.
    let mut endpoint = Endpoint::new(here(&remote)?, remote.clone())?;
    command.extend([remote, endpoint.head.clone()]);
    connect(&command, &status, &mut endpoint)
}

fn main(args: &[String]) -> i32 {
    // SAFETY: umask has no preconditions.
    unsafe { libc::umask(0o077) };
    let done = match args {
        [flag, id] if flag == "--resolve" => {
            if named(id) && id.starts_with("head-") {
                match relay_directory().and_then(|directory| resolve(id, &directory)) {
                    Err(missing) if missing.is::<HeadMissing>() => {
                        eprintln!("{missing}");
                        return NO_HEAD;
                    }
                    found => found.and_then(|head| Ok(writeln!(std::io::stdout(), "{head}")?)),
                }
            } else {
                Err("invalid workspace identity".into())
            }
        }
        _ if args.iter().any(|arg| arg == "-h" || arg == "--help") => {
            println!(
                "{USAGE}\n\nExchange explicitly addressed workspace notes over one authenticated SSH pipe."
            );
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
            1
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
    fn a_link_trusts_one_peer_and_shares_only_what_is_allowed() {
        let to = "user@mios-node.tailabcd.ts.net";
        let peer = json!({"DNSName": "mios-node.tailabcd.ts.net.", "Online": true, "sshHostKeys": ["ssh-ed25519 test-only"]});
        let good = json!({"Peer": {"a": peer}});
        let built = ssh_command(TAILSCALE, 22, to, Some(good.clone())).unwrap();
        assert_eq!(
            built.join(" "),
            "/usr/bin/tailscale ssh user@mios-node.tailabcd.ts.net -T -oBatchMode=yes \
             -oStrictHostKeyChecking=yes -oConnectTimeout=8 -oServerAliveInterval=15 \
             -oServerAliveCountMax=3 -F /dev/null -oGlobalKnownHostsFile=/dev/null \
             -oIdentitiesOnly=yes -oIdentityFile=none -oIdentityAgent=none \
             /usr/libexec/mios/mios-workspace-peer"
        );
        let windows = ssh_command(WSL_TAILSCALE, 22, to, Some(good.clone())).unwrap();
        assert_eq!(windows[..3], [WSL_TAILSCALE, "ssh", to]);
        assert_eq!(windows[9..12], ["-F", "NUL", "-oGlobalKnownHostsFile=NUL"]);
        let plain = ssh_command("/usr/bin/ssh", 8100, "user@node", None).unwrap();
        assert_eq!(plain[..3], ["/usr/bin/ssh", "-T", "-oBatchMode=yes"]);
        assert_eq!(plain[7..], ["-p", "8100", "user@node", REMOTE]);
        let refused = |port, to: &str, status: Value| {
            let built = ssh_command(TAILSCALE, port, to, Some(status.clone()));
            assert!(built.is_err(), "{to}:{port} {status}");
        };
        for (port, to) in [
            (8100, to),
            (22, "root@mios-node.tailabcd.ts.net"),
            (22, "user@mios-node"),
            (22, "user@mios-node.tailabcd.ts.net.evil"),
            (22, &format!("{to} -oStrictHostKeyChecking=no")[..]),
        ] {
            refused(port, to, good.clone());
        }
        for (ssh, port, to, taken) in [
            ("/usr/bin/ssh", 22, "user@100.118.113.43", true),
            ("ssh", 22, "user@100.118.113.43", false),
            ("/usr/bin/ssh", 0, "user@100.118.113.43", false),
            ("/usr/bin/ssh", 70000, "user@100.118.113.43", false),
            ("/usr/bin/ssh", 22, "user@bad host", false),
        ] {
            assert_eq!(
                check_target(ssh, port, to).is_ok(),
                taken,
                "{ssh} {to}:{port}"
            );
        }
        refused(22, to, json!({}));
        refused(22, to, json!({"Peer": {"a": peer, "b": peer}}));
        for (key, value) in [
            ("Online", json!(false)),
            ("sshHostKeys", json!([])),
            ("sshHostKeys", json!(["a\nb"])),
            ("ShareeNode", json!(true)),
            ("Expired", json!(true)),
            ("DNSName", json!("other.tailabcd.ts.net.")),
        ] {
            let mut status = good.clone();
            status["Peer"]["a"][key] = value;
            refused(22, to, status);
        }

        let local = members(json!({"wa": "task", "h": "head"}));
        let route = json!({"since": 40, "sent": {"old": 41}});
        let cross = |from: &str, to: &str, text: &str, id: &str| {
            let m =
                json!({"from": from, "to": to, "message": text, "created": 42, "message_id": id});
            outbound(&m, &local, "h", "gateway", &route, &["wb".into()])
        };
        let long = format!("@peer wb {}", "x".repeat(4097));
        for (label, from, to, text, id, crosses) in [
            ("not addressed", "wa", "h", "ordinary report", "m1", false),
            ("not a member", "stranger", "h", "@peer wb x", "m1", false),
            ("past the head", "wa", "gateway", "@peer wb x", "m1", false),
            ("already sent", "wa", "h", "@peer wb x", "old", false),
            ("too long", "wa", "h", &long[..], "m1", false),
            ("target", "wa", "h", "@peer elsewhere x", "m1", false),
            ("from the head", "h", "gateway", "@peer wb x", "m1", true),
        ] {
            assert_eq!(cross(from, to, text, id).is_some(), crosses, "{label}");
        }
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
            assert_eq!(event(line).as_deref(), expected, "{line}");
        }
        assert_eq!(EVENTS.len(), 13);

        let pid = std::process::id();
        let row = json!({"expires": 40, "runtime_pid": pid, "runtime_start": started(pid.into())});
        let gone = "head-node-00000000";
        let (one, two) = ("head-node-11111111", "head-node-22222222");
        let mut state = json!({"agents": {one: row, "head-other-33333333": row, "w": row}});
        let head = |pinned: &str, state: &Value, now| current_head(pinned, state, now).ok();
        assert_eq!(head(gone, &state, 30).as_deref(), Some(one));
        assert_eq!(head(one, &state, 100), None);
        let why = |pinned: &str, state: &Value| {
            let error = current_head(pinned, state, 30).unwrap_err();
            let absent = error.downcast_ref::<HeadMissing>().unwrap();
            (absent.reason, absent.text.clone())
        };
        let (reason, text) = why("head-far-00000000", &state);
        assert_eq!(reason, "local_head_family_mismatch");
        assert!(
            text.ends_with("head-far does not match live local head family head-node, head-other")
        );
        assert_eq!(why(gone, &json!({"agents": {}})).0, "local_head_missing");

        state["agents"]["w"]["parent_agent_id"] = one.into();
        let launches = [
            json!({"worker_id": "w", "head_id": one, "mcp_verified": true,
            "state": "cli_started", "task_id": "T1", "headless_status": "odd"}),
        ];
        let held = roster(&state, one, &launches, 30).unwrap();
        assert_eq!(held, members(json!({one: "head", "w": "T1"})));
        assert_eq!(public_turns(&held, &launches), json!({"w": "unknown"}));
        state["agents"]["w"]["paused"] = true.into();
        assert_eq!(roster(&state, one, &launches, 30).unwrap().len(), 1);

        state["agents"][two] = row;
        assert_eq!(why(gone, &state).0, "local_head_ambiguous");
        assert_eq!(head(one, &state, 30).as_deref(), Some(one));
        state["agents"][one]["runtime_start"] = 1.into();
        assert_eq!(head(one, &state, 30).as_deref(), Some(two));
    }

    #[test]
    fn a_link_finds_its_heads_and_keeps_private_records() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (a, b, c) = ("head-a-11111111", "head-b-22222222", "head-c-33333333");
        let none = "the peer has no live workspace head";
        let hidden = "native workspace peer authorization or head resolution failed";
        // Status 75 alone means the peer has no head yet; any other failure must end the wait.
        for (script, native, expected, no_head) in [
            ("echo head-b-12345678", true, Ok("head-b-12345678"), false),
            (
                "echo head-other-12345678",
                true,
                Err("unexpected peer identity"),
                false,
            ),
            ("exit 75", true, Err(none), true),
            ("exit 75", false, Err(none), true),
            ("exit 1", true, Err(hidden), false),
            (
                "exit 1",
                false,
                Err("workspace peer head resolution failed: status 1"),
                false,
            ),
            ("echo private >&2; exit 255", true, Err(hidden), false),
            (
                "exit 255",
                false,
                Err("workspace peer head resolution failed: status 255"),
                false,
            ),
        ] {
            let command = ["sh", "-c", script].map(String::from);
            let found = resolve_remote(&command, b, native);
            let missing = matches!(&found, Err(error) if error.is::<HeadMissing>());
            assert_eq!(missing, no_head, "{script} native={native}");
            let found = found.map_err(|e| e.to_string());
            let expected = expected.map(String::from).map_err(String::from);
            assert_eq!(found, expected, "{script} native={native}");
        }

        let absent = || resolve(a, root).unwrap_err().is::<HeadMissing>();
        assert!(absent(), "no relay state yet");
        fs::write(root.join("state.json"), "{").unwrap();
        assert!(!absent(), "broken relay state");
        let mut answers = [None, None, Some("head")].into_iter();
        let find = || {
            let answer = answers.next().unwrap();
            answer.ok_or_else(|| missing("none", "local_head_ambiguous") as _)
        };
        // Every round that waits is recorded, privately and without the login name.
        let options = |port: &str, to: &str| {
            let words = [a, b, "--port", port, "--connect", to].map(String::from);
            parse(&words).unwrap()
        };
        let options = options("8100", "user@100.118.113.43");
        let status = Status {
            directory: root,
            options: &options,
        };
        let records = || {
            let names = fs::read_dir(root).unwrap().map(|file| file.unwrap().path());
            let mut found = names.filter(|path| path.to_string_lossy().contains("/peer-status-"));
            let path = found.next().unwrap();
            assert!(found.next().is_none());
            path
        };
        let mut rounds = 0;
        let found = wait_for(find, "here", Duration::ZERO, |reason| {
            rounds += 1;
            status.write("waiting_local_head", reason, a, b)
        });
        assert_eq!((found.unwrap(), rounds), ("head", 2));
        let file = records();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        assert!(!fs::read_to_string(&file).unwrap().contains("user@"));
        let mut record = read_json(&file).unwrap();
        for key in ["sampled", "local_host"] {
            assert!(!record[key].take().is_null());
        }
        let name = format!("peer-status-{}", &digest("head-b")[..16]);
        assert_eq!(file.file_stem().unwrap(), &*name);
        assert_eq!(
            record,
            json!({
                "schema": "mios.workspace.peer_status.v1", "gateway": name, "state": "waiting_local_head",
                "reason": "local_head_ambiguous", "local_family": "head-a", "local_head": a,
                "peer_family": "head-b", "peer_head": b, "transport": "openssh",
                "destination_host": "100.118.113.43", "port": 8100, "sampled": null, "local_host": null,
            })
        );
        let native = Options {
            ssh: TAILSCALE.into(),
            ..parse(&[a, b].map(String::from)).unwrap()
        };
        for (options, error, state, reason) in [
            (
                &options,
                "workspace rotated; reconnect".into(),
                "reconnecting",
                "workspace_rotated",
            ),
            (
                &options,
                UNEXPECTED.into(),
                "transport_error",
                "peer_identity_mismatch",
            ),
            (
                &options,
                "x".into(),
                "transport_error",
                "ssh_auth_or_connect_failed",
            ),
            (
                &native,
                "x".into(),
                "transport_error",
                "native_ssh_unverified",
            ),
            (
                &native,
                missing("x", "local_head_missing") as Box<dyn std::error::Error + Send + Sync>,
                "waiting_local_head",
                "local_head_missing",
            ),
        ] {
            Status {
                directory: root,
                options,
            }
            .failed(&*error, a, b);
            let record = read_json(&file).unwrap();
            assert_eq!([&record["state"], &record["reason"]], [state, reason]);
        }
        fs::remove_file(file).unwrap();
        let nowhere = Status {
            directory: &root.join("none"),
            options: &options,
        };
        nowhere.write("ready", "connected", a, b).unwrap();
        let broken = wait_for(
            || Err::<(), _>("broken".into()),
            "here",
            Duration::ZERO,
            |_| Ok(()),
        );
        assert_eq!(broken.unwrap_err().to_string(), "broken");

        let (from, mut to) = std::io::pipe().unwrap();
        let mut from = BufReader::new(from);
        let soon = || Some(Instant::now() + Duration::from_millis(50));
        send(&mut to, &json!({"a": "é"}), soon()).unwrap();
        assert_eq!(receive(&mut from, soon()).unwrap(), json!({"a": "é"}));
        assert!(send(&mut to, &json!("x".repeat(LIMIT)), None).is_err());
        for late in [
            receive(&mut from, soon()).unwrap_err(),
            // More than a pipe holds, with nobody reading.
            send(&mut to, &json!("x".repeat(LIMIT / 2)), soon()).unwrap_err(),
        ] {
            let late = late.to_string();
            assert!(
                late.starts_with("native workspace peer did not respond"),
                "{late}"
            );
        }
        let (from, mut to) = std::io::pipe().unwrap();
        to.write_all(b"{\"cut\":").unwrap();
        drop(to);
        assert!(receive(&mut BufReader::new(from), None).is_err());

        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        let (key, link) = (root.join("lease"), root.join("link"));
        let token = lease(&key).unwrap();
        assert_eq!((token.len(), mode(&key)), (64, 0o600));
        assert_eq!(lease(&key).unwrap(), token);
        symlink(&key, &link).unwrap();
        assert!(lease(&link).is_err());
        fs::set_permissions(&key, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(lease(&key).is_err());

        let mut endpoint = Endpoint {
            head: a.into(),
            peer: b.into(),
            root: root.into(),
            address: "peer-x".into(),
            token: String::new(),
            route: json!({"since": 0, "sent": {}}),
            renewed: Instant::now(),
            accepted: Vec::new(),
            members: members(json!({a: "head"})),
            notes: Vec::new(),
            targets: vec!["old".into()],
            targets_from: Instant::now(),
            turns: json!({}),
        };
        let packet = |head: &str, peer: &str, role: &str| json!({"head": head, "peer": peer, "members": {b: role}, "notes": [], "accepted": []});
        assert!(endpoint.ingest(&packet(c, a, "head")).is_err());
        assert!(endpoint.ingest(&packet(b, c, "head")).is_err());
        let mut odd = packet(b, a, "head");
        odd["members"] = json!([b]);
        assert!(endpoint.ingest(&odd).is_err());
        assert!(!endpoint.ingest(&packet(b, a, "task")).unwrap());
        let record = root.join("peer-x-members.json");
        assert!(!record.exists() && endpoint.targets.is_empty());
        assert!(endpoint.ingest(&packet(b, a, "head")).unwrap());
        assert_eq!(read_json(&record).unwrap()["members"], json!({b: "head"}));
        assert_eq!(endpoint.targets, [b]);
        assert_eq!(mode(&record), 0o600);

        // A round offers only this peer's notes, and only while the peer still names its members.
        let pid = std::process::id();
        let state = json!({
            "agents": {a: {"expires": now() + 60, "runtime_pid": pid, "runtime_start": started(pid.into())}},
            "messages": [
                {"from": a, "to": "peer-x", "message": format!("@peer {b} hi"), "created": 1, "message_id": "m1"},
                {"from": a, "to": "peer-x", "message": "@peer other hi", "created": 1, "message_id": "m2"},
            ],
        });
        fs::write(root.join("state.json"), state.to_string()).unwrap();
        for (age, offered) in [(0, vec!["m1"]), (21, vec![])] {
            endpoint.targets_from = Instant::now() - Duration::from_secs(age);
            let sent = endpoint.snapshot().unwrap();
            let sent = sent["notes"].as_array().unwrap();
            let ids: Vec<&Value> = sent.iter().map(|note| &note["mid"]).collect();
            assert_eq!(ids, offered, "members named {age}s ago");
        }
    }
}
