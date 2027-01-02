// AI-hint: Isolated native MiOS desktop sessions for many uses: a parent PiP/window (default), a whole attached output for a second local user, the parent's remote display output (RDP/VNC), or a Hypr3D room window; per-session seat/user identity, private tmux namespace and assigned evdev nodes bound into its namespace.
// AI-related: desktop.nested, tools/native/mios-gen/src/nested_devices.rs, Quickshell Nested.qml, mios-pip-gravity, global_bindings, remote.rdp.virtual_output, render_hyprland::toggle_3d
use crate::nested_devices::{self as devices, Device};
use crate::nested_headless as headless;
use serde_json::{json, Value as Json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[cfg(unix)]
use std::{
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{symlink, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
};
use toml::Value;

/// Symbolic links (the session runtime link and the user fragment links) are made with the Unix call; a Windows link
/// needs a privilege and a file-or-directory kind, so off Unix this fails naming the link.
#[cfg(not(unix))]
fn symlink<P: AsRef<Path>, Q: AsRef<Path>>(original: P, link: Q) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "linking {} to {} needs a Unix host",
            link.as_ref().display(),
            original.as_ref().display()
        ),
    ))
}

/// Launch targets. pip/window/side-by-side embed the session in a parent window; output fills an attached parent
/// output (a second local user); remote fills the parent's remote display output (served by the existing RDP/VNC
/// path); hypr3d places the session as a window of the parent's Hypr3D room. headless has no parent at all: a desktop
/// without a screen for a remote connection (wl_screenless.rs), which no output, pointer or window of another session sees.
pub const TARGETS: [&str; 7] = [
    "pip",
    "window",
    "side-by-side",
    "output",
    "remote",
    "hypr3d",
    "headless",
];

/// The fit scale for a viewport: the largest-fitting scale for the logical width x height, clamped, then the nearest
/// multiple of 1/120 (Wayland fractional scale) whose logical size is whole in both axes, so the compositor never
/// substitutes a scale of its own. A zoomed session under a compositor that takes any scale keeps the exact 1/120 step.
/// "native" shows the desktop at the host's own size: the session's pixels per logical host pixel (`density`) are then its
/// scale, so a dense canvas makes the picture finer and not smaller.
/// Shared by the projection and its test.
const NESTED_SCALE_LUA: &str = r#"
-- aquamarine-mios-density.patch gives the output a physical size of 1/96 inch per logical host pixel, which Lua reads in
-- whole millimetres; without the patch there is none.
local function nested_density(m)
 local mm = (m.physical_width or 0) + (m.physical_height or 0)
 if mm <= 0 then return 1 end
 local k = math.floor((m.width+m.height) / ((mm+1)*96/25.4) * 120 + 0.5)
 return math.max(0.1, math.min(8, k/120))
end
local function nested_scale(w,h,density)
 local zoom = nested_fit.zoom or 1
 local s = (density or 1) * zoom
 if nested_fit.mode == 'fit' then s = math.min(w/nested_fit.w, h/nested_fit.h) * zoom
 elseif zoom == 1 then return s end
 s = math.max(nested_fit.min, math.min(nested_fit.max, s))
 local k = math.floor(s*120+0.5)
 if nested_fit.any and zoom ~= 1 then return k/120 end
 local lo, hi = math.ceil(nested_fit.min*120), math.floor(nested_fit.max*120)
 for d = 0, 240 do
  for _, c in ipairs({k-d, k+d}) do
   if c >= lo and c <= hi and (w*120) % c == 0 and (h*120) % c == 0 then return c/120 end
  end
 end
 return 1
end
"#;
fn shell_arg(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn command(v: &Value, key: &str) -> Result<String, String> {
    let a = v
        .get(key)
        .and_then(Value::as_array)
        .filter(|v| !v.is_empty())
        .ok_or(format!("desktop.nested.{key} must be nonempty argv"))?;
    a.iter()
        .map(|s| {
            s.as_str()
                .filter(|s| !s.chars().any(char::is_control))
                .map(shell_arg)
                .ok_or(format!("invalid desktop.nested.{key} argument"))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|v| v.join(" "))
}
/// [desktop.nested] scale_mode ("fit" | "native"), scale_min and scale_max (0.1..=8, min <= max).
fn nested_scaling(n: &Value) -> Result<(String, f64, f64), String> {
    let mode = n.get("scale_mode").and_then(Value::as_str).unwrap_or("fit");
    if !["fit", "native"].contains(&mode) {
        return Err("desktop.nested.scale_mode must be fit or native".into());
    }
    let f = |k: &str, d: f64| -> Result<f64, String> {
        let v = match n.get(k) {
            None => d,
            Some(Value::Float(f)) => *f,
            Some(Value::Integer(i)) => *i as f64,
            _ => return Err(format!("desktop.nested.{k} must be a number")),
        };
        if (0.1..=8.0).contains(&v) {
            Ok(v)
        } else {
            Err(format!("desktop.nested.{k} must be 0.1..8"))
        }
    };
    let (lo, hi) = (f("scale_min", 0.25)?, f("scale_max", 2.0)?);
    if lo > hi {
        return Err("desktop.nested.scale_min must not exceed scale_max".into());
    }
    Ok((mode.to_owned(), lo, hi))
}
/// The scale mode a target uses: [desktop.nested.targets.<target>].scale_mode, else [desktop.nested].scale_mode.
pub fn target_scale_mode(n: &Value, target: &str) -> Result<String, String> {
    let base = nested_scaling(n)?.0;
    match n
        .get("targets")
        .and_then(|t| t.get(target))
        .and_then(|t| t.get("scale_mode"))
    {
        None => Ok(base),
        Some(Value::String(s)) if ["fit", "native"].contains(&s.as_str()) => Ok(s.clone()),
        Some(_) => Err(format!(
            "desktop.nested.targets.{target}.scale_mode must be fit or native"
        )),
    }
}
fn number(v: &Value, key: &str) -> Result<i64, String> {
    v.get(key)
        .and_then(Value::as_integer)
        .filter(|n| (320..=8192).contains(n))
        .ok_or(format!("desktop.nested.{key} must be 320..8192"))
}
/// The Lua configuration of a desktop without a screen: the desktop's own projection with its whole shell. Only the
/// startup differs -- it must not touch the user manager, which belongs to the live session -- and the outputs, which
/// the remote client sizes.
pub fn project_headless(data: &Value) -> Result<String, String> {
    let n = &data["desktop"]["nested"];
    let t = headless_table(n)?;
    let output = opt_str(t.get("output"), "desktop.nested.targets.headless.output")?
        .filter(|s| s.starts_with("HEADLESS-") && mios_service_core::remote_avail::plain_name(s))
        .ok_or("desktop.nested.targets.headless.output must be a plain HEADLESS-* name")?;
    let (width, height) = (number(n, "width")?, number(n, "height")?);
    let mut d = data.clone();
    // The display takes the size of the remote client, and with client_scale also the policy's scale for that screen.
    let client_scale = t
        .get("client_scale")
        .and_then(Value::as_bool)
        .ok_or("desktop.nested.targets.headless.client_scale must be a boolean")?;
    if let Some(sc) = d
        .get_mut("desktop")
        .and_then(|v| v.get_mut("scaling"))
        .and_then(Value::as_table_mut)
    {
        let origins = if client_scale {
            vec![Value::String("remote".into())]
        } else {
            vec![]
        };
        sc.insert("apply_to".into(), Value::Array(origins));
    }
    let h = d
        .get_mut("desktop")
        .and_then(|v| v.get_mut("hyprland"))
        .and_then(Value::as_table_mut)
        .ok_or("desktop.hyprland missing")?;
    h.insert("startup".into(), Value::Array(vec![]));
    h.insert("shutdown".into(), Value::Array(vec![]));
    h.insert("monitors".into(), Value::Table(Default::default()));
    h.insert(
        "monitor".into(),
        toml::toml! {output="" mode="preferred" position="auto" scale=1}.into(),
    );
    let config = h
        .get_mut("config")
        .and_then(Value::as_table_mut)
        .ok_or("desktop.hyprland.config missing")?;
    for (section, key, value) in [
        ("cursor", "no_hardware_cursors", Value::Integer(1)),
        ("cursor", "default_monitor", Value::String(String::new())),
        ("misc", "disable_watchdog_warning", Value::Boolean(true)),
    ] {
        config
            .entry(section)
            .or_insert_with(|| Value::Table(Default::default()))
            .as_table_mut()
            .ok_or(format!("desktop.hyprland.config.{section} must be a table"))?
            .insert(key.into(), value);
    }
    let mut out = crate::render::render_hyprland::project(&d)?;
    // The launcher adds the display once the compositor runs; the window its parent expects shows nothing from then on. A
    // reload of this file keeps the size the remote client chose.
    out += &format!(
        "\n-- A desktop without a screen ([desktop.nested.targets.headless]).\nlocal desk = hl.get_monitor({name})\nhl.monitor({{output={name},mode=desk and (desk.width..'x'..desk.height) or '{width}x{height}',position='0x0',scale=desk and desk.scale or 1}})\nif desk then hl.monitor({{output='WAYLAND-1',disabled=true}}) end\n",
        name = lua_str(output)
    );
    Ok(out)
}
pub fn headless_table(n: &Value) -> Result<&Value, String> {
    n.get("targets")
        .and_then(|t| t.get("headless"))
        .filter(|t| t.is_table())
        .ok_or("desktop.nested.targets.headless missing".into())
}
/// The nested compositor's Lua configuration; `scale_mode` overrides [desktop.nested].scale_mode (a launch target's own).
pub fn project_for(data: &Value, scale_mode: Option<&str>) -> Result<String, String> {
    let n = &data["desktop"]["nested"];
    let (width, height) = (number(n, "width")?, number(n, "height")?);
    let mut d = data.clone();
    d["desktop"]["hyprland"]["placement"]["enabled"] = Value::Boolean(false);
    // The session owns its output scale (fit/zoom below); the global automatic scale policy must not re-apply its own.
    if let Some(sc) = d
        .get_mut("desktop")
        .and_then(|v| v.get_mut("scaling"))
        .and_then(Value::as_table_mut)
    {
        sc.insert("apply_to".into(), Value::Array(vec![]));
    }
    let h = d
        .get_mut("desktop")
        .and_then(|v| v.get_mut("hyprland"))
        .and_then(Value::as_table_mut)
        .ok_or("desktop.hyprland missing")?;
    h.insert("startup".into(), Value::Array(vec![]));
    h.insert("shutdown".into(), Value::Array(vec![]));
    h.insert("monitors".into(), Value::Table(Default::default()));
    h.insert(
        "monitor".into(),
        toml::toml! {output="" mode="preferred" position="auto" scale=1}.into(),
    );
    h["config"]["cursor"]["no_hardware_cursors"] = Value::Integer(1);
    if let Some(c) = h["config"].get_mut("cursor").and_then(Value::as_table_mut) {
        c.remove("default_monitor");
    }
    let mut out = crate::render::render_hyprland::project(&d)?;
    // An independent QML entry point prevents --any-display from addressing the operator's shell.
    let shell = n
        .get("shell_entry")
        .and_then(Value::as_str)
        .filter(|s| Path::new(s).is_absolute() && !s.chars().any(char::is_control))
        .ok_or("desktop.nested.shell_entry must be an absolute path")?;
    out = out.replace("/usr/share/mios/quickshell/Config.qml", shell);
    // A Wayland backend configure changes the output size without rebuilding its
    // workspace workarea. Keep the native monitor rule on the actual host viewport;
    // its prop refresh then recalculates tiled clients, without an initial-mode reset.
    // scale_mode "fit" keeps the session's logical desktop at width x height whatever the viewport (a PiP shows the
    // whole desktop scaled down, an enlarged window scales it up); "native" maps viewport pixels 1:1.
    let (mut mode, smin, smax) = nested_scaling(n)?;
    if let Some(m) = scale_mode {
        if !["fit", "native"].contains(&m) {
            return Err(format!("nested scale mode {m:?} must be fit or native"));
        }
        mode = m.to_owned();
    }
    let zstep = data
        .get("desktop")
        .and_then(|d| d.get("scaling"))
        .and_then(|s| s.get("session_step"))
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
        .filter(|v| *v > 0.0 && *v <= 1.0)
        .unwrap_or(0.125);
    let any = mios_resolver::scale::any_scale(data);
    out+=&format!("local nested_fit={{mode='{mode}',w={width},h={height},min={smin},max={smax},zoom=1,zstep={zstep},any={any}}}\n");
    out += r#"
local nested_modes = {}
"#;
    out += NESTED_SCALE_LUA;
    out += r#"
local function nested_reflow()
 for _,m in ipairs(hl.get_monitors()) do
  local mode, density = string.format('%dx%d',m.width,m.height), nested_density(m)
  local seen = mode..'@'..density
  if m.width > 0 and m.height > 0 and nested_modes[m.name] ~= seen then
   nested_modes[m.name] = seen
   hl.monitor({output=m.name,mode=mode,position=m.x..'x'..m.y,scale=nested_scale(m.width,m.height,density),transform=m.transform})
  end
 end
end
hl.on('monitor.layout_changed', nested_reflow)
-- `mios-gen session-scale` in the parent zooms this session when its window is focused (global SUPER+CTRL +/-/0/wheel).
-- Every press reaches the next scale the output accepts in that direction: on a small viewport valid scales are
-- sparse, so the zoom keeps stepping until the effective scale actually changes (or the range ends).
function mios_nested_zoom(dir)
 local m = hl.get_monitors()[1]
 if dir ~= 'up' and dir ~= 'down' then nested_fit.zoom = 1
 elseif m and m.width > 0 and m.height > 0 then
  local density = nested_density(m)
  local cur = nested_scale(m.width, m.height, density)
  local z = nested_fit.zoom or 1
  for _ = 1, 64 do
   z = z + (dir == 'up' and nested_fit.zstep or -nested_fit.zstep)
   if z < 0.05 or z > 8 then break end
   nested_fit.zoom = z
   local s = nested_scale(m.width, m.height, density)
   if (dir == 'up' and s > cur + 1e-9) or (dir == 'down' and s < cur - 1e-9) then break end
  end
 end
 nested_modes = {}
 nested_reflow()
end
"#;
    let resize_poll = n
        .get("resize_poll_ms")
        .and_then(Value::as_integer)
        .filter(|v| (20..=5000).contains(v))
        .ok_or("desktop.nested.resize_poll_ms must be 20..5000")?;
    out += &format!("hl.timer(nested_reflow,{{timeout={resize_poll},type='repeat'}})\n");
    let terminal = command(n, "terminal_argv")?;
    // The parent's placement service must never execute inside this compositor.
    out = out.replace("/usr/bin/miosd placement toggle", "/usr/bin/true");

    out+=&format!("\n-- Native nested output and child processes; no user-manager imports or unit starts.\nhl.on('hyprland.start',function()\n for _,m in ipairs(hl.get_monitors()) do hl.monitor({{output=m.name,mode='{width}x{height}@60',position='0x0',scale=1}}) end\n hl.exec_cmd({})\nend)\n",serde_json::to_string(&terminal).unwrap());
    Ok(out)
}
#[cfg(unix)]
fn ipc(rt: &Path, sig: &str, cmd: &str) -> Result<String, String> {
    let mut s = UnixStream::connect(rt.join("hypr").join(sig).join(".socket.sock"))
        .map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    s.write_all(cmd.as_bytes()).map_err(|e| e.to_string())?;
    let mut out = String::new();
    s.read_to_string(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}
/// Hyprland's request socket is a Unix socket: off Unix every request fails naming it.
#[cfg(not(unix))]
fn ipc(rt: &Path, sig: &str, _cmd: &str) -> Result<String, String> {
    Err(format!(
        "Hyprland IPC {} is a Unix socket and needs a Unix host",
        rt.join("hypr").join(sig).join(".socket.sock").display()
    ))
}
/// A Lua eval that must succeed: Hyprland answers "ok", anything else is its error text.
fn eval(rt: &Path, sig: &str, code: &str) -> Result<(), String> {
    let r = ipc(rt, sig, &format!("/eval {code}"))?;
    if r.trim() == "ok" {
        Ok(())
    } else {
        Err(r.trim().to_owned())
    }
}
fn lua_str(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}
/// The parent's event socket: a Unix stream socket. No other host has one, so there the type is uninhabited.
#[cfg(unix)]
type EventStream = UnixStream;
#[cfg(not(unix))]
type EventStream = std::convert::Infallible;
// A window-list snapshot is not a close request: temporary IPC failures,
// workspace changes or compositor reconfiguration must not kill a desktop.
// Subscribe after proving the new parent's identity, so old events from a
// recycled address cannot become a close request for this launch.
#[derive(Default)]
struct ParentEvents {
    stream: Option<EventStream>,
    pending: Vec<u8>,
}
/// What the parent's event socket has now (it is non-blocking).
#[cfg(unix)]
fn read_events(stream: &mut EventStream, buf: &mut [u8]) -> std::io::Result<usize> {
    stream.read(buf)
}
#[cfg(not(unix))]
fn read_events(stream: &mut EventStream, _buf: &mut [u8]) -> std::io::Result<usize> {
    match *stream {}
}
impl ParentEvents {
    #[cfg(unix)]
    fn connect(rt: &Path, sig: &str) -> Self {
        let stream = UnixStream::connect(rt.join("hypr").join(sig).join(".socket2.sock"))
            .ok()
            .and_then(|s| s.set_nonblocking(true).ok().map(|_| s));
        Self {
            stream,
            pending: Vec::new(),
        }
    }
    /// Off Unix there is no event socket to subscribe to: the watcher is the one a failed connect leaves on Unix (no
    /// stream, so it never reports a close and the session ends with its compositor).
    #[cfg(not(unix))]
    fn connect(_rt: &Path, _sig: &str) -> Self {
        Self::default()
    }
    fn feed(&mut self, bytes: &[u8], address: &str) -> bool {
        self.pending.extend_from_slice(bytes);
        let expected = address.strip_prefix("0x").unwrap_or(address);
        let mut closed = false;
        while let Some(end) = self.pending.iter().position(|b| *b == b'\n') {
            closed |= std::str::from_utf8(&self.pending[..end])
                .ok()
                .and_then(|line| line.strip_prefix("closewindow>>"))
                .is_some_and(|value| value.strip_prefix("0x").unwrap_or(value) == expected);
            self.pending.drain(..=end);
        }
        if self.pending.len() > 65536 {
            self.pending.clear();
        } // bounded malformed event, never evidence of a close
        closed
    }
    fn closed(&mut self, address: &str) -> bool {
        let mut buf = [0u8; 4096];
        loop {
            let Some(stream) = self.stream.as_mut() else {
                return false;
            };
            match read_events(stream, &mut buf) {
                Ok(0) => {
                    self.stream = None;
                    return false;
                }
                Ok(n) => {
                    if self.feed(&buf[..n], address) {
                        return true;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return false,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.stream = None;
                    return false;
                }
            }
        }
    }
}
/// The nested XWayland's listening socket as a DISPLAY value usable outside the sandbox ("unix:<dir>/X<n>").
fn x11_socket(dir: &Path) -> Option<String> {
    let mut n: Vec<(u32, PathBuf)> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let d = name.strip_prefix('X')?;
            d.parse::<u32>().ok().map(|v| (v, e.path()))
        })
        .collect();
    n.sort();
    n.first().map(|(_, p)| format!("unix:{}", p.display()))
}
/// The session runtime and, when that had to move (see session_runtime), the link left at the usual place in the parent.
struct OwnedDir(PathBuf, Option<PathBuf>);
impl Drop for OwnedDir {
    fn drop(&mut self) {
        if let Some(l) = &self.1 {
            let _ = fs::remove_file(l);
        }
        // A session helper still exiting (the shell's state writers run `mkdir -p` + rename) can recreate the runtime just
        // after it is removed: watch it for a bounded grace period and remove it again if it comes back.
        let _ = headless::clear(&self.0);
        let end = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < end {
            thread::sleep(Duration::from_millis(100));
            if self.0.exists() {
                let _ = headless::clear(&self.0);
            }
        }
    }
}

/// A UNIX socket path holds at most 107 bytes. The session's compositor listens at <runtime>/hypr/<signature>/.socket2.sock
/// (a signature is under 40 bytes) and its tmux at <runtime>/tmux/tmux-<uid>/<socket>, so a session inside a nested
/// session must not live under that session's own runtime. Returns (runtime, link): the runtime is
/// <parent>/mios-nested-desktop-<pid> when that keeps every socket in budget, else the same name under the outermost
/// runtime (the parent path minus its nested-session components), with a link at <parent>/mios-nested-desktop-<pid> so
/// the parent's tools (session-scale, tests) still find the session there.
pub fn session_runtime(parent: &Path, pid: u32) -> (PathBuf, Option<PathBuf>) {
    const BUDGET: usize = 107 - "/hypr/".len() - 40 - "/.socket2.sock".len();
    let name = format!("mios-nested-desktop-{pid}");
    let near = parent.join(&name);
    if near.as_os_str().len() <= BUDGET {
        return (near, None);
    }
    let mut base = parent;
    while base
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("mios-nested-desktop-"))
    {
        match base.parent() {
            Some(p) => base = p,
            None => break,
        }
    }
    (base.join(&name), Some(near))
}

/// Command-line choices; each unset field falls back to the seat preset, then [desktop.nested].
#[derive(Debug, Default, Clone)]
pub struct Options {
    pub target: Option<String>,
    pub output: Option<String>,
    pub seat: Option<String>,
    pub user: Option<String>,
    pub devices: Vec<String>,
    pub no_devices: bool,
    pub plan: bool,
    pub list_devices: bool,
    pub list_sessions: bool,
    pub return_controller: bool,
}

/// The resolved launch: identity, target and the device specs (resolved to nodes later, against the host).
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub target: String,
    pub output: Option<String>,
    pub seat: String,
    pub user: String,
    pub specs: Vec<String>,
    pub scale_mode: String,
    pub tmux_socket: String,
    pub terminal_session: String,
}

