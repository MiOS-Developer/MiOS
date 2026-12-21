// AI-hint: The merged agent observation: workspace inventory over the relay state and cached snapshots of federated sources.
// AI-related: usr/lib/mios/mios_mcp_federation.py
use super::{common::*, federation::Federation};
use crate::obj;
use mios_runtime::support::Json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, Condvar, Mutex},
    thread,
    time::Duration,
};

/// A peer receipt larger than this is ignored.
const RECEIPT_MAX: u64 = 1 << 20;
/// Seconds a receipt proves its peer, and how far ahead its clock may run.
const FRESH_S: f64 = 20.0;
const SKEW_S: f64 = 2.0;

/// One private, self-consistent peer receipt taken no later than NOW.
fn receipt(path: &Path, now: f64) -> Option<Json> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file()
        || info.uid() != uid()
        || info.mode() & 0o077 != 0
        || info.len() > RECEIPT_MAX
    {
        return None;
    }
    let mut text = String::new();
    file.take(RECEIPT_MAX + 1).read_to_string(&mut text).ok()?;
    let row = Json::parse(&text).ok()?;
    let named = |key| matches(r"head-[\w.-]{1,123}", row.s(key));
    if !named("head") || !named("peer") {
        return None;
    }
    let digest = Sha256::digest(row.s("peer"));
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let gateway = format!("peer-{hex}");
    let ours = row.s("gateway") == gateway
        && path.file_name()?.to_str()? == format!("{gateway}-members.json");
    (ours && row.int("sampled")? as f64 <= now + SKEW_S).then_some(row)
}
/// The newest receipt of each peer node; a restarted head has the same name with another suffix.
fn receipts(directory: &Path, now: f64) -> Vec<Json> {
    let mut paths: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with("peer-") && name.ends_with("-members.json")
        })
        .collect();
    paths.sort();
    let mut latest: BTreeMap<String, Json> = BTreeMap::new();
    for row in paths.iter().filter_map(|path| receipt(path, now)) {
        let peer = row.s("peer");
        let node = match peer.rsplit_once('-') {
            Some((node, suffix)) if matches("[a-z0-9]{8}", suffix) => node,
            _ => peer,
        };
        if latest
            .get(node)
            .is_none_or(|held| held.int("sampled") < row.int("sampled"))
        {
            latest.insert(node.into(), row);
        }
    }
    latest.into_values().collect()
}

fn present(row: &Json) -> bool {
    row.is_true("online") && !row.get("stale").is_some_and(Json::truthy)
}
fn online_total(rows: &[Json]) -> usize {
    rows.iter().filter(|row| present(row)).count()
}

