// AI-hint: Who is calling: the witnessed workspace head or worker behind this process, and native pane evidence.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
use super::{
    ancestry, argv,
    common::*,
    desk,
    ledger::{self, Ledger},
    relay,
};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// load_merged() after checking the relay and tmux are enabled.
pub fn settings() -> Res<Arc<Json>> {
    let data = config()?;
    for table in ["mcp.agents", "mcp.tmux"] {
        if !need(&data, table)?.get("enabled").is_some_and(Json::truthy) {
            return blocked("worker_launch_disabled");
        }
    }
    Ok(data)
}
pub fn ledger(directory: Option<&Path>) -> Res<Ledger> {
    let data = settings()?;
    let root = match directory {
        Some(directory) => directory.to_owned(),
        None => relay::agent_relay_directory()?.join("worker-launches"),
    };
    let capacity = match need(&data, "mcp.agents.max_receipts")? {
        Json::Int(count) => *count,
        _ => 0, // refused by the ledger
    };
    Ledger::new(&root, capacity)
}

/// An environment value, "" when unset. Bytes that are not text stay visible, so they match nothing.
fn raw_env(name: &str) -> String {
    std::env::var_os(name).map_or_else(String::new, |value| value.to_string_lossy().into_owned())
}
fn field<'a>(row: &'a Json, key: &str) -> Res<&'a Json> {
    row.get(key)
        .ok_or_else(|| Fail::Other(format!("'{key}' is missing")))
}
fn show(ui: &Json, pane: &str, format: &str) -> Res<String> {
    tmux(
        ui.s("socket"),
        &["display-message", "-p", "-t", pane, format],
    )
}

/// The caller's own pane binding (keys socket, pane, window, session, tmux).
pub fn ambient() -> Res<Json> {
    let (pane, tmux) = (raw_env("TMUX_PANE"), raw_env("TMUX"));
    let ui = if tmux.is_empty() && pane.is_empty() {
        ancestry::head_context()
    } else {
        let parts: Vec<&str> = tmux.rsplitn(3, ',').collect();
        if parts.len() != 3 || !is_pane(&pane) {
            return blocked("visible_workspace_required");
        }
        desk::human_tmux_context(Some(parts[2]), Some(&pane))?.filter(|ui| ui.s("pane") == pane)
    };
    let Some(ui) = ui else {
        return blocked("visible_workspace_required");
    };
    let pane = ui.s("pane").to_owned();
    own_pane(ui, &pane)
}
/// UI, once it binds PANE and this process runs in it.
fn own_pane(ui: Json, pane: &str) -> Res<Json> {
    if ui.s("pane") != pane {
        return blocked("visible_workspace_required");
    }
    let own = i64::from(std::process::id());
    match show(&ui, pane, "#{pane_pid}")?.parse() {
        Ok(pid) if ledger::descendant(own, pid) => Ok(ui),
        _ => blocked("pane_process_not_owned"),
    }
}

/// The head's owned repository root. Its launcher may sit in an unowned or non-Git directory while this
/// process inherited the real project, so the kernel's cwd may stand in, under the same checks.
fn verified_head_worktree(ui: &Json) -> Res<String> {
    let pane_path = show(ui, ui.s("pane"), "#{pane_current_path}")?;
    owned_root(pane_path, || {
        Ok(std::env::current_dir()?.to_string_lossy().into_owned())
    })
}
fn owned_root(pane_path: String, own: impl FnOnce() -> Res<String>) -> Res<String> {
    match ledger::worktree_identity(&pane_path) {
        Ok(_) => Ok(pane_path),
        Err(Fail::Blocked(code))
            if [
                "invalid_worktree_owner",
                "worktree_unverified",
                "worktree_root_required",
            ]
            .contains(&code.as_str()) =>
        {
            let own = own()?;
            ledger::worktree_identity(&own)?;
            Ok(own)
        }
        Err(error) => Err(error),
    }
}

/// A relay message ID binds sender and recipient, so a replaced head gets a fresh one for the same worker.
pub fn startup_message_id(launch_id: &str, generation: &str, reconnect: bool) -> String {
    let key = if reconnect {
        ledger::digest(&arr![launch_id, generation])
    } else {
        launch_id.to_owned()
    };
    format!("startup-{}", key.chars().take(48).collect::<String>())
}

/// One head identity per generation: a fresh workspace never meets an expired head's mailbox.
fn generation_head_id(base: &str, generation: &str) -> String {
    let tag: String = generation
        .to_lowercase()
        .chars()
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9'))
        .take(8)
        .collect();
    if tag.is_empty() {
        base.to_owned()
    } else {
        format!("{base}-{tag}")
    }
}
/// The part of HEAD_ID that outlives its generation; None when its tail names another one.
fn base_head_id<'a>(head_id: &'a str, generation: &str) -> Option<&'a str> {
    let base = if !generation.is_empty() {
        head_id.strip_suffix(&generation_head_id("", generation))?
    } else {
        match head_id.rsplit_once('-') {
            Some((base, tag)) if matches("[0-9a-f]{8}", tag) => base,
            _ => head_id,
        }
    };
    Some(base).filter(|base| !base.is_empty())
}
/// Whether ROW was made for an earlier generation of this head: the same tmux server, head name, account and repository.
/// CTX is a head context, or the request of a new launch.
pub fn same_lineage(row: &Json, ctx: &Json) -> bool {
    let base = base_head_id(row.s("head_id"), row.s("generation"));
    if row.s("socket").is_empty()
        || row.s("socket") != ctx.s("socket")
        || base.is_none()
        || base != base_head_id(ctx.s("head_id"), ctx.s("generation"))
    {
        return false;
    }
    let same = || -> Res<bool> {
        if row.get("profile").is_some_and(|held| *held != Json::Null) {
            let home = account_home().to_string_lossy().into_owned();
            let [held, now] = [row, ctx].map(ledger::without_local_runtime);
            ledger::check_profile(&held?, &now?, &home)?;
        }
        let there = |path: &str| !path.is_empty() && std::fs::symlink_metadata(path).is_ok();
        let mut paths = vec![row.s("worktree"), row.s("head_worktree")];
        if ctx.s("head_worktree").is_empty() {
            paths.push(ctx.s("worktree"));
        }
        paths.retain(|path| there(path));
        // The head's own folder must exist.
        paths.extend(Some(ctx.s("head_worktree")).filter(|path| !path.is_empty()));
        let mut repositories = std::collections::BTreeSet::new();
        for path in paths {
            repositories.insert(ledger::worktree_identity(path)?.1);
        }
        Ok(repositories.len() <= 1)
    };
    same().unwrap_or(false)
}

