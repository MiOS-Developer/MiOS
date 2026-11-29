// AI-hint: [remote.sessions] + [remote.transports] + [remote.vnc] consumer: the desktop session type -> remote transport map with per-host availability (`transports`), the VNC transport into the operator's LIVE MiOS (Hyprland) session -- wayvnc on a dedicated HEADLESS-* output so it works without a physical display, PAM auth inside VeNCrypt X.509 TLS with a host certificate generated on first start (`vnc-enabled`, `vnc-config`, `vnc-serve`, `vnc-stop`) -- and its tailnet-only firewalld allowance (`firewall`).
// AI-related: usr/share/mios/mios.toml [remote.vnc], usr/lib/systemd/user/mios-vnc.service, usr/lib/systemd/system/mios-vnc-firewall.service, usr/lib/pam.d/wayvnc, usr/libexec/mios/mios-rdp, tests/test-remote-desktop.py, usr/share/doc/mios/remote-desktop.md
// AI-functions: Vnc, wayvnc_config, wayvnc_argv, HostFacts, sessions_report, Firewall, firewall_apply, run
//! `mios-gen remote-desktop transports|vnc-enabled|vnc-config|vnc-serve|vnc-stop|firewall`.
//!
//! GNOME Remote Desktop cannot drive Hyprland, so the MiOS session's own transports are the
//! wlroots-protocol ones: RDP through [remote.rdp] (xrdp or the native server, both over wayvnc
//! on UNIX sockets) and plain VNC here. The VNC listener never renders without authentication:
//! `auth = "pam"` checks the operator's own account password (wayvnc runs as the operator, so
//! no other account's password can verify), over TLS with a host certificate generated under
//! the operator's state directory on first start -- never baked into the image. RSA-AES is not
//! offered: the shipped wayvnc build refuses every RSA key it is given (PKCS#1 from openssl or
//! ssh-keygen, PKCS#8), and failing to load one stops the listener.
use serde_json::{json, Value as Json};
use std::{
    fs,
    net::IpAddr,
    path::{Component, Path, PathBuf},
    process::Command,
};
use toml::Value;

/// firewalld service name of the VNC opening (one service, so a scrub finds every opening).
pub const FW_SERVICE: &str = "mios-vnc";
/// PAM service wayvnc authenticates through (wayvnc's own pam_start name).
pub const PAM_SERVICE: &str = "wayvnc";
const UPSTREAM_WAYVNC: &str = "usr/libexec/mios/wayvnc/wayvnc";
const DISTRO_WAYVNC: &str = "usr/bin/wayvnc";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Virtual,
    Mirror,
}

/// The validated [remote.vnc] table plus the [ports].vnc port and the shared tailnet definition
/// ([remote.rdp].tailscale_interface / tailscale_cidrs / lan_cidrs: one canonical copy).
#[derive(Debug, Clone, PartialEq)]
pub struct Vnc {
    pub enabled: bool,
    pub operator_uid: u32,
    pub mode: Mode,
    pub virtual_output: String,
    pub virtual_mode: String,
    pub virtual_position: String,
    pub virtual_workspace: String,
    pub output: String,
    pub keep_virtual_output: bool,
    pub listen_address: String,
    pub port: u16,
    pub max_fps: u32,
    pub keyboard_layout: String,
    pub capture_dmabuf: bool,
    pub auth: String,
    pub cert_dir: String,
    pub cert_days: u32,
    pub wayvnc_binary: String,
    pub allow_tailscale: bool,
    pub allow_lan: bool,
    pub allow_hosting_gateway: bool,
    pub tailscale_interface: String,
    pub tailscale_cidrs: Vec<String>,
    pub lan_cidrs: Vec<String>,
}

fn table<'a>(data: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(data, |v, k| v.get(*k))
}

fn need<'a>(t: &'a Value, key: &str, ctx: &str) -> Result<&'a Value, String> {
    t.get(key).ok_or_else(|| format!("[{ctx}].{key} missing"))
}

fn s(t: &Value, key: &str, ctx: &str) -> Result<String, String> {
    need(t, key, ctx)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("[{ctx}].{key} must be a string"))
}

fn b(t: &Value, key: &str, ctx: &str) -> Result<bool, String> {
    need(t, key, ctx)?
        .as_bool()
        .ok_or_else(|| format!("[{ctx}].{key} must be a boolean"))
}

fn int(t: &Value, key: &str, ctx: &str, lo: i64, hi: i64) -> Result<i64, String> {
    need(t, key, ctx)?
        .as_integer()
        .filter(|n| (lo..=hi).contains(n))
        .ok_or_else(|| format!("[{ctx}].{key} must be an integer {lo}..{hi}"))
}

fn strs(t: &Value, key: &str, ctx: &str) -> Result<Vec<String>, String> {
    match need(t, key, ctx)? {
        Value::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("[{ctx}].{key} entries must be strings"))
            })
            .collect(),
        _ => Err(format!("[{ctx}].{key} must be an array of strings")),
    }
}

/// Output / workspace / unit names reach hyprctl Lua and argv: a plain identifier only.
pub fn plain_name(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'@'))
}

/// `WxH` or `WxH@Hz`, 64..8192 per side, 1..240 Hz.
pub fn valid_mode(v: &str) -> bool {
    let (dims, hz) = match v.split_once('@') {
        Some((d, h)) => (d, Some(h)),
        None => (v, None),
    };
    let ok_dims = dims.split_once('x').is_some_and(|(w, h)| {
        [w, h].iter().all(|n| {
            !n.is_empty()
                && n.bytes().all(|c| c.is_ascii_digit())
                && n.parse::<u32>().is_ok_and(|n| (64..=8192).contains(&n))
        })
    });
    let ok_hz = hz.is_none_or(|h| {
        h.parse::<f64>().is_ok_and(|f| (1.0..=240.0).contains(&f))
            && h.bytes().all(|c| c.is_ascii_digit() || c == b'.')
    });
    ok_dims && ok_hz
}

fn valid_position(v: &str) -> bool {
    v == "auto"
        || v.split_once('x').is_some_and(|(x, y)| {
            [x, y].iter().all(|n| {
                let d = n.strip_prefix('-').unwrap_or(*n);
                !d.is_empty() && d.len() <= 6 && d.bytes().all(|c| c.is_ascii_digit())
            })
        })
}

/// `addr/prefix` with a prefix inside the family's width.
pub fn valid_cidr(v: &str) -> bool {
    v.split_once('/')
        .is_some_and(|(a, p)| match a.parse::<IpAddr>() {
            Ok(IpAddr::V4(_)) => p.parse::<u8>().is_ok_and(|n| n <= 32),
            Ok(IpAddr::V6(_)) => p.parse::<u8>().is_ok_and(|n| n <= 128),
            Err(_) => false,
        })
}

fn relative_plain(v: &str) -> bool {
    let p = Path::new(v);
    !v.is_empty() && p.components().all(|c| matches!(c, Component::Normal(_)))
}

/// [ports].<key> after the multi-stack shift ([ports].stack_id * 10000), as every resolver applies it.
pub fn port_of(data: &Value, key: &str) -> Result<u16, String> {
    let raw = data
        .get("ports")
        .and_then(|p| p.get(key))
        .and_then(Value::as_integer)
        .ok_or_else(|| format!("[ports].{key} missing"))?;
    let shifted = if raw == 53 {
        raw
    } else {
        raw + mios_resolver::stack_offset_of(data)
    };
    u16::try_from(shifted)
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| format!("[ports].{key} = {shifted} is not a TCP port"))
}

