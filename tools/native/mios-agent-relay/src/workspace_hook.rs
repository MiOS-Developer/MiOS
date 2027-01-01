// AI-hint: Native tmux-os workspace layout hook (`mios-agent-relay --workspace-hook ensure|resize [HEAD SOCKET]`): the client-attached/session-changed/resized/active and window-resized hooks run this instead of a Python adapter. Single-flight per window (non-blocking lock; concurrent events coalesce into one rerun) and idempotent (a window already laid out for its current size is skipped), so the workspace's own pane reshaping can never re-trigger itself into a process flood.
// AI-related: tools/native/mios-agent-relay/src/main.rs (workspace), tools/native/mios-service-core/src/tmux_theme.rs (hook projection), usr/share/mios/mios.toml [mcp.tmux.workspace], usr/libexec/mios/mios-mcp-server (legacy shim)
// AI-functions: run, context, Flight::acquire, applied_key, page_target, key
use super::{workspace, workspace_tmux};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Command the workspace observer pane runs; resize uses it to rebuild a dead observer.
pub const OBSERVER_COMMAND: &str = "/usr/bin/mios agents --watch";
/// tmux window option recording the size the last successful pass laid the window out for.
pub const APPLIED_OPTION: &str = mios_service_core::tmux_theme::WORKSPACE_APPLIED_OPTION;

/// tmux-side guard every workspace hook is wrapped in (`if-shell -F`): a window already laid out for its current size
/// spawns no process at all, which covers the events the workspace's own reshaping fires.
pub fn spawn_guard() -> String {
    mios_service_core::tmux_theme::workspace_spawn_guard()
}

fn workspace_config(merged: &toml::Value, workspace: &toml::Value) -> Result<Value, String> {
    let layout = get(merged, "terminal.desktop.layout.workspace")
        .and_then(toml::Value::as_table)
        .ok_or("missing [terminal.desktop.layout.workspace]")?;
    let mut config = serde_json::to_value(workspace).map_err(|e| e.to_string())?;
    let config = config.as_object_mut().ok_or("workspace config is not a table")?;
    for (key, value) in layout {
        config.insert(key.clone(), serde_json::to_value(value).map_err(|e| e.to_string())?);
    }
    Ok(Value::Object(config.clone()))
}
/// A pass plus at most this many coalesced reruns per invocation.
const MAX_PASSES: usize = 3;

pub fn applied_key(width: &str, height: &str) -> String {
    format!("{width}x{height}")
}

fn pane_id(s: &str) -> bool {
    s.len() > 1 && s.starts_with('%') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

fn window_id(s: &str) -> bool {
    s.len() > 1 && s.starts_with('@') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

/// Per-window single flight. Holding `lock` means this process lays the window out; anyone arriving meanwhile only
/// touches `dirty` and leaves, and the holder reruns once for them.
pub struct Flight {
    lock: File,
    dirty: PathBuf,
}

impl Drop for Flight {
    fn drop(&mut self) {
        // On Unix an overlapping fork may still hold a duplicate descriptor
        // until exec. Release the lock explicitly rather than waiting for close.
        let _ = self.lock.unlock();
    }
}

impl Flight {
    /// None when another pass holds the window (the caller has been recorded as a pending rerun).
    pub fn acquire(dir: &Path, key: &str) -> Result<Option<Flight>, String> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder
            .create(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let lock_path = dir.join(format!("{key}.lock"));
        let dirty = dir.join(format!("{key}.dirty"));
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        options.mode(0o600);
        let lock = options
            .open(&lock_path)
            .map_err(|e| format!("{}: {e}", lock_path.display()))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Flight { lock, dirty })),
            Err(fs::TryLockError::WouldBlock) => {
                let mut options = OpenOptions::new();
                options.write(true).create(true).truncate(true);
                #[cfg(unix)]
                options.mode(0o600);
                options.open(&dirty).map_err(|e| e.to_string())?;
                Ok(None)
            }
            Err(fs::TryLockError::Error(e)) => Err(e.to_string()),
        }
    }

    /// Consume the pending-rerun mark; true when some event arrived during the last pass.
    pub fn take_dirty(&self) -> bool {
        fs::remove_file(&self.dirty).is_ok()
    }
}