/// Python's `_head_context` dict.
pub fn head_context(require_worktree: bool) -> Res<Json> {
    let ui = ambient()?;
    let pane = ui.s("pane");
    if show(&ui, pane, "#{@mios-workspace-head}|#{@mios-agent-role}")? != format!("{pane}|head") {
        return blocked("not_workspace_head");
    }
    let data = settings()?;
    let receipt = desk::workspace_call("launch-context", Some(&ui), obj! {})?;
    if !receipt.get("managed").is_some_and(Json::truthy)
        || receipt.s("head") != pane
        || receipt.s("window") != ui.s("window")
    {
        return blocked("wrong_workspace");
    }
    let head = need(&data, "mcp.tmux.workspace.head")?;
    let (_, env) = argv::head_brief_args("", head, &["context".into()])?;
    let base = env
        .iter()
        .find(|(name, _)| name == "MIOS_HEAD_RELAY_ID")
        .ok_or("the head has no relay id")?;
    let generation = field(&receipt, "generation")?;
    let tag = generation.as_str().ok_or("the generation is not text")?;
    let head_id = generation_head_id(&base.1, tag);
    let (worktree, blocker) = match verified_head_worktree(&ui) {
        Ok(path) => (Some(path), None),
        Err(Fail::Blocked(code)) if !require_worktree => (None, Some(code)),
        Err(error) => return Err(error),
    };
    Ok(obj! {
        "ui" => ui, "generation" => generation, "head_id" => head_id, "head_pane" => pane,
        "socket" => ui.s("socket"), "window" => ui.s("window"), "session" => ui.s("session"),
        "visible" => field(&receipt, "visible")?, "profile" => ledger::profile(),
        "head_worktree" => worktree, "worktree_blocker" => blocker,
    })
}
pub fn matches_head(row: &Json, ctx: &Json) -> bool {
    [
        "head_id",
        "head_pane",
        "socket",
        "window",
        "session",
        "generation",
    ]
    .iter()
    .all(|key| row.get(key) == ctx.get(key))
}

/// Only a declared env-only contract makes a missing key a login blocker: `required_credentials`
/// alone proves nothing, since an interactive account may use a keyring or browser login.
pub fn provider_preflight(row: &Json) -> Res<String> {
    match row.get("interactive_auth") {
        None => Ok("unverified".into()),
        Some(Json::Str(mode)) if mode == "native" => Ok("unverified".into()),
        Some(Json::Str(mode)) if mode == "env-only" => {
            let keys = row.list("required_credentials");
            let named = |key: &Json| key.as_str().is_some_and(|k| matches(r"[A-Z][A-Z0-9_]*", k));
            if keys.is_empty() || !keys.iter().all(named) {
                return blocked("invalid_provider_auth_policy");
            }
            let set = keys
                .iter()
                .filter_map(Json::as_str)
                .all(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()));
            Ok(if set { "unverified" } else { "login_required" }.into())
        }
        Some(_) => blocked("unsupported_provider_auth_policy"),
    }
}
pub fn native_executable(row: &Json) -> Res<PathBuf> {
    let table = agent_cli_config()?;
    let folder = match field(row, "kind")?.as_str() {
        Some("npm") => "npm/bin",
        Some("native") => "native",
        _ => "bin",
    };
    // Without a prefix the path would name a program beneath the current directory.
    let prefix = field(&table, "linux_prefix")?.as_str();
    let prefix = Path::new(prefix.ok_or("[agent_cli].linux_prefix is not text")?);
    let path = prefix.join(folder).join(row.s("name"));
    if !executable(&path) {
        return blocked("harness_not_installed");
    }
    Ok(path)
}

/// Read-only evidence. Never adopt a fleet worker as a releasable helper.
pub fn native_slot(
    ledger: &Ledger,
    ui: &Json,
    pane: &str,
    info: &Json,
    launch: &str,
    generation: &str,
) -> Res<Option<Json>> {
    let number = info.s("slot");
    if !is_hex(launch)
        || info.s("owner") != launch
        || !info.is_true("isAlive")
        || info.s("workerHead") != ui.s("pane")
        || !matches("[0-9]+", number)
    {
        return Ok(None);
    }
    let Some(row) = ledger.get(launch)? else {
        return Ok(None);
    };
    let adopted = row.is_true("adopted");
    let state = if adopted { "viewing" } else { "cli_started" };
    let expected = [
        ("launch_id", launch),
        ("generation", generation),
        ("state", state),
        ("pane", pane),
        ("head_pane", ui.s("pane")),
        ("socket", ui.s("socket")),
        ("session", ui.s("session")),
        ("window", ui.s("window")),
    ];
    let child = row.int(if adopted { "viewer_pid" } else { "cli_pid" });
    let (Some(pid), Some(child)) = (row.int("bootstrap_pid"), child) else {
        return Ok(None);
    };
    if expected
        .iter()
        .any(|(key, value)| row.get(key).and_then(Json::as_str) != Some(*value))
        || pid.to_string() != info.s("pid")
        || !started_at(pid, &row).unwrap_or(false)
        || !ledger::descendant(child, pid)
    {
        return Ok(None);
    }
    let mut slot = obj! {
        "slot" => number.parse::<i64>().map_err(|error| error.to_string())?, "paneId" => pane,
        "pid" => info.s("pid"), "size" => field(info, "size")?, "dynamic" => true,
        "isAlive" => true, "busy" => true, "agentKind" => field(&row, "agent")?,
        "workerId" => field(&row, "worker_id")?, "taskId" => field(&row, "task_id")?, "source" => "fleet",
    };
    if adopted {
        let running = lane_running(&row);
        slot = slot.with(&obj! {
            "source" => "adopted", "viewer" => true, "counted" => false, "busy" => running,
            "laneState" => if running { "running" } else { "finished" }, "caption" => row.get("caption"),
        });
    }
    Ok(Some(slot))
}
/// PID is still the process this receipt recorded, not a reuse of its number.
fn started_at(pid: i64, row: &Json) -> Res<bool> {
    let start = ledger::process_identity(pid)?.1;
    Ok(row.int("bootstrap_start") == i64::try_from(start).ok())
}

