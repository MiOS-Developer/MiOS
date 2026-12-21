// AI-hint: Who is calling: the witnessed workspace head or worker behind this process, and native pane evidence.
// AI-related: usr/lib/mios/mios_worker_launch.py
use super::{
    argv,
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
    let parts: Vec<&str> = tmux.rsplitn(3, ',').collect();
    if parts.len() != 3 || !is_pane(&pane) {
        return blocked("visible_workspace_required");
    }
    let ui = match desk::human_tmux_context(Some(parts[2]), Some(&pane))? {
        Some(ui) if ui.s("pane") == pane => ui,
        _ => return blocked("visible_workspace_required"),
    };
    let own = i64::from(std::process::id());
    match show(&ui, &pane, "#{pane_pid}")?.parse() {
        Ok(pid) if ledger::descendant(own, pid) => Ok(ui),
        _ => blocked("pane_process_not_owned"),
    }
}

/// The head's owned repository root. Its launcher may sit in an unowned or non-Git directory while this
/// process inherited the real project, so the kernel's cwd may stand in, under the same checks.
fn verified_head_worktree(ui: &Json) -> Res<String> {
    let pane_path = show(ui, ui.s("pane"), "#{pane_current_path}")?;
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
            let own = std::env::current_dir()?.to_string_lossy().into_owned();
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
    let head_id = generation_head_id(&base.1, generation.as_str().unwrap_or_default());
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
    let folder = match row.s("kind") {
        "npm" => "npm/bin",
        "native" => "native",
        _ => "bin",
    };
    let prefix = Path::new(table.s("linux_prefix"));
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

/// The worker behind this process, from witnessed pane metadata and never a caller-selected receipt.
/// None for an ordinary terminal client with no launch tag.
pub fn find_worker() -> Res<Option<(Ledger, Json)>> {
    let marker = raw_env("MIOS_WORKER_LAUNCH_ID");
    let claims_worker = !marker.is_empty() || raw_env("MIOS_AGENT_ROLE") == "worker";
    let unbound = |refuse: bool| {
        if refuse {
            blocked("worker_context_unavailable")
        } else {
            Ok(None)
        }
    };
    let (tmux, pane) = (raw_env("TMUX"), raw_env("TMUX_PANE"));
    if tmux.is_empty() || pane.is_empty() {
        return unbound(claims_worker);
    }
    let socket = tmux.rsplitn(3, ',').last().unwrap_or_default();
    if !is_pane(&pane) || !socket.starts_with('/') {
        return unbound(!marker.is_empty());
    }
    let Ok(Some(candidate)) = desk::human_tmux_context(Some(socket), Some(&pane)) else {
        return unbound(claims_worker);
    };
    let Ok(tag) = show(&candidate, &pane, "#{@mios-worker-launch-id}") else {
        return unbound(claims_worker);
    };
    if tag.is_empty() && !claims_worker {
        return Ok(None);
    }
    if !is_hex(&tag) || (!marker.is_empty() && marker != tag) {
        return blocked("worker_binding_changed");
    }
    let ui = ambient()?;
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
        "pane" => head_pane, "session" => row.s("session"), "window" => row.s("window"),
    });
    let head = desk::workspace_call("launch-context", Some(&head_ui), obj! {})?;
    if !head.get("managed").is_some_and(Json::truthy)
        || head.get("generation") != row.get("generation")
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
        let ask = Json::parse(&env("HEADCTX_ASK").unwrap()).unwrap();
        let row = ask.get("row").cloned().unwrap_or(Json::Null);
        let answer = match ask.s("do") {
            "ambient" => ambient(),
            "head" => head_context(ask.is_true("strict")),
            "find" => find_worker().map(|found| found.map(|(_, row)| row).to_json()),
            "witness" => startup_witness(&row, ask.s("launch")),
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
}
