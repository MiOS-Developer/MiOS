// AI-hint: Start one admitted worker in its pane and hand the wait to the native waiter.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
use super::{adopt, common::*, delivery, desk, headctx, ledger::*, names::*, relay, trust};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            fs::{MetadataExt, OpenOptionsExt},
            process::ExitStatusExt,
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const PROBE_LIMIT: Duration = Duration::from_secs(5);
const POLICY_LIMIT: u64 = 2 * 1024 * 1024;
/// What a head session leaves in the environment and its worker must not inherit.
const HEAD_ENV: [&str; 8] = [
    "MIOS_HEAD_BRIEF_FILE",
    "MIOS_HEAD_RELAY_ID",
    "MIOS_HEAD_ROLE",
    "TMUXOS_HELPER",
    "MIOS_TMUX_PRIVATE_SOCKET",
    "MIOS_WORKSPACE_HEAD_SKILL",
    "MIOS_HEAD_WORKTREE",
    "MIOS_HEAD_REVISION",
];

/// Exec the native waiter with PLAN; returns only when it is unavailable, as in the Python.
/// Same PID and start time, so pane and receipt witnesses stay valid. The plan can carry a relay
/// token, so it crosses in an anonymous descriptor that the waiter closes before it starts the child.
pub fn hold(plan: &Json) -> Res<()> {
    let data = config()?;
    if let Some(binary) = data.at("mcp.agents.binary").and_then(Json::as_str) {
        // Any refusal leaves the wait to the caller.
        let _ = exec_waiter(binary, plan);
    }
    Ok(())
}
fn exec_waiter(binary: &str, plan: &Json) -> Res<()> {
    let mut probe = Command::new(binary);
    probe.arg("--hold-version").stdin(Stdio::null());
    let answer = capture(probe, None, PROBE_LIMIT)?;
    if answer.code != 0 || answer.stdout.trim_ascii() != b"1" {
        return Ok(());
    }
    // SAFETY: the name is a C string; without MFD_CLOEXEC the descriptor survives the exec below.
    let fd = unsafe { libc::memfd_create(c"mios-hold".as_ptr(), 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: the call above made this descriptor and nothing else owns it.
    let mut stream = unsafe { File::from_raw_fd(fd) };
    stream.write_all(canonical(plan).as_bytes())?;
    stream.rewind()?;
    let fd = stream.as_raw_fd().to_string();
    replace_process(&[binary.into(), "--hold".into(), fd]).map(drop)
}

/// Become ARGV (found on PATH), with SIGPIPE back at its default; returns only an error.
pub fn replace_process(argv: &[String]) -> Res<i32> {
    let (program, args) = argv.split_first().ok_or("empty command")?;
    let _ = std::io::stdout().flush();
    let error = replace(Command::new(program).args(args));
    fail(format!("{program}: {error}"))
}

/// The child's exit status, or -N for signal N.
pub(super) fn wait(child: &mut Child) -> Res<i32> {
    let status = child.wait()?;
    let signalled = || -status.signal().unwrap_or(0);
    Ok(status.code().unwrap_or_else(signalled))
}
/// Set on Ctrl-C, which no longer ends this process: it must settle what it registered.
fn catch_interrupt() -> Res<Arc<AtomicBool>> {
    let seen = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(libc::SIGINT, seen.clone())?;
    Ok(seen)
}
/// Ctrl-C and Ctrl-\ are the child's to answer: this process must outlive it to settle the receipt.
pub(super) fn leave_interrupts_to_child() -> Res<()> {
    catch_interrupt()?;
    signal_hook::flag::register(libc::SIGQUIT, Arc::new(AtomicBool::new(false)))?;
    Ok(())
}

fn say(problem: &str) {
    eprintln!("[mios-worker] {problem}");
}
fn field<'a>(row: &'a Json, key: &str) -> Res<&'a Json> {
    row.get(key)
        .ok_or_else(|| Fail::Other(format!("'{key}' is missing")))
}
/// The receipt names each of KEYS as text; a damaged one starts nothing.
fn named(row: &Json, keys: &[&str]) -> Res<()> {
    let bad = keys
        .iter()
        .find(|key| row.get(key).is_none_or(|v| v.as_str().is_none()));
    bad.map_or(Ok(()), |key| fail(format!("'{key}' is missing")))
}
fn catalogued(cli: &Json, name: &str) -> Option<Json> {
    let mut rows = cli.list("tools").iter();
    rows.find(|row| row.s("name") == name).cloned()
}