pub fn worker_window_allowed(ui: &Json, row: &Json) -> Res<bool> {
    let head = row.s("head_pane").trim_start_matches('%');
    Ok(ui.get("window") == row.get("window")
        || matches("[0-9]+", head) && ui.s("session") == format!("mios-workspace-{head}"))
}

/// This process's own checkout root and its revision. Unlike a head, a worker may stand in a folder below the root.
pub fn own_worktree() -> Res<(String, String)> {
    let folder = std::env::current_dir()?.canonicalize()?;
    let here = folder.to_string_lossy().into_owned();
    match ledger::worktree_identity(&here) {
        Ok((revision, _)) => Ok((here, revision)),
        Err(Fail::Blocked(code)) if code == "worktree_root_required" => {
            let ask = ["git", "-C", &here, "rev-parse", "--show-toplevel"];
            let top = output(&ask, Duration::from_secs(3)).unwrap_or_default();
            let top = top.trim().to_owned();
            if top.is_empty() || !folder.starts_with(&top) {
                return blocked("worktree_unverified");
            }
            let revision = ledger::worktree_identity(&top)?.0;
            Ok((top, revision))
        }
        Err(error) => Err(error),
    }
}

/// The pane a worker of this process would be in. The names of a pane prove nothing yet.
struct WorkerPane {
    pane: String,
    /// Its binding; None when that cannot be read.
    ui: Option<Json>,
    /// Named by tmux itself, not by the launcher or the process tree.
    ambient: bool,
}
fn marker() -> String {
    raw_env("MIOS_WORKER_LAUNCH_ID")
}
/// None for an ordinary terminal client; refused when this process says it is a worker.
fn no_worker<T>() -> Res<Option<T>> {
    if !marker().is_empty() || raw_env("MIOS_AGENT_ROLE") == "worker" {
        return blocked("worker_context_unavailable");
    }
    Ok(None)
}
fn worker_pane() -> Res<Option<WorkerPane>> {
    let named = |socket, pane| Some((raw_env(socket), raw_env(pane)));
    let given = |found: &(String, String)| !found.0.is_empty() && !found.1.is_empty();
    let ambient = named("TMUX", "TMUX_PANE").filter(given);
    let Some((socket, pane)) = ambient
        .clone()
        .or_else(|| named("MIOS_TMUX_UI_SOCKET", "MIOS_TMUX_UI_PANE").filter(given))
    else {
        return match ancestry::worker_context() {
            Some(ui) => Ok(Some(WorkerPane {
                pane: ui.s("pane").to_owned(),
                ui: Some(ui),
                ambient: false,
            })),
            None => no_worker(),
        };
    };
    let ambient = ambient.is_some();
    let socket = match ambient {
        true => socket.rsplitn(3, ',').last().unwrap_or_default().to_owned(),
        false => socket,
    };
    if !is_pane(&pane) || !socket.starts_with('/') {
        return no_worker();
    }
    // An unreadable policy is an error, not proof that this pane has no worker.
    need(&*config()?, "terminal.desktop.namespace")?;
    let ui = desk::human_tmux_context(Some(&socket), Some(&pane));
    Ok(Some(WorkerPane {
        ui: ui.unwrap_or(None),
        pane,
        ambient,
    }))
}

/// The slot of a nested workflow this process works in, for a worker that no launch receipt names.
pub fn slot_worker() -> Option<Json> {
    if !marker().is_empty() {
        return None;
    }
    let WorkerPane { pane, ui, ambient } = worker_pane().ok()??;
    let ui = ui.filter(|ui| ui.s("pane") == pane)?;
    if ambient {
        self::ambient().ok()?;
    }
    let format = "#{pane_dead}|#{pane_pid}|#{@mios-workspace-head}|#{@mios-workspace-worker}|#{@mios-workspace-slot}|#{@mios-agent-role}|#{@mios-workspace-task-id}|#{@mios-mcp-owner}|#{@mios-worker-launch-id}";
    let shown = show(&ui, &pane, format).ok()?;
    let fields: Vec<&str> = shown.split('|').collect();
    let ["0", pid, head, worker_of, slot, role, task, owner, ""] = fields[..] else {
        return None;
    };
    let own = i64::from(std::process::id());
    if head == pane
        || !is_pane(worker_of)
        || owner.is_empty()
        || !(matches("[0-9]+", slot) || role == "worker")
        || !(task.is_empty() || is_id(task))
        || !pid.parse().is_ok_and(|pid| ledger::descendant(own, pid))
    {
        return None;
    }
    let (worktree, revision) = own_worktree().ok()?;
    let mut found = obj! {
        "source" => "nested_workflow", "head_pane" => worker_of, "pane" => pane, "worktree" => worktree,
        "revision" => revision,
    };
    if let Ok(slot) = slot.parse::<i64>() {
        found.put("slot", slot);
    }
    if !task.is_empty() {
        found.put("task_id", task);
        found.put("current_task_id", task);
    }
    let id = raw_env("MIOS_WORKER_AGENT_ID");
    if is_id(&id) {
        found.put("worker_id", id);
    }
    Some(found)
}

