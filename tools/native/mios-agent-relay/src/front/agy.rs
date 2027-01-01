// AI-hint: The managed AGY client: its tool settings, the check before it starts and the handover of its first turn once it lists our tools.
// AI-related: usr/libexec/mios/mios-mcp-server, tools/native/mios-agent-relay/src/front/mod.rs, tools/native/mios-agent-relay/src/front/clients.rs
use super::{
    argv, boot,
    client::Client,
    clients,
    common::*,
    federation::INHERITED,
    headctx,
    ledger::{self, Ledger},
    names::*,
    wsd,
};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::AsRawFd,
        linux::net::SocketAddrExt,
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            net::{SocketAddr, UnixListener, UnixStream},
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const PREFLIGHT: &str = "MIOS_MCP_PREFLIGHT";
/// How often a wait looks again. Elapsed time alone never lets anything through.
const POLL: Duration = Duration::from_millis(100);
/// What the preflight's server needs to find the same workspace; no other variable reaches it.
const BINDING: [&str; 11] = [
    "TMUX",
    "TMUX_PANE",
    "MIOS_MCP_TOOL_SCOPE",
    "MIOS_AGENT_ROLE",
    "MIOS_HEAD_WORKTREE",
    "MIOS_AGENT_RELAY_STATE",
    "MIOS_WORKER_LAUNCH_ID",
    "MIOS_TMUX_UI_SOCKET",
    "MIOS_TMUX_UI_PANE",
    "MIOS_WORKER_WORKTREE",
    "MIOS_TMUX_RUNTIME_DIR",
];

/// Tools the client declares to its model at once instead of on demand. This grants nothing: the
/// server finds out each caller's role by itself.
fn eager(head: bool) -> Vec<&'static str> {
    let mut tools = WORKER_MAIL.to_vec();
    if head {
        let own = [
            CONTEXT,
            "mios_agent_register",
            "mios_agent_list",
            "mios_workspace_slots",
        ];
        tools.extend(own.iter().chain(&HEAD_ONLY_TOOLS));
    } else {
        tools.push(SELF);
    }
    tools.sort_unstable();
    tools
}

/// Our server entry in the client's settings. The operator's visibility, timeout and per-tool
/// settings in PRIOR stay as they are.
pub fn mcp_entry(command: &str, server: &str, prior: Option<&Json>, head: bool) -> Res<Json> {
    let table = |value: Option<&Json>, what: &str| match value {
        None => Ok(obj! {}),
        Some(rows @ Json::Dict(_)) => Ok(rows.clone()),
        Some(_) => fail(format!("Invalid Antigravity {what} settings")),
    };
    let prior = table(prior, "mios-control server")?;
    let mut tools = table(prior.get("tools"), "mios-control tool")?;
    for name in eager(head) {
        let policy = table(tools.get(name), "coordination tool")?;
        tools.put(name, obj! { "eager" => true }.with(&policy));
    }
    let mut entry = obj! { "command" => command, "args" => arr![server], "tools" => tools };
    for key in [
        "disabled",
        "enabledTools",
        "disabledTools",
        "timeoutSeconds",
    ] {
        if let Some(kept) = prior.get(key) {
            entry.put(key, kept);
        }
    }
    Ok(entry)
}

/// Whether this server only answers the check before a launch: it takes no lease and starts nothing.
pub fn preflight() -> bool {
    env(PREFLIGHT).is_some()
}

/// The tools without which a head or worker cannot take its first turn.
fn required(worker: bool) -> Vec<&'static str> {
    let mut tools = eager(!worker);
    if !worker {
        tools.retain(|name| !["mios_agent_send", "mios_agent_ack"].contains(name));
    }
    tools
}

