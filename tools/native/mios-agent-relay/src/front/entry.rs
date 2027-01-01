// AI-hint: The mios-mcp-server command line: workspace commands, worker registry commands, agent launch and serving.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::{
    agents, agy, argv, boot, catalog, clients, common::*, desk, dispatch, http, install, ledger, names,
    proto, release, server, trust,
};
use crate::obj;
use mios_runtime::support::Json;
use std::{
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

/// Key and hook commands reach the relay before any configuration is read, so its FHS path stands here.
const RELAY: &str = "/usr/libexec/mios/mios-agent-relay";
const HELP: &str = "MiOS MCP server (no arguments starts stdio). Verified head commands:
--worker-repair ID  Preview or bind an exact corrected head dispatch after a rejected task token.
--worker-recovery  Verified head only. Print current-task MCP batches and review reasons without sending.
--worker-next [--brief]  Read tasks.jsonl via mios-task next and list waiting workers, oldest first.
--worker-refill  Read approved JSON array from stdin. Claim eligible tasks and bind workers.
--worker-handoff Bind existing claims only. Both accept exactly these string fields:
launch_id, worker_id, from_task_id, task_id, report_id. Send assignments separately via MCP.";
const INSTALL_USAGE: &str =
    "usage: mios-mcp-server [-h] --install-native --source-root SOURCE_ROOT [--root ROOT]";

/// Arguments after the program name; the exit status.
pub fn main(args: &[String]) -> i32 {
    run(args).unwrap_or_else(|error| {
        warn(&format!("mios-mcp-server: {error}"));
        1
    })
}

fn say(text: &str) -> Res<()> {
    Ok(writeln!(std::io::stdout(), "{text}")?)
}
fn warn(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}
/// Become PROGRAM; returns only when it cannot start.
fn become_program<T>(program: &str, args: &[&str]) -> Res<T> {
    let error = replace(Command::new(program).args(args));
    fail(format!("{program}: {error}"))
}

fn run(args: &[String]) -> Res<i32> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let given = |name: &str| words.contains(&name);
    match words[..] {
        ["--workspace-ensure", ref rest @ ..] => hook("ensure", rest),
        ["--workspace-resize", ref rest @ ..] => hook("resize", rest),
        ["--workspace-focus" | "--workspace-view", ..] => become_program(RELAY, &words),
        ["--help" | "-h"] => say(HELP).map(|()| 0),
        ["--monitor-request"] => {
            say(&agents::monitor_ui_request()?.dumps(false, true))?;
            Ok(0)
        }
        ["--workspace-menu" | "--desktop-chat"] => {
            let shell = ["/bin/bash", "--rcfile", "/usr/share/mios/tmux/mios-bashrc"];
            match agents::run_monitor_ui("clients", words[0] == "--desktop-chat", Some(&shell))? {
                0 => become_program(shell[0], &shell[1..]),
                code => Ok(code),
            }
        }
        ["--workspace", ref rest @ ..] => open_workspace(rest),
        _ if given("--project-agent-clients") => clients::project_agent_clients(None, false).map(|()| 0),
        ["--agent-cli", ..] => agents::agent_cli_main(&args[1..]),
        ["--worker-repair", old] => registry("", dispatch::repair_dispatch(old)),
        ["--worker-recovery"] => registry("worker_next", dispatch::worker_next(false, true)),
        ["--worker-next"] => registry("worker_next", dispatch::worker_next(false, false)),
        ["--worker-next", "--brief"] => registry("worker_next", dispatch::worker_next(true, false)),
        ["--worker-refill" | "--worker-handoff"] => {
            let mut raw = String::new();
            let items = std::io::stdin()
                .read_to_string(&mut raw)
                .map_err(Fail::from)
                .and_then(|_| Ok(strict_json(&raw)?));
            match items {
                Ok(items) => registry(
                    "handoff",
                    dispatch::handoff(&items, words[0] == "--worker-refill"),
                ),
                refused => registry("main", refused),
            }
        }
        ["--worker-bootstrap", ..] => boot::bootstrap(&args[1..]),
        ["--launch-agent"] => fail("Usage: mios agent NAME [ARGS...]"),
        ["--launch-agent", name, ..] => launch(name, args[2..].to_vec()),
        _ if given("--install-native") => install_native(&words),
        ["--federation-status"] => {
            let status = server::federation_status();
            say(&status.pretty(2, false, true))?;
            let settled = ["stopped", "ready", "disabled", "system-owned"];
            let servers = status.list("servers").iter();
            Ok(i32::from(
                !servers
                    .map(|row| row.s("status"))
                    .all(|s| settled.contains(&s)),
            ))
        }
        _ => serve(&words),
    }
}

fn hook(event: &str, rest: &[&str]) -> Res<i32> {
    let bound = &rest[..rest.len().min(2)];
    become_program(RELAY, &[&["--workspace-hook", event], bound].concat())
}

/// Print a registry answer. STAGE names the step for a failure without a blocker; "" lets it end the program.
fn registry(stage: &str, result: Res<Json>) -> Res<i32> {
    match result {
        Ok(answer) => {
            say(&answer.compact(false, true))?;
            let refused =
                matches!(&answer, Json::List(rows) if rows.iter().any(|row| row.has("blocker")));
            Ok(if refused { 2 } else { 0 })
        }
        Err(Fail::Blocked(code)) => {
            say(&obj! { "blocker" => code }.dumps(false, true))?;
            Ok(2)
        }
        Err(error) if stage.is_empty() => Err(error),
        Err(error) => {
            let reason = match error {
                Fail::Timeout(_) => "TimeoutExpired",
                _ if stage == "main" => "JSONDecodeError",
                _ => "ValueError",
            };
            let answer = obj! { "blocker" => "worker_registry_or_context_unavailable", "reason" => reason, "stage" => stage };
            say(&answer.dumps(false, true))?;
            warn(&format!("mios-mcp-server: {error}"));
            Ok(2)
        }
    }
}