/// Merge authenticated, short-lived workspace rosters without importing remote capabilities.
/// Rows of an earlier workspace sample are rebuilt, so a dropped peer cannot stay green.
pub fn workspace_inventory(mut frame: Json, directory: &Path, now: Option<f64>) -> Json {
    let now = now.unwrap_or_else(self::now);
    let latest = receipts(directory, now);
    let independent = |key: &str| {
        let kept = |row: &&Json| !row.s("source").starts_with("workspace/");
        let rows = frame.list(key).iter().filter(kept).cloned();
        rows.collect::<Vec<_>>()
    };
    let mut agents: Vec<Json> = Vec::new();
    let mut at: BTreeMap<String, usize> = BTreeMap::new();
    for row in independent("agents") {
        match at.get(row.s("agent_id")) {
            _ if row.s("agent_id").is_empty() => {}
            Some(held) => agents[*held] = row,
            None => {
                at.insert(row.s("agent_id").into(), agents.len());
                agents.push(row);
            }
        }
    }
    let live: BTreeSet<String> = agents
        .iter()
        .filter(|row| present(row))
        .map(|row| row.s("agent_id").into())
        .collect();
    let (mut sources, mut errors) = (independent("sources"), independent("errors"));
    let mut children = independent("subagents");
    let source_row = |source: &str, ready: bool| {
        let state = if ready { "ready" } else { "unavailable" };
        obj! { "source" => source, "kind" => "mcp", "state" => state }
    };
    let mut members: Vec<usize> = Vec::new();
    let mut partial = latest.is_empty();
    if latest.is_empty() {
        let source = "workspace/peer-link";
        sources.push(source_row(source, false));
        errors.push(obj! { "source" => source, "error" => "no verified workspace peer receipt" });
    }
    for row in &latest {
        let source = format!("workspace/{}", row.s("peer"));
        let age = now - row.int("sampled").unwrap_or_default() as f64;
        let ready = (0.0..=FRESH_S).contains(&age)
            && live.contains(row.s("head"))
            && row
                .get("members")
                .is_some_and(|m| m.s(row.s("peer")) == "head");
        sources.push(source_row(&source, ready));
        if !ready {
            partial = true;
            errors.push(
                obj! { "source" => source, "error" => "workspace peer stale or disconnected" },
            );
            continue;
        }
        for local in [true, false] {
            let (head, roster, turns) = match local {
                true => (row.s("head"), "local_members", "local_turns"),
                false => (row.s("peer"), "members", "turns"),
            };
            let node = match row.get("node") {
                _ if local => fs::read_to_string("/proc/sys/kernel/hostname")
                    .ok()
                    .map(|name| name.trim_end().to_owned()),
                Some(node) if node.truthy() => node.as_str().map(str::to_owned),
                _ => Some(head.to_owned()),
            };
            let table = |key: &str| match row.get(key) {
                None => Some(&[][..]),
                Some(Json::Dict(rows)) => Some(&rows[..]),
                Some(_) => None,
            };
            let (Some(node), Some(roster), Some(_)) = (node, table(roster), table(turns)) else {
                partial = true;
                continue;
            };
            let node: String = node.chars().take(128).collect();
            for (who, task) in roster {
                let Some(task) = task.as_str().filter(|task| task.chars().count() <= 180) else {
                    continue;
                };
                let held = at.get(who).copied();
                let taken = live.contains(who)
                    || !local && held.is_some_and(|index| members.contains(&index));
                if taken != local || !matches(r"[\w.-]{1,128}", who) {
                    continue;
                }
                let role = if who == head { "head" } else { "worker" };
                let turn = match row.get(turns).map_or("", |turns| turns.s(who)) {
                    turn @ ("running" | "waiting" | "blocked" | "failed" | "completed"
                    | "paused") => turn,
                    _ => "unknown",
                };
                let index = held.unwrap_or(agents.len());
                if held.is_none() {
                    at.insert(who.clone(), index);
                    agents.push(Json::Null);
                }
                if !local {
                    agents[index] = obj! {
                        "agent_id" => who, "online" => true,
                        "label" => if role == "worker" { task } else { who },
                        "source" => source, "kind" => "agent", "pending" => 0,
                    };
                }
                for (key, value) in [
                    ("node", node.as_str()),
                    ("workspace_role", role),
                    ("task_id", task),
                    ("turn", turn),
                    ("parent_agent_id", if role == "worker" { head } else { "" }),
                ] {
                    agents[index].put(key, value);
                }
                agents[index].put("workspace_local", local);
                if !members.contains(&index) {
                    members.push(index);
                }
            }
        }
    }
    children.retain(|row| {
        let held = at.get(row.s("agent_id"));
        !held.is_some_and(|index| members.contains(index))
    });
    let workers = members.iter().map(|index| &agents[*index]);
    let workers: Vec<Json> = workers
        .filter(|row| row.s("workspace_role") == "worker")
        .cloned()
        .collect();
    let status = match (latest.is_empty(), partial) {
        (true, _) => "unverified",
        (_, true) => "partial",
        _ => "ready",
    };
    let worker_total = workers.len();
    children.extend(workers);
    let online = online_total(&agents);
    let total = agents.len();
    for (key, rows) in [
        ("agents", agents),
        ("sources", sources),
        ("errors", errors),
        ("subagents", children),
    ] {
        frame.put(key, Json::List(rows));
    }
    frame.with(&obj! {
        "agent_total" => total,
        "online_total" => online,
        "workspace_total" => members.len(),
        "workspace_partial" => partial,
        "workspace_peer_status" => status,
        "workspace_workers" => worker_total,
    })
}