pub fn bootstrap(argv: &[String]) -> Res<i32> {
    let [launch_id, directory] = argv else {
        return blocked("invalid_bootstrap_arguments");
    };
    if !is_hex(launch_id) {
        return blocked("invalid_bootstrap_arguments");
    }
    let ledger = headctx::ledger(Some(Path::new(directory)))?;
    // Wait for the controller to finish publishing this pane's binding.
    let Some(row) = ledger.locked(|| ledger.get(launch_id))? else {
        return blocked("receipt_not_found");
    };
    if row.is_true("adopted") {
        return adopt::viewer_bootstrap(&ledger, &row, launch_id);
    }
    let (mut claimed, mut token) = (false, None);
    let interrupted = catch_interrupt()?;
    let ready = || !interrupted.load(Ordering::Relaxed);
    let started = start(&ledger, &row, launch_id, &ready, &mut claimed, &mut token);
    let result = started.or_else(|error| {
        if !ready() {
            return Ok(130); // the operator stopped it: no blocker to record
        }
        let (code, told) = match error {
            Fail::Blocked(code) => {
                let mut told = obj! { "state" => "blocked", "blocker" => &code };
                if code.starts_with("folder_trust_") {
                    told.put("folder_trust", "blocked");
                }
                (code, told)
            }
            _ => {
                let code = "worker_startup_unverified";
                let told = obj! { "state" => "outcome_unknown", "blocker" => code };
                (code.to_owned(), told)
            }
        };
        if claimed {
            let mut from = vec!["bootstrapping", "bootstrap_registered"];
            if told.s("state") == "outcome_unknown" {
                from.push("cli_started");
            }
            ledger.update(launch_id, &from, told)?;
        }
        say(&code);
        Ok(2)
    });
    if let Some(token) = token {
        let identity = obj! { "agent_id" => row.s("worker_id"), "token" => token };
        let _ = relay::agent_relay_call("mios_agent_unregister", &identity);
        // A resumable chat keeps its lease for the next head, unless a handoff already holds it.
        let kept = ledger.get(launch_id)?;
        let resumable = kept.is_some_and(|row| row.get("resume_chat").is_some_and(Json::truthy));
        if !resumable || ledger.root.join(format!("{launch_id}.handoff")).exists() {
            ledger.remove_lease(launch_id)?;
        }
    }
    result
}

/// Whether nobody has worked in this worker's worktree yet.
fn begins_clean(row: &Json) -> bool {
    let used = ["resume_chat", "recovered_worktree"];
    !used
        .iter()
        .any(|key| row.get(key).is_some_and(Json::truthy))
}

/// Take back the receipt of an exited headless worker to resume its chat.
fn reclaim(ledger: &Ledger, row: &Json, launch_id: &str, pane: &str) -> Res<Json> {
    if row.s("state") != "exited"
        || row.s("pane") != pane
        || row.s("agent") != "codex"
        || !row.get("checkpoint_revision").is_some_and(Json::truthy)
        || fs::canonicalize(&ledger.root)? != fs::canonicalize(headctx::ledger(None)?.root)?
    {
        return blocked("resume_checkpoint_invalid");
    }
    ledger.locked(|| {
        let row = ledger.get(launch_id)?.ok_or("the receipt is gone")?;
        if row.s("state") != "exited" {
            return blocked("resume_checkpoint_already_claimed");
        }
        let pid = std::process::id();
        let row = row.with(&obj! {
            "state" => "bootstrapping", "bootstrap_pid" => pid,
            "bootstrap_start" => process_identity(pid.into())?.1, "mcp_verified" => false,
            "headless_status" => "resuming", "updated" => now_ns(),
        });
        ledger.write(&row)?;
        Ok(row)
    })
}

