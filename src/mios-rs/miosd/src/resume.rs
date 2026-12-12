// AI-hint: miosd resume: after a logout or a restart the live desktop opens again what was open, on its workspace, floating or tiled, at its size, without asking ([desktop.resume], mios-session-resume.service). `serve` keeps the list in $XDG_STATE_HOME as the desktop changes and, at the first start of a new compositor, opens every app once (its desktop entry, its Flatpak or its command line) and puts each window it shows where its record was. Apps that keep their own windows and tabs (the Portal) open once and restore the rest themselves.
// AI-related: usr/share/mios/mios.toml [desktop.resume], usr/lib/systemd/user/mios-session-resume.service, src/mios-rs/miosd/src/placement.rs, usr/libexec/mios/mios-desktop-launch, usr/share/doc/mios/desktop-resume.md
// AI-functions: Config, Facts, Launch, Window, State, launch_of, record, plan, place_lua, workspace_selector, fresh_desktop, serve, run
//! What was open opens again (`miosd resume`).
//!
//! A window is recorded with how its app was started: the desktop entry the launcher gave it
//! (`GIO_LAUNCHED_DESKTOP_FILE`), the Flatpak whose scope it runs in, or its command line. A window
//! whose process belongs to a service of the user manager is not recorded: it comes back with its unit.
//!
//! A logout closes every window before the compositor ends. A change of which windows are open is
//! therefore kept only after the desktop was still for `settle_ms`; a compositor that ends first, or a
//! stop of the service, keeps the list from before. Sizes and places of windows that stay open are
//! refreshed every `refresh_s`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use toml::Value;

use crate::placement::{addr, lua_str, Hypr};

#[derive(Subcommand, Debug)]
pub enum ResumeCommand {
    /// Open what was open when the desktop starts, then keep the list as it changes
    Serve,
    /// Print the kept list and how each app would be opened, as JSON; opens nothing
    Show,
    /// Print the list the open desktop would be kept as, as JSON; keeps nothing
    Now,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub state: String,
    pub settle: Duration,
    pub refresh: Duration,
    pub start_delay: Duration,
    pub open_timeout: Duration,
    pub launch_gap: Duration,
    pub desktop_launcher: String,
    pub flatpak: Vec<String>,
    pub command: Vec<String>,
}

const CTX: &str = "desktop.resume";

impl Config {
    pub fn from_ssot(doc: &Value) -> Result<Self, String> {
        let t = doc
            .get("desktop")
            .and_then(|d| d.get("resume"))
            .and_then(Value::as_table)
            .ok_or(format!("[{CTX}] is missing"))?;
        let int = |k: &str, hi: i64| {
            t.get(k)
                .and_then(Value::as_integer)
                .filter(|v| (0..=hi).contains(v))
                .map(|v| v as u64)
                .ok_or(format!("{CTX}.{k} must be 0..{hi}"))
        };
        let text = |k: &str| {
            t.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                .map(str::to_owned)
                .ok_or(format!("{CTX}.{k} must be a nonempty string"))
        };
        let words = |k: &str| -> Result<Vec<String>, String> {
            let v: Vec<String> = t
                .get(k)
                .and_then(Value::as_array)
                .ok_or(format!("{CTX}.{k} must be an array of strings"))?
                .iter()
                .map(|w| w.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or(format!("{CTX}.{k} must be an array of strings"))?;
            if v.is_empty() || v.iter().any(String::is_empty) {
                return Err(format!("{CTX}.{k} must name a program"));
            }
            Ok(v)
        };
        let state = text("state")?;
        if Path::new(&state).is_absolute() || state.split('/').any(|p| p == "..") {
            return Err(format!("{CTX}.state must be a path under $XDG_STATE_HOME"));
        }
        let flatpak = words("flatpak")?;
        if !flatpak.iter().any(|w| w == "{app}") {
            return Err(format!("{CTX}.flatpak must carry {{app}}"));
        }
        Ok(Config {
            enabled: t
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or(format!("{CTX}.enabled must be true or false"))?,
            state,
            settle: Duration::from_millis(int("settle_ms", 600_000)?),
            refresh: Duration::from_secs(int("refresh_s", 86_400)?.max(1)),
            start_delay: Duration::from_millis(int("start_delay_ms", 600_000)?),
            open_timeout: Duration::from_secs(int("open_timeout_s", 3_600)?),
            launch_gap: Duration::from_millis(int("launch_gap_ms", 60_000)?),
            desktop_launcher: text("desktop_launcher")?,
            flatpak,
            command: words("command")?,
        })
    }

    pub fn load() -> Result<Self, String> {
        let root = std::env::var_os("MIOS_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let doc = mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?;
        Self::from_ssot(&doc)
    }

    fn state_path(&self) -> PathBuf {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state")
            });
        base.join(&self.state)
    }
}