const TOOL: &str = "mios_agent_observe";
/// The public fields of each remote row; nothing else crosses into the snapshot.
#[rustfmt::skip]
const FIELDS: [(&str, &[&str]); 5] = [
    ("agents", &["agent_id", "kind", "label", "expires", "online", "pending", "parent_agent_id", "session_name", "node", "runtime_pid", "runtime_start"]),
    ("messages", &["message_id", "from", "to", "status", "created", "received"]),
    ("panes", &["socket", "session", "session_name", "window", "pane", "pid", "command", "dead", "agent_kind", "role", "parent_pane", "slot"]),
    ("sessions", &["session_id", "session_name", "socket", "kind", "state", "evidence", "pid", "parent_pid", "runtime_start"]),
    ("subagents", &["agent_id", "label", "kind", "online", "pending", "parent_agent_id", "session_name", "socket", "session", "window", "pane", "pid", "command", "dead", "agent_kind", "role", "parent_pane", "slot", "evidence"]),
];

/// The public rows of one CallToolResult, and whether the relay reported all it knows.
fn public_rows(reply: &Json, max_bytes: usize) -> Res<(Json, bool)> {
    if reply.get("isError").is_some_and(Json::truthy) {
        return fail("relay observation failed");
    }
    let data = match reply.get("structuredContent") {
        Some(data) if *data != Json::Null => data.clone(),
        _ => {
            let mut blocks = reply.list("content").iter();
            let text = blocks.find(|block| block.s("type") == "text");
            Json::parse(text.ok_or("no observation text")?.s("text"))?
        }
    };
    if !matches!(data, Json::Dict(_)) || data.dumps(false, true).len() > max_bytes {
        return fail("invalid or oversized observation");
    }
    let listed = |key: &str| matches!(data.get(key), Some(Json::List(_)));
    if !["agents", "messages", "panes", "errors"]
        .into_iter()
        .all(listed)
    {
        return fail("invalid observation");
    }
    let mut clean = obj! {};
    for (key, fields) in FIELDS {
        if data.has(key) && !listed(key) {
            return fail("invalid observation rows");
        }
        let mut rows = Vec::new();
        for row in data.list(key) {
            let Json::Dict(cells) = row else {
                return fail("invalid observation rows");
            };
            let identity = match key {
                "agents" => row.s("agent_id"),
                "sessions" => row.s("session_id"),
                "panes" => row.s("pane"),
                "messages" => row.s("message_id"),
                _ if row.get("agent_id").is_some_and(Json::truthy) => row.s("agent_id"),
                _ => row.s("pane"),
            };
            if identity.is_empty() {
                return fail("missing observation identity");
            }
            if !matches!(row.get("online"), None | Some(Json::Bool(_))) {
                return fail("invalid presence");
            }
            let public = |cell: &&(String, Json)| {
                fields.contains(&cell.0.as_str())
                    && !matches!(cell.1, Json::List(_) | Json::Dict(_))
            };
            let mut public = Json::Dict(cells.iter().filter(public).cloned().collect());
            if let Some(source) = row.get("source").and_then(Json::as_str) {
                public.put("origin_source", source);
            }
            rows.push(public);
        }
        clean.put(key, rows);
    }
    let total = data.get("agent_total").and_then(Json::number);
    let complete = total == Some(data.list("agents").len() as f64)
        && listed("sessions")
        && listed("subagents")
        && data.list("errors").is_empty();
    Ok((clean, complete))
}