/// Everything from the claim to the child's exit, unless Ctrl-C ends READY before the child starts.
/// CLAIMED and TOKEN tell the caller what to undo.
fn start(
    ledger: &Ledger,
    row: &Json,
    launch_id: &str,
    ready: &dyn Fn() -> bool,
    claimed: &mut bool,
    token: &mut Option<String>,
) -> Res<i32> {
    let witness = headctx::startup_witness(row, launch_id)?;
    let Json::List(panes) = &witness else {
        return fail("the startup witness is not a pair");
    };
    let [ui, head_ui] = &panes[..] else {
        return fail("the startup witness is not a pair");
    };
    let resumes = row.get("resume_chat").is_some_and(Json::truthy);
    let reconnect = resumes && row.s("execution") == "headless";
    let row = if reconnect {
        reclaim(ledger, row, launch_id, ui.s("pane"))?
    } else {
        ledger.claim_bootstrap(launch_id, ui.s("pane"), std::process::id().into())?
    };
    *claimed = true;
    let used = [
        "agent",
        "head_id",
        "revision",
        "task_id",
        "worker_id",
        "worktree",
    ];
    named(&row, &used)?;
    check_profile(
        field(&row, "profile")?,
        &profile(),
        &account_home().to_string_lossy(),
    )?;
    let worktree = row.s("worktree");
    let revision = row.get("checkpoint_revision").or(row.get("revision"));
    if fs::canonicalize(std::env::current_dir()?)? != Path::new(worktree)
        || Some(&worktree_identity(worktree)?.0.to_json()) != revision
    {
        return blocked("worktree_revision_or_ownership_mismatch");
    }
    let config = headctx::settings()?;
    let Some(item) = catalogued(&agent_cli_config()?, row.s("agent")) else {
        return blocked("harness_not_catalogued");
    };
    let template = interactive_args(&item, &worker_prompt_templates(&config)?)?;
    if &template.to_json() != field(&row, "prompt_template")? {
        return blocked("interactive_contract_changed");
    }
    headctx::native_executable(&item)?;
    if headctx::provider_preflight(&item)? == "login_required" {
        return blocked("provider_login_required");
    }
    // The same account's relay directory, not a copied login or a head lease.
    let state = ledger.root.parent().unwrap_or(&ledger.root);
    std::env::set_var("MIOS_AGENT_RELAY_STATE", state);
    let observer = obj! { "observer_command" => desk::WORKSPACE_OBSERVER_COMMAND };
    let layout = desk::workspace_call("resize", Some(head_ui), observer)?;
    if !layout.get("managed").is_some_and(Json::truthy) {
        return blocked("workspace_layout_unverified");
    }
    let starting = |fields| ledger.update(launch_id, &["bootstrapping"], fields);
    starting(obj! { "layout_status" => "managed" })?;
    register(ledger, &row, launch_id, reconnect, token)?;
    let token = token.as_deref().unwrap_or_default();

    let message_id = headctx::startup_message_id(launch_id, row.s("generation"), reconnect);
    starting(obj! { "relay_status" => "outcome_unknown", "startup_message_id" => &message_id })?;
    // Bootstrap evidence only: no model response and no task acceptance is claimed.
    let message = obj! {
        "event" => "worker_bootstrap_ready", "launch_id" => launch_id, "task_id" => row.get("task_id"),
        "worker_id" => row.get("worker_id"), "provider_auth" => "unverified",
    };
    let sent = relay::agent_relay_call(
        "mios_agent_send",
        &obj! {
            "agent_id" => row.s("worker_id"), "token" => token, "to" => row.s("head_id"),
            "message_id" => &message_id, "message" => canonical(&message),
        },
    )?;
    if sent.s("message_id") != message_id
        || sent.s("to") != row.s("head_id")
        || !matches!(sent.s("status"), "queued" | "received")
    {
        return blocked("startup_receipt_unverified");
    }
    starting(obj! { "state" => "bootstrap_registered", "relay_status" => sent.s("status") })?;

    HEAD_ENV.iter().for_each(|key| std::env::remove_var(key));
    for (key, value) in [
        ("MIOS_AGENT_ROLE", "worker"),
        ("MIOS_WORKER_LAUNCH_ID", launch_id),
        ("MIOS_WORKER_WORKTREE", worktree),
        ("MIOS_TMUX_UI_SOCKET", ui.s("socket")),
        ("MIOS_TMUX_UI_PANE", ui.s("pane")),
    ] {
        std::env::set_var(key, value);
    }
    let brief = fs::read_to_string(BRIEF)?;
    let agent = row.s("agent");
    let policy = need(&config, "mcp.tmux.workspace")?.at("dispatch.execution");
    let standard = if agent == "codex" {
        "headless"
    } else {
        "interactive"
    };
    let chosen = row.get("execution").filter(|chosen| chosen.truthy());
    let chosen = chosen.or_else(|| policy?.get(agent)).cloned();
    let execution = chosen.unwrap_or_else(|| standard.to_json());
    let headless = execution.as_str() == Some("headless");
    if !(headless && agent == "codex" || execution.as_str() == Some("interactive")) {
        return blocked("unsupported_worker_execution");
    }
    let registered = ["bootstrap_registered"];
    let row = ledger.update(launch_id, &registered, obj! { "execution" => execution })?;
    let clean = begins_clean(&row);
    trust::verify_trusted_worktree(ledger, &row, &config, clean)?;
    let mut command = vec![server_command().1, "--launch-agent".into(), agent.into()];
    if headless {
        command.extend(["app-server", "--listen", "stdio://"].map(String::from));
    } else {
        named(&row, &["task"])?;
        let prompt = worker_prompt(&row, &brief);
        command.extend(template.into_iter().map(|word| match word.as_str() {
            "{prompt}" => prompt.clone(),
            _ => word,
        }));
    }
    let after = PANE_TAGS.map(|tag| {
        arr![
            "tmux",
            "-S",
            ui.s("socket"),
            "set-option",
            "-pqu",
            "-t",
            ui.s("pane"),
            tag
        ]
    });
    if !ready() {
        return fail("interrupted");
    }
    // The waiter clears the pane tags and settles the receipt, so the launcher can become the CLI itself.
    std::env::set_var(HELD_LAUNCH_ENV, "1");
    hold(&obj! {
        "argv" => &command, "after" => after,
        "worker" => obj! {
            "root" => ledger.root.to_string_lossy().to_string(), "launch_id" => launch_id,
            "agent_id" => row.s("worker_id"), "token" => token,
            "relay_state" => state.to_string_lossy().to_string(), "config" => need(&config, "mcp.agents")?,
        },
    })?;
    std::env::remove_var(HELD_LAUNCH_ENV);
    leave_interrupts_to_child()?;
    let code = wait(&mut Command::new(&command[0]).args(&command[1..]).spawn()?)?;
    let ended = obj! { "state" => "exited", "exit_code" => code };
    ledger.update(launch_id, &["bootstrap_registered", "cli_started"], ended)?;
    Ok(code)
}

/// Register the worker under its online head, with its own lease: a new one, or the exited worker's.
fn register(
    ledger: &Ledger,
    row: &Json,
    launch_id: &str,
    reconnect: bool,
    token: &mut Option<String>,
) -> Res<()> {
    let listed = relay::agent_relay_call("mios_agent_list", &obj! {})?;
    field(&listed, "agents")?;
    let mut peers = listed.list("agents").iter();
    if !peers.any(|p| p.get("agent_id") == row.get("head_id") && p.is_true("online")) {
        return blocked("expected_head_not_online");
    }
    let lease = if reconnect {
        let pending = ledger.root.join(format!("{launch_id}.handoff"));
        if pending.exists() {
            // A link never replaces a lease that is already there, as a rename would.
            fs::hard_link(&pending, ledger.root.join(format!("{launch_id}.lease")))?;
            fs::remove_file(&pending)?;
        }
        ledger.read_lease(launch_id)?
    } else {
        token_hex(32)?
    };
    let request = obj! {
        "agent_id" => row.s("worker_id"), "kind" => row.s("agent"), "parent_agent_id" => row.s("head_id"),
        "label" => row.s("task_id"), "token" => token.insert(lease).as_str(),
    };
    let registered = relay::agent_relay_call("mios_agent_register", &request)?;
    if registered.get("agent_id") != row.get("worker_id") {
        return blocked("worker_registration_unverified");
    }
    if !reconnect {
        ledger.write_lease(launch_id, request.s("token"))?;
    }
    Ok(())
}