pub struct Ui {
    pub socket: String,
    pub pane: String,
    pub window: String,
    pub session: String,
}

/// The witnessed human pane the hook fired for (port of mios-mcp-server `_human_tmux_context`): a pane on the native
/// human socket, or the pane tmux named in the hook's own TMUX/TMUX_PANE; compact views re-enter their main window.
pub fn context(
    socket: &str,
    pane: &str,
    human_socket: &str,
    terminal_session: &str,
) -> Result<Ui, String> {
    let path = Path::new(socket);
    let ambient = std::env::var("TMUX").unwrap_or_default();
    let parts: Vec<&str> = ambient.rsplitn(3, ',').collect();
    let witnessed = parts.len() == 3
        && parts[2] == socket
        && parts[1].bytes().all(|b| b.is_ascii_digit())
        && std::env::var("TMUX_PANE").ok().as_deref() == Some(pane);
    let native = path.file_name().and_then(|n| n.to_str()) == Some(human_socket);
    if !path.is_absolute() || socket.len() >= 104 || !(native || witnessed) || !pane_id(pane) {
        return Err("invalid native MiOS desktop tmux binding".into());
    }
    let tmux = |args: &[&str]| workspace_tmux(socket, args);
    let row = tmux(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{socket_path}|#{session_name}|#{pane_id}|#{window_id}|#{pid}",
    ])?;
    let mut fields: Vec<String> = row.split('|').map(str::to_owned).collect();
    if fields.len() == 5 && fields[1].starts_with("mios-workspace-") {
        let tags: Vec<String> = tmux(&[
            "display-message",
            "-p",
            "-t",
            pane,
            "#{@mios-workspace-head}|#{@mios-workspace-worker}|#{@mios-workspace-window}",
        ])?
        .split('|')
        .map(str::to_owned)
        .collect();
        let head = if !tags.is_empty() && !tags[0].is_empty() {
            tags[0].clone()
        } else {
            tags.get(1).cloned().unwrap_or_default()
        };
        let mut main = tags
            .get(2)
            .filter(|w| window_id(w))
            .cloned()
            .unwrap_or_default();
        if main.is_empty() && pane_id(&head) {
            main = tmux(&[
                "display-message",
                "-p",
                "-t",
                &head,
                "#{@mios-workspace-window}",
            ])?;
        }
        if window_id(&main) {
            let witness: Vec<String> = tmux(&[
                "display-message",
                "-p",
                "-t",
                &main,
                "#{session_name}|#{@mios-workspace-head}",
            ])?
            .split('|')
            .map(str::to_owned)
            .collect();
            if witness.len() == 2 && (head.is_empty() || witness[1] == head) {
                fields[1] = witness[0].clone();
                fields[3] = main;
            }
        }
    }
    if fields.len() != 5
        || fields[0] != socket
        || fields[2] != pane
        || !window_id(&fields[3])
        || !fields[4].bytes().all(|b| b.is_ascii_digit())
        || (witnessed && fields[4] != parts[1])
        || fields[1].starts_with("mios-workspace-")
        || (!native && !witnessed && fields[1] != terminal_session)
    {
        return Err("desktop pane is not in the native MiOS session".into());
    }
    Ok(Ui {
        socket: socket.into(),
        pane: pane.into(),
        window: fields[3].clone(),
        session: fields[1].clone(),
    })
}