fn open_workspace(words: &[&str]) -> Res<i32> {
    let (view, words) = match words {
        ["--compact", rest @ ..] => ("compact", rest),
        _ => ("auto", words),
    };
    let data = config()?;
    let (name, rest) = match words {
        [name, rest @ ..] => (*name, rest),
        [] => {
            let head = need(&data, "mcp.tmux.workspace.head_agent")?;
            (head.as_str().unwrap_or_default(), words)
        }
    };
    let command = if name.is_empty() {
        let (env, adapter) = server_command();
        sh_join(&[&env, &adapter, "--workspace-menu"])
    } else {
        if !agent_cli_config()?
            .list("tools")
            .iter()
            .any(|row| row.s("name") == name)
        {
            return fail("Workspace head is not in the SSOT CLI catalog");
        }
        let head = [
            "/usr/bin/env",
            "MIOS_AGENT_ROLE=head",
            "/usr/bin/mios",
            "agent",
            name,
        ];
        sh_join(&[&head, rest].concat())
    };
    let ambient = env("TMUX").unwrap_or_default();
    let socket = env("MIOS_TMUX_UI_SOCKET")
        .unwrap_or_else(|| ambient.split(',').next().unwrap_or_default().into());
    let request = obj! {
        "socket" => socket,
        "latch" => format!("mios-workspace-{}", token_hex(8)?),
        "directory" => std::env::current_dir()?.to_string_lossy().into_owned(),
        "view" => view,
        "command" => command,
        "observer_command" => desk::WORKSPACE_OBSERVER_COMMAND,
    };
    desk::workspace_call("open", None, request)?;
    Ok(0)
}

fn install_native(words: &[&str]) -> Res<i32> {
    let usage = |problem: &str| {
        warn(&format!(
            "{INSTALL_USAGE}\nmios-mcp-server: error: {problem}"
        ));
        Ok(2)
    };
    let (mut source, mut root) = (None, "/");
    let mut rest = words.iter();
    while let Some(word) = rest.next() {
        let (name, inline) = word
            .split_once('=')
            .map_or((*word, None), |(n, v)| (n, Some(v)));
        match name {
            "--install-native" if inline.is_none() => {}
            "-h" | "--help" => return say(INSTALL_USAGE).map(|()| 0),
            "--source-root" | "--root" => {
                let next = || {
                    rest.next()
                        .copied()
                        .filter(|v| !v.starts_with('-') || *v == "-")
                };
                let Some(value) = inline.or_else(next) else {
                    return usage(&format!("argument {name}: expected one argument"));
                };
                if name == "--root" {
                    root = value;
                } else {
                    source = Some(value);
                }
            }
            _ => return usage(&format!("unrecognized arguments: {word}")),
        }
    }
    let Some(source) = source else {
        return usage("the following arguments are required: --source-root");
    };
    install::install_native(Path::new(source), Path::new(root)).map(|()| 0)
}

fn set_default(name: &str, value: &str) {
    if std::env::var_os(name).is_none() {
        std::env::set_var(name, value);
    }
}
fn set_all(values: Vec<(String, String)>) {
    for (name, value) in values {
        std::env::set_var(name, value);
    }
}
/// Remove NAME from this process's environment, so the agent's own shells cannot inherit it.
fn take_env(name: &str) -> String {
    let value = std::env::var(name).unwrap_or_default();
    std::env::remove_var(name);
    value
}

/// A model catalog does not prove that the backend answers, so ask for one completion. The reason when it does not.
fn local_inference_problem() -> Res<Option<&'static str>> {
    let data = config()?;
    let budget = match need(&data, "mcp.tmux.timeout_s")? {
        Json::Int(seconds) if *seconds > 0 => Duration::from_secs(*seconds as u64 + 10),
        _ => return fail("[mcp.tmux].timeout_s must be a positive integer"),
    };
    let mut probe = Command::new(native_helper(AI_CONFIG));
    probe.args(["--root", "/", "--probe-inference"]);
    Ok(match capture(probe, Some(b""), budget) {
        Ok(done) if done.code == 0 => None,
        Ok(_) => Some("The selected local inference service is unavailable."),
        Err(Fail::Timeout(_)) => Some("The local inference check timed out."),
        Err(_) => Some("Could not run the local inference check."),
    })
}

