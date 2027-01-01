// AI-hint: The `mios agents` command: installed clients, observation streams and snapshots, agent cards, and the monitor launch.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::{
    boot, catalog, clients, common::*, federation, install, names, observe, relay, release,
};
use crate::{arr, obj};
use mios_resolver::layers;
use mios_runtime::support::{self, Json};
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    low_level,
};
use std::{
    fs,
    io::{self, ErrorKind, IsTerminal, Read, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::UnixStream,
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

/// The program a cloud row launches, or the client it is named after.
fn cloud_program(row: &Json) -> Option<PathBuf> {
    let launcher = row.s("launch_template").split_whitespace().next();
    launcher
        .and_then(which)
        .or_else(|| which(&row.s("name").replace("-cloud", "")))
}

/// One nonsecret configuration for Monitor, its client chooser and its observer.
pub fn monitor_ui_request() -> Res<Json> {
    let data = config()?;
    let cli = need(&data, "agent_cli")?;
    let prefix = Path::new(need(cli, "linux_prefix")?.as_str().unwrap_or_default());
    let installed = |row: &Json| match row.s("kind") {
        "cloud" => cloud_program(row)
            .or_else(|| which(row.s("name")))
            .is_some(),
        "native" => install::resolve_native_agent_executable(cli, row).is_ok(),
        "npm" => executable(&prefix.join("npm/bin").join(row.s("name"))),
        _ => executable(&prefix.join("bin").join(row.s("name"))),
    };
    let agents: Vec<Json> = cli
        .list("tools")
        .iter()
        .map(|row| row.clone().with(&obj! { "installed" => installed(row) }))
        .collect();
    let (python, server) = server_command();
    let workspace = need(&data, "mcp.tmux.workspace")?.clone();
    let layout = data.at("terminal.desktop.layout.workspace");
    let workspace = layout.map_or(workspace.clone(), |layout| workspace.with(layout));
    Ok(obj! {
        "workspace" => workspace,
        "colors" => colors()?,
        "observation_request" => relay::agent_observation_request()?,
        "state" => relay::agent_relay_directory()?.to_string_lossy().as_ref(),
        "observation_command" => arr![python, server, "--agent-cli", "--observe-stream"],
        "agents" => agents,
    })
}

/// `subprocess.run(cmd, input=…).returncode`
fn call(cmd: &mut Command, input: Option<&str>) -> Res<i32> {
    if input.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", cmd.get_program().to_string_lossy()))?;
    if let (Some(text), Some(mut pipe)) = (input, child.stdin.take()) {
        // A child that exits early reports through its status, not through this pipe.
        let _ = pipe.write_all(text.as_bytes());
    }
    let status = child.wait()?;
    Ok(status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0)))
}

/// TAGGED is the tmux context whose pane tags are cleared once the CLI exits.
pub fn run_agent_cli(argv: Vec<String>, tagged: Option<&Json>) -> Res<i32> {
    let Some(ui) = tagged else {
        return boot::replace_process(&argv);
    };
    let after = names::PANE_TAGS.map(|tag| {
        let (socket, pane) = (ui.s("socket"), ui.s("pane"));
        arr!["tmux", "-S", socket, "set-option", "-pqu", "-t", pane, tag]
    });
    boot::hold(&obj! { "argv" => argv, "after" => after })?;
    let (program, rest) = argv.split_first().ok_or("empty command")?;
    call(Command::new(program).args(rest), None)
}

pub fn run_monitor_ui(mode: &str, chooser_only: bool, on_success: Option<&[&str]>) -> Res<i32> {
    let request = monitor_ui_request()?;
    let python = request
        .get("workspace")
        .map_or("", |table| table.s("tui_python"));
    if which(python).is_none() {
        return fail("[mcp.tmux.workspace].tui_python is unavailable");
    }
    let mut command = vec![
        python,
        "/usr/libexec/mios/mios-mon.py",
        "--ui-mode",
        mode,
        "--ui-request-stdin",
    ];
    if chooser_only {
        command.push("--client-chooser");
    }
    let input = request.dumps(false, true);
    boot::hold(&obj! { "argv" => command, "input" => input, "on_success" => on_success })?;
    call(Command::new(python).args(&command[1..]), Some(&input))
}