fn log(msg: &str) {
    // run-shell shows a hook's output in the pane: never print, keep a small private log instead.
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return;
    };
    let path = dir.join("mios-workspace-hook").join("hook.log");
    if fs::metadata(&path)
        .map(|m| m.len() > 256 * 1024)
        .unwrap_or(false)
    {
        let _ = fs::rename(&path, path.with_extension("log.1"));
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    options.mode(0o600);
    if let Ok(mut f) = options.open(&path) {
        let _ = writeln!(f, "{msg}");
    }
}

fn receipt_applied(result: &Value) -> bool {
    result["managed"] == true
        && matches!(
            result["layout"].as_str(),
            Some("desktop" | "compact" | "portrait" | "workers_expanded" | "workers_scroll")
        )
}

#[test]
fn resize_receipt_never_commits_a_deferred_or_unmanaged_layout() {
    for layout in [
        "desktop",
        "compact",
        "portrait",
        "workers_expanded",
        "workers_scroll",
    ] {
        assert!(receipt_applied(&json!({"managed": true, "layout": layout})));
    }
    for layout in ["floating", "operator_modified", "automation", "bare"] {
        assert!(!receipt_applied(
            &json!({"managed": true, "layout": layout})
        ));
    }
    assert!(!receipt_applied(
        &json!({"managed": false, "layout": "desktop"})
    ));
    assert!(!receipt_applied(&json!({})));
}

fn get<'a>(v: &'a toml::Value, path: &str) -> Option<&'a toml::Value> {
    path.split('.').try_fold(v, |v, k| v.get(k))
}