fn opt_str<'a>(v: Option<&'a Value>, key: &str) -> Result<Option<&'a str>, String> {
    match v {
        None => Ok(None),
        Some(Value::String(s)) if !s.chars().any(char::is_control) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("{key} must be a string")),
    }
}
fn ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
pub fn plan(data: &Value, o: &Options) -> Result<Plan, String> {
    let n = &data["desktop"]["nested"];
    let headless = o.target.as_deref() == Some("headless");
    let seat = match o.seat.as_deref() {
        Some(s) => s.to_owned(),
        None if headless => opt_str(
            headless_table(n)?.get("seat"),
            "desktop.nested.targets.headless.seat",
        )?
        .unwrap_or("")
        .to_owned(),
        None => opt_str(n.get("seat"), "desktop.nested.seat")?
            .unwrap_or("")
            .to_owned(),
    };
    if headless && seat.is_empty() {
        return Err("a desktop without a screen needs a seat label: --seat or desktop.nested.targets.headless.seat".into());
    }
    if !seat.is_empty() && !devices::valid_seat(&seat) {
        return Err(format!(
            "seat {seat:?} must be 1..32 of a-z, 0-9 and '-' (not leading)"
        ));
    }
    let preset = if seat.is_empty() {
        None
    } else {
        n.get("seats").and_then(|s| s.get(&seat))
    };
    if let Some(p) = preset {
        if !p.is_table() {
            return Err(format!("desktop.nested.seats.{seat} must be a table"));
        }
    }
    let pk = |k: &str| format!("desktop.nested.seats.{seat}.{k}");
    let target = match o.target.as_deref() {
        Some(t) => t.to_owned(),
        None => match opt_str(preset.and_then(|p| p.get("target")), &pk("target"))? {
            Some(t) => t.to_owned(),
            None => n
                .get("launch_layout")
                .and_then(Value::as_str)
                .ok_or("nested launch_layout missing")?
                .to_owned(),
        },
    };
    if !TARGETS.contains(&target.as_str()) {
        return Err(format!(
            "nested target {target:?} must be one of {}",
            TARGETS.join(", ")
        ));
    }
    // A preset's output belongs to the targets that use one: a CLI target change (e.g. the preset's output seat opened
    // in the room for once) drops it instead of refusing; an explicit --output on such a target is still an error.
    let uses_output = ["output", "remote"].contains(&target.as_str());
    let preset_output = opt_str(preset.and_then(|p| p.get("output")), &pk("output"))?
        .filter(|_| uses_output)
        .map(str::to_owned);
    let output = match o.output.as_deref() {
        Some(v) => Some(v.to_owned()),
        None => preset_output.or_else(|| {
            if target == "output" {
                n.get("targets")
                    .and_then(|t| t.get("output"))
                    .and_then(|t| t.get("output"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            } else {
                None
            }
        }),
    }
    .filter(|s| !s.is_empty());
    if let Some(out) = &output {
        if out.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
            return Err(format!("output name {out:?} is not valid"));
        }
        if !uses_output {
            return Err(format!(
                "--output applies to the output and remote targets, not {target}"
            ));
        }
    }
    if target == "output" && output.is_none() {
        return Err("the output target needs an output: --output NAME, desktop.nested.seats.<seat>.output or desktop.nested.targets.output.output".into());
    }
    let user = match o.user.as_deref() {
        Some(u) => u.to_owned(),
        None => opt_str(preset.and_then(|p| p.get("user")), &pk("user"))?
            .map(str::to_owned)
            .or_else(|| {
                n.get("user_label")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| seat.clone()),
    };
    if user.len() > 64 || user.chars().any(char::is_control) {
        return Err("user label must be at most 64 printable characters".into());
    }
    let pol = devices::Policy::from_ssot(n)?;
    let specs = if o.no_devices {
        Vec::new()
    } else if !o.devices.is_empty() {
        o.devices.clone()
    } else if let Some(d) = preset.and_then(|p| p.get("devices")) {
        d.as_array()
            .ok_or(format!("{} must be an array", pk("devices")))?
            .iter()
            .map(|s| {
                s.as_str()
                    .map(str::to_owned)
                    .ok_or(format!("{} entries must be strings", pk("devices")))
            })
            .collect::<Result<_, _>>()?
    } else {
        pol.default.clone()
    };
    if specs.iter().any(|s| s == "virtual-pad") && seat.is_empty() {
        return Err("the virtual-pad device needs a seat label (--seat): the input bridge names a session's pad after its seat".into());
    }
    let base_socket = n
        .get("tmux_socket_name")
        .and_then(Value::as_str)
        .ok_or("nested tmux_socket_name missing")?;
    let terminal_session = n
        .get("terminal_session")
        .and_then(Value::as_str)
        .ok_or("nested terminal_session missing")?
        .to_owned();
    let tmux_socket = if seat.is_empty() {
        base_socket.to_owned()
    } else {
        format!("{base_socket}-{seat}")
    };
    if ![tmux_socket.as_str(), terminal_session.as_str()]
        .iter()
        .all(|s| ident(s))
    {
        return Err("nested terminal identifiers must be sanitized".into());
    }
    Ok(Plan {
        scale_mode: target_scale_mode(n, &target)?,
        target,
        output,
        seat,
        user,
        specs,
        tmux_socket,
        terminal_session,
    })
}

/// A parent output by exact name, else the first output whose name starts with one of `prefixes`.
pub fn pick_output<'a>(
    monitors: &'a Json,
    names: &[String],
    prefixes: &[String],
) -> Option<&'a Json> {
    let list = monitors.as_array()?;
    let usable = |m: &&Json| {
        m["width"].as_i64().unwrap_or(0) > 0
            && m["height"].as_i64().unwrap_or(0) > 0
            && !m["disabled"].as_bool().unwrap_or(false)
    };
    names
        .iter()
        .find_map(|n| {
            list.iter()
                .filter(usable)
                .find(|m| m["name"].as_str() == Some(n.as_str()))
        })
        .or_else(|| {
            prefixes.iter().find_map(|p| {
                list.iter().filter(usable).find(|m| {
                    m["name"]
                        .as_str()
                        .is_some_and(|s| s.starts_with(p.as_str()))
                })
            })
        })
}
fn strs(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
/// The remote display output the existing remote path serves: an explicit name, else remote.rdp.virtual_output, the
/// [desktop.nested.targets.remote] outputs, then its output_prefixes. Waits up to wait_ms for a client to attach.
fn remote_output(
    data: &Value,
    rt: &Path,
    sig: &str,
    explicit: Option<&str>,
) -> Result<Json, String> {
    let r = &data["desktop"]["nested"]["targets"]["remote"];
    let mut names: Vec<String> = explicit.map(|s| vec![s.to_owned()]).unwrap_or_default();
    if explicit.is_none() {
        names.extend(
            data["remote"]["rdp"]["virtual_output"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        );
        names.extend(strs(r.get("outputs")));
    }
    let prefixes = if explicit.is_none() {
        strs(r.get("output_prefixes"))
    } else {
        Vec::new()
    };
    let wait = r
        .get("wait_ms")
        .and_then(Value::as_integer)
        .filter(|v| (0..=600000).contains(v))
        .ok_or("desktop.nested.targets.remote.wait_ms must be 0..600000")? as u64;
    let end = Instant::now() + Duration::from_millis(wait);
    loop {
        let monitors: Json =
            serde_json::from_str(&ipc(rt, sig, "j/monitors")?).map_err(|e| e.to_string())?;
        if let Some(m) = pick_output(&monitors, &names, &prefixes) {
            return Ok(m.clone());
        }
        if Instant::now() >= end {
            let have: Vec<&str> = monitors
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["name"].as_str())
                .collect();
            return Err(format!("no remote display output is attached (looked for {names:?}, prefixes {prefixes:?}; outputs: {have:?}); connect a remote client first or raise desktop.nested.targets.remote.wait_ms"));
        }
        thread::sleep(Duration::from_millis(250));
    }
}
fn host_output(rt: &Path, sig: &str, name: &str) -> Result<Json, String> {
    let monitors: Json =
        serde_json::from_str(&ipc(rt, sig, "j/monitors")?).map_err(|e| e.to_string())?;
    pick_output(&monitors, &[name.to_owned()], &[])
        .cloned()
        .ok_or_else(|| {
            format!(
                "parent output {name:?} is not attached (outputs: {:?})",
                monitors
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|m| m["name"].as_str())
                    .collect::<Vec<_>>()
            )
        })
}
/// Room-window geometry: the session's logical width x height (its fit scale is then 1: one texel per parent pixel)
/// clamped into the output's work area minus the shell edge margin, centred in it.
pub fn room_box(m: &Json, width: f64, height: f64, edge: f64) -> (f64, f64, f64, f64) {
    let num = |k: &str| m[k].as_f64().unwrap_or(0.0);
    let scale = num("scale").max(0.1);
    let r = |i: usize| m["reserved"][i].as_f64().unwrap_or(0.0);
    let (aw, ah) = (
        (num("width") / scale - r(0) - r(2) - 2.0 * edge).max(1.0),
        (num("height") / scale - r(1) - r(3) - 2.0 * edge).max(1.0),
    );
    let k = (aw / width).min(ah / height).min(1.0);
    let (w, h) = ((width * k).floor().max(1.0), (height * k).floor().max(1.0));
    (
        num("x") + r(0) + edge + ((aw - w) / 2.0).floor(),
        num("y") + r(1) + edge + ((ah - h) / 2.0).floor(),
        w,
        h,
    )
}
fn private_files(n: &Value) -> Result<Vec<PathBuf>, String> {
    strs(n.get("private_files")).into_iter().map(PathBuf::from).map(|p|if p.is_absolute()&&p.file_name().is_some()&&!p.starts_with("/dev")&&!p.starts_with("/proc")&&p.components().all(|c|!matches!(c,std::path::Component::ParentDir)){Ok(p)}else{Err(format!("desktop.nested.private_files entry {} must be an absolute file path outside /dev and /proc",p.display()))}).collect()
}