/// What the process of a window tells about how it was started.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// The cgroup v2 path ("/user.slice/.../app.slice/app-launch-x.scope").
    pub cgroup: String,
    pub desktop_file: Option<String>,
    pub cmdline: Vec<String>,
    /// Its command line is not this desktop's to run again: its environment could not be read (another account's
    /// process), or it runs with a runtime directory other than this desktop's (the compositor of a nested desktop,
    /// which its own command starts, sandboxed and only with the memory it needs).
    pub foreign: bool,
}

impl Facts {
    fn of(pid: i64) -> Option<Facts> {
        if pid <= 0 {
            return None;
        }
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let cgroup = std::fs::read_to_string(proc.join("cgroup"))
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("0::").map(str::to_owned))
            .unwrap_or_default();
        let split = |raw: Vec<u8>| -> Vec<String> {
            raw.split(|b| *b == 0)
                .filter(|w| !w.is_empty())
                .map(|w| String::from_utf8_lossy(w).into_owned())
                .collect()
        };
        let environ = std::fs::read(proc.join("environ")).ok().map(split);
        let var = |name: &str| {
            environ.as_ref().and_then(|vars| {
                vars.iter()
                    .find_map(|kv| kv.strip_prefix(name)?.strip_prefix('=').map(str::to_owned))
            })
        };
        let desktop_file = var("GIO_LAUNCHED_DESKTOP_FILE").filter(|p| Path::new(p).is_absolute());
        let own_runtime = std::env::var("XDG_RUNTIME_DIR").ok();
        let foreign = environ.is_none()
            || var("XDG_RUNTIME_DIR").is_some_and(|dir| Some(&dir) != own_runtime.as_ref());
        let cmdline = split(std::fs::read(proc.join("cmdline")).ok()?);
        Some(Facts {
            cgroup,
            desktop_file,
            cmdline,
            foreign,
        })
    }
}

/// How an app is opened again.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "with", rename_all = "lowercase")]
pub enum Launch {
    Desktop(String),
    Flatpak(String),
    Command(Vec<String>),
}

/// The Flatpak app a scope belongs to: flatpak names it app-flatpak-<id>-<number>.scope.
fn flatpak_app(cgroup: &str) -> Option<String> {
    let leaf = cgroup.rsplit('/').next()?;
    let inner = leaf.strip_prefix("app-flatpak-")?.strip_suffix(".scope")?;
    let (id, number) = inner.rsplit_once('-')?;
    (number.chars().all(|c| c.is_ascii_digit())
        && !number.is_empty()
        && id.split('.').count() >= 2
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)))
    .then(|| id.to_owned())
}

/// How the app of a window opens again; None for a window the user manager's services bring back.
pub fn launch_of(f: &Facts) -> Option<Launch> {
    // Below the user manager (user@<uid>.service), a unit of its own is a service: the window comes back with it.
    let managed = f.cgroup.split('/').skip_while(|p| !p.starts_with("user@"));
    if managed.skip(1).any(|p| p.ends_with(".service")) {
        return None;
    }
    if let Some(file) = &f.desktop_file {
        return Some(Launch::Desktop(file.clone()));
    }
    if let Some(id) = flatpak_app(&f.cgroup) {
        return Some(Launch::Flatpak(id));
    }
    let runnable = f
        .cmdline
        .first()
        .is_some_and(|c| Path::new(c).is_absolute() || !c.is_empty() && !c.contains('/'));
    (!f.foreign && runnable).then(|| Launch::Command(f.cmdline.clone()))
}