/// `--workspace-hook EVENT [HEAD SOCKET]`. Returns a short outcome for tests; the CLI prints nothing.
pub fn run(event: &str, head: Option<&str>, socket: Option<&str>) -> Result<&'static str, String> {
    if !matches!(event, "ensure" | "resize") {
        return Err("workspace hook event must be ensure or resize".into());
    }
    if std::env::var("TMUXOS_HELPER").ok().as_deref() == Some("1") {
        return Ok("helper");
    }
    let ambient = std::env::var("TMUX").unwrap_or_default();
    let socket = socket
        .map(str::to_owned)
        .unwrap_or_else(|| ambient.rsplitn(3, ',').last().unwrap_or("").to_owned());
    let pane = head
        .map(str::to_owned)
        .or_else(|| std::env::var("TMUX_PANE").ok())
        .unwrap_or_default();
    if socket.is_empty() || !pane_id(&pane) {
        return Ok("unbound");
    }
    let tmux = |args: &[&str]| workspace_tmux(&socket, args);
    // Cheapest checks first: one tmux query decides most events (our own reshaping) before any SSOT parse.
    let probe = tmux(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        &format!("#{{window_id}}|#{{window_width}}|#{{window_height}}|#{{{APPLIED_OPTION}}}|#{{@mios-workspace-viewport}}"),
    ])?;
    let f: Vec<&str> = probe.split('|').collect();
    if f.len() != 5 || !window_id(f[0]) {
        return Err(format!("unexpected window probe {probe:?}"));
    }
    let window = f[0].to_owned();
    // Idempotent: the window is already laid out for this size (the usual case for events caused by our own reshaping).
    if f[3] == applied_key(f[1], f[2]) && f[4] == f[3] {
        return Ok("unchanged");
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("mios-workspace-hook");
    let key = &super::digest(&format!("{socket}|{window}"))[..24];
    let Some(mut flight) = Flight::acquire(&dir, key)? else {
        return Ok("coalesced");
    };
    // Bare is a session-wide opt-out from automatic adoption. A user can still
    // open a managed AI window in that session. Only reflow the head recorded
    // on this window, never adopt a bare sibling or a stale head reference.
    let mut managed_head = None;
    if tmux(&["show-environment", "-t", &pane, "TMUXOS_SESSION_BARE"])
        .ok()
        .as_deref()
        == Some("TMUXOS_SESSION_BARE=1")
    {
        let id = tmux(&[
            "show-options",
            "-wqv",
            "-t",
            &window,
            "@mios-workspace-head",
        ])?;
        if !pane_id(&id) {
            return Ok("bare");
        }
        let owner = tmux(&[
            "display-message",
            "-p",
            "-t",
            &id,
            "#{@mios-workspace-window}|#{pane_id}",
        ])?;
        if owner != format!("{window}|{id}") {
            return Ok("bare");
        }
        managed_head = Some(id);
    }
    let merged = mios_resolver::resolve_merged(None, false).map_err(|e| e.to_string())?;
    let ws = get(&merged, "mcp.tmux.workspace").ok_or("missing [mcp.tmux.workspace]")?;
    let event = if managed_head.is_some() {
        "resize"
    } else {
        event
    };
    if event == "ensure" && get(ws, "global_sessions").and_then(toml::Value::as_bool) != Some(true)
    {
        return Ok("disabled");
    }
    let str_at = |p: &str| {
        get(&merged, p)
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let human_socket = str_at("terminal.desktop.namespace");
    let terminal_session = str_at("terminal.desktop.session");
    let ws_json = workspace_config(&merged, ws)?;
    let start = get(&merged, "terminal.desktop.start_directory")
        .and_then(toml::Value::as_str)
        .filter(|d| Path::new(d).is_dir())
        .unwrap_or("/")
        .to_owned();
    let mut outcome = "applied";
    let mut before = applied_key(f[1], f[2]);
    let mut laid_out = window;
    loop {
        for pass in 0..MAX_PASSES {
            let _ = flight.take_dirty();
            let ui = context(&socket, &pane, &human_socket, &terminal_session)?;
            laid_out.clone_from(&ui.window);
            let request = json!({
                "action": event,
                "native_hook": true,
                "workspace": ws_json,
                "adapter": "/usr/libexec/mios/mios-mcp-server",
                "adapter_python": str_at("mcp.python"),
                "human_socket": human_socket,
                "session": ui.session,
                "socket": ui.socket,
                "head": managed_head.as_deref().unwrap_or(&ui.pane),
                "observer_command": OBSERVER_COMMAND,
                "directory": start,
            });
            let result: Value = workspace(&request)?;
            if !receipt_applied(&result) {
                return Ok("deferred");
            }
            // A rapid resize may arrive mid-pass. Cache only the viewport the
            // successful layout actually produced, never a newer terminal size.
            let size = tmux(&[
                "display-message",
                "-p",
                "-t",
                &ui.window,
                "#{window_width}|#{window_height}|#{@mios-workspace-viewport}",
            ])?;
            let fields: Vec<_> = size.split('|').collect();
            let [width, height, viewport] = fields.as_slice() else {
                return Err("unexpected post-layout viewport".into());
            };
            if applied_key(width, height) != *viewport {
                outcome = "resized-during-layout";
                continue;
            }
            tmux(&[
                "set-option",
                "-w",
                "-t",
                &ui.window,
                APPLIED_OPTION,
                viewport,
            ])?;
            if !flight.take_dirty() {
                break;
            }
            outcome = if pass + 1 == MAX_PASSES {
                "applied-capped"
            } else {
                "applied-rerun"
            };
        }
        // The hook of a size that arrived during the last pass has ended as coalesced: nobody but this one lays it out.
        drop(flight);
        let row = tmux(&[
            "display-message",
            "-p",
            "-t",
            &laid_out,
            &format!("#{{window_width}}x#{{window_height}}|#{{{APPLIED_OPTION}}}"),
        ])?;
        let (now, applied) = row.split_once('|').unwrap_or_default();
        if now == applied {
            return Ok(outcome);
        }
        match Flight::acquire(&dir, key)? {
            Some(next) if next.take_dirty() || now != before => flight = next,
            _ => return Ok(outcome),
        }
        before = now.to_owned();
    }
}

/// Worker that opens the page `forward` (or back) from the one showing `active`, wrapping around; None when every worker
/// already fits one page. Mirrors the relay's own page rule (`workspace_visible_workers`): `count` workers per page, the
/// page holding the focused worker is the one shown, and the last page is shifted back so it never leaves empty cells.
/// Focusing the first worker of a page therefore always shows that page.
pub fn page_target(
    workers: &[String],
    count: usize,
    active: &str,
    forward: bool,
) -> Option<String> {
    let total = workers.len();
    if count == 0 || count >= total {
        return None;
    }
    let pages = total.div_ceil(count);
    let selected = workers.iter().position(|w| w == active).unwrap_or(0);
    let current = (selected / count).min(pages - 1);
    let next = if forward {
        (current + 1) % pages
    } else {
        (current + pages - 1) % pages
    };
    workers.get(next * count).cloned()
}

/// Workers a page may show, in slot order, without the idle spawn reservation once a real worker exists.
fn display_workers(workers: &[String], idle: &[String]) -> Vec<String> {
    let real: Vec<String> = workers
        .iter()
        .filter(|w| !idle.contains(w))
        .cloned()
        .collect();
    if real.is_empty() {
        workers.to_vec()
    } else {
        real
    }
}

/// `--workspace-scroll up|down` and `--workspace-monitor toggle|full|normal` are the same passes as the view keys; fold
/// them into `view` so one validated path serves every spelling.
fn normalize_key<'a>(action: &'a str, value: &'a str) -> Result<(&'a str, &'a str), String> {
    match (action, value) {
        ("scroll", "up") => Ok(("view", "page-up")),
        ("scroll", "down") => Ok(("view", "page-down")),
        ("monitor", "toggle") => Ok(("view", "toggle-workers")),
        ("monitor", "full") => Ok(("view", "workers")),
        ("monitor", "normal") => Ok(("view", "auto")),
        ("scroll" | "monitor", _) => Err(format!("invalid workspace {action} value")),
        _ => Ok((action, value)),
    }
}