fn launch(name: &str, mut user_args: Vec<String>) -> Res<i32> {
    let cfg = agent_cli_config()?;
    let Some(row) = cfg.list("tools").iter().find(|row| row.s("name") == name) else {
        return fail("Agent is not in the SSOT CLI catalog");
    };
    let exports = exports()?;
    let endpoint = env("MIOS_AI_ENDPOINT")
        .or_else(|| exports.get("MIOS_AI_ENDPOINT").cloned())
        .filter(|url| !url.is_empty())
        .ok_or("SSOT AI endpoint is required")?;
    let model = exports
        .get("MIOS_AI_AGENT_MODEL")
        .ok_or("MIOS_AI_AGENT_MODEL is missing from the SSOT exports")?;
    set_default("MIOS_AI_ENDPOINT", &endpoint);
    set_default("MIOS_AI_GATEWAY_MODEL", model);
    for (key, value) in row.get("env").map_or(&[][..], JsonExt::rows) {
        set_default(key, value.as_str().unwrap_or_default());
    }
    release::stage_runtime(&cfg, row)?;
    let options = user_args
        .split(|arg| arg == "--")
        .next()
        .unwrap_or_default();
    let inspection = argv::is_inspection_args(name, options);
    let cloud = row.s("kind") == "cloud";
    // A locally installed CLI keeps its own model and credentials unless the deployment opts it into the local route.
    let mut backend = match row.get("runtime_backend") {
        None if cloud => "cloud".to_owned(),
        None => "native".into(),
        Some(Json::Str(kind)) if matches!(kind.as_str(), "native" | "local" | "cloud") => {
            kind.clone()
        }
        Some(_) => return fail("Agent runtime_backend must be native, local, or cloud"),
    };
    let role = std::env::var("MIOS_AGENT_ROLE").unwrap_or_default();
    if matches!(name, "codex" | "codex-cloud") {
        let folder = env("CODEX_HOME").map_or_else(|| home().join(".codex"), PathBuf::from);
        let file = folder.join("config.toml");
        let settings = if file.is_file() {
            let text = std::fs::read_to_string(&file)?;
            text.parse::<toml::Table>()
                .map_err(|error| format!("{}: {}", file.display(), error.message()))?
        } else {
            toml::Table::new()
        };
        let provider = settings.get("model_provider").and_then(toml::Value::as_str);
        (backend, user_args) = argv::codex_launch_policy(name, &user_args, provider, model)?;
        if name == "codex" && !inspection && matches!(role.as_str(), "worker" | "head") {
            // Session coordination only: shell, files and other tools stay under the operator's own policy.
            let approve =
                |tool| format!("mcp_servers.mios-control.tools.{tool}.approval_mode=\"approve\"");
            let approved = ledger::WORKSPACE_AUTO_TOOLS
                .iter()
                .flat_map(|tool| ["-c".into(), approve(tool)]);
            user_args = approved.chain(user_args).collect();
        }
    }
    if backend != "local" {
        argv::clear_mios_openai_override(&endpoint);
    } else {
        if !inspection {
            if let Some(problem) = local_inference_problem()? {
                // Endpoints, probe output and the command line stay out of this message.
                warn(&format!("{problem} Check MiOS Agent Pipe and its inference backend. Your provider selection is unchanged."));
                return Ok(69); // EX_UNAVAILABLE
            }
        }
        set_default("OPENAI_BASE_URL", &endpoint);
        set_default("OPENAI_API_BASE", &endpoint);
    }
    let held = take_env(names::HELD_LAUNCH_ENV) == "1";
    let wrapper_pane = take_env(desk::AGENT_LAUNCH_PANE_ENV);
    let ui = if inspection {
        None
    } else {
        desk::agent_tmux_context()?
    };
    let mut start = Start {
        name,
        row,
        cfg: &cfg,
        user_args,
        inspection,
        cloud,
        held,
        role: &role,
        head_pane: false,
    };
    let Some(ui) = ui else {
        return start.run(None);
    };
    let (socket, pane) = (ui.s("socket"), ui.s("pane"));
    std::env::set_var("MIOS_TMUX_UI_SOCKET", socket);
    std::env::set_var("MIOS_TMUX_UI_PANE", pane);
    let marks = "#{@mios-agent-role}|#{@mios-worker-launch-id}|#{@mios-workspace-head}";
    let marks = tmux(socket, &["display-message", "-p", "-t", pane, marks])?;
    let (marks, seat) = marks.trim().rsplit_once('|').unwrap_or((&marks, ""));
    let launch_id = env("MIOS_WORKER_LAUNCH_ID");
    if !owns_tags(marks, wrapper_pane == pane, launch_id.as_deref()) {
        return start.run(None);
    }
    // Ctrl-C must not end this process before the tags are cleared.
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(libc::SIGINT, interrupted.clone())?;
    tmux(
        socket,
        &["set-option", "-p", "-t", pane, "@mios-agent-kind", name],
    )?;
    start.head_pane = seat == pane;
    let result = start.run(Some((&ui, &interrupted)));
    for tag in names::PANE_TAGS {
        let _ = tmux(socket, &["set-option", "-pqu", "-t", pane, tag]);
    }
    if interrupted.load(Ordering::Relaxed) {
        return Ok(130);
    }
    result
}

/// Whether this launch may set and clear its pane's tags; MARKS is the pane's `role|launch id`.
/// A pane with a role belongs to another agent, and a launch from its shell must not retag it. The exception is
/// this launch's own worker pane: named by the wrapper that tagged it, or marked with this LAUNCH_ID.
fn owns_tags(marks: &str, wrapper_named_it: bool, launch_id: Option<&str>) -> bool {
    let (role, marked) = marks.trim().split_once('|').unwrap_or((marks.trim(), ""));
    role.is_empty() || wrapper_named_it || (!marked.is_empty() && launch_id == Some(marked))
}