impl Vnc {
    pub fn from_ssot(data: &Value) -> Result<Self, String> {
        let ctx = "remote.vnc";
        let t = table(data, &["remote", "vnc"]).ok_or("[remote.vnc] missing")?;
        let rdp = table(data, &["remote", "rdp"])
            .ok_or("[remote.rdp] missing (it holds the tailnet definition)")?;
        // The VNC listener binds [ports].vnc (port_of applies the stack shift).
        data.get("ports")
            .and_then(|p| p.get("vnc"))
            .ok_or("[ports].vnc missing")?;
        let mode = match s(t, "mode", ctx)?.as_str() {
            "virtual" => Mode::Virtual,
            "mirror" => Mode::Mirror,
            other => return Err(format!("[{ctx}].mode {other:?} (virtual|mirror)")),
        };
        let v = Self {
            enabled: b(t, "enabled", ctx)?,
            operator_uid: int(t, "operator_uid", ctx, 1, 4_294_967_294)? as u32,
            mode,
            virtual_output: s(t, "virtual_output", ctx)?,
            virtual_mode: s(t, "virtual_mode", ctx)?,
            virtual_position: s(t, "virtual_position", ctx)?,
            virtual_workspace: s(t, "virtual_workspace", ctx)?,
            output: s(t, "output", ctx)?,
            keep_virtual_output: b(t, "keep_virtual_output", ctx)?,
            listen_address: s(t, "listen_address", ctx)?,
            port: port_of(data, "vnc")?,
            max_fps: int(t, "max_fps", ctx, 1, 240)? as u32,
            keyboard_layout: s(t, "keyboard_layout", ctx)?,
            capture_dmabuf: b(t, "capture_dmabuf", ctx)?,
            auth: s(t, "auth", ctx)?,
            cert_dir: s(t, "cert_dir", ctx)?,
            cert_days: int(t, "cert_days", ctx, 1, 36500)? as u32,
            wayvnc_binary: s(t, "wayvnc_binary", ctx)?,
            allow_tailscale: b(t, "allow_tailscale", ctx)?,
            allow_lan: b(t, "allow_lan", ctx)?,
            allow_hosting_gateway: b(t, "allow_hosting_gateway", ctx)?,
            tailscale_interface: s(rdp, "tailscale_interface", "remote.rdp")?,
            tailscale_cidrs: strs(rdp, "tailscale_cidrs", "remote.rdp")?,
            lan_cidrs: strs(rdp, "lan_cidrs", "remote.rdp")?,
        };
        v.validate()?;
        Ok(v)
    }

    fn validate(&self) -> Result<(), String> {
        let ctx = "remote.vnc";
        if !self.virtual_output.starts_with("HEADLESS-") || !plain_name(&self.virtual_output) {
            return Err(format!(
                "[{ctx}].virtual_output {:?} must be a plain HEADLESS-* name (Hyprland creates only headless outputs on demand)",
                self.virtual_output
            ));
        }
        if !valid_mode(&self.virtual_mode) {
            return Err(format!(
                "[{ctx}].virtual_mode {:?} (WxH or WxH@Hz)",
                self.virtual_mode
            ));
        }
        if !valid_position(&self.virtual_position) {
            return Err(format!(
                "[{ctx}].virtual_position {:?} (auto or XxY)",
                self.virtual_position
            ));
        }
        if !self.virtual_workspace.is_empty() && !plain_name(&self.virtual_workspace) {
            return Err(format!(
                "[{ctx}].virtual_workspace {:?} is not a plain name",
                self.virtual_workspace
            ));
        }
        if !self.output.is_empty() && !plain_name(&self.output) {
            return Err(format!(
                "[{ctx}].output {:?} is not a plain output name",
                self.output
            ));
        }
        if self.listen_address.parse::<IpAddr>().is_err() {
            return Err(format!(
                "[{ctx}].listen_address {:?} is not an IP address",
                self.listen_address
            ));
        }
        let layout_ok = {
            let (l, var) = match self.keyboard_layout.split_once('-') {
                Some((l, v)) => (l, Some(v)),
                None => (self.keyboard_layout.as_str(), None),
            };
            let plain = |x: &str| {
                !x.is_empty()
                    && x.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
            };
            plain(l) && var.is_none_or(plain)
        };
        if !layout_ok {
            return Err(format!(
                "[{ctx}].keyboard_layout {:?} (<layout>[-<variant>])",
                self.keyboard_layout
            ));
        }
        // Never an unauthenticated listener: "pam" is the only mode, and it always rides TLS.
        if self.auth != "pam" {
            return Err(format!(
                "[{ctx}].auth {:?} is not supported: only \"pam\" (the operator's account password over TLS); an unauthenticated VNC listener is never rendered",
                self.auth
            ));
        }
        if !relative_plain(&self.cert_dir) {
            return Err(format!(
                "[{ctx}].cert_dir {:?} must be a plain path relative to $XDG_STATE_HOME",
                self.cert_dir
            ));
        }
        if self.wayvnc_binary != "auto" && !Path::new(&self.wayvnc_binary).is_absolute() {
            return Err(format!(
                "[{ctx}].wayvnc_binary {:?} must be \"auto\" or an absolute path",
                self.wayvnc_binary
            ));
        }
        if !plain_name(&self.tailscale_interface) {
            return Err(format!(
                "[remote.rdp].tailscale_interface {:?} is not an interface name",
                self.tailscale_interface
            ));
        }
        for c in self.tailscale_cidrs.iter().chain(&self.lan_cidrs) {
            if !valid_cidr(c) {
                return Err(format!(
                    "{c:?} is not a CIDR ([remote.rdp].tailscale_cidrs / lan_cidrs)"
                ));
            }
        }
        Ok(())
    }

    /// The wayvnc binary: "auto" = the upstream build (automation/70-bake-wayvnc-upstream.sh) when
    /// installed, else the distro package; an explicit path must exist. Paths are under `root`.
    pub fn binary(&self, root: &Path) -> Option<PathBuf> {
        if self.wayvnc_binary == "auto" {
            [UPSTREAM_WAYVNC, DISTRO_WAYVNC]
                .iter()
                .map(|r| root.join(r))
                .find(|p| is_exe(p))
        } else {
            let p = root.join(self.wayvnc_binary.trim_start_matches('/'));
            is_exe(&p).then_some(p)
        }
    }
}

