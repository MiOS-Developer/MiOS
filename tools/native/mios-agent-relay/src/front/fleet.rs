// AI-hint: Rolling fleet admission and task handoff checks for one witnessed head.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
use super::common::*;
use super::ledger::{canonical, digest, public, worktree_identity, Ledger};
use super::{headctx, ledger, mail, names, relay, review, trust, worker};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{
    cell::Cell,
    collections::{BTreeSet, HashMap, HashSet},
    fs::{File, OpenOptions, TryLockError},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError as Taken},
    time::{Duration, Instant},
};

static NULL: Json = Json::Null;
/// `row.get(key)`
fn get<'a>(row: &'a Json, key: &str) -> &'a Json {
    row.get(key).unwrap_or(&NULL)
}
/// `row[key]`
fn field<'a>(row: &'a Json, key: &str) -> Res<&'a Json> {
    row.get(key)
        .ok_or_else(|| Fail::Other(format!("{key} is missing")))
}
fn word<'a>(row: &'a Json, key: &str) -> Res<&'a str> {
    let value = field(row, key)?.as_str();
    value.ok_or_else(|| Fail::Other(format!("{key} is not text")))
}
fn items<'a>(row: &'a Json, key: &str) -> Res<&'a [Json]> {
    match field(row, key)? {
        Json::List(rows) => Ok(rows),
        _ => fail(format!("{key} is not a list")),
    }
}
fn number(row: &Json, key: &str) -> f64 {
    get(row, key).number().unwrap_or(0.0)
}

static LOCK: Mutex<()> = Mutex::new(());
thread_local! { static HELD: Cell<bool> = const { Cell::new(false) }; }
/// Python's re-entrant _FLEET_LOCK: hold it with `fleet_locked`, which nests on one thread.
pub fn fleet_locked<T>(f: impl FnOnce() -> Res<T>) -> Res<T> {
    hold_fleet(f, || Ok(lock(&LOCK)))
}
/// The same for a caller that holds the receipt store: another holder refuses it, as waiting could never end.
pub fn fleet_try_locked<T>(f: impl FnOnce() -> Res<T>) -> Res<T> {
    hold_fleet(f, || match LOCK.try_lock() {
        Err(Taken::WouldBlock) => blocked("fleet_control_busy"),
        Err(Taken::Poisoned(held)) => Ok(held.into_inner()),
        Ok(held) => Ok(held),
    })
}
fn hold_fleet<T>(
    f: impl FnOnce() -> Res<T>,
    take: impl FnOnce() -> Res<MutexGuard<'static, ()>>,
) -> Res<T> {
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            HELD.set(false);
        }
    }
    if HELD.get() {
        return f();
    }
    let _guard = take()?;
    HELD.set(true);
    let _release = Release;
    f()
}