/// ROWS hold every required tool, and none asks for a lease the server should hold itself.
fn check_catalog(rows: &[Json], worker: bool) -> Res<()> {
    let takes = |name: &str, key: &str| {
        let mut rows = rows.iter().filter(|row| row.s("name") == name);
        rows.any(|row| row.at("inputSchema.properties").is_some_and(|p| p.has(key)))
    };
    let listed = |name: &str| rows.iter().any(|row| row.s("name") == name);
    let missing: Vec<_> = (required(worker).into_iter())
        .filter(|name| !listed(name) || takes(name, "token"))
        .collect();
    if !missing.is_empty() {
        return fail(format!(
            "MCP catalog missing or unbound: {}",
            missing.join(", ")
        ));
    }
    if worker
        && (HEAD_ONLY_TOOLS.into_iter().any(listed) || takes("mios_agent_receive", "agent_id"))
    {
        return fail("worker lease is not bound");
    }
    Ok(())
}

/// Start the server the client is configured with once, and see that it finds the workspace CTX.
fn preflight_server(ctx: &Json, worker: bool, timeout: Duration) -> Res<()> {
    let end = Instant::now() + timeout;
    let left = || end.saturating_duration_since(Instant::now());
    let text = fs::read_to_string(home().join(clients::AGY_SETTINGS[0]))?;
    let settings = strict_json(&text)?;
    let Some(entry) = settings.at("mcpServers.mios-control") else {
        return fail("MCP server is not configured");
    };
    let (command, server) = clients::installed_server();
    let needed = required(worker);
    let named = |key: &str, name: &str| entry.list(key).contains(&name.to_json());
    if entry.get("disabled").is_some_and(Json::truthy)
        || entry.s("command") != command
        || entry.list("args") != [server.to_json()]
        || needed.iter().any(|name| {
            named("disabledTools", name)
                || entry.has("enabledTools") && !named("enabledTools", name)
        })
    {
        return fail("MCP disabled, restricted or unexpected transport");
    }
    let mut cmd = Command::new(command);
    let settings = std::env::vars_os().filter(|(name, _)| {
        name.to_str().is_some_and(|name| {
            BINDING.contains(&name)
                || INHERITED.contains(&name)
                || ledger::PROFILE_KEYS.contains(&name)
                // The files this launch reads its own settings from.
                || name.starts_with("MIOS_") && (name.ends_with("_TOML") || name.ends_with("_TOML_D"))
        })
    });
    cmd.arg(server)
        .env_clear()
        .envs(settings)
        .env(PREFLIGHT, "1");
    let client = Client::connect(cmd, left())?;
    let done = client
        .list_tools(left())
        .and_then(|rows| check_catalog(&rows, worker))
        .and_then(|()| {
            client.call_tool(if worker { SELF } else { CONTEXT }, &obj! {}, Some(left()))
        });
    client.close();
    let done = done?;
    let keys: &[&str] = if worker {
        &[
            "head_id",
            "generation",
            "worker_id",
            "launch_id",
            "task_id",
            "pane",
        ]
    } else {
        &["head_id", "generation", "head_worktree"]
    };
    let info = done.get("structuredContent").cloned().unwrap_or(obj! {});
    let same = |key: &str, of: &str| ctx.has(of) && info.get(key) == ctx.get(of);
    let bound = keys.iter().all(|key| same(key, key))
        && if worker {
            same("current_task_id", "task_id")
        } else {
            info.is_true("witnessed") && info.is_true("visible")
        };
    if done.is_true("isError") || !bound {
        return fail("MCP preflight returned a different workspace binding");
    }
    Ok(())
}

/// Before the client starts: its server answers for this workspace, and its account is signed in.
fn check(ctx: &Json, program: &str, worker: bool, timeout: Duration) -> Res<()> {
    preflight_server(ctx, worker, timeout)
        .map_err(|error| Fail::Other(format!("AGY MCP preflight failed: {error}")))?;
    let mut status = Command::new(program);
    status.args(["login", "--status"]).stdin(Stdio::null());
    if !boot::succeeds(status, timeout)? {
        return fail("AGY is not signed in. Sign in before launching a managed client.");
    }
    Ok(())
}

fn startup_timeout(data: &Json) -> Res<Duration> {
    let seconds = need(data, "mcp.federation.startup_timeout_s")?.number();
    let limit = seconds.and_then(|s| Duration::try_from_secs_f64(s).ok());
    limit.ok_or_else(|| "[mcp.federation].startup_timeout_s must be a number".into())
}