/// One window as it was.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub class: String,
    pub title: String,
    pub workspace: String,
    pub floating: bool,
    pub at: [i64; 2],
    pub size: [i64; 2],
    /// 0 none, 1 maximized, 2 fullscreen.
    pub fullscreen: i64,
    pub pinned: bool,
    pub launch: Launch,
}

/// The Hyprland workspace selector of a client's workspace: its number, special:<name> or name:<name>.
pub fn workspace_selector(id: i64, name: &str) -> String {
    if name.starts_with("special:") {
        name.to_owned()
    } else if id > 0 {
        id.to_string()
    } else {
        format!("name:{name}")
    }
}

fn pair(c: &Json, key: &str) -> [i64; 2] {
    let v = c.get(key).and_then(Json::as_array);
    let n = |i: usize| v.and_then(|a| a.get(i)).and_then(Json::as_i64).unwrap_or(0);
    [n(0), n(1)]
}

/// The windows worth opening again, from `j/clients`, in the order the compositor lists them.
pub fn record(clients: &Json, facts: &dyn Fn(i64) -> Option<Facts>) -> Vec<Window> {
    let mut out = Vec::new();
    for c in clients.as_array().into_iter().flatten() {
        if !c.get("mapped").and_then(Json::as_bool).unwrap_or(true) {
            continue;
        }
        let class = c
            .get("initialClass")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| c.get("class").and_then(Json::as_str))
            .unwrap_or("");
        if class.is_empty() {
            continue;
        }
        let pid = c.get("pid").and_then(Json::as_i64).unwrap_or(-1);
        let Some(launch) = facts(pid).as_ref().and_then(launch_of) else {
            continue;
        };
        let ws_id = c
            .pointer("/workspace/id")
            .and_then(Json::as_i64)
            .unwrap_or(0);
        let ws_name = c
            .pointer("/workspace/name")
            .and_then(Json::as_str)
            .unwrap_or("");
        let fullscreen = match c.get("fullscreen") {
            Some(Json::Bool(b)) => i64::from(*b) * 2,
            Some(v) => v.as_i64().unwrap_or(0).clamp(0, 2),
            None => 0,
        };
        out.push(Window {
            class: class.to_owned(),
            title: c
                .get("title")
                .and_then(Json::as_str)
                .unwrap_or("")
                .to_owned(),
            workspace: workspace_selector(ws_id, ws_name),
            floating: c.get("floating").and_then(Json::as_bool).unwrap_or(false),
            at: pair(c, "at"),
            size: pair(c, "size"),
            fullscreen,
            pinned: c.get("pinned").and_then(Json::as_bool).unwrap_or(false),
            launch,
        });
    }
    out
}

/// Each app once, in the order its first window was listed, with the places of all its windows.
pub fn plan(windows: &[Window]) -> Vec<(Launch, Vec<Window>)> {
    let mut out: Vec<(Launch, Vec<Window>)> = Vec::new();
    for w in windows {
        match out.iter_mut().find(|(l, _)| *l == w.launch) {
            Some((_, ws)) => ws.push(w.clone()),
            None => out.push((w.launch.clone(), vec![w.clone()])),
        }
    }
    out
}

/// The program that opens an app again.
pub fn launch_argv(cfg: &Config, launch: &Launch) -> Vec<String> {
    match launch {
        Launch::Desktop(file) => vec![cfg.desktop_launcher.clone(), "launch".into(), file.clone()],
        Launch::Flatpak(id) => cfg.flatpak.iter().map(|w| w.replace("{app}", id)).collect(),
        Launch::Command(argv) => cfg
            .command
            .iter()
            .cloned()
            .chain(argv.iter().cloned())
            .collect(),
    }
}