/// The workspace keys (`prefix o` / `prefix f` / `prefix M` / PageUp / PageDown): `--workspace-focus next|%N` and
/// `--workspace-view toggle|compact|auto|workers|toggle-workers|page-up|page-down` (port of mios-mcp-server
/// `--workspace-focus`/`--workspace-view`; `--workspace-scroll` and `--workspace-monitor` are spellings of the last
/// four). Paging moves focus to the first worker of the previous/next page of the Agents grid, so more workers than the
/// grid shows stay reachable without shrinking tiles; with a single page it scrolls the pane's own history. One process
/// per key press, no interpreter, and the pass records the size it laid out so the hooks its reshaping fires stay
/// no-ops. Outside a managed workspace, focus cycles the window's panes; view says the pane is not in one.
pub fn key(action: &str, value: &str) -> Result<&'static str, String> {
    let (action, value) = normalize_key(action, value)?;
    let valid = match action {
        "focus" => value == "next" || pane_id(value),
        "view" => matches!(
            value,
            "toggle"
                | "compact"
                | "auto"
                | "workers"
                | "all-workers"
                | "toggle-workers"
                | "page-up"
                | "page-down"
        ),
        _ => return Err("workspace key action must be focus or view".into()),
    };
    if !valid {
        return Err(format!("invalid workspace {action} value"));
    }
    let ambient = std::env::var("TMUX").unwrap_or_default();
    let socket = ambient.rsplitn(3, ',').last().unwrap_or("").to_owned();
    let pane = std::env::var("TMUX_PANE").unwrap_or_default();
    if socket.is_empty() || !pane_id(&pane) {
        return Err("workspace keys run inside MiOS-Tmux (TMUX and TMUX_PANE)".into());
    }
    let tmux = |args: &[&str]| workspace_tmux(&socket, args);
    let merged = mios_resolver::resolve_merged(None, false).map_err(|e| e.to_string())?;
    let str_at = |p: &str| {
        get(&merged, p)
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let ui = context(
        &socket,
        &pane,
        &str_at("terminal.desktop.namespace"),
        &str_at("terminal.desktop.session"),
    )?;
    let marks: Vec<String> = tmux(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{@mios-workspace-head}|#{@mios-workspace-worker}",
    ])?
    .split('|')
    .map(str::to_owned)
    .collect();
    let head = marks
        .iter()
        .find(|m| !m.is_empty())
        .cloned()
        .unwrap_or_default();
    if !pane_id(&head) {
        if action == "focus" {
            tmux(&["select-pane", "-t", &format!("{}.+", ui.window)])?;
            return Ok("plain");
        }
        return Err("This pane is not in a native AI workspace".into());
    }
    let ws = get(&merged, "mcp.tmux.workspace").ok_or("missing [mcp.tmux.workspace]")?;
    let ws_json = workspace_config(&merged, ws)?;
    let start = get(&merged, "terminal.desktop.start_directory")
        .and_then(toml::Value::as_str)
        .filter(|d| Path::new(d).is_dir())
        .unwrap_or("/")
        .to_owned();
    let directory = std::env::current_dir()
        .ok()
        .filter(|d| d.is_absolute() && d.is_dir())
        .and_then(|d| d.to_str().map(str::to_owned))
        .unwrap_or(start);
    let base = json!({
        "workspace": ws_json,
        "adapter": "/usr/libexec/mios/mios-mcp-server",
        "adapter_python": str_at("mcp.python"),
        "human_socket": str_at("terminal.desktop.namespace"),
        "session": ui.session,
        "socket": ui.socket,
        "head": head,
        "directory": directory,
    });
    let send = |action: &str, value: &str| -> Result<Value, String> {
        let mut request = base.clone();
        request["action"] = json!(action);
        match action {
            "focus" => request["target"] = json!(value),
            "view" => request["view"] = json!(value),
            _ => {}
        }
        workspace(&request)
    };
    // One pass at a time per window, shared with the hooks: a key pressed during a hook pass waits for nothing and
    // marks the pass dirty, so the holder reruns with the new view.
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("mios-workspace-hook");
    let key = &super::digest(&format!("{socket}|{}", ui.window))[..24];
    let flight = Flight::acquire(&dir, key)?;
    if let Some(forward) = match value {
        "page-up" => Some(false),
        "page-down" => Some(true),
        _ => None,
    } {
        let state = send("resize", "")?;
        let strings = |v: &Value| -> Vec<String> {
            v.as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let idle: Vec<String> = tmux(&[
            "list-panes",
            "-a",
            "-F",
            "#{pane_id}|#{@mios-workspace-worker}|#{@mios-workspace-reserved}|#{@mios-mcp-owner}",
        ])?
        .lines()
        .filter_map(|row| {
            let f: Vec<&str> = row.split('|').collect();
            (f.len() == 4 && f[1] == head && !f[2].is_empty() && f[3].is_empty())
                .then(|| f[0].to_owned())
        })
        .collect();
        let workers = display_workers(&strings(&state["workers"]), &idle);
        let shown = state["visible_workers"].as_u64().unwrap_or(0) as usize;
        let active = state["active"].as_str().unwrap_or("");
        let Some(target) = page_target(&workers, shown, active, forward) else {
            // One page (or none): behave like the plain keys, scroll this pane's own history.
            if forward {
                if tmux(&["display-message", "-p", "-t", &pane, "#{pane_in_mode}"])? == "1" {
                    tmux(&["send-keys", "-X", "-t", &pane, "page-down"])?;
                }
            } else {
                tmux(&["copy-mode", "-e", "-u", "-t", &pane])?;
            }
            return Ok("history");
        };
        send("focus", &target)?;
    } else {
        send(action, value)?;
    }
    if flight.is_some() {
        let size = tmux(&[
            "display-message",
            "-p",
            "-t",
            &ui.window,
            "#{window_width}|#{window_height}",
        ])?;
        if let Some((w, h)) = size.split_once('|') {
            tmux(&[
                "set-option",
                "-w",
                "-t",
                &ui.window,
                APPLIED_OPTION,
                &applied_key(w, h),
            ])?;
        }
    }
    Ok("applied")
}