fn is_agy(pid: i64) -> bool {
    let exe = fs::read_link(format!("/proc/{pid}/exe"));
    exe.is_ok_and(|exe| exe.file_name().is_some_and(|name| name == "agy"))
}
fn parent() -> i64 {
    std::os::unix::process::parent_id().into()
}

/// Where the launcher PID waits for the server of the client it started.
fn address(pid: i64) -> Res<SocketAddr> {
    let start = ledger::process_identity(pid)?.1;
    let name = format!("mios-head-{}-{pid}-{start}", uid());
    Ok(SocketAddr::from_abstract_name(name)?)
}
/// The process of this account at the other end.
fn peer(conn: &UnixStream) -> Option<i64> {
    let mut who = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of_val(&who) as libc::socklen_t;
    // SAFETY: `who` and `size` describe one ucred, which is what SO_PEERCRED writes.
    let failed = unsafe {
        libc::getsockopt(
            conn.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut who).cast(),
            &raw mut size,
        )
    };
    (failed == 0 && who.uid == uid()).then_some(who.pid.into())
}

/// Wait until the client has written each required tool with this connection's MARKER into its own
/// catalog; an earlier session's files do not count. OWNER is the client, SERVER its MCP server.
fn consumed(
    marker: &str,
    worker: bool,
    server: i64,
    owner: &dyn Fn() -> Option<i64>,
    end: Instant,
) -> Res<()> {
    let folder = home().join(".gemini/antigravity-cli/mcp/mios-control");
    let written = |name: &str| -> Res<bool> {
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(folder.join(format!("{name}.json")))?;
        let info = file.metadata()?;
        if !info.is_file() || info.uid() != uid() || info.len() > 1 << 20 {
            return Ok(false);
        }
        let mut text = String::new();
        file.read_to_string(&mut text)?;
        let doc = strict_json(&text)?;
        Ok(doc.s("name") == name
            && matches!(doc.get("parameters"), Some(Json::Dict(_)))
            && doc.s("description").ends_with(marker))
    };
    loop {
        if owner().is_none_or(|pid| ledger::process_identity(server).map(|own| own.0) != Ok(pid)) {
            return fail("AGY or its MCP connection changed");
        }
        let mut pending = required(worker);
        pending.retain(|name| !written(name).unwrap_or(false));
        if pending.is_empty() {
            return Ok(());
        }
        if Instant::now() >= end {
            return fail(format!(
                "current /mcp schema not observed: {}",
                pending.join(", ")
            ));
        }
        thread::sleep(POLL);
    }
}

/// Paste TEXT once as the first turn of the client CLI in its own idle pane. After an attempt the
/// journal has its record, and nothing tries again.
fn paste(ctx: &Json, text: &str, cli: i64, server: i64, valid: &dyn Fn() -> Res<bool>) -> Res<()> {
    let worker = ctx.has("worker_id");
    let (socket, head) = (ctx.s("socket"), ctx.s("head_pane"));
    let pane = if worker { ctx.s("pane") } else { head };
    if text.trim().is_empty() || !matches(r"(?:[^\p{C}\p{Z}]|[ \n\t])+", text) {
        return fail("unsafe AGY brief");
    }
    let guard = wsd::Service::at(&*config()?, socket)?;
    let ready = || -> Res<()> {
        let flags =
            "#{bracket_paste_flag}|#{pane_input_off}|#{synchronize-panes}|#{@mios-agent-kind}";
        let flags = tmux(socket, &["display-message", "-pt", pane, flags])?;
        if !valid()? || ledger::process_identity(server)?.0 != cli {
            return fail("AGY connection changed");
        }
        if !["1|0|off|agy", "1|0|0|agy"].contains(&flags.trim()) {
            return fail("AGY pane requires bracketed paste, input enabled and sync off");
        }
        match guard.input_blocker(pane, head, !worker)? {
            "" => Ok(()),
            reason => fail(reason),
        }
    };
    ready()?;
    let event = |status: &str| {
        obj! {
            "at" => now() as i64, "recipient" => ctx.get("worker_id").or(ctx.get("head_id")), "pane" => pane,
            "template" => if worker { "agy-worker-start" } else { "agy-head-start" }, "pid" => cli,
            "server_pid" => server, "generation" => ctx.get("generation"),
            "brief_digest" => ledger::digest(&text.to_json()), "status" => status,
        }
    };
    let buffer = format!("mios-brief-{}", token_hex(12)?);
    let mut load = Command::new("tmux");
    load.args(["-u", "-S", socket, "load-buffer", "-b", &buffer, "-"]);
    let done = (|| {
        if capture(load, Some(text.as_bytes()), Duration::from_secs(3))?.code != 0 {
            return fail("tmux did not take the brief");
        }
        guard.record(event("wake-attempt"))?;
        ready()?;
        let put = ["paste-buffer", "-p", "-r", "-d", "-b", &buffer, "-t", pane];
        let enter = [";", "send-keys", "-t", pane, "Enter"];
        tmux(socket, &[&put[..], &enter].concat())?;
        guard.record(event("wake-submitted"))
    })();
    let _ = tmux(socket, &["delete-buffer", "-b", &buffer]);
    done
}