fn openssl(args: &[&str], files: &[&Path]) -> Res<support::Finished> {
    let mut cmd = Command::new("openssl");
    cmd.args(args).stdin(Stdio::null());
    // Each file follows the option it belongs to, given in FILES order as `-option FILE`.
    for (option, file) in ["-in", "-inkey", "-sigfile"].iter().zip(files) {
        cmd.arg(option).arg(file);
    }
    capture(cmd, None, Duration::from_secs(10))
}

/// The Ed25519 public key (DER) of a file whose first PEM block is a LABEL, or None for any other content.
fn public_der(path: &Path, label: &str, form: &str) -> Res<Option<Vec<u8>>> {
    const ED25519: [u8; 12] = [48, 42, 48, 5, 6, 3, 43, 101, 112, 3, 33, 0];
    // openssl would also take DER, or skip to a later block of the kind it wants.
    let held = fs::read(path)?;
    let first = text(&held);
    let first = first.split_once("-----BEGIN ").map_or("", |(_, rest)| rest);
    if !first
        .strip_prefix(label)
        .is_some_and(|rest| rest.starts_with("-----"))
    {
        return Ok(None);
    }
    // An encrypted key fails on the empty passphrase instead of asking for one.
    let options = ["pkey", "-passin", "pass:", "-outform", "DER", form];
    let done = openssl(&options, &[path])?;
    let valid = done.code == 0 && done.stdout.len() == 44 && done.stdout.starts_with(&ED25519);
    Ok(valid.then_some(done.stdout))
}

/// RFC 7515 BASE64URL without padding.
fn b64url(bytes: &[u8]) -> String {
    const SET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for part in bytes.chunks(3) {
        let bits = (0..3).fold(0, |n, i| {
            n << 8 | usize::from(part.get(i).copied().unwrap_or(0))
        });
        for i in 0..=part.len() {
            out.push(char::from(SET[bits >> (18 - 6 * i) & 63]));
        }
    }
    out
}

/// Sign CARD with AGENT's provisioned passport: a detached JWS over the sorted compact JSON.
/// Only a signature that verifies under the provisioned public key is returned.
fn card_signature(card: &Json, agent: &str, passport: &Json) -> Res<Json> {
    if !matches(r"[a-zA-Z0-9][a-zA-Z0-9_.:-]*", agent) || agent.contains("..") {
        return fail("Invalid relay agent identifier");
    }
    if !need(passport, "enable")?.truthy() {
        return fail("AgentCard signing requires an enabled passport");
    }
    let root = need(passport, "key_dir")?.as_str().unwrap_or_default();
    let directory = Path::new(root).join(agent);
    let (private, public) = (directory.join("private.key"), directory.join("public.key"));
    let plain = |path: &Path| {
        fs::symlink_metadata(path)
            .ok()
            .filter(|info| info.is_file())
    };
    if plain(&private).is_none_or(|info| info.mode() & 0o777 != 0o600) {
        return fail("AgentCard signing requires a provisioned 0600 passport key");
    }
    let Some(own) = public_der(&private, "PRIVATE KEY", "-pubout")? else {
        return fail("AgentCard passport key must be Ed25519");
    };
    let kid = fs::read_to_string(directory.join("kid"))?;
    if kid.trim().is_empty() {
        return fail("AgentCard passport key identifier is missing");
    }
    if plain(&public).is_none() {
        return fail("AgentCard trust requires the provisioned passport public key");
    }
    let Some(trusted) = public_der(&public, "PUBLIC KEY", "-pubin")? else {
        return fail("AgentCard provisioned passport public key must be Ed25519");
    };
    if trusted != own {
        return fail("AgentCard passport key does not match its provisioned public key");
    }
    let encoded = |value: &Json| b64url(value.compact(true, false).as_bytes());
    let protected = encoded(&obj! { "alg" => "EdDSA", "kid" => kid.trim() });
    let mut input = tempfile::NamedTempFile::new()?;
    write!(input, "{protected}.{}", encoded(card))?;
    let signed = openssl(&["pkeyutl", "-sign", "-rawin"], &[input.path(), &private])?;
    if signed.code != 0 || signed.stdout.len() != 64 {
        return fail("AgentCard passport signing failed");
    }
    let mut signature = tempfile::NamedTempFile::new()?;
    signature.write_all(&signed.stdout)?;
    // The key files are read again here, so a rotation in between is caught.
    let verify = ["pkeyutl", "-verify", "-pubin", "-rawin"];
    if openssl(&verify, &[input.path(), &public, signature.path()])?.code != 0 {
        return fail("AgentCard does not verify against the provisioned passport public key");
    }
    Ok(obj! { "protected" => protected, "signature" => b64url(&signed.stdout) })
}