/// CLI entry for the workspace keys: an error is shown to the pressing client (display-message), never printed.
pub fn key_main(args: &[String]) -> ! {
    let action = args[1].trim_start_matches("--workspace-");
    let r = match args.get(2) {
        Some(value) if args.len() == 3 => key(action, value),
        _ => Err("usage: mios-agent-relay --workspace-focus next|%N | --workspace-view toggle|compact|auto|workers|toggle-workers|page-up|page-down | --workspace-scroll up|down | --workspace-monitor toggle|full|normal".into()),
    };
    if let Err(e) = r {
        log(&format!("workspace-{action}: {e}"));
        let ambient = std::env::var("TMUX").unwrap_or_default();
        let socket = ambient.rsplitn(3, ',').last().unwrap_or("");
        let pane = std::env::var("TMUX_PANE").unwrap_or_default();
        if !socket.is_empty() && pane_id(&pane) {
            let _ = workspace_tmux(socket, &["display-message", "-t", &pane, "-l", &e]);
        }
    }
    std::process::exit(0)
}

/// CLI entry: never prints (tmux would show it in the pane); failures go to the private hook log.
pub fn main(args: &[String]) -> ! {
    let r = run(
        &args[2],
        args.get(3).map(String::as_str),
        args.get(4).map(String::as_str),
    );
    match r {
        Ok(_) => std::process::exit(0),
        Err(e) => {
            log(&format!(
                "workspace-hook {}: {e}",
                args.get(2).map(String::as_str).unwrap_or("")
            ));
            std::process::exit(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_keys() {
        assert!(pane_id("%12") && !pane_id("%") && !pane_id("@1") && !pane_id("%1a"));
        assert!(window_id("@3") && !window_id("%3"));
        assert_eq!(applied_key("212", "57"), "212x57");
    }

    #[test]
    fn single_flight_coalesces_concurrent_events_into_one_rerun() {
        let d = tempfile::tempdir().unwrap();
        let first = Flight::acquire(d.path(), "w")
            .unwrap()
            .expect("first holds the window");
        for _ in 0..50 {
            assert!(
                Flight::acquire(d.path(), "w").unwrap().is_none(),
                "concurrent events never start a second pass"
            );
        }
        assert!(
            first.take_dirty(),
            "the holder sees one pending rerun for all 50 events"
        );
        assert!(!first.take_dirty(), "and only one");
        drop(first);
        assert!(
            Flight::acquire(d.path(), "w").unwrap().is_some(),
            "released after the pass"
        );
        assert!(
            Flight::acquire(d.path(), "other").unwrap().is_some(),
            "windows are independent"
        );
    }

    #[cfg(unix)]
    #[test]
    fn single_flight_state_is_private_on_unix() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("private-flight");
        let first = Flight::acquire(&dir, "w").unwrap().unwrap();
        assert!(Flight::acquire(&dir, "w").unwrap().is_none());
        for (path, mode) in [
            (dir.clone(), 0o700),
            (dir.join("w.lock"), 0o600),
            (dir.join("w.dirty"), 0o600),
        ] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
        assert!(first.take_dirty());
    }

    #[test]
    fn unknown_event_is_rejected_and_unbound_hooks_do_nothing() {
        assert!(run("bogus", None, None).is_err());
        // SAFETY of the test: TMUX/TMUX_PANE unset -> nothing to bind, no tmux call, no SSOT read
        std::env::remove_var("TMUX");
        std::env::remove_var("TMUX_PANE");
        std::env::remove_var("TMUXOS_HELPER");
        assert_eq!(run("ensure", None, None).unwrap(), "unbound");
    }

    #[test]
    fn workspace_keys_validate_before_touching_tmux() {
        std::env::remove_var("TMUX");
        std::env::remove_var("TMUX_PANE");
        assert!(key("resize", "next").unwrap_err().contains("focus or view"));
        assert!(key("focus", "%1; kill-server")
            .unwrap_err()
            .contains("invalid"));
        assert!(key("view", "portrait").unwrap_err().contains("invalid"));
        // Valid values, but no tmux context: refused before any tmux call or SSOT read.
        assert!(key("focus", "next")
            .unwrap_err()
            .contains("inside MiOS-Tmux"));
        assert!(key("view", "toggle")
            .unwrap_err()
            .contains("inside MiOS-Tmux"));
        assert!(key("view", "workers")
            .unwrap_err()
            .contains("inside MiOS-Tmux"));
        assert!(key("view", "toggle-workers")
            .unwrap_err()
            .contains("inside MiOS-Tmux"));
    }

    #[test]
    fn paging_walks_whole_pages_and_wraps() {
        let w: Vec<String> = (1..=13).map(|i| format!("%{i}")).collect();
        // 13 workers, 12 per page: page 2 opens on the last worker (the page shifts back, relay rule).
        assert_eq!(page_target(&w, 12, "%0", true).as_deref(), Some("%13"));
        assert_eq!(page_target(&w, 12, "%13", true).as_deref(), Some("%1"));
        assert_eq!(page_target(&w, 12, "%1", false).as_deref(), Some("%13"));
        assert_eq!(page_target(&w, 12, "%13", false).as_deref(), Some("%1"));
        let w: Vec<String> = (1..=10).map(|i| format!("%{i}")).collect();
        assert_eq!(page_target(&w, 4, "%1", true).as_deref(), Some("%5"));
        assert_eq!(page_target(&w, 4, "%6", true).as_deref(), Some("%9"));
        assert_eq!(page_target(&w, 4, "%9", true).as_deref(), Some("%1"));
        // Everything fits one page, or nothing is shown: nothing to page.
        assert_eq!(page_target(&w, 10, "%1", true), None);
        assert_eq!(page_target(&w, 0, "%1", true), None);
        assert_eq!(page_target(&[], 4, "%1", true), None);
    }

    #[test]
    fn idle_spawn_reservation_is_not_paged_once_a_worker_exists() {
        let w = vec!["%1".to_string(), "%2".to_string()];
        let idle = vec!["%1".to_string()];
        assert_eq!(display_workers(&w, &idle), vec!["%2".to_string()]);
        assert_eq!(display_workers(&w[..1], &idle), vec!["%1".to_string()]);
    }

    #[test]
    fn scroll_and_monitor_spellings_fold_into_view() {
        assert_eq!(
            normalize_key("scroll", "down").unwrap(),
            ("view", "page-down")
        );
        assert_eq!(
            normalize_key("monitor", "toggle").unwrap(),
            ("view", "toggle-workers")
        );
        assert!(normalize_key("scroll", "sideways").is_err());
        assert!(normalize_key("monitor", "%1").is_err());
        assert_eq!(normalize_key("focus", "next").unwrap(), ("focus", "next"));
        assert!(key("scroll", "sideways").unwrap_err().contains("invalid"));
        std::env::remove_var("TMUX");
        assert!(key("scroll", "up")
            .unwrap_err()
            .contains("inside MiOS-Tmux"));
        assert!(key("view", "page-sideways")
            .unwrap_err()
            .contains("invalid"));
    }

    #[test]
    fn hook_guard_skips_the_spawn_for_an_already_laid_out_window() {
        let g = spawn_guard();
        assert!(
            g.contains(APPLIED_OPTION) && g.contains("#{window_width}x#{window_height}"),
            "{g}"
        );
        assert!(g.starts_with("#{||:") && !g.contains("#["), "{g}");
        assert!(g.contains("@mios-workspace-viewport"), "{g}");
    }
}