/// The live evidence that this server belongs to the interactive client of receipt ROW.
fn serves(row: &Json) -> bool {
    let started = || {
        let (pid, start) = (row.int("cli_pid")?, row.int("cli_start")?);
        let found = ledger::process_identity(pid).ok()?.1;
        let ours = ledger::descendant(std::process::id().into(), pid);
        Some(i64::try_from(found) == Ok(start) && ours)
    };
    verified_workspace().is_some()
        && is_id(row.s("agent"))
        && (row.s("execution"), row.s("state")) == ("interactive", "cli_started")
        && started().unwrap_or(false)
}

/// Take the assignment out of ARGV, the start of a managed worker: it follows once the client lists
/// our tools. The launcher still becomes the client, so its PID stays the receipt's.
pub fn stage_worker(mut argv: Vec<String>) -> Res<Vec<String>> {
    let Some((ledger, row)) = headctx::find_worker()? else {
        return blocked("worker_context_unavailable");
    };
    let data = headctx::settings()?;
    let prompt = ledger::worker_prompt(&row, &fs::read_to_string(ledger::BRIEF)?);
    if (row.s("state"), row.s("execution"), row.s("agent"))
        != ("bootstrap_registered", "interactive", "agy")
        || row.get("agy_start").is_some_and(Json::truthy)
        || !matches!(&argv[..], [_, .., flag, last] if flag == "-i" && *last == prompt)
        || std::env::current_dir()? != Path::new(row.s("worktree"))
    {
        return blocked("agy_worker_startup_mismatch");
    }
    check(&row, &argv[0], true, startup_timeout(&data)?)?;
    let start = obj! { "state" => "pending", "digest" => ledger::digest(&prompt.to_json()) };
    let staged = obj! { "agy_start" => start };
    let row = ledger.update(row.s("launch_id"), &["bootstrap_registered"], staged)?;
    if row.s("state") != "bootstrap_registered" {
        return blocked("agy_worker_startup_changed");
    }
    argv.truncate(argv.len() - 2);
    Ok(argv)
}

/// ROW with its `agy_start` state set to STATE.
fn started(row: &Json, state: &str) -> Json {
    let start = row.get("agy_start").cloned().unwrap_or(obj! {});
    start.with(&obj! { "state" => state })
}

/// Claim the staged assignment, once, for the server that the worker's own client started.
fn claim_worker() -> Res<Option<(Ledger, Json)>> {
    let Some((ledger, old)) = headctx::find_worker()? else {
        return Ok(None);
    };
    if old.s("agent") != "agy" || !old.get("agy_start").is_some_and(Json::truthy) {
        return Ok(None);
    }
    let claimed = ledger.locked(|| {
        let Some(row) = ledger.get(old.s("launch_id"))? else {
            return Ok(None);
        };
        if row.at("agy_start.state") != Some(&"pending".to_json())
            || std::env::current_dir()? != Path::new(row.s("worktree"))
            || row.int("cli_pid") != Some(parent())
            || !serves(&row)
            || !is_agy(parent())
        {
            return Ok(None);
        }
        let start = started(&row, "checking").with(&obj! { "server_pid" => std::process::id() });
        let row = row.with(&obj! { "agy_start" => start });
        ledger.write(&row)?;
        // As the file has it: later comparisons see its order of keys.
        ledger.get(row.s("launch_id"))
    })?;
    Ok(claimed.map(|row| (ledger, row)))
}
/// Record how the handover that ROW claimed ended, unless the receipt has moved on.
fn settle_worker(ledger: &Ledger, row: &Json, status: &str) -> Res<()> {
    ledger.locked(|| match ledger.get(row.s("launch_id"))? {
        Some(now) if now.get("agy_start") == row.get("agy_start") => {
            let start = started(&now, status);
            ledger.write(&now.with(&obj! { "agy_start" => start }))
        }
        _ => Ok(()),
    })
}