#[cfg(unix)]
fn is_exe(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_exe(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// Files the VNC transport reads at start: its runtime dir (config, control socket) and the
/// state dir holding the generated TLS material.
#[derive(Debug, Clone, PartialEq)]
pub struct Paths {
    pub runtime: PathBuf,
    pub state: PathBuf,
}

impl Paths {
    pub fn config(&self) -> PathBuf {
        self.runtime.join("wayvnc.config")
    }
    pub fn control(&self) -> PathBuf {
        self.runtime.join("control.sock")
    }
    pub fn cert(&self) -> PathBuf {
        self.state.join("cert.pem")
    }
    pub fn key(&self) -> PathBuf {
        self.state.join("key.pem")
    }
}

/// wayvnc config: authenticated listener on [remote.vnc].listen_address:[ports].vnc. enable_auth
/// and enable_pam are unconditional and the X.509 pair is always given, so the only security type
/// offered is VeNCrypt X509Plain (TLS, then the PAM-checked username/password) -- never None.
pub fn wayvnc_config(v: &Vnc, p: &Paths) -> String {
    format!(
        "# Rendered by mios-gen remote-desktop from /usr/share/mios/mios.toml [remote.vnc] -- do not edit.\n\
         address={}\n\
         port={}\n\
         enable_auth=true\n\
         enable_pam=true\n\
         relax_encryption=false\n\
         certificate_file={}\n\
         private_key_file={}\n",
        v.listen_address,
        v.port,
        p.cert().display(),
        p.key().display()
    )
}

/// wayvnc argv for one output. --disable-resizing: a wlr-output-management resize re-lists
/// every head and Hyprland then replaced the physical monitor's rule ([remote.rdp] notes).
pub fn wayvnc_argv(v: &Vnc, binary: &Path, p: &Paths, output: &str) -> Vec<String> {
    let mut a = vec![
        binary.display().to_string(),
        "-C".into(),
        p.config().display().to_string(),
        "-S".into(),
        p.control().display().to_string(),
        "-o".into(),
        output.into(),
        "-f".into(),
        v.max_fps.to_string(),
        "-k".into(),
        v.keyboard_layout.clone(),
        "-R".into(),
        "-L".into(),
        "info".into(),
    ];
    if v.capture_dmabuf {
        a.push("-g".into());
    }
    a
}

fn lua_str(v: &str) -> String {
    format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
}

/// hyprctl Lua for the virtual output's monitor rule and (optional) default workspace.
pub fn virtual_output_lua(v: &Vnc) -> Vec<String> {
    let mut out = vec![format!(
        "hl.monitor({{output = {}, mode = {}, position = {}, scale = 1}})",
        lua_str(&v.virtual_output),
        lua_str(&v.virtual_mode),
        lua_str(&v.virtual_position)
    )];
    if !v.virtual_workspace.is_empty() {
        let sel = if v.virtual_workspace.bytes().all(|c| c.is_ascii_digit()) {
            v.virtual_workspace.clone()
        } else {
            format!("name:{}", v.virtual_workspace)
        };
        out.push(format!(
            "hl.workspace_rule({{workspace = {}, monitor = {}, default = true}})",
            lua_str(&sel),
            lua_str(&v.virtual_output)
        ));
    }
    out
}

// ------------------------------------------------------------------ host facts + session map

/// What this host can serve, read-only from sysfs/procfs (alternative roots for tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFacts {
    /// A WSL guest (MiOS-DEV): the tailnet ends on the Windows host.
    pub wsl: bool,
    /// A DRM device with KMS connectors (a Blade GPU, a VM's virtio-gpu); Hyprland's DRM backend
    /// needs one even with no monitor attached.
    pub kms: bool,
    /// A DRM render node (a WSL guest has vgem's): mutter --headless renders through GBM on it.
    pub render_node: bool,
}

impl HostFacts {
    pub fn probe(sys: &Path, proc_: &Path) -> Self {
        let drm: Vec<String> = fs::read_dir(sys.join("class/drm"))
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        let kms = drm
            .iter()
            .any(|n| n.starts_with("card") && n.contains('-') && !n.starts_with("card-"));
        let render_node = drm.iter().any(|n| n.starts_with("renderD"));
        let wsl = proc_.join("sys/fs/binfmt_misc/WSLInterop").exists()
            || fs::read_to_string(proc_.join("version"))
                .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"));
        Self {
            wsl,
            kms,
            render_node,
        }
    }

    pub fn json(&self) -> Json {
        json!({"wsl": self.wsl, "kms": self.kms, "render_node": self.render_node})
    }
}

/// Why a compositor cannot run here, or None when it can.
pub fn compositor_blocker(compositor: &str, h: &HostFacts) -> Option<String> {
    match compositor {
        "" => None,
        "hyprland" if h.kms => None,
        "hyprland" if h.wsl => Some(
            "Hyprland needs a KMS device or a parent compositor with linux-dmabuf v4: this WSL guest has \
             neither (vgem only, no vkms; WSLg offers no linux-dmabuf; a headless mutter parent offers v3)"
                .into(),
        ),
        "hyprland" => Some("Hyprland needs a DRM device with KMS connectors; this host has none".into()),
        "mutter" if h.render_node || h.kms => None,
        "mutter" => Some("mutter --headless needs a DRM render node; this host has none".into()),
        other => Some(format!("unknown compositor {other:?}")),
    }
}

fn unit_present(root: &Path, scope: &str, unit: &str) -> bool {
    let dirs: &[&str] = if scope == "user" {
        &["usr/lib/systemd/user", "etc/systemd/user"]
    } else {
        &["usr/lib/systemd/system", "etc/systemd/system"]
    };
    dirs.iter().any(|d| root.join(d).join(unit).exists())
}

/// One transport, resolved: protocol, port, serving unit and whether this host can serve it.
fn transport_json(
    data: &Value,
    root: &Path,
    name: &str,
    blocker: Option<&str>,
) -> Result<Json, String> {
    let ctx = format!("remote.transports.{name}");
    let t =
        table(data, &["remote", "transports", name]).ok_or_else(|| format!("[{ctx}] missing"))?;
    let protocol = s(t, "protocol", &ctx)?;
    if !matches!(protocol.as_str(), "rdp" | "vnc" | "ssh" | "http" | "https") {
        return Err(format!(
            "[{ctx}].protocol {protocol:?} (rdp|vnc|ssh|http|https)"
        ));
    }
    let port_key = s(t, "port", &ctx)?;
    let port = port_of(data, &port_key)?;
    let unit = s(t, "unit", &ctx)?;
    let scope = s(t, "scope", &ctx)?;
    if !matches!(scope.as_str(), "system" | "user") || !plain_name(&unit) {
        return Err(format!(
            "[{ctx}] needs scope system|user and a plain unit name"
        ));
    }
    let provided_by = s(t, "provided_by", &ctx)?;
    let clients = strs(t, "clients", &ctx)?;
    let mut reason = blocker.map(str::to_owned);
    if reason.is_none() && !unit_present(root, &scope, &unit) {
        reason = Some(format!("{scope} unit {unit} is not installed"));
    }
    if reason.is_none() && !provided_by.is_empty() {
        let path: Vec<&str> = provided_by.split('.').collect();
        match table(data, &path)
            .and_then(|p| p.get("enabled"))
            .and_then(Value::as_bool)
        {
            Some(true) => {}
            Some(false) => reason = Some(format!("[{provided_by}].enabled = false")),
            None => {
                return Err(format!(
                    "[{ctx}].provided_by names [{provided_by}], which has no boolean enabled"
                ));
            }
        }
    }
    // What a client opens once the host is known ({host} = the node's tailnet name or address).
    let uri_template = format!("{protocol}://{{host}}:{port}");
    Ok(json!({
        "object": "mios.remote_transport",
        "name": name,
        "protocol": protocol,
        "port_key": port_key,
        "port": port,
        "uri_template": uri_template,
        "unit": unit,
        "scope": scope,
        "provided_by": provided_by,
        "clients": clients,
        "available": reason.is_none(),
        "reason": reason,
    }))
}

/// The session type -> transport map ([remote.sessions]), each transport resolved for this host.
/// OpenAI list shape: {"object": "list", "data": [...]}; a session's `default` is its first
/// available transport.
pub fn sessions_report(
    data: &Value,
    root: &Path,
    host: &HostFacts,
    only: Option<&str>,
) -> Result<Json, String> {
    let sessions = table(data, &["remote", "sessions"]).ok_or("[remote.sessions] missing")?;
    let order = strs(sessions, "order", "remote.sessions")?;
    if let Some(o) = only {
        if !order.iter().any(|x| x == o) {
            return Err(format!(
                "unknown session type {o:?} (one of {})",
                order.join(", ")
            ));
        }
    }
    let mut out = Vec::new();
    for name in &order {
        if only.is_some_and(|o| o != name) {
            continue;
        }
        let ctx = format!("remote.sessions.{name}");
        let t = sessions
            .get(name.as_str())
            .ok_or_else(|| format!("[{ctx}] missing (named in order)"))?;
        let compositor = s(t, "compositor", &ctx)?;
        let blocker = compositor_blocker(&compositor, host);
        let names = strs(t, "transports", &ctx)?;
        if names.is_empty() {
            return Err(format!("[{ctx}].transports is empty"));
        }
        let transports = names
            .iter()
            .map(|n| transport_json(data, root, n, blocker.as_deref()))
            .collect::<Result<Vec<_>, _>>()?;
        let default = transports
            .iter()
            .find(|t| t["available"] == Json::Bool(true))
            .map(|t| t["name"].clone())
            .unwrap_or(Json::Null);
        out.push(json!({
            "object": "mios.remote_session",
            "type": name,
            "label": s(t, "label", &ctx)?,
            "desktop_names": strs(t, "desktop_names", &ctx)?,
            "session_files": strs(t, "session_files", &ctx)?,
            "compositor": compositor,
            "available": blocker.is_none(),
            "reason": blocker,
            "default": default,
            "transports": transports,
        }));
    }
    Ok(json!({"object": "list", "host": host.json(), "data": out}))
}

// ------------------------------------------------------------------ firewall

/// firewall-cmd, behind a trait so the plan runs against an in-memory fake in tests.
pub trait Firewall {
    /// Run a query; Some(stdout) on exit 0.
    fn query(&mut self, args: &[String]) -> Option<String>;
    /// Run a change; true on exit 0.
    fn apply(&mut self, args: &[String]) -> bool;
}

pub struct FirewallCmd(pub PathBuf);

impl Firewall for FirewallCmd {
    fn query(&mut self, args: &[String]) -> Option<String> {
        let o = Command::new(&self.0).args(args).output().ok()?;
        o.status
            .success()
            .then(|| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    }
    fn apply(&mut self, args: &[String]) -> bool {
        Command::new(&self.0)
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    }
}

fn a(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|x| (*x).to_owned()).collect()
}

fn rich(cidr: &str) -> String {
    let fam = if cidr.contains(':') { "ipv6" } else { "ipv4" };
    format!("rule family=\"{fam}\" source address=\"{cidr}\" service name=\"{FW_SERVICE}\" accept")
}

fn zone_of(fw: &mut dyn Firewall, iface: &str) -> Option<String> {
    fw.query(&a(&[
        "--permanent",
        &format!("--get-zone-of-interface={iface}"),
    ]))
    .filter(|z| !z.is_empty() && z != "no zone")
}

/// The default IPv4 route from /proc/net/route: (interface, gateway).
pub fn default_route(route_table: &str) -> Option<(String, IpAddr)> {
    route_table.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 3 || f[1] != "00000000" {
            return None;
        }
        let gw = u32::from_str_radix(f[2], 16).ok().filter(|g| *g != 0)?;
        Some((
            f[0].to_owned(),
            IpAddr::V4(std::net::Ipv4Addr::from(gw.to_le_bytes())),
        ))
    })
}