/// The worker behind this process, from witnessed pane metadata and never a caller-selected receipt.
/// None for an ordinary terminal client with no launch tag.
pub fn find_worker() -> Res<Option<(Ledger, Json)>> {
    let marker = marker();
    let Some(found) = worker_pane()? else {
        return Ok(None);
    };
    let pane = found.pane;
    let Some(candidate) = found.ui else {
        return no_worker();
    };
    let Ok(tag) = show(&candidate, &pane, "#{@mios-worker-launch-id}") else {
        return no_worker();
    };
    if tag.is_empty() && marker.is_empty() {
        return Ok(None);
    }
    if !is_hex(&tag) || (!marker.is_empty() && marker != tag) {
        return blocked("worker_binding_changed");
    }
    let ui = if found.ambient {
        ambient()?
    } else {
        own_pane(candidate, &pane)?
    };
    let ledger = ledger(None)?;
    let row = match ledger.get(&tag)? {
        Some(row)
            if row.s("pane") == pane
                && row.s("socket") == ui.s("socket")
                && worker_window_allowed(&ui, &row)? =>
        {
            row
        }
        _ => return blocked("worker_binding_changed"),
    };
    if !["bootstrapping", "bootstrap_registered", "cli_started"].contains(&row.s("state")) {
        return blocked("worker_not_active");
    }
    let Some(pid) = row.int("bootstrap_pid") else {
        return blocked("worker_binding_changed");
    };
    let format = "#{@mios-workspace-worker}|#{@mios-mcp-owner}|#{pane_pid}";
    if show(&ui, &pane, format)? != format!("{}|{tag}|{pid}", row.s("head_pane")) {
        return blocked("worker_binding_changed");
    }
    if !started_at(pid, &row)? || !ledger::descendant(i64::from(std::process::id()), pid) {
        return blocked("worker_process_changed");
    }
    Ok(Some((ledger, row)))
}

/// Kernel evidence for an external lane: alive, this account; its start time.
pub fn lane_identity(pid: i64) -> Res<Json> {
    let refuse = |error: io::Error| match error.raw_os_error() {
        Some(libc::ENOENT | libc::ESRCH) => Fail::Blocked("adopt_pid_not_running".into()),
        _ => Fail::Blocked("adopt_pid_unverified".into()),
    };
    let root = PathBuf::from(format!("/proc/{pid}"));
    if std::fs::metadata(&root).map_err(refuse)?.uid() != uid() {
        return blocked("adopt_pid_not_owned");
    }
    let stat = std::fs::read(root.join("stat")).map_err(refuse)?;
    let stat = text(&stat);
    let mut fields = stat
        .rsplit_once(") ")
        .map_or("", |(_, rest)| rest)
        .split_whitespace();
    let state = fields.next();
    if matches!(state, Some("Z" | "X")) {
        return blocked("adopt_pid_not_running");
    }
    match fields.nth(18).and_then(|start| start.parse().ok()) {
        Some(start) => Ok(Json::Int(start)),
        None => blocked("adopt_pid_unverified"),
    }
}
pub fn lane_running(row: &Json) -> bool {
    row.int("lane_pid")
        .and_then(|pid| lane_identity(pid).ok())
        .is_some_and(|start| row.get("lane_start") == Some(&start))
}