/// Whether worker ROW still waits for its first assignment, under its live head and without mail.
fn worker_waits(ledger: &Ledger, row: &Json) -> Res<bool> {
    let Some((_, fresh)) = headctx::find_worker()? else {
        return Ok(false);
    };
    let state = ledger.root.with_file_name("state.json");
    let state = strict_json(&fs::read_to_string(state)?)?;
    let (worker, head, task) = (row.s("worker_id"), row.s("head_id"), row.get("task_id"));
    let agent = |id: &str| state.get("agents").and_then(|agents| agents.get(id));
    let set = |row: &Json, key: &str| row.get(key).is_some_and(Json::truthy);
    let live = |id: &str| {
        agent(id).is_some_and(|row| {
            let expires = row.get("expires").and_then(Json::number);
            !set(row, "paused") && !set(row, "closed") && expires > Some(now())
        })
    };
    let same = [
        "agy_start",
        "launch_id",
        "worker_id",
        "task_id",
        "cli_pid",
        "cli_start",
        "pane",
        "worktree",
    ];
    let current = fresh.get("current_task_id").filter(|id| id.truthy());
    let mut mail = state.list("messages").iter();
    Ok(same.iter().all(|key| fresh.get(key) == row.get(key))
        && headctx::matches_head(&fresh, row)
        && current.or(fresh.get("task_id")) == task
        && !set(&fresh, "paused")
        && !set(&fresh, "blocker")
        && fresh
            .get("native_goal")
            .is_none_or(|goal| *goal == Json::Null)
        && serves(&fresh)
        && agent(worker).is_some_and(|row| row.s("parent_agent_id") == head)
        && live(head)
        && live(worker)
        && !mail.any(|m| m.s("to") == worker && m.s("status") == "queued"))
}

/// One client folder holds the catalog of every worker of this account, so one handover runs at a time.
fn catalog_lock(ledger: &Ledger, limit: Duration) -> Res<File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(ledger.root.join(".agy-catalog.lock"))?;
    let end = Instant::now() + limit;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::WouldBlock) if Instant::now() < end => thread::sleep(POLL),
            Err(_) => return Err(Fail::Timeout("catalog lock".into())),
        }
    }
}

/// Give the claimed worker its assignment once its client shows MARKER; LOCK is held until then.
fn start_worker(ledger: &Ledger, row: &Json, marker: &str, limit: Duration, lock: File) {
    let handover = || -> Res<()> {
        let prompt = ledger::worker_prompt(row, &fs::read_to_string(ledger::BRIEF)?);
        if row.at("agy_start.digest") != Some(&ledger::digest(&prompt.to_json()).to_json()) {
            return fail("worker assignment changed");
        }
        let own = std::process::id().into();
        consumed(
            marker,
            true,
            own,
            &|| Some(parent()),
            Instant::now() + limit,
        )?;
        let cli = row.int("cli_pid").ok_or("the receipt has no client")?;
        paste(row, &prompt, cli, own, &|| worker_waits(ledger, row))
    };
    let status = match handover() {
        Ok(()) => "submitted".into(),
        Err(error) => {
            let status = format!("held: {error}");
            eprintln!("[mios-mcp] AGY worker startup {status}");
            status
        }
    };
    drop(lock);
    if let Err(error) = settle_worker(ledger, row, &status) {
        eprintln!("[mios-mcp] AGY worker startup not recorded: {error}");
    }
}