/// Reconcile the mios-vnc service: scrub every zone, then open [ports].vnc only on the tailnet
/// zone (the zone holding tailscale_interface when it is a dedicated one, else source rich rules
/// for tailscale_cidrs), lan_cidrs with allow_lan, and -- on a WSL guest -- the single
/// default-route gateway address the Windows portproxy connects from (allow_hosting_gateway).
/// Returns what is open, or an empty list when the port is closed everywhere.
pub fn firewall_apply(
    v: &Vnc,
    fw: &mut dyn Firewall,
    host: &HostFacts,
    route: Option<(String, IpAddr)>,
) -> Result<Vec<String>, String> {
    if fw.query(&a(&["--state"])).is_none() {
        return Ok(vec!["firewalld not running; nothing to reconcile".into()]);
    }
    let port = format!("{}/tcp", v.port);
    let services = fw
        .query(&a(&["--permanent", "--get-services"]))
        .unwrap_or_default();
    if !services.split_whitespace().any(|x| x == FW_SERVICE) {
        fw.apply(&a(&["--permanent", &format!("--new-service={FW_SERVICE}")]));
    }
    let svc = format!("--service={FW_SERVICE}");
    fw.apply(&a(&["--permanent", &svc, "--set-short=MiOS VNC"]));
    fw.apply(&a(&[
        "--permanent",
        &svc,
        "--set-description=VNC into the MiOS live desktop (wayvnc, [remote.vnc])",
    ]));
    for p in fw
        .query(&a(&["--permanent", &svc, "--get-ports"]))
        .unwrap_or_default()
        .split_whitespace()
    {
        if p != port {
            fw.apply(&a(&["--permanent", &svc, &format!("--remove-port={p}")]));
        }
    }
    fw.apply(&a(&["--permanent", &svc, &format!("--add-port={port}")]));

    let zones = fw
        .query(&a(&["--permanent", "--get-zones"]))
        .ok_or("firewall-cmd --get-zones failed")?;
    for z in zones.split_whitespace() {
        let zone = format!("--zone={z}");
        if fw
            .query(&a(&[
                "--permanent",
                &zone,
                &format!("--query-service={FW_SERVICE}"),
            ]))
            .is_some()
        {
            fw.apply(&a(&[
                "--permanent",
                &zone,
                &format!("--remove-service={FW_SERVICE}"),
            ]));
        }
        if fw
            .query(&a(&["--permanent", &zone, &format!("--query-port={port}")]))
            .is_some()
        {
            fw.apply(&a(&[
                "--permanent",
                &zone,
                &format!("--remove-port={port}"),
            ]));
        }
        let rules = fw
            .query(&a(&["--permanent", &zone, "--list-rich-rules"]))
            .unwrap_or_default();
        for r in rules
            .lines()
            .filter(|r| r.contains(&format!("service name=\"{FW_SERVICE}\"")))
        {
            fw.apply(&a(&[
                "--permanent",
                &zone,
                &format!("--remove-rich-rule={}", r.trim()),
            ]));
        }
    }

    let mut opened = Vec::new();
    if v.enabled {
        let def = fw
            .query(&a(&["--get-default-zone"]))
            .ok_or("firewall-cmd --get-default-zone failed")?;
        if v.allow_tailscale {
            let tz = zone_of(fw, &v.tailscale_interface);
            match tz {
                Some(z) if z != def && !matches!(z.as_str(), "public" | "drop" | "block") => {
                    fw.apply(&a(&[
                        "--permanent",
                        &format!("--zone={z}"),
                        &format!("--add-service={FW_SERVICE}"),
                    ]));
                    opened.push(format!("zone {z} ({})", v.tailscale_interface));
                }
                other => {
                    let z = other.unwrap_or_else(|| def.clone());
                    for c in &v.tailscale_cidrs {
                        fw.apply(&a(&[
                            "--permanent",
                            &format!("--zone={z}"),
                            &format!("--add-rich-rule={}", rich(c)),
                        ]));
                    }
                    opened.push(format!("zone {z} from {}", v.tailscale_cidrs.join(" ")));
                }
            }
        }
        let route_zone = route
            .as_ref()
            .and_then(|(iface, _)| zone_of(fw, iface))
            .unwrap_or_else(|| def.clone());
        if v.allow_lan && !v.lan_cidrs.is_empty() {
            let mut lz = vec![def.clone(), route_zone.clone()];
            lz.dedup();
            for z in lz {
                for c in &v.lan_cidrs {
                    fw.apply(&a(&[
                        "--permanent",
                        &format!("--zone={z}"),
                        &format!("--add-rich-rule={}", rich(c)),
                    ]));
                }
                opened.push(format!("zone {z} from {}", v.lan_cidrs.join(" ")));
            }
        }
        if v.allow_hosting_gateway && host.wsl {
            if let Some((_, IpAddr::V4(gw))) = &route {
                let c = format!("{gw}/32");
                fw.apply(&a(&[
                    "--permanent",
                    &format!("--zone={route_zone}"),
                    &format!("--add-rich-rule={}", rich(&c)),
                ]));
                opened.push(format!("zone {route_zone} from the WSL host gateway {c}"));
            }
        }
    }
    fw.apply(&a(&["--reload"]));
    Ok(opened)
}

// ------------------------------------------------------------------ live session

/// Newest Hyprland SESSION instance under `rt` whose lock-file PID is alive: (signature, wayland
/// socket). Nested instances (WAYLAND_DISPLAY or DISPLAY in their initial environment) are never
/// the operator's session -- the same rule as mios-rdp's _live_instance.
pub fn live_instance(rt: &Path, proc_: &Path) -> Option<(String, String)> {
    let mut best: Option<(std::time::SystemTime, String, String)> = None;
    for e in fs::read_dir(rt.join("hypr")).ok()?.filter_map(|e| e.ok()) {
        let lock = e.path().join("hyprland.lock");
        let Ok(text) = fs::read_to_string(&lock) else {
            continue;
        };
        let mut lines = text.lines();
        let (Some(pid), Some(wl)) = (lines.next(), lines.next()) else {
            continue;
        };
        if pid.is_empty() || !pid.bytes().all(|c| c.is_ascii_digit()) || !proc_.join(pid).is_dir() {
            continue;
        }
        if let Ok(env) = fs::read(proc_.join(pid).join("environ")) {
            if env.split(|c| *c == 0).any(|kv| {
                (kv.starts_with(b"WAYLAND_DISPLAY=") && kv.len() > 16)
                    || (kv.starts_with(b"DISPLAY=") && kv.len() > 8)
            }) {
                continue;
            }
        }
        if wl.is_empty() || !rt.join(wl).exists() {
            continue;
        }
        let t = fs::metadata(&lock)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        let sig = e.file_name().to_string_lossy().into_owned();
        if best.as_ref().is_none_or(|(bt, _, _)| t >= *bt) {
            best = Some((t, sig, wl.to_owned()));
        }
    }
    best.map(|(_, s, w)| (s, w))
}