/// One agent launch whose environment and backend are settled.
struct Start<'a> {
    name: &'a str,
    row: &'a Json,
    cfg: &'a Json,
    user_args: Vec<String>,
    inspection: bool,
    cloud: bool,
    held: bool,
    role: &'a str,
    /// It owns the tags of the pane its workspace names as the head's.
    head_pane: bool,
}
impl Start<'_> {
    /// TAGGED is the pane context whose tags this launch owns, with its Ctrl-C flag.
    fn run(self, tagged: Option<(&Json, &AtomicBool)>) -> Res<i32> {
        let Start {
            name,
            row,
            cfg,
            user_args,
            inspection,
            cloud,
            held,
            role,
            head_pane,
        } = self;
        let launch_id = env("MIOS_WORKER_LAUNCH_ID");
        if !inspection
            && !cloud
            && role == "worker"
            && launch_id.is_none()
            && !argv::is_headless_invocation(name, &user_args)
        {
            let folder = trust::verify_deploy_folder(&std::env::current_dir()?.to_string_lossy())?;
            trust::verify_deploy_folder_trust(name, &folder)?;
        }
        // Started by hand in the head's own pane, a client takes the head's place again.
        let is_head = role == "head"
            || head_pane
                && role.is_empty()
                && launch_id.is_none()
                && !argv::is_headless_invocation(name, &user_args);
        let mut head = obj! {};
        let mut head_args = Vec::new();
        if !inspection {
            if is_head {
                let data = config()?;
                let workspace = need(&data, "mcp.tmux.workspace")?;
                head = workspace.get("head").cloned().unwrap_or(head);
                if cloud {
                    let (brief, vars) = argv::head_brief_args(name, &head, &user_args)?;
                    set_all(vars);
                    head_args = brief;
                }
                enter_head_worktree(name, &data).map_err(|error| {
                    Fail::Other(format!(
                        "Cannot establish verified MiOS head checkout from origin/main: {error}"
                    ))
                })?;
                if let Some((ui, _)) = tagged {
                    let tag = [
                        "set-option",
                        "-p",
                        "-t",
                        ui.s("pane"),
                        "@mios-agent-role",
                        "head",
                    ];
                    tmux(ui.s("socket"), &tag)?;
                }
            }
            clients::project_agent_clients(None, name == "agy" && is_head && head_pane)?;
        }
        let program = program(name, cfg, row, cloud)?;
        let waits_for_brief = name == "agy" && is_head && user_args.is_empty();
        let final_args = if cloud {
            argv::interactive_cloud_args(name, &user_args, &head_args)
        } else if inspection {
            user_args
        } else {
            let (args, vars) =
                argv::prepare_agent_launch_argv(name, row, &user_args, &head, is_head)?;
            if is_head {
                set_all(vars);
            }
            args
        };
        if tagged.is_some_and(|(_, interrupted)| interrupted.load(Ordering::Relaxed)) {
            return Ok(130);
        }
        if waits_for_brief {
            if !head_pane {
                return fail("AGY Head needs the active managed selector pane");
            }
            return agy::run_head(&program, &final_args, &*config()?);
        }
        let mut command = [vec![program], final_args].concat();
        if !inspection && !cloud && launch_id.is_some() {
            if name == "agy" {
                command = agy::stage_worker(command)?;
            }
            return boot::run_cli(command, held);
        }
        agents::run_agent_cli(command, tagged.map(|(ui, _)| ui))
    }
}

fn enter_head_worktree(name: &str, data: &Json) -> Res<()> {
    let (folder, revision, created) = trust::ensure_head_worktree(name, data)?;
    std::env::set_current_dir(&folder)?;
    std::env::set_var("PWD", &folder);
    std::env::set_var("MIOS_HEAD_WORKTREE", &folder);
    std::env::set_var("MIOS_HEAD_REVISION", &revision);
    if created {
        let short: String = revision.chars().take(8).collect();
        warn(&format!(
            "[mios-workspace] created head worktree {folder} ({short})"
        ));
    }
    Ok(())
}

/// The file that runs catalog ROW.
fn program(name: &str, cfg: &Json, row: &Json, cloud: bool) -> Res<String> {
    // Without a prefix the payload path would be relative to the caller's folder.
    let prefix = need(cfg, "linux_prefix")?.as_str().unwrap_or_default();
    if !prefix.starts_with('/') {
        return fail("[agent_cli].linux_prefix must be an absolute path");
    }
    let prefix = Path::new(prefix);
    if cloud {
        let installed =
            ["compat/codex-cloud/bin/codex.js", "npm/bin/codex"].map(|file| prefix.join(file));
        let template = row.s("launch_template").split_whitespace().next();
        return installed
            .into_iter()
            .find(|file| name == "codex-cloud" && executable(file))
            .or_else(|| which(template?))
            .or_else(|| which(name))
            .or_else(|| which(&name.replace("-cloud", "")))
            .map(|file| file.to_string_lossy().into_owned())
            .ok_or_else(|| {
                format!("{name} cloud CLI is not installed or not found on PATH").into()
            });
    }
    let folder = match row.s("kind") {
        "native" => return install::resolve_native_agent_executable(cfg, row),
        "npm" => "npm/bin",
        _ => "bin",
    };
    let file = prefix.join(folder).join(name);
    let shown = file.display();
    if executable(&file) {
        return Ok(shown.to_string());
    }
    if file.is_file() {
        // A self-update run as root under umask 077 leaves the file private to root.
        let mode = file.metadata()?.permissions().mode() & 0o7777;
        return fail(format!(
            "{shown} is not executable by this user (mode {mode:o}); an update ran as root: sudo chmod 0755 {shown}"
        ));
    }
    fail(format!(
        "{name} is not installed; run sudo mios agents --install"
    ))
}

/// The values of `NAME VALUE` and `NAME=VALUE`, in order.
fn values<'a>(words: &'a [&str], name: &'a str) -> impl Iterator<Item = &'a str> {
    words.iter().enumerate().filter_map(move |(at, word)| {
        if *word == name {
            return words.get(at + 1).copied();
        }
        word.strip_prefix(name)?.strip_prefix('=')
    })
}

fn http_port(words: &[&str], named: Option<String>, data: &Json) -> Res<u16> {
    let configured = match data.at("ports.mcp") {
        Some(Json::Int(port)) if *port != 0 => Some(port.to_string()),
        Some(Json::Str(port)) => Some(port.clone()),
        _ => None,
    };
    let port = [
        values(words, "--port").last().map(str::to_owned),
        named,
        configured,
    ]
    .into_iter()
    .flatten()
    .find(|port| !port.is_empty())
    .ok_or("[ports].mcp is missing or invalid")?;
    port.trim()
        .parse()
        .map_err(|_| format!("invalid HTTP port: {port:?}").into())
}