struct Source {
    id: String,
    state: &'static str,
    /// The last rows this source gave; they stay, marked stale, once it fails.
    rows: Json,
}
/// Which members offer the tool, as of the member catalogs described by `seen`.
#[derive(Default)]
struct Learned {
    seen: Vec<Json>,
    /// Exported tool name, and whether it takes a scope.
    tools: BTreeMap<String, bool>,
}
#[derive(Default)]
struct Poll {
    started: bool,
    closed: bool,
}
/// Python's AgentObservationCache; `federation` None merges nothing.
/// Relays are asked for local scope only, which prevents federation cycles.
pub struct ObservationCache {
    federation: Option<Arc<Federation>>,
    refresh: Duration,
    max_bytes: usize,
    sources: Mutex<Vec<Source>>,
    learned: Mutex<Learned>,
    poll: Mutex<Poll>,
    woken: Condvar,
}
impl ObservationCache {
    pub fn new(
        federation: Option<Arc<Federation>>,
        refresh_s: u64,
        max_bytes: usize,
    ) -> Arc<ObservationCache> {
        let status = federation.as_ref().map(|f| f.status());
        let rows = status.iter().flat_map(|status| status.list("servers"));
        let sources = rows.map(|row| Source {
            id: row.s("id").into(),
            state: match row.s("status") {
                _ if row.has("namespace") => "pending",
                "config-error" => "unavailable",
                _ => "unsupported",
            },
            rows: Json::Null,
        });
        Arc::new(ObservationCache {
            sources: Mutex::new(sources.collect()),
            federation,
            refresh: Duration::from_secs(refresh_s),
            max_bytes,
            learned: Mutex::default(),
            poll: Mutex::default(),
            woken: Condvar::new(),
        })
    }
    pub fn start_background(self: &Arc<Self>) {
        let mut poll = lock(&self.poll);
        if self.federation.is_none() || poll.started {
            return;
        }
        let cache = self.clone();
        poll.started = thread::Builder::new()
            .name("agent-observe".into())
            .spawn(move || {
                while !cache.closed() {
                    cache.refresh();
                    let _ =
                        cache
                            .woken
                            .wait_timeout_while(lock(&cache.poll), cache.refresh, |poll| {
                                !poll.closed
                            });
                }
            })
            .is_ok();
    }
    fn closed(&self) -> bool {
        lock(&self.poll).closed
    }
    /// Ask every member once, side by side.
    pub fn refresh(&self) {
        let Some(federation) = &self.federation else {
            return;
        };
        let servers = self.learn(federation);
        thread::scope(|scope| {
            for server in servers.iter().filter(|row| row.has("namespace")) {
                let ask = || self.ask(federation, server);
                if thread::Builder::new().spawn_scoped(scope, ask).is_err() {
                    self.settle(server.s("id"), "unavailable", None);
                }
            }
        });
    }
    /// The members' status rows, after listing their tools when a catalog is missing or has changed.
    /// Listing starts only members without a cached catalog.
    fn learn(&self, federation: &Federation) -> Vec<Json> {
        let servers = federation.status().list("servers").to_vec();
        let seen = |servers: &[Json]| -> Vec<Json> {
            let keys = ["id", "catalog", "spawns", "tools_count"];
            let row =
                |row: &Json| Json::List(keys.iter().filter_map(|k| row.get(k)).cloned().collect());
            servers.iter().map(row).collect()
        };
        let mut learned = lock(&self.learned);
        if learned.seen == seen(&servers)
            && !servers.iter().any(|row| row.s("catalog") == "none")
            && learned.tools.keys().all(|name| federation.owns(name))
        {
            return servers;
        }
        let rows = federation.tool_rows(&BTreeSet::new(), false);
        let tools = rows.iter().filter(|row| row.s("name").ends_with(TOOL));
        learned.tools = tools
            .map(|row| {
                let scoped = row.at("inputSchema.properties.scope").is_some();
                (row.s("name").into(), scoped)
            })
            .collect();
        let servers = federation.status().list("servers").to_vec();
        learned.seen = seen(&servers);
        servers
    }
    fn ask(&self, federation: &Federation, server: &Json) {
        let name = format!("{}{TOOL}", server.s("namespace"));
        let scoped = lock(&self.learned).tools.get(&name).copied();
        let (state, rows) = match scoped {
            None if server.int("tools_count").unwrap_or(0) > 0 => ("unsupported", None),
            None => ("unavailable", None),
            Some(_) if self.closed() => return,
            Some(scoped) => {
                // Older observers are local-only and accept no scope argument.
                let args = if scoped {
                    obj! { "scope" => "local" }
                } else {
                    obj! {}
                };
                match public_rows(&federation.call(&name, &args), self.max_bytes) {
                    Ok((rows, true)) => ("ready", Some(rows)),
                    Ok((rows, false)) => ("partial", Some(rows)),
                    Err(_) => ("unavailable", None),
                }
            }
        };
        self.settle(server.s("id"), state, rows);
    }
    fn settle(&self, id: &str, state: &'static str, rows: Option<Json>) {
        if let Some(source) = lock(&self.sources).iter_mut().find(|row| row.id == id) {
            source.state = state;
            if let Some(rows) = rows {
                source.rows = rows;
            }
        }
    }
    pub fn snapshot(&self, local: &Json) -> Json {
        let mut lists: BTreeMap<&str, Vec<Json>> = FIELDS
            .iter()
            .map(|field| field.0)
            .chain(["sources", "errors"])
            .map(|key| (key, local.list(key).to_vec()))
            .collect();
        let mut add = |key, row| lists.entry(key).or_default().push(row);
        for Source { id, state, rows } in &*lock(&self.sources) {
            add(
                "sources",
                obj! { "source" => id, "kind" => "mcp", "state" => state },
            );
            if matches!(*state, "unavailable" | "partial") {
                let error = "remote observation incomplete";
                add("errors", obj! { "source" => id, "error" => error });
            }
            for (key, _) in FIELDS {
                for row in rows.list(key) {
                    let mut row = row.clone();
                    let source = match row.take("origin_source") {
                        Some(Json::Str(origin)) if !origin.is_empty() => format!("{id}/{origin}"),
                        _ => id.clone(),
                    };
                    row.put("source", source);
                    row.put("stale", *state != "ready");
                    add(key, row);
                }
            }
        }
        let mut result = local.clone();
        for key in FIELDS
            .iter()
            .map(|field| field.0)
            .chain(["sources", "errors"])
        {
            result.put(key, lists.remove(key).unwrap_or_default());
        }
        let agents = result.list("agents");
        let totals = obj! { "agent_total" => agents.len(), "online_total" => online_total(agents) };
        result.with(&totals)
    }
    /// End the polling. A call still in flight ends with its member, which the federation closes next.
    pub fn close(&self) {
        lock(&self.poll).closed = true;
        self.woken.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }
    fn write_receipt(directory: &Path, sampled: i64, peer: &str, rest: &str) -> std::path::PathBuf {
        let digest = Sha256::digest(peer);
        let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        let row = obj! {
            "head" => "head-one-11111111", "peer" => peer,
            "gateway" => format!("peer-{hex}"), "sampled" => sampled,
        };
        let path = directory.join(format!("peer-{hex}-members.json"));
        fs::write(&path, row.with(&json(rest)).dumps(false, true)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    // Expected text is Python's output; receipts are read by node name here, by directory order there.
    #[test]
    fn rosters_merge_as_in_python() {
        let held = tempfile::tempdir().unwrap();
        let dir = held.path();
        write_receipt(
            dir,
            90,
            "head-two-00000000",
            r#"{"members": {"head-two-00000000": "head", "old": "x"}}"#,
        );
        let long = "y".repeat(181);
        write_receipt(
            dir,
            100,
            "head-two-22222222",
            &format!(
                r#"{{"node": "two", "token": "secret", "turns": {{"second": "running"}},
                "local_members": {{"head-one-11111111": "head", "first": "a", "gone": "z"}},
                "local_turns": {{"first": "odd"}},
                "members": {{"head-two-22222222": "head", "second": "b", "first": "dup", "bad id": "x", "long": "{long}", "off": "né"}}}}"#
            ),
        );
        write_receipt(
            dir,
            70,
            "head-three",
            r#"{"members": {"head-three": "head"}}"#,
        );
        write_receipt(
            dir,
            101,
            "head-four",
            r#"{"node": 7, "members": {"head-four": "head"}}"#,
        );
        let frame = json(
            r#"{"scope": "local", "agents": [{"agent_id": "head-one-11111111", "online": true}, {"agent_id": "first", "online": true, "label": "F"}, {"agent_id": "off", "online": true, "stale": true}, {"agent_id": "ghost", "source": "workspace/x", "online": true}, {"label": "anonymous"}], "errors": [{"source": "workspace/old", "error": "e"}, {"error": "kept"}], "subagents": [{"agent_id": "first"}, {"agent_id": "other", "pane": "%1"}]}"#,
        );
        let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap();
        let expected = WORKSPACE.replace("HOST", host.trim_end());
        let merged = workspace_inventory(frame, dir, Some(101.0));
        assert_eq!(merged.dumps(false, true), expected);
        let again = workspace_inventory(merged.clone(), dir, Some(101.0));
        assert_eq!(again.list("agents").len(), 5);
        // Everything ages out: the peers' rows go, this node's stay.
        let stale = workspace_inventory(merged, dir, Some(122.0));
        assert_eq!(stale.s("workspace_peer_status"), "partial");
        assert_eq!(stale.int("workspace_total"), Some(0));
        assert!(!stale
            .list("agents")
            .iter()
            .any(|row| row.s("agent_id") == "second"));
    }
    const WORKSPACE: &str = r#"{"scope": "local", "agents": [{"agent_id": "head-one-11111111", "online": true, "node": "HOST", "workspace_role": "head", "task_id": "head", "turn": "unknown", "parent_agent_id": "", "workspace_local": true}, {"agent_id": "first", "online": true, "label": "F", "node": "HOST", "workspace_role": "worker", "task_id": "a", "turn": "unknown", "parent_agent_id": "head-one-11111111", "workspace_local": true}, {"agent_id": "off", "online": true, "label": "n\u00e9", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "n\u00e9", "turn": "unknown", "parent_agent_id": "head-two-22222222", "workspace_local": false}, {"agent_id": "head-two-22222222", "online": true, "label": "head-two-22222222", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "head", "task_id": "head", "turn": "unknown", "parent_agent_id": "", "workspace_local": false}, {"agent_id": "second", "online": true, "label": "b", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "b", "turn": "running", "parent_agent_id": "head-two-22222222", "workspace_local": false}], "errors": [{"error": "kept"}, {"source": "workspace/head-three", "error": "workspace peer stale or disconnected"}], "subagents": [{"agent_id": "other", "pane": "%1"}, {"agent_id": "first", "online": true, "label": "F", "node": "HOST", "workspace_role": "worker", "task_id": "a", "turn": "unknown", "parent_agent_id": "head-one-11111111", "workspace_local": true}, {"agent_id": "second", "online": true, "label": "b", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "b", "turn": "running", "parent_agent_id": "head-two-22222222", "workspace_local": false}, {"agent_id": "off", "online": true, "label": "n\u00e9", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "n\u00e9", "turn": "unknown", "parent_agent_id": "head-two-22222222", "workspace_local": false}], "sources": [{"source": "workspace/head-four", "kind": "mcp", "state": "ready"}, {"source": "workspace/head-three", "kind": "mcp", "state": "unavailable"}, {"source": "workspace/head-two-22222222", "kind": "mcp", "state": "ready"}], "agent_total": 5, "online_total": 5, "workspace_total": 5, "workspace_partial": true, "workspace_peer_status": "partial", "workspace_workers": 3}"#;