/// Whether root's own DIR/mios.toml allows it. Never the merged config: a worker account can
/// write its own overlay or name another host file.
fn owner_allows_remote_control(dir: &Path) -> bool {
    let allowed = || -> Res<bool> {
        let folder = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dir)?;
        let loose = |info: &fs::Metadata| info.uid() != 0 || info.mode() & 0o022 != 0;
        if loose(&folder.metadata()?) {
            return Ok(false);
        }
        // Through the open descriptor, so the checked directory is the one read.
        let policy = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(format!("/proc/self/fd/{}/mios.toml", folder.as_raw_fd()))?;
        let info = policy.metadata()?;
        if !info.is_file() || loose(&info) || info.len() > POLICY_LIMIT {
            return Ok(false);
        }
        let mut text = String::new();
        policy.take(POLICY_LIMIT + 1).read_to_string(&mut text)?;
        let table = toml::from_str::<toml::Value>(&text).map_err(|e| e.to_string())?;
        let dispatch = from_toml(&table);
        let dispatch = dispatch.at("mcp.tmux.workspace.dispatch");
        Ok(dispatch.is_some_and(|d| d.is_true("remote_control_owner_opt_in")))
    };
    allowed().unwrap_or(false)
}

/// Add the provider's own remote-control flag to this one process, or say why not.
fn worker_remote_control(
    agent: &str,
    headless: bool,
    allowed: bool,
    argv: &mut Vec<String>,
    signed_in: impl Fn(&str) -> bool,
) -> &'static str {
    if !allowed {
        "owner_opt_in_required"
    } else if agent != "agy" || headless {
        "unsupported"
    } else if argv.iter().any(|word| word == "--remote-control") {
        "unexpected_existing_option"
    } else if !signed_in(&argv[0]) {
        "signed_in_supported_provider_unverified"
    } else {
        argv.insert(1, "--remote-control".into());
        "requested_unverified"
    }
}

/// Whether CMD exits 0 within LIMIT. Its output can name an account, so nothing reads it, and a
/// helper it leaves behind cannot hold this start up.
pub(super) fn succeeds(mut cmd: Command, limit: Duration) -> Res<bool> {
    let mut child = cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
    let end = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn verified_remote_account(program: &str) -> bool {
    let bases = ["/usr/lib/mios/agent-cli", "/usr/local/lib/mios/agent-cli"];
    signed_in_beneath(&bases.map(Path::new), program)
}
fn signed_in_beneath(bases: &[&Path], program: &str) -> bool {
    let verified = || -> Res<bool> {
        let program = fs::canonicalize(program)?;
        let info = fs::metadata(&program)?;
        if !info.is_file()
            || info.uid() != 0
            || info.mode() & 0o022 != 0
            || !bases.iter().any(|base| program.starts_with(base))
        {
            return Ok(false);
        }
        let ask = |args: &[&str]| {
            let mut cmd = Command::new(&program);
            cmd.args(args).stdin(Stdio::null());
            cmd
        };
        let version = capture(ask(&["--version"]), None, PROBE_LIMIT)?;
        // This version's `login --status` only checks.
        Ok(version.code == 0
            && version.stdout.trim_ascii() == b"1.5.30"
            && succeeds(ask(&["login", "--status"]), PROBE_LIMIT)?)
    };
    verified().unwrap_or(false)
}

pub fn run_cli(argv: Vec<String>, held: bool) -> Res<i32> {
    let Some((ledger, row)) = headctx::find_worker()? else {
        return blocked("worker_context_unavailable");
    };
    let (launch_id, agent) = (row.s("launch_id"), row.s("agent"));
    let own_program = || -> Res<bool> {
        let item = catalogued(&agent_cli_config()?, agent).ok_or("harness left the catalogue")?;
        let program = headctx::native_executable(&item)?;
        Ok(argv.first().is_some_and(|word| Path::new(word) == program))
    };
    if row.s("state") != "bootstrap_registered" || !own_program()? {
        return blocked("worker_cli_mismatch");
    }
    let headless = row.s("execution") == "headless";
    if headless && !argv.ends_with(&["app-server", "--listen", "stdio://"].map(String::from)) {
        return blocked("invalid_headless_command");
    }
    let registered = ["bootstrap_registered"];
    let clean = begins_clean(&row);
    let mode = if headless { "headless" } else { "interactive" };
    let trusted = headctx::settings()
        .and_then(|cfg| trust::verify_trusted_worktree(&ledger, &row, &cfg, clean))
        .and_then(|seen| trust::worker_folder_trust(agent, mode, seen.s("worktree"), &argv));
    let trusted = match trusted {
        Err(Fail::Blocked(code)) => {
            let refused =
                obj! { "state" => "blocked", "blocker" => &code, "folder_trust" => "blocked" };
            ledger.update(launch_id, &registered, refused)?;
            say(&code);
            return Ok(2);
        }
        trusted => trusted?,
    };
    let words = trusted.list("argv").iter();
    let mut argv: Vec<String> = words
        .filter_map(|word| word.as_str().map(str::to_owned))
        .collect();
    let allowed = owner_allows_remote_control(Path::new("/etc/mios"));
    let remote_control =
        worker_remote_control(agent, headless, allowed, &mut argv, verified_remote_account);
    let record = |pid: u32, start: Res<u64>| {
        let mut started = obj! {
            "state" => "cli_started", "cli_pid" => pid,
            "folder_trust" => trusted.get("folder_trust"), "remote_control" => remote_control,
        };
        if let Ok(start) = start {
            started.put("cli_start", start);
        }
        if ledger.update(launch_id, &registered, started).is_err() {
            say("cli_start_receipt_unverified");
        }
    };
    let own = std::process::id();
    if held && !headless {
        // The waiter is this process's parent: become the CLI, so its PID is the receipt's.
        match process_identity(own.into()) {
            Ok((_, start)) => record(own, Ok(start)),
            Err(_) => say("cli_start_receipt_unverified"),
        }
        return replace_process(&argv);
    }
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]);
    if headless {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
    } else {
        leave_interrupts_to_child()?;
    }
    let mut child = command.spawn()?;
    let start = process_identity(child.id().into()).and_then(|(parent, start)| match parent {
        parent if parent == i64::from(own) => Ok(start),
        _ => fail("the child is not ours"),
    });
    record(child.id(), start);
    if !headless {
        return wait(&mut child);
    }
    delivery::serve_pane(child, row.clone(), &ledger)
}