fn hyprctl(sig: &str, wl: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new("hyprctl")
        .args(args)
        .env("HYPRLAND_INSTANCE_SIGNATURE", sig)
        .env("WAYLAND_DISPLAY", wl)
        .output()
        .map_err(|e| format!("hyprctl: {e}"))?;
    let out = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    if o.status.success() {
        Ok(out)
    } else {
        Err(format!("hyprctl {}: {out}", args.join(" ")))
    }
}

fn monitors(sig: &str, wl: &str) -> Vec<Json> {
    hyprctl(sig, wl, &["-j", "monitors", "all"])
        .ok()
        .and_then(|t| serde_json::from_str::<Json>(&t).ok())
        .and_then(|j| j.as_array().cloned())
        .unwrap_or_default()
}

fn openssl(args: &[&str]) -> Result<(), String> {
    let o = Command::new("openssl")
        .args(args)
        .output()
        .map_err(|e| format!("openssl: {e}"))?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!(
            "openssl {}: {}",
            args[0],
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// Self-signed X.509 host cert + key, generated once (0600 in a 0700 dir) and renewed a day
/// before expiry. Never in the image, never in a tracked path.
pub fn ensure_tls(v: &Vnc, p: &Paths, host: &str) -> Result<(), String> {
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let mut db = fs::DirBuilder::new();
    db.recursive(true);
    #[cfg(unix)]
    db.mode(0o700);
    db.create(&p.state)
        .map_err(|e| format!("{}: {e}", p.state.display()))?;
    // An existing directory keeps its mode on create: the key never sits in a readable one.
    #[cfg(unix)]
    fs::set_permissions(&p.state, fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    let fresh = p.cert().is_file()
        && p.key().is_file()
        && Command::new("openssl")
            .args(["x509", "-in"])
            .arg(p.cert())
            .args(["-noout", "-checkend", "86400"])
            .output()
            .is_ok_and(|o| o.status.success());
    if !fresh {
        let (key_new, cert_new) = (p.state.join("key.pem.new"), p.state.join("cert.pem.new"));
        openssl(&[
            "req",
            "-x509",
            "-newkey",
            "rsa:3072",
            "-sha256",
            "-nodes",
            "-days",
            &v.cert_days.to_string(),
            "-subj",
            &format!("/CN={host}"),
            "-addext",
            &format!("subjectAltName=DNS:{host}"),
            "-addext",
            "extendedKeyUsage=serverAuth",
            "-keyout",
            &key_new.display().to_string(),
            "-out",
            &cert_new.display().to_string(),
        ])?;
        fs::rename(&key_new, p.key()).map_err(|e| e.to_string())?;
        fs::rename(&cert_new, p.cert()).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    for f in [p.key(), p.cert()] {
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("new");
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    o.mode(0o600);
    let mut f = o
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    use std::io::Write;
    f.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn default_paths(
    v: &Vnc,
    runtime: Option<PathBuf>,
    state: Option<PathBuf>,
) -> Result<Paths, String> {
    let runtime = runtime
        .or_else(|| std::env::var_os("XDG_RUNTIME_DIR").map(|r| PathBuf::from(r).join("mios-vnc")))
        .ok_or("XDG_RUNTIME_DIR missing")?;
    let state = match state {
        Some(s) => s,
        None => std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
            .ok_or("neither XDG_STATE_HOME nor HOME is set")?
            .join(&v.cert_dir),
    };
    Ok(Paths { runtime, state })
}

fn pam_present(root: &Path) -> bool {
    ["usr/lib/pam.d", "etc/pam.d"]
        .iter()
        .any(|d| root.join(d).join(PAM_SERVICE).is_file())
}

/// ExecCondition of mios-vnc.service: Ok only when the transport can start authenticated.
pub fn check_enabled(v: &Vnc, root: &Path) -> Result<String, String> {
    if !v.enabled {
        return Err("[remote.vnc].enabled = false; the VNC transport stays off".into());
    }
    let bin = v
        .binary(root)
        .ok_or("no wayvnc binary ([remote.vnc].wayvnc_binary); the VNC transport stays off")?;
    if !pam_present(root) {
        return Err(format!(
            "PAM service {PAM_SERVICE} is not installed (usr/lib/pam.d/{PAM_SERVICE}); refusing an unauthenticated VNC listener"
        ));
    }
    Ok(format!(
        "VNC transport enabled ({} on port {})",
        bin.display(),
        v.port
    ))
}

#[cfg(unix)]
fn current_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

fn short_hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|h| h.trim().split('.').next().unwrap_or("").to_owned())
        .filter(|h| plain_name(h))
        .unwrap_or_else(|| "mios".into())
}

/// ExecStart of mios-vnc.service: resolve the live session, create (virtual) or pick (mirror)
/// the output, generate TLS material once, render the config and exec wayvnc.
#[cfg(unix)]
fn serve(v: &Vnc, root: &Path, paths: &Paths) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    check_enabled(v, root)?;
    if current_uid() != Some(v.operator_uid) {
        return Err(format!(
            "not the operator (uid {}); the VNC transport shares only the operator's session",
            v.operator_uid
        ));
    }
    let rt = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or("XDG_RUNTIME_DIR missing")?;
    let (sig, wl) = live_instance(&rt, Path::new("/proc")).ok_or("no live Hyprland session")?;
    let output = match v.mode {
        Mode::Virtual => {
            if !monitors(&sig, &wl)
                .iter()
                .any(|m| m["name"] == v.virtual_output.as_str())
            {
                for lua in virtual_output_lua(v) {
                    hyprctl(&sig, &wl, &["eval", &lua])?;
                }
                hyprctl(
                    &sig,
                    &wl,
                    &["output", "create", "headless", &v.virtual_output],
                )?;
            }
            let mut seen = false;
            for _ in 0..30 {
                if monitors(&sig, &wl)
                    .iter()
                    .any(|m| m["name"] == v.virtual_output.as_str())
                {
                    seen = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if !seen {
                return Err(format!("Hyprland did not create {}", v.virtual_output));
            }
            v.virtual_output.clone()
        }
        Mode::Mirror => {
            if v.output.is_empty() {
                monitors(&sig, &wl)
                    .iter()
                    .find(|m| m["focused"] == Json::Bool(true))
                    .and_then(|m| m["name"].as_str().map(str::to_owned))
                    .ok_or("no focused output to mirror")?
            } else {
                v.output.clone()
            }
        }
    };
    let bin = v.binary(root).ok_or("no wayvnc binary")?;
    ensure_tls(v, paths, &short_hostname())?;
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&paths.runtime)
            .map_err(|e| format!("{}: {e}", paths.runtime.display()))?;
    }
    let _ = fs::remove_file(paths.control());
    write_private(&paths.config(), &wayvnc_config(v, paths))?;
    let argv = wayvnc_argv(v, &bin, paths, &output);
    eprintln!(
        "[mios-vnc] wayvnc on {}:{} (output {output}, PAM over TLS) in {wl} ({sig})",
        v.listen_address, v.port
    );
    let err = Command::new(&argv[0])
        .args(&argv[1..])
        .env("HYPRLAND_INSTANCE_SIGNATURE", &sig)
        .env("WAYLAND_DISPLAY", &wl)
        .exec();
    Err(format!("exec {}: {err}", argv[0]))
}

#[cfg(not(unix))]
fn serve(_v: &Vnc, _root: &Path, _paths: &Paths) -> Result<(), String> {
    Err("vnc-serve runs only on Linux".into())
}

/// ExecStopPost: remove the virtual output unless keep_virtual_output (never fails the stop).
fn stop(v: &Vnc) -> String {
    if v.mode != Mode::Virtual || v.keep_virtual_output {
        return "virtual output kept".into();
    }
    let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return "XDG_RUNTIME_DIR missing".into();
    };
    match live_instance(&rt, Path::new("/proc")) {
        Some((sig, wl)) => match hyprctl(&sig, &wl, &["output", "remove", &v.virtual_output]) {
            Ok(_) => format!("removed {}", v.virtual_output),
            Err(e) => e,
        },
        None => "no live Hyprland session".into(),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    root: &Path,
    action: &str,
    session: Option<&str>,
    runtime_dir: Option<PathBuf>,
    state_dir: Option<PathBuf>,
    sys: Option<PathBuf>,
    proc_dir: Option<PathBuf>,
    firewall_cmd: Option<PathBuf>,
) -> Result<(), String> {
    let data = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let sys = sys.unwrap_or_else(|| PathBuf::from("/sys"));
    let proc_ = proc_dir.unwrap_or_else(|| PathBuf::from("/proc"));
    match action {
        "transports" => {
            let host = HostFacts::probe(&sys, &proc_);
            let report = sessions_report(&data, root, &host, session)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "vnc-enabled" => {
            let v = Vnc::from_ssot(&data)?;
            eprintln!("[mios-vnc] {}", check_enabled(&v, root)?);
            Ok(())
        }
        "vnc-config" => {
            // Read-only: the rendered config and argv as JSON; creates no file and no output.
            let v = Vnc::from_ssot(&data)?;
            let paths = default_paths(&v, runtime_dir, state_dir)?;
            let bin = v
                .binary(root)
                .unwrap_or_else(|| PathBuf::from(format!("/{DISTRO_WAYVNC}")));
            let (mode, output, lua) = match v.mode {
                Mode::Virtual => ("virtual", v.virtual_output.clone(), virtual_output_lua(&v)),
                Mode::Mirror => ("mirror", v.output.clone(), Vec::new()),
            };
            let target = if output.is_empty() {
                "<focused>"
            } else {
                output.as_str()
            };
            let argv = wayvnc_argv(&v, &bin, &paths, target);
            let doc = json!({
                "object": "mios.remote_vnc_config",
                "enabled": v.enabled,
                "port": v.port,
                "listen_address": v.listen_address,
                "mode": mode,
                "output": output,
                "config_path": paths.config(),
                "config": wayvnc_config(&v, &paths),
                "argv": argv,
                "hyprland_lua": lua,
                "tls": {"certificate_file": paths.cert(), "private_key_file": paths.key()},
                "pam_service": PAM_SERVICE,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "vnc-serve" => {
            let v = Vnc::from_ssot(&data)?;
            let paths = default_paths(&v, runtime_dir, state_dir)?;
            serve(&v, root, &paths)
        }
        "vnc-stop" => {
            let v = Vnc::from_ssot(&data)?;
            eprintln!("[mios-vnc] {}", stop(&v));
            Ok(())
        }
        "firewall" => {
            let v = Vnc::from_ssot(&data)?;
            let host = HostFacts::probe(&sys, &proc_);
            let bin = firewall_cmd.unwrap_or_else(|| PathBuf::from("/usr/bin/firewall-cmd"));
            if !bin.exists() {
                eprintln!("[mios-vnc] firewalld not installed; nothing to reconcile");
                return Ok(());
            }
            let route = fs::read_to_string(proc_.join("net/route"))
                .ok()
                .and_then(|t| default_route(&t));
            let opened = firewall_apply(&v, &mut FirewallCmd(bin), &host, route)?;
            if opened.is_empty() {
                eprintln!(
                    "[mios-vnc] VNC {}/tcp closed everywhere (enabled={})",
                    v.port, v.enabled
                );
            } else {
                eprintln!("[mios-vnc] VNC {}/tcp: {}", v.port, opened.join("; "));
            }
            Ok(())
        }
        other => Err(format!(
            "unknown action {other:?} (transports, vnc-enabled, vnc-config, vnc-serve, vnc-stop, firewall)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const SSOT: &str = r#"
[ports]
rdp = 8300
vnc = 8340
ssh = 8100
ttyd_bash = 8310
[remote.rdp]
enabled = true
tailscale_interface = "tailscale0"
tailscale_cidrs = ["100.64.0.0/10", "fd7a:115c:a1e0::/48"]
lan_cidrs = ["192.168.0.0/16"]
[remote.vnc]
enabled = true
operator_uid = 1000
mode = "virtual"
virtual_output = "HEADLESS-MIOS-VNC"
virtual_mode = "1920x1080@60"
virtual_position = "auto"
virtual_workspace = "vnc"
output = ""
keep_virtual_output = false
listen_address = "::"
max_fps = 60
keyboard_layout = "us"
capture_dmabuf = true
auth = "pam"
cert_dir = "mios/vnc"
cert_days = 3650
wayvnc_binary = "auto"
allow_tailscale = true
allow_lan = false
allow_hosting_gateway = true
[remote.sessions]
order = ["mios", "gnome", "tmux-os"]
[remote.sessions.mios]
label = "MiOS"
desktop_names = ["Hyprland"]
session_files = ["hyprland.desktop"]
compositor = "hyprland"
transports = ["rdp-live", "vnc"]
[remote.sessions.gnome]
label = "GNOME"
desktop_names = ["GNOME"]
session_files = ["gnome.desktop"]
compositor = "mutter"
transports = ["grd-remote-login"]
[remote.sessions.tmux-os]
label = "MiOS-Tmux"
desktop_names = []
session_files = ["tmux-console.desktop"]
compositor = ""
transports = ["ssh", "ttyd"]
[remote.transports.rdp-live]
protocol = "rdp"
port = "rdp"
unit = "xrdp.service"
scope = "system"
provided_by = "remote.rdp"
clients = ["Windows App"]
[remote.transports.vnc]
protocol = "vnc"
port = "vnc"
unit = "mios-vnc.service"
scope = "user"
provided_by = "remote.vnc"
clients = ["TigerVNC"]
[remote.transports.grd-remote-login]
protocol = "rdp"
port = "rdp"
unit = "gnome-remote-desktop.service"
scope = "system"
provided_by = ""
clients = ["Windows App"]
[remote.transports.ssh]
protocol = "ssh"
port = "ssh"
unit = "sshd.service"
scope = "system"
provided_by = ""
clients = ["OpenSSH"]
[remote.transports.ttyd]
protocol = "http"
port = "ttyd_bash"
unit = "mios-ttyd-bash.service"
scope = "system"
provided_by = ""
clients = ["browser"]
"#;

    fn data() -> Value {
        toml::from_str(SSOT).unwrap()
    }

    fn vnc_with(edit: impl FnOnce(&mut toml::Table)) -> Result<Vnc, String> {
        let mut d = data();
        edit(d["remote"]["vnc"].as_table_mut().unwrap());
        Vnc::from_ssot(&d)
    }

    #[test]
    fn config_always_authenticates_over_tls() {
        let v = Vnc::from_ssot(&data()).unwrap();
        let p = Paths {
            runtime: "/run/user/1000/mios-vnc".into(),
            state: "/home/u/.local/state/mios/vnc".into(),
        };
        let c = wayvnc_config(&v, &p);
        for line in [
            "address=::",
            "port=8340",
            "enable_auth=true",
            "enable_pam=true",
            "relax_encryption=false",
            "certificate_file=/home/u/.local/state/mios/vnc/cert.pem",
            "private_key_file=/home/u/.local/state/mios/vnc/key.pem",
        ] {
            assert!(c.lines().any(|l| l == line), "{line} missing from\n{c}");
        }
        // Negative: no key that loads RSA-AES (the shipped wayvnc refuses every RSA key and exits).
        assert!(!c.contains("rsa_private_key_file"), "{c}");
        let argv = wayvnc_argv(
            &v,
            Path::new("/usr/libexec/mios/wayvnc/wayvnc"),
            &p,
            "HEADLESS-MIOS-VNC",
        );
        assert_eq!(
            &argv[..7],
            &[
                "/usr/libexec/mios/wayvnc/wayvnc",
                "-C",
                "/run/user/1000/mios-vnc/wayvnc.config",
                "-S",
                "/run/user/1000/mios-vnc/control.sock",
                "-o",
                "HEADLESS-MIOS-VNC"
            ]
        );
        assert!(argv.contains(&"-R".to_owned()) && argv.contains(&"-g".to_owned()));
        // The positional listen address is never passed: the authenticated config owns address+port.
        assert!(!argv.iter().any(|a| a == "::" || a == "0.0.0.0"));
    }

    #[test]
    fn stack_id_shifts_the_port() {
        let mut d = data();
        d["ports"]
            .as_table_mut()
            .unwrap()
            .insert("stack_id".into(), Value::Integer(1));
        assert_eq!(Vnc::from_ssot(&d).unwrap().port, 18340);
    }

    #[test]
    fn negative_unauthenticated_or_unsafe_values_are_refused() {
        for (k, val) in [
            ("auth", Value::String("none".into())),
            ("auth", Value::String("password".into())),
            ("virtual_output", Value::String("HDMI-A-1".into())),
            (
                "virtual_output",
                Value::String("HEADLESS-X\"); os.exit(".into()),
            ),
            ("virtual_mode", Value::String("1920x1080@999".into())),
            ("virtual_mode", Value::String("big".into())),
            ("virtual_position", Value::String("1x".into())),
            ("listen_address", Value::String("tailnet".into())),
            ("keyboard_layout", Value::String("us;rm".into())),
            ("cert_dir", Value::String("../etc".into())),
            ("cert_dir", Value::String("/etc/mios".into())),
            ("wayvnc_binary", Value::String("wayvnc".into())),
            ("mode", Value::String("both".into())),
        ] {
            assert!(
                vnc_with(|t| {
                    t.insert(k.into(), val.clone());
                })
                .is_err(),
                "{k} = {val:?} accepted"
            );
        }
        assert!(
            vnc_with(|t| {
                t.remove("auth");
            })
            .is_err(),
            "a missing auth key must not default open"
        );
    }

    #[test]
    fn virtual_output_lua_quotes_and_names_the_workspace() {
        let v = Vnc::from_ssot(&data()).unwrap();
        assert_eq!(virtual_output_lua(&v), vec![
            "hl.monitor({output = \"HEADLESS-MIOS-VNC\", mode = \"1920x1080@60\", position = \"auto\", scale = 1})".to_owned(),
            "hl.workspace_rule({workspace = \"name:vnc\", monitor = \"HEADLESS-MIOS-VNC\", default = true})".to_owned(),
        ]);
        let none = vnc_with(|t| {
            t.insert("virtual_workspace".into(), Value::String(String::new()));
        })
        .unwrap();
        assert_eq!(virtual_output_lua(&none).len(), 1);
    }

    fn host(wsl: bool, kms: bool, render: bool) -> HostFacts {
        HostFacts {
            wsl,
            kms,
            render_node: render,
        }
    }

    fn fake_root(units: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for u in units {
            let p = d.path().join(u);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "[Unit]\n").unwrap();
        }
        d
    }

    #[test]
    fn session_map_on_a_blade_defaults_mios_to_rdp_and_gnome_to_grd() {
        let r = fake_root(&[
            "usr/lib/systemd/system/xrdp.service",
            "usr/lib/systemd/user/mios-vnc.service",
            "usr/lib/systemd/system/gnome-remote-desktop.service",
            "usr/lib/systemd/system/sshd.service",
            "usr/lib/systemd/system/mios-ttyd-bash.service",
        ]);
        let j = sessions_report(&data(), r.path(), &host(false, true, true), None).unwrap();
        assert_eq!(j["object"], "list");
        let by = |t: &str| {
            j["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["type"] == t)
                .unwrap()
                .clone()
        };
        assert_eq!(by("mios")["default"], "rdp-live");
        assert_eq!(by("mios")["transports"][1]["port"], 8340);
        assert_eq!(by("mios")["transports"][1]["protocol"], "vnc");
        assert_eq!(
            by("mios")["transports"][1]["uri_template"],
            "vnc://{host}:8340"
        );
        assert_eq!(by("gnome")["default"], "grd-remote-login");
        assert_eq!(
            by("gnome")["transports"][0]["port"],
            8300,
            "GNOME maps onto [ports].rdp"
        );
        assert_eq!(by("tmux-os")["default"], "ssh");
    }

    #[test]
    fn session_map_on_wsl_blocks_hyprland_and_keeps_headless_gnome() {
        let r = fake_root(&[
            "usr/lib/systemd/system/xrdp.service",
            "usr/lib/systemd/user/mios-vnc.service",
            "usr/lib/systemd/system/gnome-remote-desktop.service",
        ]);
        let j = sessions_report(&data(), r.path(), &host(true, false, true), None).unwrap();
        let mios = &j["data"][0];
        assert_eq!(mios["available"], false);
        assert_eq!(mios["default"], Json::Null);
        assert!(mios["reason"].as_str().unwrap().contains("WSL"));
        assert!(mios["transports"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["available"] == false));
        assert_eq!(j["data"][1]["default"], "grd-remote-login");
        // Negative: no render node either -> headless GNOME is unavailable too.
        let none =
            sessions_report(&data(), r.path(), &host(true, false, false), Some("gnome")).unwrap();
        assert_eq!(none["data"][0]["available"], false);
        assert_eq!(none["data"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn disabled_provider_and_missing_unit_are_reported_not_hidden() {
        let r = fake_root(&["usr/lib/systemd/system/xrdp.service"]);
        let mut d = data();
        d["remote"]["vnc"]
            .as_table_mut()
            .unwrap()
            .insert("enabled".into(), Value::Boolean(false));
        let j = sessions_report(&d, r.path(), &host(false, true, true), Some("mios")).unwrap();
        let t = &j["data"][0]["transports"];
        assert_eq!(t[0]["available"], true);
        assert_eq!(
            t[1]["reason"],
            "user unit mios-vnc.service is not installed"
        );
        assert!(sessions_report(&d, r.path(), &host(false, true, true), Some("kde")).is_err());
    }

    #[test]
    fn host_facts_from_sysfs() {
        let d = tempfile::tempdir().unwrap();
        let sys = d.path().join("sys");
        let proc_ = d.path().join("proc");
        fs::create_dir_all(sys.join("class/drm/card0")).unwrap();
        fs::create_dir_all(sys.join("class/drm/renderD128")).unwrap();
        fs::create_dir_all(proc_.join("sys/fs/binfmt_misc")).unwrap();
        fs::write(
            proc_.join("version"),
            "Linux version 6.18.58.1-microsoft-standard-WSL2",
        )
        .unwrap();
        assert_eq!(
            HostFacts::probe(&sys, &proc_),
            host(true, false, true),
            "WSL: vgem card0 has no connectors"
        );
        fs::create_dir_all(sys.join("class/drm/card1-HDMI-A-1")).unwrap();
        fs::write(proc_.join("version"), "Linux version 6.18.0").unwrap();
        assert_eq!(HostFacts::probe(&sys, &proc_), host(false, true, true));
    }

    #[test]
    fn default_route_reads_the_gateway() {
        let t = "Iface\tDestination\tGateway \tFlags\nveth0\t001CA8C0\t00000000\t0001\neth0\t00000000\t017019AC\t0003\n";
        assert_eq!(
            default_route(t),
            Some(("eth0".into(), "172.25.112.1".parse().unwrap()))
        );
        assert_eq!(default_route("Iface\tDestination\tGateway\n"), None);
    }

    /// One fake zone's permanent state: (services, ports, rich rules).
    type Zone = (Vec<String>, Vec<String>, Vec<String>);

    /// In-memory firewalld: zones, interface bindings, services and rich rules.
    #[derive(Default)]
    struct FakeFw {
        running: bool,
        default: String,
        zones: BTreeMap<String, Zone>,
        iface: BTreeMap<String, String>,
        services: Vec<String>,
        log: Vec<String>,
    }

    impl FakeFw {
        fn new(zones: &[&str]) -> Self {
            Self {
                running: true,
                default: "drop".into(),
                zones: zones
                    .iter()
                    .map(|z| ((*z).to_owned(), Default::default()))
                    .collect(),
                ..Default::default()
            }
        }
        fn zone(&self, args: &[String]) -> Option<String> {
            args.iter()
                .find_map(|x| x.strip_prefix("--zone=").map(str::to_owned))
        }
    }

    impl Firewall for FakeFw {
        fn query(&mut self, args: &[String]) -> Option<String> {
            let last = args.last().cloned().unwrap_or_default();
            if last == "--state" {
                return self.running.then(String::new);
            }
            if last == "--get-services" {
                return Some(self.services.join(" "));
            }
            if last == "--get-zones" {
                return Some(self.zones.keys().cloned().collect::<Vec<_>>().join(" "));
            }
            if last == "--get-default-zone" {
                return Some(self.default.clone());
            }
            if last == "--get-ports" {
                return Some(String::new());
            }
            if let Some(i) = last.strip_prefix("--get-zone-of-interface=") {
                return self.iface.get(i).cloned();
            }
            let z = self.zone(args)?;
            let (svc, ports, rules) = self.zones.get(&z)?.clone();
            if let Some(sv) = last.strip_prefix("--query-service=") {
                return svc.iter().any(|x| x == sv).then(String::new);
            }
            if let Some(p) = last.strip_prefix("--query-port=") {
                return ports.iter().any(|x| x == p).then(String::new);
            }
            if last == "--list-rich-rules" {
                return Some(rules.join("\n"));
            }
            None
        }
        fn apply(&mut self, args: &[String]) -> bool {
            let last = args.last().cloned().unwrap_or_default();
            self.log.push(args.join(" "));
            if let Some(sv) = last.strip_prefix("--new-service=") {
                self.services.push(sv.into());
            }
            if let Some(z) = self.zone(args) {
                let e = self.zones.entry(z).or_default();
                if let Some(x) = last.strip_prefix("--add-service=") {
                    e.0.push(x.into());
                }
                if let Some(x) = last.strip_prefix("--remove-service=") {
                    e.0.retain(|y| y != x);
                }
                if let Some(x) = last.strip_prefix("--remove-port=") {
                    e.1.retain(|y| y != x);
                }
                if let Some(x) = last.strip_prefix("--add-rich-rule=") {
                    e.2.push(x.into());
                }
                if let Some(x) = last.strip_prefix("--remove-rich-rule=") {
                    e.2.retain(|y| y != x);
                }
            }
            true
        }
    }

    #[test]
    fn firewall_opens_only_the_tailnet_zone() {
        let v = Vnc::from_ssot(&data()).unwrap();
        let mut fw = FakeFw::new(&["drop", "public", "tailnet"]);
        fw.iface.insert("tailscale0".into(), "tailnet".into());
        fw.zones
            .get_mut("public")
            .unwrap()
            .1
            .push("8340/tcp".into()); // a stale plain opening
        let opened = firewall_apply(&v, &mut fw, &host(false, true, true), None).unwrap();
        assert_eq!(opened, vec!["zone tailnet (tailscale0)".to_owned()]);
        assert_eq!(fw.zones["tailnet"].0, vec![FW_SERVICE.to_owned()]);
        assert!(
            fw.zones["public"].1.is_empty(),
            "stale plain opening scrubbed"
        );
        assert!(fw.zones["public"].0.is_empty() && fw.zones["drop"].0.is_empty());
        assert!(fw
            .log
            .iter()
            .any(|l| l == "--permanent --service=mios-vnc --add-port=8340/tcp"));
        assert_eq!(fw.log.last().unwrap(), "--reload");
    }

    #[test]
    fn firewall_without_a_tailnet_zone_uses_source_rules_never_a_plain_port() {
        let v = Vnc::from_ssot(&data()).unwrap();
        let mut fw = FakeFw::new(&["drop", "public"]);
        let opened = firewall_apply(&v, &mut fw, &host(false, true, true), None).unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(fw.zones["drop"].2, vec![
            "rule family=\"ipv4\" source address=\"100.64.0.0/10\" service name=\"mios-vnc\" accept".to_owned(),
            "rule family=\"ipv6\" source address=\"fd7a:115c:a1e0::/48\" service name=\"mios-vnc\" accept".to_owned(),
        ]);
        assert!(
            fw.zones.values().all(|z| z.0.is_empty() && z.1.is_empty()),
            "no service or bare port in any zone"
        );
    }

    #[test]
    fn firewall_on_a_wsl_guest_admits_only_the_host_gateway() {
        let v = Vnc::from_ssot(&data()).unwrap();
        let mut fw = FakeFw::new(&["public", "trusted"]);
        fw.default = "public".into();
        fw.iface.insert("eth0".into(), "public".into());
        let gw = Some(("eth0".to_owned(), "172.25.112.1".parse().unwrap()));
        let opened = firewall_apply(&v, &mut fw, &host(true, false, true), gw.clone()).unwrap();
        assert!(opened.iter().any(|o| o.contains("172.25.112.1/32")));
        assert!(fw.zones["public"]
            .2
            .iter()
            .any(|r| r.contains("source address=\"172.25.112.1/32\"")));
        assert!(
            !fw.zones["public"]
                .2
                .iter()
                .any(|r| r.contains("172.16.0.0/12")),
            "never the NAT subnet"
        );
        // Negative: the same gateway on a non-WSL host is not admitted.
        let mut bare = FakeFw::new(&["public"]);
        bare.default = "public".into();
        firewall_apply(&v, &mut bare, &host(false, true, true), gw).unwrap();
        assert!(!bare.zones["public"]
            .2
            .iter()
            .any(|r| r.contains("172.25.112.1")));
    }

    #[test]
    fn firewall_disabled_scrubs_and_opens_nothing() {
        let v = vnc_with(|t| {
            t.insert("enabled".into(), Value::Boolean(false));
        })
        .unwrap();
        let mut fw = FakeFw::new(&["drop", "tailnet"]);
        fw.iface.insert("tailscale0".into(), "tailnet".into());
        fw.zones
            .get_mut("tailnet")
            .unwrap()
            .0
            .push(FW_SERVICE.into());
        fw.zones
            .get_mut("drop")
            .unwrap()
            .2
            .push(rich("100.64.0.0/10"));
        let opened = firewall_apply(&v, &mut fw, &host(false, true, true), None).unwrap();
        assert!(opened.is_empty());
        assert!(fw.zones.values().all(|z| z.0.is_empty() && z.2.is_empty()));
        let mut off = FakeFw::new(&["drop"]);
        off.running = false;
        assert_eq!(
            firewall_apply(&v, &mut off, &host(false, true, true), None)
                .unwrap()
                .len(),
            1
        );
        assert!(
            off.log.is_empty(),
            "firewalld not running: no change attempted"
        );
    }

    #[test]
    fn live_instance_skips_dead_and_nested() {
        let d = tempfile::tempdir().unwrap();
        let rt = d.path().join("rt");
        let proc_ = d.path().join("proc");
        for (sig, pid, wl, env) in [
            ("dead", "999999", "wayland-1", ""),
            ("nested", "20", "wayland-2", "WAYLAND_DISPLAY=wayland-0"),
            ("live", "30", "wayland-3", "XDG_SESSION_TYPE=wayland"),
        ] {
            fs::create_dir_all(rt.join("hypr").join(sig)).unwrap();
            fs::write(
                rt.join("hypr").join(sig).join("hyprland.lock"),
                format!("{pid}\n{wl}\n"),
            )
            .unwrap();
            fs::write(rt.join(wl), "").unwrap();
            if pid != "999999" {
                fs::create_dir_all(proc_.join(pid)).unwrap();
                fs::write(proc_.join(pid).join("environ"), format!("{env}\0")).unwrap();
            }
        }
        assert_eq!(
            live_instance(&rt, &proc_),
            Some(("live".into(), "wayland-3".into()))
        );
    }

    #[test]
    fn binary_auto_prefers_the_upstream_build() {
        let d = tempfile::tempdir().unwrap();
        let v = Vnc::from_ssot(&data()).unwrap();
        assert_eq!(v.binary(d.path()), None);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for r in [DISTRO_WAYVNC, UPSTREAM_WAYVNC] {
                let p = d.path().join(r);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(&p, "#!/bin/sh\n").unwrap();
                fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            }
            assert_eq!(v.binary(d.path()), Some(d.path().join(UPSTREAM_WAYVNC)));
            assert!(
                check_enabled(&v, d.path()).is_err(),
                "no PAM service file -> refuse"
            );
            fs::create_dir_all(d.path().join("usr/lib/pam.d")).unwrap();
            fs::write(
                d.path().join("usr/lib/pam.d/wayvnc"),
                "auth include password-auth\n",
            )
            .unwrap();
            assert!(check_enabled(&v, d.path()).is_ok());
        }
    }
}