    #[test]
    fn untrusted_receipts_prove_nothing() {
        let held = tempfile::tempdir().unwrap();
        let dir = held.path();
        let roster = r#"{"members": {"head-two": "head"}}"#;
        let frame = json(r#"{"agents": [{"agent_id": "head-one-11111111", "online": true}]}"#);
        let status = || {
            let merged = workspace_inventory(frame.clone(), dir, Some(101.0));
            merged.s("workspace_peer_status").to_owned()
        };
        let path = write_receipt(dir, 100, "head-two", roster);
        assert_eq!(status(), "ready");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(status(), "unverified");
        write_receipt(dir, 104, "head-two", roster);
        assert_eq!(status(), "unverified", "a receipt from the future");
        write_receipt(dir, 100, "head-two", r#"{"gateway": "peer-0"}"#);
        assert_eq!(status(), "unverified", "a gateway that is not this peer's");
        write_receipt(dir, 100, "head-two", roster);
        let real = dir.join("real");
        fs::rename(&path, &real).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert_eq!(status(), "unverified", "a symlink");
        let missing = workspace_inventory(frame, dir, Some(101.0));
        assert_eq!(workspace_inventory(missing.clone(), dir, None), missing);
    }

    fn cache(sources: &[(&str, &'static str, Json)]) -> Arc<ObservationCache> {
        let cache = ObservationCache::new(None, 2, 4096);
        lock(&cache.sources).extend(sources.iter().map(|(id, state, rows)| Source {
            id: id.to_string(),
            state,
            rows: rows.clone(),
        }));
        cache
    }
    const REMOTE: &str = r#"{"agent_total": 1, "agents": [{"agent_id": "a", "online": true, "token": "P", "label": "R", "expires": 1.5, "kind": ["x"], "source": "root-relay"}], "messages": [{"message_id": "m", "status": "queued", "message": "BODY"}], "panes": [{"pane": "%1", "dead": false}], "sessions": [], "subagents": [{"agent_id": "", "pane": "%2", "online": false}], "errors": []}"#;

    #[test]
    fn remote_rows_are_sanitized_and_qualified_as_in_python() {
        let reply = obj! { "isError" => false, "structuredContent" => json(REMOTE) };
        let (rows, complete) = public_rows(&reply, 4096).unwrap();
        assert!(complete);
        let cache = cache(&[
            ("one", "ready", rows.clone()),
            ("two", "partial", rows),
            ("bad", "unavailable", Json::Null),
            ("no", "unsupported", Json::Null),
        ]);
        let local = json(
            r#"{"agents": [{"agent_id": "a", "online": true}], "extra": 1, "sources": [{"source": "l"}]}"#,
        );
        assert_eq!(cache.snapshot(&local).dumps(false, true), MERGED);
        // A failure keeps the last rows without vouching for them.
        cache.settle("one", "unavailable", None);
        let after = cache.snapshot(&local);
        assert_eq!(
            (after.list("agents").len(), after.int("online_total")),
            (3, Some(1))
        );
    }
    const MERGED: &str = r#"{"agents": [{"agent_id": "a", "online": true}, {"agent_id": "a", "online": true, "label": "R", "expires": 1.5, "source": "one/root-relay", "stale": false}, {"agent_id": "a", "online": true, "label": "R", "expires": 1.5, "source": "two/root-relay", "stale": true}], "extra": 1, "sources": [{"source": "l"}, {"source": "one", "kind": "mcp", "state": "ready"}, {"source": "two", "kind": "mcp", "state": "partial"}, {"source": "bad", "kind": "mcp", "state": "unavailable"}, {"source": "no", "kind": "mcp", "state": "unsupported"}], "messages": [{"message_id": "m", "status": "queued", "source": "one", "stale": false}, {"message_id": "m", "status": "queued", "source": "two", "stale": true}], "panes": [{"pane": "%1", "dead": false, "source": "one", "stale": false}, {"pane": "%1", "dead": false, "source": "two", "stale": true}], "sessions": [], "subagents": [{"agent_id": "", "pane": "%2", "online": false, "source": "one", "stale": false}, {"agent_id": "", "pane": "%2", "online": false, "source": "two", "stale": true}], "errors": [{"source": "two", "error": "remote observation incomplete"}, {"source": "bad", "error": "remote observation incomplete"}], "agent_total": 3, "online_total": 2}"#;

    #[test]
    fn a_bad_reply_is_refused_and_a_cut_one_is_partial() {
        let answer = |text: &str| {
            public_rows(
                &obj! { "content" => crate::arr![obj! { "type" => "text", "text" => text }] },
                4096,
            )
        };
        assert!(answer(REMOTE).unwrap().1);
        assert!(
            !answer(&REMOTE.replace("\"agent_total\": 1", "\"agent_total\": 2"))
                .unwrap()
                .1
        );
        assert!(!answer(&REMOTE.replace("\"sessions\": [], ", "")).unwrap().1);
        for (from, to, why) in [
            (
                "\"panes\": [{\"pane\"",
                "\"panes\": [{\"tile\"",
                "missing observation identity",
            ),
            ("\"online\": true", "\"online\": 1", "invalid presence"),
            (
                "\"sessions\": []",
                "\"sessions\": {}",
                "invalid observation rows",
            ),
            ("\"errors\": []", "\"errors\": 1", "invalid observation"),
            (
                "BODY",
                &"x".repeat(4096),
                "invalid or oversized observation",
            ),
        ] {
            assert_eq!(
                answer(&REMOTE.replace(from, to)).unwrap_err().to_string(),
                why
            );
        }
        let refused = public_rows(
            &obj! { "isError" => true, "structuredContent" => json(REMOTE) },
            4096,
        );
        assert!(refused.is_err());
    }
}