/// The dispatches that put a window where its record was.
pub fn place_lua(address: &str, w: &Window) -> String {
    let mut lua = format!(
        "local w={}; hl.dispatch(hl.dsp.window.move({{workspace={}, follow=false, window=w}}))",
        lua_str(&format!("address:{}", addr(address))),
        lua_str(&w.workspace)
    );
    lua += &format!(
        "; hl.dispatch(hl.dsp.window.float({{action='{}', window=w}}))",
        if w.floating { "enable" } else { "disable" }
    );
    if w.floating && w.size[0] > 0 && w.size[1] > 0 {
        lua += &format!(
            "; hl.dispatch(hl.dsp.window.resize({{x={}, y={}, window=w}})); hl.dispatch(hl.dsp.window.move({{x={}, y={}, window=w}}))",
            w.size[0], w.size[1], w.at[0], w.at[1]
        );
    }
    if w.floating && w.pinned {
        lua += "; hl.dispatch(hl.dsp.window.pin({window=w, action='enable'}))";
    }
    if w.fullscreen > 0 {
        lua += &format!(
            "; hl.dispatch(hl.dsp.window.fullscreen({{window=w, mode='{}', action='set'}}))",
            if w.fullscreen == 1 {
                "maximized"
            } else {
                "fullscreen"
            }
        );
    }
    lua
}

/// The kept list.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The compositor instance the list was kept in.
    pub instance: String,
    /// The compositor instance the list was last opened in, so a restart of the service opens nothing twice.
    #[serde(default)]
    pub opened_in: String,
    pub windows: Vec<Window>,
}

/// Whether this compositor is a new desktop that should get the kept list.
pub fn fresh_desktop(state: &State, instance: &str) -> bool {
    !state.windows.is_empty() && state.instance != instance && state.opened_in != instance
}