/// The unsigned card of a relay registration.
fn card_body(row: &Json, base: &str, version: Json, protocol: Json) -> Json {
    let (id, kind) = (row.s("agent_id"), row.s("kind"));
    let label = Some(row.s("label")).filter(|v| !v.is_empty()).unwrap_or(id);
    let inputs = arr!["text/plain", "application/json"];
    obj! {
        "name" => label,
        "description" => format!("MiOS relay participant {id}"),
        "version" => version,
        "supportedInterfaces" => arr![obj! {
            "url" => format!("{base}/a2a"), "protocolBinding" => "JSONRPC", "protocolVersion" => protocol,
        }],
        "capabilities" => obj! { "streaming" => true, "pushNotifications" => false },
        "defaultInputModes" => inputs,
        "defaultOutputModes" => arr!["text/plain"],
        "skills" => arr![obj! {
            "id" => id, "name" => label, "description" => format!("Registered {kind} participant"),
            "tags" => arr![kind], "inputModes" => inputs, "outputModes" => arr!["text/plain"],
        }],
        "securitySchemes" => obj! {
            "bearer" => obj! { "httpAuthSecurityScheme" => obj! { "scheme" => "bearer" } },
        },
        "securityRequirements" => arr![obj! { "schemes" => obj! { "bearer" => obj! { "list" => arr![] } } }],
    }
}

/// Only what registered with the relay has a card, not every client in the catalogue.
fn registration<'a>(listed: &'a Json, agent: &str) -> Res<&'a Json> {
    let mut rows = listed.list("agents").iter();
    rows.find(|row| row.s("agent_id") == agent)
        .ok_or_else(|| Fail::Other(format!("Unknown agent: {agent}")))
}

fn agent_card(agent: &str) -> Res<Json> {
    let listed = relay::agent_relay_call("mios_agent_list", &obj! {})?;
    let row = registration(&listed, agent)?;
    let merged = merged()?;
    let setting = |name: &str| {
        support::at(&merged, name)
            .map(from_toml)
            .ok_or_else(|| Fail::Other(format!("[{name}] is missing from mios.toml")))
    };
    let mut card = card_body(
        row,
        &catalog::agent_pipe_url()?,
        setting("meta.mios_version")?,
        setting("a2a.protocol_version")?,
    );
    let signature = card_signature(&card, agent, &setting("passport")?)?;
    card.put("signatures", arr![signature]);
    Ok(card)
}

/// [portal.status].snapshot_dir as vendor and host set it: a person's own tier never moves it,
/// because the Portal reads it the same way.
fn snapshot_directory() -> Res<PathBuf> {
    let paths = layers::resolve_layer_paths_below_user(None);
    let (merged, _) = layers::merge_readable_layer_files(&paths).map_err(|e| e.to_string())?;
    let set = support::at(&merged, "portal.status.snapshot_dir").and_then(toml::Value::as_str);
    match set.map(Path::new) {
        Some(path) if path.is_absolute() => Ok(path.into()),
        _ => fail("[portal.status].snapshot_dir must be absolute"),
    }
}

/// The fields the Portal status view reads. Every mios-ai member can read a published snapshot, so
/// nothing else leaves the owner: no state paths, pids, expiries, commands, sockets, messages or evidence.
const PUBLISHED: [(&str, &str); 3] = [
    (
        "agents",
        "agent_id kind label online stale pending parent_agent_id node session_name source",
    ),
    (
        "subagents",
        "agent_id pane parent_pane agent_kind role session_name source",
    ),
    ("sources", "kind source state"),
];