pub fn fleet_dir() -> PathBuf {
    PathBuf::from("/var/lib/mios/fleet-workflow")
}
/// A root-owned directory that only root can write.
fn check_dir(path: &Path) -> Res<()> {
    let info = std::fs::symlink_metadata(path)?;
    if !info.is_dir() || info.uid() != 0 || info.mode() & 0o022 != 0 {
        return blocked("fleet_directory_unsafe");
    }
    Ok(())
}
/// None when the file or directory DONE looked for is not there.
fn present<T>(done: std::io::Result<T>) -> Res<Option<T>> {
    match done {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        done => Ok(Some(done?)),
    }
}
/// (document, checksum) of a file beneath the fleet directory ROOT, or None when there is none.
/// The coordinator publishes root-owned regular files by atomic rename.
fn read_document(root: &Path, path: &Path) -> Res<Option<(Json, String)>> {
    let mut above: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .collect();
    while let Some(dir) = above.pop() {
        if present(std::fs::symlink_metadata(dir))?.is_none() {
            return Ok(None);
        }
        check_dir(dir)?;
    }
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let Some(file) = present(options.open(path))? else {
        return Ok(None);
    };
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != 0 || info.mode() & 0o022 != 0 {
        return blocked("fleet_document_unsafe");
    }
    let tasks = path.file_name().is_some_and(|name| name == "tasks.json");
    let limit = if tasks { 64 << 20 } else { 1 << 20 };
    let mut raw = Vec::new();
    file.take(limit + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > limit {
        return blocked("fleet_document_too_large");
    }
    let raw = String::from_utf8(raw).map_err(|error| Fail::Other(error.to_string()))?;
    Ok(Some((strict_json(&raw)?, sha256(&raw))))
}
/// A run ID names a directory, so nothing that could leave it is one.
fn run_id(id: &str) -> Res<&str> {
    if !is_id(id) || id.contains("..") {
        return blocked("fleet_run_id_invalid");
    }
    Ok(id)
}
/// (manifest, checksum) of exactly this run: ROOT/runs/ID/tasks.json, or the older ROOT/tasks.json.
fn load_run(root: &Path, id: &str) -> Res<(Json, String)> {
    let runs = root.join("runs");
    let mut own = None;
    run_id(id)?;
    if present(std::fs::symlink_metadata(&runs))?.is_some() {
        check_dir(&runs)?;
        own = read_document(root, &runs.join(id).join("tasks.json"))?;
        if own.as_ref().is_some_and(|run| run.0.s("run_id") != id) {
            return blocked("fleet_manifest_mismatch");
        }
    }
    let older = read_document(root, &root.join("tasks.json"))?;
    match (own, older.filter(|run| run.0.s("run_id") == id)) {
        (Some(_), Some(_)) => blocked("fleet_run_id_duplicate"),
        (Some(run), None) | (None, Some(run)) => Ok(run),
        (None, None) => blocked("fleet_manifest_mismatch"),
    }
}
pub fn fleet_load_run(id: &str) -> Res<(Json, String)> {
    load_run(&fleet_dir(), id)
}
/// Every published manifest with its source: "legacy" for ROOT/tasks.json, then "per_run" by name.
pub(super) fn manifests(root: &Path) -> Res<Vec<(&'static str, Json)>> {
    let mut found = Vec::new();
    if let Some((run, _)) = read_document(root, &root.join("tasks.json"))? {
        run_id(run.s("run_id"))?;
        found.push(("legacy", run));
    }
    let runs = root.join("runs");
    if present(std::fs::symlink_metadata(&runs))?.is_none() {
        return Ok(found);
    }
    check_dir(&runs)?;
    let entries = std::fs::read_dir(&runs)?.map(|entry| Ok(entry?.path()));
    let mut entries = entries.collect::<Res<Vec<PathBuf>>>()?;
    entries.sort();
    for entry in entries {
        let name = entry.file_name().unwrap_or_default().to_string_lossy();
        run_id(&name)?;
        check_dir(&entry)?;
        let Some((run, _)) = read_document(root, &entry.join("tasks.json"))? else {
            continue;
        };
        if run.s("run_id") != name {
            return blocked("fleet_manifest_mismatch");
        }
        if found.iter().any(|(_, other)| other.s("run_id") == name) {
            return blocked("fleet_run_id_duplicate");
        }
        found.push(("per_run", run));
    }
    Ok(found)
}
fn sha256(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let sum = Sha256::digest(text.as_bytes());
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub(super) fn is_revision(text: &str) -> bool {
    matches(r"[0-9a-f]{40}|[0-9a-f]{64}", text)
}

/// Project one authenticated head's shard without any boot dependency.
fn fleet_plan(manifest: &Json, node: &str) -> Res<Json> {
    let (run, release) = (word(manifest, "run_id")?, word(manifest, "release")?);
    let (nodes, tasks) = (field(manifest, "head_nodes")?, field(manifest, "tasks")?);
    let (Json::List(nodes), Json::List(tasks)) = (nodes, tasks) else {
        return blocked("fleet_manifest_mismatch");
    };
    let names: BTreeSet<&str> = nodes.iter().filter_map(Json::as_str).collect();
    if !is_id(run) || !is_revision(release) || !names.contains(node) {
        return blocked("fleet_manifest_mismatch");
    }
    if nodes.iter().any(|name| name.as_str().is_none()) {
        return fail("a head node is not text");
    }
    let mut ids = BTreeSet::new();
    for task in tasks {
        ids.insert(word(task, "id")?);
    }
    if names.len() != nodes.len()
        || !names.iter().all(|name| is_id(name))
        || tasks.is_empty()
        || ids.len() != tasks.len()
    {
        return blocked("fleet_manifest_mismatch");
    }
    let mut assigned = Vec::new();
    for task in tasks {
        let (id, owner) = (word(task, "id")?, field(task, "node")?.as_str());
        if !is_id(id) || !owner.is_some_and(|owner| names.contains(owner)) {
            return blocked("fleet_task_invalid");
        }
        let mut parts = [""; 3];
        for (part, key) in parts.iter_mut().zip(["title", "scope", "task"]) {
            *part = field(task, key)?.as_str().unwrap_or_default();
            if part.trim().is_empty() || part.contains('\0') {
                return blocked("fleet_task_invalid");
            }
        }
        let brief = format!("{}\nOwned scope: {}\n{}", parts[0], parts[1], parts[2]);
        if brief.len() > 16384 {
            return blocked("fleet_brief_too_long");
        }
        let worktree = task.get("worktree").map_or(Some("auto"), Json::as_str);
        let Some(worktree) = worktree.filter(|path| {
            *path == "auto"
                || path.starts_with('/')
                    && !path.contains('\0')
                    && !path.split('/').any(|part| part == "..")
        }) else {
            return blocked("fleet_task_invalid");
        };
        if owner == Some(node) {
            let key = &digest(&arr![run, id])[..32];
            let worker = match get(task, "worker_id") {
                named if named.truthy() => word(task, "worker_id")?.to_owned(),
                _ => format!("fleet-w-{key}"),
            };
            if !is_id(&worker) {
                return blocked("fleet_task_invalid");
            }
            assigned.push(obj! {
                "task_id" => id, "request_id" => format!("fleet-r-{key}"), "worker_id" => worker,
                "task" => brief, "revision" => release, "worktree" => worktree,
            });
        }
    }
    Ok(obj! {
        "state" => "ready", "run_id" => run, "node" => node, "release" => release,
        "assignments" => assigned,
    })
}

/// Validate one explicit, reviewed transition. A claim alone is not dispatch.
/// REGISTRY is what `fleet_registry_state` returns. False: this exact handoff already happened.
pub fn handoff_check(
    row: &Json,
    ctx: &Json,
    item: &Json,
    registry: &Json,
    relay: &Json,
    now: f64,
    allow_claim: bool,
) -> Res<Json> {
    let fields = [
        "launch_id",
        "worker_id",
        "from_task_id",
        "task_id",
        "report_id",
    ];
    let sized = |key: &&str| {
        let value = item.get(key).and_then(Json::as_str);
        value.is_some_and(|text| (1..=256).contains(&text.chars().count()))
    };
    if item.rows().len() != fields.len() || !fields.iter().all(sized) {
        return blocked("invalid_handoff");
    }
    if !row.truthy()
        || !headctx::matches_head(row, ctx)
        || get(row, "launch_id") != get(item, "launch_id")
        || get(row, "worker_id") != get(item, "worker_id")
        || !get(ctx, "visible").truthy()
    {
        return blocked("handoff_workspace_changed");
    }
    if row.is_true("adopted") {
        return blocked("adopted_lane_not_dispatchable");
    }
    let (head, worker) = (word(row, "head_id")?, word(row, "worker_id")?);
    let agents = field(relay, "agents")?;
    for agent in [get(agents, head), get(agents, worker)] {
        if number(agent, "expires") <= now
            || get(agent, "closed").truthy()
            || get(agent, "paused").truthy()
        {
            return blocked("handoff_lease_unavailable");
        }
    }
    if get(agents, worker).s("parent_agent_id") != head {
        return blocked("handoff_parent_changed");
    }
    let current = row.get("current_task_id").unwrap_or(field(row, "task_id")?);
    let target = get(item, "task_id");
    let (eligible, tasks) = registry_parts(registry)?;
    let task = get(tasks, item.s("task_id"));
    let owner = get(task, "owner");
    fn holder(task: &Json) -> Option<&Json> {
        Some(get(task, "owner")).filter(|owner| owner.truthy())
    }
    let holds = get(tasks, current.as_str().unwrap_or_default()).s("status");
    if get(row, "paused").truthy()
        || matches!(
            holds,
            "paused" | "suspended" | "blocked" | "ownership_conflict"
        )
        || task.s("status") != "pending"
        || !(owner.as_str() == Some(worker) || (allow_claim && !owner.truthy()))
        || !eligible
            .iter()
            .any(|t| get(t, "id") == target && holder(t) == holder(task))
    {
        return blocked("handoff_claim_unavailable");
    }
    if owner.as_str() == Some(worker)
        && row.s("handoff_digest") == digest(item)
        && current == target
    {
        return Ok(Json::Bool(false));
    }
    if !matches!(get(row, "native_goal"), Json::Null) && row.s("native_goal") != "complete" {
        return blocked("handoff_prior_goal_unresolved");
    }
    if current != get(item, "from_task_id") || current == target {
        return blocked("handoff_prior_changed");
    }
    let report = item.s("report_id");
    let reviewed = row.s("execution") == "interactive" || report.starts_with("review-");
    let pid = get(row, "cli_pid");
    if reviewed {
        let task = get(tasks, current.as_str().unwrap_or_default());
        match review::release_witness(row, ctx, task, relay, now, None) {
            Err(why) => return blocked(why),
            Ok(seen) if seen.s("receipt_id") != report => {
                return blocked("handoff_report_required")
            }
            Ok(_) => {}
        }
    } else if row.s("state") != "cli_started"
        || row.s("headless_status") != "waiting"
        || row.s("execution") != "headless"
        || !get(row, "mcp_verified").truthy()
        || get(row, "verified_reviewer_pid") != pid
        || get(row, "handoff_capable_pid") != pid
    {
        return blocked("handoff_worker_not_idle");
    }
    let messages = items(relay, "messages")?;
    if messages
        .iter()
        .any(|m| m.s("to") == worker && m.s("status") == "queued")
    {
        return blocked("handoff_mail_pending");
    }
    // A damaged receipt must refuse, not pass for one that was never handed any work.
    let since = row.get("handoff_at").unwrap_or(&Json::Int(0)).number();
    let since = since.ok_or_else(|| Fail::Other("handoff_at is not a number".into()))?;
    if get(row, "handoff_message_id").truthy() {
        for key in DISPATCH_KEYS.iter().chain(&["handoff_at"]) {
            field(row, key)?;
        }
    }
    let evidence = handoff_delivery(row, messages);
    if evidence.truthy() && !handoff_goal_verified(row, &evidence) {
        return blocked("handoff_goal_unverified");
    }
    let automatic = ["attached-", "startup-", "review-"];
    if reviewed {
        return Ok(Json::Bool(true));
    }
    if automatic.iter().any(|prefix| report.starts_with(prefix))
        || !messages.iter().any(|m| {
            m.s("from") == worker
                && m.s("to") == head
                && m.s("message_id") == report
                && m.s("status") == "received"
                && number(m, "created") > since
        })
    {
        return blocked("handoff_report_required");
    }
    Ok(Json::Bool(true))
}

/// "legacy", "exact" or "unsupported".
pub fn goal_dispatch_mode(row: &Json) -> Json {
    let protocol = get(row, "goal_dispatch_protocol");
    let bound = row
        .int("cli_pid")
        .is_some_and(|pid| pid > 0 && row.int("goal_dispatch_pid") == Some(pid));
    if !bound || !protocol.truthy() {
        "legacy"
    } else if protocol.as_str() == Some(names::GOAL_DISPATCH_PROTOCOL) {
        "exact"
    } else {
        "unsupported"
    }
    .to_json()
}
/// ROW as it must be stored: with its exact message ID, or without one for a still-running old
/// adapter, which cannot report that ID back.
pub fn bind_dispatch_mode(row: &Json) -> Res<Json> {
    let mut row = row.clone();
    match goal_dispatch_mode(&row).as_str() {
        Some("unsupported") => return blocked("handoff_goal_protocol_unsupported"),
        Some("exact") => row.put("handoff_message_id", handoff_message_id(&row)),
        _ => drop(row.take("handoff_message_id")),
    }
    Ok(row)
}
/// Why this worker cannot take work now, or null.
pub fn worker_refill_blocker(
    row: &Json,
    agent: &Json,
    task: &Json,
    inbox: &Json,
    now: f64,
) -> Json {
    let queued = match inbox {
        Json::List(mail) => mail.iter().any(|m| m.s("status") == "queued"),
        _ => false,
    };
    let pid = row.int("cli_pid");
    // A client people type into reports no turns; its own use of the relay is its proof.
    let interactive = row.s("execution") == "interactive";
    let verified = pid.is_some()
        && if interactive {
            let cli = arr![pid, row.int("cli_start"), row.get("generation")];
            row.int("cli_start").is_some()
                && row.s("interactive_mcp_evidence") == "context_receive_send_observed"
                && *get(row, "interactive_mcp_cli") == cli
        } else {
            get(row, "mcp_verified").truthy() && row.int("handoff_capable_pid") == pid
        };
    if get(agent, "parent_agent_id") != get(row, "head_id")
        || get(agent, "closed").truthy()
        || number(agent, "expires") <= now
    {
        "lease_unavailable"
    } else if get(agent, "paused").truthy()
        || get(row, "paused").truthy()
        || matches!(task.s("status"), "paused" | "suspended")
    {
        "paused"
    } else if row.s("state") != "cli_started" {
        "adapter_not_started"
    } else if !verified {
        "adapter_unverified"
    } else if !interactive && row.s("headless_status") == "running" {
        "running"
    } else if goal_dispatch_mode(row).as_str() == Some("unsupported") {
        "unsupported_goal_protocol"
    } else if {
        let goal = row.s("native_goal");
        matches!(
            goal.strip_prefix("goal_dispatch_deferred_").unwrap_or(goal),
            "paused" | "blocked" | "usageLimited" | "budgetLimited"
        )
    } {
        "native_goal_blocked"
    } else if !interactive && row.s("headless_status") != "waiting" {
        "adapter_not_waiting"
    } else if queued {
        "unread_mail"
    } else {
        return Json::Null;
    }
    .to_json()
}
const DISPATCH_KEYS: [&str; 6] = [
    "generation",
    "head_id",
    "worker_id",
    "launch_id",
    "current_task_id",
    "handoff_digest",
];
pub fn handoff_message_id(row: &Json) -> Json {
    let bound = DISPATCH_KEYS.map(|key| get(row, key));
    Json::Str(format!("dispatch-{}", &digest(&bound.to_json())[..44]))
}
/// Exact mailbox evidence, or null; absence cannot prove a send never ran.
pub fn handoff_delivery(row: &Json, messages: &[Json]) -> Json {
    let id = get(row, "handoff_message_id");
    if !id.truthy() || *id != handoff_message_id(row) {
        return Json::Null;
    }
    let mut found = messages.iter().filter(|m| {
        get(m, "message_id") == id
            && get(m, "from") == get(row, "head_id")
            && get(m, "to") == get(row, "worker_id")
            && number(m, "created") >= number(row, "handoff_at")
    });
    let state = match (found.next(), found.next()) {
        (Some(only), None) => only.s("status"),
        _ => "",
    };
    let known = matches!(state, "queued" | "received");
    obj! { "message_id" => id, "state" => if known { state } else { "unconfirmed" } }
}
pub fn handoff_goal_verified(row: &Json, evidence: &Json) -> bool {
    let intent = get(row, "goal_dispatch");
    evidence.s("state") == "received"
        && get(intent, "message_id") == get(evidence, "message_id")
        && get(intent, "task_id") == get(row, "current_task_id")
        && get(intent, "thread_id") == get(row, "resume_chat")
        && intent.s("state") == "verified"
}

/// The authenticated head's primary checkout, shared by its worktrees:
/// the first configured checkout that has the head worktree's Git common dir.
pub fn fleet_registry(ctx: &Json) -> Res<PathBuf> {
    registry_in(ctx, &*config()?, &account_home())
}
fn registry_in(ctx: &Json, data: &Json, home: &Path) -> Res<PathBuf> {
    let common = worktree_identity(word(ctx, "head_worktree")?)?.1;
    let checkouts = trust::configured_checkouts(data, &home.to_string_lossy());
    if checkouts.is_empty() {
        // Say why there are none: only a valid table without repositories is a mismatch.
        let trees = data.at("mcp.tmux.workspace.worktrees").filter(|t| {
            ["root", "base_repos", "base_fallback"]
                .iter()
                .all(|k| t.has(k))
        });
        let Some(trees) = trees else {
            return blocked("missing [mcp.tmux.workspace.worktrees]");
        };
        if *get(trees, "base_repos") != Json::List(Vec::new())
            || trees.s("root").is_empty()
            || trees.s("base_fallback").is_empty()
        {
            return blocked("invalid [mcp.tmux.workspace.worktrees]");
        }
    }
    checkouts
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .find(|root| worktree_identity(&root.to_string_lossy()).is_ok_and(|id| id.1 == common))
        .ok_or_else(|| Fail::Blocked("fleet_registry_mismatch".into()))
}
pub fn fleet_task(root: &Path, args: &[&str]) -> Res<String> {
    let root = root.to_string_lossy();
    let argv = [&["/usr/bin/mios-task"], args, &["--root", &root]].concat();
    output(&argv, Duration::from_secs(30))
        .map_err(|_| Fail::Blocked("fleet_task_store_unavailable".into()))
}
/// Take exactly this task for this worker, or fail.
pub fn claim_args<'a>(task: &'a str, worker: &'a str) -> [&'a str; 4] {
    ["claim", task, worker, "--exact"]
}
/// Estimate effort from canonical size, preserving registry order on ties.
pub fn roadmap_cost(task: &Json) -> Json {
    let (unlinked, size, priority) = cost(task);
    arr![unlinked, size, priority]
}
fn cost(task: &Json) -> (bool, i64, &str) {
    let linked = ["goal", "epic"].iter().any(|key| match get(task, key) {
        Json::Str(text) => !text.trim().is_empty(),
        other => other.truthy(),
    });
    let size = match task.s("size") {
        "S" => 0,
        "M" => 1,
        "L" => 2,
        "XL" => 3,
        _ => 4,
    };
    let priority = Some(task.s("priority")).filter(|text| !text.is_empty());
    (!linked, size, priority.unwrap_or("Z"))
}

/// `[eligible, rows]`: the open tasks in roadmap order, and a dict of every task by ID.
pub fn fleet_registry_state(root: &Path) -> Res<Json> {
    registry_state(root, root, None)
}
/// The same for SOURCE, a worktree of ROOT: a claim or a closed task in either one counts. A damaged
/// peer roster refuses the read; with ISSUES it is named there and no task is open.
pub fn registry_state(root: &Path, source: &Path, issues: Option<&mut Vec<String>>) -> Res<Json> {
    let mut rows = stored_rows(source)?;
    let taken = match source == root {
        true => HashSet::new(),
        false => merge_rows(&mut rows, stored_rows(root)?),
    };
    let config = config()?;
    let place = need(&config, "mcp.agents")?;
    let directory = match env("MIOS_AGENT_RELAY_STATE") {
        Some(path) => PathBuf::from(path),
        None => env("XDG_STATE_HOME")
            .map_or_else(|| home().join(".local/state"), PathBuf::from)
            .join(word(place, "state_directory")?),
    };
    let (rosters, damaged) = mail::rosters(&directory, None);
    let mut ready = Vec::new();
    match (damaged.first(), issues) {
        (None, _) => {
            // The task tool applies overrides, dependency edges, priority and non-epic filtering.
            let next = fleet_task(source, &["next", "--json", "--limit", "5000"])?;
            let Json::List(mut eligible) = strict_json(&next)? else {
                return fail("the task tool did not answer with a list");
            };
            eligible.retain(|task| !taken.contains(task.s("id")));
            ready = mail::exclude_peer_claims(eligible, &rows, &rosters);
        }
        (_, Some(issues)) => issues.extend(damaged),
        (Some(name), None) => return blocked(name),
    }
    let rows = rows
        .into_iter()
        .map(|row| Ok((word(&row, "id")?.to_owned(), row)))
        .collect::<Res<Vec<_>>>()?;
    // Rank only eligible work, using full records after operator overrides.
    let by_id: HashMap<&str, &Json> = rows.iter().map(|(id, row)| (id.as_str(), row)).collect();
    ready.sort_by_cached_key(|item| {
        let (unlinked, size, priority) = cost(by_id.get(item.s("id")).copied().unwrap_or(item));
        (unlinked, size, priority.to_owned())
    });
    Ok(arr![Json::List(ready), Json::Dict(rows)])
}
/// Statuses of the primary checkout that a worktree's own, older row may not hide.
#[rustfmt::skip]
const STOPPED: [&str; 5] = ["paused", "suspended", "blocked", "cancelled", "canceled"];
/// Puts what the primary checkout knows into a worktree's ROWS. Returns the tasks nobody may take.
fn merge_rows(rows: &mut Vec<Json>, primary: Vec<Json>) -> HashSet<String> {
    let places = rows.iter().enumerate();
    let places: HashMap<String, usize> = places.map(|(at, r)| (r.s("id").to_owned(), at)).collect();
    let mut taken = HashSet::new();
    for prior in primary {
        let (id, owner, status) = (prior.s("id"), prior.s("owner"), prior.s("status"));
        let row = places.get(id).map(|at| &mut rows[*at]);
        let held = !owner.is_empty() && row.as_ref().is_some_and(|row| row.s("owner") != owner);
        if row.is_none() || held || status != "pending" {
            taken.insert(id.to_owned());
        }
        match row {
            None => rows.push(prior),
            Some(row) if held && row.s("owner").is_empty() => *row = prior,
            Some(row) if held => {
                *row = prior.with(&obj! { "status" => "ownership_conflict", "owner" => "" })
            }
            Some(row) if STOPPED.contains(&status) => row.put("status", status),
            _ => {}
        }
    }
    taken
}
/// The task tool omits completed and claimed records, so receipts are reconciled against the store itself.
pub(super) fn stored_rows(root: &Path) -> Res<Vec<Json>> {
    let read = |name: &str| std::fs::read_to_string(root.join(name));
    task_rows(&read("tasks.jsonl")?, &read("TASKS.md")?)
}
/// The store's records in file order, one per ID, with the overrides block of TASKS.md applied.
fn task_rows(store: &str, doc: &str) -> Res<Vec<Json>> {
    let mut rows: Vec<Json> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for line in store.lines().filter(|line| !line.trim().is_empty()) {
        let row = strict_json(line)?;
        let id = word(&row, "id")?.to_owned();
        match by_id.get(&id) {
            Some(&at) => rows[at] = row,
            None => {
                by_id.insert(id, rows.len());
                rows.push(row);
            }
        }
    }
    let mut by_number = HashMap::new();
    for (at, row) in rows.iter().enumerate() {
        let number = match field(row, "number")? {
            Json::Str(text) => text.clone(),
            other => other.dumps(false, true),
        };
        by_number.insert(format!("task_{number}"), at);
    }
    let section = doc
        .split_once("<!-- overrides:begin -->")
        .ok_or("TASKS.md has no overrides block")?
        .1;
    let section = section
        .split_once("<!-- overrides:end -->")
        .map_or(section, |parts| parts.0);
    for line in section.lines() {
        let line = line.trim();
        let line = line.strip_prefix("- ").unwrap_or(line).trim_start();
        if !line.starts_with('{') {
            continue;
        }
        let mut change = strict_json(line)?;
        let id = change.take("id").ok_or("an override has no id")?;
        let id = id.as_str().unwrap_or_default();
        let at = *by_id
            .get(id)
            .or_else(|| by_number.get(id))
            .ok_or_else(|| Fail::Other(format!("an override names unknown task {id}")))?;
        rows[at] = std::mem::replace(&mut rows[at], Json::Null).with(&change);
    }
    Ok(rows)
}
fn registry_parts(registry: &Json) -> Res<(&[Json], &Json)> {
    match registry {
        Json::List(parts) => match &parts[..] {
            [Json::List(eligible), rows] => Ok((eligible, rows)),
            _ => fail("malformed task registry"),
        },
        _ => fail("malformed task registry"),
    }
}

/// Bound each page by the free slots of a head of GENERATION and the MCP context budget. EXTRA live
/// receipts share a task with the one the plan shows.
fn fleet_window(
    mut plan: Json,
    manifest: &Json,
    registry: &Json,
    generation: &str,
    extra: usize,
) -> Res<Json> {
    let (eligible, rows) = registry_parts(registry)?;
    let rows: HashMap<&str, &Json> = rows.rows().iter().map(|r| (r.0.as_str(), &r.1)).collect();
    let quota = match plan.int("target") {
        Some(quota) if (1..=64).contains(&quota) => quota as usize,
        _ => return blocked("fleet_target_out_of_range"),
    };
    let assignments = plan.take("assignments").unwrap_or(Json::Null);
    let Json::List(assignments) = &assignments else {
        return fail("the plan has no assignments");
    };
    let (mut scopes, mut harness) = (HashMap::new(), BTreeSet::new());
    for task in items(manifest, "tasks")? {
        let (id, scope) = (word(task, "id")?, word(task, "scope")?);
        scopes.insert(id, scope.trim().to_lowercase());
        if matches(
            r"(?is).*(?:mios[-_](?:agent[-_]relay|worker[-_]launch|mcp[-_]server|workspace)|tmux[-_]mcp|workspace (?:dispatch|supervision)|agent harness|head pane).*",
            &format!("{} {scope}", task.s("title")),
        ) {
            harness.insert(id);
        }
    }
    let scope_of = |id: &str| scopes.get(id).map_or("", String::as_str);
    let (mut active, mut recovery, mut open) = (Vec::new(), Vec::new(), HashMap::new());
    let (mut occupied, mut done) = (BTreeSet::new(), 0);
    for assignment in assignments {
        let id = word(assignment, "task_id")?;
        let row = *rows
            .get(id)
            .ok_or_else(|| Fail::Other(format!("{id} is not in the task store")))?;
        let reviewed = matches!(field(row, "status")?.as_str(), Some("completed" | "done"))
            && match get(row, "verification_evidence") {
                Json::Str(text) => !text.trim().is_empty(),
                other if !other.truthy() => false,
                _ => return fail("verification_evidence is not text"),
            };
        let receipt = assignment.get("receipt");
        if receipt.is_none() {
            open.insert(id, assignment);
        }
        done += usize::from(reviewed);
        if let Some(receipt) = receipt {
            let live = !matches!(receipt.s("state"), "exited" | "blocked" | "outcome_unknown");
            // A worker an earlier head left running holds its place even after its task is done.
            let earlier = !["", generation].contains(&receipt.s("generation"));
            if !reviewed || live && earlier && !generation.is_empty() {
                occupied.insert(scope_of(id));
                let entry = obj! { "task_id" => id, "receipt" => receipt };
                (if live { &mut active } else { &mut recovery }).push(entry);
            }
        } else if !reviewed && row.get("owner") == assignment.get("worker_id") {
            recovery.push(obj! {
                "task_id" => id, "owner" => row.get("owner"), "blocker" => "claim_without_receipt",
            });
            occupied.insert(scope_of(id));
        }
    }
    let mut pending: Vec<(&str, &Json)> = Vec::new();
    for row in eligible {
        let id = word(row, "id")?;
        if let Some(assignment) = open.get(id) {
            let owned = rows.get(id).is_some_and(|row| get(row, "owner").truthy());
            if !owned && !get(row, "owner").truthy() {
                pending.push((id, assignment));
            }
        }
    }
    if quota > 1
        && !active
            .iter()
            .any(|entry| harness.contains(entry.s("task_id")))
    {
        let first = pending
            .iter()
            .position(|(id, _)| harness.contains(id) && !occupied.contains(scope_of(id)));
        if let Some(at) = first {
            pending[..=at].rotate_right(1);
        }
    }
    let (mut offered, mut budget) = (Vec::new(), 24576);
    for (id, assignment) in &pending {
        if offered.len() + active.len() + extra >= quota {
            break;
        }
        let size = canonical(assignment).len();
        if occupied.contains(scope_of(id)) || (size > budget && !offered.is_empty()) {
            continue;
        }
        offered.push(*assignment);
        occupied.insert(scope_of(id));
        budget = budget.saturating_sub(size);
    }
    let counts = (active.len() + extra, recovery.len());
    active.truncate(12);
    recovery.truncate(12);
    Ok(plan.with(&obj! {
        "target" => quota, "active_count" => counts.0, "recovery_count" => counts.1,
        "eligible_count" => pending.len(), "verified_count" => done,
        "assignments" => offered, "active" => active, "recovery" => recovery,
    }))
}

/// A started run: run_id, generation, target, agent, head_id, node, checksum, baseline.
struct Run {
    data: Json,
    tasks: BTreeSet<String>,
    /// The checkouts its manifest names.
    worktrees: BTreeSet<String>,
    stopped: Mutex<bool>,
    stop: Condvar,
}
impl Run {
    fn new(data: Json) -> Run {
        Run {
            data,
            tasks: BTreeSet::new(),
            worktrees: BTreeSet::new(),
            stopped: Mutex::new(false),
            stop: Condvar::new(),
        }
    }
    fn id(&self) -> &str {
        self.data.s("run_id")
    }
    fn end(&self) {
        *lock(&self.stopped) = true;
        self.stop.notify_all();
    }
    /// True once the run is told to stop, after LIMIT at most.
    fn wait(&self, limit: Duration) -> bool {
        let held = self
            .stop
            .wait_timeout_while(lock(&self.stopped), limit, |stopped| !*stopped);
        *held.unwrap_or_else(|error| error.into_inner()).0
    }
    fn stopping(&self) -> bool {
        *lock(&self.stopped)
    }
}
struct Fleet {
    /// By start, the latest last. A stopped run stays until its thread has let go of it.
    runs: Vec<Arc<Run>>,
    /// How the last run of each ID ended.
    last: Vec<(String, Json)>,
}
static FLEET: Mutex<Fleet> = Mutex::new(Fleet {
    runs: Vec::new(),
    last: Vec::new(),
});
/// The runs still admitting, or the latest one while it stops: until it has, no head may think itself idle.
fn active_runs() -> Vec<Arc<Run>> {
    let runs = lock(&FLEET).runs.clone();
    let mut active = runs.clone();
    active.retain(|run| !run.stopping());
    active.extend(runs.last().filter(|run| run.stopping()).cloned());
    active
}

/// Whether no run is at work in this server.
pub fn no_active_run() -> bool {
    active_runs().is_empty()
}

/// Permit local integrations descending from the witnessed source, never a divergent branch.
pub fn fleet_revision(ctx: &Json, baseline: &str) -> Res<String> {
    let worktree = word(ctx, "head_worktree")?;
    let revision = worktree_identity(worktree)?.0;
    if !is_revision(baseline) {
        return blocked("fleet_manifest_mismatch");
    }
    if revision != baseline {
        let mut git = Command::new("git");
        git.args(["--no-replace-objects", "-C", worktree, "merge-base"])
            .args(["--is-ancestor", baseline, &revision])
            .stdin(Stdio::null());
        if capture(git, None, Duration::from_secs(5))?.code != 0 {
            return blocked("fleet_head_revision_or_visibility");
        }
    }
    Ok(revision)
}
/// The head's node and registry checkout.
pub(super) fn fleet_identity(ctx: &Json, manifest: &Json, data: &Json) -> Res<(String, PathBuf)> {
    let node = word(field(data, "shared_login")?, "machine")?;
    let mut nodes = BTreeSet::new();
    for task in items(manifest, "tasks")? {
        nodes.insert(field(task, "node")?.as_str());
    }
    let heads = manifest.list("head_nodes").iter().map(Json::as_str);
    let heads: BTreeSet<Option<&str>> = heads.collect();
    if !heads.contains(&Some(node)) || heads != nodes {
        return blocked("fleet_head_node_unverified");
    }
    if !get(ctx, "visible").truthy() || !get(ctx, "head_worktree").truthy() {
        return blocked("fleet_head_revision_or_visibility");
    }
    Ok((node.into(), registry_in(ctx, data, &account_home())?))
}
/// This run's data when CTX, CHECKSUM and AGENT are the ones it was started with.
pub fn fleet_authorized(ctx: &Json, checksum: &str, agent: Option<&str>, id: &str) -> Res<Json> {
    match active_runs().iter().find(|run| run.id() == id) {
        Some(run)
            if !run.stopping()
                && run.data.s("checksum") == checksum
                && get(ctx, "generation") == get(&run.data, "generation")
                && get(ctx, "head_id") == get(&run.data, "head_id")
                && agent.is_none_or(|agent| agent == run.data.s("agent")) =>
        {
            Ok(run.data.clone())
        }
        _ => blocked("fleet_explicit_start_required"),
    }
}
/// Prove TOKEN is the head's live relay lease; the relay's inbox answer.
pub fn fleet_lease(ctx: &Json, token: &str) -> Res<Json> {
    let head = get(ctx, "head_id");
    let request = obj! { "agent_id" => head, "token" => token };
    match relay::agent_relay_call("mios_agent_receive", &request) {
        Ok(reply) if get(&reply, "agent_id") == head => Ok(reply),
        _ => blocked("head_relay_auth_required"),
    }
}

/// One round of admissions. Some(state) ends the run.
fn fleet_tick(run: &Run, token: &str) -> Res<Option<&'static str>> {
    let ctx = headctx::head_context(true)?;
    if ["head_id", "generation"]
        .iter()
        .any(|key| get(&ctx, key) != get(&run.data, key))
    {
        return blocked("stale_generation");
    }
    let witnessed = verified_workspace().as_deref() == Some("workspace_head");
    let token = current_lease(&ctx, token, witnessed, fleet_lease)?;
    let page = fleet_page(&ctx, None, Some(run.id()))?.unwrap_or(Json::Null);
    admit_page(run, &page, &token, |request| {
        worker::call(names::LAUNCH, request)
    })
}
/// The head's lease now, which PROVE accepts: compaction may have renewed it since refill started.
fn current_lease(
    ctx: &Json,
    token: &str,
    witnessed: bool,
    prove: impl Fn(&Json, &str) -> Res<Json>,
) -> Res<String> {
    if !witnessed {
        prove(ctx, token)?;
        return Ok(token.to_owned());
    }
    let part = |key| word(ctx, key).map(str::to_owned);
    let head = (
        part("head_id")?,
        part("generation")?,
        part("socket")?,
        part("head_pane")?,
    );
    let held = lock(&mail::HEAD_LEASES).get(&head).cloned();
    let Some(held) = held else {
        return blocked("head_registration_required");
    };
    prove(ctx, &held)?;
    Ok(held)
}
/// LAUNCH each task the page offers until the run is stopped. Some(state) ends the run.
fn admit_page(
    run: &Run,
    page: &Json,
    token: &str,
    mut launch: impl FnMut(&Json) -> Json,
) -> Res<Option<&'static str>> {
    if page.s("state") != "ready" {
        let why = page.get("blocker").and_then(Json::as_str);
        return blocked(why.unwrap_or("fleet_explicit_start_required"));
    }
    let offered = page.list("assignments");
    if offered.is_empty() && page.int("active_count") == Some(0) {
        let settled = page.int("recovery_count") == Some(0);
        return Ok(Some(if settled {
            "quiescent"
        } else {
            "recovery_required"
        }));
    }
    let starting = |reply: &Json| matches!(reply.s("state"), "admitted" | "bootstrapping");
    for task in offered {
        if run.stopping() {
            return Ok(Some("stopped"));
        }
        let request = task.clone().with(&obj! {
            "head_token" => token, "agent" => get(&run.data, "agent"),
            "generation" => get(&run.data, "generation"),
        });
        let mut reply = launch(&request);
        if starting(&reply) && get(&reply, "launch_id").truthy() {
            let deadline = Instant::now() + Duration::from_secs(30);
            let store = headctx::ledger(None)?;
            while starting(&reply) {
                if run.wait(Duration::from_millis(200)) {
                    return Ok(Some("stopped"));
                }
                if Instant::now() >= deadline {
                    return blocked("worker_bootstrap_timeout");
                }
                let row = store.get(word(&reply, "launch_id")?)?;
                reply = public(&row.ok_or("the launch receipt is gone")?);
            }
        }
        if matches!(reply.s("state"), "blocked" | "outcome_unknown") {
            let why = Some(reply.s("blocker")).filter(|code| !code.is_empty());
            return blocked(why.unwrap_or("fleet_admission_uncertain"));
        }
    }
    Ok(None)
}
/// Refill until the run is stopped or cannot go on; HELD is the run's lock on the ledger.
fn fleet_refill(run: Arc<Run>, token: String, held: File) {
    let rounds = || -> Res<&'static str> {
        while !run.stopping() {
            if let Some(state) = fleet_tick(&run, &token)? {
                return Ok(state);
            }
            let config = headctx::settings()?;
            let every = need(&config, "mcp.tmux.workspace.dispatch.head_interval_s")?;
            let every = match every {
                Json::Int(seconds) => Some(*seconds),
                _ => None,
            };
            match every.and_then(|seconds| u64::try_from(seconds).ok()) {
                Some(seconds) if seconds > 0 => run.wait(Duration::from_secs(seconds)),
                _ => return blocked("invalid_fleet_refill_interval"),
            };
        }
        Ok("stopped")
    };
    // A panic must not leave the run marked active: this head could never start another.
    let mut status = match catch_unwind(AssertUnwindSafe(rounds)) {
        Ok(Ok(state)) => obj! { "state" => state },
        Ok(Err(Fail::Blocked(code))) => obj! { "state" => "blocked", "blocker" => code },
        _ => obj! { "state" => "blocked", "blocker" => "fleet_refill_failed" },
    };
    for key in ["run_id", "head_id"] {
        status.put(key, get(&run.data, key));
    }
    let _ = fleet_locked(|| {
        let mut fleet = lock(&FLEET);
        if fleet.runs.iter().any(|now| Arc::ptr_eq(now, &run)) {
            fleet.runs.retain(|now| !Arc::ptr_eq(now, &run));
            fleet.last.retain(|(id, _)| id != run.id());
            fleet.last.push((run.id().to_owned(), status));
        }
        drop(held);
        Ok(())
    });
}

