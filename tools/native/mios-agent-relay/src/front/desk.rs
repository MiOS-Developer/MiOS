// AI-hint: Bind the caller's MiOS tmux pane and call the native workspace adapter.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::common::*;
use crate::obj;
use mios_resolver::{db_overlay, layers, ports, tolerant};
use mios_runtime::support::{self, Json};
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

/// The worker shell wrapper names the pane it tagged here, for its own launch only.
pub const AGENT_LAUNCH_PANE_ENV: &str = "MIOS_AGENT_LAUNCH_PANE";
/// What the workspace observer pane runs; resize uses it to rebuild a dead observer.
pub const WORKSPACE_OBSERVER_COMMAND: &str = "/usr/bin/mios agents --watch";

/// The shared settings a policy was made from, and that policy.
static POLICY: Mutex<Option<(Arc<Json>, Arc<Json>)>> = Mutex::new(None);

/// The merged SSOT, kept as long as `config()` keeps its own. One broken line in a person's
/// file must not cost them every pane binding, so a host or user layer that does not parse
/// is left out; what [settings_page].fixed names stays as the vendor and host files have it.
fn policy() -> Res<Arc<Json>> {
    let shared = config().ok();
    if let (Some(shared), Some((made_from, held))) = (&shared, &*lock(&POLICY)) {
        if Arc::ptr_eq(shared, made_from) {
            return Ok(held.clone());
        }
    }
    let mut data = match &shared {
        Some(shared) => shared.as_ref().clone(),
        None => {
            let root = env("MIOS_TOML_ROOT").unwrap_or_default();
            let mut merged = tolerant::resolve_tolerant(Path::new(&root))?;
            db_overlay::maybe_apply_db_overlay(&mut merged, false);
            ports::derive_ports(&mut merged);
            from_toml(&merged)
        }
    };
    let mut trusted = layers::resolve_layer_paths_below_user(None);
    trusted.retain(|path| layers::merge_layer_files(&[path]).is_ok());
    let trusted = layers::merge_layer_files(&trusted).map_err(|error| error.to_string())?;
    let fixed = support::at(&trusted, "settings_page.fixed").and_then(toml::Value::as_array);
    for name in fixed.into_iter().flatten().filter_map(toml::Value::as_str) {
        let parts: Vec<&str> = name.split('.').collect();
        // The sections this module reads.
        if ["mcp", "terminal"].contains(&parts[0]) {
            restore(
                &mut data,
                &parts,
                support::at(&trusted, name).map(from_toml),
            );
        }
    }
    let data = Arc::new(data);
    *lock(&POLICY) = shared.map(|shared| (shared, data.clone()));
    Ok(data)
}
/// Set the value at PARTS to WANT, or remove it.
fn restore(node: &mut Json, parts: &[&str], want: Option<Json>) {
    let (Some((key, rest)), true) = (parts.split_first(), matches!(node, Json::Dict(_))) else {
        return;
    };
    if rest.is_empty() {
        match want {
            Some(want) => node.put(key, want),
            None => drop(node.take(key)),
        }
        return;
    }
    if !matches!(node.get(key), Some(Json::Dict(_))) {
        if want.is_none() {
            return;
        }
        node.put(key, obj! {});
    }
    if let Json::Dict(rows) = node {
        if let Some(row) = rows.iter_mut().find(|row| row.0 == *key) {
            restore(&mut row.1, rest, want);
        }
    }
}
/// `capture` that also stops waiting when a process the command left behind holds its output.
fn capture_within(cmd: Command, input: String, limit: Duration) -> Res<support::Finished> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let (send, done) = mpsc::channel();
    std::thread::spawn(move || send.send(capture(cmd, Some(input.as_bytes()), limit)));
    // The margin lets `capture` stop and reap a command that is still running.
    done.recv_timeout(limit + Duration::from_millis(250))
        .unwrap_or_else(|_| Err(Fail::Timeout(format!("{name} timed out"))))
}
fn is_window(text: &str) -> bool {
    matches(r"@[0-9]+", text)
}
fn is_number(text: &str) -> bool {
    matches(r"[0-9]+", text)
}
/// The `|`-separated fields tmux prints for TARGET.
fn show(socket: &str, target: &str, format: &str) -> Res<Vec<String>> {
    let line = tmux(socket, &["display-message", "-p", "-t", target, format])?;
    Ok(line.split('|').map(str::to_owned).collect())
}
/// (socket, server pid) of TMUX; no pid when TMUX is not `socket,pid,index`.
fn ambient() -> Option<(String, Option<String>)> {
    let value = env("TMUX")?;
    let parts: Vec<&str> = value.rsplitn(3, ',').collect();
    let pid = (parts.len() == 3).then(|| parts[1].to_owned());
    Some((parts.last()?.to_string(), pid))
}