fn publishable(frame: &Json) -> Json {
    let mut out = obj! { "schema" => frame.get("schema"), "ts" => frame.get("ts") };
    for (key, fields) in PUBLISHED {
        let mut rows = Vec::new();
        for row in frame
            .list(key)
            .iter()
            .filter(|r| matches!(r, Json::Dict(_)))
        {
            let mut kept = obj! {};
            for (name, value) in fields.split(' ').filter_map(|f| Some((f, row.get(f)?))) {
                // A source is a member id; this caller's own relay is a path and stays here.
                let member = value.as_str().and_then(|v| v.split('/').next());
                let member = member.filter(|v| !v.is_empty()).unwrap_or("local");
                match name {
                    "source" => kept.put(name, member),
                    _ => kept.put(name, value),
                }
            }
            rows.push(kept);
        }
        out.put(key, rows);
    }
    out
}

/// Another account's entry, or a directory, stands at PATH.
fn squatted(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|info| info.uid() != uid() || info.is_dir())
}

/// This account's agents-<uid>-<hex>.json files, newest first.
fn own_suffixed(directory: &Path) -> Vec<PathBuf> {
    let prefix = format!("agents-{}-", uid());
    let mut owned: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let info = entry.metadata().ok()?;
            let ours = name.starts_with(&prefix)
                && matches(r"agents-[0-9]{1,10}-[0-9a-f]{16,64}\.json", &name)
                && info.is_file()
                && info.uid() == uid();
            ours.then(|| (info.mtime(), info.mtime_nsec(), name))
        })
        .collect();
    owned.sort_unstable_by(|a, b| b.cmp(a));
    owned
        .into_iter()
        .map(|(_, _, name)| directory.join(name))
        .collect()
}

fn is_errno(error: &io::Error, codes: &[i32]) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| codes.contains(&code))
}

/// Publish under an own suffixed name, or a fresh one nobody can predict and squat.
fn publish_suffixed(temporary: &Path, directory: &Path) -> io::Result<PathBuf> {
    for existing in own_suffixed(directory) {
        match fs::rename(temporary, &existing) {
            Ok(()) => return Ok(existing),
            Err(e) if is_errno(&e, &[libc::EPERM, libc::EACCES, libc::EISDIR, libc::ENOENT]) => {}
            Err(e) => return Err(e),
        }
    }
    let no_links = [libc::EPERM, libc::EXDEV, libc::ENOSYS, libc::EOPNOTSUPP];
    for _ in 0..8 {
        let token = token_hex(16).map_err(|e| io::Error::other(e.to_string()))?;
        let candidate = directory.join(format!("agents-{}-{token}.json", uid()));
        match fs::hard_link(temporary, &candidate) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) if is_errno(&e, &no_links) => fs::rename(temporary, &candidate)?,
            linked => linked?,
        }
        return Ok(candidate);
    }
    Err(io::Error::other(
        "could not allocate unique snapshot filename",
    ))
}

/// Write the publishable part of FRAME to DIRECTORY/agents-<uid>.json: a random temporary file there,
/// fsync, rename, mode 0640 whatever the umask. When another account squats that name, an
/// unpredictable per-account name is used instead. A failed write leaves no file.
fn publish_frame(frame: &Json, directory: &Path) -> io::Result<PathBuf> {
    let mut file = tempfile::Builder::new()
        .prefix(&format!(".agents-{}.", uid()))
        .suffix(".tmp")
        .tempfile_in(directory)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o640))?;
    file.write_all(publishable(frame).dumps(false, true).as_bytes())?;
    file.as_file().sync_all()?;
    // Dropping this removes the name when it is still there: after a failure, or once linked.
    let temporary = file.into_temp_path();
    let legacy = directory.join(format!("agents-{}.json", uid()));
    let renamed = match squatted(&legacy) {
        true => None,
        false => match fs::rename(&temporary, &legacy) {
            Ok(()) => Some(legacy),
            Err(e)
                if is_errno(&e, &[libc::EPERM, libc::EISDIR])
                    || is_errno(&e, &[libc::EACCES]) && squatted(&legacy) =>
            {
                None
            }
            Err(e) => return Err(e),
        },
    };
    let target = match renamed {
        Some(target) => target,
        None => publish_suffixed(&temporary, directory)?,
    };
    for old in own_suffixed(directory).iter().filter(|p| **p != target) {
        let _ = fs::remove_file(old);
    }
    Ok(target)
}