fn serve(words: &[&str]) -> Res<i32> {
    catalog::agent_pipe_url()?;
    for scope in values(words, "--scope") {
        catalog::add_scope(scope);
    }
    let asked = std::env::var("MIOS_MCP_HTTP").unwrap_or_default();
    let http = words.contains(&"--http")
        || matches!(asked.trim().to_lowercase().as_str(), "1" | "true" | "yes");
    // Only the plain local command may find its head by process ancestry.
    server::bind_workspace_stdio(http, !http && words.is_empty());
    let verified = verified_workspace();
    // Declared before the application, so the delivery child is stopped last.
    let _delivery = match verified.as_deref() {
        Some("workspace_head") if !agy::preflight() => Some(desk::start_workspace_delivery()?),
        _ => None,
    };
    // Role projections still pass --tmux-only. Only a verified workspace gets the full catalog despite it.
    let own_scope = verified.is_some_and(|role| {
        let scopes = catalog::active_scopes();
        !scopes.is_empty() && scopes.iter().all(|scope| *scope == role)
    });
    let terminal_only = words.contains(&"--tmux-only") && !own_scope;
    if !terminal_only && !agy::preflight() {
        catalog::ensure_warm();
        std::thread::Builder::new()
            .name("mcp-refresh".into())
            .spawn(catalog::refresh_loop)?;
    }
    let app = server::App::new(terminal_only, http, false)?;
    let served = if http {
        serve_http(words, &app)
    } else {
        proto::serve_stdio(app.clone())
    };
    app.close();
    served.map(|()| 0)
}

fn serve_http(words: &[&str], app: &Arc<server::App>) -> Res<()> {
    let bound = std::env::var("MIOS_MCP_BIND_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let host = values(words, "--host").last().unwrap_or(&bound);
    let port = http_port(words, env("MIOS_PORTS_MCP"), &*config()?)?;
    let control = server::App::new(false, true, true)?;
    let served = http::serve_http(app.clone(), control.clone(), host, port);
    control.close();
    served
}

#[cfg(test)]
mod tests {
    use super::super::nested;
    use super::*;

    #[test]
    fn command_lines_statuses_marks_and_ports_are_judged() {
        let words = |line: &str| -> Vec<String> { line.split(' ').map(str::to_owned).collect() };
        for (line, status) in [
            ("--help", Ok(0)),
            ("--install-native", Ok(2)),
            ("--install-native --root", Ok(2)),
            ("--install-native --source-root --root /x", Ok(2)),
            ("--install-native --source-root /x --rot /x", Ok(2)),
            ("--install-native -h", Ok(0)),
            ("--launch-agent", fail("Usage: mios agent NAME [ARGS...]")),
        ] {
            assert_eq!(run(&words(line)), status, "{line}");
        }
        assert_eq!(main(&words("--launch-agent")), 1);

        let row = obj! { "launch_id" => "a" };
        let refused = obj! { "blocker" => "task_not_ready" };
        for (stage, result, status) in [
            ("handoff", Ok(Json::List(vec![row.clone()])), Ok(0)),
            ("handoff", Ok(Json::List(vec![row, refused.clone()])), Ok(2)),
            ("worker_next", Ok(refused), Ok(0)),
            ("", blocked("receipt_not_found"), Ok(2)),
            ("worker_next", fail("no store"), Ok(2)),
            ("", fail("no store"), fail("no store")),
        ] {
            let row = format!("{stage} {result:?}");
            assert_eq!(registry(stage, result), status, "{row}");
        }

        for (marks, wrapper, id, owned) in [
            ("|", false, None, true),
            ("worker|abc", false, None, false),
            ("worker|abc", false, Some("abd"), false),
            ("worker|", false, Some(""), false),
            ("head", false, None, false),
            ("worker|abc", false, Some("abc"), true),
            ("worker|", true, None, true),
        ] {
            assert_eq!(owns_tags(marks, wrapper, id), owned, "{marks} {id:?}");
        }

        // The last named port wins over the environment, and that over the SSOT.
        let ssot = obj! { "ports" => obj! { "mcp" => 8765 } };
        let range = "invalid HTTP port: \"65536\"";
        for (line, named, port) in [
            ("--port 1 --http --port=2 --portal=9", Some("3"), Ok(2)),
            ("--port=", Some(" 3 "), Ok(3)),
            ("--port", None, Ok(8765)),
            ("--port 65536", None, fail(range)),
        ] {
            let named = named.map(str::to_owned);
            assert_eq!(
                http_port(&line.split(' ').collect::<Vec<_>>(), named, &ssot),
                port,
                "{line}"
            );
        }
        let missing = fail("[ports].mcp is missing or invalid");
        assert_eq!(http_port(&[], None, &obj! {}), missing);
        let scopes = ["--scope", "a,b", "--scope=c", "--scope"];
        assert_eq!(values(&scopes, "--scope").collect::<Vec<_>>(), ["a,b", "c"]);
    }

    #[test]
    fn the_payload_file_is_found_or_named_with_its_repair() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let npm = obj! { "kind" => "npm" };
        let cloud = obj! { "kind" => "cloud", "launch_template" => "no-such-cli {task}" };
        let under = |prefix: &str| obj! { "linux_prefix" => prefix };
        for cfg in [obj! {}, under(""), under(".")] {
            assert!(program("codex", &cfg, &npm, false).is_err(), "{cfg:?}");
        }
        let cfg = under(root);
        let (vendor, compat) = ("npm/bin/codex", "compat/codex-cloud/bin/codex.js");
        let at = |path: &str| format!("{root}/{path}");
        let private = format!("{0} is not executable by this user (mode 600); an update ran as root: sudo chmod 0755 {0}", at(vendor));
        let absent = "codex is not installed; run sudo mios agents --install";
        let no_cloud = "absent-cloud cloud CLI is not installed or not found on PATH";
        // Each row adds its file to those of the rows before it.
        for (made, name, found) in [
            (None, "codex", fail(absent)),
            (Some((vendor, 0o600)), "codex", fail(private)),
            (Some((vendor, 0o755)), "codex", Ok(at(vendor))),
            (None, "codex-cloud", Ok(at(vendor))),
            (Some((compat, 0o755)), "codex-cloud", Ok(at(compat))),
            (None, "absent-cloud", fail(no_cloud)),
        ] {
            if let Some((path, mode)) = made {
                let file = dir.path().join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, "").unwrap();
                std::fs::set_permissions(&file, PermissionsExt::from_mode(mode)).unwrap();
            }
            let hosted = name.ends_with("-cloud");
            let item = if hosted { &cloud } else { &npm };
            assert_eq!(program(name, &cfg, item, hosted), found, "{name} {made:?}");
        }
    }

    /// A stand-in agent CLI: records its program, words, processes and environment, and its pane's tags.
    const CLI: &str = r##"#!/bin/sh