/// Bind a private MiOS terminal or the caller's witnessed tmux pane.
/// None when no pane is bound; keys socket, pane, window, session, tmux.
pub fn human_tmux_context(socket: Option<&str>, pane: Option<&str>) -> Res<Option<Json>> {
    let given = |value: Option<&str>, name| {
        let value = value.filter(|v| !v.is_empty()).map(str::to_owned);
        value.or_else(|| env(name)).unwrap_or_default()
    };
    let socket = given(socket, "MIOS_TMUX_UI_SOCKET");
    let pane = given(pane, "MIOS_TMUX_UI_PANE");
    if socket.is_empty() && pane.is_empty() {
        return Ok(super::ancestry::head_context());
    }
    let data = policy()?;
    let namespace = need(&data, "terminal.desktop.namespace")?.as_str();
    // Rebuilding from components drops repeated and trailing slashes.
    let path: PathBuf = Path::new(&socket).components().collect();
    // Exactly two leading slashes are a root of their own, never a resolved path.
    let odd_root = socket.starts_with("//") && !socket.starts_with("///");
    let socket = path.to_string_lossy().into_owned();
    let server = ambient()
        .filter(|held| held.0 == socket && env("TMUX_PANE").as_ref() == Some(&pane))
        .and_then(|held| held.1)
        .filter(|pid| is_number(pid));
    let native = path.file_name().and_then(|n| n.to_str()) == namespace;
    let indirect = odd_root
        || path.components().any(|part| part == Component::ParentDir)
        || path.ancestors().any(Path::is_symlink);
    if !path.is_absolute()
        || path.as_os_str().len() >= 104
        || !(native || server.is_some())
        || indirect
        || !is_pane(&pane)
    {
        return fail("invalid native MiOS desktop tmux binding");
    }
    let node = path.symlink_metadata()?;
    let parent = path.parent().unwrap_or(&path).symlink_metadata()?;
    if !node.file_type().is_socket()
        || node.uid() != uid()
        || parent.uid() != uid()
        || parent.mode() & 0o077 != 0
    {
        return fail("MiOS desktop socket must be private and owned by the caller");
    }
    let mut fields = show(
        &socket,
        &pane,
        "#{socket_path}|#{session_name}|#{pane_id}|#{window_id}|#{pid}",
    )?;
    if fields.len() == 5 && fields[1].starts_with("mios-workspace-") {
        // Compact views park the head and workers in a separate session. Only a
        // pane whose managed main window witnesses the same head is accepted.
        let tags = show(
            &socket,
            &pane,
            "#{@mios-workspace-head}|#{@mios-workspace-worker}|#{@mios-workspace-window}",
        )?;
        let head = tags.iter().take(2).find(|tag| !tag.is_empty());
        let head = head.map_or("", String::as_str);
        let mut main = tags.get(2).filter(|tag| is_window(tag)).cloned();
        if main.is_none() && is_pane(head) {
            main = Some(show(&socket, head, "#{@mios-workspace-window}")?.join("|"));
        }
        if let Some(main) = main.filter(|main| is_window(main)) {
            let witness = show(&socket, &main, "#{session_name}|#{@mios-workspace-head}")?;
            if let [session, marked] = &witness[..] {
                if head.is_empty() || marked == head {
                    fields[1] = session.clone();
                    fields[3] = main;
                }
            }
        }
    }
    match &fields[..] {
        [at, session, shown, window, pid]
            if *at == socket
                && *shown == pane
                && is_window(window)
                && is_number(pid)
                && server.as_ref().is_none_or(|witnessed| witnessed == pid)
                && !session.starts_with("mios-workspace-") =>
        {
            Ok(Some(obj! {
                "socket" => socket, "pane" => pane, "window" => window, "session" => session,
                "tmux" => format!("{socket},{pid},0"),
            }))
        }
        _ => fail("desktop pane is not in the native MiOS session"),
    }
}