/// This server's side of the handover, when a managed AGY client started it.
pub struct Link {
    /// Ends our tool descriptions, so the client's own catalog names this connection. Not a secret.
    marker: Mutex<Option<String>>,
    /// The head's launcher, until the first listing answers it.
    launcher: Mutex<Option<UnixStream>>,
    /// A worker's client whose assignment was not claimed yet.
    unclaimed: AtomicBool,
    worker: bool,
}
impl Link {
    pub fn open() -> Option<Link> {
        if preflight() || !is_agy(parent()) {
            return None;
        }
        let worker = verified_workspace()? == "workspace_worker";
        let launcher = if worker {
            None
        } else {
            Some(launcher().ok()??)
        };
        let marker = launcher.as_ref().map(|_| marker()).transpose().ok()?;
        Some(Link {
            marker: Mutex::new(marker),
            launcher: Mutex::new(launcher),
            unclaimed: AtomicBool::new(worker),
            worker,
        })
    }

    /// The listing ROWS as this client gets it; the first one starts the handover.
    pub fn list(&self, mut rows: Vec<Json>) -> Res<Vec<Json>> {
        let claimed = if self.unclaimed.load(Ordering::Relaxed) {
            claim_worker()?
        } else {
            None
        };
        if claimed.is_some() {
            self.unclaimed.store(false, Ordering::Relaxed);
            *lock(&self.marker) = Some(marker()?);
        }
        let Some(marker) = lock(&self.marker).clone() else {
            return Ok(rows);
        };
        let marked = required(self.worker);
        for row in rows
            .iter_mut()
            .filter(|row| marked.contains(&row.s("name")))
        {
            let told = format!("{}{marker}", row.s("description"));
            row.put("description", told);
        }
        if let Some((ledger, row)) = claimed {
            let ready = || {
                check_catalog(&rows, true)?;
                let limit = startup_timeout(&*headctx::settings()?)?;
                Ok((limit, catalog_lock(&ledger, limit)?))
            };
            let (limit, lock) = match ready() {
                Ok(ready) => ready,
                Err(error) => {
                    settle_worker(&ledger, &row, &format!("held: {error}"))?;
                    return Err(error);
                }
            };
            thread::Builder::new()
                .name("agy-start".into())
                .spawn(move || start_worker(&ledger, &row, &marker, limit, lock))?;
        } else if let Some(mut launcher) = lock(&self.launcher).take() {
            let report = head_report(&rows, &marker)
                .unwrap_or_else(|error| obj! { "error" => error.to_string() });
            // A launcher that is gone must not cost the client its tools.
            let _ = launcher.write_all(report.dumps(false, true).as_bytes());
        }
        Ok(rows)
    }
}
fn marker() -> Res<String> {
    Ok(format!(" [MiOS catalog {}]", token_hex(16)?))
}
/// The connection to the launcher that started this server's client, when one waits.
fn launcher() -> Res<Option<UnixStream>> {
    let launcher = ledger::process_identity(parent())?.0;
    let conn = UnixStream::connect_addr(&address(launcher)?)?;
    Ok((peer(&conn) == Some(launcher)).then_some(conn))
}
fn head_report(rows: &[Json], marker: &str) -> Res<Json> {
    check_catalog(rows, false)?;
    let ctx = headctx::head_context(true)?;
    let brief = argv::load_head_brief(need(&*config()?, "mcp.tmux.workspace.head")?)?;
    match brief.filter(|text| !text.is_empty() && ctx.is_true("visible")) {
        Some(brief) => Ok(obj! {
            "generation" => ctx.get("generation"), "brief" => ledger::digest(&brief.to_json()), "marker" => marker,
        }),
        None => fail("Head pane not visible or brief unavailable"),
    }
}