fn read_state(path: &Path) -> State {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_state(path: &Path, state: &State) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let dir = path.parent().ok_or("the state file has no folder")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{}.new", std::process::id()));
    let body = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(&body)
        .and_then(|()| f.sync_all())
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The window set a kept list is about: a change of it waits for the desktop to settle.
fn set_of(windows: &[Window]) -> BTreeSet<(String, Launch)> {
    windows
        .iter()
        .map(|w| (w.class.clone(), w.launch.clone()))
        .collect()
}

/// An event of the compositor that changes which windows are open or where they are.
fn changes_windows(line: &str) -> bool {
    let name = line.split(">>").next().unwrap_or("");
    matches!(
        name,
        "openwindow"
            | "closewindow"
            | "movewindow"
            | "movewindowv2"
            | "changefloatingmode"
            | "fullscreen"
            | "pin"
            | "moveworkspace"
            | "moveworkspacev2"
            | "renameworkspace"
    )
}

/// `openwindow>>ADDRESS,WORKSPACE,CLASS,TITLE`: the address and class of a window that opened.
fn opened(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("openwindow>>")?;
    let mut parts = rest.splitn(4, ',');
    let address = parts.next()?.to_owned();
    let _workspace = parts.next()?;
    let class = parts.next()?.to_owned();
    Some((address, class))
}

fn log(msg: &str) {
    eprintln!("[miosd resume] {msg}");
}

fn events(hypr: &Hypr) -> Result<mpsc::Receiver<Option<String>>, String> {
    let stream = hypr.events()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines() {
            match line {
                Ok(l) => {
                    if tx.send(Some(l)).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(None);
    });
    Ok(rx)
}

fn now_windows(hypr: &Hypr) -> Result<Vec<Window>, String> {
    Ok(record(&hypr.json("clients")?, &Facts::of))
}

fn spawn(argv: &[String]) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    // The launcher returns at once; a scope command stays the app, and is reaped by a thread of its own.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens every app of the kept list once and puts each window it shows where its record was.
fn open_again(
    cfg: &Config,
    hypr: &Hypr,
    rx: &mpsc::Receiver<Option<String>>,
    windows: &[Window],
) -> bool {
    let mut waiting: Vec<Window> = Vec::new();
    for (launch, places) in plan(windows) {
        let argv = launch_argv(cfg, &launch);
        match spawn(&argv) {
            Ok(()) => waiting.extend(places),
            Err(e) => log(&format!("cannot open {launch:?}: {e}")),
        }
        std::thread::sleep(cfg.launch_gap);
    }
    let deadline = Instant::now() + cfg.open_timeout;
    while !waiting.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            let names: BTreeSet<&str> = waiting.iter().map(|w| w.class.as_str()).collect();
            log(&format!("did not show a window in time: {names:?}"));
            break;
        }
        match rx.recv_timeout(left) {
            Ok(Some(line)) => {
                let Some((address, class)) = opened(&line) else {
                    continue;
                };
                if let Some(i) = waiting.iter().position(|w| w.class == class) {
                    let w = waiting.remove(i);
                    if let Err(e) = hypr.eval(&place_lua(&address, &w)) {
                        log(&format!("{class}: {e}"));
                    }
                }
            }
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return false,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
    true
}

fn instance(hypr: &Hypr) -> String {
    hypr.dir()
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn serve(cfg: &Config) -> Result<(), String> {
    if !cfg.enabled {
        log("[desktop.resume].enabled is false; nothing is kept or opened");
        return Ok(());
    }
    let path = cfg.state_path();
    let hypr = Hypr::connect()?;
    let here = instance(&hypr);
    let rx = events(&hypr)?;
    let mut state = read_state(&path);
    if fresh_desktop(&state, &here) {
        state.opened_in = here.clone();
        write_state(&path, &state)?;
        std::thread::sleep(cfg.start_delay);
        log(&format!(
            "opening {} window(s) of the last desktop again",
            state.windows.len()
        ));
        if !open_again(cfg, &hypr, &rx, &state.windows) {
            return Ok(());
        }
    }
    let mut kept = set_of(&state.windows);
    // What opened again is kept once the desktop is still.
    let mut pending: Option<Instant> = (state.opened_in == here).then(Instant::now);
    let mut refreshed = Instant::now();
    loop {
        let wait = pending
            .map(|at| (at + cfg.settle).saturating_duration_since(Instant::now()))
            .unwrap_or(cfg.refresh.saturating_sub(refreshed.elapsed()));
        match rx.recv_timeout(wait) {
            Ok(Some(line)) => {
                if changes_windows(&line) {
                    pending = Some(Instant::now());
                }
                continue;
            }
            // The compositor ended: a logout. What it closed on the way is not kept.
            Ok(None) | Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let settled = pending.is_some_and(|at| at.elapsed() >= cfg.settle);
        let windows = match now_windows(&hypr) {
            Ok(w) => w,
            Err(e) => {
                log(&e);
                pending = None;
                refreshed = Instant::now();
                continue;
            }
        };
        let same = set_of(&windows) == kept;
        if settled || same {
            state.instance = here.clone();
            state.windows = windows;
            kept = set_of(&state.windows);
            if let Err(e) = write_state(&path, &state) {
                log(&e);
            }
        }
        if settled {
            pending = None;
        }
        refreshed = Instant::now();
    }
}

pub fn run(cmd: &ResumeCommand) -> Result<(), String> {
    let cfg = Config::load()?;
    match cmd {
        ResumeCommand::Serve => serve(&cfg),
        ResumeCommand::Show => {
            let state = read_state(&cfg.state_path());
            let apps: Vec<Json> = plan(&state.windows)
                .into_iter()
                .map(|(launch, places)| {
                    serde_json::json!({"open": launch_argv(&cfg, &launch), "windows": places})
                })
                .collect();
            let out = serde_json::json!({"state": cfg.state_path(), "instance": state.instance, "apps": apps});
            println!(
                "{}",
                serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        ResumeCommand::Now => {
            let hypr = Hypr::connect()?;
            let out: BTreeMap<&str, Json> = [(
                "windows",
                serde_json::to_value(now_windows(&hypr)?).map_err(|e| e.to_string())?,
            )]
            .into();
            println!(
                "{}",
                serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
            );
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssot() -> Value {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        ))
        .unwrap();
        toml::from_str(&text).unwrap()
    }

    fn cfg() -> Config {
        Config::from_ssot(&ssot()).unwrap()
    }

    fn facts(cgroup: &str, desktop: Option<&str>, cmd: &[&str]) -> Facts {
        Facts {
            cgroup: cgroup.into(),
            desktop_file: desktop.map(str::to_owned),
            cmdline: cmd.iter().map(|s| s.to_string()).collect(),
            foreign: false,
        }
    }

    const APPS: &str = "/user.slice/user-1000.slice/user@1000.service/app.slice";

    #[test]
    fn the_shipped_settings_are_valid_and_on() {
        let c = cfg();
        assert!(c.enabled);
        assert!(
            c.settle > Duration::ZERO,
            "a logout would be kept as an empty desktop"
        );
        assert!(c.flatpak.iter().any(|w| w == "{app}"));
    }

    #[test]
    fn an_app_opens_again_the_way_it_was_started() {
        let desktop = facts(
            &format!("{APPS}/app-launch-Lbl1c3.scope"),
            Some("/usr/share/applications/mios-portal.desktop"),
            &["/usr/lib/mios/portal/mios-portal", "--profile", "x"],
        );
        assert_eq!(
            launch_of(&desktop),
            Some(Launch::Desktop(
                "/usr/share/applications/mios-portal.desktop".into()
            ))
        );
        let flatpak = facts(
            &format!("{APPS}/app-flatpak-org.gnome.Calculator-81234.scope"),
            None,
            &["/app/bin/gnome-calculator"],
        );
        assert_eq!(
            launch_of(&flatpak),
            Some(Launch::Flatpak("org.gnome.Calculator".into()))
        );
        let keyed = facts(
            "/user.slice/user-1000.slice/session-2756.scope",
            None,
            &["alacritty", "-e", "htop"],
        );
        assert_eq!(
            launch_of(&keyed),
            Some(Launch::Command(vec![
                "alacritty".into(),
                "-e".into(),
                "htop".into()
            ]))
        );
    }

    #[test]
    fn a_window_of_a_service_comes_back_with_its_unit_and_is_not_opened_twice() {
        let ide = facts(
            &format!("{APPS}/mios-ide.service/libpod-payload-8f"),
            None,
            &["/usr/lib/code-server/lib/node"],
        );
        assert_eq!(launch_of(&ide), None);
        let shell = facts(
            "/user.slice/user-1000.slice/user@1000.service/session.slice/mios-shell.service",
            None,
            &["quickshell"],
        );
        assert_eq!(launch_of(&shell), None);
        assert_eq!(
            launch_of(&facts(&format!("{APPS}/x.scope"), None, &["./relative"])),
            None
        );
    }

    #[test]
    fn a_nested_desktop_or_another_accounts_program_is_never_run_again_by_its_command_line() {
        // The compositor of a nested desktop (its own runtime directory) or a program whose environment cannot be
        // read: its command line would start it unsandboxed, past the memory floor, or as the wrong account.
        let nested = Facts {
            foreign: true,
            ..facts(
                &format!("{APPS}/app-launch-Q.scope"),
                None,
                &[
                    "/usr/bin/Hyprland",
                    "--config",
                    "/run/user/1000/md-pip/hyprland.lua",
                ],
            )
        };
        assert_eq!(launch_of(&nested), None);
        let keyed = Facts {
            foreign: true,
            ..facts(
                "/user.slice/user-1000.slice/session-2.scope",
                None,
                &["/usr/sbin/gparted"],
            )
        };
        assert_eq!(launch_of(&keyed), None);
        let bare = Facts {
            foreign: true,
            ..facts(
                "/user.slice/user-1000.slice/session-2.scope",
                None,
                &["Hyprland"],
            )
        };
        assert_eq!(launch_of(&bare), None);
        // Opened from a desktop entry it opens again through that entry, which keeps its own checks.
        let entry = Facts {
            foreign: true,
            ..facts(
                &format!("{APPS}/app-launch-R.scope"),
                Some("/usr/share/applications/mios-pip.desktop"),
                &["/usr/bin/Hyprland"],
            )
        };
        assert_eq!(
            launch_of(&entry),
            Some(Launch::Desktop(
                "/usr/share/applications/mios-pip.desktop".into()
            ))
        );
    }

    fn clients() -> Json {
        serde_json::json!([
            {"address": "0x1", "mapped": true, "class": "mios-portal", "initialClass": "mios-portal", "title": "MiOS",
             "workspace": {"id": 2, "name": "2"}, "floating": false, "at": [0, 0], "size": [1280, 1400], "fullscreen": 0, "pinned": false, "pid": 10},
            {"address": "0x2", "mapped": true, "class": "mios-portal", "initialClass": "mios-portal", "title": "Docs",
             "workspace": {"id": 3, "name": "3"}, "floating": true, "at": [40, 50], "size": [900, 700], "fullscreen": 0, "pinned": false, "pid": 11},
            {"address": "0x3", "mapped": true, "class": "org.gnome.Calculator", "initialClass": "org.gnome.Calculator", "title": "Calc",
             "workspace": {"id": -98, "name": "special:minimized"}, "floating": true, "at": [1, 2], "size": [300, 400], "fullscreen": 0, "pinned": true, "pid": 12},
            {"address": "0x4", "mapped": true, "class": "polkit", "initialClass": "polkit", "title": "Ask",
             "workspace": {"id": 1, "name": "1"}, "floating": true, "at": [1, 2], "size": [3, 4], "fullscreen": 0, "pinned": false, "pid": 13},
            {"address": "0x5", "mapped": false, "class": "hidden", "initialClass": "hidden", "title": "",
             "workspace": {"id": 1, "name": "1"}, "floating": true, "at": [0, 0], "size": [0, 0], "fullscreen": 0, "pinned": false, "pid": 14}
        ])
    }

    fn proc_of(pid: i64) -> Option<Facts> {
        match pid {
            10 | 11 => Some(facts(
                &format!("{APPS}/app-launch-a.scope"),
                Some("/usr/share/applications/mios-portal.desktop"),
                &["/usr/bin/mios-portal"],
            )),
            12 => Some(facts(
                &format!("{APPS}/app-flatpak-org.gnome.Calculator-5.scope"),
                None,
                &["/app/bin/calc"],
            )),
            13 => Some(facts(
                &format!("{APPS}/polkit-agent.service"),
                None,
                &["/usr/libexec/polkit"],
            )),
            _ => Some(facts(
                &format!("{APPS}/app-launch-b.scope"),
                None,
                &["/usr/bin/hidden"],
            )),
        }
    }

    #[test]
    fn the_list_has_every_app_window_with_its_workspace_and_place() {
        let windows = record(&clients(), &proc_of);
        let seen: Vec<(&str, &str, bool)> = windows
            .iter()
            .map(|w| (w.class.as_str(), w.workspace.as_str(), w.floating))
            .collect();
        assert_eq!(
            seen,
            [
                ("mios-portal", "2", false),
                ("mios-portal", "3", true),
                ("org.gnome.Calculator", "special:minimized", true)
            ]
        );
        assert_eq!((windows[1].at, windows[1].size), ([40, 50], [900, 700]));
        assert!(windows[2].pinned);
    }

    #[test]
    fn each_app_opens_once_and_its_windows_go_back_to_their_places() {
        let windows = record(&clients(), &proc_of);
        let apps = plan(&windows);
        assert_eq!(
            apps.len(),
            2,
            "the Portal opens once and restores its two windows itself"
        );
        assert_eq!(apps[0].1.len(), 2);
        let c = cfg();
        assert_eq!(
            launch_argv(&c, &apps[0].0),
            [
                c.desktop_launcher.clone(),
                "launch".into(),
                "/usr/share/applications/mios-portal.desktop".into()
            ]
        );
        assert!(launch_argv(&c, &apps[1].0).contains(&"org.gnome.Calculator".to_string()));
        let cmd = launch_argv(&c, &Launch::Command(vec!["alacritty".into()]));
        assert_eq!(cmd.last().map(String::as_str), Some("alacritty"));
        assert_eq!(
            cmd[..c.command.len()],
            c.command[..],
            "a command line opens in a scope of its own"
        );
    }

    #[test]
    fn a_window_is_put_on_its_workspace_floating_or_tiled_at_its_size() {
        let windows = record(&clients(), &proc_of);
        let tiled = place_lua("0x1", &windows[0]);
        assert!(tiled.contains("local w='address:0x1'"), "{tiled}");
        assert!(tiled.contains("workspace='2', follow=false"), "{tiled}");
        assert!(tiled.contains("float({action='disable'"), "{tiled}");
        assert!(!tiled.contains("resize"), "{tiled}");
        let floating = place_lua("2", &windows[1]);
        assert!(
            floating.contains("'address:0x2'") && floating.contains("float({action='enable'"),
            "{floating}"
        );
        assert!(
            floating.contains("resize({x=900, y=700") && floating.contains("move({x=40, y=50"),
            "{floating}"
        );
        let pinned = place_lua("0x3", &windows[2]);
        assert!(
            pinned.contains("workspace='special:minimized'")
                && pinned.contains("pin({window=w, action='enable'})"),
            "{pinned}"
        );
        let mut full = windows[0].clone();
        full.fullscreen = 2;
        assert!(place_lua("0x1", &full).contains("mode='fullscreen', action='set'"));
    }

    #[test]
    fn workspaces_are_named_the_way_hyprland_selects_them() {
        assert_eq!(workspace_selector(4, "4"), "4");
        assert_eq!(
            workspace_selector(-98, "special:minimized"),
            "special:minimized"
        );
        assert_eq!(workspace_selector(-1337, "music"), "name:music");
    }

    #[test]
    fn only_a_new_desktop_opens_the_list_and_only_once() {
        let state = State {
            instance: "old".into(),
            opened_in: String::new(),
            windows: record(&clients(), &proc_of),
        };
        assert!(
            fresh_desktop(&state, "new"),
            "a login after a logout or a restart"
        );
        assert!(
            !fresh_desktop(&state, "old"),
            "a restart of the service in the same desktop"
        );
        let opened = State {
            opened_in: "new".into(),
            ..state.clone()
        };
        assert!(
            !fresh_desktop(&opened, "new"),
            "a restart of the service while it opens"
        );
        assert!(!fresh_desktop(&State::default(), "new"));
    }

    #[test]
    fn a_logout_closing_windows_is_not_a_change_that_is_kept_at_once() {
        assert!(changes_windows("closewindow>>55aa"));
        assert!(changes_windows("openwindow>>55aa,2,kitty,t"));
        assert!(!changes_windows("activewindow>>kitty,t"));
        assert_eq!(
            opened("openwindow>>55aa,2,kitty,a,b"),
            Some(("55aa".into(), "kitty".into()))
        );
        let windows = record(&clients(), &proc_of);
        assert_ne!(
            set_of(&windows),
            set_of(&windows[..1]),
            "a closed window changes the set"
        );
        let mut moved = windows.clone();
        moved[1].at = [0, 0];
        assert_eq!(
            set_of(&windows),
            set_of(&moved),
            "a moved window is refreshed without waiting"
        );
    }

    #[test]
    fn the_list_is_kept_privately_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mios/session.json");
        let state = State {
            instance: "a".into(),
            opened_in: "b".into(),
            windows: record(&clients(), &proc_of),
        };
        write_state(&path, &state).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(read_state(&path), state);
        assert_eq!(read_state(&dir.path().join("none")), State::default());
    }

    #[test]
    fn a_flatpak_scope_is_read_only_when_it_has_that_shape() {
        assert_eq!(
            flatpak_app("/a/app-flatpak-com.example.App-12.scope").as_deref(),
            Some("com.example.App")
        );
        assert_eq!(flatpak_app("/a/app-flatpak-noDot-12.scope"), None);
        assert_eq!(flatpak_app("/a/app-flatpak-com.example.App-x.scope"), None);
        assert_eq!(flatpak_app("/a/app-launch-1.scope"), None);
    }
}