/// The reason alone, as strerror gives it.
fn reason(error: &io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error").next().unwrap_or(&text).into()
}
fn publish_failure(directory: &Path, reason: &str) {
    let directory = directory.display();
    // A closed stderr must not end the stream.
    let _ = writeln!(
        io::stderr(),
        "mios agents: cannot publish the observation frame to {directory}: {reason}"
    );
}

fn say(text: &str) -> Res<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{text}")?;
    Ok(out.flush()?)
}

fn inventory(
    federation: Option<Arc<federation::Federation>>,
) -> Res<(Arc<observe::ObservationCache>, u64)> {
    let data = config()?;
    let whole = |name: &str| match need(&data, name)? {
        Json::Int(value) if *value >= 0 => Ok(*value as u64),
        _ => fail(format!("[{name}] must be a whole number")),
    };
    let refresh = whole("mcp.agents.observation.refresh_s")?;
    let bytes = whole("mcp.agents.max_state_bytes")? as usize;
    Ok((
        observe::ObservationCache::new(federation, refresh, bytes),
        refresh,
    ))
}
fn local_observation() -> Res<Json> {
    relay::agent_relay_call("mios_agent_observe", &obj! { "scope" => "local" })
}
fn workspace_frame(frame: Json) -> Res<Json> {
    let state = relay::agent_relay_directory()?;
    Ok(observe::workspace_inventory(frame, &state, None))
}

fn observe_once(publish: bool) -> Res<i32> {
    let local = local_observation()?;
    let merged = match federation::open(false) {
        None => local,
        Some(federation) => {
            let merged = inventory(Some(federation.clone())).map(|(cache, _)| {
                cache.refresh();
                cache.snapshot(&local)
            });
            federation.close();
            merged?
        }
    };
    let frame = workspace_frame(merged)?;
    if !publish {
        say(&frame.dumps(false, true))?;
        return Ok(0);
    }
    let directory = snapshot_directory()?;
    match publish_frame(&frame, &directory) {
        Ok(path) => {
            let row = obj! { "published" => path.to_string_lossy().as_ref() };
            say(&row.dumps(false, true)).map(|()| 0)
        }
        Err(error) => {
            publish_failure(&directory, &reason(&error));
            Ok(1)
        }
    }
}

/// Wait for a signal byte or the read timeout; whether a signal came. Stopping and continuing this process, or
/// suspending the machine, interrupts a timed read, and must not end the stream.
fn stopped(stop: &mut UnixStream) -> bool {
    loop {
        match stop.read(&mut [0]) {
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return !matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
            Ok(_) => return true,
        }
    }
}

/// Print or publish one frame per refresh until SIGTERM, then release the federated members.
fn observe_stream(publish: bool) -> Res<i32> {
    let federation = federation::open(false);
    let (cache, refresh) = inventory(federation.clone())?;
    // A signal writes a byte here, so waiting for the next frame is one bounded read.
    let (mut stop, wake) = UnixStream::pair()?;
    stop.set_read_timeout(Some(
        Duration::from_secs(refresh).max(Duration::from_millis(1)),
    ))?;
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGINT, interrupted.clone())?;
    low_level::pipe::register(SIGINT, wake.try_clone()?)?;
    low_level::pipe::register(SIGTERM, wake)?;
    let directory = publish.then(snapshot_directory).transpose()?;
    cache.start_background();
    let mut reported = None;
    let mut run = || -> Res<()> {
        loop {
            let frame = workspace_frame(cache.snapshot(&local_observation()?))?;
            match &directory {
                None => say(&frame.dumps(false, true))?,
                // A missing directory is named once and tried again with every frame.
                Some(directory) => {
                    let failure = publish_frame(&frame, directory).err().map(|e| reason(&e));
                    if let Some(text) = failure.as_ref().filter(|_| failure != reported) {
                        publish_failure(directory, text);
                    }
                    reported = failure;
                }
            }
            if stopped(&mut stop) {
                return Ok(());
            }
        }
    };
    let ended = run();
    cache.close();
    if let Some(federation) = federation {
        federation.close();
    }
    if interrupted.load(Ordering::Relaxed) {
        low_level::emulate_default_handler(SIGINT)?;
    }
    ended.map(|()| 0)
}