case "$0 $1" in *"/opencode --version") exit;; esac
printf '%s\n' "$0" "$@" >"$OUT/argv"; echo "$$ $PPID" >"$OUT/pids"; env >"$OUT/env"
[ -z "$TMUX_PANE" ] || tmux display-message -p -t "$TMUX_PANE" "$TAGS" >"$OUT/during"
exit 7
"##;
    /// A stand-in waiter: keeps the plan and what it was asked, and starts nothing.
    const WAITER: &str = r##"#!/bin/sh
[ "$1" != --hold-version ] || { echo 1; exit; }
echo "$$ $1" >"$OUT/waiter"; cat <&"$2" >"$OUT/plan"; exit 7
"##;

    /// Each row runs `--launch-agent` in a process of its own, in a pane or without a terminal.
    #[test]
    fn a_launch_keeps_to_its_own_pane_and_runs_the_right_program() {
        if let Some(words) = env("ENTRY_ARGS") {
            let words: Vec<String> = words.split('|').map(str::to_owned).collect();
            std::process::exit(main(&words));
        }
        let held = tempfile::tempdir().unwrap();
        let dir = held.path().canonicalize().unwrap();
        std::fs::set_permissions(&dir, PermissionsExt::from_mode(0o700)).unwrap();
        let at = |path: &str| dir.join(path).display().to_string();
        let put = |path: &str, text: &str| {
            let file = dir.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
        };
        let read = |path: &str| std::fs::read_to_string(dir.join(path)).unwrap_or_default();
        let compat = "cli/compat/codex-cloud/bin/codex.js";
        for path in [
            "cli/npm/bin/opencode",
            "cli/npm/bin/codex",
            "cli/native/agy",
        ] {
            put(path, CLI);
        }
        put("bin/mios-gen", "#!/bin/sh\necho \"$*\" >>\"$OUT/gen\"\n");
        put(
            "bin/mios-ai-config",
            "#!/bin/sh\ncase $3 in --probe-inference) echo >\"$OUT/probed\";; *) cat; \
             [ -z \"$TMUX_PANE\" ] || tmux display-message -p -t \"$TMUX_PANE\" \"$TAGS\" >\"$OUT/projected\";; esac\n",
        );
        let own = "exec \"$ENTRY_EXE\" --exact front::entry::tests::a_launch_keeps_to_its_own_pane_and_runs_the_right_program --nocapture";
        put(
            "bin/mios",
            &format!("#!/bin/sh\nexport ENTRY_ARGS=\"--launch-agent|$2\"\n{own}\n"),
        );
        put("waiter", WAITER);
        put("old-waiter", "#!/bin/sh\necho '{\"ok\":false}'\nexit 2\n");
        put("brief.md", "BRIEF");
        for waiter in ["absent", "waiter", "old-waiter"] {
            let table = format!(
                "[agent_cli]\nlinux_prefix = \"{0}/cli\"\n[mcp.agents]\nbinary = \"{0}/{waiter}\"\n\
                 [terminal.desktop]\nnamespace = \"mios-test-not-this-socket\"\n\
                 [mcp.tmux.workspace.head]\nprompt_file = \"{0}/brief.md\"\n\
                 [mcp.tmux.workspace.head.prompt_args]\nagy = [\"{{prompt}}\"]\ncodex = [\"{{prompt}}\"]\n",
                dir.display()
            );
            put(&format!("{waiter}.toml"), &table);
        }
        let git = |words: &str| {
            let mut run = Command::new("git");
            run.arg("-C").arg(at("repo")).args(words.split(' '));
            assert!(run.status().unwrap().success(), "{words}");
        };
        std::fs::create_dir(at("repo")).unwrap();
        git("init -q");
        git(
            "-c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m x",
        );
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        // Started by this name, a launch runs the programs beside it.
        let exe = at("bin/mios-mcp-server");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &exe).unwrap();
        let tags = names::PANE_TAGS.map(|tag| format!("#{{{tag}}}")).join("|");
        let clean = |mut run: Command| {
            run.env_clear()
                .current_dir(at("repo"))
                .env("PATH", env("PATH").unwrap())
                .env("HOME", &dir)
                .env("ENTRY_EXE", &exe)
                .env("TAGS", &tags)
                .env("MIOS_VENDOR_TOML", vendor)
                .env("MIOS_USER_TOML", at("none"));
            run
        };
        let socket = at("tmux.sock");
        let mut server = clean(Command::new("tmux"));
        let start = "-f /dev/null new-session -d -x 80 -y 24";
        server
            .args(["-S", &socket])
            .args(start.split(' '))
            .arg("sleep 600");
        assert!(server.status().unwrap().success());
        let ask = |words: &[&str]| tmux(&socket, words).unwrap();
        let shown = |pane: &str| ask(&["display-message", "-p", "-t", pane, &tags]);

        // The shell wrapper of a nested workflow, as the bridge builds it.
        let cli = obj! { "tools" => crate::arr![obj! { "name" => "opencode", "kind" => "npm" }] };
        let wrapper = |task_id: Option<&str>| {
            let mut args = obj! { "agent" => "opencode", "task" => "work" };
            if let Some(id) = task_id {
                args.put("task_id", id);
            }
            let plan = nested::plan(&args, &cli).unwrap();
            plan.command(1, "mios agent", None)
        };
        let (plain, tasked) = (wrapper(None), wrapper(Some("task-1")));
        let launch = format!("ENTRY_ARGS='--launch-agent|opencode' {own}");
        let as_head = format!("MIOS_AGENT_ROLE=head {launch}");
        // Behind `--` a word is an operand, so this launch asks for no help.
        let operand = launch.replacen("opencode", "opencode|--|--help", 1);
        let (id, other) = ("a".repeat(64), "b".repeat(64));
        let foreign = format!("MIOS_WORKER_LAUNCH_ID={other} {launch}");
        let headless = launch.replacen("opencode", "opencode|run|x", 1);
        let as_worker = format!("MIOS_AGENT_ROLE=worker {headless}");
        // case, command, waiter, tags before, marked with the launch id or as the head's pane, tags during the launch, tags after
        for row in "\
            nested-head-pane launch absent claude|head|running no claude|head|running claude|head|running
            nested-inherited-head-role head absent claude|head|running no claude|head|running claude|head|running
            nested-worker-pane launch absent codex|worker|waiting no codex|worker|waiting codex|worker|waiting
            nested-designated-worker launch absent codex|worker|running yes codex|worker|running codex|worker|running
            nested-foreign-launch-id foreign absent codex|worker|running yes codex|worker|running codex|worker|running
            own-agent launch absent || no opencode|| ||
            own-foreign-launch-id foreign absent || no opencode|| ||
            own-agent-operand operand absent || no opencode|| ||
            own-head head absent || no opencode|head| ||
            head-pane-relaunched launch absent || head opencode|head| ||
            head-pane-nested launch absent claude|head|running head claude|head|running claude|head|running
            head-pane-worker worker absent || head opencode|| ||
            head-pane-headless headless absent || head opencode|| ||
            other-heads-pane launch absent || other opencode|| ||
            own-agent-state-set launch absent ||running no opencode||running ||
            own-agent-old-waiter launch old-waiter || no opencode|| ||
            own-agent-waiter launch waiter || no opencode|| opencode||
            wrapper plain absent || no opencode|worker|running ||
            wrapper-with-a-task tasked absent || no opencode|worker|running ||waiting"
            .lines()
        {
            let row: Vec<&str> = row.split_whitespace().collect();
            let [case, command, waiter, before, marked, during, after] = row[..] else {
                panic!("{row:?}")
            };
            let command = match command {
                "head" => &as_head,
                "foreign" => &foreign,
                "operand" => &operand,
                "headless" => &headless,
                "worker" => &as_worker,
                "plain" => &plain,
                "tasked" => &tasked,
                _ => &launch,
            };
            let out = format!("out/{case}");
            std::fs::create_dir_all(dir.join(&out)).unwrap();
            let host = format!("MIOS_HOST_TOML={}", at(&format!("{waiter}.toml")));
            let record = format!("OUT={}", at(&out));
            // The gate holds the command until its pane is tagged; tmux gives a pane its client's PATH.
            let script = format!(
                "PATH=\"$HOME/bin:$PATH\"; tmux wait-for go; sh -c {} 2>\"$OUT/err\"; echo $? >\"$OUT/code\"; tmux wait-for -S done; sleep 600",
                sh_quote(&format!("echo $$ >\"$OUT/launcher\"; {command}"))
            );
            let pane = ask(&[
                "new-window",
                "-d",
                "-P",
                "-F",
                "#{pane_id}",
                "-c",
                &at("repo"),
                "-e",
                &host,
                "-e",
                &record,
                &script,
            ]);
            let mark = |tag: &str, value: &str| {
                if !value.is_empty() {
                    ask(&["set-option", "-p", "-t", &pane, tag, value]);
                }
            };
            for (tag, value) in names::PANE_TAGS.iter().zip(before.split('|')) {
                mark(tag, value);
            }
            match marked {
                "yes" => mark("@mios-worker-launch-id", &id),
                "head" => mark("@mios-workspace-head", &pane),
                "other" => mark("@mios-workspace-head", "%999"),
                _ => {}
            }
            ask(&["wait-for", "-S", "go"]);
            let mut wait = Command::new("tmux");
            wait.args(["-S", &socket, "wait-for", "done"]);
            capture(wait, None, Duration::from_secs(60)).unwrap();
            let refused = case.contains("foreign");
            let code = if refused { "1\n" } else { "7\n" };
            let seen = |file: &str| read(&format!("{out}/{file}"));
            assert_eq!(
                seen("code"),
                code,
                "{case}: {}",
                seen("err")
            );
            if refused {
                let why = "mios-mcp-server: worker_binding_changed\n";
                assert_eq!(seen("err"), why, "{case}");
            }
            assert_eq!(shown(&pane), after, "{case}");
            let ran = !refused && waiter != "waiter";
            assert_eq!(!seen("argv").is_empty(), ran, "{case}");
            // The pane names its agent before the clients get their settings, also for a launch that is then refused.
            let agent = |tags: &str| tags.split('|').next().map(str::to_owned);
            assert_eq!(agent(&seen("projected")), agent(during), "{case}");
            assert_eq!(seen("during").trim_end(), if ran { during } else { "" }, "{case}");
            assert!(!seen("env").contains(desk::AGENT_LAUNCH_PANE_ENV), "{case}");
            if waiter == "old-waiter" {
                assert!(seen("pids").ends_with(&format!(" {}", seen("launcher"))));
            }
            if waiter == "waiter" {
                // It takes over the launcher's process and clears the tags after the CLI.
                let launcher = seen("launcher");
                assert_eq!(seen("waiter"), format!("{} --hold\n", launcher.trim_end()));
                let plan = strict_json(&seen("plan")).unwrap();
                assert_eq!(plan.list("argv"), [at("cli/npm/bin/opencode").to_json()]);
                // The real waiter runs what this plan names.
                let mut plan: serde_json::Value = serde_json::from_str(&seen("plan")).unwrap();
                plan["argv"] = serde_json::json!(["/bin/sh", "-c", "exit 7"]);
                assert_eq!(crate::hold::hold(&plan), Ok(7));
                assert_eq!(shown(&pane), "||");
            }
        }
        ask(&["kill-server"]);

        let endpoint = "http://127.0.0.1:8700/v1";
        let theirs = "https://operator.example/v1";
        // agent, configured provider, words, program, its words, whether MiOS answers for it
        for (row, line) in "\
            codex-cloud - - cli/npm/bin/codex cloud no
            codex-cloud - |cloud|exec|--env|environment cli/npm/bin/codex cloud|exec|--env|environment no
            codex-cloud - |--help cli/npm/bin/codex cloud|--help no
            codex-cloud - |--version cli/npm/bin/codex --version no
            codex openai - cli/npm/bin/codex BRIEF no
            codex - |-m|mios-ai cli/npm/bin/codex -c|model_provider=\"mios\"|-m|mios-ai|BRIEF yes
            agy - - - - no
            agy - |-p|go cli/native/agy -p|go no
            codex-cloud - - COMPAT cloud no
            codex - - cli/npm/bin/codex BRIEF no"
            .lines()
            .enumerate()
        {
            let line = line.replace("COMPAT", compat);
            let cells = line
                .split_whitespace()
                .map(|cell| if cell == "-" { "" } else { cell });
            let cells: Vec<&str> = cells.collect();
            let [name, provider, words, program, ran, local] = cells[..] else {
                panic!("{line}")
            };
            let local = local == "yes";
            // The pinned build is installed from this row on.
            if program == compat {
                put(compat, CLI);
            }
            let out = format!("out/{row}");
            std::fs::create_dir_all(dir.join(&out)).unwrap();
            if !provider.is_empty() {
                let set = format!("model_provider = \"{provider}\"\n");
                put(&format!("{out}/config.toml"), &set);
            }
            let mut shell = clean(Command::new("sh"));
            shell
                .args(["-c", own])
                .stderr(std::process::Stdio::piped())
                .env("ENTRY_ARGS", format!("--launch-agent|{name}{words}"))
                .env("OUT", at(&out))
                .env("CODEX_HOME", at(&out))
                .env("MIOS_HOST_TOML", at("absent.toml"))
                .env("MIOS_AI_ENDPOINT", endpoint)
                .env("OPENAI_BASE_URL", endpoint)
                .env("OPENAI_API_BASE", theirs)
                .env("MIOS_AGENT_ROLE", "head");
            let child = shell.stdin(std::process::Stdio::null()).spawn().unwrap();
            let pid = child.id();
            let done = child.wait_with_output().unwrap();
            let case = format!("{name} {provider} {words}");
            let seen = |file: &str| read(&format!("{out}/{file}"));
            if program.is_empty() {
                // Its brief is only ever pasted into the pane that is the head's.
                let why = "mios-mcp-server: AGY Head needs the active managed selector pane\n";
                assert_eq!((text(&done.stderr).as_str(), seen("argv")), (why, String::new()));
                continue;
            }
            assert_eq!(done.status.code(), Some(7), "{case}: {}", text(&done.stderr));
            let mut want = vec![at(program)];
            if name == "codex" {
                for tool in ledger::WORKSPACE_AUTO_TOOLS {
                    want.push("-c".into());
                    want.push(format!(
                        "mcp_servers.mios-control.tools.{tool}.approval_mode=\"approve\""
                    ));
                }
            }
            want.extend(ran.split('|').map(str::to_owned));
            let argv = seen("argv");
            assert_eq!(argv.lines().collect::<Vec<_>>(), want, "{case}");
            // Nothing stays behind to wait on the CLI.
            assert!(seen("pids").starts_with(&format!("{pid} ")), "{case}");
            assert_eq!(dir.join(&out).join("probed").exists(), local, "{case}");
            let projection = format!(
                "render-agent-interaction --root / --home {} --runtime\n",
                dir.display()
            );
            // Asking for help or the version writes nothing.
            let runs = if words.starts_with("|--") { 0 } else { 2 };
            assert_eq!(seen("gen"), projection.repeat(runs), "{case}");
            let vars = seen("env");
            let var = |name: &str| {
                let mut found = vars
                    .lines()
                    .filter_map(|line| line.strip_prefix(name)?.strip_prefix('='));
                found.next()
            };
            assert_eq!(var("OPENAI_BASE_URL"), local.then_some(endpoint), "{case}");
            assert_eq!(var("OPENAI_API_BASE"), Some(theirs), "{case}");
        }

        std::fs::create_dir(at("out/update")).unwrap();
        let mut shell = clean(Command::new("sh"));
        shell
            .args(["-c", own])
            .env("ENTRY_ARGS", "--agent-cli|--update|--dry-run")
            .env("OUT", at("out/update"))
            .env("MIOS_HOST_TOML", at("absent.toml"));
        assert!(shell.status().unwrap().success());
        let update = "ide-agents update --root / --runtime --dry-run\n";
        assert_eq!(read("out/update/gen"), update);
    }
}