/// Preserve explicit pane bindings; keep verified private helpers headless.
pub fn agent_tmux_context() -> Res<Option<Json>> {
    if env("MIOS_TMUX_UI_SOCKET").is_some() || env("MIOS_TMUX_UI_PANE").is_some() {
        return human_tmux_context(None, None);
    }
    let (Some((socket, _)), Some(pane)) = (ambient(), env("TMUX_PANE")) else {
        return Ok(None);
    };
    // The socket, owner, pane and server PID are proved before the helper marker
    // counts: a marker cannot turn an invalid binding into a valid one.
    let context = human_tmux_context(Some(&socket), Some(&pane))?;
    let private = env("MIOS_TMUX_PRIVATE_SOCKET");
    let helper = env("TMUXOS_HELPER").as_deref() == Some("1")
        && private
            .is_some_and(|private| context.as_ref().is_some_and(|c| c.s("socket") == private));
    Ok(context.filter(|_| !helper))
}

/// The relay-delivery child, stopped and reaped when the guard drops.
pub struct Delivery(pub Option<Child>);
impl Drop for Delivery {
    fn drop(&mut self) {
        // PID 1 may not reap orphans here.
        let Some(child) = &mut self.0 else { return };
        if matches!(child.try_wait(), Ok(None)) {
            let second = Some(Duration::from_secs(1));
            let _ = support::run(&["kill", "-TERM", &child.id().to_string()], None, second);
        }
        let end = Instant::now() + Duration::from_secs(5);
        while matches!(child.try_wait(), Ok(None)) {
            if Instant::now() >= end {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
/// No systemd user manager: this verified head's server starts relay delivery itself.
pub fn start_workspace_delivery() -> Res<Delivery> {
    let data = policy()?;
    let dispatch = need(&data, "mcp.tmux.workspace.dispatch")?;
    let probe = ["systemctl", "--user", "show-environment"];
    if !dispatch.is_true("self_start") || output(&probe, Duration::from_secs(5)).is_ok() {
        return Ok(Delivery(None));
    }
    let program = Path::new(&server_command().1).with_file_name("mios-workspace-dispatch");
    // setsid execs in place, so the child keeps this pid. The delivery lock keeps
    // one instance; a second start exits at once.
    let child = Command::new("setsid")
        .arg(program)
        .arg("--self-exit")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(Delivery(Some(child)))
}

/// The session whose main window holds the pane's head, when the pane is part of a workspace.
/// A compact view parks panes in a storage session, where no workspace may open.
fn witnessed_session(socket: &str, pane: &str) -> Res<Option<String>> {
    human_tmux_context(Some(socket), Some(pane))?;
    let marks = show(
        socket,
        pane,
        "#{@mios-workspace-head}|#{@mios-workspace-worker}|#{@mios-workspace-observer-for}",
    )?;
    let Some(head) = marks.iter().find(|mark| is_pane(mark)) else {
        return Ok(None);
    };
    let main = show(socket, head, "#{@mios-workspace-window}")?.join("|");
    let witness = show(socket, &main, "#{session_name}|#{@mios-workspace-head}")?;
    Ok(match &witness[..] {
        [session, marked] if marked == head => Some(session.clone()),
        _ => None,
    })
}
/// The caller's session on its own tmux server; None when nothing names one.
fn ambient_session(socket: &str) -> Res<Option<String>> {
    let pane = env("TMUX_PANE");
    let witnessed = match &pane {
        Some(pane) => witnessed_session(socket, pane),
        None => Ok(None),
    };
    if let Ok(Some(session)) = witnessed {
        return Ok(Some(session));
    }
    if witnessed.is_ok() {
        let session = tmux(socket, &["display-message", "-p", "#{session_name}"]);
        if let Some(session) = session.ok().filter(|name| !name.trim().is_empty()) {
            return Ok(Some(session));
        }
    }
    let Some(pane) = pane else { return Ok(None) };
    let context = human_tmux_context(Some(socket), Some(&pane))?;
    Ok(context.map(|c| c.s("session").to_owned()))
}
/// The socket of the operator's server, running or not.
fn human_socket(name: &str) -> String {
    let ask = [
        "tmux",
        "-L",
        name,
        "display-message",
        "-p",
        "#{socket_path}",
    ];
    let live = output(&ask, Duration::from_secs(2)).unwrap_or_default();
    if !live.trim().is_empty() {
        return live.trim().into();
    }
    let uid = uid();
    let own = format!("/run/user/{uid}/tmux-{uid}/{name}");
    [
        own.clone(),
        format!("/run/mios-tmux/{name}"),
        format!("/tmp/tmux-{uid}/{name}"),
    ]
    .into_iter()
    .find(|path| Path::new(path).exists())
    .unwrap_or(own)
}

/// Resolve the native workspace policy from the layered SSOT and send one request to the adapter.
/// `arguments` is the dict of Python's keyword arguments.
pub fn workspace_call(action: &str, ui: Option<&Json>, arguments: Json) -> Res<Json> {
    if ["open", "ensure", "resize", "view", "focus"].contains(&action) {
        // A long-lived server must not reapply its startup palette or border
        // geometry after a new workspace policy is published.
        clear_config();
    }
    let data = policy()?;
    let ui = ui.filter(|ui| ui.truthy());
    let bound = |key| ui.map(|ui| ui.s(key)).filter(|v| !v.is_empty());
    let here = ambient();
    let mut session = need(&data, "terminal.desktop.session")?.clone();
    if let Some(name) = bound("session") {
        session = name.to_json();
    } else if let Some((socket, _)) = &here {
        if let Some(name) = ambient_session(socket)? {
            session = name.to_json();
        }
    }

    let name = need(&data, "terminal.desktop.namespace")?;
    let socket = Some(arguments.s("socket"))
        .filter(|v| !v.is_empty())
        .or(bound("socket"))
        .map(str::to_owned)
        .or_else(|| env("MIOS_TMUX_UI_SOCKET"))
        .or_else(|| here.map(|h| h.0).filter(|socket| !socket.is_empty()))
        .unwrap_or_else(|| human_socket(name.as_str().unwrap_or_default()));

    // The layout keys live with the desktop, the rest with the MCP workspace.
    let layout = data.at("terminal.desktop.layout.workspace");
    let workspace = need(&data, "mcp.tmux.workspace")?
        .clone()
        .with(layout.unwrap_or(&obj! {}));
    let (python, adapter) = server_command();
    let mut request = obj! {
        "action" => action, "adapter" => adapter, "adapter_python" => python,
        "workspace" => workspace, "human_socket" => name,
        "session" => session,
    }
    .with(&arguments);
    request.put("socket", &socket);
    if !arguments.has("directory") {
        let usable = |dir: &String| Path::new(dir).is_absolute() && Path::new(dir).is_dir();
        let dir = match bound("directory") {
            Some(dir) => dir.to_owned(),
            None => std::env::current_dir()?.to_string_lossy().into_owned(),
        };
        let start = data.at("terminal.desktop.start_directory");
        let start = start.map_or("/", |dir| dir.as_str().unwrap_or_default());
        let dir = [dir, start.into()].into_iter().find(usable);
        request.put("directory", dir.unwrap_or_else(|| "/tmp".into()));
    }
    if let Some(ui) = ui {
        request.put("socket", bound("socket").unwrap_or(&socket));
        request.put("head", ui.get("pane").ok_or("the bound pane is not named")?);
    }

    let binary = need(&data, "mcp.agents.binary")?;
    let mut relay = Command::new(binary.as_str().unwrap_or_default());
    relay.arg("--workspace");
    let body = request.dumps(false, true);
    let done = capture_within(relay, body, Duration::from_secs(15))?;
    let stderr = text(&done.stderr);
    let mut receipt = strict_json(&text(&done.stdout)).map_err(|error| {
        Fail::Other(format!(
            "failed to parse workspace response: {error}; stderr: {stderr}"
        ))
    })?;
    if done.code != 0 || !receipt.get("ok").is_some_and(Json::truthy) {
        let error = receipt.s("error");
        return fail(if error.is_empty() { &stderr } else { error });
    }
    receipt
        .take("result")
        .ok_or_else(|| "the workspace response has no result".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::{fs, os::unix::fs::PermissionsExt};

    const POLICY: &str = r#"
[terminal.desktop]
session = "mios"
namespace = "mios-human"
start_directory = "/"
[terminal.desktop.layout.workspace]
worker_layout = "balanced"
[mcp]
[mcp.agents]
binary = "RELAY"
[mcp.tmux.workspace]
worker_panes = 4
[mcp.tmux.workspace.dispatch]
self_start = true
"#;

    /// Runs one call in this process, whose environment the parent test chose.
    #[test]
    #[ignore = "started by the other tests with their own environment"]
    fn call() {
        let ask = strict_json(&env("DESK_CALL").unwrap()).unwrap();
        let get = |key| ask.get(key).and_then(Json::as_str);
        let answer = match ask.s("do") {
            "human" => human_tmux_context(get("socket"), get("pane")).map(|c| c.to_json()),
            "agent" => agent_tmux_context().map(|c| c.to_json()),
            "deliver" => start_workspace_delivery().map(|guard| {
                let pid = guard.0.as_ref().map(|child| i64::from(child.id()));
                let ready = PathBuf::from(env("DESK_READY").unwrap());
                let end = Instant::now() + Duration::from_secs(5);
                while pid.is_some() && !ready.exists() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(5));
                }
                drop(guard);
                let gone = pid.is_none_or(|pid| proc_stat(pid).is_err());
                obj! { "pid" => pid, "gone" => gone }
            }),
            action => workspace_call(action, ask.get("ui"), ask.get("arguments").unwrap().clone()),
        };
        let answer = answer.unwrap_or_else(|error| obj! { "error" => error.to_string() });
        println!("\nANSWER {}", answer.dumps(false, true));
    }

    struct Desk {
        root: tempfile::TempDir,
        socket: String,
        pid: String,
    }
    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = tmux(&self.socket, &["kill-server"]);
        }
    }
    impl Desk {
        /// A tmux server at NAME in a private directory with one pane, %0 in session `ops`.
        fn new(name: &str) -> Desk {
            let root = tempfile::tempdir().unwrap();
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let socket = root.path().join(name).to_str().unwrap().to_owned();
            let start = "-f /dev/null new-session -d -s ops -x 80 -y 24 sleep 300";
            tmux(&socket, &start.split(' ').collect::<Vec<_>>()).unwrap();
            let pid = tmux(&socket, &["display-message", "-p", "#{pid}"]).unwrap();
            let desk = Desk { root, socket, pid };
            fs::create_dir(desk.file("bin")).unwrap();
            // The relay keeps the request it was sent and answers with $DESK_REPLY.
            desk.stub("relay", "cat > \"$DESK_SENT\"; printf '%s' \"$DESK_REPLY\"; echo oops >&2; exit ${DESK_EXIT:-0}");
            desk.stub("systemctl", "exit ${DESK_MANAGER:-1}");
            desk.stub(
                "mios-workspace-dispatch",
                "trap 'exit 0' TERM; echo \"$@\" $$ $(ps -o sid= -p $$) > \"$DESK_READY\"; while :; do sleep .05; done",
            );
            let policy = POLICY.replace("RELAY", &desk.file("bin/relay"));
            fs::write(desk.file("mios.toml"), policy).unwrap();
            desk
        }
        fn file(&self, name: &str) -> String {
            self.root.path().join(name).to_str().unwrap().into()
        }
        fn stub(&self, name: &str, body: &str) {
            let path = self.file(&format!("bin/{name}"));
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fn tmux(&self, line: &str) -> String {
            tmux(&self.socket, &line.split(' ').collect::<Vec<_>>()).unwrap()
        }
        fn ask(&self, ask: Json, vars: &[(&str, &str)]) -> Json {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            let path = format!("{}:{}", self.file("bin"), env("PATH").unwrap());
            // The delivery program is the one beside the server.
            cmd.arg0(self.file("bin/mios-mcp-server"))
                .args([
                    "--ignored",
                    "--exact",
                    "--nocapture",
                    "front::desk::tests::call",
                ])
                .current_dir(self.root.path())
                .env_clear()
                .envs([
                    ("PATH", path),
                    ("HOME", self.file("home")),
                    ("DESK_CALL", ask.dumps(false, true)),
                    ("DESK_SENT", self.file("sent")),
                    ("DESK_READY", self.file("ready")),
                    (
                        "DESK_REPLY",
                        r#"{"ok": true, "result": {"managed": true}}"#.into(),
                    ),
                    ("MIOS_VENDOR_TOML", self.file("mios.toml")),
                    ("MIOS_VENDOR_TOML_D", self.file("none")),
                    ("MIOS_HOST_TOML", self.file("host.toml")),
                    ("MIOS_USER_TOML", self.file("user.toml")),
                ])
                .envs(vars.iter().copied());
            let done = capture(cmd, None, Duration::from_secs(30)).unwrap();
            let out = text(&done.stdout);
            let line = out.lines().find_map(|line| line.strip_prefix("ANSWER "));
            strict_json(line.unwrap_or_else(|| panic!("{out}{}", text(&done.stderr)))).unwrap()
        }
        fn context(&self, socket: &str, pane: &str, vars: &[(&str, &str)]) -> Json {
            self.ask(
                obj! { "do" => "human", "socket" => socket, "pane" => pane },
                vars,
            )
        }
        fn open(&self, arguments: Json, vars: &[(&str, &str)]) -> Json {
            self.ask(obj! { "do" => "open", "arguments" => arguments }, vars)
        }
        /// The request the relay got since the last look.
        fn sent(&self) -> Json {
            let sent = fs::read_to_string(self.file("sent")).unwrap();
            fs::remove_file(self.file("sent")).unwrap();
            strict_json(&sent).unwrap()
        }
        fn ambient(&self) -> String {
            format!("{},{},0", self.socket, self.pid)
        }
    }

    const INVALID: &str = "invalid native MiOS desktop tmux binding";
    const FOREIGN: &str = "desktop pane is not in the native MiOS session";

    #[test]
    fn a_pane_is_bound_only_by_its_own_proof() {
        let desk = Desk::new("mios-human");
        let socket = desk.socket.as_str();
        let good = obj! { "socket" => socket, "pane" => "%0", "window" => "@0", "session" => "ops", "tmux" => desk.ambient() };
        let invalid = obj! { "error" => INVALID };
        let link = desk.file("alias");
        std::os::unix::fs::symlink(desk.root.path(), &link).unwrap();
        for (socket, pane, want) in [
            (socket, "%0", &good),
            (&socket.replace("/mios-human", "//mios-human"), "%0", &good),
            ("", "", &Json::Null),
            (socket, "ops", &invalid),
            (socket, "", &invalid),
            ("mios-human", "%0", &invalid),
            (&format!("{link}/mios-human"), "%0", &invalid),
            (&desk.file("bin/../mios-human"), "%0", &invalid),
            (&format!("/{socket}"), "%0", &invalid),
            (&format!("/{}/mios-human", "x".repeat(100)), "%0", &invalid),
        ] {
            assert_eq!(&desk.context(socket, pane, &[]), want, "{socket} {pane}");
        }
        let plain = [("LC_ALL", "C"), ("LANG", "C")];
        assert_eq!(desk.context(socket, "%0", &plain), good);
        assert!(desk.context(socket, "%99", &[]).has("error"));
        assert_eq!(desk.tmux("list-panes -a -F #{pane_id}"), "%0");
        let mode = |bits| fs::set_permissions(desk.root.path(), fs::Permissions::from_mode(bits));
        mode(0o750).unwrap();
        assert_eq!(
            desk.context(socket, "%0", &[]).s("error"),
            "MiOS desktop socket must be private and owned by the caller"
        );
        mode(0o700).unwrap();

        // A parked pane enters the window that witnesses its head.
        for step in [
            "new-session -d -s mios-workspace-0 sleep 300",
            "set-option -p -t %1 @mios-workspace-worker %0 ; set-option -p -t %0 @mios-workspace-window @0",
        ] {
            desk.tmux(step);
            assert_eq!(desk.context(socket, "%1", &[]).s("error"), FOREIGN, "{step}");
        }
        desk.tmux("set-option -w -t @0 @mios-workspace-head %0");
        let parked = desk.context(socket, "%1", &[]);
        assert_eq!(
            ["pane", "window", "session"].map(|key| parked.s(key)),
            ["%1", "@0", "ops"]
        );
        // The workspace opens in the head's session, not in the parking one.
        desk.open(obj! {}, &[("TMUX", &desk.ambient()), ("TMUX_PANE", "%1")]);
        assert_eq!(desk.sent().s("session"), "ops");

        // A pane on another socket needs its own server as witness.
        let desk = Desk::new("default");
        let (here, forged) = (desk.ambient(), format!("{},999999,0", desk.socket));
        let (here, forged) = (("TMUX", here.as_str()), ("TMUX", forged.as_str()));
        let pane = ("TMUX_PANE", "%0");
        let none = [("TMUX", ""), ("TMUX_PANE", "")];
        for vars in [&[][..], &none, &[here, ("TMUX_PANE", "%9")]] {
            let answer = desk.context(&desk.socket, "%0", vars);
            assert_eq!(answer.s("error"), INVALID, "{vars:?}");
        }
        // Only a proved private helper stays headless; an explicit binding still binds.
        let helper = ("TMUXOS_HELPER", "1");
        let private = ("MIOS_TMUX_PRIVATE_SOCKET", desk.socket.as_str());
        let ui_socket = ("MIOS_TMUX_UI_SOCKET", desk.socket.as_str());
        let ui_pane = ("MIOS_TMUX_UI_PANE", "%0");
        let gone = ("MIOS_TMUX_UI_SOCKET", "/nonexistent/mios-invalid");
        for (vars, key, want) in [
            (&[here, pane][..], "session", "ops"),
            (&[here], "", ""),
            (&[forged, pane], "error", FOREIGN),
            (&[here, pane, helper, private], "", ""),
            (&[here, pane, helper], "session", "ops"),
            (&[here, pane, private], "session", "ops"),
            (&[forged, pane, helper, private], "error", FOREIGN),
            (
                &[here, pane, helper, private, ui_socket, ui_pane],
                "session",
                "ops",
            ),
            (
                &[here, pane, helper, private, gone, ui_pane],
                "error",
                INVALID,
            ),
        ] {
            let answer = desk.ask(obj! { "do" => "agent" }, vars);
            if key == "session" {
                assert_eq!(
                    (answer.s("socket"), answer.s("pane")),
                    (&*desk.socket, "%0")
                );
            }
            assert_eq!(answer == Json::Null, key.is_empty(), "{vars:?}");
            assert_eq!(answer.s(key), want, "{vars:?}");
        }
    }

    #[test]
    fn calls_reach_their_program_under_the_layered_policy() {
        let desk = Desk::new("mios-human");
        let root = desk.root.path().to_str().unwrap();
        let ui = obj! { "socket" => "/ui/sock", "pane" => "%7", "session" => "kept" };
        let extra = obj! { "slot" => 2, "note" => "é", "socket" => "/other" };
        let claim = obj! { "do" => "claim", "ui" => ui, "arguments" => extra };
        assert!(desk.ask(claim, &[]).is_true("managed"));
        let sent = desk.sent();
        let workspace = obj! { "worker_panes" => 4, "dispatch" => obj! { "self_start" => true } };
        let (python, adapter) = ("/usr/bin/env", desk.file("bin/mios-mcp-server"));
        let want = obj! {
            "action" => "claim", "adapter" => adapter, "adapter_python" => python,
            "workspace" => sent.get("workspace"), "human_socket" => "mios-human", "session" => "kept",
            "slot" => 2, "note" => "é", "socket" => "/ui/sock", "directory" => root, "head" => "%7",
        };
        assert_eq!(sent, want);
        for (key, value) in workspace.rows() {
            assert_eq!(sent.get("workspace").unwrap().get(key), Some(value));
        }
        // No binding at all: the SSOT session, and the server `tmux -L` finds.
        desk.open(obj! { "directory" => "given" }, &[("TMUX_TMPDIR", root)]);
        let sent = desk.sent();
        assert_eq!((sent.s("session"), sent.s("directory")), ("mios", "given"));
        assert!(sent.s("socket").ends_with("/mios-human") && !sent.has("head"));
        // TMUX without an index still names its socket.
        let short = format!("{},{}", desk.socket, desk.pid);
        desk.open(obj! {}, &[("TMUX", &short), ("TMUX_PANE", "%0")]);
        let sent = desk.sent();
        assert_eq!(
            (sent.s("session"), sent.s("socket")),
            ("ops", desk.socket.as_str())
        );
        assert_eq!(sent.s("directory"), root);
        // The last row: an ambient pane that does not hold up refuses the call.
        let refused = r#"{"ok": false, "error": "no room"}"#;
        let junk = "failed to parse workspace response: ";
        for (vars, start, end) in [
            (&[("DESK_REPLY", refused)][..], "no room", ""),
            (
                &[("DESK_REPLY", r#"{"ok": true}"#), ("DESK_EXIT", "3")],
                "oops\n",
                "",
            ),
            (&[("DESK_REPLY", "junk")], junk, "; stderr: oops\n"),
            (
                &[("TMUX", "/nowhere/mios-human,1,0"), ("TMUX_PANE", "x")],
                INVALID,
                "",
            ),
        ] {
            let failed = desk.open(obj! {}, vars);
            let error = failed.s("error");
            if end.is_empty() {
                assert_eq!(error, start, "{vars:?}");
            }
            assert!(error.starts_with(start) && error.ends_with(end), "{error}");
        }

        // Delivery runs only without a user manager and ends with its guard.
        let deliver = |vars: &[(&str, &str)]| desk.ask(obj! { "do" => "deliver" }, vars);
        let managed = deliver(&[("DESK_MANAGER", "0")]);
        assert_eq!(managed.get("pid"), Some(&Json::Null));
        let run = deliver(&[]);
        let pid = run.int("pid").unwrap();
        assert!(run.is_true("gone"));
        assert_eq!(
            fs::read_to_string(desk.file("ready")).unwrap().trim(),
            format!("--self-exit {pid} {pid}")
        );
        // No systemctl at all is no manager either.
        fs::remove_file(desk.file("bin/systemctl")).unwrap();
        fs::create_dir(desk.file("few")).unwrap();
        for tool in ["sh", "setsid", "ps", "sleep"] {
            let found = output(
                &["sh", "-c", "command -v \"$0\"", tool],
                Duration::from_secs(5),
            );
            std::os::unix::fs::symlink(found.unwrap().trim(), desk.file(&format!("few/{tool}")))
                .unwrap();
        }
        let few = format!("{}:{}", desk.file("bin"), desk.file("few"));
        fs::remove_file(desk.file("ready")).unwrap();
        let run = deliver(&[("PATH", &few)]);
        let pid = run.int("pid").unwrap();
        assert!(run.is_true("gone"));
        assert_eq!(
            fs::read_to_string(desk.file("ready")).unwrap().trim(),
            format!("--self-exit {pid} {pid}")
        );
        desk.stub("systemctl", "exit 1");
        let off = "[mcp.tmux.workspace.dispatch]\nself_start = false\n";
        fs::write(desk.file("user.toml"), off).unwrap();
        assert_eq!(deliver(&[]).get("pid"), Some(&Json::Null));

        // A person cannot change what the host fixed.
        let fixed = r#"[settings_page]
fixed = ["mcp.agents.binary", "mcp.tmux.workspace.worker_panes", "mcp.tmux.workspace.extra", "terminal.desktop.session"]
"#;
        let own = r#"[terminal.desktop]
session = "mine"
[terminal.desktop.layout.workspace]
free = 2
[mcp.agents]
binary = "/nowhere/relay"
[mcp.tmux.workspace]
worker_panes = 99
extra = 1
free = 1
"#;
        fs::write(desk.file("host.toml"), fixed).unwrap();
        for unfix in ["", "settings_page = { fixed = [] }\n"] {
            fs::write(desk.file("user.toml"), format!("{unfix}{own}")).unwrap();
            let answer = desk.open(obj! {}, &[]);
            assert!(answer.is_true("managed"), "{unfix}: {answer:?}");
            let sent = desk.sent();
            let workspace = sent.get("workspace").unwrap();
            assert_eq!(sent.s("session"), "mios", "{unfix}");
            assert_eq!(workspace.int("worker_panes"), Some(4), "{unfix}");
            assert_eq!(workspace.s("worker_layout"), "balanced", "{unfix}");
            assert!(
                !workspace.has("extra") && workspace.int("free") == Some(2),
                "{unfix}"
            );
        }

        // A broken overlay costs only its own settings; the shipped file is not optional.
        let desk = Desk::new("ops-human");
        let host = "[terminal.desktop]\nnamespace = \"ops-human\"\nsession = \"ops\"\n";
        fs::write(desk.file("host.toml"), host).unwrap();
        fs::write(desk.file("user.toml"), "x = = 1\n").unwrap();
        assert_eq!(desk.context(&desk.socket, "%0", &[]).s("window"), "@0");
        assert!(desk.open(obj! {}, &[]).is_true("managed"));
        assert_eq!(desk.sent().s("session"), "ops");
        let run = desk.ask(obj! { "do" => "deliver" }, &[]);
        assert!(run.int("pid").is_some());
        fs::write(desk.file("mios.toml"), "x = = 1\n").unwrap();
        assert!(desk.open(obj! {}, &[]).has("error"));

        // A child left holding the output does not hold the call.
        let shell = |line: &str, wait| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", line]);
            capture_within(cmd, "x".into(), Duration::from_millis(wait))
        };
        let began = Instant::now();
        let held = shell("sleep 5 & echo hi", 300);
        assert!(matches!(held, Err(Fail::Timeout(_))) && began.elapsed().as_secs() < 3);
        let done = shell("cat; exit 3", 5000).unwrap();
        assert_eq!((done.code, text(&done.stdout)), (3, "x".into()));
    }
}