fn list_clients(cfg: &Json) -> Res<i32> {
    let mut complete = true;
    let mut rows = Vec::new();
    for row in cfg.list("tools") {
        let native = Path::new("/usr/bin").join(row.s("name"));
        let program = Some(native)
            .filter(|path| executable(path))
            .or_else(|| which(row.s("name")))
            .or_else(|| (row.s("kind") == "cloud").then(|| cloud_program(row))?);
        complete &= program.is_some();
        rows.push(row.clone().with(&obj! {
            "executable" => program.as_ref().map(|path| path.to_string_lossy().into_owned()),
            "installed" => program.is_some(),
        }));
    }
    say(&obj! { "agents" => rows }.pretty(2, false, true))?;
    Ok(i32::from(!complete))
}

pub fn agent_cli_main(args: &[String]) -> Res<i32> {
    let cfg = agent_cli_config()?;
    let publish = args.iter().any(|arg| arg == "--publish");
    let args: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|arg| *arg != "--publish")
        .collect();
    if publish && !matches!(args[..], ["--observe"] | ["--observe-stream"]) {
        return fail("--publish is valid only with --observe or --observe-stream");
    }
    match args[..] {
        [] => list_clients(&cfg),
        ["--observe-stream"] => observe_stream(publish),
        ["--watch"] if io::stdout().is_terminal() => run_monitor_ui("agents", false, None),
        ["--observe"] | ["--watch"] => observe_once(publish),
        ["--update", ref flags @ ..] => {
            if flags.iter().any(|f| !["--yes", "--dry-run"].contains(f)) {
                return fail("Usage: mios agents --update [--yes] [--dry-run]");
            }
            let fixed = ["ide-agents", "update", "--root", "/", "--runtime"];
            let mut updater = Command::new(native_helper("/usr/libexec/mios/mios-gen"));
            call(updater.args(fixed).args(flags), None)
        }
        ["--install"] => install::install_agent_clis().map(|()| 0),
        ["--ensure-native-releases"] => release::ensure_releases(&cfg).map(|()| 0),
        ["--project-wrappers"] => clients::project_agent_wrappers(Some(&cfg)).map(|()| 0),
        ["--card", agent] => say(&agent_card(agent)?.pretty(2, false, true)).map(|()| 0),
        _ => fail(
            "Usage: mios agents [--install | --update [--yes] [--dry-run] | --observe [--publish] \
             | --observe-stream [--publish] | --watch | --card <id>]",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
    /// A provisioned key directory for the seed 00 01 … 1f, as the passport tool writes it.
    fn provision(root: &Path, agent: &str, first: u8) -> PathBuf {
        let directory = root.join(agent);
        fs::create_dir_all(&directory).unwrap();
        let mut der = vec![48, 46, 2, 1, 0, 48, 5, 6, 3, 43, 101, 112, 4, 34, 4, 32];
        der.extend(first..first + 32);
        let raw = directory.join("der");
        fs::write(&raw, der).unwrap();
        let private = directory.join("private.key");
        for (option, input, output) in [
            ("-inform", &raw, &private),
            ("-pubout", &private, &directory.join("public.key")),
        ] {
            let mut cmd = Command::new("openssl");
            cmd.args(["pkey", option]);
            if option == "-inform" {
                cmd.arg("DER");
            }
            cmd.arg("-in").arg(input).arg("-out").arg(output);
            assert_eq!(call(&mut cmd, None), Ok(0));
        }
        fs::remove_file(raw).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(directory.join("kid"), "kid-1\n").unwrap();
        directory
    }

    #[test]
    fn cards_signatures_and_frames_are_the_ones_python_made() {
        let rows: [(&[u8], &str); 5] = [
            (b"", ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xfb, 0xff], "-_8"),
        ];
        for (raw, text) in rows {
            assert_eq!(b64url(raw), text, "{raw:?}");
        }

        let root = tempfile::tempdir().unwrap();
        let key = provision(root.path(), "proof-head", 0);
        let passport = obj! { "enable" => true, "key_dir" => root.path().to_str() };
        let row = obj! { "agent_id" => "proof-head", "kind" => "generic", "label" => "Pröof" };
        let mut card = card_body(
            &row,
            "http://localhost:32123",
            "v1".to_json(),
            "1.0".to_json(),
        );
        let signature = card_signature(&card, "proof-head", &passport).unwrap();
        card.put("signatures", arr![signature]);
        assert_eq!(
            card.dumps(false, true),
            r#"{"name": "Pr\u00f6of", "description": "MiOS relay participant proof-head", "version": "v1", "supportedInterfaces": [{"url": "http://localhost:32123/a2a", "protocolBinding": "JSONRPC", "protocolVersion": "1.0"}], "capabilities": {"streaming": true, "pushNotifications": false}, "defaultInputModes": ["text/plain", "application/json"], "defaultOutputModes": ["text/plain"], "skills": [{"id": "proof-head", "name": "Pr\u00f6of", "description": "Registered generic participant", "tags": ["generic"], "inputModes": ["text/plain", "application/json"], "outputModes": ["text/plain"]}], "securitySchemes": {"bearer": {"httpAuthSecurityScheme": {"scheme": "bearer"}}}, "securityRequirements": [{"schemes": {"bearer": {"list": []}}}], "signatures": [{"protected": "eyJhbGciOiJFZERTQSIsImtpZCI6ImtpZC0xIn0", "signature": "lqTNtfO75ugAcs6ecLbCD0xHTfOzmCAWcZxn0jnaGLfW6OZwYw7hxx1tWmNry04XgyW5AoZ_rkqCAqlytfugCg"}]}"#
        );

        let refused = |agent: &str, passport: &Json, expected: &str| {
            let refusal = card_signature(&card, agent, passport).unwrap_err();
            assert_eq!(refusal.to_string(), expected, "{agent:?}");
        };
        for agent in ["../proof-head", "a..b", ""] {
            refused(agent, &passport, "Invalid relay agent identifier");
        }
        let private = key.join("private.key");
        let provisioned = "AgentCard signing requires a provisioned 0600 passport key";
        fs::set_permissions(&private, fs::Permissions::from_mode(0o640)).unwrap();
        refused("proof-head", &passport, provisioned);
        fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
        let linked = root.path().join("linked");
        fs::create_dir(&linked).unwrap();
        symlink(&private, linked.join("private.key")).unwrap();
        refused("linked", &passport, provisioned);
        // The file must start with the public key: not junk, nor a key pair that openssl would read past.
        let read = |path: PathBuf| fs::read_to_string(path).unwrap();
        let other = provision(root.path(), "other", 1).join("public.key");
        let pair = provision(root.path(), "pair", 0);
        let pair = read(pair.join("private.key")) + &read(pair.join("public.key"));
        let mismatch = "AgentCard passport key does not match its provisioned public key";
        let not_public = "AgentCard provisioned passport public key must be Ed25519";
        for (held, expected) in [
            (read(other), mismatch),
            ("junk".into(), not_public),
            (pair, not_public),
        ] {
            fs::write(key.join("public.key"), held).unwrap();
            refused("proof-head", &passport, expected);
        }
        fs::remove_file(key.join("public.key")).unwrap();
        let no_trust = "AgentCard trust requires the provisioned passport public key";
        refused("proof-head", &passport, no_trust);
        fs::write(key.join("kid"), " \n").unwrap();
        let no_kid = "AgentCard passport key identifier is missing";
        refused("proof-head", &passport, no_kid);
        let disabled = passport.with(&obj! { "enable" => false });
        let not_enabled = "AgentCard signing requires an enabled passport";
        refused("proof-head", &disabled, not_enabled);

        let listed = obj! { "agents" => arr![row.clone()] };
        assert_eq!(registration(&listed, "proof-head").unwrap(), &row);
        for (listed, agent) in [
            (&listed, "catalogue-only"),
            (&listed, ""),
            (&obj! {}, "proof-head"),
        ] {
            let refusal = registration(listed, agent).unwrap_err().to_string();
            assert_eq!(refusal, format!("Unknown agent: {agent}"));
        }

        let frame = strict_json(
            r#"{"schema":"s","ts":1.5,"agents":[{"agent_id":"a","runtime_pid":3,"source":"/state/x","online":true},{"source":"blade/2/x","kind":null},"junk",{"source":null},{"source":""}],"subagents":null,"panes":[1],"sources":[{"state":"ready","kind":"relay","source":"peer"}]}"#,
        )
        .unwrap();
        let expected = r#"{"schema": "s", "ts": 1.5, "agents": [{"agent_id": "a", "online": true, "source": "local"}, {"kind": null, "source": "blade"}, {"source": "local"}, {"source": "local"}], "subagents": [], "sources": [{"kind": "relay", "source": "peer", "state": "ready"}]}"#;
        let root = tempfile::tempdir().unwrap();
        let directory = root.path();
        let plain = format!("agents-{}.json", uid());

        // A directory squats the plain name: one unpredictable name is taken, then kept.
        fs::create_dir(directory.join(&plain)).unwrap();
        let first = publish_frame(&frame, directory).unwrap();
        assert_eq!(publish_frame(&obj! {}, directory).unwrap(), first);
        assert_eq!(publish_frame(&frame, directory).unwrap(), first);
        assert_eq!(names(directory).len(), 2);
        assert_eq!(fs::read_to_string(&first).unwrap(), expected);
        assert_eq!(fs::metadata(&first).unwrap().mode() & 0o777, 0o640);

        // Once it is free, the plain name is used again and only our own old file goes.
        fs::remove_dir(directory.join(&plain)).unwrap();
        let foreign = format!("agents-{}-{}.json", u64::from(uid()) + 1, "a".repeat(32));
        fs::write(directory.join(&foreign), "").unwrap();
        assert_eq!(
            publish_frame(&frame, directory).unwrap(),
            directory.join(&plain)
        );
        let mut left = vec![plain, foreign];
        left.sort();
        assert_eq!(names(directory), left);

        // What a killed publisher left under this pid would stop a file named by the pid, not ours.
        let stale = format!(".agents-{}.{}.tmp", uid(), std::process::id());
        fs::write(directory.join(&stale), "partial").unwrap();
        let taken = fs::File::create_new(directory.join(&stale)).unwrap_err();
        assert_eq!(taken.kind(), ErrorKind::AlreadyExists);
        assert_eq!(
            publish_frame(&frame, directory).unwrap(),
            directory.join(&left[0])
        );
        assert_eq!(
            fs::read_to_string(directory.join(&left[0])).unwrap(),
            expected
        );
        left.push(stale);
        left.sort();
        assert_eq!(names(directory), left);

        let missing = publish_frame(&frame, &directory.join("absent")).unwrap_err();
        assert_eq!(reason(&missing), "No such file or directory");
        assert_eq!(
            reason(&io::Error::from_raw_os_error(libc::EACCES)),
            "Permission denied"
        );
    }

    #[test]
    fn waits_survive_a_signal_and_children_report_their_code() {
        let _quiet = signal_hook::flag::register(libc::SIGUSR2, Arc::default()).unwrap();
        let (mut stop, mut wake) = UnixStream::pair().unwrap();
        stop.set_read_timeout(Some(Duration::from_millis(400)))
            .unwrap();
        // SAFETY: pthread_self has no preconditions; the thread below outlives the signal sent to it.
        let waiter = unsafe { libc::pthread_self() } as usize;
        std::thread::scope(|scope| {
            scope.spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                // SAFETY: the scope's owner is WAITER and is still blocked in the wait.
                unsafe { libc::pthread_kill(waiter as libc::pthread_t, libc::SIGUSR2) }
            });
            assert!(!stopped(&mut stop));
        });
        wake.write_all(b"x").unwrap();
        assert!(stopped(&mut stop));

        let long = "x".repeat(1 << 20);
        for (script, input, code) in [
            ("read x; test \"$x\" = hi && exit 7", Some("hi\n"), 7),
            ("exit 3", Some(long.as_str()), 3),
            ("kill -9 $$", None, -9),
        ] {
            let done = call(Command::new("sh").args(["-c", script]), input);
            assert_eq!(done, Ok(code), "{script}");
        }
        assert!(call(&mut Command::new("/absent/cli"), None).is_err());
    }
}