#[cfg(test)]
mod tests {
    use super::super::entry;
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Runs one command in a pane or child process with its own environment.
    #[test]
    #[ignore = "started by the other tests"]
    fn probe() {
        let args = strict_json(&env("BOOT_ARGS").unwrap()).unwrap();
        let args = obj! { "args" => args };
        let words = args.list("args").iter();
        let words: Vec<String> = words.map(|w| w.as_str().unwrap().into()).collect();
        let result = match words[0].as_str() {
            "boot" => bootstrap(&words[1..]),
            "cli" => run_cli(
                words[1..].to_vec(),
                env("BOOT_HELD").as_deref() == Some("1"),
            ),
            _ => Ok(entry::main(&words)),
        };
        std::process::exit(result.unwrap_or_else(|error| {
            eprintln!("raised {error}");
            9
        }));
    }

    const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    /// A relay that answers every request, and as the waiter runs the launched CLI in this pane.
    const RELAY: &str = r##"#!/bin/sh
case $1 in
--hold-version) echo 1; exit;;
--hold) cat <&$2 >$BOOT_DIR/plan; eval "exec $2<&-"
    [ -z "$BOOT_DIRTY" ] || echo x >$BOOT_DIR/wt/dirty
    # The launch itself projects the client files into HOME.
    MIOS_HELD_LAUNCH=$BOOT_HELD HOME=$BOOT_DIR BOOT_ARGS=$BOOT_CLI "$BOOT_EXE" front::boot::tests::probe --exact --ignored
    echo "$? $$" >$BOOT_DIR/status
    tmux display-message -p -t $TMUX_PANE "$BOOT_TAGS" >$BOOT_DIR/after; exit;;