/// Start the head's client PROGRAM without the brief that ends ARGS, and paste it once the client
/// has listed our tools. A brief that is held is said in the pane; the client goes on without it.
pub fn run_head(program: &str, args: &[String], data: &Json) -> Res<i32> {
    let ctx = headctx::head_context(true)?;
    let timeout = startup_timeout(data)?;
    let [rest @ .., flag, brief] = args else {
        return fail("AGY Head requires an interactive brief");
    };
    if flag != "-i"
        || !ctx.is_true("visible")
        || std::env::current_dir()? != Path::new(ctx.s("head_worktree"))
    {
        return fail("AGY Head requires an owned visible workspace and interactive brief");
    }
    check(&ctx, program, false, timeout)?;
    let guard = wsd::Service::at(data, ctx.s("socket"))?;
    let listener = UnixListener::bind_addr(&address(std::process::id().into())?)?;
    listener.set_nonblocking(true)?;
    boot::leave_interrupts_to_child()?;
    let child = Command::new(program).args(rest).spawn()?;
    let pid = i64::from(child.id());
    let child = RefCell::new(child);
    let stage = RefCell::new("provider MCP connection");
    let handed = hand_over(&ctx, program, brief, &listener, &child, &stage, timeout);
    drop(listener);
    if let Err(error) = handed {
        let (stage, reason, pane) = (*stage.borrow(), error.to_string(), ctx.s("head_pane"));
        let message = format!("MiOS Head brief held at {stage}: {reason}");
        eprintln!("{message}");
        let _ = guard.record(obj! {
            "at" => now() as i64, "recipient" => ctx.get("head_id"), "pane" => pane, "template" => "agy-head-start",
            "pid" => pid, "generation" => ctx.get("generation"), "status" => "held", "stage" => stage, "reason" => reason,
        });
        if running(&child) {
            // tmux would run a format in this text.
            let message = message.replace('#', "##");
            let _ = tmux(ctx.s("socket"), &["display-message", "-t", pane, &message]);
        }
    }
    let code = boot::wait(&mut child.borrow_mut());
    code
}
fn running(child: &RefCell<Child>) -> bool {
    matches!(child.borrow_mut().try_wait(), Ok(None))
}