pub fn fleet_control(ctx: &Json, name: &str, args: &Json) -> Res<Json> {
    let starting = name == names::START;
    let mut fields = vec!["generation", "run_id", "head_token"];
    if starting {
        fields.extend(["agent", "instruction"]);
    }
    if args.rows().len() != fields.len() + usize::from(starting)
        || starting != args.has("target")
        || !fields.iter().all(|key| get(args, key).as_str().is_some())
    {
        return blocked("invalid_fleet_arguments");
    }
    let token = args.s("head_token");
    if !(32..=256).contains(&token.chars().count())
        || get(ctx, "generation") != get(args, "generation")
    {
        return blocked("fleet_lease_or_generation_invalid");
    }
    if headctx::find_worker()?.is_some() {
        return blocked("not_workspace_head");
    }
    fleet_lease(ctx, token)?;
    fleet_locked(|| {
        if name == names::STOP {
            return stop_run(ctx, args);
        }
        let config = headctx::settings()?;
        let run = planned_run(ctx, args, &fleet_dir(), &config)?;
        harness_ready(args.s("agent"), &config)?;
        let most = most_workers(&config)?;
        begin_run(run, token, &headctx::ledger(None)?, most, fleet_refill)
    })
}
fn stop_run(ctx: &Json, args: &Json) -> Res<Json> {
    let fleet = lock(&FLEET);
    match fleet.runs.iter().find(|run| run.id() == args.s("run_id")) {
        Some(run)
            if get(&run.data, "head_id") == get(ctx, "head_id")
                && get(&run.data, "generation") == get(ctx, "generation") =>
        {
            run.end();
            Ok(obj! {
                "state" => "stopping", "run_id" => get(args, "run_id"),
                "workers_detached" => false,
            })
        }
        _ => blocked("fleet_run_not_owned"),
    }
}
/// The workers all runs of a head may have together.
fn most_workers(config: &Json) -> Res<i64> {
    let slots = need(config, "mcp.tmux")?.int("max_slots");
    Ok(slots.unwrap_or(0).min(64))
}
/// The run once the human's words, the target and the fleet published in ROOT allow it.
fn planned_run(ctx: &Json, args: &Json, root: &Path, config: &Json) -> Res<Run> {
    // Natural-language intent belongs to the head's human conversation. A
    // manifest, boot, relay registration, context read or timer is never consent.
    let instruction = args.s("instruction");
    if !(1..=4096).contains(&instruction.trim().len()) || instruction.contains('\0') {
        return blocked("fleet_human_instruction_required");
    }
    // The launch refuses a bound that is not an integer, and by then the task is claimed.
    let most = most_workers(config)?;
    if !args.int("target").is_some_and(|n| (1..=most).contains(&n)) {
        return blocked("fleet_target_out_of_range");
    }
    let (manifest, checksum) = load_run(root, args.s("run_id"))?;
    let node = fleet_identity(ctx, &manifest, config)?.0;
    let plan = fleet_plan(&manifest, &node)?;
    let revision = fleet_revision(ctx, word(&manifest, "release")?)?;
    let mut data = Json::Dict(Vec::new());
    for key in ["run_id", "generation", "target", "agent"] {
        data.put(key, get(args, key));
    }
    let every = |rows: &[Json], key| rows.iter().map(|row| row.s(key).to_owned()).collect();
    let mut worktrees: BTreeSet<String> = every(plan.list("assignments"), "worktree");
    worktrees.remove("auto");
    Ok(Run {
        tasks: every(manifest.list("tasks"), "id"),
        worktrees,
        ..Run::new(data.with(&obj! {
            "head_id" => get(ctx, "head_id"), "node" => node, "checksum" => checksum,
            "baseline" => revision,
        }))
    })
}
fn harness_ready(agent: &str, config: &Json) -> Res<()> {
    let catalog = agent_cli_config()?;
    let mut rows = catalog.list("tools").iter();
    let Some(row) = rows.find(|row| row.s("name") == agent) else {
        return blocked("harness_not_catalogued");
    };
    ledger::interactive_args(row, &ledger::worker_prompt_templates(config)?)?;
    headctx::native_executable(row)?;
    if headctx::provider_preflight(row)? == "login_required" {
        return blocked("login_required");
    }
    Ok(())
}
/// Start RUN beside the others of this process when all fit in MOST workers and share no work, and REFILL it in
/// its own thread.
fn begin_run(
    run: Run,
    token: &str,
    store: &Ledger,
    most: i64,
    refill: fn(Arc<Run>, String, File),
) -> Res<Json> {
    let runs = lock(&FLEET).runs.clone();
    if runs.iter().any(|other| other.id() == run.id()) {
        return blocked("fleet_run_already_active");
    }
    let others: Vec<_> = runs.iter().filter(|other| !other.stopping()).collect();
    let target = |run: &Run| run.data.int("target").unwrap_or(0);
    if others.iter().map(|other| target(other)).sum::<i64>() + target(&run) > most {
        return blocked("fleet_target_out_of_range");
    }
    for other in others {
        if !run.tasks.is_disjoint(&other.tasks) {
            return blocked("fleet_run_task_overlap");
        }
        if !run.worktrees.is_disjoint(&other.worktrees) {
            return blocked("fleet_run_worktree_overlap");
        }
    }
    let held = run_lock(store, run.id())?;
    let data = &run.data;
    let reply = obj! {
        "state" => "authorized", "run_id" => run.id(), "node" => get(data, "node"),
        "target" => get(data, "target"),
    };
    let run = Arc::new(run);
    lock(&FLEET).runs.push(run.clone());
    let (token, started) = (token.to_owned(), run.clone());
    if let Err(error) = std::thread::Builder::new().spawn(move || refill(started, token, held)) {
        lock(&FLEET).runs.retain(|other| !Arc::ptr_eq(other, &run));
        return Err(error.into());
    }
    Ok(reply)
}
/// The lock that keeps a run in one process; closing the file ends it.
fn run_lock(store: &Ledger, id: &str) -> Res<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(store.root.join(format!(".fleet.{id}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => blocked("fleet_run_already_active"),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The panes and relay agents now, which say whether a launch of an earlier generation is over.
struct Witness {
    panes: String,
    agents: Json,
}
impl Witness {
    /// None when either cannot be read: a missing witness alone never proves an exit.
    fn read(ctx: &Json, relay_dir: &Path) -> Option<Witness> {
        let socket = ctx.at("ui.socket").and_then(Json::as_str)?;
        let format = ["list-panes", "-a", "-F", "#{@mios-worker-launch-id}"];
        let panes = tmux(socket, &format).ok()?;
        let state = std::fs::read_to_string(relay_dir.join("state.json")).ok()?;
        let agents = strict_json(&state).ok()?.take("agents")?;
        matches!(agents, Json::Dict(_)).then_some(Witness { panes, agents })
    }
    fn gone(&self, row: &Json) -> bool {
        let exited = |pid| {
            row.int(pid).filter(|pid| *pid > 0).is_some_and(|pid| {
                std::fs::metadata(format!("/proc/{pid}"))
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
            })
        };
        !self.panes.lines().any(|pane| pane == row.s("launch_id"))
            && exited("cli_pid")
            && exited("bootstrap_pid")
    }
}
/// A launch that an earlier generation of this head started on the same tmux server.
fn started_earlier(row: &Json, ctx: &Json) -> bool {
    row.s("state") == "cli_started"
        && get(row, "generation").truthy()
        && get(row, "generation") != get(ctx, "generation")
        && get(row, "socket").truthy()
        && get(row, "socket") == get(ctx, "socket")
}
/// Launch IDs of the proven-dead headless workers of earlier generations, the ones whose task may be taken over.
pub fn retired_receipts(ctx: &Json, receipts: &[Json], relay_dir: &Path) -> BTreeSet<String> {
    let earlier = |row: &&Json| started_earlier(row, ctx) && row.s("execution") == "headless";
    let expired = |agent: &Json| match agent {
        Json::Dict(_) => agent.get("expires").map_or(Some(0.0), Json::number),
        _ => None,
    };
    retired(
        ctx,
        receipts.iter().filter(earlier),
        relay_dir,
        |_, agent| agent.is_none_or(|agent| expired(agent).is_some_and(|at| at <= now())),
    )
}
/// Launch IDs of workers that no longer take a place, however they were started. Each receipt and its scope stay
/// reserved for recovery. An agent the relay has forgotten counts only when the machine started again since.
fn capacity_retired(
    ctx: &Json,
    receipts: &[Json],
    relay_dir: &Path,
    boot: Option<(String, i64)>,
) -> BTreeSet<String> {
    let Some((boot, since)) = boot else {
        return BTreeSet::new();
    };
    let earlier = |row: &&Json| {
        let known = matches!(get(row, "execution"), Json::Null)
            || matches!(row.s("execution"), "legacy" | "headless" | "interactive");
        known
            && started_earlier(row, ctx)
            && match get(row, "boot_id") {
                Json::Null => true,
                id => id
                    .as_str()
                    .is_some_and(|id| matches("[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}", id)),
            }
    };
    let before = |row: &Json| match get(row, "boot_id").as_str() {
        None => {
            // Receipts from before boot IDs carry only their times, in nanoseconds.
            let times = ["created", "updated"].map(|key| row.int(key).filter(|at| *at > 0));
            let times = || times.iter().flatten();
            times().min().is_some_and(|at| *at >= 1_000_000_000_000_000)
                && times().max().is_some_and(|at| *at / 1_000_000_000 < since)
        }
        Some(id) => id != boot,
    };
    retired(
        ctx,
        receipts.iter().filter(earlier),
        relay_dir,
        |row, agent| match agent {
            None => before(row),
            Some(agent) => agent
                .get("expires")
                .and_then(Json::number)
                .is_some_and(|at| at <= now()),
        },
    )
}
fn retired<'a>(
    ctx: &Json,
    earlier: impl Iterator<Item = &'a Json>,
    relay_dir: &Path,
    released: impl Fn(&Json, Option<&Json>) -> bool,
) -> BTreeSet<String> {
    let mut earlier = earlier.peekable();
    if earlier.peek().is_none() {
        return BTreeSet::new();
    }
    let Some(witness) = Witness::read(ctx, relay_dir) else {
        return BTreeSet::new();
    };
    earlier
        .filter(|row| released(row, witness.agents.get(row.s("worker_id"))) && witness.gone(row))
        .map(|row| row.s("launch_id").to_owned())
        .collect()
}

/// This head's page of its first run, or None when no fleet is published or ARGS is not part of one.
/// Read-only until the current authenticated head explicitly starts a run.
pub fn fleet_workflow(ctx: &Json, args: Option<&Json>) -> Res<Option<Json>> {
    fleet_page(ctx, args, None)
}
fn fleet_page(ctx: &Json, args: Option<&Json>, run: Option<&str>) -> Res<Option<Json>> {
    let host = Host {
        config: &headctx::settings,
        store: &|| headctx::ledger(None),
        registry: &fleet_registry_state,
    };
    workflow(ctx, args, run, &fleet_dir(), &host)
}
/// What a page needs of this machine: the settings, the launch receipts, and the task registry of a checkout.
struct Host<'a> {
    config: &'a dyn Fn() -> Res<Arc<Json>>,
    store: &'a dyn Fn() -> Res<Ledger>,
    registry: &'a dyn Fn(&Path) -> Res<Json>,
}
fn workflow(
    ctx: &Json,
    args: Option<&Json>,
    run: Option<&str>,
    root: &Path,
    host: &Host,
) -> Res<Option<Json>> {
    let args = args.filter(|args| args.truthy());
    let code = match page(ctx, args, run, root, host) {
        Err(Fail::Blocked(code)) => code,
        Err(Fail::Other(_)) => "fleet_manifest_invalid".into(),
        // A silent command says nothing about the manifest.
        done => return done,
    };
    match args {
        Some(_) => Err(Fail::Blocked(code)),
        None => Ok(Some(obj! { "state" => "waiting", "blocker" => code })),
    }
}
/// The run a page is about, or what the page says without one.
fn choose_run(
    ctx: &Json,
    args: Option<&Json>,
    wanted: Option<&str>,
    root: &Path,
    host: &Host,
) -> Res<Result<Arc<Run>, Option<Json>>> {
    let active = active_runs();
    if let Some(id) = wanted {
        let run = active.into_iter().find(|run| run.id() == id);
        return run
            .map(Ok)
            .ok_or_else(|| Fail::Blocked("fleet_explicit_start_required".into()));
    }
    let first = active.first().cloned();
    let Some(args) = args else {
        return match first {
            Some(run) => Ok(Ok(run)),
            None => idle(ctx, root, host).map(Err),
        };
    };
    let task = args.s("task_id");
    if let Some(run) = active.into_iter().find(|run| run.tasks.contains(task)) {
        return Ok(Ok(run));
    }
    let reserved =
        args.s("request_id").starts_with("fleet-r-") || args.s("worker_id").starts_with("fleet-w-");
    if reserved && first.is_some() {
        return blocked("fleet_assignment_mismatch");
    }
    let published = manifests(root)?;
    let part = |run: &Json| run.list("tasks").iter().any(|row| row.s("id") == task);
    match (first, reserved) {
        (None, true) if published.is_empty() => blocked("fleet_manifest_missing"),
        (_, false) if !published.iter().any(|(_, run)| part(run)) => Ok(Err(None)),
        (Some(_), _) => blocked("fleet_assignment_mismatch"),
        (None, _) => blocked("fleet_explicit_start_required"),
    }
}
/// What a head may start, or None when no fleet is published.
fn idle(ctx: &Json, root: &Path, host: &Host) -> Res<Option<Json>> {
    let published = manifests(root)?;
    let Some((_, primary)) = published.first() else {
        return Ok(None);
    };
    let config = (host.config)()?;
    let node = field(field(&config, "shared_login")?, "machine")?;
    if !items(primary, "head_nodes")?.contains(node) {
        return blocked("fleet_head_node_unverified");
    }
    let runs = published.iter().map(|(source, run)| {
        obj! {
            "run_id" => run.s("run_id"), "source" => source, "task_count" => run.list("tasks").len(),
        }
    });
    let mut idle = obj! {
        "state" => "awaiting_instruction", "run_id" => primary.s("run_id"), "node" => node,
        "target" => Json::Null, "max_slots" => field(need(&config, "mcp.tmux")?, "max_slots")?,
        "available_runs" => runs.collect::<Vec<_>>(),
    };
    let fleet = lock(&FLEET);
    let mut last = fleet.last.iter().rev().map(|(_, status)| status);
    if let Some(status) = last.find(|status| get(status, "head_id") == get(ctx, "head_id")) {
        idle.put("last_run", status);
    }
    Ok(Some(idle))
}
/// The assignment a receipt is of: its worker's, else that of the very task it holds. Worker IDs change with a
/// republished manifest.
fn receipt_place(
    row: &Json,
    (workers, tasks): &(HashMap<String, usize>, HashMap<String, usize>),
) -> Option<usize> {
    let task = |key| tasks.get(row.s(key));
    let place = workers.get(row.s("worker_id"));
    place
        .or_else(|| task("current_task_id"))
        .or_else(|| task("task_id"))
        .copied()
}
/// Show VIEW with its assignment. 1 when a live receipt is there already: each live process counts.
fn attach_receipt(assignment: &mut Json, view: Json) -> usize {
    let live = |row: &Json| {
        !matches!(row.s("state"), "exited" | "blocked" | "outcome_unknown")
            && ledger::RECEIPT_STATES.contains(&row.s("state"))
    };
    match assignment.get("receipt") {
        Some(held) if live(held) => return usize::from(live(&view)),
        Some(_) if !live(&view) => {}
        _ => assignment.put("receipt", view),
    }
    0
}
fn page(
    ctx: &Json,
    args: Option<&Json>,
    wanted: Option<&str>,
    root: &Path,
    host: &Host,
) -> Res<Option<Json>> {
    let run = match choose_run(ctx, args, wanted, root, host)? {
        Ok(run) => run,
        Err(idle) => return Ok(idle),
    };
    let (manifest, checksum) = load_run(root, run.id())?;
    let data = (host.config)()?;
    let node = field(field(&data, "shared_login")?, "machine")?;
    if !items(&manifest, "head_nodes")?.contains(node) {
        return blocked("fleet_head_node_unverified");
    }
    let agent = args.and_then(|args| args.get("agent")?.as_str());
    let run = fleet_authorized(ctx, &checksum, agent, run.id())?;
    let (node, root) = fleet_identity(ctx, &manifest, &data)?;
    if node != run.s("node") {
        return blocked("fleet_head_node_unverified");
    }
    let mut plan = fleet_plan(&manifest, &node)?;
    let revision = fleet_revision(ctx, run.s("baseline"))?;
    let Some(Json::List(mut assignments)) = plan.take("assignments") else {
        return fail("the plan has no assignments");
    };
    for task in &mut assignments {
        task.put("revision", &revision);
    }
    if let Some(args) = args {
        let same = |task: &Json| {
            task.rows()
                .iter()
                .all(|(key, value)| get(args, key) == value)
        };
        if !assignments.iter().any(same) {
            return blocked("fleet_assignment_mismatch");
        }
    }
    // Reconcile across head generations by stable worker ID. Never replay
    // dispatching, uncertain, failed, or exited launches as new requests.
    let store = (host.store)()?;
    let places = |key| -> HashMap<String, usize> {
        let ids = assignments.iter().map(|task| task.s(key).to_owned());
        ids.zip(0..).collect()
    };
    let places = (places("worker_id"), places("task_id"));
    let mut receipts = Vec::new();
    store.locked(|| {
        for entry in std::fs::read_dir(&store.root)? {
            let name = entry?.file_name();
            let Some(launch) = name
                .to_string_lossy()
                .strip_suffix(".json")
                .map(str::to_owned)
            else {
                continue;
            };
            let Some(row) = store.get(&launch)?.filter(Json::truthy) else {
                continue;
            };
            let Some(place) = receipt_place(&row, &places) else {
                continue;
            };
            if args.is_some_and(|args| args.s("worker_id") == row.s("worker_id")) {
                if ledger::reclaimable(&row, ctx) {
                    continue;
                }
                return blocked("fleet_assignment_already_reserved");
            }
            receipts.push((place, row));
        }
        Ok(())
    })?;
    let (places, receipts): (Vec<usize>, Vec<Json>) = receipts.into_iter().unzip();
    let relay_dir = store.root.parent().unwrap_or(&store.root);
    let boot = ledger::boot_id().zip(ledger::boot_time());
    let retired = capacity_retired(ctx, &receipts, relay_dir, boot);
    let mut extra = 0;
    for (place, row) in places.into_iter().zip(&receipts) {
        let mut view = public(row);
        if retired.contains(row.s("launch_id")) {
            view = view.with(&obj! {
                "state" => "exited", "headless_status" => "exited",
                "blocker" => "retired_generation_processes_exited",
            });
        }
        extra += attach_receipt(&mut assignments[place], view);
    }
    let plan = plan.with(&obj! {
        "assignments" => assignments, "target" => get(&run, "target"),
        "agent" => get(&run, "agent"), "head_revision" => revision,
    });
    let plan = fleet_window(
        plan,
        &manifest,
        &(host.registry)(&root)?,
        ctx.s("generation"),
        extra,
    )?;
    if let Some(args) = args {
        let mut offered = plan.list("assignments").iter();
        if !offered.any(|task| get(task, "task_id") == get(args, "task_id")) {
            return blocked("fleet_task_unavailable");
        }
    }
    Ok(Some(plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, fmt, os::unix::fs::PermissionsExt};

    fn json(text: &str) -> Json {
        strict_json(text).unwrap()
    }
    fn code<T: fmt::Debug>(done: Res<T>) -> String {
        match done {
            Err(Fail::Blocked(code)) => code,
            other => format!("{other:?}"),
        }
    }
    /// One row a line, its cells between bars.
    fn table<const N: usize>(text: &str) -> Vec<[&str; N]> {
        let lines = text.trim().lines().map(|line| line.trim().split(" | "));
        lines
            .map(|line| line.collect::<Vec<_>>().try_into().unwrap())
            .collect()
    }

    fn task(i: usize) -> Json {
        let title = if i == 4 {
            "Fix the Agent Harness".into()
        } else {
            format!("Task {i}")
        };
        obj! {
            "id" => format!("task-{i}"), "node" => ["node-a", "node-b"][i % 2], "title" => title,
            "scope" => format!("path/{i}"), "task" => format!("Check work {i}"),
        }
    }
    fn manifest() -> Json {
        obj! {
            "run_id" => "fleet-a", "head_nodes" => arr!["node-a", "node-b"],
            "tasks" => (0..6).map(task).collect::<Vec<_>>(), "release" => "a".repeat(40),
        }
    }
    /// The page for TARGET workers when the first has the receipt STATE and the full record of task-2 has CHANGE.
    fn window(target: i64, state: &str, manifest: &Json, change: &str) -> Res<Json> {
        let mut plan = fleet_plan(&self::manifest(), "node-a")?.with(&obj! { "target" => target });
        if let (false, Some(Json::List(mut rows))) =
            (state == "-", plan.get("assignments").cloned())
        {
            rows[0].put("receipt", obj! { "state" => state });
            plan.put("assignments", rows);
        }
        let row = |i| obj! { "id" => format!("task-{i}"), "owner" => "", "status" => "pending" };
        let mut full = Json::Dict((0..6).map(|i| (format!("task-{i}"), row(i))).collect());
        full.put("task-2", row(2).with(&json(change)));
        fleet_window(
            plan,
            manifest,
            &arr![(0..6).map(row).collect::<Vec<_>>(), full],
            "",
            0,
        )
    }

    const LANE: &str = r#"{"ctx": {"head_id": "h", "generation": "g", "window": "@1", "session": "s", "socket": "sock", "head_pane": "%1", "visible": true}, "row": {"head_id": "h", "generation": "g", "window": "@1", "session": "s", "socket": "sock", "head_pane": "%1", "worker_id": "w", "launch_id": "l", "state": "cli_started", "task_id": "old", "execution": "headless", "headless_status": "waiting", "mcp_verified": true, "cli_pid": 11, "verified_reviewer_pid": 11, "handoff_capable_pid": 11, "resume_chat": "c"}, "item": {"launch_id": "l", "worker_id": "w", "from_task_id": "old", "task_id": "new", "report_id": "r"}, "task": {"owner": "w", "status": "pending"}, "open": {"id": "new", "owner": "w"}, "head": {"expires": 100}, "worker": {"expires": 100, "parent_agent_id": "h"}, "mail": {"from": "w", "to": "h", "message_id": "r", "created": 10, "status": "received"}}"#;

    #[test]
    fn plans_pages_and_handoffs_match_the_python() {
        let whole = fleet_plan(&manifest(), "node-a").unwrap();
        assert!(sha256(&whole.dumps(false, true)).starts_with("c5832c8331d2c9df"));
        let long = format!(
            r#"task | {{"task": "{}"}} | fleet_brief_too_long"#,
            "x".repeat(16384)
        );
        let faults = r#"
            run | {"run_id": "-x"} | fleet_manifest_mismatch
            run | {"release": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"} | fleet_manifest_mismatch
            run | {"head_nodes": ["node-a", "node-a"]} | fleet_manifest_mismatch
            run | {"head_nodes": ["node-b"]} | fleet_manifest_mismatch
            run | {"tasks": []} | fleet_manifest_mismatch
            task | {"scope": " "} | fleet_task_invalid
            task | {"node": "z"} | fleet_task_invalid
            task | {"node": true} | fleet_task_invalid
            task | {"task": 3} | fleet_task_invalid"#;
        for [part, change, want] in [table(faults), table(&long)].concat() {
            let bad = match part {
                "run" => json(change),
                _ => obj! { "tasks" => arr![task(0).with(&json(change))] },
            };
            let done = fleet_plan(&manifest().with(&bad), "node-a");
            assert_eq!(code(done), want, "{part} {change:.60}");
        }

        let page = window(2, "-", &manifest(), "{}").unwrap();
        assert!(sha256(&page.dumps(false, true)).starts_with("696b040dee455db9"));
        // Tasks 0, 2 and 4 are this head's; the shared manifest has them all in one scope.
        let mut shared = manifest();
        let scope = |i| if i == 2 { " PATH/0" } else { "path/0" };
        let tasks = (0..6).map(|i| task(i).with(&obj! { "scope" => scope(i) }));
        shared.put("tasks", tasks.collect::<Vec<_>>());
        for [name, target, state, change, want] in table(
            r#"
            harness task first | 2 | - | {} | {"assignments": ["task-4", "task-0"]}
            recovery | 9 | exited | {"owner": "OWNER"} | {"recovery": ["task-0", "task-2"], "assignments": ["task-4"]}
            verified | 9 | cli_started | {"status": "done", "verification_evidence": " seen "} | {"active_count": 1, "verified_count": 1, "assignments": ["task-4", "task-2"]}
            full head | 1 | cli_started | {} | {"assignments": []}
            shared scope | 9 | cli_started | {} | {"assignments": [], "eligible_count": 2}
            evidence of unfinished work | 9 | - | {"status": null, "verification_evidence": ["x"]} | {"verified_count": 0}"#,
        ) {
            let change = change.replace("OWNER", whole.list("assignments")[1].s("worker_id"));
            let run = if name == "shared scope" {
                &shared
            } else {
                &manifest()
            };
            let page = window(target.parse().unwrap(), state, run, &change).unwrap();
            let Json::Dict(want) = json(want) else {
                panic!("{name}")
            };
            for (key, want) in want {
                let got = match get(&page, &key) {
                    Json::List(rows) => rows
                        .iter()
                        .map(|row| row.s("task_id"))
                        .collect::<Vec<_>>()
                        .to_json(),
                    other => other.clone(),
                };
                assert_eq!(got, want, "{name}: {key}");
            }
            if name == "recovery" {
                let blocker = page.list("recovery")[1].s("blocker");
                assert_eq!(blocker, "claim_without_receipt");
            }
        }
        let odd = r#"{"status": "done", "verification_evidence": ["x"]}"#;
        assert!(window(9, "-", &manifest(), odd).is_err());
        assert_eq!(
            code(window(65, "-", &manifest(), "{}")),
            "fleet_target_out_of_range"
        );

        // A damaged receipt (handoff_at, handoff_message_id) never reads as one without prior work.
        for [claim, changes, want] in table(
            r#"
            held | {} | Ok(true)
            held | {"item": {"report_id": ""}} | invalid_handoff
            held | {"item": {"extra": "x"}} | invalid_handoff
            held | {"row": {"generation": "old"}} | handoff_workspace_changed
            held | {"ctx": {"visible": false}} | handoff_workspace_changed
            held | {"row": {"adopted": true}} | adopted_lane_not_dispatchable
            held | {"head": {"expires": 20}} | handoff_lease_unavailable
            held | {"worker": {"paused": true}} | handoff_lease_unavailable
            held | {"worker": {"parent_agent_id": "o"}} | handoff_parent_changed
            held | {"task": {"status": "done"}} | handoff_claim_unavailable
            held | {"task": {"owner": null}} | handoff_claim_unavailable
            held | {"open": {"owner": ""}} | handoff_claim_unavailable
            held | {"row": {"native_goal": "active"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "active"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "blocked"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "paused"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "usageLimited"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "budgetLimited"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "goal_dispatch_deferred_blocked"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "worker_goal_reconciliation_required"}} | handoff_prior_goal_unresolved
            free | {"row": {"native_goal": "complete"}} | Ok(true)
            held | {"row": {"native_goal": "complete"}} | Ok(true)
            held | {"row": {"head_id": "other"}} | handoff_workspace_changed
            held | {"row": {"paused": true}} | handoff_claim_unavailable
            held | {"row": {"worker_id": "other"}} | handoff_workspace_changed
            held | {"row": {"mcp_verified": false}} | handoff_worker_not_idle
            held | {"task": {"owner": "other"}} | handoff_claim_unavailable
            held | {"task": {"status": "paused"}} | handoff_claim_unavailable
            held | {"worker": {"expires": 10}} | handoff_lease_unavailable
            held | {"head": {"paused": true}} | handoff_lease_unavailable
            held | {"row": {"handoff_at": 9}} | Ok(true)
            held | {"row": {"current_task_id": "x"}} | handoff_prior_changed
            held | {"row": {"headless_status": "running"}} | handoff_worker_not_idle
            held | {"row": {"handoff_capable_pid": 8}} | handoff_worker_not_idle
            held | {"mail": {"to": "w", "status": "queued"}} | handoff_mail_pending
            held | {"mail": {"status": "queued"}} | handoff_report_required
            held | {"mail": {"message_id": "review-1"}} | handoff_report_required
            held | {"item": {"report_id": "review-1"}} | review_task_not_completed
            held | {"row": {"execution": "interactive"}} | review_task_not_completed
            held | {"row": {"handoff_at": 10}} | handoff_report_required
            held | {"row": {"handoff_at": ""}} | Err(Other("handoff_at is not a number"))
            held | {"row": {"handoff_message_id": "x"}} | Err(Other("current_task_id is missing"))
            held | {"row": {"current_task_id": "new", "handoff_digest": "a86556a3b2d9be37ab20c547ce73f7ba2440274cf69a3eccc3ea6c8ea2c3a175"}} | Ok(false)
            held | {"row": {"current_task_id": "old", "handoff_digest": "d", "handoff_at": 5, "handoff_message_id": "dispatch-9ab1e249061a6272466215349df315b449860fb8ef53"}} | handoff_goal_unverified
            free | {"task": {"owner": ""}, "open": {"owner": null}} | Ok(true)
            held | {"task": {"owner": ""}, "open": {"owner": null}} | handoff_claim_unavailable
            free | {"task": {"owner": ""}, "open": {"owner": 7}} | handoff_claim_unavailable"#,
        ) {
            let changes = json(changes);
            let part = |key| get(&json(LANE), key).clone().with(get(&changes, key));
            let registry = arr![arr![part("open")], obj! { "new" => part("task") }];
            let agents = obj! { "h" => part("head"), "w" => part("worker") };
            let relay = obj! { "agents" => agents, "messages" => arr![part("mail")] };
            let (row, ctx, item) = (part("row"), part("ctx"), part("item"));
            let done = handoff_check(&row, &ctx, &item, &registry, &relay, 20.0, claim == "free");
            assert_eq!(
                code(done.map(|done| done.truthy())),
                want,
                "{claim} {changes:?}"
            );
        }

        for [change, agent, inbox, want] in table(
            r#"
            {} | {} | [] | null
            {"paused": 1} | {} | [] | "paused"
            {"state": "exited"} | {} | [] | "adapter_not_started"
            {"cli_pid": true} | {} | [] | "adapter_unverified"
            {"headless_status": "running"} | {} | [] | "running"
            {"goal_dispatch_protocol": "zz", "goal_dispatch_pid": 11} | {} | [] | "unsupported_goal_protocol"
            {"native_goal": "goal_dispatch_deferred_blocked"} | {} | [] | "native_goal_blocked"
            {"native_goal": "blocked"} | {} | [] | "native_goal_blocked"
            {"headless_status": "x"} | {} | [] | "adapter_not_waiting"
            {} | {} | [{"status": "queued"}] | "unread_mail"
            {} | {"expires": 20} | [] | "lease_unavailable"
            {"execution": "interactive"} | {} | [] | "adapter_unverified"
            {"execution": "interactive", "cli_start": 2, "interactive_mcp_evidence": "context_receive_send_observed", "interactive_mcp_cli": [11, 3, "g"]} | {} | [] | "adapter_unverified"
            {"execution": "interactive", "cli_start": 2, "interactive_mcp_evidence": "context_receive_send_observed", "interactive_mcp_cli": [11, 2, "g"]} | {} | [] | null
            {"execution": "interactive", "cli_start": 2, "interactive_mcp_evidence": "context_receive_send_observed", "interactive_mcp_cli": [11, 2, "g"], "mcp_verified": false, "headless_status": "running"} | {} | [] | null
            {"execution": "interactive", "cli_start": 2, "interactive_mcp_evidence": "context_receive_send_observed", "interactive_mcp_cli": [11, 2, "g"], "native_goal": "paused"} | {} | [] | "native_goal_blocked"
            {"execution": "interactive", "cli_start": 2, "interactive_mcp_evidence": "context_receive_send_observed", "interactive_mcp_cli": [11, 2, "g"]} | {} | [{"status": "queued"}] | "unread_mail""#,
        ) {
            let lane = json(LANE);
            let part = |key, change| get(&lane, key).clone().with(&json(change));
            let (row, agent) = (part("row", change), part("worker", agent));
            let got = worker_refill_blocker(&row, &agent, &NULL, &json(inbox), 20.0);
            assert_eq!(got.dumps(false, true), want, "{change} {agent:?} {inbox}");
        }

        pages_are_bounded_and_refill_only_what_is_verified();
        every_live_receipt_takes_a_place();
        assert_eq!(claim_args("new", "w"), ["claim", "new", "w", "--exact"]);

        // A dispatch is bound and read back exactly.
        let row = json(
            r#"{"generation": "g", "head_id": "h", "worker_id": "w", "launch_id": "l", "current_task_id": "new", "handoff_digest": "d", "handoff_at": 10, "cli_pid": 11, "resume_chat": "c"}"#,
        );
        let id = "dispatch-957ec3bacf957ddeb29a886f9e8863f6dc8bc33d6e7d";
        assert_eq!(handoff_message_id(&row).as_str(), Some(id));
        for key in DISPATCH_KEYS {
            let other = row.clone().with(&obj! { key => "changed" });
            assert_ne!(handoff_message_id(&other).as_str(), Some(id), "{key}");
        }
        let bind = |row: &Json, change| bind_dispatch_mode(&row.clone().with(&change));
        assert_eq!(
            bind(&row, obj! { "handoff_message_id" => "x" }),
            Ok(row.clone())
        );
        let exact = obj! { "goal_dispatch_protocol" => names::GOAL_DISPATCH_PROTOCOL, "goal_dispatch_pid" => 11 };
        // The adapter that knows the protocol is another process than the running CLI.
        let earlier = exact.clone().with(&obj! { "goal_dispatch_pid" => 12 });
        let earlier = bind(&row, earlier).unwrap();
        assert!(!earlier.has("handoff_message_id"));
        let bound = bind(&row, exact).unwrap();
        assert_eq!(bound.s("handoff_message_id"), id);
        let other = bind(&bound, obj! { "goal_dispatch_protocol" => "zz" });
        assert_eq!(code(other), "handoff_goal_protocol_unsupported");
        let sent = obj! { "message_id" => id, "from" => "h", "to" => "w", "created" => 10, "status" => "received" };
        let stale = bound.clone().with(&obj! { "handoff_message_id" => "x" });
        for row in [&row, &stale] {
            assert!(!handoff_delivery(row, std::slice::from_ref(&sent)).truthy());
        }
        // One message of this dispatch counts, among any others.
        for [messages, want] in table(
            r#"
            [] | unconfirmed
            [{}] | received
            [{"status": "queued"}] | queued
            [{"status": "queued"}, {}] | unconfirmed
            [{"message_id": "x"}, {"to": "x"}, {"from": "x"}, {"created": 9}] | unconfirmed
            [{"message_id": "x"}, {}] | received"#,
        ) {
            let Json::List(changes) = json(messages) else {
                panic!("{messages}")
            };
            let mail: Vec<Json> = changes.iter().map(|c| sent.clone().with(c)).collect();
            let want = obj! { "message_id" => id, "state" => want };
            assert_eq!(handoff_delivery(&bound, &mail), want, "{messages}");
        }
        let evidence = handoff_delivery(&bound, &[sent]);
        assert!(!handoff_goal_verified(&bound, &evidence));
        let goal = obj! { "message_id" => id, "task_id" => "new", "thread_id" => "c", "state" => "verified" };
        let bound = bound.with(&obj! { "goal_dispatch" => goal });
        assert!(handoff_goal_verified(&bound, &evidence));

        // Overrides reach records by id or number.
        let store = "{\"id\": \"a\", \"number\": 1, \"size\": \"L\"}\n\n{\"id\": \"b\", \"number\": 2}\n{\"id\": \"a\", \"number\": 1, \"goal\": \"g\"}\n";
        let doc = "x\n<!-- overrides:begin -->\n- {\"id\": \"task_2\", \"owner\": \"me\"}\nnote\n {\"id\": \"a\", \"size\": \"S\"}\n<!-- overrides:end -->\n{\"id\": \"zz\"}";
        let rows = task_rows(store, doc).unwrap();
        assert_eq!(
            rows.to_json().dumps(false, true),
            r#"[{"id": "a", "number": 1, "goal": "g", "size": "S"}, {"id": "b", "number": 2, "owner": "me"}]"#
        );
        assert_eq!(roadmap_cost(&rows[0]), arr![false, 0, "Z"]);
        let blank = json(r#"{"goal": " ", "size": "M"}"#);
        assert_eq!(roadmap_cost(&blank), arr![true, 1, "Z"]);
        let mut ranked = [
            r#"{"id": "unlinked", "size": "S", "priority": "P0"}"#,
            r#"{"id": "large", "goal": "g", "size": "L", "priority": "P0"}"#,
            r#"{"id": "unknown", "goal": "g", "size": null}"#,
            r#"{"id": "small", "epic": "e", "size": "S", "priority": "P2"}"#,
            r#"{"id": "first", "goal": "g", "size": "S", "priority": "P1"}"#,
            r#"{"id": "second", "goal": "g", "size": "S", "priority": "P1"}"#,
        ]
        .map(json);
        ranked.sort_by(|a, b| cost(a).cmp(&cost(b)));
        assert_eq!(
            ranked.each_ref().map(|row| row.s("id")),
            ["first", "second", "small", "large", "unknown", "unlinked"]
        );
        assert!(task_rows(store, "no block").is_err());

        // (a worktree's row, the primary checkout's row; the row that counts, may anybody take the task)
        for [own, primary, want, free] in table(
            r#"
            ["", "pending"] | ["", "pending"] | ["", "pending"] | true
            ["w", "pending"] | ["w", "pending"] | ["w", "pending"] | true
            ["w", "pending"] | ["", "pending"] | ["w", "pending"] | true
            ["", "pending"] | ["v", "pending"] | ["v", "pending"] | false
            ["w", "pending"] | ["v", "pending"] | ["", "ownership_conflict"] | false
            ["", "pending"] | ["", "completed"] | ["", "pending"] | false
            ["", "pending"] | ["", "blocked"] | ["", "blocked"] | false
            null | ["", "pending"] | ["", "pending"] | false
            ["w", "pending"] | null | ["w", "pending"] | true"#,
        ) {
            let row = |text: &str| match json(text) {
                Json::List(r) => {
                    vec![obj! { "id" => "t", "owner" => r[0].clone(), "status" => r[1].clone() }]
                }
                _ => Vec::new(),
            };
            let mut rows = row(own);
            let taken = merge_rows(&mut rows, row(primary));
            assert_eq!(rows, row(want), "{own} {primary}");
            assert_eq!(taken.is_empty(), free == "true", "{own} {primary}");
        }
        assert!(task_rows(store, &doc.replace("task_2", "task_9")).is_err());
    }

    /// COUNT tasks on two nodes, and their registry with every CHANGES row over its record.
    fn wide(count: usize, changes: &str) -> (Json, Json) {
        let tasks: Vec<Json> = (0..count)
            .map(|i| task(i).with(&obj! { "title" => format!("Task {i}") }))
            .collect();
        let row = |task: &Json| {
            task.clone()
                .with(&obj! { "owner" => "", "status" => "pending" })
        };
        let mut rows: Vec<Json> = tasks.iter().map(row).collect();
        let open: Vec<Json> = rows
            .iter()
            .filter(|row| get(&json(changes), row.s("id")).s("status").is_empty())
            .cloned()
            .collect();
        for row in &mut rows {
            *row = row.clone().with(get(&json(changes), row.s("id")));
        }
        let rows = rows.into_iter().map(|row| (row.s("id").to_owned(), row));
        let registry = arr![open, Json::Dict(rows.collect())];
        (manifest().with(&obj! { "tasks" => tasks }), registry)
    }
    fn offered(page: &Json) -> Vec<&str> {
        page.list("assignments")
            .iter()
            .map(|row| row.s("task_id"))
            .collect()
    }
    fn pages_are_bounded_and_refill_only_what_is_verified() {
        let started = |run: &Json, target: i64, state: &str, count: usize| {
            let mut plan = fleet_plan(run, "node-a").unwrap();
            let Some(Json::List(mut rows)) = plan.take("assignments") else {
                panic!()
            };
            for row in &mut rows[..count] {
                row.put("receipt", obj! { "state" => state });
            }
            plan.with(&obj! { "assignments" => rows, "target" => target })
        };
        let (run, registry) = wide(2012, "{}");
        let first = fleet_window(started(&run, 12, "", 0), &run, &registry, "", 0).unwrap();
        assert_eq!(first.list("assignments").len(), 12);
        assert_eq!(first.int("eligible_count"), Some(1006));
        assert!(canonical(&first).len() < 32768);
        // A finished task frees its slot only with evidence of the review.
        for (evidence, want, verified) in [
            ("", &[][..], 0),
            (
                r#", "verification_evidence": "reviewed results""#,
                &["task-24"],
                1,
            ),
        ] {
            let done = format!(r#"{{"task-0": {{"status": "completed"{evidence}}}}}"#);
            let registry = wide(2012, &done).1;
            let running = started(&run, 12, "cli_started", 12);
            let page = fleet_window(running, &run, &registry, "", 0).unwrap();
            assert_eq!(offered(&page), want, "{evidence}");
            assert_eq!(page.int("verified_count"), Some(verified), "{evidence}");
        }

        let (run, _) = wide(12, "{}");
        let changed = |at: usize, change: Json| {
            let mut tasks = run.list("tasks").to_vec();
            tasks[at] = tasks[at].clone().with(&change);
            run.clone().with(&obj! { "tasks" => tasks })
        };
        let relay = obj! { "title" => "Improve mios-agent-relay worker recovery" };
        let relay = changed(10, relay);
        let taken = r#"{"task-10": {"owner": "another-owner"}}"#;
        for (changes, want) in [("{}", ["task-10", "task-0"]), (taken, ["task-0", "task-2"])] {
            let page = fleet_window(
                started(&relay, 2, "", 0),
                &relay,
                &wide(12, changes).1,
                "",
                0,
            );
            assert_eq!(offered(&page.unwrap()), want, "{changes}");
        }
        // Task 0 failed, 2 is another lane's, 4 and 6 share a scope and 8 is not open.
        let shared = changed(4, obj! { "scope" => "path/6" });
        let mut registry = wide(12, r#"{"task-2": {"owner": "another-lane"}}"#).1;
        if let Json::List(parts) = &mut registry {
            if let Json::List(open) = &mut parts[0] {
                open.retain(|row| row.s("id") != "task-8");
            }
        }
        let page = fleet_window(
            started(&shared, 12, "blocked", 1),
            &shared,
            &registry,
            "",
            0,
        )
        .unwrap();
        assert_eq!(page.int("recovery_count"), Some(1));
        assert_eq!(offered(&page), ["task-4", "task-10"]);

        // Each node gets its own half, under IDs that never change.
        let plan = |node: &str| fleet_plan(&run, node).unwrap().list("assignments").to_vec();
        assert_eq!(plan("node-a").len(), 6);
        assert_eq!(plan("node-a"), plan("node-a"));
        for key in ["task_id", "worker_id", "request_id"] {
            let all = [plan("node-a"), plan("node-b")].concat();
            let ids: BTreeSet<&str> = all.iter().map(|row| row.s(key)).collect();
            assert_eq!(ids.len(), 12, "{key}");
        }
    }

    fn every_live_receipt_takes_a_place() {
        let places = (
            HashMap::from([("worker-live".to_owned(), 0)]),
            HashMap::from([
                ("task-original".to_owned(), 0),
                ("task-current".to_owned(), 1),
            ]),
        );
        for [row, want] in table(
            r#"
            {"worker_id": "worker-live", "task_id": "task-original", "current_task_id": "task-current"} | Some(0)
            {"worker_id": "retired", "task_id": "task-original", "current_task_id": "task-current"} | Some(1)
            {"worker_id": "retired", "task_id": "task-original"} | Some(0)
            {"worker_id": "unknown", "task_id": "unknown"} | None"#,
        ) {
            let place = receipt_place(&json(row), &places);
            assert_eq!(format!("{place:?}"), want, "{row}");
        }
        for (states, shown, extra) in [
            (["cli_started", "bootstrapping"], "cli_started", 1),
            (["exited", "cli_started"], "cli_started", 0),
            (["cli_started", "exited"], "cli_started", 0),
            (["blocked", "exited"], "blocked", 0),
        ] {
            let mut lane = obj! {};
            let each = states.map(|state| attach_receipt(&mut lane, obj! { "state" => state }));
            assert_eq!(each.iter().sum::<usize>(), extra, "{states:?}");
            assert_eq!(
                lane.at("receipt.state"),
                Some(&shown.to_json()),
                "{states:?}"
            );
        }

        let run = |jobs: &[(&str, &str)]| {
            let tasks = jobs.iter().map(|(id, scope)| {
                obj! { "id" => id, "scope" => scope, "node" => "node-a", "title" => id, "task" => id }
            });
            manifest().with(&obj! { "tasks" => tasks.collect::<Vec<_>>() })
        };
        // RECEIPTS are the states of the first lanes, OPEN the tasks the registry still offers.
        let page =
            |run: &Json, target: i64, receipts: &[Json], done: &str, open: &[&str], extra| {
                let mut plan = fleet_plan(run, "node-a").unwrap();
                let Some(Json::List(mut lanes)) = plan.take("assignments") else {
                    panic!()
                };
                let mut rows = BTreeMap::new();
                for (at, lane) in lanes.iter_mut().enumerate() {
                    let (id, held) = (lane.s("task_id").to_owned(), receipts.get(at));
                    let owner = if held.is_some() {
                        lane.s("worker_id")
                    } else {
                        ""
                    };
                    let mut row = obj! { "id" => &id, "status" => "pending", "owner" => owner };
                    if id == done {
                        row.put("status", "completed");
                        row.put("verification_evidence", "reviewed");
                    }
                    rows.insert(id, row);
                    if let Some(receipt) = held {
                        lane.put("receipt", receipt.clone());
                    }
                }
                let plan = plan.with(&obj! { "assignments" => lanes, "target" => target });
                let open = open.iter().map(|id| rows[*id].clone()).collect::<Vec<_>>();
                let registry = arr![open, Json::Dict(rows.into_iter().collect())];
                fleet_window(plan, run, &registry, "new", extra).unwrap()
            };
        let state = |state: &str| obj! { "state" => state, "generation" => "old" };
        let count = |page: &Json| {
            ["active_count", "recovery_count", "verified_count"].map(|key| page.int(key).unwrap())
        };
        // A dead worker's scope stays taken; its place does not.
        let four = run(&[
            ("task-old", "WS-OLD"),
            ("task-live", "WS-LIVE"),
            ("task-same", "WS-OLD"),
            ("task-free", "WS-FREE"),
        ]);
        let both = [state("exited"), state("cli_started")];
        let seen = page(&four, 2, &both, "", &["task-same", "task-free"], 0);
        assert_eq!(count(&seen), [1, 1, 0]);
        assert_eq!(offered(&seen), ["task-free"]);
        let two = run(&[("task-live", "WS-LIVE"), ("task-free", "WS-FREE")]);
        let live = [state("cli_started")];
        for (extra, want) in [(1, &[][..]), (0, &["task-free"][..])] {
            let seen = page(&two, 2, &live, "", &["task-free"], extra);
            assert_eq!(count(&seen)[0], 1 + extra as i64);
            assert_eq!(offered(&seen), want);
        }
        // An earlier generation's worker still runs after its task is done.
        let seen = page(&two, 1, &live, "task-live", &["task-free"], 0);
        assert_eq!(count(&seen), [1, 0, 1]);
        assert_eq!(offered(&seen), [""; 0]);
    }

    /// Only a private document of root is read. Leaves DIR open to everyone.
    fn documents(dir: &Path) {
        if uid() != 0 {
            return;
        }
        let dir = &dir.join("fleet");
        let path = dir.join("tasks.json");
        let mode = |path: &Path, bits| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap()
        };
        let save = |path: &Path, body: &str| {
            for folder in [path.parent().unwrap(), &dir.join("runs")] {
                std::fs::create_dir_all(folder).unwrap();
                mode(folder, 0o755);
            }
            std::fs::write(path, body).unwrap();
            mode(path, 0o644);
        };
        let host = Host {
            config: &|| fail("not asked"),
            store: &|| fail("not asked"),
            registry: &|_| fail("not asked"),
        };
        let ask = |args: Option<&Json>| workflow(&NULL, args, None, dir, &host);
        let read = |path: &Path| read_document(dir, path);
        assert_eq!((read(&path), ask(None)), (Ok(None), Ok(None)));
        let reserved = obj! { "request_id" => "fleet-r-1", "worker_id" => "w" };
        assert_eq!(code(ask(Some(&reserved))), "fleet_manifest_missing");
        save(&path, "{\"a\": 1}");
        let sum = "f9d86028c6e0d64e225186f96acb69338b2c59764df79162107f5c4bb34d1310";
        assert_eq!(read(&path), Ok(Some((obj! { "a" => 1 }, sum.into()))));
        mode(&path, 0o664);
        let waiting = ask(None).unwrap().unwrap();
        assert_eq!(waiting.s("blocker"), "fleet_document_unsafe");
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &path).unwrap();
        assert!(matches!(read(&path), Err(Fail::Other(_))));
        std::fs::remove_file(&path).unwrap();

        // Each run has its own directory; an ID is found in exactly one place.
        let run = |id: &str| obj! { "run_id" => id }.dumps(false, true);
        let own = |id: &str| dir.join("runs").join(id).join("tasks.json");
        let all = || manifests(dir).map(|found| found.len());
        let load = |id: &str| code(load_run(dir, id).map(|run| run.0.s("run_id").to_owned()));
        for bad in ["../escape", "a/b", "a\\b", ".", "..", "a\0b", "", "a..b"] {
            assert_eq!(load(bad), "fleet_run_id_invalid", "{bad:?}");
        }
        save(&own("one"), &run("one"));
        save(&own("two"), &run("two"));
        save(&path, &run("old"));
        let sources = manifests(dir).unwrap().into_iter().map(|(from, _)| from);
        assert!(sources.eq(["legacy", "per_run", "per_run"]));
        for (id, want) in [
            ("one", "Ok(\"one\")"),
            ("old", "Ok(\"old\")"),
            ("none", "fleet_manifest_mismatch"),
        ] {
            assert_eq!(load(id), want);
        }
        save(&own("two"), &run("one"));
        assert_eq!(load("two"), "fleet_manifest_mismatch");
        assert_eq!(code(all()), "fleet_manifest_mismatch");
        save(&own("two"), &run("two"));
        save(&path, &run("two"));
        assert_eq!(load("two"), "fleet_run_id_duplicate");
        assert_eq!(code(all()), "fleet_run_id_duplicate");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(all(), Ok(2));
        let folder = dir.join("runs/one");
        std::os::unix::fs::symlink(&folder, dir.join("runs/link")).unwrap();
        assert_eq!(load("link"), "fleet_directory_unsafe");
        assert_eq!(code(all()), "fleet_directory_unsafe");
        for folder in [&folder, &dir.join("runs"), dir] {
            mode(folder, 0o775);
            assert_eq!(load("one"), "fleet_directory_unsafe", "{folder:?}");
            mode(folder, 0o755);
        }
    }

    /// A head may be ahead of the release but not beside it, and its registry is the first configured checkout of its
    /// own repository.
    fn revisions(home: &Path) {
        let git = |dir: &Path, args: &str| {
            let who = "-c user.name=t -c user.email=t@example.invalid";
            let line = format!("git -C {} {who} {args}", dir.display());
            let argv: Vec<_> = line.split(' ').collect();
            let text = output(&argv, Duration::from_secs(20)).unwrap();
            text.trim().to_owned()
        };
        let root = home.canonicalize().unwrap().join("main");
        std::fs::create_dir(&root).unwrap();
        git(&root, "init -q -b main");
        git(&root, "commit --allow-empty -qm release");
        let release = git(&root, "rev-parse HEAD");
        let linked = root.with_file_name("linked");
        git(
            &root,
            &format!("worktree add -q --detach {}", linked.display()),
        );
        let ctx = obj! { "head_worktree" => linked.to_str() };
        assert_eq!(fleet_revision(&ctx, &release), Ok(release.clone()));
        git(&linked, "commit --allow-empty -qm ahead");
        let ahead = git(&linked, "rev-parse HEAD");
        assert_eq!(fleet_revision(&ctx, &release), Ok(ahead));
        git(&linked, "checkout -q --orphan other");
        git(&linked, "commit --allow-empty -qm beside");
        for (release, want) in [
            (&*release, "fleet_head_revision_or_visibility"),
            ("main", "fleet_manifest_mismatch"),
        ] {
            assert_eq!(code(fleet_revision(&ctx, release)), want, "{release}");
        }

        let mismatch = "fleet_registry_mismatch";
        // [workspace] comes first, but a checkout of another repository is passed over.
        let other = root.with_file_name("elsewhere");
        std::fs::create_dir(&other).unwrap();
        git(&other, "init -q");
        git(&other, "commit --allow-empty -qm other");
        std::os::unix::fs::symlink(&root, root.with_file_name("link")).unwrap();
        let own = Ok(root.clone());
        let stray = obj! { "head_worktree" => other.to_str() };
        let primary = obj! { "head_worktree" => root.to_str() };
        for (head, primary, bases, want) in [
            (&primary, "main", arr!["~/none"], own.clone()),
            (&ctx, "main", arr!["~/none"], own.clone()),
            (&ctx, "elsewhere", arr!["~/none", "~/link"], own),
            (&stray, "main", arr!["~/link"], blocked(mismatch)),
        ] {
            let trees = obj! { "root" => "~/w", "base_repos" => bases, "base_fallback" => "~/f" };
            let mcp = obj! { "tmux" => obj! { "workspace" => obj! { "worktrees" => trees } } };
            let place =
                obj! { "root" => home.canonicalize().unwrap().to_str(), "primary" => primary };
            let config = obj! { "mcp" => mcp, "workspace" => place };
            assert_eq!(registry_in(head, &config, home), want, "{head:?} {primary}");
        }
        for (bases, want) in [
            (arr!["~/none", "~/main"], &*format!("Ok({root:?})")),
            (arr!["~/none"], mismatch),
            (arr![], mismatch),
            (arr![1], "invalid [mcp.tmux.workspace.worktrees]"),
            (NULL.clone(), "missing [mcp.tmux.workspace.worktrees]"),
        ] {
            let trees = obj! { "root" => "~/w", "base_repos" => bases, "base_fallback" => "~/f" };
            let mcp = obj! { "tmux" => obj! { "workspace" => obj! { "worktrees" => trees } } };
            let config = if bases == NULL {
                obj! {}
            } else {
                obj! { "mcp" => mcp }
            };
            assert_eq!(code(registry_in(&ctx, &config, home)), want, "{bases:?}");
        }
    }

    /// A published fleet starts nothing until its head says so, and then never launches a task twice.
    fn pages(dir: &Path) {
        if uid() != 0 {
            return;
        }
        let root = dir.canonicalize().unwrap().join("head");
        std::fs::create_dir(&root).unwrap();
        let git = |args: &str| {
            let who = "-c user.name=t -c user.email=t@example.invalid";
            let line = format!("git -C {} {who} {args}", root.display());
            let argv: Vec<_> = line.split(' ').collect();
            output(&argv, Duration::from_secs(20))
                .unwrap()
                .trim()
                .to_owned()
        };
        git("init -q -b main");
        git("commit --allow-empty -qm release");
        let release = git("rev-parse HEAD");
        let (run, mut registry) = wide(12, "{}");
        if let Json::List(parts) = &mut registry {
            // The second run's tasks.
            for i in 0..2 {
                let id = format!("other-{i}");
                let row = task(i).with(&obj! { "id" => &id, "status" => "pending" });
                if let Json::List(open) = &mut parts[0] {
                    open.push(row.clone());
                }
                parts[1].put(&id, row);
            }
        }
        let run = run.with(&obj! { "release" => &release });
        let path = dir.join("tasks.json");
        let run_text = run.dumps(false, true);
        std::fs::write(&path, &run_text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sum = load_run(dir, "fleet-a").unwrap().1;
        let trees = obj! { "root" => "~/w", "base_repos" => arr![], "base_fallback" => "~/f" };
        let workspace = obj! { "worktrees" => trees };
        let config = Arc::new(obj! {
            "shared_login" => obj! { "machine" => "node-a" },
            "workspace" => obj! { "root" => dir.canonicalize().unwrap().to_str(), "primary" => "head" },
            "mcp" => obj! { "tmux" => obj! { "max_slots" => 14, "workspace" => workspace } },
        });
        let store = || Ledger::new(&dir.canonicalize()?.join("launches"), 100);
        let asked = Cell::new(0);
        let host = Host {
            config: &|| Ok(config.clone()),
            store: &store,
            registry: &|_| {
                asked.set(asked.get() + 1);
                Ok(registry.clone())
            },
        };
        let ctx = obj! {
            "visible" => true, "head_worktree" => root.to_str(), "head_id" => "head-a", "generation" => "gen",
        };
        let page = |args: Option<&Json>, run| workflow(&ctx, args, run, dir, &host);
        let ask = |args: Option<&Json>| page(args, None);
        let task = fleet_plan(&run, "node-a").unwrap().list("assignments")[0].clone();
        let task = task.with(&obj! { "revision" => &release });

        let idle = ask(None).unwrap().unwrap();
        assert_eq!(idle.s("state"), "awaiting_instruction");
        assert!(!idle.has("assignments"));
        let listed = obj! { "run_id" => "fleet-a", "source" => "legacy", "task_count" => 12 };
        assert_eq!(idle.get("available_runs"), Some(&arr![listed]));
        assert_eq!(code(ask(Some(&task))), "fleet_explicit_start_required");
        assert_eq!(asked.get(), 0);
        assert!(!dir.join("launches").exists() && lock(&FLEET).runs.is_empty());

        let args = obj! {
            "run_id" => "fleet-a", "generation" => "gen", "target" => 13, "agent" => "agy",
            "head_token" => "t".repeat(48), "instruction" => "Please start thirteen agents now",
        };
        for (change, want) in [
            (
                obj! { "instruction" => " " },
                "fleet_human_instruction_required",
            ),
            (obj! { "target" => 0 }, "fleet_target_out_of_range"),
            (obj! { "target" => true }, "fleet_target_out_of_range"),
            (obj! { "target" => 15 }, "fleet_target_out_of_range"),
            (obj! { "run_id" => "other" }, "fleet_manifest_mismatch"),
        ] {
            let args = args.clone().with(&change);
            let run = planned_run(&ctx, &args, dir, &config);
            assert_eq!(code(run.map(|run| run.data)), want);
        }
        for (change, want) in [
            (
                obj! { "generation" => "old" },
                "fleet_lease_or_generation_invalid",
            ),
            (
                obj! { "head_token" => "no" },
                "fleet_lease_or_generation_invalid",
            ),
            // No relay here vouches for this token.
            (obj! {}, "head_relay_auth_required"),
        ] {
            let args = args.clone().with(&change);
            assert_eq!(code(fleet_control(&ctx, names::START, &args)), want);
        }
        assert!(lock(&FLEET).runs.is_empty());

        let plan = |change: Json| planned_run(&ctx, &args.clone().with(&change), dir, &config);
        let data = plan(obj! {}).unwrap().data;
        let expected = obj! {
            "run_id" => "fleet-a", "generation" => "gen", "target" => 13, "agent" => "agy",
            "head_id" => "head-a", "node" => "node-a", "checksum" => sum, "baseline" => release,
        };
        assert_eq!(data, expected);
        let refill = |run: Arc<Run>, _: String, _held: File| {
            run.wait(Duration::from_secs(60));
        };
        let begin = |run: Res<Run>| begin_run(run?, "token", &store()?, 14, refill);
        assert_eq!(begin(plan(obj! {})).unwrap().int("target"), Some(13));
        assert_eq!(code(begin(plan(obj! {}))), "fleet_run_already_active");
        // Another run may stand beside it with other tasks and checkouts, in the workers left over.
        let folder = dir.join("runs/fleet-b");
        std::fs::create_dir_all(&folder).unwrap();
        for folder in [&folder, &dir.join("runs")] {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let beside = |change: Json, target: i64| {
            let other = |i| self::task(i).with(&obj! { "id" => format!("other-{i}") });
            let tasks = arr![other(0).with(&change), other(1)];
            let run = run
                .clone()
                .with(&obj! { "run_id" => "fleet-b", "tasks" => tasks });
            let file = folder.join("tasks.json");
            std::fs::write(&file, run.dumps(false, true)).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            begin(plan(obj! { "run_id" => "fleet-b", "target" => target }))
        };
        assert_eq!(code(beside(obj! {}, 2)), "fleet_target_out_of_range");
        let same = beside(obj! { "id" => "task-0" }, 1);
        assert_eq!(code(same), "fleet_run_task_overlap");
        assert_eq!(beside(obj! {}, 1).unwrap().s("state"), "authorized");
        for name in ["fleet-a", "fleet-b"] {
            assert!(dir.join(format!("launches/.fleet.{name}.lock")).exists());
        }
        let other = page(None, Some("fleet-b")).unwrap().unwrap();
        assert_eq!(offered(&other), ["other-0"]);
        let tasks = |run: Json| run.list("assignments")[0].clone();
        let task_b = tasks(other).with(&obj! { "agent" => "agy" });
        let found = ask(Some(&task_b)).unwrap().unwrap();
        assert_eq!(found.s("run_id"), "fleet-b");
        stop_run(&ctx, &obj! { "run_id" => "fleet-b" }).unwrap();
        assert_eq!(code(ask(Some(&task_b))), "fleet_explicit_start_required");
        // A run that is stopping still answers, so its head does not think itself idle.
        let gone = page(None, Some("fleet-b")).unwrap().unwrap();
        assert_eq!(gone.s("blocker"), "fleet_explicit_start_required");
        lock(&FLEET).runs.pop();
        assert_eq!(code(ask(Some(&task_b))), "fleet_assignment_mismatch");
        let stranger = obj! { "task_id" => "zz", "request_id" => "r", "worker_id" => "w" };
        assert_eq!(ask(Some(&stranger)), Ok(None));

        let page = ask(None).unwrap().unwrap();
        assert_eq!(page.s("state"), "ready");
        assert_eq!(page.list("assignments").len(), 6);
        assert_eq!(ask(Some(&task)).unwrap().unwrap().s("state"), "ready");
        // A launch of an earlier head keeps the task.
        let record = |head: &str| {
            task.clone()
                .with(&obj! { "head_id" => head, "request_fingerprint" => "test" })
        };
        let store = store().unwrap();
        let receipt = store.reserve(&record("previous-head"), None).unwrap().0;
        let page = ask(None).unwrap().unwrap();
        assert_eq!(
            page.list("active")[0].get("receipt"),
            Some(&public(&receipt))
        );
        let other = task.clone().with(&obj! { "task" => "changed" });
        assert_eq!(code(ask(Some(&other))), "fleet_assignment_mismatch");
        assert_eq!(code(ask(Some(&task))), "fleet_assignment_already_reserved");
        let again = store.reserve(&record("new-head"), None);
        assert_eq!(code(again), "worker_or_worktree_already_reserved");

        let run = lock(&FLEET).runs[0].clone();
        std::fs::write(&path, run_text.replace("Check work 11", "Other work")).unwrap();
        let changed = ask(None).unwrap().unwrap();
        assert_eq!(changed.s("blocker"), "fleet_explicit_start_required");
        let reply = stop_run(&ctx, &args).unwrap();
        assert!(reply.get("workers_detached") == Some(&Json::Bool(false)) && run.stopping());
        lock(&FLEET).runs.clear();
    }

    /// One round launches what its page offers under the head's current lease, and nothing once stopped.
    fn rounds(_: &Path) {
        let run = Run::new(obj! { "agent" => "agy", "generation" => "gen" });
        let page = fleet_plan(&wide(12, "{}").0, "node-a").unwrap();
        let page = page.with(&obj! { "active_count" => 0, "recovery_count" => 0 });
        assert_eq!(page.s("state"), "ready");
        let mut asked = Vec::new();
        for (state, calls) in [(None, 6), (Some("stopped"), 6)] {
            let done = admit_page(&run, &page, "token", |request| {
                asked.push(request.clone());
                obj! { "state" => "admitted" }
            });
            assert_eq!((done, asked.len()), (Ok(state), calls));
            run.end();
        }
        for (request, task) in asked.iter().zip(page.list("assignments")) {
            let bound = obj! { "head_token" => "token", "agent" => "agy", "generation" => "gen" };
            assert_eq!(*request, task.clone().with(&bound));
        }
        for (recovery, state) in [(0, "quiescent"), (1, "recovery_required")] {
            let page = page
                .clone()
                .with(&obj! { "assignments" => arr![], "recovery_count" => recovery });
            let done = admit_page(&run, &page, "token", |_| panic!("nothing is offered"));
            assert_eq!(done, Ok(Some(state)));
        }

        let ctx = obj! {
            "head_id" => "head-rounds", "generation" => "gen", "socket" => "/private", "head_pane" => "%8",
        };
        let key = ["head-rounds", "gen", "/private", "%8"].map(str::to_owned);
        let [head, generation, socket, pane] = key;
        lock(&mail::HEAD_LEASES).insert((head, generation, socket, pane), "new".into());
        let moved = ctx.clone().with(&obj! { "head_pane" => "%9" });
        let (lost, dead) = ("head_registration_required", "head_relay_auth_required");
        for (ctx, witnessed, live, want, asked) in [
            (&ctx, true, true, Ok("new".to_owned()), "new"),
            (&ctx, true, false, blocked(dead), "new"),
            (&ctx, false, true, Ok("old".to_owned()), "old"),
            (&ctx, false, false, blocked(dead), "old"),
            (&moved, true, true, blocked(lost), ""),
        ] {
            let proved = std::cell::RefCell::new(String::new());
            let prove = |of: &Json, token: &str| {
                assert_eq!(of, ctx);
                proved.borrow_mut().push_str(token);
                if live {
                    Ok(obj! {})
                } else {
                    blocked(dead)
                }
            };
            let case = format!("{want:?} {witnessed}");
            assert_eq!(current_lease(ctx, "old", witnessed, prove), want, "{case}");
            assert_eq!(proved.into_inner(), asked, "{case}");
        }
    }

    /// Only a launch whose processes, pane and lease are all gone gives its place back.
    fn retired(dir: &Path) {
        struct Panes(String);
        impl Drop for Panes {
            fn drop(&mut self) {
                let _ = tmux(&self.0, &["kill-server"]);
            }
        }
        let panes = Panes(dir.join("s").display().to_string());
        let on = |line: &str| tmux(&panes.0, &line.split(' ').collect::<Vec<_>>()).unwrap();
        on("-f /dev/null new-session -d sleep 60");
        let launch = "a".repeat(64);
        let own = std::process::id();
        let ctx = obj! { "generation" => "new", "socket" => &panes.0, "ui" => obj! { "socket" => &panes.0 } };
        let row = obj! {
            "state" => "cli_started", "generation" => "old", "execution" => "headless", "worker_id" => "w",
            "launch_id" => &launch, "cli_pid" => 40_000_001, "bootstrap_pid" => 40_000_002, "socket" => &panes.0,
            "boot_id" => "00000000-0000-0000-0000-000000000002",
        };
        const BOOT: &str = "00000000-0000-0000-0000-000000000001";
        const STARTED: i64 = 1_798_478_554;
        let boot = || Some((BOOT.to_owned(), STARTED));
        // A receipt from before boot IDs, made and last changed so many seconds after this start.
        let timed = |created: i64, updated: i64| {
            let at = |seconds: i64| (STARTED + seconds) * 1_000_000_000;
            obj! { "boot_id" => Json::Null, "created" => at(created), "updated" => at(updated) }
        };
        let none = r#"{"agents": {}}"#;
        let leased = format!(r#"{{"agents": {{"w": {{"expires": {}}}}}}}"#, now() + 300.0);
        let expired = r#"{"agents": {"w": {"expires": 1}}}"#;
        let unbound = r#"{"agents": {"w": {"online": false}}}"#;
        let execution = |kind: &str| obj! { "execution" => kind };
        // The last two: its task may be taken over, and it takes no place any more.
        for (change, tag, state, gone, free) in [
            (obj! {}, "", none, true, true),
            (obj! {}, "", expired, true, true),
            (obj! { "generation" => "new" }, "", none, false, false),
            (obj! { "cli_pid" => own }, "", none, false, false),
            (obj! { "bootstrap_pid" => own }, "", none, false, false),
            (obj! { "cli_pid" => Json::Null }, "", none, false, false),
            (
                obj! { "bootstrap_pid" => Json::Null },
                "",
                none,
                false,
                false,
            ),
            (obj! { "state" => "dispatching" }, "", none, false, false),
            (
                obj! { "state" => "outcome_unknown" },
                "",
                none,
                false,
                false,
            ),
            (execution("interactive"), "", none, false, true),
            (execution("interactive"), "", expired, false, true),
            (execution("legacy"), "", none, false, true),
            (obj! { "execution" => Json::Null }, "", expired, false, true),
            (execution("future-mode"), "", expired, false, false),
            (obj! { "socket" => "/other" }, "", none, false, false),
            (obj! {}, &launch, none, false, false),
            (obj! {}, "", &leased, false, false),
            (obj! {}, "", "broken", false, false),
            (obj! { "boot_id" => "malformed" }, "", expired, true, false),
            (obj! { "boot_id" => BOOT }, "", none, true, false),
            (obj! { "boot_id" => BOOT }, "", expired, true, true),
            (obj! { "boot_id" => BOOT }, "", unbound, true, false),
            (timed(-2, -1), "", none, true, true),
            (timed(-1, 1), "", none, true, false),
            (timed(-1, 1), "", expired, true, true),
            (obj! { "boot_id" => Json::Null }, "", none, true, false),
        ] {
            tmux(
                &panes.0,
                &["set-option", "-p", "@mios-worker-launch-id", tag],
            )
            .unwrap();
            std::fs::write(dir.join("state.json"), state).unwrap();
            let row = [row.clone().with(&change)];
            let want = |gone: bool| BTreeSet::from_iter(gone.then(|| launch.clone()));
            let case = format!("{change:?} {tag:.4} {state}");
            assert_eq!(retired_receipts(&ctx, &row, dir), want(gone), "{case}");
            let found = capacity_retired(&ctx, &row, dir, boot());
            assert_eq!(found, want(free), "{case}");
            // Without the time of this start nothing is proven.
            assert_eq!(capacity_retired(&ctx, &row, dir, None), want(false));
        }
    }

    /// A run belongs to one head, holds its ledger alone and wakes when stopped.
    fn runs(dir: &Path) {
        let start = |data: &Json| {
            let run = Arc::new(Run::new(data.clone()));
            lock(&FLEET).runs = vec![run.clone()];
            run
        };
        let ctx = obj! { "head_id" => "h", "generation" => "g" };
        let old = obj! { "head_id" => "h", "generation" => "old" };
        let data = ctx
            .clone()
            .with(&obj! { "run_id" => "r", "agent" => "a", "checksum" => "c" });
        let refused = |ctx: &Json, sum: &str, agent: Option<&str>| {
            let why = code(fleet_authorized(ctx, sum, agent, "r"));
            assert_eq!(
                why, "fleet_explicit_start_required",
                "{ctx:?} {sum} {agent:?}"
            );
        };
        refused(&ctx, "c", None);
        let run = start(&data);
        assert_eq!(
            fleet_authorized(&ctx, "c", Some("a"), "r"),
            Ok(data.clone())
        );
        refused(&old, "c", Some("a"));
        refused(&ctx, "d", Some("a"));
        refused(&ctx, "c", Some("b"));
        assert_eq!(code(stop_run(&old, &data)), "fleet_run_not_owned");
        let started = Instant::now();
        let waiter = std::thread::spawn(move || run.wait(Duration::from_secs(30)));
        let reply = fleet_locked(|| fleet_locked(|| stop_run(&ctx, &data))).unwrap();
        assert_eq!(reply.s("state"), "stopping");
        // Who holds the lock nests; another thread is refused at once.
        let other = || std::thread::spawn(|| code(fleet_try_locked(|| Ok(())))).join();
        let held = fleet_locked(|| fleet_try_locked(|| Ok(other().unwrap())));
        assert_eq!(held, Ok("fleet_control_busy".into()));
        assert!(waiter.join().unwrap() && started.elapsed() < Duration::from_secs(10));
        refused(&ctx, "c", None);

        let store = Ledger {
            root: dir.into(),
            capacity: 1,
        };
        let held = run_lock(&store, "r").unwrap();
        assert_eq!(held.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(code(run_lock(&store, "r")), "fleet_run_already_active");
        assert!(run_lock(&store, "s").is_ok());
        drop(held);
        // Whatever ends the loop, the run and its lock are given up and the reason is kept.
        fleet_refill(start(&data), "t".repeat(32), run_lock(&store, "r").unwrap());
        let last = lock(&FLEET).last.pop().unwrap().1;
        let last = ["state", "head_id", "run_id"].map(|key| last.s(key).to_owned());
        assert_eq!(last, ["blocked", "h", "r"]);
        assert!(lock(&FLEET).runs.is_empty() && run_lock(&store, "r").is_ok());
    }

    #[test]
    fn documents_revisions_and_runs_on_a_live_host() {
        for scenario in [documents, revisions, pages, rounds, retired, runs] {
            scenario(tempfile::tempdir().unwrap().path());
        }
    }
}