--workspace) echo '{"ok":true,"result":{"managed":true,"generation":"g","head":"%0"}}'; exit;;
esac
in=$(cat); printf '%s\n' "$in" >>$BOOT_DIR/calls
f() { printf %s "$in" | sed -n "s/.*\"$1\": *\"\([^\"]*\)\".*/\1/p"; }
case $(f action) in
list) echo '{"ok":true,"result":{"agents":[{"agent_id":"head","online":true}]}}';;
register) [ "$(f label)" = stop ] && kill -INT $PPID; echo '{"ok":true,"result":{"agent_id":"w1"}}';;
send) echo '{"ok":true,"result":{"message_id":"'$(f message_id)'","to":"head","status":"queued"}}';;
*) echo '{"ok":true,"result":{}}';;
esac
"##;

    fn script(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Bootstrap one worker, its receipt changed by EDIT, in a pane of a private tmux server:
    /// (its folder, the receipt afterwards, what it told its stderr).
    fn launched(mut edit: Json, held_launch: bool) -> (tempfile::TempDir, Json, String) {
        let held = tempfile::tempdir().unwrap();
        let dir = held.path().canonicalize().unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
        let codex = dir.join("cli/npm/bin/codex");
        script(&dir.join("relay"), RELAY);
        script(
            &codex,
            "#!/bin/sh\necho \"$*\" >$BOOT_DIR/cli.out\necho \"$$ $PPID\" >$BOOT_DIR/pids\n\
             tmux display-message -p -t $TMUX_PANE \"$BOOT_TAGS\" >$BOOT_DIR/during\nexit 5\n",
        );
        // Started by this name, a launch runs the programs beside it.
        let exe = dir.join("bin/mios-mcp-server");
        script(&dir.join("bin/mios-gen"), "#!/bin/sh\n");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &exe).unwrap();
        script(&dir.join("bin/mios-ai-config"), "#!/bin/sh\ncat\n");
        let agy = "#!/bin/sh\necho \"$*\" >$BOOT_DIR/cli.out\nexit 5\n";
        script(&dir.join("cli/native/agy"), agy);
        let overlay = format!(
            "[agent_cli]\nlinux_prefix=\"{0}/cli\"\n[mcp.agents]\nbinary=\"{0}/relay\"\n\
             [terminal.desktop]\nnamespace=\"mios-human\"\n\
             [mcp.tmux.workspace.dispatch]\nremote_control_owner_opt_in=true\n",
            dir.display()
        );
        fs::write(at("host.toml"), overlay).unwrap();
        let git = |args: &[&str]| {
            let who = "-c user.name=t -c user.email=t@t -c commit.gpgsign=false";
            let who: Vec<_> = who.split(' ').collect();
            let repo = at("repo");
            let argv = [&["git", "-C", &repo], &who[..], args].concat();
            output(&argv, Duration::from_secs(20)).unwrap()
        };
        fs::create_dir(at("repo")).unwrap();
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "x"]);
        git(&["worktree", "add", "-q", "--detach", &at("wt")]);
        let ledger = {
            fs::create_dir(at("state")).unwrap();
            Ledger::new(&dir.join("state/worker-launches"), 9).unwrap()
        };
        let (home, socket) = (account_home(), at("mios-human"));
        let vendor = Path::new(BRIEF).with_file_name("../mios.toml");
        let mut server = Command::new("tmux");
        for (key, _) in std::env::vars() {
            let ours = ["MIOS_", "TMUX", "XDG_", "CODEX_", "CLAUDE_", "VIBE_"];
            if ours.iter().any(|p| key.starts_with(p)) {
                server.env_remove(key);
            }
        }
        let dirty = edit.take("dirty").map_or("", |_| "1");
        let cli = match edit.s("agent") {
            // Its folder is trusted by the session settings this one already has.
            "agy" => arr!["cli", at("cli/native/agy"), "--settings", "{}", "-i", "go"],
            _ => arr!["--launch-agent", "codex", "go"],
        };
        let tags = PANE_TAGS.map(|tag| format!("#{{{tag}}}")).join("|");
        server
            .args(["-S", &socket, "-f", "/dev/null", "new-session", "-d"])
            .args("-s main -x 150 -c".split(' '))
            .args([&at("repo"), "sleep 100"])
            .env("HOME", &home)
            .env("BOOT_DIR", &dir)
            .env("BOOT_EXE", &exe)
            .env("BOOT_CLI", cli.dumps(false, true))
            .env("BOOT_HELD", if held_launch { "1" } else { "" })
            .env("BOOT_TAGS", tags)
            .env("BOOT_DIRTY", dirty)
            .env("MIOS_VENDOR_TOML", vendor)
            .env("MIOS_HOST_TOML", at("host.toml"))
            .env("MIOS_USER_TOML", at("none"))
            .env("MIOS_AGENT_RELAY_STATE", at("state"));
        assert!(server.status().unwrap().success());

        let mut profile = profile();
        for (key, _) in profile.clone().rows() {
            let home = home.to_str().unwrap();
            profile.put(key, if key == "HOME" { home } else { "" });
        }
        let row = obj! {
            "launch_id" => ID, "state" => "admitted", "generation" => "g", "head_id" => "head",
            "worker_id" => "w1", "task_id" => "t1", "agent" => "codex", "worktree" => at("wt"),
            "revision" => git(&["rev-parse", "HEAD"]).trim(), "task" => "do it", "socket" => &socket,
            "head_pane" => "%0", "window" => "@0", "session" => "main", "profile" => profile,
            "execution" => "interactive", "prompt_template" => arr!["--disable", "daemon_auto_start", "{prompt}"],
        };
        ledger.write(&row.with(&edit)).unwrap();
        let args = arr!["boot", ID, ledger.root.to_str().unwrap()].dumps(false, true);
        let run = format!(
            "BOOT_ARGS={} exec \"$BOOT_EXE\" front::boot::tests::probe --exact --ignored --nocapture 2>$BOOT_DIR/err",
            sh_quote(&args)
        );
        tmux(
            &socket,
            &["split-window", "-d", "-t", "%0", "-c", &at("wt"), &run],
        )
        .unwrap();
        for (tag, value) in [
            ("@mios-agent-role", "worker"),
            ("@mios-agent-state", "running"),
            ("@mios-worker-launch-id", ID),
            ("@mios-workspace-worker", "%0"),
            ("@mios-mcp-owner", ID),
        ] {
            tmux(&socket, &["set-option", "-p", "-t", "%1", tag, value]).unwrap();
        }
        let gone = || tmux(&socket, &["list-panes", "-F", "#{pane_id}"]).unwrap() == "%0";
        for _ in 0..600 {
            if gone() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let ended = gone();
        tmux(&socket, &["kill-server"]).unwrap();
        assert!(ended, "the launch did not end");
        let told = fs::read_to_string(at("err")).unwrap();
        let row = ledger.get(ID).unwrap().unwrap();
        (held, row, told)
    }

    #[test]
    fn a_launch_becomes_its_cli_or_gives_back_what_it_took() {
        let (dir, row, told) = launched(obj! {}, true);
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).unwrap();
        assert_eq!(told, "");
        let (startup, worktree) = (format!("startup-{}", &ID[..48]), row.s("worktree"));
        for (key, value) in [
            ("state", "cli_started"),
            ("relay_status", "queued"),
            ("layout_status", "managed"),
            ("folder_trust", "scoped_cli_config"),
            // The account's own overlay allows it, but only /etc/mios counts.
            ("remote_control", "owner_opt_in_required"),
            ("startup_message_id", &startup),
        ] {
            assert_eq!(row.s(key), value, "{key}");
        }
        assert!(row.int("cli_pid").is_some() && row.int("cli_start").is_some());
        let approved = WORKSPACE_AUTO_TOOLS.map(|tool| {
            format!("-c mcp_servers.mios-control.tools.{tool}.approval_mode=\"approve\" ")
        });
        let ran = format!(
            "-c projects.\"{worktree}\".trust_level=\"trusted\" {}go\n",
            approved.concat()
        );
        assert_eq!(read("cli.out"), ran);
        // The waiter is this pane's first process, and the receipt names the CLI under it.
        let number = |key: &str| row.int(key).unwrap();
        let waiter = number("bootstrap_pid");
        assert_eq!(read("status"), format!("5 {waiter}\n"));
        let pids = format!("{} {waiter}\n", number("cli_pid"));
        assert_eq!(read("pids"), pids);
        // The waiter clears the tags; a launch without one clears its own.
        assert_eq!(read("during"), "codex|worker|running\n");
        assert_eq!(read("after"), "codex|worker|running\n");
        let (unheld, left, told) = launched(obj! {}, false);
        assert_eq!((told.as_str(), left.s("state")), ("", "cli_started"));
        for (file, text) in [("during", "codex|worker|running\n"), ("after", "||\n")] {
            let seen = fs::read_to_string(unheld.path().join(file)).unwrap();
            assert_eq!(seen, text, "{file}");
        }
        let plan = strict_json(&read("plan")).unwrap();
        let lease = format!("state/worker-launches/{ID}.lease");
        let token = plan.at("worker.token").and_then(Json::as_str).unwrap();
        assert_eq!(read(&lease), token);
        let mode = fs::metadata(dir.path().join(&lease)).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!canonical(&row).contains(token));
        let brief = fs::read_to_string(BRIEF).unwrap();
        let start = arr![
            "--launch-agent",
            "codex",
            "--disable",
            "daemon_auto_start",
            worker_prompt(&row, &brief)
        ];
        assert_eq!(plan.list("argv")[1..].to_json(), start);
        assert_eq!(plan.list("after").len(), 3);
        // The CLI gets its own words and then the one prompt.
        let argv = plan.list("argv").iter().filter_map(Json::as_str);
        let argv: Vec<&str> = argv.collect();
        let brief = fs::read_to_string(BRIEF).unwrap();
        let [.., disable, daemon, prompt] = &argv[..] else {
            panic!("{argv:?}")
        };
        assert_eq!([*disable, *daemon], ["--disable", "daemon_auto_start"]);
        assert_eq!(*prompt, worker_prompt(&row, &brief));

        // A folder that changed, or settings of its own, stop the CLI before it runs.
        let agy = obj! { "agent" => "agy", "prompt_template" => arr!["-i", "{prompt}"] };
        for (edit, blocker) in [
            (obj! { "dirty" => 1 }, "folder_trust_dirty_worktree"),
            (agy, "folder_trust_conflicting_settings"),
        ] {
            let (dir, row, _) = launched(edit, true);
            let status = fs::read_to_string(dir.path().join("status")).unwrap();
            assert_eq!(status.split(' ').next(), Some("2"), "{blocker}");
            let seen = ["state", "blocker", "folder_trust"].map(|key| row.s(key));
            assert_eq!(seen, ["blocked", blocker, "blocked"]);
            assert!(!dir.path().join("cli.out").exists(), "{blocker}");
        }
        assert_eq!(read("calls").matches("unregister").count(), 0);

        // The real waiter, given this plan, records the exit and gives back the identity and its lease.
        let mut given: serde_json::Value = serde_json::from_str(&read("plan")).unwrap();
        given["argv"] = serde_json::json!(["/bin/sh", "-c", "exit 5"]);
        assert_eq!(crate::hold::hold(&given), Ok(5));
        let ended = Ledger::new(&dir.path().join("state/worker-launches"), 9).unwrap();
        let ended = ended.get(ID).unwrap().unwrap();
        let exit = (
            ended.s("state"),
            ended.int("exit_code"),
            ended.int("cli_pid"),
        );
        assert_eq!(exit, ("exited", Some(5), row.int("cli_pid")));
        assert!(!dir.path().join(&lease).exists());
        let asked = strict_json(&read("state/asked")).unwrap();
        let asked = ["action", "agent_id", "token"].map(|key| asked.s(key));
        assert_eq!(asked, ["unregister", "w1", token]);

        let (mode, damaged) = ("unsupported_worker_execution", "worker_startup_unverified");
        let claimed = "bootstrap_already_claimed_or_invalid";
        let refused = [
            (obj! { "execution" => 5 }, mode, "blocked", Some(mode), true),
            // Someone else's claim is not this process's receipt to change.
            (
                obj! { "state" => "bootstrapping" },
                claimed,
                "bootstrapping",
                None,
                false,
            ),
            // A damaged receipt starts nothing.
            (
                obj! { "task" => Json::Null },
                damaged,
                "outcome_unknown",
                Some(damaged),
                true,
            ),
            // The operator interrupted it.
            (
                obj! { "task_id" => "stop" },
                "",
                "bootstrap_registered",
                None,
                true,
            ),
        ]
        .map(|row| {
            let edit = row.0.clone();
            (row, std::thread::spawn(move || launched(edit, true)))
        });
        for ((edit, said, state, blocker, registered), launch) in refused {
            let (dir, row, told) = launch.join().unwrap();
            let said = if said.is_empty() {
                String::new()
            } else {
                format!("[mios-worker] {said}\n")
            };
            assert_eq!(told, said, "{edit:?}");
            assert_eq!(row.s("state"), state, "{edit:?}");
            assert_eq!(
                row.get("blocker"),
                blocker.map(|b| b.to_json()).as_ref(),
                "{edit:?}"
            );
            let calls = fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
            let last = calls.lines().last().unwrap_or_default();
            assert_eq!(last.contains("unregister"), registered, "{edit:?}");
            for left in [&lease, "plan"] {
                assert!(!dir.path().join(left).exists(), "{edit:?} left {left}");
            }
        }

        // A status check waits for the program alone.
        for (script, limit, passed) in [
            ("sleep 30 & exit 0", 15_000, true),
            ("exit 1", 15_000, false),
            ("exec sleep 30", 50, false),
        ] {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            let begun = Instant::now();
            let answer = succeeds(cmd, Duration::from_millis(limit)).unwrap();
            assert_eq!(answer, passed, "{script}");
            assert!(begun.elapsed() < Duration::from_secs(20), "{script}");
        }
    }

    #[test]
    fn bad_arguments_and_remote_control_without_its_owner_are_refused() {
        for argv in [&["x".into(), "/".into()][..], &[ID.into()]] {
            assert_eq!(
                bootstrap(argv),
                blocked("invalid_bootstrap_arguments"),
                "{argv:?}"
            );
        }
        for argv in [&["/nonexistent/cli".into()][..], &[]] {
            assert!(replace_process(argv).is_err(), "{argv:?}");
        }

        let (go, twice) = ("/x/agy -i go", "/x/agy --remote-control");
        let unverified = "signed_in_supported_provider_unverified";
        let (requested, added) = ("requested_unverified", "/x/agy --remote-control -i go");
        let present = "unexpected_existing_option";
        // Signed in is None where the provider must not be asked.
        for (agent, headless, allowed, signed_in, words, status, ran) in [
            ("agy", false, false, None, go, "owner_opt_in_required", go),
            ("agy", true, true, None, go, "unsupported", go),
            ("codex", false, true, None, go, "unsupported", go),
            ("codex", true, true, None, go, "unsupported", go),
            ("claude", false, true, None, go, "unsupported", go),
            ("vibe", false, true, None, go, "unsupported", go),
            ("agy", false, true, Some(false), go, unverified, go),
            ("agy", false, true, Some(true), go, requested, added),
            ("agy", false, true, None, twice, present, twice),
        ] {
            let mut argv: Vec<String> = words.split(' ').map(String::from).collect();
            let asked = std::cell::RefCell::new(Vec::new());
            let ask = |program: &str| {
                asked.borrow_mut().push(program.to_owned());
                signed_in.unwrap()
            };
            let told = worker_remote_control(agent, headless, allowed, &mut argv, ask);
            let once = signed_in.map(|_| "/x/agy".to_owned());
            assert_eq!(asked.into_inner(), Vec::from_iter(once), "{agent}");
            assert_eq!(
                (told, argv.join(" ").as_str()),
                (status, ran),
                "{agent} {signed_in:?}"
            );
        }
        assert!(!verified_remote_account("/bin/sh"));

        // Only root's own program of the known build is asked, and only for its version and status.
        let held = tempfile::tempdir().unwrap();
        let (dir, root) = (held.path(), uid() == 0);
        let dir = &fs::canonicalize(dir).unwrap();
        let (program, log) = (dir.join("agy"), dir.join("log"));
        let version = "--version pipe\n";
        let both = "--version pipe\nlogin --status /dev/null /dev/null\n";
        for (build, status, mode, owner, signed_in, calls) in [
            ("1.5.30", 0, 0o755, 0, true, both),
            ("1.5.30", 1, 0o755, 0, false, both),
            ("1.5.31", 0, 0o755, 0, false, version),
            ("1.5.30", 0, 0o755, 1000, false, ""),
            ("1.5.30", 0, 0o775, 0, false, ""),
        ] {
            // The shell writes the program, so no other test's fork holds it open for writing.
            let script = r#"#!/bin/sh
fd() { readlink /proc/$$/fd/$1; }
case $1 in
--version) echo "$* pipe" >> LOG; echo BUILD ;;
*) echo "$* $(fd 1) $(fd 2)" >> LOG; exit STATUS ;;
esac
"#
            .replace("LOG", log.to_str().unwrap())
            .replace("BUILD", build)
            .replace("STATUS", &status.to_string());
            let mut write = Command::new("sh");
            write.args(["-c", "rm -f \"$0\" \"$2\"; printf %s \"$1\" > \"$0\""]);
            write.arg(&program).arg(script).arg(&log);
            assert!(write.status().unwrap().success());
            fs::set_permissions(&program, fs::Permissions::from_mode(mode)).unwrap();
            if root {
                std::os::unix::fs::chown(&program, Some(owner), None).unwrap();
            }
            let row = format!("{build} {status} {mode:o} {owner}");
            let seen = signed_in_beneath(&[dir], program.to_str().unwrap());
            assert_eq!(seen, signed_in && root, "{row}");
            let told = fs::read_to_string(&log).unwrap_or_default();
            assert_eq!(told, if root { calls } else { "" }, "{row}");
            // Nor is one outside its folder.
            assert!(!signed_in_beneath(
                &[&dir.join("x")],
                program.to_str().unwrap()
            ));
        }

        // Only a policy that root alone can write counts, never one of any other account.
        let file = dir.join("mios.toml");
        for (value, file_mode, dir_mode, allowed) in [
            ("true", 0o644, 0o700, root),
            ("false", 0o644, 0o700, false),
            ("", 0o644, 0o700, false),
            ("1", 0o644, 0o700, false),
            ("\"true\"", 0o644, 0o700, false),
            ("broken [", 0o644, 0o700, false),
            ("true", 0o664, 0o700, false),
            ("true", 0o644, 0o775, false),
            ("true", 0o644, 0o755, root),
        ] {
            let line = match value {
                "" => String::new(),
                _ => format!("remote_control_owner_opt_in = {value}\n"),
            };
            let text = format!("[mcp.tmux.workspace.dispatch]\n{line}");
            fs::write(&file, text).unwrap();
            for (path, mode) in [(file.as_path(), file_mode), (dir, dir_mode)] {
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            }
            let row = format!("{value} {file_mode:o} {dir_mode:o}");
            assert_eq!(owner_allows_remote_control(dir), allowed, "{row}");
        }
        fs::rename(&file, dir.join("real")).unwrap();
        std::os::unix::fs::symlink("real", &file).unwrap();
        assert!(!owner_allows_remote_control(dir), "a linked policy");
        assert!(!owner_allows_remote_control(&dir.join("none")), "no folder");
    }
}