fn hand_over(
    ctx: &Json,
    program: &str,
    brief: &str,
    listener: &UnixListener,
    child: &RefCell<Child>,
    stage: &RefCell<&str>,
    timeout: Duration,
) -> Res<()> {
    let cli = i64::from(child.borrow().id());
    let end = Instant::now() + timeout;
    let owned = |server: i64| ledger::process_identity(server).is_ok_and(|own| own.0 == cli);
    let (conn, server) = loop {
        match listener.accept() {
            // Only the client's own server counts; anyone can reach this address.
            Ok((conn, _)) => {
                if let Some(server) = peer(&conn).filter(|pid| owned(*pid)) {
                    break (conn, server);
                }
            }
            Err(error) if error.kind() != ErrorKind::WouldBlock => return Err(error.into()),
            _ if !running(child) => return fail("AGY exited"),
            _ if Instant::now() >= end => return fail("timed out"),
            _ => thread::sleep(POLL),
        }
    };
    stage.replace("live AGY tools/list");
    conn.set_nonblocking(false)?;
    conn.set_read_timeout(Some(timeout))?;
    let mut wire = String::new();
    conn.take(1 << 12).read_to_string(&mut wire)?;
    if wire.is_empty() {
        return fail("provider disconnected before listing Head tools");
    }
    let receipt = strict_json(&wire)?;
    let marker = receipt.s("marker");
    if receipt.has("error") {
        return fail(receipt.s("error"));
    } else if receipt.get("generation") != ctx.get("generation") {
        return fail("Head generation changed");
    } else if receipt.s("brief") != ledger::digest(&brief.to_json()) {
        return fail("Head brief changed");
    } else if !matches(r" \[MiOS catalog [0-9a-f]{32}\]", marker) {
        return fail("invalid provider receipt");
    }
    stage.replace("native /mcp catalog");
    let owner = || running(child).then_some(cli);
    consumed(marker, false, server, &owner, Instant::now() + timeout)?;
    stage.replace("workspace identity");
    let current = headctx::head_context(true)?;
    if !running(child)
        || !current.is_true("visible")
        || !headctx::matches_head(&current, ctx)
        || !owned(server)
        || fs::read_link(format!("/proc/{cli}/exe"))? != fs::canonicalize(program)?
    {
        return fail("AGY Head changed");
    }
    stage.replace("guarded one-shot paste (do not replay)");
    paste(ctx, brief, cli, server, &|| Ok(running(child)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_turn_needs_every_tool_with_its_lease_already_bound() {
        let row = |name: &str, key: &str| {
            let takes = Json::Dict(vec![(key.to_string(), obj! {})]);
            obj! { "name" => name, "inputSchema" => obj! { "properties" => takes } }
        };
        // worker, a row in place of the listed one or beside it, the refusal
        for (worker, name, key, refused) in [
            (true, "", "", ""),
            (false, "", "", ""),
            (false, "mios_agent_receive", "agent_id", ""),
            (false, "mios_agent_send", "token", ""),
            (
                true,
                "mios_agent_send",
                "token",
                "missing or unbound: mios_agent_send",
            ),
            (
                false,
                "mios_agent_plan",
                "token",
                "missing or unbound: mios_agent_plan",
            ),
            (
                true,
                "mios_agent_receive",
                "agent_id",
                "worker lease is not bound",
            ),
            (true, "mios_agent_next", "", "worker lease is not bound"),
        ] {
            let mut rows: Vec<_> = required(worker).iter().map(|own| row(own, "to")).collect();
            rows.retain(|own| own.s("name") != name);
            rows.push(row(name, key));
            let told =
                check_catalog(&rows, worker).map_or_else(|e| e.to_string(), |()| String::new());
            let fits = told.ends_with(refused) && told.is_empty() == refused.is_empty();
            assert!(fits, "{worker} {name} {key}: {told}");
        }
        let missing = check_catalog(&[row(SELF, "")], true)
            .unwrap_err()
            .to_string();
        let mail = "mios_agent_ack, mios_agent_receive, mios_agent_send";
        assert_eq!(missing, format!("MCP catalog missing or unbound: {mail}"));
    }

    #[test]
    fn the_client_declares_our_tools_and_keeps_the_operators_choices() {
        let worker = "mios_agent_ack mios_agent_receive mios_agent_send mios_agent_worker_context";
        let head =
            "mios_agent_ack mios_agent_list mios_agent_next mios_agent_plan mios_agent_receive \
             mios_agent_register mios_agent_send mios_tmux_worker_context mios_workspace_slots";
        for (is_head, want) in [(false, worker), (true, head)] {
            let fresh = mcp_entry("env", "/server", None, is_head).unwrap();
            let tools = fresh.get("tools").unwrap().rows();
            let names: Vec<_> = tools.iter().map(|row| row.0.as_str()).collect();
            assert_eq!(names.join(" "), want);
            assert!(tools.iter().all(|row| row.1 == obj! { "eager" => true }));
        }
        let prior = r#"{"command":"old","args":["x"],"disabled":true,"enabledTools":["system_status"],
            "disabledTools":["mios_agent_send"],"timeoutSeconds":42,"other":1,"tools":{
            "mios_agent_receive":{"background":"off"},"mios_agent_ack":{"eager":false},"custom":{"eager":true}}}"#;
        let kept = r#"{"command":"env","args":["/server"],"tools":{
            "mios_agent_receive":{"eager":true,"background":"off"},"mios_agent_ack":{"eager":false},"custom":{"eager":true},
            "mios_agent_send":{"eager":true},"mios_agent_worker_context":{"eager":true}},
            "disabled":true,"enabledTools":["system_status"],"disabledTools":["mios_agent_send"],"timeoutSeconds":42}"#;
        let merged = mcp_entry("env", "/server", Some(&strict_json(prior).unwrap()), false);
        let (merged, kept) = (merged.unwrap(), strict_json(kept).unwrap());
        assert_eq!(merged.pretty(1, true, true), kept.pretty(1, true, true));
        for (prior, what) in [
            ("[]", "mios-control server"),
            (r#"{"tools":[]}"#, "mios-control tool"),
            (r#"{"tools":{"mios_agent_ack":true}}"#, "coordination tool"),
        ] {
            let refused = mcp_entry("env", "/", Some(&strict_json(prior).unwrap()), false);
            assert_eq!(
                refused,
                fail(format!("Invalid Antigravity {what} settings"))
            );
        }
    }
}
