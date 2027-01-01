// AI-hint: The merged agent observation: workspace inventory over the relay state and cached snapshots of federated sources.
// AI-related: tools/native/mios-agent-relay/src/front/federation.rs, tools/native/mios-mon/src/feed.rs
use super::{
    common::*,
    federation::{Federation, Member},
};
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
const STATUS_MAX: u64 = 1 << 16;
/// Seconds a receipt proves its peer, and how far ahead its clock may run.
const FRESH_S: f64 = 20.0;
const SKEW_S: f64 = 2.0;
/// Seconds the peer link's own word about its transport is worth showing.
const LINK_S: f64 = 120.0;
const LINK_STATES: [&str; 5] = [
    "waiting_local_head",
    "waiting_peer_head",
    "transport_error",
    "reconnecting",
    "ready",
];
const LINK_REASONS: [&str; 9] = [
    "local_head_missing",
    "local_head_ambiguous",
    "local_head_family_mismatch",
    "peer_head_missing",
    "ssh_auth_or_connect_failed",
    "native_ssh_unverified",
    "peer_identity_mismatch",
    "workspace_rotated",
    "connected",
];
/// The turns a roster may report; any other reads as unknown.
const TURNS: [&str; 6] = [
    "running",
    "waiting",
    "blocked",
    "failed",
    "completed",
    "paused",
];