/// Python's (ui, head_ui) as a two-item list, once this pane process carries every launch tag.
pub fn startup_witness(row: &Json, launch_id: &str) -> Res<Json> {
    let ui = ambient()?;
    if ui.s("socket") != row.s("socket") || !worker_window_allowed(&ui, row)? {
        return blocked("worker_wrong_workspace");
    }
    let head_pane = row.s("head_pane");
    let own = std::process::id().to_string();
    let expected = [launch_id, head_pane, launch_id, &own];
    let format =
        "#{@mios-worker-launch-id}|#{@mios-workspace-worker}|#{@mios-mcp-owner}|#{pane_pid}";
    // The pane's process starts before its tags are set: wait for them, but never past a wrong one.
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let shown = show(&ui, ui.s("pane"), format)?;
        let marks: Vec<&str> = shown.split('|').collect();
        if marks == expected {
            break;
        }
        let wrong = marks
            .iter()
            .zip(expected)
            .any(|(mark, value)| !mark.is_empty() && *mark != value);
        if wrong || Instant::now() >= end {
            return blocked("worker_binding_unverified");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let head_ui = ui.clone().with(&obj! {
        "pane" => head_pane, "session" => field(row, "session")?, "window" => field(row, "window")?,
    });
    let head = desk::workspace_call("launch-context", Some(&head_ui), obj! {})?;
    if !head.get("managed").is_some_and(Json::truthy)
        || head.get("generation") != Some(field(row, "generation")?)
        || head.s("head") != head_pane
    {
        return blocked("stale_generation");
    }
    Ok(arr![ui, head_ui])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, process::Command};

    /// Runs in a pane or a child with its own environment; answers in the file HEADCTX_OUT names.
    #[test]
    #[ignore = "started by the other tests"]
    fn probe() {
        let ask = strict_json(&env("HEADCTX_ASK").unwrap()).unwrap();
        let row = ask.get("row").cloned().unwrap_or(Json::Null);
        let answer = match ask.s("do") {
            "ambient" => ambient(),
            "head" => head_context(ask.is_true("strict")),
            "find" => find_worker().map(|found| found.map(|(_, row)| row).to_json()),
            "adopt" => Ok(super::super::worker::call(
                super::super::names::ADOPT,
                &obj! {},
            )),
            "witness" => startup_witness(&row, ask.s("launch")),
            "slot" => Ok(slot_worker().to_json()),
            "auth" => provider_preflight(&row).map(|text| text.to_json()),
            _ => native_executable(&row).map(|path| path.to_string_lossy().to_json()),
        };
        let answer = match answer {
            Ok(value) => obj! { "ok" => value },
            Err(Fail::Blocked(code)) => obj! { "blocked" => code },
            Err(error) => obj! { "error" => error.to_string() },
        };
        let out = env("HEADCTX_OUT").unwrap();
        fs::write(format!("{out}.part"), answer.dumps(true, true)).unwrap();
        fs::rename(format!("{out}.part"), out).unwrap();
    }

    fn run(cmd: &mut Command) -> String {
        let done = cmd.output().unwrap();
        assert!(done.status.success(), "{cmd:?}: {}", text(&done.stderr));
        text(&done.stdout).trim_end().to_owned()
    }
    const PROBE: &str = "front::headctx::tests::probe --exact --ignored --nocapture --quiet";

    /// A private tmux server with a head pane %0 and a worker pane %1, and a stub workspace adapter.
    struct Desk {
        root: tempfile::TempDir,
        asked: std::cell::Cell<u32>,
    }
    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = self.tmux_command().arg("kill-server").output();
        }
    }
    impl Desk {
        fn new() -> Desk {
            let root = tempfile::Builder::new().prefix("hc").tempdir().unwrap();
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let desk = Desk {
                root,
                asked: Default::default(),
            };
            for dir in ["state/worker-launches", "repo/sub", "cli/npm/bin"] {
                fs::create_dir_all(desk.path(dir)).unwrap();
            }
            let relay = desk.path("relay");
            let body = format!("#!/bin/sh\ncat >/dev/null\ncat {}\n", desk.path("receipt"));
            fs::write(&relay, body).unwrap();
            fs::write(desk.path("cli/npm/bin/tool"), "").unwrap();
            for private in ["state/worker-launches", "relay", "cli/npm/bin/tool"] {
                let mode = fs::Permissions::from_mode(0o700);
                fs::set_permissions(desk.path(private), mode).unwrap();
            }
            let toml = format!(
                r#"
                [terminal.desktop]
                namespace = "mios-human"
                session = "ops"
                [agent_cli]
                enabled = true
                linux_prefix = "{}"
                [mcp]
                python = "python3"
                [mcp.agents]
                enabled = true
                max_receipts = 4
                binary = "{relay}"
                [mcp.tmux]
                enabled = true
                [mcp.tmux.workspace.head]
                prompt_file = "/none"
                "#,
                desk.path("cli")
            );
            fs::write(desk.path("mios.toml"), toml).unwrap();
            desk.receipt("g1", true);
            let git = "git init -q . && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m t";
            run(Command::new("sh")
                .args(["-c", git])
                .current_dir(desk.path("repo")));
            let mut start = desk.tmux_command();
            start.args(["-f", "/dev/null", "new-session", "-d", "-s", "ops"]);
            run(start.args(["-x", "120", "-y", "40", "sleep 600"]));
            desk.tmux(&["split-window", "-d", "-t", "%0", "sleep 600"]);
            desk
        }
        fn path(&self, name: &str) -> String {
            self.root.path().join(name).to_string_lossy().into_owned()
        }
        fn receipt(&self, generation: &str, managed: bool) {
            let result = obj! { "managed" => managed, "head" => "%0", "window" => "@0", "generation" => generation, "visible" => true };
            let receipt = obj! { "ok" => true, "result" => result };
            fs::write(self.path("receipt"), receipt.dumps(false, true)).unwrap();
        }
        /// Runs CHECK while mios.toml lacks the lines that hold WORD.
        fn without(&self, word: &str, check: impl FnOnce()) {
            let toml = fs::read_to_string(self.path("mios.toml")).unwrap();
            let kept: Vec<&str> = toml.lines().filter(|line| !line.contains(word)).collect();
            fs::write(self.path("mios.toml"), kept.join("\n")).unwrap();
            check();
            fs::write(self.path("mios.toml"), toml).unwrap();
        }
        fn tmux_command(&self) -> Command {
            let mut cmd = Command::new("tmux");
            cmd.args(["-u", "-S", &self.path("mios-human")]);
            cmd.env_remove("TMUX").env_remove("TMUX_PANE");
            cmd
        }
        fn tmux(&self, args: &[&str]) -> String {
            run(self.tmux_command().args(args))
        }
        fn tag(&self, pane: &str, name: &str, value: &str) {
            self.tmux(&["set", "-p", "-t", pane, name, value]);
        }
        /// ASK's answer. In a pane, the shell waits for `ready(pid)` and then becomes the probe.
        fn ask(&self, pane: Option<&str>, dir: &str, ask: Json, ready: impl Fn(i64)) -> Json {
            self.asked.set(self.asked.get() + 1);
            let out = self.path(&format!("out{}", self.asked.get()));
            let exe = std::env::current_exe().unwrap();
            let clean = "env -u MIOS_WORKER_LAUNCH_ID -u MIOS_AGENT_ROLE -u MIOS_TOML_ROOT";
            let mut words: Vec<String> = clean.split(' ').map(String::from).collect();
            let root = self.path("");
            words.extend([
                format!("HOME={root}"),
                format!("XDG_CONFIG_HOME={root}"),
                format!("MIOS_VENDOR_TOML={root}mios.toml"),
                format!("MIOS_VENDOR_TOML_D={root}none"),
                format!("MIOS_HOST_TOML={root}none.toml"),
                format!("MIOS_AGENT_RELAY_STATE={root}state"),
                format!("HEADCTX_ASK={}", ask.dumps(false, true)),
                format!("HEADCTX_OUT={out}"),
                exe.to_string_lossy().into_owned(),
            ]);
            words.extend(PROBE.split(' ').map(String::from));
            let vars = ask.get("env").into_iter().flat_map(Json::rows);
            let vars = vars.map(|(key, value)| format!("{key}={}", value.as_str().unwrap()));
            let first = clean.split(' ').count();
            words.splice(first..first, vars);
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            let Some(pane) = pane else {
                run(Command::new(words[0])
                    .args(&words[1..])
                    .current_dir(self.path(dir)));
                return strict_json(&fs::read_to_string(out).unwrap()).unwrap();
            };
            // `from`: the probe runs in that directory while the pane's own process stays in DIR.
            let start = match ask.s("from") {
                "" => format!("exec {}", sh_join(&words)),
                from => format!("(cd {} && {}); sleep 60", self.path(from), sh_join(&words)),
            };
            let line = format!("until [ -e {out}.go ]; do sleep .02; done; {start}");
            let dir = self.path(dir);
            self.tmux(&["respawn-pane", "-k", "-t", pane, "-c", &dir, &line]);
            self.tmux(&["set", "-p", "-t", pane, "remain-on-exit", "on"]);
            let pid = self.tmux(&["display-message", "-p", "-t", pane, "#{pane_pid}"]);
            ready(pid.parse().unwrap());
            fs::write(format!("{out}.go"), "").unwrap();
            let end = Instant::now() + Duration::from_secs(30);
            while !Path::new(&out).exists() {
                assert!(Instant::now() < end, "no answer from the pane");
                std::thread::sleep(Duration::from_millis(10));
            }
            strict_json(&fs::read_to_string(out).unwrap()).unwrap()
        }
    }

    fn worker(desk: &Desk) {
        let launch = "a".repeat(64);
        let store = Ledger::new(Path::new(&desk.path("state/worker-launches")), 4).unwrap();
        let row = obj! {
            "launch_id" => launch, "pane" => "%1", "head_pane" => "%0", "socket" => desk.path("mios-human"),
            "window" => "@0", "session" => "ops", "generation" => "g1", "state" => "cli_started",
        };
        let bound = |ask: Json, change: Json| {
            desk.ask(Some("%1"), "repo", ask, |pid| {
                let start = ledger::process_identity(pid).unwrap().1;
                let own = obj! { "bootstrap_pid" => pid, "bootstrap_start" => start };
                store.write(&row.clone().with(&own).with(&change)).unwrap();
            })
        };
        let find = |change| bound(obj! { "do" => "find" }, change);
        let witness = |launch: &str, row: &Json| {
            let ask = obj! { "do" => "witness", "launch" => launch, "row" => row };
            desk.ask(Some("%1"), "repo", ask, |_| ())
        };
        assert_eq!(find(obj! {}).get("ok"), Some(&Json::Null));
        // Tags that never arrive end the wait.
        let untagged = witness(&launch, &row);
        assert_eq!(untagged.s("blocked"), "worker_binding_unverified");
        desk.tag("%1", "@mios-worker-launch-id", &launch);
        desk.tag("%1", "@mios-mcp-owner", &launch);
        assert_eq!(find(obj! {}).s("blocked"), "worker_binding_changed");
        desk.tag("%1", "@mios-workspace-worker", "%0");
        let found = find(obj! {});
        assert_eq!(found.get("ok").unwrap().s("launch_id"), launch, "{found:?}");
        // Its own launch id is accepted, another one never, whatever the receipt says.
        for (id, code) in [(&launch, ""), (&"b".repeat(64), "worker_binding_changed")] {
            let named = obj! { "do" => "find", "env" => obj! { "MIOS_WORKER_LAUNCH_ID" => id } };
            assert_eq!(bound(named, obj! {}).s("blocked"), code, "{id}");
        }
        // A worker adopts nothing.
        let refused = bound(obj! { "do" => "adopt" }, obj! {});
        assert_eq!(
            refused.get("ok").unwrap().s("blocker"),
            "not_workspace_head"
        );
        for (change, code) in [
            (obj! { "bootstrap_start" => 5 }, "worker_process_changed"),
            (obj! { "bootstrap_pid" => 5 }, "worker_binding_changed"),
            (obj! { "window" => "@5" }, "worker_binding_changed"),
            (obj! { "state" => "exited" }, "worker_not_active"),
        ] {
            assert_eq!(find(change.clone()).s("blocked"), code, "{change:?}");
        }

        let answer = witness(&launch, &row);
        let pair = answer.list("ok");
        assert_eq!((pair[0].s("pane"), pair[1].s("pane")), ("%1", "%0"));
        let other = witness(&"b".repeat(64), &row);
        assert_eq!(other.s("blocked"), "worker_binding_unverified");
        desk.receipt("g2", true);
        assert_eq!(witness(&launch, &row).s("blocked"), "stale_generation");
        // Two missing generations are not a match, and no head is named without its session.
        let gone = r#"{"ok": true, "result": {"managed": true, "head": "%0"}}"#;
        fs::write(desk.path("receipt"), gone).unwrap();
        for key in ["generation", "session"] {
            let mut row = row.clone();
            row.take(key);
            let error = format!("'{key}' is missing");
            assert_eq!(witness(&launch, &row).s("error"), error);
        }
        // Without its policy the pane cannot be read, which does not make it an ordinary terminal.
        desk.without("namespace", || {
            assert!(find(obj! {}).s("error").contains("namespace"));
        });
    }

    /// A worker of a nested workflow has a tagged pane and no receipt.
    fn slot(desk: &Desk) {
        let ask = |dir: &str, env: Json| {
            let ask = obj! { "do" => "slot", "env" => env };
            desk.ask(Some("%1"), dir, ask, |_| ()).take("ok").unwrap()
        };
        let none = || obj! {};
        assert_eq!(ask("repo", none()), Json::Null);
        for (name, value) in [("worker", "%0"), ("slot", "3"), ("task-id", "T-1")] {
            desk.tag("%1", &format!("@mios-workspace-{name}"), value);
        }
        assert_eq!(ask("repo", none()), Json::Null);
        desk.tag("%1", "@mios-mcp-owner", "lease");
        let found = ask("repo/sub", obj! { "MIOS_WORKER_AGENT_ID" => "w1" });
        let revision = ledger::worktree_identity(&desk.path("repo")).unwrap().0;
        let want = obj! {
            "source" => "nested_workflow", "head_pane" => "%0", "pane" => "%1", "worktree" => desk.path("repo"),
            "revision" => revision, "slot" => 3, "task_id" => "T-1", "current_task_id" => "T-1", "worker_id" => "w1",
        };
        assert_eq!(ledger::canonical(&found), ledger::canonical(&want));
        // Outside a checkout, as a named launch, or with a task that is no ID, it is no slot.
        assert_eq!(ask("cli", none()), Json::Null);
        assert_eq!(
            ask("repo", obj! { "MIOS_WORKER_LAUNCH_ID" => "a".repeat(64) }),
            Json::Null
        );
        desk.tag("%1", "@mios-workspace-task-id", "no id");
        assert_eq!(ask("repo", none()), Json::Null);
        for name in [
            "workspace-worker",
            "workspace-slot",
            "workspace-task-id",
            "mcp-owner",
        ] {
            desk.tmux(&["set", "-pu", "-t", "%1", &format!("@mios-{name}")]);
        }
    }

    /// Only an earlier generation of the same head, account, tmux server and repository is this head's own.
    fn lineage() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for name in ["a", "b"] {
            let git = "git -c user.name=t -c user.email=t@t";
            let script = format!("git init -q {name}; cd {name}; {git} commit -q --allow-empty -m t; git worktree add -q --detach ../{name}2");
            run(Command::new("sh").args(["-ec", &script]).current_dir(&root));
        }
        let at = |name: &str| root.join(name).to_string_lossy().into_owned();
        let home = account_home().to_string_lossy().into_owned();
        let row = obj! {
            "head_id" => "h-old1", "generation" => "old1", "socket" => "/s", "profile" => obj! { "HOME" => &*home },
            "worktree" => at("a2"), "head_worktree" => at("a"),
        };
        let ctx = obj! {
            "head_id" => "h-new1", "generation" => "new1", "socket" => "/s", "profile" => obj! { "HOME" => &*home },
            "head_worktree" => at("a"),
        };
        for (here, now, want) in [
            (obj! {}, obj! {}, true),
            (
                obj! { "worktree" => at("gone"), "head_worktree" => Json::Null },
                obj! {},
                true,
            ),
            (
                obj! { "profile" => Json::Null },
                obj! { "profile" => Json::Null },
                true,
            ),
            (
                obj! { "generation" => "", "head_id" => "h-0123abcd" },
                obj! {},
                true,
            ),
            (
                obj! {},
                obj! { "head_worktree" => Json::Null, "worktree" => at("a2") },
                true,
            ),
            (obj! { "head_id" => "i-old1" }, obj! {}, false),
            (obj! { "generation" => "old2" }, obj! {}, false),
            (obj! { "socket" => "/t" }, obj! {}, false),
            (obj! { "socket" => "" }, obj! { "socket" => "" }, false),
            (
                obj! { "profile" => obj! { "HOME" => "/other" } },
                obj! {},
                false,
            ),
            (obj! { "worktree" => at("b2") }, obj! {}, false),
            (obj! {}, obj! { "head_worktree" => at("b") }, false),
            (obj! {}, obj! { "head_worktree" => at("gone") }, false),
        ] {
            let (here, now) = (row.clone().with(&here), ctx.clone().with(&now));
            assert_eq!(same_lineage(&here, &now), want, "{here:?} {now:?}");
        }
    }

    fn head(desk: &Desk) {
        let head = |dir: &str, strict: bool, from: &str| {
            let ask = obj! { "do" => "head", "strict" => strict, "from" => from };
            desk.ask(Some("%0"), dir, ask, |_| ())
        };
        desk.receipt("g1", true);
        assert_eq!(head("repo", true, "").s("blocked"), "not_workspace_head");
        desk.tag("%0", "@mios-workspace-head", "%0");
        desk.tag("%0", "@mios-agent-role", "head");
        desk.receipt("AB-cdef0123456", true);
        let answer = head("repo", true, "");
        let ctx = answer.get("ok").unwrap();
        let id = ctx.s("head_id");
        assert!(
            id.starts_with("head-") && id.ends_with("-abcdef01"),
            "{ctx:?}"
        );
        assert_eq!(
            ["head_worktree", "window", "session", "generation"].map(|key| ctx.s(key)),
            [&desk.path("repo"), "@0", "ops", "AB-cdef0123456"]
        );
        let below = head("repo/sub", true, "");
        assert_eq!(below.s("blocked"), "worktree_root_required");
        let loose = head("repo/sub", false, "");
        let ctx = loose.get("ok").unwrap();
        assert_eq!(ctx.get("head_worktree"), Some(&Json::Null));
        assert_eq!(ctx.s("worktree_blocker"), "worktree_root_required");
        let own = head("repo/sub", true, "repo");
        assert_eq!(own.get("ok").unwrap().s("head_worktree"), desk.path("repo"));

        // The pane's address alone is no binding: this process is not in it.
        let pid = desk.tmux(&["display-message", "-p", "#{pid}"]);
        let env =
            obj! { "TMUX" => format!("{},{pid},0", desk.path("mios-human")), "TMUX_PANE" => "%0" };
        let outside = obj! { "do" => "head", "strict" => true, "env" => env };
        let outside = desk.ask(None, "repo", outside, |_| ());
        assert_eq!(outside.s("blocked"), "pane_process_not_owned");
        desk.receipt("g1", false);
        assert_eq!(head("repo", true, "").s("blocked"), "wrong_workspace");
    }

    fn program(desk: &Desk) {
        let tool = |row: Json| {
            let ask = obj! { "do" => "executable", "row" => row };
            desk.ask(None, "cli", ask, |_| ())
        };
        let npm = obj! { "kind" => "npm", "name" => "tool" };
        assert_eq!(tool(npm.clone()).s("ok"), desk.path("cli/npm/bin/tool"));
        let native = tool(obj! { "kind" => "native", "name" => "tool" });
        assert_eq!(native.s("blocked"), "harness_not_installed");
        assert!(tool(obj! { "name" => "tool" }).has("error"));
        // npm/bin/tool also exists beneath the current directory.
        desk.without("linux_prefix", || {
            assert_eq!(tool(npm).s("error"), "'linux_prefix' is missing");
        });
    }

    #[test]
    fn panes_and_programs_are_proved_live() {
        lineage();
        let desk = Desk::new();
        slot(&desk);
        worker(&desk);
        head(&desk);
        program(&desk);
    }

    /// The pane's own repository, or else this process's own, and nothing else.
    fn a_head_works_in_an_owned_repository_root() {
        let held = tempfile::tempdir().unwrap();
        let root = held.path().canonicalize().unwrap();
        let at = |name: &str| root.join(name).to_string_lossy().into_owned();
        for dir in ["owned", "plain", "above/home/project/src", "foreign"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for repo in ["owned", "above", "above/home/project"] {
            let git = "git init -q . && git -c user.name=t -c user.email=t@t commit -q --allow-empty -m t";
            run(Command::new("sh").args(["-c", git]).current_dir(at(repo)));
        }
        // Root may give a folder away; anyone else already owns nothing of /.
        let foreign = match std::os::unix::fs::chown(at("foreign"), Some(65534), None) {
            Ok(()) => at("foreign"),
            Err(_) => "/".into(),
        };
        let (owner, subfolder) = ("invalid_worktree_owner", "worktree_root_required");
        // The process's folder is "" where it must not be looked at.
        for (pane, own, want) in [
            (at("owned"), String::new(), Ok("owned")),
            (foreign.clone(), at("owned"), Ok("owned")),
            (at("plain"), at("owned"), Ok("owned")),
            (
                at("above/home"),
                at("above/home/project"),
                Ok("above/home/project"),
            ),
            (at("above/home"), at("owned"), Ok("owned")),
            (foreign.clone(), foreign.clone(), Err(owner)),
            (at("above/home"), foreign, Err(owner)),
            (at("above/home"), at("above/home"), Err(subfolder)),
            (
                at("above/home"),
                at("above/home/project/src"),
                Err(subfolder),
            ),
            (at("owned/missing"), String::new(), Err("invalid_worktree")),
            (
                at("above/home/missing"),
                String::new(),
                Err("invalid_worktree"),
            ),
        ] {
            let case = format!("{pane} {own}");
            let looked = std::cell::Cell::new(false);
            let expects_look = !own.is_empty();
            let found = owned_root(pane, || {
                looked.set(true);
                Ok(own)
            });
            assert_eq!(found, want.map(at).or_else(blocked), "{case}");
            assert_eq!(looked.get(), expects_look, "{case}");
        }
    }

    #[test]
    fn receipts_identities_and_policies_are_judged_by_their_fields() {
        a_head_works_in_an_owned_repository_root();
        let launch = "ab".repeat(32);
        let plain = format!("startup-{}", "ab".repeat(24));
        let hashed = "startup-390929a33b2051f392df41e2dd8c92e121dc2f91069db205";
        for (got, want) in [
            (startup_message_id(&launch, "g", false), plain.as_str()),
            (startup_message_id(&launch, "g", true), hashed),
            (generation_head_id("h", "A-1!b23456789"), "h-a1b23456"),
            (generation_head_id("h", "--"), "h"),
            (
                generation_head_id("head-mios-4ae60", "abcdef0123456789"),
                "head-mios-4ae60-abcdef01",
            ),
            (generation_head_id("h", "9876543210fedcba"), "h-98765432"),
        ] {
            assert_eq!(got, want);
        }
        let row = obj! { "window" => "@1", "head_pane" => "%3" };
        for (window, session, want) in [
            ("@1", "ops", true),
            ("@9", "mios-workspace-3", true),
            ("@9", "mios-workspace-4", false),
            ("@9", "ops", false),
        ] {
            let pane = obj! { "window" => window, "session" => session };
            assert_eq!(worker_window_allowed(&pane, &row), Ok(want), "{pane:?}");
        }

        let keys =
            |keys: Json| obj! { "interactive_auth" => "env-only", "required_credentials" => keys };
        let bad = "invalid_provider_auth_policy";
        let odd = "unsupported_provider_auth_policy";
        for (row, want) in [
            (keys(arr!["PATH"]), Ok("unverified")),
            (
                keys(arr!["PATH", "HEADCTX_NEVER_SET"]),
                Ok("login_required"),
            ),
            (keys(arr![]), Err(bad)),
            (keys(arr!["path"]), Err(bad)),
            (keys(arr![1]), Err(bad)),
            (keys(Json::Null), Err(bad)),
            (obj! {}, Ok("unverified")),
            (obj! { "interactive_auth" => None::<bool> }, Err(odd)),
        ] {
            let want = want.map(str::to_owned).or_else(blocked);
            assert_eq!(provider_preflight(&row), want, "{row:?}");
        }

        // A fleet slot is a live, matching receipt.
        let root = tempfile::tempdir().unwrap();
        let store = Ledger::new(&root.path().join("l"), 5).unwrap();
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let (me, lane) = (i64::from(std::process::id()), i64::from(child.id()));
        let id = "a".repeat(64);
        let ui = obj! { "socket" => "/s", "session" => "main", "window" => "@1", "pane" => "%1" };
        let info = obj! { "owner" => id, "isAlive" => true, "workerHead" => "%1", "slot" => "2", "pid" => me.to_string(), "size" => "40x10" };
        let start = ledger::process_identity(me).unwrap().1;
        let row = obj! {
            "launch_id" => id, "generation" => "g", "state" => "cli_started", "pane" => "%2", "head_pane" => "%1",
            "socket" => "/s", "session" => "main", "window" => "@1", "bootstrap_pid" => me, "bootstrap_start" => start,
            "cli_pid" => lane, "agent" => "tool", "task_id" => "task", "worker_id" => "worker",
        };
        let slot = |row: &Json, info: &Json, generation: &str| {
            store.write(row).unwrap();
            native_slot(&store, &ui, "%2", info, &id, generation)
                .unwrap()
                .map(|slot| slot.dumps(false, true).replace(&me.to_string(), "PID"))
        };
        let mut viewing = row.clone().with(&obj! {
            "state" => "viewing", "adopted" => true, "viewer_pid" => lane, "lane_pid" => lane,
            "lane_start" => lane_identity(lane).unwrap(), "caption" => "cap",
        });
        let common = r#"{"slot": 2, "paneId": "%2", "pid": "PID", "size": "40x10", "dynamic": true, "isAlive": true, "busy": true, "agentKind": "tool", "workerId": "worker", "taskId": "task", "source": "#;
        let tail = r#""adopted", "viewer": true, "counted": false, "laneState": "running", "caption": "cap"}"#;
        for (row, want) in [(&row, "\"fleet\"}"), (&viewing, tail)] {
            assert_eq!(slot(row, &info, "g"), Some(format!("{common}{want}")));
        }
        for (own, seen, generation) in [
            (obj! {}, obj! {}, "new"),
            (obj! {}, obj! { "owner" => "b".repeat(64) }, "g"),
            (obj! {}, obj! { "isAlive" => false }, "g"),
            (obj! {}, obj! { "pid" => "8" }, "g"),
            (obj! {}, obj! { "workerHead" => "%3" }, "g"),
            (obj! {}, obj! { "slot" => "" }, "g"),
            (obj! { "bootstrap_start" => 1 }, obj! {}, "g"),
            (obj! { "cli_pid" => 1 }, obj! {}, "g"),
            (obj! { "adopted" => true }, obj! {}, "g"),
        ] {
            let (row, info) = (row.clone().with(&own), info.clone().with(&seen));
            let got = slot(&row, &info, generation);
            assert_eq!(got, None, "{own:?} {seen:?} {generation}");
        }
        viewing.put("lane_start", 1);
        let ended = slot(&viewing, &info, "g").unwrap();
        assert!(ended.contains(r#""busy": false"#) && ended.contains(r#""finished""#));

        // A zombie and a freed number are both "not running".
        child.kill().unwrap();
        while proc_stat(lane).unwrap().0 != 'Z' {
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(lane_identity(lane), blocked("adopt_pid_not_running"));
        child.wait().unwrap();
        assert_eq!(lane_identity(4_194_305), blocked("adopt_pid_not_running"));
        assert!(!lane_running(&viewing) && !lane_running(&obj! {}));
    }
}