/// The host's legacy Hypr3D controller packet (mios-inputd legacy_pad_state_path); it is replaced by rename several times
/// a second, so only a private /tmp isolates a session from it for good.
const LEGACY_PAD: &str = "/tmp/mios-hypr3d-pad.bin";
/// [desktop.nested].private_tmp: "always" | "seat" (a labelled seat gets a private /tmp, the unlabelled development
/// session keeps the shared one) | "never".
pub fn private_tmp(n: &Value, seat: &str) -> Result<bool, String> {
    match n.get("private_tmp").and_then(Value::as_str) {
        Some("always") => Ok(true),
        Some("seat") | None => Ok(!seat.is_empty()),
        Some("never") => Ok(false),
        _ => Err("desktop.nested.private_tmp must be always, seat or never".into()),
    }
}
/// bwrap's `Unable to remount destination` race: a bind over a file the host replaces by rename between bwrap's
/// bind and its read-only remount. Only that early failure is retried (bounded); any other exit is the caller's.
pub fn bwrap_bind_race(log: &str) -> bool {
    log.contains("bwrap: Can't bind mount") && log.contains("Unable to remount destination")
}
fn spawn_sandboxed(
    log: &Path,
    mut make: impl FnMut() -> Command,
) -> Result<std::process::Child, String> {
    for attempt in 1..=4 {
        let f = fs::File::create(log).map_err(|e| e.to_string())?;
        let mut child = make()
            .stdout(Stdio::from(f.try_clone().map_err(|e| e.to_string())?))
            .stderr(Stdio::from(f))
            .spawn()
            .map_err(|e| e.to_string())?;
        let end = Instant::now() + Duration::from_millis(300);
        while Instant::now() < end {
            if child.try_wait().map_err(|e| e.to_string())?.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        if attempt < 4
            && child.try_wait().map_err(|e| e.to_string())?.is_some()
            && bwrap_bind_race(&fs::read_to_string(log).unwrap_or_default())
        {
            continue;
        }
        return Ok(child);
    }
    unreachable!()
}

/// The session's user-tier fragment: its own tmux namespace, and how its terminal enters it. With
/// [desktop.nested].selector the terminal drops to the TUI session selector (instances, TUIs, apps) of that namespace
/// (tailnet nodes only with selector_tailnet); without it, straight into terminal_session.
pub fn user_patch(
    n: &Value,
    socket_name: &str,
    terminal_session: &str,
    socket_root: &str,
) -> Result<Value, String> {
    let flag = |k: &str, d: bool| -> Result<bool, String> {
        match n.get(k) {
            None => Ok(d),
            Some(Value::Boolean(b)) => Ok(*b),
            Some(_) => Err(format!("desktop.nested.{k} must be a boolean")),
        }
    };
    let selector = flag("selector", false)?;
    let mut patch = Value::Table(
        toml::toml! { [terminal.desktop] namespace=socket_name session=terminal_session socket_root=socket_root default_action="terminal" [terminal.sessions] selector=selector new_session_name=terminal_session },
    );
    if selector && !flag("selector_tailnet", false)? {
        if let Some(t) = patch
            .get_mut("terminal")
            .and_then(|t| t.get_mut("sessions"))
            .and_then(Value::as_table_mut)
        {
            t.insert("node_os".into(), Value::Array(Vec::new()));
        }
    }
    Ok(patch)
}

/// Touch clients cannot hover. Leave the per-output mobile layout policy intact.
fn apply_headless_window_controls(patch: &mut Value, target: &str, seat: &str) {
    if target == "headless" && seat == "remote" {
        let desktop = toml::toml! {
            [hyprland.hyprbars.config]
            reveal_on = "always"
        };
        patch
            .as_table_mut()
            .expect("session patch is a table")
            .insert("desktop".into(), Value::Table(desktop));
    }
}

#[test]
fn window_controls_reveal_on_headless_desktop_only() {
    let mut p = Value::Table(toml::Table::new());
    let baseline = p.clone();
    apply_headless_window_controls(&mut p, "output", "remote");
    apply_headless_window_controls(&mut p, "headless", "other");
    assert_eq!(p, baseline);
    apply_headless_window_controls(&mut p, "headless", "remote");
    assert!(p["desktop"].get("mobile").is_none());
    assert_eq!(
        p["desktop"]["hyprland"]["hyprbars"]["config"]["reveal_on"].as_str(),
        Some("always")
    );
}

fn list_devices(data: &Value, rt: &Path) -> Result<Json, String> {
    list_devices_with_host(data, rt, &devices::host())
}

fn list_devices_with_host(
    data: &Value,
    rt: &Path,
    host: &devices::Host<'_>,
) -> Result<Json, String> {
    let pol = devices::Policy::from_ssot(&data["desktop"]["nested"])?;
    let sessions = devices::live_sessions(&rt.join(&pol.registry_dir), false);
    let mut out = Vec::new();
    let mut nodes: Vec<String> = fs::read_dir(host.dev)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("event"))
        .collect();
    nodes.sort_by_key(|n| {
        n.trim_start_matches("event")
            .parse::<u64>()
            .unwrap_or(u64::MAX)
    });
    let open = devices::Policy {
        allow_kinds: devices::KINDS.iter().map(|s| s.to_string()).collect(),
        allow_virtual: true,
        ..pol
    };
    for n in nodes {
        let path = host.dev.join(&n);
        let owner = sessions
            .iter()
            .find(|(_, s)| {
                s["devices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|d| d["path"].as_str() == Some(&path.to_string_lossy()))
            })
            .map(|(_, s)| s["seat"].clone());
        match devices::resolve_one(host, &path.to_string_lossy(), "", &open) {
            Ok(d) => {
                let mut j = d.to_json();
                j["assigned_to"] = owner.unwrap_or(Json::Null);
                out.push(j);
            }
            Err(e) => out.push(json!({"path":path,"error":e})),
        }
    }
    Ok(Json::Array(out))
}

/// Start the linux-dmabuf feedback proxy at `sock` in front of the parent's `display`, announcing render node `rdev`.
#[cfg(unix)]
fn render_proxy(sock: &Path, display: &Path, rdev: u64) -> Result<(), String> {
    let listener =
        UnixListener::bind(sock).map_err(|e| format!("render proxy {}: {e}", sock.display()))?;
    let rw = std::sync::Arc::new(crate::wl_device_proxy::Rewrite {
        rdev,
        linear_only: true,
        devices_rewritten: Default::default(),
        tables_filtered: Default::default(),
    });
    crate::wl_device_proxy::serve(listener, display.to_path_buf(), rw);
    Ok(())
}

/// The proxy passes Wayland fds (SCM_RIGHTS) over Unix sockets: off Unix it cannot start.
#[cfg(not(unix))]
fn render_proxy(sock: &Path, _display: &Path, _rdev: u64) -> Result<(), String> {
    Err(format!(
        "render proxy {}: the linux-dmabuf feedback proxy passes fds over Unix sockets and needs a Unix host",
        sock.display()
    ))
}

/// The owner uid of `path` (tmux names its socket directory tmux-<uid>).
#[cfg(unix)]
fn owner_uid(path: &Path) -> Result<u32, String> {
    Ok(fs::metadata(path).map_err(|e| e.to_string())?.uid())
}

/// File owner uids are Unix metadata.
#[cfg(not(unix))]
fn owner_uid(path: &Path) -> Result<u32, String> {
    Err(format!(
        "{}: the tmux socket directory is named by the owner's Unix uid, which needs a Unix host",
        path.display()
    ))
}

/// The continuing launcher's control socket: a Unix socket whose peers are authenticated by SO_PEERCRED. No other host
/// has one, so there the type is uninhabited.
#[cfg(unix)]
type ControlListener = UnixListener;
#[cfg(not(unix))]
type ControlListener = std::convert::Infallible;

/// Bind the control socket non-blocking and 0600; a session whose socket cannot be bound runs on without it (warned).
#[cfg(unix)]
fn bind_control(path: &Path) -> Option<ControlListener> {
    match UnixListener::bind(path) {
        Ok(l) => {
            let _ = l.set_nonblocking(true);
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
            Some(l)
        }
        Err(e) => {
            eprintln!(
                "warning: cannot bind control socket {}: {e}",
                path.display()
            );
            None
        }
    }
}

/// Off Unix the socket cannot be bound: the same warning and outcome as a failed bind on Unix.
#[cfg(not(unix))]
fn bind_control(path: &Path) -> Option<ControlListener> {
    eprintln!(
        "warning: cannot bind control socket {}: a Unix socket authenticated by peer credentials needs a Unix host",
        path.display()
    );
    None
}

/// Serve one pending control connection, if any.
#[cfg(unix)]
fn serve_control(
    l: &ControlListener,
    claim: &mut devices::Claim,
    registry: &Path,
    parent: &Path,
    owned: &Path,
) {
    if let Ok((stream, _)) = l.accept() {
        let _ = handle_control_connection(stream, claim, registry, parent, owned);
    }
}

#[cfg(not(unix))]
fn serve_control(
    l: &ControlListener,
    _claim: &mut devices::Claim,
    _registry: &Path,
    _parent: &Path,
    _owned: &Path,
) {
    match *l {}
}

// Local window targets can run on any Wayland desktop. Host-output routing
// and Hypr3D room integration require the parent compositor API.
fn parent_signature(target: &str, signature: Option<String>) -> Result<Option<String>, String> {
    let signature = signature.filter(|s| !s.trim().is_empty());
    if signature.is_none() && !["pip", "window", "side-by-side", "headless"].contains(&target) {
        return Err(format!(
            "nested target {target} requires a parent Hyprland compositor"
        ));
    }
    Ok(signature)
}

pub fn run(root: &Path, dry_run: bool, o: &Options) -> Result<(), String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let n = &data["desktop"]["nested"];
    let parent = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR missing")?);
    let policy = devices::Policy::from_ssot(n)?;
    let registry = parent.join(&policy.registry_dir);
    if o.list_devices {
        println!("{}", list_devices(&data, &parent)?);
        return Ok(());
    }
    if o.list_sessions {
        println!(
            "{}",
            Json::Array(
                devices::live_sessions(&registry, false)
                    .into_iter()
                    .map(|(_, j)| j)
                    .collect()
            )
        );
        return Ok(());
    }
    if o.return_controller {
        let resp = return_controller(&parent, &registry, o)?;
        println!("{resp}");
        return Ok(());
    }
    let plan = plan(&data, o)?;
    let desk = (plan.target == "headless")
        .then(|| headless::Desk::from_ssot(&data))
        .transpose()?;
    let config = if desk.is_some() {
        project_headless(&data)?
    } else {
        project_for(&data, Some(&plan.scale_mode))?
    };
    if dry_run {
        print!("{config}");
        return Ok(());
    }
    let assigned: Vec<Device> =
        devices::resolve(&devices::host(), &plan.specs, &plan.seat, &policy)?;
    // Render node: [desktop.nested].render_node ("auto" = the running hardware profile's nested_render). The parent's
    // MIOS_DESKTOP_HARDWARE_PROFILE export names the running profile; the boot entry is the fallback.
    let gpus = crate::gpu_topology::inventory(&crate::gpu_topology::host());
    let profile = crate::gpu_topology::running_profile(
        &data,
        env::var("MIOS_DESKTOP_HARDWARE_PROFILE").ok().as_deref(),
        &fs::read_to_string("/proc/cmdline").unwrap_or_default(),
    )?;
    let render = crate::gpu_topology::nested_render(&data, root, &profile, &gpus)?;
    let (render_env, render_unset) = render.env();
    if o.plan {
        println!(
            "{}",
            json!({"target":plan.target,"output":plan.output,"seat":plan.seat,"user":plan.user,"scale_mode":plan.scale_mode,"tmux_socket_name":plan.tmux_socket,"terminal_session":plan.terminal_session,"devices":assigned.iter().map(Device::to_json).collect::<Vec<_>>(),"render":render.to_json()})
        );
        return Ok(());
    }
    // Memory admission before anything starts: a nested session must not push the host into the OOM killer.
    let mut admission = crate::mem_admit::Policy::from_ssot(&data)?;
    if let Some(d) = &desk {
        admission.min_available_mb = d.min_available_mb;
        admission.wait_timeout_s = 0;
    }
    crate::mem_admit::admit(
        &admission,
        Path::new("/proc/meminfo"),
        true,
        "nested-session",
    )?;
    // A desktop without a screen has no parent, whatever session this was started from.
    let inherited = env::var("HYPRLAND_INSTANCE_SIGNATURE").ok();
    let signature = parent_signature(&plan.target, inherited.filter(|_| desk.is_none()))?;
    let display = match env::var("WAYLAND_DISPLAY") {
        _ if desk.is_some() => String::new(),
        Ok(d) => d,
        Err(_) => return Err("parent Wayland display missing".into()),
    };
    let display = if Path::new(&display).is_absolute() {
        PathBuf::from(display)
    } else {
        parent.join(display)
    };
    // Preflight in the parent before anything starts: a missing output or room leaves nothing behind.
    let target_output: Option<Json> = match plan.target.as_str() {
        "output" => Some(host_output(
            &parent,
            signature
                .as_deref()
                .ok_or("parent Hyprland compositor missing")?,
            plan.output.as_deref().unwrap_or_default(),
        )?),
        "remote" => Some(remote_output(
            &data,
            &parent,
            signature
                .as_deref()
                .ok_or("parent Hyprland compositor missing")?,
            plan.output.as_deref(),
        )?),
        _ => None,
    };
    let room = &n["targets"]["hypr3d"];
    let open_room = room
        .get("open_room")
        .and_then(Value::as_bool)
        .ok_or("desktop.nested.targets.hypr3d.open_room must be a boolean")?;
    if plan.target == "hypr3d" && !open_room {
        eval(
            &parent,
            signature
                .as_deref()
                .ok_or("parent Hyprland compositor missing")?,
            "assert(hl.plugin.hypr3d and hl.plugin.hypr3d.active(), 'the Hypr3D room is not open in the parent (desktop.nested.targets.hypr3d.open_room is false)')",
        )?;
    }
    let me = std::process::id();
    let mut claim = devices::Claim::take(
        &registry,
        &plan.seat,
        &assigned,
        policy.exclusive,
        json!({"state":"starting","target":plan.target,"user":plan.user,"parent_runtime":parent,"parent_instance":signature}),
    )?;
    let (runtime, link) = match &desk {
        // One name per seat, so a remote server knows the desktop's sockets before it runs. The claim above is the only
        // holder of the seat: what is still there was left by one that crashed.
        Some(_) => (headless::runtime(&parent, &plan.seat), None),
        None => session_runtime(&parent, me),
    };
    if desk.is_some() {
        headless::clear(&runtime)?;
    }
    fs::create_dir(&runtime).map_err(|e| e.to_string())?;
    let mut owned = OwnedDir(runtime, None);
    devices::set_mode(&owned.0, 0o700).map_err(|e| e.to_string())?;
    if let Some(l) = link {
        symlink(&owned.0, &l).map_err(|e| format!("nested runtime link {}: {e}", l.display()))?;
        owned.1 = Some(l);
    }
    let user = mios_resolver::user_toml_path(Some(root));
    let old_fragments = env::var_os("MIOS_USER_TOML_D")
        .map(PathBuf::from)
        .unwrap_or_else(|| user.parent().unwrap_or(Path::new(".")).join("mios.d"));
    let fragments = owned.0.join("mios.d");
    fs::create_dir(&fragments).map_err(|e| e.to_string())?;
    let mut names = Vec::new();
    if old_fragments.is_dir() {
        for entry in fs::read_dir(&old_fragments).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.path().is_file() && entry.path().extension().is_some_and(|v| v == "toml") {
                let name = entry.file_name();
                symlink(
                    fs::canonicalize(entry.path()).map_err(|e| e.to_string())?,
                    fragments.join(&name),
                )
                .map_err(|e| e.to_string())?;
                names.push(name);
            }
        }
    }
    names.sort();
    let last = names
        .last()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "mios".into());
    let (socket_name, terminal_session) =
        (plan.tmux_socket.as_str(), plan.terminal_session.as_str());
    let tmux_root = owned.0.join("tmux");
    fs::create_dir(&tmux_root).map_err(|e| e.to_string())?;
    let socket_root_text = tmux_root.to_string_lossy();
    let mut patch = user_patch(n, socket_name, terminal_session, &socket_root_text)?;
    apply_headless_window_controls(&mut patch, &plan.target, &plan.seat);
    fs::write(
        fragments.join(format!("{last}-mios-nested.toml")),
        toml::to_string(&patch).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let focused: Json = match signature.as_deref() {
        Some(sig) => serde_json::from_str(&ipc(&parent, sig, "j/activewindow")?)
            .map_err(|e| e.to_string())?,
        None => Json::Null,
    };
    let input = owned.0.join("input");
    fs::create_dir(&input).map_err(|e| e.to_string())?;
    // Mask real evdev nodes in this process tree and expose only the assigned nodes. A private /tmp (labelled seats by
    // default) isolates every plugin state file and the legacy room packet as a whole; with the shared /tmp, those get a
    // per-file mask instead (a mask over a file the host replaces by rename is detached by that rename, see private_tmp).
    let mut sandbox: Vec<String> = [
        "--die-with-parent",
        "--bind",
        "/",
        "/",
        "--dev-bind",
        "/dev",
        "/dev",
    ]
    .map(String::from)
    .to_vec();
    // XWayland: inside bwrap's user namespace the host's root-owned /tmp/.X11-unix reads as uid 65534 and Hyprland refuses
    // it ("Failed to find a suitable socket for XWayland"), so a nested session had no X11 at all (no Steam/Proton/Wine/
    // SDL-X11 game). With the shared /tmp an owned 0700 directory takes its place in this process tree only (display numbers
    // stay unique through the shared /tmp/.X<n>-lock files); a private /tmp carries its own owned .X11-unix. Clients outside
    // the tree use session.json "x11_display" (DISPLAY=unix:<socket>).
    let (tmp, x11) = if private_tmp(n, &plan.seat)? {
        let t = owned.0.join("tmp");
        fs::create_dir(&t).map_err(|e| e.to_string())?;
        devices::set_mode(&t, 0o700).map_err(|e| e.to_string())?;
        let x = t.join(".X11-unix");
        fs::create_dir(&x).map_err(|e| e.to_string())?;
        devices::set_mode(&x, 0o1777).map_err(|e| e.to_string())?;
        sandbox.extend([
            "--bind".into(),
            t.to_string_lossy().into_owned(),
            "/tmp".into(),
        ]);
        (Some(t), x)
    } else {
        let x = owned.0.join("x11");
        fs::create_dir(&x).map_err(|e| e.to_string())?;
        devices::set_mode(&x, 0o700).map_err(|e| e.to_string())?;
        sandbox.extend(["--ro-bind", "/dev/null", LEGACY_PAD].map(String::from));
        sandbox.extend([
            "--bind".into(),
            x.to_string_lossy().into_owned(),
            "/tmp/.X11-unix".into(),
        ]);
        (None, x)
    };
    let private = owned.0.join("private");
    fs::create_dir(&private).map_err(|e| e.to_string())?;
    for (i, p) in private_files(n)?.iter().enumerate() {
        if tmp.is_some() && p.starts_with("/tmp") {
            continue;
        }
        let copy = private.join(format!("{i}-{}", p.file_name().unwrap().to_string_lossy()));
        fs::write(&copy, b"").map_err(|e| e.to_string())?;
        sandbox.extend([
            "--bind".into(),
            copy.to_string_lossy().into_owned(),
            p.to_string_lossy().into_owned(),
        ]);
    }
    sandbox.extend(devices::bind_args(&input, &assigned)?);
    // Aquamarine's Wayland backend opens the linux-dmabuf main device the parent announces. For a chosen node the
    // compositor reaches the parent through a proxy that announces that node (and LINEAR-only formats, the layout both
    // GPUs share); its shell and clients then follow the nested compositor's own main device.
    let without_screen = match &desk {
        Some(_) => Some(headless::Running::start(
            &owned.0,
            &render,
            &gpus,
            (number(n, "width")? as u32, number(n, "height")? as u32),
        )?),
        None => None,
    };
    let parent_display = match render.rdev() {
        _ if desk.is_some() => owned.0.join("parent-wayland"),
        Some(rdev) => {
            let sock = owned.0.join("parent-wayland");
            render_proxy(&sock, &display, rdev)?;
            sock
        }
        None => display.clone(),
    };
    let device_list = assigned
        .iter()
        .flat_map(|d| d.nodes())
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    let identity = [
        ("MIOS_NESTED_SEAT", plan.seat.as_str()),
        ("MIOS_NESTED_USER", plan.user.as_str()),
        ("MIOS_NESTED_TARGET", plan.target.as_str()),
        ("MIOS_NESTED_DEVICES", device_list.as_str()),
    ];
    let path = owned.0.join("hyprland.lua");
    fs::write(&path, config).map_err(|e| e.to_string())?;
    // The session's compositor ([desktop.nested].compositor): the installed Hyprland, or a patched candidate build under test.
    let compositor = n
        .get("compositor")
        .and_then(Value::as_str)
        .unwrap_or("/usr/bin/Hyprland");
    if !Path::new(compositor).is_absolute()
        || compositor.chars().any(char::is_control)
        || !Path::new(compositor).is_file()
    {
        return Err(format!("desktop.nested.compositor {compositor} must be an absolute path to a compositor binary"));
    }
    // A desktop without a screen is a whole desktop: sudo, the lock screen and containers need programs that may gain
    // privileges, which a sandbox forbids. It opens no input device and its runtime, bus and display are its own.
    let program = |name: &str| {
        if desk.is_some() {
            let mut c = Command::new("setpriv");
            c.args(["--pdeathsig", "TERM", "--", name]);
            c
        } else {
            let mut c = Command::new("bwrap");
            c.args(&sandbox).args(["--", name]);
            c
        }
    };
    let own_env = desk
        .as_ref()
        .map(|d| d.env(&owned.0, &plan.seat))
        .unwrap_or_default();
    let mut child = spawn_sandboxed(&owned.0.join("desktop.log"), || {
        let mut c = program(compositor);
        c.arg("--config")
            .arg(&path)
            .envs(identity)
            .env("MIOS_USER_TOML", &user)
            .env("MIOS_USER_TOML_D", &fragments)
            .env("XDG_RUNTIME_DIR", &owned.0)
            .env("WAYLAND_DISPLAY", &parent_display)
            .env("AQ_DRM_DEVICES", "/dev/null")
            .env("WLR_DRM_DEVICES", "/dev/null")
            .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
            .env_remove("DISPLAY")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        for k in &render_unset {
            c.env_remove(k);
        }
        c.envs(render_env.iter().map(|(k, v)| (k, v)));
        c.envs(own_env.iter().map(|(k, v)| (k, v)));
        c
    })?;
    let mut shell_child = None;
    let result = (|| {
        let mut selected = None;
        // A busy machine takes its time; a compositor that ended is noticed at once.
        let end = Instant::now() + Duration::from_secs(45);
        while Instant::now() < end {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                return Err(format!(
                    "nested compositor exited {status}; inspect {}",
                    owned.0.join("desktop.log").display()
                ));
            }
            let out = Command::new("hyprctl")
                .args(["-j", "instances"])
                .env("XDG_RUNTIME_DIR", &owned.0)
                .output()
                .map_err(|e| e.to_string())?;
            if let Ok(v) = serde_json::from_slice::<Json>(&out.stdout) {
                if let Some(inst) = v.as_array().and_then(|v| v.first()) {
                    selected = Some(inst.clone());
                    break;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        let inst = selected.ok_or("nested compositor did not become ready")?;
        let pid = inst["pid"].as_u64().ok_or("nested PID missing")?;
        // Through the render proxy the parent sees this process as the window's client (SO_PEERCRED of the proxy socket).
        let wpid = if parent_display != display {
            u64::from(me)
        } else {
            pid
        };
        let shell_path = match &desk {
            Some(d) => d.shell_entry.as_str(),
            None => n["shell_entry"]
                .as_str()
                .ok_or("nested shell entry missing")?,
        };
        let (isig, iwl) = (
            inst["instance"]
                .as_str()
                .ok_or("nested signature missing")?,
            inst["wl_socket"].as_str().ok_or("nested display missing")?,
        );
        // The session's own names for its display, for everything that starts from here on.
        let session_env = |c: &mut Command| {
            c.envs(identity)
                .env("MIOS_USER_TOML", &user)
                .env("MIOS_USER_TOML_D", &fragments)
                .env("XDG_RUNTIME_DIR", &owned.0)
                .env("HYPRLAND_INSTANCE_SIGNATURE", isig)
                .env("WAYLAND_DISPLAY", iwl)
                .env("QT_QPA_PLATFORM", "wayland")
                .env(
                    "MIOS_NESTED_RESIZE_POLL_MS",
                    n["resize_poll_ms"].as_integer().unwrap_or(100).to_string(),
                )
                .env("PIPEWIRE_RUNTIME_DIR", &parent)
                .env_remove("DISPLAY")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE");
            for k in &render_unset {
                c.env_remove(k);
            }
            c.envs(render_env.iter().map(|(k, v)| (k, v)));
            c.envs(own_env.iter().map(|(k, v)| (k, v)));
        };
        if let (Some(d), Some(r)) = (&desk, &without_screen) {
            // A starting compositor answers late on a busy machine; a second request for the same name is refused.
            let end = Instant::now() + Duration::from_secs(30);
            // A display without a size is one the graphics device cannot draw (a device without dumb buffers or a GPU).
            let drawn = |m: String| {
                serde_json::from_str::<Json>(&m).is_ok_and(|m| {
                    let has = |m: &Json| m["name"] == *d.output && m["width"].as_u64() > Some(0);
                    m.as_array().is_some_and(|m| m.iter().any(has))
                })
            };
            while !ipc(&owned.0, isig, "j/monitors").is_ok_and(drawn) {
                if Instant::now() > end {
                    return Err(format!(
                        "{} shows nothing: this machine's graphics device cannot draw a desktop",
                        d.output
                    ));
                }
                let _ = ipc(
                    &owned.0,
                    isig,
                    &format!("output create headless {}", d.output),
                );
                thread::sleep(Duration::from_millis(100));
            }
            eval(
                &owned.0,
                isig,
                "hl.monitor({output='WAYLAND-1',disabled=true})",
            )?;
            r.programs(d, &owned.0, &session_env)?;
        }
        shell_child = Some(spawn_sandboxed(&owned.0.join("shell.log"), || {
            let mut c = program("quickshell");
            c.args(["--no-duplicate", "--path", shell_path]);
            session_env(&mut c);
            c
        })?);

        let layout = plan.target.as_str();
        let mut room_window = false;
        let parent_window = if let Some(signature) = signature.as_deref() {
            let mut target = None;
            for _ in 0..100 {
                let v: Json = serde_json::from_str(&ipc(&parent, signature, "j/clients")?)
                    .map_err(|e| e.to_string())?;
                if let Some(w) = v
                    .as_array()
                    .and_then(|v| v.iter().find(|w| w["pid"].as_u64() == Some(wpid)))
                {
                    target = Some(w.clone());
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            let w = target.ok_or("parent could not identify the owned nested output")?;
            let address = w["address"].as_str().ok_or("nested address missing")?;
            let stable = w["stableId"].as_str().ok_or("nested stable id missing")?;
            let edge = data["theme"]["shell"]["edge_margin_px"]
                .as_float()
                .or_else(|| {
                    data["theme"]["shell"]["edge_margin_px"]
                        .as_integer()
                        .map(|n| n as f64)
                })
                .ok_or("global edge margin missing")?;
            if layout == "pip" {
                let pip = Command::new("/usr/bin/mios-pip-gravity")
                    .args([
                        "on",
                        "--window",
                        address,
                        "--pid",
                        &wpid.to_string(),
                        "--stable-id",
                        stable,
                    ])
                    .status()
                    .map_err(|e| e.to_string())?;
                if !pip.success() {
                    return Err("nested PiP adoption failed".into());
                }
            } else {
                let mut code=format!("local w=nil;for _,v in ipairs(hl.get_windows()) do if v.address=={} then w=v end end;if not w or w.pid~={wpid} or w.stable_id~=tonumber({},16) then error('nested identity changed',0) end;local target={};{}hl.dispatch(hl.dsp.window.tag({{window=target,tag='+mios-pip-disabled'}}));",lua_str(address),lua_str(stable),lua_str(&format!("address:{address}")),
    // Unpin only a pinned window: Hyprland answers a pin change on a window that cannot be pinned with a warning.
    if w["pinned"].as_bool().unwrap_or(false){"hl.dispatch(hl.dsp.window.pin({window=target,action='disable'}));"}else{""});
                let monitors: Json = serde_json::from_str(&ipc(&parent, signature, "j/monitors")?)
                    .map_err(|e| e.to_string())?;
                let own = monitors
                    .as_array()
                    .and_then(|v| v.iter().find(|m| m["id"] == w["monitor"]))
                    .ok_or("nested parent monitor missing")?;
                match layout {
                    "side-by-side" => {
                        let m = own;
                        let num = |k: &str| m[k].as_f64().unwrap_or(0.0);
                        let scale = num("scale").max(0.1);
                        let reserved = |i: usize| m["reserved"][i].as_f64().unwrap_or(0.0);
                        let width = (num("width") / scale / 2.0 - 2.0 * edge).max(1.0);
                        let height =
                            (num("height") / scale - reserved(1) - reserved(3) - 2.0 * edge)
                                .max(1.0);
                        code+=&format!("hl.dispatch(hl.dsp.window.resize({{window=target,x={width},y={height},exact=true}}));hl.dispatch(hl.dsp.window.move({{window=target,x={},y={}}}));",num("x")+num("width")/scale/2.0+edge,num("y")+reserved(1)+edge);
                    }
                    "output" | "remote" => {
                        let name = target_output
                            .as_ref()
                            .and_then(|m| m["name"].as_str())
                            .ok_or("target output missing")?;
                        code+=&format!("hl.dispatch(hl.dsp.window.move({{monitor={},window=target}}));hl.dispatch(hl.dsp.window.fullscreen({{window=target,mode='fullscreen',action='set'}}));",lua_str(name));
                    }
                    "hypr3d" => {
                        let (x, y, bw, bh) = room_box(
                            own,
                            number(n, "width")? as f64,
                            number(n, "height")? as f64,
                            edge,
                        );
                        code+=&format!("hl.dispatch(hl.dsp.window.resize({{window=target,x={bw},y={bh},exact=true}}));hl.dispatch(hl.dsp.window.move({{window=target,x={x},y={y}}}));");
                    }
                    _ => {}
                }
                eval(&parent, signature, &code)?;
                if let Some(m) = &target_output {
                    // The session is placed only when the parent reports it fullscreen on that output.
                    let mut ok = false;
                    for _ in 0..40 {
                        let v: Json = serde_json::from_str(&ipc(&parent, signature, "j/clients")?)
                            .map_err(|e| e.to_string())?;
                        if v.as_array().into_iter().flatten().any(|c| {
                            c["address"].as_str() == Some(address)
                                && c["monitor"] == m["id"]
                                && c["fullscreen"].as_i64().unwrap_or(0) > 0
                        }) {
                            ok = true;
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                    if !ok {
                        return Err(format!(
                            "the nested window did not become fullscreen on {}",
                            m["name"]
                        ));
                    }
                }
                if layout == "hypr3d" {
                    let active = eval(
                        &parent,
                        signature,
                        "assert(hl.plugin.hypr3d and hl.plugin.hypr3d.active(), 'room closed')",
                    )
                    .is_ok();
                    if !active {
                        if !open_room {
                            return Err(
                                "the Hypr3D room closed before the session joined it".into()
                            );
                        }
                        crate::render::render_hyprland::toggle_3d(root)?;
                    }
                    let probe=format!("local j=hl.plugin.hypr3d.export_layout();assert(string.find(j,{},1,true),'nested window is not a room window')",lua_str(&format!("\"id\":\"{address}\"")));
                    for _ in 0..50 {
                        if eval(&parent, signature, &probe).is_ok() {
                            room_window = true;
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                    if !room_window {
                        return Err("the nested window did not join the Hypr3D room".into());
                    }
                }
            }
            // Only return focus if this launch itself took it. A later operator focus change wins.
            if !["output", "remote", "hypr3d"].contains(&layout) {
                if let (Some(a), Some(p), Some(stable)) = (
                    focused["address"].as_str(),
                    focused["pid"].as_u64(),
                    focused["stableId"].as_str(),
                ) {
                    let restore=format!("local current=hl.get_active_window();if current and current.pid=={wpid} then for _,v in ipairs(hl.get_windows()) do if v.address=={} and v.pid=={p} and v.stable_id==tonumber({},16) then hl.dispatch(hl.dsp.focus({{window={}}}));break end end end",lua_str(a),lua_str(stable),lua_str(&format!("address:{a}")));
                    let _ = ipc(&parent, signature, &format!("/eval {restore}"))?;
                }
            }
            Some(address.to_owned())
        } else {
            None
        };
        let device_json: Vec<Json> = assigned.iter().map(Device::to_json).collect();
        let controllers = assigned.iter().any(|d| d.kind == "controller");
        let tmux_socket = tmux_root.join(format!("tmux-{}/{}", owner_uid(&owned.0)?, socket_name));
        let mut render_json = render.to_json();
        render_json["parent_proxy"] = json!((parent_display != display).then_some(&parent_display));
        let mut x11_display = None;
        for _ in 0..40 {
            x11_display = x11_socket(&x11);
            if x11_display.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        let mut descriptor = json!({"runtime":owned.0,"instance":inst,"x11_display":x11_display,"parent_window":parent_window,"parent_window_pid":wpid,"parent_placement_managed":signature.is_some(),"layout":layout,"target":layout,"seat":plan.seat,"user":plan.user,"scale_mode":plan.scale_mode,"isolated_input":true,"devices":device_json,"physical_controllers_assigned":controllers,"registry":claim.path,"tmux_socket":tmux_socket,"terminal_session":terminal_session,
   // /tmp: "shared" or the session's private /tmp on the host; pad_state is where an input bridge writes this session's
   // own Hypr3D controller packet (the room inside the session reads /tmp/mios-hypr3d-pad.bin there).
   "tmp":tmp.as_ref().map(|t|json!(t)).unwrap_or(json!("shared")),"pad_state":tmp.as_ref().map(|t|json!(t.join("mios-hypr3d-pad.bin"))).unwrap_or(Json::Null),
   // The render node this session uses ([desktop.nested].render_node; node = the device it opens, parent_proxy = the
   // linux-dmabuf feedback proxy that steers it there).
   "render":render_json});
        if let Some(m) = &target_output {
            descriptor["output"] = m["name"].clone();
        }
        // What a remote server needs to share this session itself (mirror its only output), with no parent output at all:
        // the native RDP server's nested mode reads runtime + instance from this descriptor.
        let session_output = ipc(
            &owned.0,
            inst["instance"].as_str().unwrap_or_default(),
            "j/monitors",
        )
        .ok()
        .and_then(|t| serde_json::from_str::<Json>(&t).ok())
        .and_then(|m| {
            m.as_array()
                .and_then(|v| v.first())
                .and_then(|m| m["name"].as_str().map(str::to_owned))
        });
        descriptor["serve"] = json!({"mode":"mirror","runtime":owned.0,"hypr_instance":inst["instance"],"wayland_display":inst["wl_socket"],"output":session_output});
        if layout == "remote" {
            descriptor["remote"] = json!({"output":target_output.as_ref().map(|m|m["name"].clone()),"server":data["remote"]["rdp"]["server"].clone()});
        }
        if layout == "hypr3d" {
            descriptor["room_window"] = json!(room_window);
        }
        let control_socket_path = owned.0.join("control.sock");
        let control_listener = bind_control(&control_socket_path);
        descriptor["control_socket"] = json!(control_socket_path);
        descriptor["control_protocol_version"] = json!(1);
        fs::write(owned.0.join("session.json"), format!("{descriptor}\n"))
            .map_err(|e| e.to_string())?;
        claim.update(json!({"state":"running","runtime":owned.0,"control_socket":control_socket_path,"control_protocol_version":1,"instance":inst["instance"],"wayland_display":inst["wl_socket"],"compositor_pid":pid,"parent_window_pid":wpid,"parent_window":parent_window,"output":descriptor.get("output").cloned().unwrap_or(Json::Null),"tmp":descriptor["tmp"].clone(),"pad_state":descriptor["pad_state"].clone(),"descriptor":owned.0.join("session.json")}))?;
        println!("{descriptor}");
        let mut parent_events = signature
            .as_deref()
            .map(|sig| ParentEvents::connect(&parent, sig));
        loop {
            if let Some(ref l) = control_listener {
                serve_control(l, &mut claim, &registry, &parent, &owned.0);
            }
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("nested compositor exited {status}"))
                };
            }
            if parent_window
                .as_deref()
                .zip(parent_events.as_mut())
                .is_some_and(|(address, events)| events.closed(address))
            {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
            if let (Some(d), Some(r)) = (&desk, &without_screen) {
                let sig = inst["instance"].as_str().unwrap_or_default();
                let show = |on: bool| {
                    let state = if on { "on" } else { "off" };
                    if let Err(e) = eval(
                        &owned.0,
                        sig,
                        &format!("hl.dispatch(hl.dsp.dpms({{action='{state}'}}))"),
                    ) {
                        eprintln!("[mios-desktop] display {state}: {e}");
                    }
                };
                let busy = || ipc(&owned.0, sig, "j/clients").is_ok_and(|t| t.trim() != "[]");
                if let Some(why) = r.watch(d, show, busy) {
                    eprintln!("[mios-desktop] {why}");
                    // A compositor that exits by itself removes its X11 sockets and lock.
                    let _ = eval(&owned.0, sig, "hl.dispatch(hl.dsp.exit())");
                    let end = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < end && matches!(child.try_wait(), Ok(None)) {
                        thread::sleep(Duration::from_millis(50));
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(());
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
    })();
    if let Some(r) = &without_screen {
        r.stop();
    }
    let _ = Command::new("tmux")
        .args(["-L", socket_name, "kill-server"])
        .env("TMUX_TMPDIR", &tmux_root)
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .status();
    if let Some(mut shell) = shell_child {
        let _ = shell.kill();
        let _ = shell.wait();
    }
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
        if let Ok(log) = fs::read_to_string(owned.0.join("desktop.log")) {
            let tail = log
                .lines()
                .rev()
                .take(24)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("\n");
            eprintln!("Nested desktop log tail:\n{tail}");
        }
    }
    drop(claim);
    result
}

// The controller return protocol runs over Unix sockets authenticated by SO_PEERCRED and trusts records by owner uid
// and mode (nested_devices::read_return_json), so it is Unix only; off Unix return_controller fails naming it.
// Fixed private IPC envelope bounds; these are not controller tuning values.
#[cfg(unix)]
const RETURN_FRAME_BYTES: u64 = 4096;
#[cfg(unix)]
const RETURN_IO_TIMEOUT: Duration = Duration::from_millis(500);

#[cfg(unix)]
fn return_nonce() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| error.to_string())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(unix)]
fn return_peer(stream: &UnixStream) -> Result<(u32, u64), String> {
    let peer = rustix::net::sockopt::socket_peercred(stream)
        .map_err(|error| format!("control peer credentials unavailable: {error}"))?;
    if peer.uid != rustix::process::getuid() || peer.pid.as_raw_pid() <= 0 {
        return Err("unauthorized control peer".into());
    }
    let pid = peer.pid.as_raw_pid() as u32;
    let start = devices::start_time(pid).ok_or("control peer no longer exists")?;
    Ok((pid, start))
}

#[cfg(unix)]
fn read_control_frame(stream: &mut UnixStream, timeout: Duration) -> Result<Json, String> {
    stream
        .set_nonblocking(false)
        .map_err(|error| error.to_string())?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|error| error.to_string())?;
    stream
        .set_write_timeout(Some(RETURN_IO_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let mut line = String::new();
    BufReader::new(stream.take(RETURN_FRAME_BYTES + 1))
        .read_line(&mut line)
        .map_err(|error| format!("control read failed: {error}"))?;
    if line.len() as u64 > RETURN_FRAME_BYTES || !line.ends_with('\n') {
        return Err("control frame is missing, unterminated or oversized".into());
    }
    serde_json::from_str(&line).map_err(|error| format!("invalid control frame: {error}"))
}

#[cfg(unix)]
fn return_same_path(left: &str, right: &Path) -> bool {
    let left = Path::new(left);
    left == right
        || matches!((fs::canonicalize(left), fs::canonicalize(right)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(unix)]
fn child_return_exchange(
    owned: &Path,
    entry: &Json,
    device: &Path,
    action: &str,
    expected_peer: Option<(u32, u64)>,
) -> Result<(Json, (u32, u64)), String> {
    use std::os::unix::fs::FileTypeExt;
    let socket = owned.join("inputd-control.sock");
    let metadata = fs::symlink_metadata(&socket)
        .map_err(|error| format!("child control unavailable: {error}"))?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != rustix::process::getuid().as_raw()
        || metadata.mode() & 0o022 != 0
    {
        return Err("unsafe child control socket".into());
    }
    let mut stream = UnixStream::connect(&socket).map_err(|error| error.to_string())?;
    let peer = return_peer(&stream)?;
    if expected_peer.is_some_and(|expected| expected != peer) {
        return Err("child control process changed during return".into());
    }
    stream
        .set_write_timeout(Some(RETURN_IO_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let nonce = return_nonce()?;
    let request = json!({"action":action,"device":device,"nonce":nonce,
        "seat":entry["seat"],"launcher_pid":entry["launcher_pid"],"launcher_start":entry["launcher_start"]});
    writeln!(stream, "{request}").map_err(|error| error.to_string())?;
    let response = read_control_frame(&mut stream, RETURN_IO_TIMEOUT)?;
    if response["nonce"] != nonce || response["seat"] != entry["seat"] {
        return Err("child response does not match this return request".into());
    }
    if response["ok"].as_bool() == Some(true)
        && (!response["device"]
            .as_str()
            .is_some_and(|path| return_same_path(path, device))
            || response["launcher_pid"] != entry["launcher_pid"]
            || response["launcher_start"] != entry["launcher_start"])
    {
        return Err("child acknowledgement has the wrong device or launcher identity".into());
    }
    Ok((response, peer))
}

#[cfg(unix)]
fn manifest_identity(record: &Json) -> Option<(u32, u64)> {
    let pid = u32::try_from(record["bridge_pid"].as_u64()?).ok()?;
    let start = record["bridge_start"].as_u64()?;
    (devices::start_time(pid) == Some(start)).then_some((pid, start))
}

#[cfg(unix)]
fn return_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// Parent registry reconciliation and device discovery have independent scan phases.
// Older protocol-1 parents did not advertise a cadence; retain their bounded wait.
#[cfg(unix)]
fn return_parent_wait(record: &Json) -> Result<Duration, String> {
    match record.get("controller_scan_ms") {
        None => Ok(Duration::from_secs(2)),
        Some(value) => match value.as_u64() {
            Some(scan @ 1..=60_000) => Ok(Duration::from_millis(scan * 2 + 1000)),
            _ => Err("parent bridge advertised an invalid controller scan cadence".into()),
        },
    }
}

/// Handle a connection on the continuing launcher's control socket.
#[cfg(unix)]
pub fn handle_control_connection(
    mut stream: UnixStream,
    claim: &mut devices::Claim,
    registry: &Path,
    parent: &Path,
    owned: &Path,
) -> Result<(), String> {
    let peer = return_peer(&stream);
    let request = match read_control_frame(&mut stream, RETURN_IO_TIMEOUT) {
        Ok(request) => request,
        Err(error) => {
            let _ = writeln!(stream, "{}", json!({"ok":false,"error":error}));
            return Ok(());
        }
    };
    let result = (|| -> Result<Json, String> {
        peer?;
        if request["action"].as_str() != Some("return_controller") {
            return Err("unsupported action".into());
        }
        if request["seat"].as_str() != Some(claim.seat()) {
            return Err("mismatched seat in controller return request".into());
        }
        if !request["nonce"]
            .as_str()
            .is_some_and(|value| !value.trim().is_empty())
        {
            return Err("missing return request nonce".into());
        }
        let original = claim.entry().clone();
        let requested = request["device"].as_str().filter(|value| !value.is_empty());
        let device = original["devices"]
            .as_array()
            .ok_or("claim devices missing")?
            .iter()
            .find(|device| {
                device["kind"].as_str() == Some("controller")
                    && requested.is_none_or(|requested| {
                        std::iter::once(&device["path"])
                            .chain(device["siblings"].as_array().into_iter().flatten())
                            .filter_map(Json::as_str)
                            .any(|path| return_same_path(path, Path::new(requested)))
                    })
            })
            .ok_or("requested controller is not assigned to this session")?;
        let target = PathBuf::from(device["path"].as_str().ok_or("controller path missing")?);
        let started = return_time_ms();
        let manifest = parent.join("mios-inputd-active.json");
        let parent_record = devices::read_return_json(&manifest)
            .map_err(|error| format!("parent bridge readiness unavailable: {error}"))?;
        if parent_record["controller_return_protocol_version"].as_u64() != Some(1) {
            return Err("parent bridge does not support the authenticated controller return protocol; preserve the adopted session and use a compatible parent/child preview".into());
        }
        let parent_wait = return_parent_wait(&parent_record)?;
        let expected_parent = manifest_identity(&parent_record)
            .ok_or("parent bridge readiness has a missing or recycled process identity")?;
        // Probe before any ownership mutation: older child daemons ignore nonce fields.
        let (capabilities, probed_peer) =
            child_return_exchange(owned, &original, &target, "return_capabilities", None)?;
        if capabilities["protocol_version"].as_u64() != Some(1)
            || capabilities["ok"].as_bool() != Some(true)
        {
            return Err(
                "child does not support the authenticated controller return protocol".into(),
            );
        }
        let (released, child_peer) = match child_return_exchange(
            owned,
            &original,
            &target,
            "release_device",
            Some(probed_peer),
        ) {
            Ok(reply) => reply,
            Err(error) => {
                let recovery =
                    child_return_exchange(owned, &original, &target, "abort_release", None);
                return Err(format!(
                    "{error}; child recovery: {}",
                    recovery
                        .map(|(reply, _)| reply["ok"].to_string())
                        .unwrap_or_else(|error| error)
                ));
            }
        };
        if released["ok"].as_bool() != Some(true) {
            return Ok(released);
        }
        if let Err(error) = claim.return_controller(registry, &target) {
            let recovery =
                child_return_exchange(owned, &original, &target, "abort_release", Some(child_peer));
            return Err(format!(
                "claim commit failed: {error}; child recovery: {}",
                recovery
                    .map(|(reply, _)| reply["ok"].to_string())
                    .unwrap_or_else(|error| error)
            ));
        }
        let mut failure =
            "parent did not acknowledge a fresh, owned and neutral controller".to_string();
        let deadline = Instant::now() + parent_wait;
        loop {
            if let Ok(record) = devices::read_return_json(&manifest) {
                let identity = manifest_identity(&record);
                let stamp = record["timestamp_ms"].as_u64().unwrap_or(0);
                if identity == Some(expected_parent)
                    && record["controller_return_protocol_version"].as_u64() == Some(1)
                    && stamp >= started
                    && stamp <= return_time_ms()
                {
                    if let Some(raw) = record["raw_consumers"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|raw| {
                            raw["path"]
                                .as_str()
                                .is_some_and(|path| return_same_path(path, &target))
                        })
                    {
                        failure = format!(
                            "device held by raw consumer: {}",
                            raw["error"].as_str().unwrap_or("EBUSY")
                        );
                        break;
                    }
                    if record["devices"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|device| {
                            device["path"]
                                .as_str()
                                .is_some_and(|path| return_same_path(path, &target))
                                && device["rearmed"].as_bool() == Some(true)
                        })
                    {
                        return Ok(
                            json!({"ok":true,"seat":claim.seat(),"returned_device":target,
                            "parent_acknowledged":true,"rearmed":true,"timestamp_ms":stamp}),
                        );
                    }
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100)),
            );
        }
        let restore = claim.restore_return(registry, &original);
        let recovery = if restore.is_ok() {
            child_return_exchange(owned, &original, &target, "abort_release", Some(child_peer))
                .map(|(reply, _)| reply["ok"].to_string())
                .unwrap_or_else(|error| error)
        } else {
            "not attempted: claim rollback failed".into()
        };
        Err(format!(
            "{failure}; claim rollback: {}; child recovery: {recovery}",
            restore.err().unwrap_or_else(|| "restored".into())
        ))
    })();
    let mut response = result.unwrap_or_else(|error| json!({"ok":false,"error":error}));
    response["nonce"] = request["nonce"].clone();
    let _ = writeln!(stream, "{response}");
    Ok(())
}

/// Request a controller return from a live nested session's continuing launcher.
#[cfg(unix)]
pub fn return_controller(parent: &Path, registry: &Path, o: &Options) -> Result<Json, String> {
    let seat = o
        .seat
        .as_deref()
        .ok_or("seat required for return-controller")?;
    if !devices::valid_seat(seat) {
        return Err(format!("invalid seat {seat:?}"));
    }
    let seat_file = registry.join(format!("{seat}.json"));
    if !seat_file.exists() {
        return Err(format!(
            "no active session found for seat {seat:?} in registry"
        ));
    }
    if seat_file
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(format!(
            "registry seat file {} is a symlink",
            seat_file.display()
        ));
    }
    let content = fs::read_to_string(&seat_file)
        .map_err(|e| format!("cannot read {}: {e}", seat_file.display()))?;
    let entry: Json =
        serde_json::from_str(&content).map_err(|e| format!("invalid registry json: {e}"))?;

    let launcher_pid = entry["launcher_pid"]
        .as_u64()
        .ok_or("session launcher PID missing")? as u32;
    let launcher_start = entry["launcher_start"]
        .as_u64()
        .ok_or("session launcher start time missing")?;
    let actual_start = devices::start_time(launcher_pid)
        .ok_or_else(|| format!("launcher process {launcher_pid} is no longer running"))?;
    if actual_start != launcher_start {
        return Err(format!(
            "launcher PID {launcher_pid} start time mismatch (stale session or recycled PID)"
        ));
    }

    if entry["control_protocol_version"].as_u64() != Some(1) {
        return Err("session uses an older controller return protocol; preserve it and start a new session before returning its controller".into());
    }
    let control_socket_str = entry["control_socket"]
        .as_str()
        .ok_or("session control socket not published")?;
    let control_socket_path = PathBuf::from(control_socket_str);
    if control_socket_path
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return Err(format!(
            "control socket {} is a symlink",
            control_socket_path.display()
        ));
    }
    if !control_socket_path.exists() {
        return Err(format!(
            "control socket {} does not exist",
            control_socket_path.display()
        ));
    }

    let mut stream = UnixStream::connect(&control_socket_path).map_err(|e| {
        format!(
            "cannot connect to session control socket {}: {e}",
            control_socket_path.display()
        )
    })?;

    let expected_peer = (launcher_pid, launcher_start);
    if return_peer(&stream)? != expected_peer {
        return Err("session control peer is not the registered launcher".into());
    }
    stream
        .set_write_timeout(Some(RETURN_IO_TIMEOUT))
        .map_err(|error| error.to_string())?;
    let nonce = return_nonce()?;
    let req_device = o.devices.first().cloned();
    let req = json!({
        "nonce": nonce,
        "action": "return_controller",
        "seat": seat,
        "device": req_device,
    });
    writeln!(stream, "{req}").map_err(|e| format!("failed to write request: {e}"))?;

    let response_timeout = devices::read_return_json(&parent.join("mios-inputd-active.json"))
        .ok()
        .and_then(|record| return_parent_wait(&record).ok())
        .map(|wait| wait + RETURN_IO_TIMEOUT * 4 + Duration::from_secs(1))
        .unwrap_or(Duration::from_secs(4));
    let resp = read_control_frame(&mut stream, response_timeout)?;
    if resp["nonce"] != nonce {
        return Err("session response nonce does not match this request".into());
    }

    if resp["ok"].as_bool() != Some(true) {
        return Err(resp["error"]
            .as_str()
            .unwrap_or("controller return refused")
            .to_owned());
    }
    Ok(resp)
}

/// The launcher's control socket is a Unix socket authenticated by peer credentials: off Unix no return can be asked.
#[cfg(not(unix))]
pub fn return_controller(_parent: &Path, _registry: &Path, _o: &Options) -> Result<Json, String> {
    Err("returning a controller needs a Unix host: the session control socket is a Unix socket authenticated by peer credentials".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_window_targets_allow_a_non_hyprland_wayland_parent() {
        for target in ["pip", "window", "side-by-side"] {
            assert_eq!(parent_signature(target, None).unwrap(), None);
            assert_eq!(parent_signature(target, Some(String::new())).unwrap(), None);
            assert_eq!(
                parent_signature(target, Some("live-instance".into())).unwrap(),
                Some("live-instance".into())
            );
        }
    }

    #[test]
    fn host_output_and_room_targets_require_hyprland() {
        for target in ["output", "remote", "hypr3d"] {
            assert!(parent_signature(target, None).unwrap_err().contains(target));
            assert!(parent_signature(target, Some("live-instance".into()))
                .unwrap()
                .is_some());
        }
    }
    fn ssot() -> Value {
        toml::from_str::<Value>(
            &fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .ancestors()
                    .nth(3)
                    .unwrap()
                    .join("usr/share/mios/mios.toml"),
            )
            .unwrap(),
        )
        .unwrap()
    }

    // Device-policy coverage belongs to private sysfs/filesystem fixtures. A kernel
    // uinput device is global even when the test runs inside a build container.
    fn multiuse_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        devices::tests::fixture(
            t.path(),
            3,
            "MiOS Fixture Pad",
            devices::tests::PAD,
            true,
            None,
        );
        devices::tests::fixture(
            t.path(),
            7,
            "MiOS Nested Pad t7",
            devices::tests::PAD,
            true,
            None,
        );
        let dev = t.path().join("dev/input");
        let sys = t.path().join("sys/class/input");
        (t, dev, sys)
    }

    #[test]
    fn multiuse_devices_name_path_and_deduplication() {
        let (_t, dev, sys) = multiuse_fixture();
        let host = devices::Host {
            dev: &dev,
            sys: &sys,
            check_node: false,
        };
        let p = devices::Policy::from_ssot(&ssot()["desktop"]["nested"]).unwrap();
        let name = "name:MiOS Fixture Pad";
        let path = dev.join("event3").to_string_lossy().into_owned();
        let by_name = devices::resolve_one(&host, name, "", &p).unwrap();
        let by_path = devices::resolve_one(&host, &path, "", &p).unwrap();
        assert_eq!((&by_name.spec, &by_path.spec), (&name.to_owned(), &path));
        let (mut a, mut b) = (by_name.to_json(), by_path.to_json());
        a.as_object_mut().unwrap().remove("spec");
        b.as_object_mut().unwrap().remove("spec");
        assert_eq!(a, b, "name and path resolve the same node");
        assert_eq!(a["path"], path);
        assert_eq!(a["kind"], "controller");
        assert_eq!(a["virtual"], true);
        assert_eq!(a["name"], "MiOS Fixture Pad");
        assert_eq!(
            devices::resolve(&host, &[name.into(), path], "", &p)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn multiuse_devices_virtual_pad_is_seat_scoped() {
        let (_t, dev, sys) = multiuse_fixture();
        let host = devices::Host {
            dev: &dev,
            sys: &sys,
            check_node: false,
        };
        let mut p = devices::Policy::from_ssot(&ssot()["desktop"]["nested"]).unwrap();
        p.virtual_pad_wait_ms = 0;
        let found = devices::resolve_one(&host, "virtual-pad", "t7", &p).unwrap();
        assert_eq!(found.path, dev.join("event7"));
        assert!(found.virtual_node);
        assert!(devices::resolve_one(&host, "virtual-pad", "t8", &p)
            .unwrap_err()
            .contains("MiOS Nested Pad t8"));
    }

    #[test]
    fn multiuse_devices_policy_and_real_node_boundary_fail_closed() {
        let (_t, dev, sys) = multiuse_fixture();
        let host = devices::Host {
            dev: &dev,
            sys: &sys,
            check_node: false,
        };
        let p = devices::Policy::from_ssot(&ssot()["desktop"]["nested"]).unwrap();
        let mut no_virtual = p.clone();
        no_virtual.allow_virtual = false;
        assert!(
            devices::resolve_one(&host, "name:MiOS Fixture Pad", "", &no_virtual)
                .unwrap_err()
                .contains("allow_virtual is false")
        );
        let mut no_controller = p.clone();
        no_controller.allow_kinds = vec!["keyboard".into(), "pointer".into()];
        assert!(
            devices::resolve_one(&host, "name:MiOS Fixture Pad", "", &no_controller)
                .unwrap_err()
                .contains("is a controller device")
        );
        fs::write(dev.parent().unwrap().join("null"), b"").unwrap();
        for (spec, needle) in [
            ("/dev/null".into(), "expected a"),
            ("name:No Such Device 0".into(), "no input device is named"),
            (
                dev.join("../null").to_string_lossy().into_owned(),
                "not an input event node",
            ),
        ] {
            assert!(
                devices::resolve_one(&host, &spec, "", &p)
                    .unwrap_err()
                    .contains(needle),
                "{spec}"
            );
        }
        // The fixture seam must never relax the production host's character-device check.
        assert!(devices::host().check_node);
        let strict = devices::Host {
            check_node: true,
            ..host
        };
        assert!(
            devices::resolve_one(&strict, "name:MiOS Fixture Pad", "", &p)
                .unwrap_err()
                .contains("not an input character device")
        );
        fs::remove_file(dev.join("event3")).unwrap();
        assert!(
            devices::resolve_one(&strict, "name:MiOS Fixture Pad", "", &p).is_err(),
            "a sysfs entry without an accessible device node is not usable"
        );
    }

    #[test]
    fn multiuse_devices_ssot_default_and_no_devices() {
        let (_t, dev, sys) = multiuse_fixture();
        let host = devices::Host {
            dev: &dev,
            sys: &sys,
            check_node: false,
        };
        let mut data = ssot();
        data["desktop"]["nested"]["devices"]["default"] =
            Value::Array(vec![Value::String("name:MiOS Fixture Pad".into())]);
        let p = devices::Policy::from_ssot(&data["desktop"]["nested"]).unwrap();
        let default = plan(&data, &Options::default()).unwrap();
        assert_eq!(default.specs, vec!["name:MiOS Fixture Pad"]);
        assert_eq!(
            devices::resolve(&host, &default.specs, &default.seat, &p).unwrap()[0].path,
            dev.join("event3")
        );
        let none = plan(
            &data,
            &Options {
                no_devices: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(none.specs.is_empty());
        assert!(devices::resolve(&host, &none.specs, &none.seat, &p)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn multiuse_devices_inventory_preserves_json_and_errors() {
        let (t, dev, sys) = multiuse_fixture();
        std::os::unix::fs::symlink("missing", dev.join("event99")).unwrap(); // inaccessible node must remain an error row
        let host = devices::Host {
            dev: &dev,
            sys: &sys,
            check_node: false,
        };
        let rows = list_devices_with_host(&ssot(), t.path(), &host).unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 3, "real fixture rows, not an empty inventory");
        let pad = rows
            .iter()
            .find(|r| r["path"] == dev.join("event3").to_string_lossy().as_ref())
            .unwrap();
        assert_eq!(pad["kind"], "controller");
        assert_eq!(pad["name"], "MiOS Fixture Pad");
        assert_eq!(pad["virtual"], true);
        assert!(pad["assigned_to"].is_null());
        assert!(rows
            .iter()
            .all(|r| r.get("kind").is_some() || r.get("error").is_some()));
        assert!(rows.iter().any(
            |r| r["path"] == dev.join("event99").to_string_lossy().as_ref()
                && r["error"].as_str().is_some_and(|e| !e.is_empty())
        ));
        let strict = devices::Host {
            check_node: true,
            ..host
        };
        let strict_rows = list_devices_with_host(&ssot(), t.path(), &strict).unwrap();
        assert_eq!(strict_rows.as_array().unwrap().len(), 3);
        assert!(
            strict_rows
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r.get("error").is_some()),
            "plain fixture files never masquerade as production evdev character nodes"
        );
    }

    #[test]
    fn nested_projection_keeps_shell_and_system_manager_separate() {
        let data = ssot();
        let out = project_for(&data, None).unwrap();
        assert!(!out.contains("name\"] = \"mios-placement"));
        assert!(!out.contains("systemctl --user restart mios-desktop.target"));
        assert!(!out.contains("dbus-update-activation-environment"));
        assert!(!out.contains("/usr/share/mios/quickshell/Config.qml"));
        assert!(out.contains("Nested.qml"));
        assert!(out.contains("no_hardware_cursors\"] = 1"));
    }
    #[test]
    fn nested_projection_turns_off_the_automatic_scale_policy() {
        let mut d: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        d["desktop"]["scaling"]["apply_to"] = Value::Array(vec![Value::String("local".into())]);
        let lua = project_for(&d, None).unwrap();
        assert!(
            lua.contains("local nested_fit={mode='fit'"),
            "fit table projected"
        );
        assert!(
            lua.contains("function mios_nested_zoom("),
            "zoom hook projected"
        );
        assert!(
            !lua.contains("apply_to = {\"local\"}") && !lua.contains("applies = {local = true"),
            "automatic policy off in the nested session"
        );
    }
    #[test]
    fn nested_fit_scaling_is_projected_and_validated() {
        let ok: Value = toml::from_str("scale_mode='fit'\nscale_min=0.25\nscale_max=2.0").unwrap();
        assert_eq!(nested_scaling(&ok).unwrap(), ("fit".into(), 0.25, 2.0));
        assert_eq!(
            nested_scaling(&toml::from_str::<Value>("").unwrap())
                .unwrap()
                .0,
            "fit",
            "fit is the default"
        );
        for bad in [
            "scale_mode='stretch'",
            "scale_min=0",
            "scale_max=9",
            "scale_min=2.0\nscale_max=1.0",
            "scale_min='x'",
        ] {
            assert!(
                nested_scaling(&toml::from_str::<Value>(bad).unwrap()).is_err(),
                "{bad}"
            );
        }
    }
    #[test]
    fn nested_fit_scale_keeps_the_logical_desktop_in_lua() {
        let lua = ["/usr/bin/luajit", "/usr/bin/lua"]
            .into_iter()
            .map(std::path::Path::new)
            .find(|p| p.is_file())
            .expect("a Lua interpreter");
        let src=format!("local nested_fit={{mode='fit',w=1280,h=800,min=0.25,max=2}}\n{NESTED_SCALE_LUA}\nfor _,v in ipairs({{{{464,334}},{{1280,800}},{{2560,1600}},{{100,60}},{{9000,9000}},{{1100,2080}}}}) do local s=nested_scale(v[1],v[2]) io.write(s,' ',v[1]/s,' ',v[2]/s,'\\n') end\nnested_fit.mode='native' io.write(nested_scale(464,334),' 0 0\\n')");
        let out = std::process::Command::new(lua)
            .arg("-e")
            .arg(&src)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows: Vec<Vec<f64>> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.split_whitespace().map(|v| v.parse().unwrap()).collect())
            .collect();
        assert_eq!(rows.len(), 7);
        let whole = |x: f64| (x - x.round()).abs() < 1e-6;
        for r in &rows[..6] {
            assert!(
                whole(r[0] * 120.0) && whole(r[1]) && whole(r[2]),
                "1/120 step with whole logical size: {r:?}"
            );
        }
        assert!(
            (rows[0][0] - 0.36).abs() < 0.05 && rows[0][1] > 1200.0,
            "a 464x334 PiP shows the ~1280-wide desktop scaled down: {:?}",
            rows[0]
        );
        assert_eq!(rows[1], vec![1.0, 1280.0, 800.0]);
        assert_eq!(rows[2], vec![2.0, 1280.0, 800.0]);
        assert!(rows[3][0] >= 0.25, "clamped low: {:?}", rows[3]);
        assert!(rows[4][0] <= 2.0, "clamped high: {:?}", rows[4]);
        assert_eq!(rows[6][0], 1.0, "native maps pixels 1:1");
    }
    #[test]
    fn a_zoomed_nested_session_steps_by_one_percent_when_any_scale_is_taken() {
        let lua = ["/usr/bin/luajit", "/usr/bin/lua"]
            .into_iter()
            .map(std::path::Path::new)
            .find(|p| p.is_file())
            .expect("a Lua interpreter");
        let src = format!("local nested_fit={{mode='fit',w=1280,h=800,min=0.25,max=2,any=true}}\n{NESTED_SCALE_LUA}\nfor p = 100, 110 do nested_fit.zoom = p/100 io.write(math.floor(nested_scale(1280,800)*120+0.5),'\\n') end");
        let out = std::process::Command::new(lua)
            .arg("-e")
            .arg(&src)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let got: Vec<i64> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.parse().unwrap())
            .collect();
        let want: Vec<i64> = (100..=110)
            .map(|p| mios_resolver::scale::nearest(p as f64 / 100.0))
            .collect();
        assert_eq!(got, want, "100 %, 101 % .. 110 %");
    }
    #[test]
    fn a_native_session_is_scaled_by_the_pixels_of_its_canvas_and_zooms() {
        let lua = ["/usr/bin/luajit", "/usr/bin/lua"]
            .into_iter()
            .map(std::path::Path::new)
            .find(|p| p.is_file())
            .expect("a Lua interpreter");
        // the patched backend: whole pixels, and whole millimetres of 1/96 inch per logical pixel
        let src = format!(
            r#"local nested_fit={{mode='native',w=1280,h=800,min=0.25,max=8,any=true}}
{NESTED_SCALE_LUA}
for _,v in ipairs({{{{464,334}},{{1280,800}},{{2560,1440}},{{1101,2083}},{{640,480}}}}) do
 for _,k in ipairs({{40,80,120,121,150,180,240,360,480}}) do
  local m = {{width=math.floor(v[1]*k/120+0.5),height=math.floor(v[2]*k/120+0.5),
   physical_width=math.floor(v[1]*25.4/96),physical_height=math.floor(v[2]*25.4/96)}}
  local d = nested_density(m)
  io.write(v[1],' ',k,' ',math.floor(d*120+0.5),' ',math.floor(nested_scale(m.width,m.height,d)*120+0.5),'\n')
 end
end
nested_fit.zoom = 1.1
io.write('0 ',nested_density({{width=1280,height=800}}),' 0 ',math.floor(nested_scale(1920,1200,1.5)*120+0.5),'\n')"#
        );
        let out = std::process::Command::new(lua)
            .arg("-e")
            .arg(&src)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let rows: Vec<Vec<i64>> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.split_whitespace().map(|v| v.parse().unwrap()).collect())
            .collect();
        let (last, rows) = rows.split_last().unwrap();
        assert_eq!(rows.len(), 45);
        for r in rows {
            let off = (r[1] - r[2]).abs();
            assert!(off * 200 <= r[1].max(200), "within half a percent: {r:?}");
            assert_eq!(r[2], r[3], "unzoomed, one host pixel stays one: {r:?}");
        }
        assert_eq!(
            *last,
            vec![0, 1, 0, 198],
            "no physical size: 1; 1.5 zoomed by 1.1"
        );
    }
    #[test]
    fn nested_resize_interval_is_validated() {
        let mut data = ssot();
        for value in [20, 100, 5000] {
            data["desktop"]["nested"]["resize_poll_ms"] = Value::Integer(value);
            assert!(project_for(&data, None).is_ok());
        }
        for value in [0, 19, 5001] {
            data["desktop"]["nested"]["resize_poll_ms"] = Value::Integer(value);
            assert!(project_for(&data, None)
                .unwrap_err()
                .contains("resize_poll_ms"));
        }
    }
    #[test]
    fn parent_close_requires_one_complete_matching_native_event() {
        let mut events = ParentEvents::default();
        assert!(!events.feed(b"closewindow>>0xabc1\nactivewindowv2>>0xabc\n", "0xabc"));
        assert!(!events.feed(b"closewindow>>0xa", "0xabc"));
        assert!(events.feed(b"bc\n", "0xabc"));
        assert!(events.feed(b"closewindow>>abc\n", "0xabc")); // native event hex has no prefix
        assert!(!events.feed(b"movewindow>>0xabc,2\n", "0xabc"));
    }
    #[test]
    fn parent_event_disconnect_preserves_a_running_session() {
        let (client, mut server) = UnixStream::pair().unwrap();
        client.set_nonblocking(true).unwrap();
        let mut events = ParentEvents {
            stream: Some(client),
            pending: Vec::new(),
        };
        assert!(!events.closed("0xabc")); // unavailable snapshot/event is not a close
        server.write_all(b"closewindow>>0xother\n").unwrap();
        assert!(!events.closed("0xabc"));
        drop(server);
        assert!(!events.closed("0xabc"));
    }
    #[test]
    fn the_session_terminal_drops_to_the_selector_of_its_own_namespace() {
        let d = ssot();
        let n = &d["desktop"]["nested"];
        let p = user_patch(n, "mios-nested", "tmux-os", "/run/x/tmux").unwrap();
        assert_eq!(
            p["terminal"]["sessions"]["selector"].as_bool(),
            Some(true),
            "the shipped entry is the selector"
        );
        assert_eq!(
            p["terminal"]["sessions"]["node_os"]
                .as_array()
                .map(Vec::len),
            Some(0),
            "no tailnet nodes inside a session"
        );
        assert_eq!(
            (
                p["terminal"]["desktop"]["namespace"].as_str(),
                p["terminal"]["desktop"]["socket_root"].as_str()
            ),
            (Some("mios-nested"), Some("/run/x/tmux"))
        );
        let argv = n["terminal_argv"].as_array().unwrap();
        assert!(
            !argv.iter().any(|a| a.as_str() == Some("--new")),
            "the terminal must not start a bare session itself: {argv:?}"
        );
        // Negative control: the previous entry (selector off) attaches the session directly and keeps tailnet defaults.
        let mut old = n.clone();
        old["selector"] = Value::Boolean(false);
        let p = user_patch(&old, "mios-nested", "tmux-os", "/run/x/tmux").unwrap();
        assert_eq!(p["terminal"]["sessions"]["selector"].as_bool(), Some(false));
        assert!(p["terminal"]["sessions"].get("node_os").is_none());
        let mut tail = n.clone();
        tail["selector_tailnet"] = Value::Boolean(true);
        assert!(
            user_patch(&tail, "s", "t", "/r").unwrap()["terminal"]["sessions"]
                .get("node_os")
                .is_none()
        );
        let mut bad = n.clone();
        bad["selector"] = Value::String("yes".into());
        assert!(user_patch(&bad, "s", "t", "/r").is_err());
    }
    #[test]
    fn nested_x11_display_is_the_numbered_socket_not_the_fallback() {
        let d = std::env::temp_dir().join(format!("mios-nested-x11-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir(&d).unwrap();
        assert_eq!(x11_socket(&d), None, "no XWayland yet");
        for f in ["X12_", "X12", "notes", "X3x"] {
            fs::write(d.join(f), "").unwrap();
        }
        assert_eq!(
            x11_socket(&d),
            Some(format!("unix:{}", d.join("X12").display()))
        );
        let _ = fs::remove_dir_all(&d);
    }
    #[test]
    fn argv_is_data_not_shell_source() {
        let v: Value =
            toml::from_str("terminal_argv=['alacritty', 'a; touch /bad', \"x'y\"]").unwrap();
        assert_eq!(
            command(&v, "terminal_argv").unwrap(),
            "'alacritty' 'a; touch /bad' 'x'\\''y'"
        );
    }

    #[test]
    fn targets_resolve_from_cli_then_seat_preset_then_ssot() {
        let mut d = ssot();
        let p = plan(&d, &Options::default()).unwrap();
        assert_eq!(
            (
                p.target.as_str(),
                p.seat.as_str(),
                p.tmux_socket.as_str(),
                p.scale_mode.as_str()
            ),
            ("pip", "", "mios-nested", "fit"),
            "the unlabelled default session is unchanged"
        );
        assert!(p.specs.is_empty(), "no device is assigned by default");
        d["desktop"]["nested"]["seats"] = toml::from_str::<Value>(
            "[p2]\nuser='Player Two'\ntarget='output'\noutput='HDMI-A-1'\ndevices=['virtual-pad']",
        )
        .unwrap();
        let p = plan(
            &d,
            &Options {
                seat: Some("p2".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (
                p.target.as_str(),
                p.output.as_deref(),
                p.user.as_str(),
                p.tmux_socket.as_str(),
                p.scale_mode.as_str()
            ),
            (
                "output",
                Some("HDMI-A-1"),
                "Player Two",
                "mios-nested-p2",
                "native"
            )
        );
        assert_eq!(p.specs, vec!["virtual-pad".to_owned()]);
        let p = plan(
            &d,
            &Options {
                seat: Some("p2".into()),
                target: Some("hypr3d".into()),
                devices: vec!["/dev/input/event4".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (
                p.target.as_str(),
                p.scale_mode.as_str(),
                p.specs.len(),
                p.output.as_deref()
            ),
            ("hypr3d", "fit", 1, None),
            "CLI wins over the preset; the preset's output is dropped for a target without one"
        );
        assert!(plan(
            &d,
            &Options {
                seat: Some("p2".into()),
                no_devices: true,
                ..Default::default()
            }
        )
        .unwrap()
        .specs
        .is_empty());
        assert_eq!(
            plan(
                &d,
                &Options {
                    seat: Some("p3".into()),
                    ..Default::default()
                }
            )
            .unwrap()
            .user,
            "p3",
            "the seat labels its user when none is named"
        );
        assert_eq!(
            plan(
                &d,
                &Options {
                    target: Some("remote".into()),
                    ..Default::default()
                }
            )
            .unwrap()
            .scale_mode,
            "native"
        );
    }
    #[test]
    fn invalid_plans_are_refused_before_anything_starts() {
        let d = ssot();
        let e = |o: Options| plan(&d, &o).unwrap_err();
        assert!(e(Options {
            target: Some("output".into()),
            ..Default::default()
        })
        .contains("needs an output"));
        assert!(e(Options {
            target: Some("pip".into()),
            output: Some("DP-1".into()),
            ..Default::default()
        })
        .contains("applies to the output and remote"));
        assert!(e(Options {
            target: Some("tv".into()),
            ..Default::default()
        })
        .contains("must be one of"));
        assert!(e(Options {
            seat: Some("Bad Seat".into()),
            ..Default::default()
        })
        .contains("seat"));
        assert!(e(Options {
            devices: vec!["virtual-pad".into()],
            ..Default::default()
        })
        .contains("needs a seat"));
        assert!(e(Options {
            target: Some("output".into()),
            output: Some("DP\"1".into()),
            ..Default::default()
        })
        .contains("not valid"));
        assert!(e(Options {
            user: Some("a\nb".into()),
            ..Default::default()
        })
        .contains("user label"));
        let mut bad = d.clone();
        bad["desktop"]["nested"]["targets"]["remote"]["scale_mode"] =
            Value::String("stretch".into());
        assert!(plan(
            &bad,
            &Options {
                target: Some("remote".into()),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("targets.remote.scale_mode"));
    }
    #[test]
    fn target_scale_mode_reaches_the_projection() {
        let d = ssot();
        assert!(project_for(&d, Some("native"))
            .unwrap()
            .contains("local nested_fit={mode='native'"));
        assert!(project_for(&d, None)
            .unwrap()
            .contains("local nested_fit={mode='fit'"));
        assert!(project_for(&d, Some("zoom")).is_err());
    }
    #[test]
    fn outputs_are_picked_by_name_then_prefix_and_never_unusable() {
        let m: Json = json!([{"id":0,"name":"DP-3","width":1920,"height":1080},{"id":1,"name":"HEADLESS-2","width":0,"height":0},{"id":2,"name":"HEADLESS-MIOS-RDP-1","width":1100,"height":2080},{"id":3,"name":"HEADLESS-MIOS-RDP","width":1100,"height":2080,"disabled":true}]);
        let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            pick_output(&m, &s(&["HEADLESS-MIOS-RDP"]), &s(&["HEADLESS-"])).unwrap()["id"],
            2,
            "a disabled exact name loses to a usable prefix match; a 0x0 output is skipped"
        );
        assert_eq!(pick_output(&m, &s(&["DP-3"]), &[]).unwrap()["id"], 0);
        assert!(pick_output(&m, &s(&["HDMI-A-1"]), &[]).is_none());
        assert!(pick_output(&m, &[], &s(&["WAYLAND-"])).is_none());
    }
    #[test]
    fn room_box_fits_the_work_area_at_one_texel_per_pixel() {
        let m =
            json!({"x":1920,"y":0,"width":1920,"height":1080,"scale":1.0,"reserved":[0,44,0,72]});
        assert_eq!(
            room_box(&m, 1280.0, 800.0, 8.0),
            (
                1920.0 + 8.0 + 312.0,
                44.0 + 8.0 + ((1080.0 - 116.0 - 16.0 - 800.0) / 2.0f64).floor(),
                1280.0,
                800.0
            ),
            "fits unscaled, centred"
        );
        let small =
            json!({"x":0,"y":0,"width":1280,"height":800,"scale":1.0,"reserved":[0,44,0,72]});
        let (_, _, w, h) = room_box(&small, 1280.0, 800.0, 8.0);
        assert!(
            w <= 1280.0 - 16.0 && h <= 800.0 - 116.0 - 16.0 && ((w / h) - 1.6).abs() < 0.01,
            "shrunk into the work area, aspect kept: {w}x{h}"
        );
        let hidpi =
            json!({"x":0,"y":0,"width":3840,"height":2160,"scale":2.0,"reserved":[0,0,0,0]});
        assert_eq!(
            room_box(&hidpi, 1280.0, 800.0, 8.0).2,
            1280.0,
            "logical size on a scaled output"
        );
    }
    #[test]
    fn a_session_inside_a_session_keeps_its_sockets_in_budget() {
        let top = Path::new("/run/user/1000");
        assert_eq!(
            session_runtime(top, 4242),
            (top.join("mios-nested-desktop-4242"), None),
            "a session of the desktop lives in its runtime"
        );
        let p1 = top.join("mios-nested-desktop-3073595");
        let (rt, link) = session_runtime(&p1, 3079838);
        assert_eq!(
            (rt.clone(), link),
            (
                top.join("mios-nested-desktop-3079838"),
                Some(p1.join("mios-nested-desktop-3079838"))
            ),
            "a session inside a session moves to the outermost runtime, linked from its parent"
        );
        let sock = rt
            .join("hypr")
            .join("release-v0.56.2_1793345060_1976310160")
            .join(".socket2.sock");
        assert!(
            sock.as_os_str().len() <= 107,
            "{} bytes",
            sock.as_os_str().len()
        );
        // negative control: the naive placement overflows sun_path
        assert!(p1.join("mios-nested-desktop-3079838/hypr/release-v0.56.2_1793345060_1976310160/.socket2.sock").as_os_str().len()>107);
    }
    #[test]
    fn private_tmp_follows_the_seat_policy() {
        let t = |v: &str| toml::from_str::<Value>(v).unwrap();
        assert!(
            !private_tmp(&t(""), "").unwrap() && private_tmp(&t(""), "p2").unwrap(),
            "default seat: labelled seats only"
        );
        assert!(
            private_tmp(&t("private_tmp='always'"), "").unwrap()
                && !private_tmp(&t("private_tmp='never'"), "p2").unwrap()
        );
        assert!(private_tmp(&t("private_tmp='yes'"), "p2").is_err());
        assert_eq!(
            ssot()["desktop"]["nested"]["private_tmp"].as_str(),
            Some("seat")
        );
    }
    #[test]
    fn only_the_bwrap_rename_race_is_retried() {
        assert!(bwrap_bind_race("bwrap: Can't bind mount /dev/null on /tmp/mios-hypr3d-pad.bin: Unable to remount destination \"/newroot/tmp/mios-hypr3d-pad.bin\" with correct flags: Invalid argument"));
        assert!(!bwrap_bind_race(
            "bwrap: Can't find source path /x: No such file or directory"
        ));
        assert!(!bwrap_bind_race("[ERR] Hyprland exited"));
    }
    #[test]
    fn private_files_are_absolute_files_outside_dev_and_proc() {
        let ok: Value = toml::from_str("private_files=['/tmp/hypr3d-status.txt']").unwrap();
        assert_eq!(
            private_files(&ok).unwrap(),
            vec![PathBuf::from("/tmp/hypr3d-status.txt")]
        );
        for bad in [
            "private_files=['tmp/x']",
            "private_files=['/dev/input/event1']",
            "private_files=['/proc/self/x']",
            "private_files=['/tmp/../etc/passwd']",
        ] {
            assert!(
                private_files(&toml::from_str::<Value>(bad).unwrap()).is_err(),
                "{bad}"
            );
        }
        assert!(
            !private_files(&ssot()["desktop"]["nested"])
                .unwrap()
                .is_empty(),
            "the SSOT privatizes the room plugin's state files"
        );
    }

    fn return_test_child(
        owned: &Path,
        count: usize,
        mut reply: impl FnMut(&Json) -> Json + Send + 'static,
    ) -> thread::JoinHandle<Vec<String>> {
        let listener = UnixListener::bind(owned.join("inputd-control.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        thread::spawn(move || {
            let mut actions = Vec::new();
            while actions.len() < count {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut socket = loop {
                    if let Ok((socket, _)) = listener.accept() {
                        break socket;
                    }
                    assert!(Instant::now() < deadline, "expected child control request");
                    thread::sleep(Duration::from_millis(2));
                };
                let request = read_control_frame(&mut socket, Duration::from_secs(2)).unwrap();
                let mut response = json!({"ok":true,"nonce":request["nonce"],"seat":request["seat"],
                    "launcher_pid":request["launcher_pid"],"launcher_start":request["launcher_start"],"device":request["device"]});
                if request["action"] == "return_capabilities" {
                    response["protocol_version"] = json!(1);
                } else {
                    actions.push(request["action"].as_str().unwrap().to_owned());
                    for (key, value) in reply(&request).as_object().unwrap() {
                        response[key] = value.clone();
                    }
                }
                writeln!(socket, "{response}").unwrap();
            }
            actions
        })
    }

    fn return_test_manifest(parent: &Path, devices: Json, raw: Json) {
        fs::write(parent.join("mios-inputd-active.json"), json!({
            "controller_return_protocol_version":1,
            "bridge_pid":std::process::id(),"bridge_start":devices::start_time(std::process::id()).unwrap(),
            "timestamp_ms":return_time_ms(),"devices":devices,"raw_consumers":raw
        }).to_string()).unwrap();
    }

    #[test]
    fn return_controller_positive_and_negative_controls() {
        // Actual frontend, Unix sockets and registry/descriptor transaction.
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let listener = UnixListener::bind(owned.join("control.sock")).unwrap();
        claim
            .update(json!({"control_socket":owned.join("control.sock")}))
            .unwrap();
        listener.set_nonblocking(true).unwrap();
        let legacy_options = Options {
            seat: Some("review".into()),
            ..Default::default()
        };
        assert!(return_controller(&parent, &registry, &legacy_options)
            .unwrap_err()
            .contains("older controller return protocol"));
        assert!(
            listener.accept().is_err(),
            "legacy sessions receive no mutating request"
        );
        listener.set_nonblocking(false).unwrap();
        claim.update(json!({"control_protocol_version":1})).unwrap();
        let seat_file = registry.join("review.json");
        let original = fs::read(&seat_file).unwrap();
        let mut recycled: Json = serde_json::from_slice(&original).unwrap();
        recycled["launcher_start"] = json!(u64::MAX);
        fs::write(&seat_file, recycled.to_string()).unwrap();
        let options = Options {
            seat: Some("review".into()),
            ..Default::default()
        };
        assert!(return_controller(&parent, &registry, &options)
            .unwrap_err()
            .contains("start time mismatch"));
        fs::write(&seat_file, &original).unwrap();
        symlink(&seat_file, registry.join("foreign.json")).unwrap();
        let foreign = Options {
            seat: Some("foreign".into()),
            ..Default::default()
        };
        assert!(return_controller(&parent, &registry, &foreign)
            .unwrap_err()
            .contains("symlink"));
        let wrong_seat = root_review_request_with(
            &mut claim,
            &registry,
            &parent,
            &owned,
            json!({"action":"return_controller","nonce":"wrong-seat","seat":"foreign"}),
        );
        assert_eq!(wrong_seat["ok"], false);
        assert!(wrong_seat["error"]
            .as_str()
            .unwrap()
            .contains("mismatched seat"));
        let parent_copy = parent.clone();
        let child = return_test_child(&owned, 1, move |request| {
            assert_eq!(request["action"], "release_device");
            assert_eq!(request["seat"], "review");
            assert_eq!(request["launcher_pid"], std::process::id());
            assert!(request["nonce"]
                .as_str()
                .is_some_and(|nonce| !nonce.is_empty()));
            return_test_manifest(
                &parent_copy,
                json!([{"path":"/dev/input/event42","rearmed":true}]),
                json!([]),
            );
            json!({})
        });
        let client = thread::spawn(move || return_controller(&parent, &registry, &options));
        let (socket, _) = listener.accept().unwrap();
        // The caller's paths moved into its thread; the claim keeps authoritative paths.
        let registry = seat_file.parent().unwrap();
        let parent = t.path().join("parent");
        handle_control_connection(socket, &mut claim, registry, &parent, &owned).unwrap();
        let response = client.join().unwrap().unwrap();
        assert_eq!(response["ok"], true);
        assert_eq!(response["returned_device"], "/dev/input/event42");
        assert_eq!(response["parent_acknowledged"], true);
        assert_eq!(response["rearmed"], true);
        assert_eq!(child.join().unwrap(), vec!["release_device"]);
        for record in [&seat_file, &owned.join("session.json")] {
            let record: Json = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
            assert!(record["devices"].as_array().unwrap().is_empty());
            assert_eq!(record["seat"], "review");
        }
    }

    #[test]
    fn return_rejects_legacy_child_without_releasing_its_controller() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let before = fs::read(registry.join("review.json")).unwrap();
        let listener = UnixListener::bind(owned.join("inputd-control.sock")).unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_control_frame(&mut stream, RETURN_IO_TIMEOUT).unwrap();
            assert_eq!(request["action"], "return_capabilities");
            writeln!(
                stream,
                "{}",
                json!({"ok":false,"error":"unsupported action"})
            )
            .unwrap();
        });
        let response = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(response["ok"], false);
        assert_eq!(fs::read(registry.join("review.json")).unwrap(), before);
        worker.join().unwrap();
    }

    fn reject_parent_before_child_contact(changes: Json) {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let manifest = parent.join("mios-inputd-active.json");
        let mut record: Json = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        for (key, value) in changes.as_object().unwrap() {
            if value.is_null() {
                record.as_object_mut().unwrap().remove(key);
            } else {
                record[key] = value.clone();
            }
        }
        fs::write(&manifest, record.to_string()).unwrap();
        let claim_before = fs::read(registry.join("review.json")).unwrap();
        let descriptor_before = fs::read(owned.join("session.json")).unwrap();
        let child = UnixListener::bind(owned.join("inputd-control.sock")).unwrap();
        child.set_nonblocking(true).unwrap();
        let response = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(response["ok"], false);
        assert!(
            child.accept().is_err(),
            "an unsupported or dead parent must be rejected before contacting the child: {response}"
        );
        assert_eq!(
            fs::read(registry.join("review.json")).unwrap(),
            claim_before
        );
        assert_eq!(
            fs::read(owned.join("session.json")).unwrap(),
            descriptor_before
        );
    }

    #[test]
    fn return_parent_compatibility_refuses_unsupported_parent_before_child_contact() {
        for version in [Json::Null, json!(0), json!(2), json!("1")] {
            reject_parent_before_child_contact(
                json!({"controller_return_protocol_version":version}),
            );
        }
    }

    #[test]
    fn return_parent_compatibility_refuses_missing_or_recycled_parent_identity() {
        for identity in [
            json!({"bridge_pid":null}),
            json!({"bridge_start":null}),
            json!({"bridge_pid":0}),
            json!({"bridge_start":u64::MAX}),
        ] {
            reject_parent_before_child_contact(identity);
        }
    }

    #[test]
    fn return_parent_protocol_change_rolls_back_instead_of_certifying_success() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let before = fs::read(registry.join("review.json")).unwrap();
        let parent_copy = parent.clone();
        let child = return_test_child(&owned, 2, move |request| {
            if request["action"] == "release_device" {
                return_test_manifest(
                    &parent_copy,
                    json!([{"path":"/dev/input/event42","rearmed":true}]),
                    json!([]),
                );
                let manifest = parent_copy.join("mios-inputd-active.json");
                let mut record: Json =
                    serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
                record["controller_return_protocol_version"] = json!(2);
                fs::write(manifest, record.to_string()).unwrap();
            }
            json!({})
        });
        let response = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(
            response["ok"], false,
            "an incompatible parent acknowledgement must never certify a return"
        );
        assert_eq!(fs::read(registry.join("review.json")).unwrap(), before);
        assert_eq!(
            child.join().unwrap(),
            vec!["release_device", "abort_release"]
        );
    }

    #[test]
    fn return_defers_held_controls_without_changing_the_claim() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let before = fs::read(registry.join("review.json")).unwrap();
        let child = return_test_child(
            &owned,
            1,
            |_| json!({"ok":false,"reason":"controls_held","deferred":true}),
        );
        let response = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(response["ok"], false);
        assert_eq!(response["reason"], "controls_held");
        assert_eq!(response["deferred"], true);
        assert_eq!(fs::read(registry.join("review.json")).unwrap(), before);
        assert_eq!(child.join().unwrap(), vec!["release_device"]);
    }

    #[test]
    fn return_raw_consumer_conflict_restores_claim_and_reacquires_child() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let before = fs::read(registry.join("review.json")).unwrap();
        let parent_copy = parent.clone();
        let child = return_test_child(&owned, 2, move |_| {
            return_test_manifest(
                &parent_copy,
                json!([]),
                json!([{"path":"/dev/input/event42","error":"EBUSY"}]),
            );
            json!({})
        });
        let response = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(response["ok"], false);
        assert!(response["error"].as_str().unwrap().contains("raw consumer"));
        assert_eq!(fs::read(registry.join("review.json")).unwrap(), before);
        assert_eq!(
            child.join().unwrap(),
            vec!["release_device", "abort_release"]
        );
    }

    #[test]
    fn return_rejects_stale_nonce_and_recovers_the_child() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let before = fs::read(registry.join("review.json")).unwrap();
        let child = return_test_child(&owned, 2, |request| {
            if request["action"] == "release_device" {
                json!({"nonce":"stale-reply"})
            } else {
                json!({})
            }
        });
        let response = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(response["ok"], false);
        assert!(response["error"]
            .as_str()
            .unwrap()
            .contains("does not match"));
        assert_eq!(fs::read(registry.join("review.json")).unwrap(), before);
        assert_eq!(
            child.join().unwrap(),
            vec!["release_device", "abort_release"]
        );
    }

    #[test]
    fn return_control_frames_are_bounded_and_require_a_complete_line() {
        for bytes in [b"{}".to_vec(), vec![b'x'; RETURN_FRAME_BYTES as usize + 2]] {
            let (mut writer, mut reader) = UnixStream::pair().unwrap();
            writer.write_all(&bytes).unwrap();
            drop(writer);
            assert!(read_control_frame(&mut reader, RETURN_IO_TIMEOUT).is_err());
        }
    }

    fn root_review_claim(t: &tempfile::TempDir) -> (PathBuf, PathBuf, PathBuf, devices::Claim) {
        let registry = t.path().join("registry");
        let parent = t.path().join("parent");
        let owned = t.path().join("owned");
        for p in [&registry, &parent, &owned] {
            fs::create_dir(p).unwrap();
        }
        return_test_manifest(&parent, json!([]), json!([]));
        let device = Device {
            path: "/dev/input/event42".into(),
            spec: "pad".into(),
            name: "review-pad".into(),
            kind: "controller".into(),
            virtual_node: false,
            siblings: vec![],
        };
        let descriptor = owned.join("session.json");
        fs::write(
            &descriptor,
            json!({"seat":"review","devices":[device.to_json()]}).to_string(),
        )
        .unwrap();
        let claim = devices::Claim::take(
            &registry,
            "review",
            &[device],
            false,
            json!({"descriptor":descriptor,"runtime":owned,"state":"running"}),
        )
        .unwrap();
        (registry, parent, owned, claim)
    }

    fn root_review_request_with(
        claim: &mut devices::Claim,
        registry: &Path,
        parent: &Path,
        owned: &Path,
        request: Json,
    ) -> Json {
        let (mut client, server) = UnixStream::pair().unwrap();
        let peer = thread::spawn(move || {
            writeln!(client, "{request}").unwrap();
            let mut s = String::new();
            BufReader::new(client).read_line(&mut s).unwrap();
            serde_json::from_str::<Json>(&s).unwrap()
        });
        handle_control_connection(server, claim, registry, parent, owned).unwrap();
        peer.join().unwrap()
    }

    fn root_review_request(
        claim: &mut devices::Claim,
        registry: &Path,
        parent: &Path,
        owned: &Path,
    ) -> Json {
        root_review_request_with(
            claim,
            registry,
            parent,
            owned,
            json!({"action":"return_controller","nonce":"review-request","seat":"review","device":"/dev/input/event42"}),
        )
    }

    #[test]
    fn root_return_review_missing_child_must_preserve_claim_despite_stale_parent_success() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let before = fs::read(registry.join("review.json")).unwrap();
        fs::write(
            parent.join("mios-inputd-active.json"),
            json!({"devices":[{"path":"/dev/input/event42","rearmed":true}],"raw_consumers":[]})
                .to_string(),
        )
        .unwrap();
        let result = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(
            result["ok"], false,
            "missing child release acknowledgement must never certify a return: {result}"
        );
        assert_eq!(
            fs::read(registry.join("review.json")).unwrap(),
            before,
            "missing child must leave claim unchanged"
        );
    }

    #[test]
    fn root_return_review_missing_parent_must_not_report_success() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let before = fs::read(registry.join("review.json")).unwrap();
        let worker = return_test_child(&owned, 2, |_| json!({}));
        let result = root_review_request(&mut claim, &registry, &parent, &owned);
        assert_eq!(
            worker.join().unwrap(),
            vec!["release_device", "abort_release"]
        );
        assert_eq!(fs::read(registry.join("review.json")).unwrap(), before);
        assert_eq!(
            result["ok"], false,
            "missing parent acknowledgement must never report success: {result}"
        );
    }

    #[test]
    fn root_return_review_descriptor_failure_must_leave_registry_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let (registry, _parent, owned, mut claim) = root_review_claim(&t);
        let invalid = owned.join("descriptor-is-directory");
        fs::create_dir(&invalid).unwrap();
        claim.update(json!({"descriptor":invalid})).unwrap();
        let before = fs::read(registry.join("review.json")).unwrap();
        let result = claim.return_controller(&registry, Path::new("/dev/input/event42"));
        assert!(
            result.is_err(),
            "descriptor failure must refuse the registry transaction"
        );
        assert_eq!(fs::read(registry.join("review.json")).unwrap(), before);
    }
    #[test]
    fn return_wait_validates_advertised_scan_cadence() {
        assert_eq!(
            return_parent_wait(&json!({})).unwrap(),
            Duration::from_secs(2)
        );
        for scan in [1, 2000, 60_000] {
            assert_eq!(
                return_parent_wait(&json!({"controller_scan_ms":scan})).unwrap(),
                Duration::from_millis(scan * 2 + 1000)
            );
        }
        for bad in [
            json!(0),
            json!(60_001),
            json!(-1),
            json!("2000"),
            Json::Null,
        ] {
            assert!(return_parent_wait(&json!({"controller_scan_ms":bad})).is_err());
        }
    }

    #[test]
    fn return_frontend_accepts_ack_after_both_vendor_scan_phases() {
        let t = tempfile::tempdir().unwrap();
        let (registry, parent, owned, mut claim) = root_review_claim(&t);
        let manifest_path = parent.join("mios-inputd-active.json");
        let mut manifest = devices::read_return_json(&manifest_path).unwrap();
        manifest["controller_scan_ms"] = json!(2000);
        fs::write(&manifest_path, manifest.to_string()).unwrap();
        let listener = UnixListener::bind(owned.join("control.sock")).unwrap();
        claim
            .update(
                json!({"control_socket":owned.join("control.sock"),"control_protocol_version":1}),
            )
            .unwrap();
        let ack_parent = parent.clone();
        let child = return_test_child(&owned, 1, move |_| {
            let ack_parent = ack_parent.clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(4200));
                return_test_manifest(
                    &ack_parent,
                    json!([{"path":"/dev/input/event42","rearmed":true}]),
                    json!([]),
                );
            });
            json!({})
        });
        let client_parent = parent.clone();
        let client_registry = registry.clone();
        let client = thread::spawn(move || {
            return_controller(
                &client_parent,
                &client_registry,
                &Options {
                    seat: Some("review".into()),
                    ..Default::default()
                },
            )
        });
        let (socket, _) = listener.accept().unwrap();
        handle_control_connection(socket, &mut claim, &registry, &parent, &owned).unwrap();
        let response = client.join().unwrap().unwrap();
        assert_eq!(response["parent_acknowledged"], true);
        assert_eq!(child.join().unwrap(), vec!["release_device"]);
    }

    #[test]
    fn return_rollback_refuses_a_new_live_owner_including_joystick_siblings() {
        for sibling in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let (registry, _, owned, mut claim) = root_review_claim(&t);
            if sibling {
                let mut device = claim.entry()["devices"][0].clone();
                device["siblings"] = json!(["/dev/input/js42"]);
                claim.update(json!({"devices":[device.clone()]})).unwrap();
                fs::write(
                    owned.join("session.json"),
                    json!({"seat":"review","devices":[device]}).to_string(),
                )
                .unwrap();
            }
            let original = claim.entry().clone();
            claim
                .return_controller(&registry, Path::new("/dev/input/event42"))
                .unwrap();
            let after_claim = fs::read(registry.join("review.json")).unwrap();
            let after_descriptor = fs::read(owned.join("session.json")).unwrap();
            let competing = Device {
                path: if sibling {
                    "/dev/input/js42"
                } else {
                    "/dev/input/event42"
                }
                .into(),
                spec: "owned".into(),
                name: "other".into(),
                kind: "controller".into(),
                virtual_node: false,
                siblings: vec![],
            };
            let _other =
                devices::Claim::take(&registry, "other", &[competing], true, json!({})).unwrap();
            assert!(claim
                .restore_return(&registry, &original)
                .unwrap_err()
                .contains("another live seat"));
            assert_eq!(fs::read(registry.join("review.json")).unwrap(), after_claim);
            assert_eq!(
                fs::read(owned.join("session.json")).unwrap(),
                after_descriptor
            );
        }
    }
    #[test]
    fn return_rollback_ignores_retained_nonexclusive_nodes() {
        let t = tempfile::tempdir().unwrap();
        let (registry, _, owned, mut claim) = root_review_claim(&t);
        let retained = Device {
            path: "/dev/input/event43".into(),
            spec: "retained".into(),
            name: "retained".into(),
            kind: "controller".into(),
            virtual_node: false,
            siblings: vec![],
        };
        let devices = json!([claim.entry()["devices"][0].clone(), retained.to_json()]);
        claim.update(json!({"devices":devices})).unwrap();
        fs::write(
            owned.join("session.json"),
            json!({"seat":"review","devices":devices}).to_string(),
        )
        .unwrap();
        let original = claim.entry().clone();
        let _other =
            devices::Claim::take(&registry, "shared", &[retained], false, json!({})).unwrap();
        claim
            .return_controller(&registry, Path::new("/dev/input/event42"))
            .unwrap();
        claim.restore_return(&registry, &original).unwrap();
        assert_eq!(claim.entry(), &original);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "controller_return_live.rs"]
mod controller_return_live;