/// A private JSON file of this account, read from the descriptor that was checked.
fn private_json(path: &Path, max: u64) -> Option<Json> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.uid() != uid() || info.mode() & 0o077 != 0 {
        return None;
    }
    let mut text = String::new();
    let read = file.take(max + 1).read_to_string(&mut text).ok()?;
    strict_json(&text).ok().filter(|_| read as u64 <= max)
}
fn is_head(row: &Json, key: &str) -> bool {
    matches(r"head-[\w.-]{1,123}", row.s(key))
}
/// The gateway ROW names is that of its PEER, and so is the file.
fn named_for(row: &Json, path: &Path, prefix: &str, peer: &str, suffix: &str) -> bool {
    let digest = Sha256::digest(row.s(peer));
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    let name = path.file_name().and_then(|name| name.to_str());
    row.s("gateway") == format!("{prefix}{hex}")
        && name == Some(&format!("{prefix}{hex}{suffix}.json"))
}
/// One private, self-consistent peer receipt taken no later than NOW, and its node: a restarted
/// head has the same name with another suffix.
fn receipt(path: &Path, now: f64) -> Option<(String, Json)> {
    let row = private_json(path, RECEIPT_MAX)?;
    let sound = is_head(&row, "head")
        && is_head(&row, "peer")
        && named_for(&row, path, "peer-", "peer", "-members")
        && row.int("sampled")? as f64 <= now + SKEW_S;
    let peer = row.s("peer");
    let node = match peer.rsplit_once('-') {
        Some((node, suffix)) if matches("[a-z0-9]{8}", suffix) => node,
        _ => peer,
    };
    let node = node.to_owned();
    sound.then_some((node, row))
}
/// What the peer link last said about its transport, and the node it is for. It vouches for no peer.
fn link_status(path: &Path, now: f64) -> Option<(String, Json)> {
    let row = private_json(path, STATUS_MAX)?;
    let known = |key: &str, values: &[&str]| values.contains(&row.s(key));
    let host = row.get("destination_host").map_or(Some(""), Json::as_str)?;
    let port = row.get("port").map_or(Some(0), |_| row.int("port"))?;
    let sound = row.s("schema") == "mios.workspace.peer_status.v1"
        && ["local_family", "local_head", "peer_family", "peer_head"]
            .iter()
            .all(|key| is_head(&row, key))
        && named_for(&row, path, "peer-status-", "peer_family", "")
        && row.int("sampled")? as f64 <= now + SKEW_S
        && known("state", &LINK_STATES)
        && known("reason", &LINK_REASONS)
        && known("transport", &["openssh", "tailscale-ssh"])
        && matches("[a-zA-Z0-9.-]{0,128}", host)
        && (0..=65535).contains(&port);
    sound.then(|| (row.s("peer_family").to_owned(), row))
}
/// The newest sound row of each node among the files PREFIX*SUFFIX.
fn newest(
    directory: &Path,
    (prefix, suffix): (&str, &str),
    read: impl Fn(&Path) -> Option<(String, Json)>,
) -> BTreeMap<String, Json> {
    let mut paths: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.starts_with(prefix) && name.ends_with(suffix)
        })
        .collect();
    paths.sort();
    let mut latest: BTreeMap<String, Json> = BTreeMap::new();
    for (node, row) in paths.iter().filter_map(|path| read(path)) {
        if latest
            .get(&node)
            .is_none_or(|held| held.int("sampled") < row.int("sampled"))
        {
            latest.insert(node, row);
        }
    }
    latest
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
    let latest = newest(directory, ("peer-", "-members.json"), |path| {
        receipt(path, now)
    });
    let links = newest(directory, ("peer-status-", ".json"), |path| {
        link_status(path, now)
    });
    let age = |row: &Json| now - row.int("sampled").unwrap_or_default() as f64;
    let linked = |row: &Json| (0.0..=LINK_S).contains(&age(row));
    let endpoint = |row: &Json| match row.s("destination_host") {
        "" => String::new(),
        host => format!(" on {host}:{}", row.int("port").unwrap_or_default()),
    };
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
    let source_row = |source: &str, state: &str, why: Json, row: &Json, head: &str| {
        let head = row.s(head);
        obj! {
            "source" => source, "kind" => "mcp", "state" => state,
        }
        .with(&why)
        .with(&obj! {
            "age_s" => age(row).max(0.0) as i64,
            "local_head" => head, "local_head_online" => live.contains(head),
        })
    };
    let transport = |row: &Json, configured: bool| {
        let mut shown = obj! {
            "transport_state" => row.s("state"), "transport_reason" => row.s("reason"),
            "transport" => row.s("transport"), "port" => row.int("port").unwrap_or_default(),
        };
        if configured {
            shown.put("configured_peer_head", row.s("peer_head"));
        }
        if !row.s("destination_host").is_empty() {
            shown.put("destination_host", row.s("destination_host"));
        }
        shown
    };
    // The workspace rows in the order they joined; a peer names its roster, so lookups stay cheap.
    let (mut members, mut joined) = (Vec::new(), BTreeSet::new());
    let mut partial = latest.is_empty();
    if latest.is_empty() && links.is_empty() {
        let source = "workspace/peer-link";
        sources.push(obj! { "source" => source, "kind" => "mcp", "state" => "unavailable" });
        errors.push(obj! { "source" => source, "error" => "no verified workspace peer receipt" });
    }
    for (node, row) in &latest {
        let source = format!("workspace/{}", row.s("peer"));
        let listed = row
            .get("members")
            .is_some_and(|m| m.s(row.s("peer")) == "head");
        let reasons: Vec<&str> = [
            (live.contains(row.s("head")), "local_head_offline"),
            ((0.0..=FRESH_S).contains(&age(row)), "receipt_stale"),
            (listed, "peer_head_missing"),
        ]
        .into_iter()
        .filter_map(|(sound, reason)| (!sound).then_some(reason))
        .collect();
        let ready = reasons.is_empty();
        let state = if ready { "ready" } else { "unavailable" };
        let reason = reasons.first().unwrap_or(&state);
        let why = obj! { "reason" => reason, "reasons" => &reasons };
        let mut shown = source_row(&source, state, why, row, "head");
        let link = links.get(node).filter(|link| linked(link));
        if let Some(link) = link {
            shown = shown.with(&transport(link, true));
        }
        let stale = format!("receipt_stale {}s", shown.int("age_s").unwrap_or_default());
        sources.push(shown);
        if !ready {
            partial = true;
            let mut detail = reasons.join("; ").replace("receipt_stale", &stale);
            if let Some(link) = link {
                detail += &format!("; transport: {}{}", link.s("reason"), endpoint(link));
            }
            let error = format!("workspace peer stale or disconnected ({detail})");
            errors.push(obj! { "source" => source, "error" => error });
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
            let (Some(node), Some(roster), Some(turns)) = (node, table(roster), table(turns))
            else {
                partial = true;
                continue;
            };
            let node: String = node.chars().take(128).collect();
            let turns: BTreeMap<&str, &Json> =
                turns.iter().map(|(who, turn)| (&**who, turn)).collect();
            for (who, task) in roster {
                let Some(task) = task.as_str().filter(|task| task.chars().count() <= 180) else {
                    continue;
                };
                let held = at.get(who).copied();
                let taken = live.contains(who)
                    || !local && held.is_some_and(|index| joined.contains(&index));
                if taken != local || !matches(r"[\w.-]{1,128}", who) {
                    continue;
                }
                let role = if who == head { "head" } else { "worker" };
                let turn = turns.get(&**who).and_then(|turn| turn.as_str());
                let turn = turn.filter(|turn| TURNS.contains(turn));
                let turn = turn.unwrap_or("unknown");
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
                if joined.insert(index) {
                    members.push(index);
                }
            }
        }
    }
    // A configured peer without a verified receipt shows only why its link is down.
    for (_, link) in links.iter().filter(|(node, _)| !latest.contains_key(*node)) {
        partial = true;
        let source = format!("workspace/{}", link.s("peer_head"));
        let reason = match link.s("state") {
            _ if !linked(link) => "status_stale",
            "ready" => "unverified_members_receipt",
            _ => link.s("reason"),
        };
        let why = obj! { "reason" => reason };
        let shown = source_row(&source, "unavailable", why, link, "local_head");
        sources.push(shown.with(&transport(link, false)));
        let error = format!("workspace peer unavailable ({reason}{})", endpoint(link));
        errors.push(obj! { "source" => source, "error" => error });
    }
    children.retain(|row| {
        let held = at.get(row.s("agent_id"));
        !held.is_some_and(|index| joined.contains(index))
    });
    let workers = members.iter().map(|index: &usize| &agents[*index]);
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
            strict_json(text.ok_or("no observation text")?.s("text"))?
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
    poll: Mutex<Poll>,
    woken: Condvar,
}
impl ObservationCache {
    pub fn new(
        federation: Option<Arc<Federation>>,
        refresh_s: u64,
        max_bytes: usize,
    ) -> Arc<ObservationCache> {
        let mut sources = Vec::new();
        if let Some(federation) = &federation {
            let mut add = |id: &str, state| {
                sources.push(Source {
                    id: id.into(),
                    state,
                    rows: Json::Null,
                });
            };
            for member in federation.members.iter() {
                add(&member.spec.id, "pending");
            }
            for row in &federation.skipped {
                let broken = row.s("status") == "config-error";
                add(
                    row.s("id"),
                    if broken { "unavailable" } else { "unsupported" },
                );
            }
        }
        Arc::new(ObservationCache {
            sources: Mutex::new(sources),
            federation,
            refresh: Duration::from_secs(refresh_s),
            max_bytes,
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
                while !lock(&cache.poll).closed {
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
    /// Ask every member once, side by side.
    pub fn refresh(&self) {
        let Some(federation) = &self.federation else {
            return;
        };
        thread::scope(|scope| {
            for member in federation.members.iter() {
                let ask = || match self.ask(federation, member) {
                    Ok((state, rows)) => self.settle(&member.spec.id, state, rows),
                    Err(_) => self.settle(&member.spec.id, "unavailable", None),
                };
                if thread::Builder::new().spawn_scoped(scope, ask).is_err() {
                    self.settle(&member.spec.id, "unavailable", None);
                }
            }
        });
    }
    fn ask(&self, federation: &Federation, member: &Member) -> Res<(&'static str, Option<Json>)> {
        // A cached catalog avoids starting an unrelated server merely to observe.
        if !member.listed() {
            federation.ensure(member);
        }
        let catalog = member.catalog();
        let Some(tool) = catalog.iter().find(|row| row.s("name") == TOOL) else {
            let known = !catalog.is_empty();
            return Ok((if known { "unsupported" } else { "unavailable" }, None));
        };
        let allowed = &member.spec.allowed_tools;
        if !allowed.is_empty() && !allowed.iter().any(|name| name == TOOL) {
            return Ok(("unsupported", None));
        }
        // Older observers are local-only and accept no scope argument.
        let args = match tool.at("inputSchema.properties.scope") {
            Some(_) => obj! { "scope" => "local" },
            None => obj! {},
        };
        let reply = federation.ask(member, TOOL, &args)?;
        let (rows, complete) = public_rows(&reply, self.max_bytes)?;
        Ok((if complete { "ready" } else { "partial" }, Some(rows)))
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
        strict_json(text).unwrap()
    }
    fn chmod(path: &Path, bits: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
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
        chmod(&path, 0o600);
        path
    }

    // Expected text is Python's output; receipts are read by node name here, by directory order there.
    #[test]
    fn peer_rosters_merge_and_untrusted_receipts_prove_nothing() {
        let held = tempfile::tempdir().unwrap();
        let dir = held.path();
        let long = "y".repeat(181);
        let two = format!(
            r#"{{"node": "two", "token": "secret", "turns": {{"second": "running"}},
                "local_members": {{"head-one-11111111": "head", "first": "a", "gone": "z"}},
                "local_turns": {{"first": "odd"}},
                "members": {{"head-two-22222222": "head", "second": "b", "first": "dup", "bad id": "x", "long": "{long}", "off": "né"}}}}"#
        );
        let old = r#"{"members": {"head-two-00000000": "head", "old": "x"}}"#;
        let four = r#"{"node": 7, "members": {"head-four": "head"}}"#;
        for (sampled, peer, rest) in [
            (90, "head-two-00000000", old),
            (100, "head-two-22222222", &two),
            (70, "head-three", r#"{"members": {"head-three": "head"}}"#),
            (101, "head-four", four),
        ] {
            write_receipt(dir, sampled, peer, rest);
        }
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

        let held = tempfile::tempdir().unwrap();
        let dir = held.path();
        let roster = r#"{"members": {"head-two": "head"}}"#;
        let frame = json(r#"{"agents": [{"agent_id": "head-one-11111111", "online": true}]}"#);
        let status = || {
            let merged = workspace_inventory(frame.clone(), dir, Some(101.0));
            merged.s("workspace_peer_status").to_owned()
        };
        for (row, sampled, rest, bits, expected) in [
            ("a sound receipt", 100, roster, 0o600, "ready"),
            ("a group-readable one", 100, roster, 0o640, "unverified"),
            ("one from the future", 104, roster, 0o600, "unverified"),
            (
                "another gateway",
                100,
                r#"{"gateway": "peer-0"}"#,
                0o600,
                "unverified",
            ),
        ] {
            chmod(&write_receipt(dir, sampled, "head-two", rest), bits);
            assert_eq!(status(), expected, "{row}");
        }
        let path = write_receipt(dir, 100, "head-two", roster);
        let real = dir.join("real");
        fs::rename(&path, &real).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert_eq!(status(), "unverified", "a symlink");
        let missing = workspace_inventory(frame, dir, Some(101.0));
        assert_eq!(workspace_inventory(missing.clone(), dir, None), missing);
    }
    fn write_link(directory: &Path, sampled: Json, rest: &str) -> std::path::PathBuf {
        let digest = Sha256::digest("head-two");
        let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        let row = obj! {
            "schema" => "mios.workspace.peer_status.v1", "gateway" => format!("peer-status-{hex}"),
            "local_family" => "head-one", "local_head" => "head-one-22222222",
            "peer_family" => "head-two", "peer_head" => "head-two-33333333", "sampled" => sampled,
            "state" => "transport_error", "reason" => "ssh_auth_or_connect_failed",
            "transport" => "openssh", "destination_host" => "100.64.0.9", "port" => 8100,
        };
        let path = directory.join(format!("peer-status-{hex}.json"));
        fs::write(&path, row.with(&json(rest)).dumps(false, true)).unwrap();
        chmod(&path, 0o600);
        path
    }

    // Expected text is Python's output again.
    #[test]
    fn a_link_status_explains_a_missing_peer_and_never_vouches_for_one() {
        const LINKED: &str = r#"{"members": {"head-two-22222222": "head"}}"#;
        const READY: &str = r#"{"state": "ready", "reason": "connected"}"#;
        const NONE: &str = r#"{"sources": [{"source": "workspace/peer-link", "kind": "mcp", "state": "unavailable"}], "errors": [{"source": "workspace/peer-link", "error": "no verified workspace peer receipt"}], "workspace_partial": true, "workspace_peer_status": "unverified", "online_total": 1}"#;
        let frame = json(r#"{"agents": [{"agent_id": "head-one-11111111", "online": true}]}"#);
        let shown = |directory: &Path| {
            let merged = workspace_inventory(frame.clone(), directory, Some(101.0));
            let mut kept = obj! {};
            for key in [
                "sources",
                "errors",
                "workspace_partial",
                "workspace_peer_status",
                "online_total",
            ] {
                kept.put(key, merged.get(key).unwrap());
            }
            kept.dumps(false, false)
        };
        let int = Json::Int;
        for (name, receipt, sampled, status, expected) in [
            (
                "both old",
                Some((10, "{}")),
                int(95),
                "{}",
                r#"{"sources": [{"source": "workspace/head-two-22222222", "kind": "mcp", "state": "unavailable", "reason": "receipt_stale", "reasons": ["receipt_stale", "peer_head_missing"], "age_s": 91, "local_head": "head-one-11111111", "local_head_online": true, "transport_state": "transport_error", "transport_reason": "ssh_auth_or_connect_failed", "transport": "openssh", "port": 8100, "configured_peer_head": "head-two-33333333", "destination_host": "100.64.0.9"}], "errors": [{"source": "workspace/head-two-22222222", "error": "workspace peer stale or disconnected (receipt_stale 91s; peer_head_missing; transport: ssh_auth_or_connect_failed on 100.64.0.9:8100)"}], "workspace_partial": true, "workspace_peer_status": "partial", "online_total": 1}"#,
            ),
            (
                "connected",
                Some((100, LINKED)),
                int(100),
                READY,
                r#"{"sources": [{"source": "workspace/head-two-22222222", "kind": "mcp", "state": "ready", "reason": "ready", "reasons": [], "age_s": 1, "local_head": "head-one-11111111", "local_head_online": true, "transport_state": "ready", "transport_reason": "connected", "transport": "openssh", "port": 8100, "configured_peer_head": "head-two-33333333", "destination_host": "100.64.0.9"}], "errors": [], "workspace_partial": false, "workspace_peer_status": "ready", "online_total": 2}"#,
            ),
            (
                "no receipt",
                None,
                int(95),
                READY,
                r#"{"sources": [{"source": "workspace/head-two-33333333", "kind": "mcp", "state": "unavailable", "reason": "unverified_members_receipt", "age_s": 6, "local_head": "head-one-22222222", "local_head_online": false, "transport_state": "ready", "transport_reason": "connected", "transport": "openssh", "port": 8100, "destination_host": "100.64.0.9"}], "errors": [{"source": "workspace/head-two-33333333", "error": "workspace peer unavailable (unverified_members_receipt on 100.64.0.9:8100)"}], "workspace_partial": true, "workspace_peer_status": "unverified", "online_total": 1}"#,
            ),
            (
                "an old status",
                None,
                int(-50),
                r#"{"destination_host": ""}"#,
                r#"{"sources": [{"source": "workspace/head-two-33333333", "kind": "mcp", "state": "unavailable", "reason": "status_stale", "age_s": 151, "local_head": "head-one-22222222", "local_head_online": false, "transport_state": "transport_error", "transport_reason": "ssh_auth_or_connect_failed", "transport": "openssh", "port": 8100}], "errors": [{"source": "workspace/head-two-33333333", "error": "workspace peer unavailable (status_stale)"}], "workspace_partial": true, "workspace_peer_status": "unverified", "online_total": 1}"#,
            ),
            ("another state", None, int(95), r#"{"state": "fine"}"#, NONE),
            (
                "another reason",
                None,
                int(95),
                r#"{"reason": "fine"}"#,
                NONE,
            ),
            ("another schema", None, int(95), r#"{"schema": "v2"}"#, NONE),
            (
                "another gateway",
                None,
                int(95),
                r#"{"gateway": "peer-status-0"}"#,
                NONE,
            ),
            ("one from the future", None, int(104), "{}", NONE),
            (
                "a login",
                None,
                int(95),
                r#"{"destination_host": "u@h"}"#,
                NONE,
            ),
            ("no port", None, int(95), r#"{"port": 70000}"#, NONE),
            ("no whole time", None, Json::Float(95.0), "{}", NONE),
        ] {
            let held = tempfile::tempdir().unwrap();
            if let Some((sampled, rest)) = receipt {
                write_receipt(held.path(), sampled, "head-two-22222222", rest);
            }
            write_link(held.path(), sampled, status);
            assert_eq!(shown(held.path()), expected, "{name}");
        }
        let held = tempfile::tempdir().unwrap();
        let path = write_link(held.path(), int(95), "{}");
        chmod(&path, 0o644);
        assert_eq!(shown(held.path()), NONE, "readable by others");
        chmod(&path, 0o600);
        let real = held.path().join("real.json");
        fs::rename(&path, &real).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert_eq!(shown(held.path()), NONE, "a symlink");
    }
    const WORKSPACE: &str = r#"{"scope": "local", "agents": [{"agent_id": "head-one-11111111", "online": true, "node": "HOST", "workspace_role": "head", "task_id": "head", "turn": "unknown", "parent_agent_id": "", "workspace_local": true}, {"agent_id": "first", "online": true, "label": "F", "node": "HOST", "workspace_role": "worker", "task_id": "a", "turn": "unknown", "parent_agent_id": "head-one-11111111", "workspace_local": true}, {"agent_id": "off", "online": true, "label": "n\u00e9", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "n\u00e9", "turn": "unknown", "parent_agent_id": "head-two-22222222", "workspace_local": false}, {"agent_id": "head-two-22222222", "online": true, "label": "head-two-22222222", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "head", "task_id": "head", "turn": "unknown", "parent_agent_id": "", "workspace_local": false}, {"agent_id": "second", "online": true, "label": "b", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "b", "turn": "running", "parent_agent_id": "head-two-22222222", "workspace_local": false}], "errors": [{"error": "kept"}, {"source": "workspace/head-three", "error": "workspace peer stale or disconnected (receipt_stale 31s)"}], "subagents": [{"agent_id": "other", "pane": "%1"}, {"agent_id": "first", "online": true, "label": "F", "node": "HOST", "workspace_role": "worker", "task_id": "a", "turn": "unknown", "parent_agent_id": "head-one-11111111", "workspace_local": true}, {"agent_id": "second", "online": true, "label": "b", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "b", "turn": "running", "parent_agent_id": "head-two-22222222", "workspace_local": false}, {"agent_id": "off", "online": true, "label": "n\u00e9", "source": "workspace/head-two-22222222", "kind": "agent", "pending": 0, "node": "two", "workspace_role": "worker", "task_id": "n\u00e9", "turn": "unknown", "parent_agent_id": "head-two-22222222", "workspace_local": false}], "sources": [{"source": "workspace/head-four", "kind": "mcp", "state": "ready", "reason": "ready", "reasons": [], "age_s": 0, "local_head": "head-one-11111111", "local_head_online": true}, {"source": "workspace/head-three", "kind": "mcp", "state": "unavailable", "reason": "receipt_stale", "reasons": ["receipt_stale"], "age_s": 31, "local_head": "head-one-11111111", "local_head_online": true}, {"source": "workspace/head-two-22222222", "kind": "mcp", "state": "ready", "reason": "ready", "reasons": [], "age_s": 1, "local_head": "head-one-11111111", "local_head_online": true}], "agent_total": 5, "online_total": 5, "workspace_total": 5, "workspace_partial": true, "workspace_peer_status": "partial", "workspace_workers": 3}"#;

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
    fn remote_rows_are_sanitized_and_bad_replies_refused() {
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

        let long = "x".repeat(4096);
        for (from, to, expected) in [
            ("", "", Ok(true)),
            (r#""agent_total": 1"#, r#""agent_total": 2"#, Ok(false)),
            (r#""sessions": [], "#, "", Ok(false)),
            (
                r#"[{"pane""#,
                r#"[{"tile""#,
                Err("missing observation identity"),
            ),
            (
                r#""online": true"#,
                r#""online": 1"#,
                Err("invalid presence"),
            ),
            (
                r#""sessions": []"#,
                r#""sessions": {}"#,
                Err("invalid observation rows"),
            ),
            (
                r#""errors": []"#,
                r#""errors": 1"#,
                Err("invalid observation"),
            ),
            ("BODY", &long, Err("invalid or oversized observation")),
        ] {
            let text = REMOTE.replace(from, to);
            let content = crate::arr![obj! { "type" => "text", "text" => text }];
            let shown = public_rows(&obj! { "content" => content }, 4096);
            let shown = shown.map(|(_, complete)| complete);
            let expected = expected.map_err(str::to_owned);
            assert_eq!(shown.map_err(|error| error.to_string()), expected, "{from}");
        }
        let refused = reply.with(&obj! { "isError" => true });
        assert!(public_rows(&refused, 4096).is_err());
    }
    const MERGED: &str = r#"{"agents": [{"agent_id": "a", "online": true}, {"agent_id": "a", "online": true, "label": "R", "expires": 1.5, "source": "one/root-relay", "stale": false}, {"agent_id": "a", "online": true, "label": "R", "expires": 1.5, "source": "two/root-relay", "stale": true}], "extra": 1, "sources": [{"source": "l"}, {"source": "one", "kind": "mcp", "state": "ready"}, {"source": "two", "kind": "mcp", "state": "partial"}, {"source": "bad", "kind": "mcp", "state": "unavailable"}, {"source": "no", "kind": "mcp", "state": "unsupported"}], "messages": [{"message_id": "m", "status": "queued", "source": "one", "stale": false}, {"message_id": "m", "status": "queued", "source": "two", "stale": true}], "panes": [{"pane": "%1", "dead": false, "source": "one", "stale": false}, {"pane": "%1", "dead": false, "source": "two", "stale": true}], "sessions": [], "subagents": [{"agent_id": "", "pane": "%2", "online": false, "source": "one", "stale": false}, {"agent_id": "", "pane": "%2", "online": false, "source": "two", "stale": true}], "errors": [{"source": "two", "error": "remote observation incomplete"}, {"source": "bad", "error": "remote observation incomplete"}], "agent_total": 3, "online_total": 2}"#;
}
