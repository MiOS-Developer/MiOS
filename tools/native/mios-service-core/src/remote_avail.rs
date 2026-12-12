// AI-hint: Per-host availability of the remote sessions, shared by `mios-gen remote-desktop transports`, `mios-gen render-guacamole` and the session selector (`miosd sessions`): host facts (WSL guest, KMS, render node), the [remote.sessions] type map and its web apps (the IDE: [remote.sessions].web_apps) with every [remote.transports.*] resolved for one host (the port a client reaches it on, unit, binary, provider switch, secrets.env keys, the provisioner's secret-free record that the server holds its sign-in, [firewall.windows].expose on a WSL guest) and -- probed on the host itself -- what is live now (a listening socket, the operator's live Hyprland session); the [streaming.hosts.*] launch hints with the capability marker that gates them; a Windows host's judgement ([windows.remote] probe: its inventory's local-account facts and a bounded TCP probe of windows_rdp and the Sunshine ports from the selector's host); and Guacamole's stable connection ids and client URLs.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-service-core/src/tailnet.rs, tools/native/mios-gen/src/remote_desktop.rs, tools/native/mios-gen/src/guacamole.rs, tools/native/mios-gen/src/gnome_login.rs, tools/native/mios-gen/src/stream_hosts.rs, src/mios-rs/miosd/src/remote_sessions.rs, src/mios-rs/miosd/src/sessions.rs, usr/libexec/mios/mios-rdp
// AI-functions: port_of, plain_name, HostFacts::probe, HostFacts::assumed, compositor_blocker, live_instance, listening_ports, Live::probe, Live::durable, windows_gate_off, Provisioned::new, read_stamp, provision_spec, provisioners, report, Report::transport, Report::windows_blocker, Report::web_app, stream_launch, stream_blocker, streams, fill, WindowsFacts::from_output, WindowsJudge::from_doc, WindowsJudge::report, probe_tcp, host_label, connection_id, client_identifier, client_path
// A WSL guest's KMS device (vkms, [wsl2.kernel]) is judged by crate::wsl_kms: probed on the guest, its missing step joins the MiOS session's reason.
//! One answer to "can this host serve that session over that transport, and if not, why?".
//!
//! Facts come in two strengths. Durable facts hold until the host is reconfigured: the
//! compositor the hardware allows, the unit and binary installed, the provider's switch,
//! the secrets.env keys a server needs, the provisioner's record that the server holds
//! them, the ports a WSL guest's Windows host forwards.
//! Live facts hold now: a socket listening on the port, the operator's Hyprland session.
//! A peer that cannot be probed is judged on its assumed hardware alone ([`HostFacts::assumed`]).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use toml::Value;

fn at<'a>(data: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted.split('.').try_fold(data, |v, k| v.get(k))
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

/// A value that names another key (`unit = "${MIOS_IDE_UNIT}"`: the code-server transport's unit
/// is the IDE's own, declared once in [ide]) rendered exactly as install.env carries it. A value
/// with no reference is returned as written; one that does not resolve keeps its `${...}`, which
/// the plain-name check then refuses.
fn resolved(data: &Value, raw: String) -> String {
    if !raw.contains("${") {
        return raw;
    }
    let exports =
        mios_resolver::emit::build_exports_map(data, mios_resolver::stack_offset_of(data));
    mios_resolver::expand::expand(&raw, &exports).text
}

fn opt_s(t: &Value, key: &str, ctx: &str) -> Result<String, String> {
    match t.get(key) {
        None => Ok(String::new()),
        Some(v) => v
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("[{ctx}].{key} must be a string")),
    }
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

fn opt_strs(t: &Value, key: &str, ctx: &str) -> Result<Vec<String>, String> {
    if t.get(key).is_none() {
        return Ok(Vec::new());
    }
    strs(t, key, ctx)
}

/// Output / workspace / unit names reach hyprctl Lua and argv: a plain identifier only.
pub fn plain_name(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.' | b'@'))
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

// ------------------------------------------------------------------ host facts

/// What a host's hardware lets it serve, read-only from sysfs/procfs (alternative roots for tests).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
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

    /// The hardware a host that cannot be probed (a peer) is taken to have, by its
    /// systemd-detect-virt class: "wsl" is a WSL guest (vgem's render node, no KMS), "none"
    /// bare metal (a Blade's GPU). Anything else is unknown, and nothing is assumed.
    pub fn assumed(virtualization: &str) -> Option<Self> {
        match virtualization {
            "wsl" => Some(Self {
                wsl: true,
                kms: false,
                render_node: true,
            }),
            "none" => Some(Self {
                wsl: false,
                kms: true,
                render_node: true,
            }),
            _ => None,
        }
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({"wsl": self.wsl, "kms": self.kms, "render_node": self.render_node})
    }
}

/// Why a compositor cannot run here, or None when it can.
pub fn compositor_blocker(compositor: &str, h: &HostFacts) -> Option<String> {
    match compositor {
        "" => None,
        "hyprland" if h.kms => None,
        "hyprland" if h.wsl => Some(
            "Hyprland needs a KMS device or a parent compositor with linux-dmabuf v4: this WSL guest has \
             neither until the vkms device of [wsl2.kernel] is loaded (WSL's kernel has vgem only; WSLg \
             offers no linux-dmabuf; a headless mutter parent offers v3)"
                .into(),
        ),
        "hyprland" => Some("Hyprland needs a DRM device with KMS connectors; this host has none".into()),
        "mutter" if h.render_node || h.kms => None,
        "mutter" => Some("mutter --headless needs a DRM render node; this host has none".into()),
        other => Some(format!("unknown compositor {other:?}")),
    }
}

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

/// TCP ports with a listening socket (/proc/net/tcp and tcp6, state 0A); None when neither
/// table is readable, so "nothing listens" is never claimed without having looked.
pub fn listening_ports(proc_: &Path) -> Option<BTreeSet<u16>> {
    let mut seen = false;
    let mut out = BTreeSet::new();
    for table in ["net/tcp", "net/tcp6"] {
        let Ok(text) = fs::read_to_string(proc_.join(table)) else {
            continue;
        };
        seen = true;
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 4 || f[3] != "0A" {
                continue;
            }
            if let Some(port) = f[1]
                .rsplit(':')
                .next()
                .and_then(|h| u16::from_str_radix(h, 16).ok())
            {
                out.insert(port);
            }
        }
    }
    seen.then_some(out)
}

// ------------------------------------------------------------------ live facts

/// The secrets.env keys this process could see, names only (a value is never kept).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Secrets {
    /// Not readable here (it is root's, 0600): nothing is claimed about it.
    #[default]
    Unknown,
    /// Readable but refused, as its consumers refuse it (Law 11).
    Refused(String),
    /// The keys that hold a non-empty value.
    Set(BTreeSet<String>),
}

/// What only the host itself can tell. Default = nothing probed (a peer, or durable facts only).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Live {
    /// TCP ports something listens on; None = not looked.
    pub listening: Option<BTreeSet<u16>>,
    /// Operator uid -> a live Hyprland session; a uid absent here was not visible.
    pub hyprland: BTreeMap<u32, bool>,
    pub secrets: Secrets,
    /// On a WSL guest without a KMS device: the missing step of its vkms device ([wsl2.kernel],
    /// crate::wsl_kms::missing); None = nothing to add (not WSL, or nothing probed).
    pub wsl_kms: Option<String>,
}

/// <root>/<[paths].etc_dir>/secrets.env, where every server credential lives (Law 11).
fn secrets_file(data: &Value, root: &Path) -> Option<std::path::PathBuf> {
    at(data, "paths.etc_dir")
        .and_then(Value::as_str)
        .filter(|d| d.starts_with('/'))
        .map(|d| root.join(d.trim_start_matches('/')).join("secrets.env"))
}

fn secret_names(path: Option<&Path>) -> Secrets {
    let Some(path) = path else {
        return Secrets::Unknown;
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Secrets::Set(BTreeSet::new());
        }
        Err(_) => return Secrets::Unknown,
    };
    if !meta.is_file() {
        return Secrets::Refused(format!("{} is not a regular file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o7777;
        if mode & 0o077 != 0 {
            return Secrets::Refused(format!(
                "{} is mode {mode:04o}, want 0600 (its consumers refuse it)",
                path.display()
            ));
        }
    }
    let Ok(raw) = fs::read_to_string(path) else {
        return Secrets::Unknown;
    };
    let mut keys = BTreeSet::new();
    for line in raw.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
        if !v.is_empty() {
            keys.insert(k.trim().to_owned());
        }
    }
    Secrets::Set(keys)
}

/// Operator uids whose live session a transport shares ([remote.transports.*].live_session,
/// the uid being its provider's operator_uid).
fn live_session_uids(data: &Value) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    if let Some(t) = at(data, "remote.transports").and_then(Value::as_table) {
        for spec in t.values() {
            if !["live_session", "wsl_live_session"]
                .iter()
                .any(|k| spec.get(*k).and_then(Value::as_bool) == Some(true))
            {
                continue;
            }
            let uid = spec
                .get("provided_by")
                .and_then(Value::as_str)
                .and_then(|p| at(data, p))
                .and_then(|p| p.get("operator_uid"))
                .and_then(Value::as_integer)
                .and_then(|u| u32::try_from(u).ok());
            if let Some(uid) = uid {
                out.insert(uid);
            }
        }
    }
    out
}

impl Live {
    /// Everything this host can tell about itself now, under `root` (its /run, /etc) and `proc_`.
    pub fn probe(data: &Value, root: &Path, proc_: &Path) -> Self {
        let mut hyprland = BTreeMap::new();
        for uid in live_session_uids(data) {
            let rt = root.join(format!("run/user/{uid}"));
            // Only a runtime dir this process may read tells anything (the operator's, or root).
            if fs::read_dir(&rt).is_ok() {
                hyprland.insert(uid, live_instance(&rt, proc_).is_some());
            }
        }
        Self {
            listening: listening_ports(proc_),
            hyprland,
            secrets: secret_names(secrets_file(data, root).as_deref()),
            wsl_kms: crate::wsl_kms::missing(data, root, proc_),
        }
    }

    /// The durable half only (secrets.env), for a render that outlives the moment it ran in.
    pub fn durable(data: &Value, root: &Path) -> Self {
        Self {
            secrets: secret_names(secrets_file(data, root).as_deref()),
            ..Self::default()
        }
    }
}

// ------------------------------------------------------------------ provisioning records

/// The `object` of a provisioning record.
pub const PROVISIONED_OBJECT: &str = "mios.remote_provisioned";

/// The secret-free record a transport's provisioner writes once its server holds the sign-in
/// ([remote.transports.<name>].stamp: the dotted SSOT path of the record's file). It names the
/// port the server was set to and the secrets.env key NAMES it signs in with -- never a value,
/// so it is world-readable and the session selector, running as the operator, can read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provisioned {
    pub object: String,
    pub transport: String,
    pub port: u16,
    /// The server holds the credentials named by `secret_keys`.
    pub credentials: bool,
    #[serde(default)]
    pub secret_keys: Vec<String>,
}

impl Provisioned {
    pub fn new(transport: &str, port: u16, secret_keys: &[String]) -> Self {
        Self {
            object: PROVISIONED_OBJECT.into(),
            transport: transport.to_owned(),
            port,
            credentials: true,
            secret_keys: secret_keys.to_vec(),
        }
    }
}

/// What a provisioning record's file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stamp {
    /// No record: the provisioner has not finished (or the server was never provisioned).
    Absent,
    /// Present but not readable here: nothing is claimed about it.
    Unreadable,
    /// Present but no provisioning record.
    Invalid(String),
    Record(Provisioned),
}

pub fn read_stamp(path: &Path) -> Stamp {
    match fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stamp::Absent,
        Err(_) => Stamp::Unreadable,
        Ok(text) => match serde_json::from_str::<Provisioned>(&text) {
            Ok(p) if p.object == PROVISIONED_OBJECT => Stamp::Record(p),
            Ok(p) => Stamp::Invalid(format!(
                "its object is {:?}, not {PROVISIONED_OBJECT:?}",
                p.object
            )),
            Err(e) => Stamp::Invalid(format!("not a provisioning record ({e})")),
        },
    }
}

/// [remote.transports.<name>].stamp resolved: the record's absolute path, or None when the
/// transport declares no record.
fn stamp_of(data: &Value, t: &Value, ctx: &str) -> Result<Option<String>, String> {
    match opt_s(t, "stamp", ctx)?.as_str() {
        "" => Ok(None),
        path => at(data, path)
            .and_then(Value::as_str)
            .filter(|f| f.starts_with('/') && !f.contains(".."))
            .map(|f| Some(f.to_owned()))
            .ok_or_else(|| {
                format!("[{ctx}].stamp names {path}, which holds no absolute file path")
            }),
    }
}

/// What a provisioner needs to write a transport's record: (transport name, record path,
/// secrets.env key names), for the one transport `provider` ([remote.transports.*].provided_by)
/// provides with a record.
pub fn provision_spec(
    data: &Value,
    provider: &str,
) -> Result<(String, String, Vec<String>), String> {
    let table = at(data, "remote.transports")
        .and_then(Value::as_table)
        .ok_or("[remote.transports] missing")?;
    let mut found = Vec::new();
    for (name, t) in table {
        if t.get("provided_by").and_then(Value::as_str) != Some(provider) {
            continue;
        }
        let ctx = format!("remote.transports.{name}");
        if let Some(stamp) = stamp_of(data, t, &ctx)? {
            let mut keys = Vec::new();
            for path in opt_strs(t, "secrets", &ctx)? {
                if let Some(k) = at(data, &path)
                    .and_then(Value::as_str)
                    .filter(|k| !k.is_empty())
                {
                    keys.push(k.to_owned());
                }
            }
            found.push((name.clone(), stamp, keys));
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!(
            "no [remote.transports.*] provided by [{provider}] declares a stamp"
        )),
        _ => Err(format!(
            "more than one [remote.transports.*] provided by [{provider}] declares a stamp"
        )),
    }
}

/// The provisioner units ([remote.transports.*].provisioner) of the session types this host can
/// run (no compositor blocker) whose provider switch is on, each once, in [remote.sessions]
/// order: what role-apply makes sure is enabled on a Blade and on MiOS-DEV.
pub fn provisioners(data: &Value, host: &HostFacts) -> Result<Vec<String>, String> {
    let sessions = at(data, "remote.sessions").ok_or("[remote.sessions] missing")?;
    let mut out: Vec<String> = Vec::new();
    for name in strs(sessions, "order", "remote.sessions")? {
        let ctx = format!("remote.sessions.{name}");
        let t = sessions
            .get(name.as_str())
            .ok_or_else(|| format!("[{ctx}] missing (named in order)"))?;
        if compositor_blocker(&s(t, "compositor", &ctx)?, host).is_some() {
            continue;
        }
        for tn in strs(t, "transports", &ctx)? {
            let tctx = format!("remote.transports.{tn}");
            let spec = at(data, &tctx).ok_or_else(|| format!("[{tctx}] missing"))?;
            let unit = opt_s(spec, "provisioner", &tctx)?;
            if unit.is_empty() || out.contains(&unit) {
                continue;
            }
            if !plain_name(&unit) || !unit.ends_with(".service") {
                return Err(format!(
                    "[{tctx}].provisioner must be a plain .service unit name"
                ));
            }
            let provider = opt_s(spec, "provided_by", &tctx)?;
            let off = !provider.is_empty()
                && at(data, &provider)
                    .and_then(|p| p.get("enabled"))
                    .and_then(Value::as_bool)
                    == Some(false);
            if !off {
                out.push(unit);
            }
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ the report

/// One server transport, resolved for one host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transport {
    pub object: String,
    pub name: String,
    pub protocol: String,
    /// The [ports] key the transport is declared on ([remote.transports.<name>].port).
    pub declared_port_key: String,
    /// The [ports] key and port a client reaches it on from this host: on a WSL guest the key
    /// its Windows host forwards (the provider's wsl_port_key, else the transport's wsl_port).
    pub port_key: String,
    pub port: u16,
    pub uri_template: String,
    pub unit: String,
    pub scope: String,
    pub provided_by: String,
    pub clients: Vec<String>,
    pub available: bool,
    pub reason: Option<String>,
}

/// One session type ([remote.sessions.<type>]) and its transports on one host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub object: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub label: String,
    pub desktop_names: Vec<String>,
    pub session_files: Vec<String>,
    pub compositor: String,
    pub available: bool,
    pub reason: Option<String>,
    /// The first available transport.
    pub default: Option<String>,
    pub transports: Vec<Transport>,
}

/// One [streaming.hosts.<name>] launch hint and whether this host serves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stream {
    pub object: String,
    pub id: String,
    pub available: bool,
    pub reason: Option<String>,
}

/// How a remote client reaches a host on the tailnet (crate::tailnet's View::reach): its own
/// node, or -- a WSL guest -- its Windows host, whose port forward carries the guest's
/// transports on the ports its report gives them. `reason` = why no address is known (no
/// tailnet view: interop off, no Windows tailscale, the interop account; a stopped backend).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TailnetReach {
    pub object: String,
    /// "tailscaled" (this node's own) or "windows-host" (a WSL guest's Windows host).
    pub via: String,
    /// The tailnet machine a client dials, as a host label.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub dns_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub address: String,
    /// How many tailnet peers the view lists.
    #[serde(default)]
    pub peers: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A host's whole answer, OpenAI list shape. `probed` = live facts were read on the host itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub object: String,
    pub host: HostFacts,
    #[serde(default)]
    pub probed: bool,
    pub data: Vec<Session>,
    #[serde(default)]
    pub streams: Vec<Stream>,
    /// A Windows host's answer ([`WindowsJudge::report`]): its sign-in accounts and the ports the
    /// selector's host reached there. None for a MiOS host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub windows: Option<WindowsHost>,
    /// How a client reaches this host on the tailnet, when its view was read (the selector's
    /// own node, `mios-gen remote-desktop transports`); absent from a report built without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<TailnetReach>,
    /// The web apps the host serves beside its sessions ([remote.sessions].web_apps: the IDE's
    /// code-server), each judged like a session's transport; absent from an older peer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub web_apps: Vec<Transport>,
    /// [remote.apps]: the browser applications beside the sessions (the IDE), each one transport.
    #[serde(default)]
    pub apps: Vec<App>,
}

/// One [remote.apps.<id>] and whether this host serves it (its transport, resolved here).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct App {
    pub object: String,
    pub id: String,
    pub label: String,
    pub available: bool,
    pub reason: Option<String>,
    pub transport: Transport,
}

impl Report {
    pub fn app(&self, id: &str) -> Option<&App> {
        self.apps.iter().find(|a| a.id == id)
    }

    /// The transport of session `kind` declared on [ports] key `port_key`.
    pub fn transport(&self, kind: &str, port_key: &str) -> Option<&Transport> {
        self.data
            .iter()
            .find(|s| s.kind == kind)?
            .transports
            .iter()
            .find(|t| t.declared_port_key == port_key)
    }

    pub fn stream(&self, id: &str) -> Option<&Stream> {
        self.streams.iter().find(|s| s.id == id)
    }

    /// What ruled a Windows host's RDP row out: the [ports] key it dials did not answer, or the
    /// account it signs in as is not a local one. None = nothing known against it.
    pub fn windows_blocker(&self, account: Option<&str>, port_key: &str) -> Option<String> {
        let windows = self.windows.as_ref()?;
        let port = windows
            .ports
            .iter()
            .find(|p| !port_key.is_empty() && p.key == port_key && !p.available);
        let account = account.and_then(|name| {
            windows
                .accounts
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(name) && !a.available)
        });
        port.and_then(|p| p.reason.clone())
            .or_else(|| account.and_then(|a| a.reason.clone()))
    }

    /// The web app ([remote.sessions].web_apps) declared on [ports] key `port_key`.
    pub fn web_app(&self, port_key: &str) -> Option<&Transport> {
        self.web_apps
            .iter()
            .find(|t| t.declared_port_key == port_key)
    }
}

/// The unit file, or the Quadlet podman's generator makes it from (`<name>.container` for
/// `<name>.service`, under users/ for a user unit), is installed under `root`.
fn unit_present(root: &Path, scope: &str, unit: &str) -> bool {
    let (dirs, quadlets): (&[&str], &[&str]) = if scope == "user" {
        (
            &["usr/lib/systemd/user", "etc/systemd/user"],
            &[
                "usr/share/containers/systemd/users",
                "etc/containers/systemd/users",
            ],
        )
    } else {
        (
            &["usr/lib/systemd/system", "etc/systemd/system"],
            &["usr/share/containers/systemd", "etc/containers/systemd"],
        )
    };
    let quadlet = unit
        .strip_suffix(".service")
        .map(|stem| format!("{stem}.container"));
    dirs.iter().any(|d| root.join(d).join(unit).exists())
        || quadlet.is_some_and(|q| quadlets.iter().any(|d| root.join(d).join(&q).is_file()))
}

/// The role-apply capability `unit` needs here and this host lacks: its [blade.requires] entry
/// (keyed by the unit's stem) names markers under MARKERS, all of which must exist.
fn missing_capability(data: &Value, root: &Path, unit: &str) -> Option<String> {
    let stem = unit.strip_suffix(".service").unwrap_or(unit);
    let caps = at(data, "blade.requires")?.get(stem)?.as_array()?;
    caps.iter()
        .filter_map(Value::as_str)
        .find(|cap| !root.join(MARKERS).join(cap).is_file())
        .map(|cap| {
            format!("this host's role does not grant {cap} ([blade.requires].{stem}): no /{MARKERS}/{cap}")
        })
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

/// The ports a WSL guest's Windows host forwards ([firewall.windows].expose); None when the
/// SSOT declares no Windows-side exposure at all (nothing is known about the forward).
fn windows_expose(data: &Value) -> Option<Vec<String>> {
    at(data, "firewall.windows.expose")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

/// The [wsl2] switch a forward waits on ([firewall.windows].requires_wsl2 "<expose key>:<[wsl2] key>")
/// when that switch is off (false, "" or "none"): (the switch, its value). The Windows host's
/// Phase-4 exposure plan reads the same list, so a gated key is neither forwarded nor opened there.
pub fn windows_gate_off(data: &Value, key: &str) -> Option<(String, String)> {
    let gates = at(data, "firewall.windows.requires_wsl2")?.as_array()?;
    gates.iter().filter_map(Value::as_str).find_map(|g| {
        let (k, switch) = g.split_once(':')?;
        if k != key {
            return None;
        }
        let v = at(data, &format!("wsl2.{switch}"));
        let off = match v {
            Some(Value::Boolean(b)) => !b,
            Some(Value::String(s)) => s.is_empty() || s == "none",
            _ => true,
        };
        off.then(|| {
            (
                switch.to_owned(),
                v.map(|v| v.to_string()).unwrap_or_else(|| "unset".into()),
            )
        })
    })
}

fn transport(
    data: &Value,
    root: Option<&Path>,
    host: &HostFacts,
    live: &Live,
    name: &str,
    blocker: Option<&str>,
) -> Result<Transport, String> {
    let ctx = format!("remote.transports.{name}");
    let t = at(data, &ctx).ok_or_else(|| format!("[{ctx}] missing"))?;
    let protocol = s(t, "protocol", &ctx)?;
    if !matches!(protocol.as_str(), "rdp" | "vnc" | "ssh" | "http" | "https") {
        return Err(format!(
            "[{ctx}].protocol {protocol:?} (rdp|vnc|ssh|http|https)"
        ));
    }
    let declared = s(t, "port", &ctx)?;
    port_of(data, &declared)?;
    let unit = resolved(data, s(t, "unit", &ctx)?);
    let scope = s(t, "scope", &ctx)?;
    if !matches!(scope.as_str(), "system" | "user") || !plain_name(&unit) {
        return Err(format!(
            "[{ctx}] needs scope system|user and a plain unit name"
        ));
    }
    let provided_by = s(t, "provided_by", &ctx)?;
    let provider = if provided_by.is_empty() {
        None
    } else {
        let p = at(data, &provided_by);
        match p.and_then(|p| p.get("enabled")).and_then(Value::as_bool) {
            Some(_) => p,
            None => {
                return Err(format!(
                    "[{ctx}].provided_by names [{provided_by}], which has no boolean enabled"
                ))
            }
        }
    };
    // Clients are the protocol's, listed once in [remote.clients]; a per-transport copy is refused.
    if t.get("clients").is_some() {
        return Err(format!(
            "[{ctx}].clients: a transport's clients are its protocol's, listed once in [remote.clients]"
        ));
    }
    let clients = match at(data, "remote.clients") {
        Some(c) => opt_strs(c, &protocol, "remote.clients")?,
        None => Vec::new(),
    };
    let binaries = opt_strs(t, "binaries", &ctx)?;
    if let Some(b) = binaries.iter().find(|b| !b.starts_with('/')) {
        return Err(format!("[{ctx}].binaries: {b:?} is not an absolute path"));
    }
    let mut secret_keys = Vec::new();
    for path in opt_strs(t, "secrets", &ctx)? {
        let key = at(data, &path)
            .and_then(Value::as_str)
            .filter(|k| !k.is_empty())
            .ok_or_else(|| {
                format!("[{ctx}].secrets names {path}, which holds no secrets.env key name")
            })?;
        secret_keys.push(key.to_owned());
    }
    // The provisioner (a system unit) generates the sign-in when it is unset and writes the
    // record once the server holds it; both are named in the reasons.
    let stamp = stamp_of(data, t, &ctx)?;
    let provisioner = opt_s(t, "provisioner", &ctx)?;
    if !provisioner.is_empty() && !plain_name(&provisioner) {
        return Err(format!("[{ctx}].provisioner must be a plain unit name"));
    }
    let flag = |k: &str| {
        t.get(k)
            .map(|v| v.as_bool().ok_or_else(|| format!("[{ctx}].{k} must be a boolean")))
            .transpose()
            .map(|v| v.unwrap_or(false))
    };
    let live_session = flag("live_session")? || (flag("wsl_live_session")? && host.wsl);
    // The port a client dials: on a WSL guest its Windows host forwards each [ports] key on the
    // same port, so the transport is reached on the key the provider (or the transport) moves to there.
    let own_wsl = opt_s(t, "wsl_port", &ctx)?;
    let wsl_key = provider
        .and_then(|p| p.get("wsl_port_key"))
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .or_else(|| (!own_wsl.is_empty()).then(|| own_wsl.clone()));
    let port_key = match (&wsl_key, host.wsl) {
        (Some(k), true) => k.clone(),
        _ => declared.clone(),
    };
    let port = port_of(data, &port_key)?;

    // The first reason found is the one reported: the most basic missing piece.
    fn why(r: &mut Option<String>, cond: bool, text: impl FnOnce() -> String) {
        if r.is_none() && cond {
            *r = Some(text());
        }
    }
    let mut reason = blocker.map(str::to_owned);
    if let Some(root) = root {
        why(&mut reason, !unit_present(root, &scope, &unit), || {
            format!("{scope} unit {unit} is not installed")
        });
        if reason.is_none() {
            reason = missing_capability(data, root, &unit);
        }
    }
    if let Some(p) = provider {
        why(
            &mut reason,
            p.get("enabled").and_then(Value::as_bool) == Some(false),
            || format!("[{provided_by}].enabled = false"),
        );
    }
    if let Some(root) = root {
        why(
            &mut reason,
            !binaries.is_empty()
                && !binaries
                    .iter()
                    .any(|b| is_exe(&root.join(b.trim_start_matches('/')))),
            || format!("{} is not installed", binaries.join(" or ")),
        );
    }
    if !secret_keys.is_empty() {
        let file = at(data, "paths.etc_dir")
            .and_then(Value::as_str)
            .map(|d| format!("{}/secrets.env", d.trim_end_matches('/')))
            .unwrap_or_else(|| "secrets.env".into());
        match &live.secrets {
            Secrets::Unknown => {}
            Secrets::Refused(r) => why(&mut reason, true, || {
                format!(
                    "its sign-in ({}) cannot be read: {r}",
                    secret_keys.join(", ")
                )
            }),
            Secrets::Set(set) => {
                let unset: Vec<&str> = secret_keys
                    .iter()
                    .filter(|k| !set.contains(*k))
                    .map(String::as_str)
                    .collect();
                why(&mut reason, !unset.is_empty(), || {
                    let by = if provisioner.is_empty() {
                        String::new()
                    } else {
                        format!(" (system unit {provisioner} generates them at its next start)")
                    };
                    format!(
                        "{} not set in {file}: the server signs nobody in without it{by}",
                        unset.join(", ")
                    )
                });
            }
        }
    }
    // The server holds its sign-in only once the provisioner says so; a peer is not looked at.
    if let (Some(root), Some(path)) = (root, stamp.as_deref()) {
        let who = if provisioner.is_empty() {
            "its provisioner".to_owned()
        } else {
            format!("system unit {provisioner}")
        };
        match read_stamp(&root.join(path.trim_start_matches('/'))) {
            Stamp::Absent => why(&mut reason, true, || {
                format!(
                    "{scope} unit {unit} holds no sign-in yet: {path} is missing \
                     ({who} writes it once the server holds its credentials)"
                )
            }),
            Stamp::Unreadable => {}
            Stamp::Invalid(e) => why(&mut reason, true, || {
                format!("{path} cannot tell whether {unit} holds its sign-in: {e}")
            }),
            Stamp::Record(p) => {
                why(&mut reason, !p.credentials, || {
                    format!(
                        "{path} records that {unit} holds no credentials: {who} has not finished"
                    )
                });
                why(&mut reason, p.port != port, || {
                    format!(
                        "{unit} was provisioned for port {}, but this host serves it on \
                         [ports].{port_key} ({port}): {who} re-provisions it at its next start",
                        p.port
                    )
                });
            }
        }
    }
    if host.wsl {
        if let Some(expose) = windows_expose(data) {
            why(&mut reason, !expose.contains(&port_key), || {
                format!(
                    "this WSL guest's Windows host does not forward [ports].{port_key} ({port}): \
                     [firewall.windows].expose does not list {port_key}"
                )
            });
            if let Some((switch, value)) = windows_gate_off(data, &port_key) {
                why(&mut reason, true, || {
                    format!(
                        "this WSL guest's Windows host does not forward [ports].{port_key} ({port}): \
                         [firewall.windows].requires_wsl2 holds it until [wsl2].{switch} is on (it is {value})"
                    )
                });
            }
        }
    }
    if live_session {
        let uid = provider
            .and_then(|p| p.get("operator_uid"))
            .and_then(Value::as_integer)
            .and_then(|u| u32::try_from(u).ok());
        if let Some(uid) = uid {
            why(&mut reason, live.hyprland.get(&uid) == Some(&false), || {
                // A WSL guest has no console or greeter: its desktop is the operator's user unit.
                let starter = match at(data, "wsl2.kernel.desktop_unit").and_then(Value::as_str) {
                    Some(unit) if host.wsl => format!(
                        "on this WSL guest the operator's user unit {unit} starts it on the vkms device"
                    ),
                    _ => "it starts when the operator signs in at the console or the greeter".into(),
                };
                format!(
                    "the MiOS desktop is not running: uid {uid} has no live Hyprland session ({starter})"
                )
            });
        }
    }
    if let Some(open) = &live.listening {
        why(&mut reason, !open.contains(&port), || {
            let mut text = format!(
                "nothing listens on [ports].{port_key} ({port}) here: {scope} unit {unit} is not serving"
            );
            // With a record declared, its presence already said the sign-in is set.
            if !secret_keys.is_empty() && live.secrets == Secrets::Unknown && stamp.is_none() {
                text.push_str(&format!(
                    " (it serves once {} are set in secrets.env)",
                    secret_keys.join(" and ")
                ));
            }
            text
        });
    }
    Ok(Transport {
        object: "mios.remote_transport".into(),
        name: name.to_owned(),
        uri_template: format!("{protocol}://{{host}}:{port}"),
        protocol,
        declared_port_key: declared,
        port_key,
        port,
        unit,
        scope,
        provided_by,
        clients,
        available: reason.is_none(),
        reason,
    })
}

/// The session type -> transport map ([remote.sessions]) for one host, each transport resolved
/// there, plus its streaming hints. `root` = the host's own files (None for a peer: no unit,
/// binary or marker is looked at); `live` = what was probed on it (default: nothing).
pub fn report(
    data: &Value,
    root: Option<&Path>,
    host: &HostFacts,
    live: &Live,
    only: Option<&str>,
) -> Result<Report, String> {
    let sessions = at(data, "remote.sessions").ok_or("[remote.sessions] missing")?;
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
        // What is missing (on a WSL guest probed here: the vkms step that is), then -- on a WSL
        // guest -- how the session is served meanwhile.
        let blocker = compositor_blocker(&compositor, host).map(|b| {
            let b = match &live.wsl_kms {
                Some(step) if compositor == "hyprland" && host.wsl && !host.kms => {
                    format!("{b}: {step}")
                }
                _ => b,
            };
            match opt_s(t, "wsl_hint", &ctx)
                .ok()
                .filter(|h| host.wsl && !h.is_empty())
            {
                Some(hint) => format!("{b}. {hint}"),
                None => b,
            }
        });
        let names = strs(t, "transports", &ctx)?;
        if names.is_empty() {
            return Err(format!("[{ctx}].transports is empty"));
        }
        let transports = names
            .iter()
            .map(|n| transport(data, root, host, live, n, blocker.as_deref()))
            .collect::<Result<Vec<_>, _>>()?;
        let default = transports
            .iter()
            .find(|t| t.available)
            .map(|t| t.name.clone());
        out.push(Session {
            object: "mios.remote_session".into(),
            kind: name.clone(),
            label: s(t, "label", &ctx)?,
            desktop_names: strs(t, "desktop_names", &ctx)?,
            session_files: strs(t, "session_files", &ctx)?,
            compositor,
            available: blocker.is_none(),
            reason: blocker,
            default,
            transports,
        });
    }
    // The web apps beside the sessions: no compositor stands in their way, so each is judged on
    // its own unit, switch, forward and port. A one-type report (`only`) carries none.
    let web_apps = match only {
        Some(_) => Vec::new(),
        None => opt_strs(sessions, "web_apps", "remote.sessions")?
            .iter()
            .map(|n| transport(data, root, host, live, n, None))
            .collect::<Result<Vec<_>, _>>()?,
    };
    let streams = match root {
        Some(root) => streams(data, root)?,
        None => Vec::new(),
    };
    Ok(Report {
        object: "list".into(),
        host: *host,
        probed: live.listening.is_some() || !live.hyprland.is_empty(),
        data: out,
        streams,
        windows: None,
        tailnet: None,
        web_apps,
        apps: apps(data, root, host, live)?,
    })
}

/// Every [remote.apps] entry in its order, its one transport resolved for this host (no
/// compositor: an app needs none). An SSOT without [remote.apps] has none.
fn apps(
    data: &Value,
    root: Option<&Path>,
    host: &HostFacts,
    live: &Live,
) -> Result<Vec<App>, String> {
    let Some(table) = at(data, "remote.apps") else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for id in strs(table, "order", "remote.apps")? {
        let ctx = format!("remote.apps.{id}");
        let spec = table
            .get(id.as_str())
            .ok_or_else(|| format!("[{ctx}] missing (named in order)"))?;
        let t = transport(data, root, host, live, &s(spec, "transport", &ctx)?, None)?;
        out.push(App {
            object: "mios.remote_app".into(),
            label: s(spec, "label", &ctx)?,
            available: t.available,
            reason: t.reason.clone(),
            id,
            transport: t,
        });
    }
    Ok(out)
}

// ------------------------------------------------------------------ streaming hints

/// role-apply's capability markers, under the root.
pub const MARKERS: &str = "etc/mios/blade.d";

/// A selector launch hint of one [streaming.hosts.<name>]: templates over {host} and {port}.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamLaunch {
    pub uri: String,
    pub cli: Vec<String>,
    pub port: Option<(String, u16)>,
    /// What a client that cannot be launched from here does ([streaming.hosts.*].launch_help).
    pub help: String,
}

impl StreamLaunch {
    /// The URI scheme the hint is for (`moonlight`, `steam`).
    pub fn scheme(&self) -> &str {
        self.uri.split("://").next().unwrap_or("")
    }

    /// The hint filled for `host` (its tailnet name or address).
    pub fn filled(&self, host: &str) -> (String, Vec<String>, String) {
        let port = self
            .port
            .as_ref()
            .map(|(_, p)| p.to_string())
            .unwrap_or_default();
        (
            fill(&self.uri, host, &port),
            self.cli.iter().map(|a| fill(a, host, &port)).collect(),
            fill(&self.help, host, &port),
        )
    }
}

/// {host} and {port} filled into a launch template.
pub fn fill(template: &str, host: &str, port: &str) -> String {
    template.replace("{host}", host).replace("{port}", port)
}

/// launch_uri / launch_cli / launch_port / launch_help of one [streaming.hosts.*] table at `at`.
/// None when it declares no launch_uri; every template may use only {host} and {port}.
pub fn stream_launch(
    data: &Value,
    spec: &toml::map::Map<String, Value>,
    at_: &str,
) -> Result<Option<StreamLaunch>, String> {
    let text = |key: &str| -> Result<String, String> {
        spec.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("{at_}.{key} must be a non-empty string"))
    };
    if !spec.contains_key("launch_uri") {
        if ["launch_cli", "launch_port", "launch_help"]
            .iter()
            .any(|k| spec.contains_key(*k))
        {
            return Err(format!(
                "{at_}: launch_cli, launch_port and launch_help need a launch_uri"
            ));
        }
        return Ok(None);
    }
    let uri = text("launch_uri")?;
    let scheme = uri.split_once("://").map(|(s, _)| s).unwrap_or("");
    if scheme.is_empty()
        || !scheme.starts_with(|c: char| c.is_ascii_lowercase())
        || !scheme.bytes().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.')
        })
    {
        return Err(format!("{at_}.launch_uri {uri:?} has no URI scheme"));
    }
    let cli: Vec<String> = text("launch_cli")?
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let help = match spec.get("launch_help") {
        None => String::new(),
        Some(_) => text("launch_help")?,
    };
    let port = match spec.get("launch_port") {
        None => None,
        Some(Value::String(key)) => {
            let p = port_of(data, key).map_err(|e| format!("{at_}.launch_port: {e}"))?;
            Some((key.clone(), p))
        }
        Some(_) => return Err(format!("{at_}.launch_port must name a [ports] key")),
    };
    for template in std::iter::once(&uri).chain(cli.iter()).chain([&help]) {
        let rest = template.replace("{host}", "").replace("{port}", "");
        if rest.contains('{') || rest.contains('}') {
            return Err(format!(
                "{at_}: {template:?} uses a token other than {{host}} and {{port}}"
            ));
        }
        if template.contains("{port}") && port.is_none() {
            return Err(format!(
                "{at_}: {template:?} uses {{port}} without a launch_port"
            ));
        }
    }
    Ok(Some(StreamLaunch {
        uri,
        cli,
        port,
        help,
    }))
}

/// Why streaming host `name` stays closed on `root`, or None when it opens there: the host
/// must hold the [streaming].capability marker and its `when` key must be true.
pub fn stream_blocker(root: &Path, data: &Value, name: &str) -> Option<String> {
    let capability = at(data, "streaming.capability")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let marker = root.join(MARKERS).join(capability);
    if capability.is_empty() || !marker.is_file() {
        return Some(format!(
            "this host does not hold the {capability} capability: no {}",
            marker.display()
        ));
    }
    match at(data, &format!("streaming.hosts.{name}.when")).and_then(Value::as_str) {
        Some(path) if at(data, path).and_then(Value::as_bool) != Some(true) => {
            Some(format!("{path} is not true"))
        }
        _ => None,
    }
}

/// Every [streaming.hosts.*] surface with a launch hint, and whether `root` serves it.
pub fn streams(data: &Value, root: &Path) -> Result<Vec<Stream>, String> {
    let Some(hosts) = at(data, "streaming.hosts").and_then(Value::as_table) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, spec) in hosts {
        let Some(spec) = spec.as_table() else {
            continue;
        };
        if stream_launch(data, spec, &format!("[streaming.hosts.{name}]"))?.is_none() {
            continue;
        }
        let reason = stream_blocker(root, data, name);
        out.push(Stream {
            object: "mios.stream.launch_hint".into(),
            id: name.clone(),
            available: reason.is_none(),
            reason,
        });
    }
    Ok(out)
}

// ------------------------------------------------------------------ Windows hosts

/// How one TCP port of a host answered a connect from the probing host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reach {
    /// A connection: something listens there and the path admits this host.
    Answered,
    /// Refused (RST): the path admits this host and nothing listens.
    Refused,
    /// No answer in time, or no route: nothing listens or a firewall drops this host.
    Silent,
}

/// One [ports] key a Windows host was dialled on from the selector's host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortReach {
    pub object: String,
    pub key: String,
    pub port: u16,
    pub reach: Reach,
    pub available: bool,
    pub reason: Option<String>,
}

/// One local MiOS account a Windows host signs RDP in as ([windows.remote].accounts).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub object: String,
    pub name: String,
    /// Get-LocalUser's PrincipalSource (Local, MicrosoftAccount, ActiveDirectory, AzureAD), or
    /// "Missing" when the host has no such account.
    pub source: String,
    pub available: bool,
    pub reason: Option<String>,
}

/// A Windows host's part of its [`Report`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowsHost {
    pub object: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub console_user: String,
    pub accounts: Vec<Account>,
    pub ports: Vec<PortReach>,
    /// The probing host has a tailnet address of its own, so a port silent to it is silent to
    /// a tailnet client too.
    pub from_tailnet: bool,
}

/// The line a Windows inventory prints its facts on, before its JSON.
pub const WINDOWS_FACTS_MARKER: &str = "MIOS-WINDOWS-FACTS ";

/// What a Windows host's read-only inventory says (no elevation): the console user and the
/// PrincipalSource of each account it was asked about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowsFacts {
    #[serde(default)]
    pub console_user: String,
    #[serde(default)]
    pub accounts: BTreeMap<String, String>,
}

impl WindowsFacts {
    /// The facts line among an inventory's output lines; None when the host printed none.
    pub fn from_output(text: &str) -> Option<Self> {
        text.lines()
            .rev()
            .find_map(|line| {
                line.trim_end_matches('\r')
                    .strip_prefix(WINDOWS_FACTS_MARKER)
            })
            .and_then(|json| serde_json::from_str(json.trim()).ok())
    }
}

/// A stream surface of a Windows host, judged by the TCP ports its clients dial.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbedStream {
    id: String,
    short: String,
    keys: Vec<String>,
}

/// How the selector judges a Windows host ([windows.remote] probe_keys, probe_streams,
/// probe_timeout_ms, microsoft_account_reason): built once from the SSOT, then applied to each
/// host's inventory facts and TCP probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsJudge {
    /// Every [ports] key dialled on a Windows host, and its port.
    pub ports: Vec<(String, u16)>,
    /// Each connect's bound.
    pub timeout: std::time::Duration,
    streams: Vec<ProbedStream>,
    microsoft_reason: String,
}

fn fill_account(template: &str, account: &str, host: &str) -> String {
    template
        .replace("{account}", account)
        .replace("{host}", host)
}

impl WindowsJudge {
    /// None when [windows.remote] declares no probe.
    pub fn from_doc(data: &Value) -> Result<Option<Self>, String> {
        let ctx = "windows.remote";
        let Some(t) = at(data, ctx) else {
            return Ok(None);
        };
        if t.get("probe_keys").is_none() && t.get("probe_streams").is_none() {
            return Ok(None);
        }
        let mut keys = opt_strs(t, "probe_keys", ctx)?;
        let mut streams = Vec::new();
        for id in opt_strs(t, "probe_streams", ctx)? {
            let sctx = format!("streaming.hosts.{id}");
            let spec = at(data, &sctx).ok_or_else(|| {
                format!("[{ctx}].probe_streams names [{sctx}], which does not exist")
            })?;
            // A "lo..hi" range is a fixed band (Steam's): a stream is dialled on its named ports.
            let tcp: Vec<String> = opt_strs(spec, "tcp", &sctx)?
                .into_iter()
                .filter(|key| !key.contains(".."))
                .collect();
            if tcp.is_empty() {
                return Err(format!("[{sctx}] names no tcp port key to dial"));
            }
            for key in &tcp {
                if !keys.contains(key) {
                    keys.push(key.clone());
                }
            }
            let short = opt_s(spec, "short", &sctx)?;
            streams.push(ProbedStream {
                short: if short.is_empty() { id.clone() } else { short },
                id,
                keys: tcp,
            });
        }
        let ports = keys
            .iter()
            .map(|key| port_of(data, key).map(|port| (key.clone(), port)))
            .collect::<Result<Vec<_>, _>>()?;
        let ms = match t.get("probe_timeout_ms") {
            None => 800,
            Some(v) => v
                .as_integer()
                .filter(|ms| (1..=10_000).contains(ms))
                .ok_or_else(|| format!("[{ctx}].probe_timeout_ms must be 1..10000"))?,
        };
        let microsoft_reason = s(t, "microsoft_account_reason", ctx)?;
        let rest = microsoft_reason
            .replace("{account}", "")
            .replace("{host}", "");
        if microsoft_reason.trim().is_empty()
            || rest.contains(['{', '}'])
            || !microsoft_reason.contains("{account}")
        {
            return Err(format!(
                "[{ctx}].microsoft_account_reason must name {{account}} and may name {{host}}, nothing else"
            ));
        }
        Ok(Some(Self {
            ports,
            timeout: std::time::Duration::from_millis(ms.unsigned_abs()),
            streams,
            microsoft_reason,
        }))
    }

    /// The report Windows host `host` (its name as the selector shows it) is judged by: what its
    /// inventory said (None = it said nothing) and how its ports answered this host.
    pub fn report(
        &self,
        host: &str,
        facts: Option<&WindowsFacts>,
        reach: &BTreeMap<String, Reach>,
        from_tailnet: bool,
    ) -> Report {
        let ms = self.timeout.as_millis();
        let ports: Vec<PortReach> = self
            .ports
            .iter()
            .filter_map(|(key, port)| {
                let answer = *reach.get(key)?;
                let reason = match answer {
                    Reach::Answered => None,
                    Reach::Refused => Some(format!(
                        "nothing listens on {host}:{port} ([ports].{key}): the connection was refused"
                    )),
                    Reach::Silent if from_tailnet => Some(format!(
                        "{host}:{port} ([ports].{key}) did not answer this host within {ms} ms: \
                         nothing serves it there, or its firewall drops the tailnet"
                    )),
                    // A NAT guest is filtered where a tailnet client is not: no verdict.
                    Reach::Silent => None,
                };
                Some(PortReach {
                    object: "mios.port_reach".into(),
                    key: key.clone(),
                    port: *port,
                    reach: answer,
                    available: reason.is_none(),
                    reason,
                })
            })
            .collect();
        let streams = self
            .streams
            .iter()
            .filter(|stream| stream.keys.iter().all(|key| reach.contains_key(key)))
            .map(|stream| {
                let reason = ports
                    .iter()
                    .filter(|p| stream.keys.contains(&p.key))
                    .find_map(|p| p.reason.clone())
                    .map(|why| format!("{} is not serving on {host}: {why}", stream.short));
                Stream {
                    object: "mios.stream.launch_hint".into(),
                    id: stream.id.clone(),
                    available: reason.is_none(),
                    reason,
                }
            })
            .collect();
        let accounts = facts
            .map(|f| {
                f.accounts
                    .iter()
                    .map(|(name, source)| {
                        let reason = match source.as_str() {
                            "Local" => None,
                            "MicrosoftAccount" => {
                                Some(fill_account(&self.microsoft_reason, name, host))
                            }
                            "Missing" => Some(format!(
                                "{host} has no local account {name}: MiOS never creates one; create it in Windows yourself"
                            )),
                            other => Some(format!(
                                "{name} on {host} is a {other} account, not a local one: Windows RDP signs in with local MiOS accounts only"
                            )),
                        };
                        Account {
                            object: "mios.windows_account".into(),
                            name: name.clone(),
                            source: source.clone(),
                            available: reason.is_none(),
                            reason,
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        Report {
            object: "list".into(),
            host: HostFacts::default(),
            probed: !reach.is_empty(),
            data: Vec::new(),
            streams,
            windows: Some(WindowsHost {
                object: "mios.windows_host".into(),
                console_user: facts.map(|f| f.console_user.clone()).unwrap_or_default(),
                accounts,
                ports,
                from_tailnet,
            }),
            tailnet: None,
            web_apps: Vec::new(),
            apps: Vec::new(),
        }
    }
}

/// Dial every port of `address` at once, each connect bounded by `timeout` (so the whole probe is
/// too). Only an IP address is dialled: resolving a name is a call nothing bounds.
pub fn probe_tcp(
    address: &str,
    ports: &[(String, u16)],
    timeout: std::time::Duration,
) -> BTreeMap<String, Reach> {
    let Ok(ip) = address
        .trim_matches(|c| c == '[' || c == ']')
        .parse::<std::net::IpAddr>()
    else {
        return BTreeMap::new();
    };
    std::thread::scope(|scope| {
        let pending: Vec<_> = ports
            .iter()
            .map(|(key, port)| {
                let target = std::net::SocketAddr::new(ip, *port);
                let dial = scope.spawn(move || {
                    match std::net::TcpStream::connect_timeout(&target, timeout) {
                        Ok(_) => Reach::Answered,
                        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                            Reach::Refused
                        }
                        Err(_) => Reach::Silent,
                    }
                });
                (key.clone(), dial)
            })
            .collect();
        pending
            .into_iter()
            .map(|(key, dial)| (key, dial.join().unwrap_or(Reach::Silent)))
            .collect()
    })
}

// ------------------------------------------------------------------ Guacamole links

/// A host label: lowercase ASCII letters, digits and single dashes.
pub fn host_label(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// The stable Guacamole connection id: "<session>@<host label>".
pub fn connection_id(session: &str, host: &str) -> String {
    format!("{session}@{host}")
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding.
pub fn b64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64 (padding optional, whitespace ignored); None on any other byte.
pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace()) {
        if c == b'=' {
            break;
        }
        acc = (acc << 6) | B64.iter().position(|b| *b == c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Guacamole's client identifier of connection `id` in data source `data_source`:
/// base64("<id>" NUL "c" NUL "<data_source>"), as guacamole-client's ClientIdentifier
/// builds it, with '+', '/' and '=' percent-encoded as its own links carry it.
pub fn client_identifier(id: &str, data_source: &str) -> String {
    b64_encode(format!("{id}\0c\0{data_source}").as_bytes())
        .replace('+', "%2B")
        .replace('/', "%2F")
        .replace('=', "%3D")
}

/// "<url_path>/#/client/<cid>": the client URL below the web app's origin.
pub fn client_path(url_path: &str, id: &str, data_source: &str) -> String {
    format!(
        "{}/#/client/{}",
        url_path.trim_end_matches('/'),
        client_identifier(id, data_source)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSOT: &str = r#"
[paths]
etc_dir = "/etc/mios"
[ports]
rdp = 8300
rdp_gnome = 8340
vnc = 8350
ssh = 8100
ssh_wsl = 22
sunshine = 47989
[firewall.windows]
expose = ["rdp", "rdp_gnome", "ssh_wsl"]
[remote.clients]
rdp = ["Windows App"]
vnc = ["TigerVNC"]
ssh = ["OpenSSH"]
[remote.rdp]
enabled = true
operator_uid = 1000
[remote.vnc]
enabled = true
operator_uid = 1000
[remote.gnome]
enabled = true
username_key = "MIOS_RDP_GNOME_USER"
password_key = "MIOS_RDP_GNOME_PASSWORD"
wsl_port_key = ""
[remote.sessions]
order = ["mios", "gnome", "tmux-os"]
[remote.sessions.mios]
label = "MiOS"
desktop_names = ["Hyprland"]
session_files = ["hyprland.desktop"]
compositor = "hyprland"
transports = ["rdp-live", "vnc"]
wsl_hint = "The tmux-os row serves the MiOS terminal desktop here"
[remote.sessions.gnome]
label = "GNOME"
desktop_names = ["GNOME"]
session_files = ["gnome.desktop"]
compositor = "mutter"
transports = ["grd-remote-login"]
[remote.sessions.tmux-os]
label = "MiOS-Tmux"
desktop_names = []
session_files = []
compositor = ""
transports = ["ssh"]
[remote.transports.rdp-live]
protocol = "rdp"
port = "rdp"
unit = "xrdp.service"
scope = "system"
provided_by = "remote.rdp"
live_session = true
binaries = ["/usr/sbin/xrdp"]
[remote.transports.vnc]
protocol = "vnc"
port = "vnc"
unit = "mios-vnc.service"
scope = "user"
provided_by = "remote.vnc"
live_session = true
[remote.transports.grd-remote-login]
protocol = "rdp"
port = "rdp_gnome"
unit = "gnome-remote-desktop.service"
scope = "system"
provided_by = "remote.gnome"
secrets = ["remote.gnome.username_key", "remote.gnome.password_key"]
[remote.transports.ssh]
protocol = "ssh"
port = "ssh"
unit = "sshd.service"
scope = "system"
provided_by = ""
wsl_port = "ssh_wsl"
[streaming]
capability = "stream-host"
[streaming.hosts.mios-sunshine]
launch_uri = "moonlight://{host}:{port}/Desktop"
launch_cli = "moonlight stream {host}:{port} Desktop"
launch_port = "sunshine"
launch_help = "Pair {host}:{port} in Moonlight"
"#;

    fn data() -> Value {
        toml::from_str(SSOT).unwrap()
    }

    const BLADE: HostFacts = HostFacts {
        wsl: false,
        kms: true,
        render_node: true,
    };

    fn root(units: &[&str], exes: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for u in units {
            let p = d.path().join(u);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "[Unit]\n").unwrap();
        }
        for e in exes {
            let p = d.path().join(e.trim_start_matches('/'));
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, "#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        d
    }

    fn by<'a>(r: &'a Report, kind: &str, transport: &str) -> &'a Transport {
        r.data
            .iter()
            .find(|s| s.kind == kind)
            .unwrap()
            .transports
            .iter()
            .find(|t| t.name == transport)
            .unwrap()
    }

    const ALL_UNITS: [&str; 4] = [
        "usr/lib/systemd/system/xrdp.service",
        "usr/lib/systemd/user/mios-vnc.service",
        "usr/lib/systemd/system/gnome-remote-desktop.service",
        "usr/lib/systemd/system/sshd.service",
    ];

    #[test]
    fn a_missing_binary_names_the_path() {
        let r = root(&ALL_UNITS, &[]);
        let rep = report(&data(), Some(r.path()), &BLADE, &Live::default(), None).unwrap();
        assert_eq!(
            by(&rep, "mios", "rdp-live").reason.as_deref(),
            Some("/usr/sbin/xrdp is not installed")
        );
        // vnc declares no binary list here: the unit alone decides.
        assert!(by(&rep, "mios", "vnc").available);
        let r = root(&ALL_UNITS, &["/usr/sbin/xrdp"]);
        let rep = report(&data(), Some(r.path()), &BLADE, &Live::default(), None).unwrap();
        assert!(by(&rep, "mios", "rdp-live").available);
        assert_eq!(rep.data[0].default.as_deref(), Some("rdp-live"));
        assert!(!rep.probed, "nothing live was probed");
    }

    #[test]
    fn an_unset_secret_is_named_and_an_unreadable_file_claims_nothing() {
        let d = data();
        let r = root(&ALL_UNITS, &[]);
        // Root reads secrets.env: absent means the keys are unset.
        let live = Live::durable(&d, r.path());
        assert_eq!(live.secrets, Secrets::Set(BTreeSet::new()));
        let rep = report(&d, Some(r.path()), &BLADE, &live, Some("gnome")).unwrap();
        let grd = by(&rep, "gnome", "grd-remote-login");
        assert!(!grd.available);
        assert_eq!(
            grd.reason.as_deref(),
            Some("MIOS_RDP_GNOME_USER, MIOS_RDP_GNOME_PASSWORD not set in /etc/mios/secrets.env: the server signs nobody in without it")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let f = r.path().join("etc/mios/secrets.env");
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(
                &f,
                "# x\nMIOS_RDP_GNOME_USER=u\nMIOS_RDP_GNOME_PASSWORD=''\n",
            )
            .unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
            let rep = report(
                &d,
                Some(r.path()),
                &BLADE,
                &Live::durable(&d, r.path()),
                None,
            )
            .unwrap();
            assert!(by(&rep, "gnome", "grd-remote-login")
                .reason
                .as_deref()
                .unwrap()
                .starts_with("MIOS_RDP_GNOME_PASSWORD not set"));
            fs::write(&f, "MIOS_RDP_GNOME_USER=u\nMIOS_RDP_GNOME_PASSWORD=p\n").unwrap();
            let rep = report(
                &d,
                Some(r.path()),
                &BLADE,
                &Live::durable(&d, r.path()),
                None,
            )
            .unwrap();
            assert!(by(&rep, "gnome", "grd-remote-login").available);
            // A file others can read is refused, as mios-rdp refuses it.
            fs::set_permissions(&f, fs::Permissions::from_mode(0o644)).unwrap();
            let rep = report(
                &d,
                Some(r.path()),
                &BLADE,
                &Live::durable(&d, r.path()),
                None,
            )
            .unwrap();
            assert!(by(&rep, "gnome", "grd-remote-login")
                .reason
                .as_deref()
                .unwrap()
                .contains("want 0600"));
        }
        // Unknown (not readable here): nothing is claimed about the keys.
        let rep = report(&d, Some(r.path()), &BLADE, &Live::default(), None).unwrap();
        assert!(by(&rep, "gnome", "grd-remote-login").available);
    }

    /// The fixture's GNOME remote login with its provisioner and record declared, as shipped.
    fn provisioned_data() -> Value {
        let mut d = data();
        d["remote"]["gnome"]
            .as_table_mut()
            .unwrap()
            .insert("stamp_file".into(), "/var/lib/mios/rdp-gnome.json".into());
        let grd = d["remote"]["transports"]["grd-remote-login"]
            .as_table_mut()
            .unwrap();
        grd.insert("stamp".into(), "remote.gnome.stamp_file".into());
        grd.insert("provisioner".into(), "mios-rdp-gnome.service".into());
        d
    }

    #[cfg(unix)]
    fn write_secrets(r: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let f = r.join("etc/mios/secrets.env");
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(&f, body).unwrap();
        fs::set_permissions(&f, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[cfg(unix)]
    fn write_stamp(r: &Path, body: &str) {
        let f = r.join("var/lib/mios/rdp-gnome.json");
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, body).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_gnome_row_needs_the_sign_in_set_and_recorded_and_names_the_missing_piece() {
        let d = provisioned_data();
        let r = root(&ALL_UNITS, &[]);
        let grd = |live: &Live| {
            let rep = report(&d, Some(r.path()), &BLADE, live, Some("gnome")).unwrap();
            by(&rep, "gnome", "grd-remote-login").clone()
        };
        // Nothing provisioned: the unset keys come first, with who generates them.
        assert_eq!(
            grd(&Live::durable(&d, r.path())).reason.as_deref(),
            Some(
                "MIOS_RDP_GNOME_USER, MIOS_RDP_GNOME_PASSWORD not set in /etc/mios/secrets.env: the server \
                 signs nobody in without it (system unit mios-rdp-gnome.service generates them at its next start)"
            )
        );
        // The keys are set but GNOME Remote Desktop was never handed them: the record is missing.
        write_secrets(
            r.path(),
            "MIOS_RDP_GNOME_USER=fake-user\nMIOS_RDP_GNOME_PASSWORD=fake-pass\n",
        );
        assert_eq!(
            grd(&Live::durable(&d, r.path())).reason.as_deref(),
            Some(
                "system unit gnome-remote-desktop.service holds no sign-in yet: /var/lib/mios/rdp-gnome.json \
                 is missing (system unit mios-rdp-gnome.service writes it once the server holds its credentials)"
            )
        );
        // The record the provisioner writes makes the durable row available.
        let keys = [
            "MIOS_RDP_GNOME_USER".to_string(),
            "MIOS_RDP_GNOME_PASSWORD".to_string(),
        ];
        let rec = Provisioned::new("grd-remote-login", 8340, &keys);
        write_stamp(r.path(), &serde_json::to_string(&rec).unwrap());
        assert!(grd(&Live::durable(&d, r.path())).available);
        // A record for another port names both ports.
        write_stamp(
            r.path(),
            &serde_json::to_string(&Provisioned::new("grd-remote-login", 8300, &keys)).unwrap(),
        );
        assert_eq!(
            grd(&Live::durable(&d, r.path())).reason.as_deref(),
            Some(
                "gnome-remote-desktop.service was provisioned for port 8300, but this host serves it on \
                 [ports].rdp_gnome (8340): system unit mios-rdp-gnome.service re-provisions it at its next start"
            )
        );
        write_stamp(r.path(), "not json");
        assert!(grd(&Live::durable(&d, r.path()))
            .reason
            .unwrap()
            .starts_with("/var/lib/mios/rdp-gnome.json cannot tell whether gnome-remote-desktop.service holds its sign-in"));
        let mut unset = rec.clone();
        unset.credentials = false;
        write_stamp(r.path(), &serde_json::to_string(&unset).unwrap());
        assert!(grd(&Live::durable(&d, r.path()))
            .reason
            .unwrap()
            .contains("records that gnome-remote-desktop.service holds no credentials"));

        // The selector runs as the operator: secrets.env is root's, the record is world-readable.
        write_stamp(r.path(), &serde_json::to_string(&rec).unwrap());
        let proc_ = r.path().join("proc");
        fs::create_dir_all(proc_.join("net")).unwrap();
        let tcp = |ports: &[u16]| {
            let mut t = String::from("  sl  local_address rem_address   st\n");
            for (i, p) in ports.iter().enumerate() {
                t.push_str(&format!("   {i}: 00000000:{p:04X} 00000000:0000 0A\n"));
            }
            fs::write(proc_.join("net/tcp"), t).unwrap();
        };
        tcp(&[8100]);
        let mut live = Live::probe(&d, r.path(), &proc_);
        live.secrets = Secrets::Unknown;
        // Recorded but silent: the reason is the port alone, never a hint to set the keys.
        assert_eq!(
            grd(&live).reason.as_deref(),
            Some("nothing listens on [ports].rdp_gnome (8340) here: system unit gnome-remote-desktop.service is not serving")
        );
        tcp(&[8100, 8340]);
        let mut live = Live::probe(&d, r.path(), &proc_);
        live.secrets = Secrets::Unknown;
        assert!(grd(&live).available, "{:?}", grd(&live).reason);
        // Listening without the record is still no sign-in: the record decides, not the socket.
        fs::remove_file(r.path().join("var/lib/mios/rdp-gnome.json")).unwrap();
        assert!(grd(&live).reason.unwrap().contains("holds no sign-in yet"));
        // A peer is never looked at: its record is not claimed either way.
        let rep = report(&d, None, &BLADE, &Live::default(), Some("gnome")).unwrap();
        assert!(by(&rep, "gnome", "grd-remote-login").available);
    }

    #[test]
    fn a_blade_and_mios_dev_run_the_gnome_provisioner_a_host_without_drm_does_not() {
        let d = provisioned_data();
        let wsl = HostFacts::assumed("wsl").unwrap();
        assert_eq!(
            provisioners(&d, &BLADE).unwrap(),
            ["mios-rdp-gnome.service"]
        );
        assert_eq!(provisioners(&d, &wsl).unwrap(), ["mios-rdp-gnome.service"]);
        // No render node and no KMS: mutter cannot run, so GNOME remote login is not provisioned.
        assert!(provisioners(&d, &HostFacts::default()).unwrap().is_empty());
        // The provider's switch off: nothing to provision either.
        let mut off = d.clone();
        off["remote"]["gnome"]["enabled"] = Value::Boolean(false);
        assert!(provisioners(&off, &BLADE).unwrap().is_empty());
        // A transport without a provisioner contributes nothing; a bad unit name is refused.
        assert!(provisioners(&data(), &BLADE).unwrap().is_empty());
        let mut bad = d.clone();
        bad["remote"]["transports"]["grd-remote-login"]["provisioner"] =
            Value::String("x.socket".into());
        assert!(provisioners(&bad, &BLADE).unwrap_err().contains(".service"));
    }

    #[test]
    fn provisioning_records_round_trip_and_name_their_transport() {
        let d = provisioned_data();
        let (name, path, keys) = provision_spec(&d, "remote.gnome").unwrap();
        assert_eq!(
            (name.as_str(), path.as_str(), keys.as_slice()),
            (
                "grd-remote-login",
                "/var/lib/mios/rdp-gnome.json",
                &[
                    "MIOS_RDP_GNOME_USER".to_string(),
                    "MIOS_RDP_GNOME_PASSWORD".to_string()
                ][..]
            )
        );
        assert!(provision_spec(&d, "remote.rdp")
            .unwrap_err()
            .contains("declares a stamp"));
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("rec.json");
        assert_eq!(read_stamp(&f), Stamp::Absent);
        let rec = Provisioned::new(&name, 8340, &keys);
        fs::write(&f, serde_json::to_string(&rec).unwrap()).unwrap();
        assert_eq!(read_stamp(&f), Stamp::Record(rec.clone()));
        let text = fs::read_to_string(&f).unwrap();
        assert!(!text.contains("fake-pass") && text.contains("MIOS_RDP_GNOME_PASSWORD"));
        fs::write(
            &f,
            r#"{"object":"other","transport":"x","port":1,"credentials":true}"#,
        )
        .unwrap();
        assert!(matches!(read_stamp(&f), Stamp::Invalid(e) if e.contains("other")));
        // A stamp path that is no absolute file path, or a provisioner that is no unit name, is refused.
        let mut bad = provisioned_data();
        bad["remote"]["gnome"]["stamp_file"] = Value::String("relative.json".into());
        assert!(report(&bad, None, &BLADE, &Live::default(), None)
            .unwrap_err()
            .contains("holds no absolute file path"));
        let mut bad = provisioned_data();
        bad["remote"]["transports"]["grd-remote-login"]["provisioner"] =
            Value::String("a b".into());
        assert!(report(&bad, None, &BLADE, &Live::default(), None)
            .unwrap_err()
            .contains("plain unit name"));
    }

    #[test]
    fn a_wsl_guest_reaches_only_forwarded_ports_and_names_how_mios_is_served() {
        let wsl = HostFacts::assumed("wsl").unwrap();
        let rep = report(&data(), None, &wsl, &Live::default(), None).unwrap();
        let mios = &rep.data[0];
        assert!(!mios.available);
        let reason = mios.reason.as_deref().unwrap();
        assert!(
            reason.contains("WSL guest") && reason.contains("tmux-os row"),
            "{reason}"
        );
        // ssh is reached on the key the Windows host forwards.
        let ssh = by(&rep, "tmux-os", "ssh");
        assert!(ssh.available, "{:?}", ssh.reason);
        assert_eq!((ssh.port_key.as_str(), ssh.port), ("ssh_wsl", 22));
        assert_eq!(ssh.declared_port_key, "ssh");
        assert!(by(&rep, "gnome", "grd-remote-login").available);
        // A port the Windows host does not forward is named with the key to add.
        let mut d = data();
        d["firewall"]["windows"]["expose"] = Value::Array(vec![Value::String("rdp".into())]);
        let rep = report(&d, None, &wsl, &Live::default(), Some("gnome")).unwrap();
        assert_eq!(
            by(&rep, "gnome", "grd-remote-login").reason.as_deref(),
            Some("this WSL guest's Windows host does not forward [ports].rdp_gnome (8340): [firewall.windows].expose does not list rdp_gnome")
        );
        // The provider's own WSL port key wins over the transport's.
        let mut d = data();
        d["remote"]["gnome"]["wsl_port_key"] = Value::String("rdp".into());
        let rep = report(&d, None, &wsl, &Live::default(), Some("gnome")).unwrap();
        let grd = by(&rep, "gnome", "grd-remote-login");
        assert_eq!(
            (grd.port_key.as_str(), grd.port, grd.available),
            ("rdp", 8300, true)
        );
        // Off a WSL guest the declared port stands and the expose list is not consulted.
        let rep = report(&d, None, &BLADE, &Live::default(), Some("tmux-os")).unwrap();
        assert_eq!(by(&rep, "tmux-os", "ssh").port, 8100);
        // No [firewall.windows] at all: nothing is known about the forward, nothing is claimed.
        let mut d = data();
        d.as_table_mut().unwrap().remove("firewall");
        let rep = report(&d, None, &wsl, &Live::default(), Some("gnome")).unwrap();
        assert!(by(&rep, "gnome", "grd-remote-login").available);
    }

    #[test]
    fn a_wsl_guest_with_vkms_serves_the_mios_desktop_and_without_it_names_the_missing_step() {
        let mut d = data();
        d["firewall"]["windows"]["expose"] = Value::Array(
            ["rdp", "rdp_gnome", "ssh_wsl", "vnc"]
                .iter()
                .map(|k| Value::String((*k).into()))
                .collect(),
        );
        d["firewall"]["windows"]
            .as_table_mut()
            .unwrap()
            .insert("requires_wsl2".into(), Value::Array(vec!["vnc:kms".into()]));
        d.as_table_mut().unwrap().insert(
            "wsl2".into(),
            toml::from_str(
                "kms = \"vkms\"\n[kernel]\ndesktop_unit = \"mios-wsl-desktop.service\"\n",
            )
            .unwrap(),
        );
        // vkms gives the guest a KMS device: Hyprland runs, VNC reaches the forwarded [ports].vnc.
        let vkms = HostFacts {
            wsl: true,
            kms: true,
            render_node: true,
        };
        let rep = report(&d, None, &vkms, &Live::default(), Some("mios")).unwrap();
        assert!(rep.data[0].available, "{:?}", rep.data[0].reason);
        let vnc = by(&rep, "mios", "vnc");
        assert!(vnc.available, "{:?}", vnc.reason);
        assert_eq!((vnc.port_key.as_str(), vnc.port), ("vnc", 8350));
        // No live session: the WSL guest's starter is its user unit, not a greeter.
        let mut live = Live::default();
        live.hyprland.insert(1000, false);
        let rep = report(&d, None, &vkms, &live, Some("mios")).unwrap();
        let r = by(&rep, "mios", "vnc").reason.clone().unwrap();
        assert!(r.contains("user unit mios-wsl-desktop.service"), "{r}");
        // [wsl2].kms = "none" holds the Windows forward, as the Windows plan does.
        d["wsl2"]["kms"] = Value::String("none".into());
        let rep = report(&d, None, &vkms, &Live::default(), Some("mios")).unwrap();
        let r = by(&rep, "mios", "vnc").reason.clone().unwrap();
        assert!(
            r.contains("requires_wsl2 holds it until [wsl2].kms is on (it is \"none\")"),
            "{r}"
        );
        assert_eq!(
            windows_gate_off(&d, "rdp"),
            None,
            "an ungated key is never held"
        );
        // Without KMS the step probed on the guest is named, then how it serves meanwhile.
        let wsl = HostFacts::assumed("wsl").unwrap();
        let live = Live {
            wsl_kms: Some("no vkms build for kernel X is installed".into()),
            ..Live::default()
        };
        let rep = report(&d, None, &wsl, &live, Some("mios")).unwrap();
        let r = rep.data[0].reason.clone().unwrap();
        assert!(
            r.contains("[wsl2.kernel] is loaded")
                && r.contains(": no vkms build for kernel X is installed.")
                && r.contains("tmux-os row"),
            "{r}"
        );
        // A Blade never gets the WSL step, whatever was probed.
        let rep = report(&d, None, &BLADE, &live, Some("mios")).unwrap();
        assert!(rep.data[0].available);
    }

    #[test]
    fn live_facts_name_a_stopped_desktop_and_a_silent_port() {
        let d = data();
        let r = root(&ALL_UNITS, &["/usr/sbin/xrdp"]);
        let proc_ = r.path().join("proc");
        fs::create_dir_all(proc_.join("net")).unwrap();
        // 8300 (0x206C) listens on 0.0.0.0; 8340 (0x2094) only has an established socket.
        fs::write(
            proc_.join("net/tcp"),
            "  sl  local_address rem_address   st\n   0: 00000000:206C 00000000:0000 0A\n   1: 0100007F:2094 0100007F:9999 01\n",
        )
        .unwrap();
        fs::write(
            proc_.join("net/tcp6"),
            "  sl  local_address rem_address   st\n   0: 00000000000000000000000000000000:1FA4 00000000000000000000000000000000:0000 0A\n",
        )
        .unwrap();
        assert_eq!(
            listening_ports(&proc_),
            Some([8100, 8300].into_iter().collect())
        );
        fs::create_dir_all(r.path().join("run/user/1000")).unwrap();
        let live = Live::probe(&d, r.path(), &proc_);
        assert_eq!(live.hyprland.get(&1000), Some(&false));
        let rep = report(&d, Some(r.path()), &BLADE, &live, None).unwrap();
        assert!(rep.probed);
        assert!(by(&rep, "mios", "rdp-live")
            .reason
            .as_deref()
            .unwrap()
            .starts_with("the MiOS desktop is not running: uid 1000"));
        // GNOME: secrets.env is absent here, which names the keys before the silent port.
        assert!(by(&rep, "gnome", "grd-remote-login")
            .reason
            .as_deref()
            .unwrap()
            .contains("not set"));
        assert!(by(&rep, "tmux-os", "ssh").available);
        // A live Hyprland session clears the desktop check; the port still decides.
        let mut live = live;
        live.hyprland.insert(1000, true);
        live.secrets = Secrets::Unknown;
        let rep = report(&d, Some(r.path()), &BLADE, &live, None).unwrap();
        assert!(by(&rep, "mios", "rdp-live").available);
        let vnc = by(&rep, "mios", "vnc").reason.clone().unwrap();
        assert_eq!(
            vnc,
            "nothing listens on [ports].vnc (8350) here: user unit mios-vnc.service is not serving"
        );
        let grd = by(&rep, "gnome", "grd-remote-login")
            .reason
            .clone()
            .unwrap();
        assert!(
            grd.contains("8340") && grd.contains("MIOS_RDP_GNOME_USER and MIOS_RDP_GNOME_PASSWORD"),
            "{grd}"
        );
    }

    #[test]
    fn the_live_session_lock_must_name_a_running_session() {
        let d = tempfile::tempdir().unwrap();
        let (rt, proc_) = (d.path().join("rt"), d.path().join("proc"));
        fs::create_dir_all(rt.join("hypr/sig1")).unwrap();
        fs::write(rt.join("hypr/sig1/hyprland.lock"), "42\nwayland-1\n").unwrap();
        assert_eq!(live_instance(&rt, &proc_), None, "pid 42 is not running");
        fs::create_dir_all(proc_.join("42")).unwrap();
        fs::write(proc_.join("42/environ"), b"HOME=/home/u\0").unwrap();
        assert_eq!(live_instance(&rt, &proc_), None, "no wayland socket");
        fs::write(rt.join("wayland-1"), "").unwrap();
        assert_eq!(
            live_instance(&rt, &proc_),
            Some(("sig1".into(), "wayland-1".into()))
        );
    }

    #[test]
    fn assumed_hardware_follows_the_virtualization_class() {
        assert!(HostFacts::assumed("wsl").unwrap().wsl);
        assert!(HostFacts::assumed("none").unwrap().kms);
        assert_eq!(HostFacts::assumed("kvm"), None);
        assert_eq!(
            compositor_blocker("hyprland", &HostFacts::assumed("none").unwrap()),
            None
        );
    }

    #[test]
    fn stream_hints_fill_and_are_gated_by_the_capability_marker() {
        let d = data();
        let spec = d["streaming"]["hosts"]["mios-sunshine"].as_table().unwrap();
        let l = stream_launch(&d, spec, "[streaming.hosts.mios-sunshine]")
            .unwrap()
            .unwrap();
        assert_eq!(l.scheme(), "moonlight");
        let (uri, cli, help) = l.filled("b550.t.ts.net");
        assert_eq!(uri, "moonlight://b550.t.ts.net:47989/Desktop");
        assert_eq!(
            cli,
            ["moonlight", "stream", "b550.t.ts.net:47989", "Desktop"]
        );
        assert_eq!(help, "Pair b550.t.ts.net:47989 in Moonlight");
        let mut bad = spec.clone();
        bad.insert("launch_help".into(), Value::String("see {app}".into()));
        assert!(stream_launch(&d, &bad, "x")
            .unwrap_err()
            .contains("token other than"));
        let r = root(&[], &[]);
        let s = streams(&d, r.path()).unwrap();
        assert_eq!(s.len(), 1);
        assert!(!s[0].available && s[0].reason.as_deref().unwrap().contains("stream-host"));
        fs::create_dir_all(r.path().join(MARKERS)).unwrap();
        fs::write(r.path().join(MARKERS).join("stream-host"), "").unwrap();
        assert!(streams(&d, r.path()).unwrap()[0].available);
        // A peer (no root) reports no stream at all rather than guessing.
        let rep = report(&d, None, &BLADE, &Live::default(), None).unwrap();
        assert!(rep.streams.is_empty() && rep.stream("mios-sunshine").is_none());
    }

    #[test]
    fn guacamole_links_are_fixed_vectors() {
        assert_eq!(host_label("MIOS-1"), "mios-1");
        assert_eq!(connection_id("windows", "mios-1"), "windows@mios-1");
        assert_eq!(b64_encode(b"user"), "dXNlcg==");
        assert_eq!(
            client_path("/guacamole/", "gnome@b550", "default"),
            format!(
                "/guacamole/#/client/{}",
                client_identifier("gnome@b550", "default")
            )
        );
    }

    #[test]
    fn clients_are_the_protocols_listed_once() {
        let rep = report(&data(), None, &BLADE, &Live::default(), None).unwrap();
        // rdp-live and the GNOME remote login are both RDP: one list, read for both.
        assert_eq!(by(&rep, "mios", "rdp-live").clients, ["Windows App"]);
        assert_eq!(
            by(&rep, "gnome", "grd-remote-login").clients,
            ["Windows App"]
        );
        assert_eq!(by(&rep, "mios", "vnc").clients, ["TigerVNC"]);
        let mut d = data();
        d["remote"]["transports"]["ssh"]
            .as_table_mut()
            .unwrap()
            .insert("clients".into(), Value::Array(vec!["copy".into()]));
        assert!(report(&d, None, &BLADE, &Live::default(), None)
            .unwrap_err()
            .contains("listed once in [remote.clients]"));
    }

    /// The vendor shape of the IDE: code-server on loopback, the A2O container's unit.
    fn with_web_app(expose: &str) -> Value {
        let text = SSOT
            .replacen(
                "sunshine = 47989",
                "sunshine = 47989\ncode_server = 8900",
                1,
            )
            .replacen("expose = [\"rdp\", \"rdp_gnome\", \"ssh_wsl\"]", expose, 1)
            .replacen(
                "order = [\"mios\", \"gnome\", \"tmux-os\"]",
                "order = [\"mios\", \"gnome\", \"tmux-os\"]\nweb_apps = [\"code-server\"]",
                1,
            );
        toml::from_str(&format!(
            "{text}\n[remote.transports.code-server]\nprotocol = \"http\"\nport = \"code_server\"\nunit = \"mios-agents.service\"\nscope = \"system\"\nprovided_by = \"\"\n"
        ))
        .unwrap()
    }

    #[test]
    fn a_transport_unit_that_names_the_ide_unit_is_that_unit() {
        // The vendor SSOT declares the IDE's unit once ([ide].unit); the code-server transport
        // names it. The report judges the unit the reference resolves to, never the "${...}".
        let text = toml::to_string(&with_web_app(
            "expose = [\"rdp\", \"rdp_gnome\", \"ssh_wsl\", \"code_server\"]",
        ))
        .unwrap()
        .replacen("unit = \"mios-agents.service\"", "unit = \"${MIOS_IDE_UNIT}\"", 1);
        let d: Value = toml::from_str(&format!("{text}\n[ide]\nunit = \"mios-agents.service\"\n")).unwrap();
        let mut units = ALL_UNITS.to_vec();
        units.push("usr/lib/systemd/system/mios-agents.service");
        let r = root(&units, &[]);
        let rep = report(&d, Some(r.path()), &BLADE, &Live::default(), None).unwrap();
        assert!(rep.web_app("code_server").unwrap().available);
        // An unresolved reference is no plain unit name: refused, not judged as a literal.
        let text = text.replacen("${MIOS_IDE_UNIT}", "${MIOS_NO_SUCH_UNIT}", 1);
        let bad: Value = toml::from_str(&text).unwrap();
        assert!(report(&bad, Some(r.path()), &BLADE, &Live::default(), None)
            .unwrap_err()
            .contains("plain unit name"));
    }

    #[test]
    fn a_web_app_is_judged_like_a_session_transport() {
        let d = with_web_app("expose = [\"rdp\", \"rdp_gnome\", \"ssh_wsl\", \"code_server\"]");
        let mut units = ALL_UNITS.to_vec();
        units.push("usr/lib/systemd/system/mios-agents.service");
        let r = root(&units, &[]);
        let rep = report(&d, Some(r.path()), &BLADE, &Live::default(), None).unwrap();
        let ide = rep.web_app("code_server").unwrap();
        assert_eq!(
            (ide.name.as_str(), ide.port, ide.available),
            ("code-server", 8900, true)
        );
        assert!(
            rep.transport("ide", "code_server").is_none(),
            "a web app is no session type"
        );
        // Not installed here, or installed and silent: the reason names what is missing.
        let bare = root(&ALL_UNITS, &[]);
        let rep = report(&d, Some(bare.path()), &BLADE, &Live::default(), None).unwrap();
        assert_eq!(
            rep.web_app("code_server").unwrap().reason.as_deref(),
            Some("system unit mios-agents.service is not installed")
        );
        let live = Live {
            listening: Some([8100].into_iter().collect()),
            ..Live::default()
        };
        let rep = report(&d, Some(r.path()), &BLADE, &live, None).unwrap();
        assert_eq!(
            rep.web_app("code_server").unwrap().reason.as_deref(),
            Some("nothing listens on [ports].code_server (8900) here: system unit mios-agents.service is not serving")
        );
        // A WSL guest serves it only where its Windows host forwards the port.
        let wsl = HostFacts::assumed("wsl").unwrap();
        let rep = report(&d, None, &wsl, &Live::default(), None).unwrap();
        assert!(rep.web_app("code_server").unwrap().available);
        let closed = with_web_app("expose = [\"rdp\", \"rdp_gnome\", \"ssh_wsl\"]");
        let rep = report(&closed, None, &wsl, &Live::default(), None).unwrap();
        assert!(rep
            .web_app("code_server")
            .unwrap()
            .reason
            .as_deref()
            .unwrap()
            .contains("does not list code_server"));
        // A one-type report carries none; a peer's JSON round-trips them; none declared, none sent.
        let one = report(&d, None, &BLADE, &Live::default(), Some("gnome")).unwrap();
        assert!(one.web_apps.is_empty());
        let rep = report(&d, None, &BLADE, &Live::default(), None).unwrap();
        let back: Report = serde_json::from_str(&serde_json::to_string(&rep).unwrap()).unwrap();
        assert_eq!(back, rep);
        let plain =
            serde_json::to_value(report(&data(), None, &BLADE, &Live::default(), None).unwrap())
                .unwrap();
        assert!(plain.get("web_apps").is_none());
    }

    #[test]
    fn base64_round_trips_and_refuses_other_bytes() {
        for s in [
            "",
            "a",
            "ab",
            "abc",
            "abcd",
            "-----BEGIN fixture-----\n\0\u{ff}",
        ] {
            assert_eq!(b64_decode(&b64_encode(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert_eq!(b64_decode("dXNl\ncg==").unwrap(), b"user");
        assert!(b64_decode("not base64!").is_none());
    }

    /// The IDE app row: a user Quadlet (no unit file until podman's generator runs), gated by
    /// the [blade.requires] capability of its stem, switched by [ide].enabled, loopback-only.
    /// It is a [remote.apps] entry, never a [remote.sessions] type.
    fn ide_data() -> Value {
        let mut d = data();
        let extra: Value = toml::from_str(
            r#"
[ports]
code_server = 8900
[ide]
enabled = true
[blade.requires]
mios-ide = ["service-plane"]
[remote.apps]
order = ["ide"]
[remote.apps.ide]
label = "MiOS IDE"
transport = "code-server"
[remote.transports.code-server]
protocol = "http"
port = "code_server"
unit = "mios-ide.service"
scope = "user"
provided_by = "ide"
"#,
        )
        .unwrap();
        fn merge(a: &mut Value, b: &Value) {
            match (a, b) {
                (Value::Table(at), Value::Table(bt)) => {
                    for (k, v) in bt {
                        match at.get_mut(k) {
                            Some(slot) => merge(slot, v),
                            None => {
                                at.insert(k.clone(), v.clone());
                            }
                        }
                    }
                }
                (slot, v) => *slot = v.clone(),
            }
        }
        merge(&mut d, &extra);
        d
    }

    #[test]
    fn the_ide_app_follows_its_quadlet_capability_switch_and_port() {
        let d = ide_data();
        let r = root(&[], &[]);
        let ide = |d: &Value, live: &Live| {
            report(d, Some(r.path()), &BLADE, live, None)
                .unwrap()
                .app("ide")
                .cloned()
                .unwrap()
        };
        let a = ide(&d, &Live::default());
        assert_eq!(
            (a.object.as_str(), a.label.as_str()),
            ("mios.remote_app", "MiOS IDE")
        );
        assert_eq!(
            a.reason.as_deref(),
            Some("user unit mios-ide.service is not installed")
        );
        let q = r
            .path()
            .join("usr/share/containers/systemd/users/mios-ide.container");
        fs::create_dir_all(q.parent().unwrap()).unwrap();
        fs::write(&q, "[Container]\n").unwrap();
        assert!(ide(&d, &Live::default()).reason.unwrap().starts_with(
            "this host's role does not grant service-plane ([blade.requires].mios-ide)"
        ));
        fs::create_dir_all(r.path().join(MARKERS)).unwrap();
        fs::write(r.path().join(MARKERS).join("service-plane"), "").unwrap();
        let a = ide(&d, &Live::default());
        assert!(a.available, "{:?}", a.reason);
        let t = &a.transport;
        assert_eq!(
            (t.port_key.as_str(), t.port, t.scope.as_str()),
            ("code_server", 8900, "user")
        );
        let mut off = d.clone();
        off["ide"]["enabled"] = Value::Boolean(false);
        assert_eq!(
            ide(&off, &Live::default()).reason.as_deref(),
            Some("[ide].enabled = false")
        );
        let live = Live {
            listening: Some(BTreeSet::new()),
            ..Live::default()
        };
        assert!(ide(&d, &live)
            .reason
            .unwrap()
            .starts_with("nothing listens on [ports].code_server (8900)"));
        // A WSL guest reaches it only through its Windows host's forward of [ports].code_server.
        let wsl = HostFacts::assumed("wsl").unwrap();
        let rep = report(&d, None, &wsl, &Live::default(), None).unwrap();
        assert!(rep
            .app("ide")
            .unwrap()
            .reason
            .as_deref()
            .unwrap()
            .contains("[firewall.windows].expose does not list code_server"));
        // The apps are no session type: the desktop rows and their order are untouched.
        assert_eq!(rep.data.len(), 3);
        assert!(report(&d, None, &BLADE, &Live::default(), Some("ide")).is_err());
        // An SSOT without [remote.apps] reports none.
        assert!(report(&data(), None, &BLADE, &Live::default(), None)
            .unwrap()
            .apps
            .is_empty());
        // A system-scope Quadlet sits beside the system units, not under users/.
        let r2 = root(&[], &[]);
        let sq = r2
            .path()
            .join("usr/share/containers/systemd/mios-ide.container");
        fs::create_dir_all(sq.parent().unwrap()).unwrap();
        fs::write(&sq, "[Container]\n").unwrap();
        assert!(unit_present(r2.path(), "system", "mios-ide.service"));
        assert!(!unit_present(r2.path(), "user", "mios-ide.service"));
        // A transport whose unit has no [blade.requires] entry is not gated by a marker.
        assert_eq!(missing_capability(&d, r.path(), "sshd.service"), None);
    }

    #[test]
    fn the_report_round_trips_through_json() {
        let rep = report(&data(), None, &BLADE, &Live::default(), None).unwrap();
        let text = serde_json::to_string(&rep).unwrap();
        let back: Report = serde_json::from_str(&text).unwrap();
        assert_eq!(back, rep);
        assert_eq!(
            back.transport("gnome", "rdp_gnome")
                .map(|t| t.name.as_str()),
            Some("grd-remote-login")
        );
        let j: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(j["host"], BLADE.json());
        assert_eq!(j["data"][0]["type"], "mios");
        // A MiOS host's report carries no Windows part, and an older reader's JSON still parses.
        assert!(j.get("windows").is_none());
        // Built without a tailnet view, the report says nothing about its reach.
        assert!(rep.tailnet.is_none() && j.get("tailnet").is_none());
    }

    const WINDOWS: &str = r#"
[ports]
windows_rdp = 3389
sunshine_https = 47984
sunshine = 47989
sunshine_rtsp = 48010
steam_remote_play = 27036
steam_stream_tcp = 27037
[windows.remote]
probe_keys = ["windows_rdp"]
probe_streams = ["mios-sunshine"]
probe_timeout_ms = 300
microsoft_account_reason = "{account} on {host} is linked to a Microsoft account: switch it (Settings > Accounts > Your info > Sign in with a local account instead)."
[streaming.hosts.mios-sunshine]
short = "MiOS Sunshine"
tcp = ["sunshine_https", "sunshine", "sunshine_rtsp"]
[streaming.hosts.mios-steam-remote-play]
tcp = ["steam_remote_play..steam_stream_tcp"]
"#;

    fn judge() -> WindowsJudge {
        WindowsJudge::from_doc(&toml::from_str(WINDOWS).unwrap())
            .unwrap()
            .unwrap()
    }

    fn reach(pairs: &[(&str, Reach)]) -> BTreeMap<String, Reach> {
        pairs.iter().map(|(k, r)| ((*k).to_owned(), *r)).collect()
    }

    #[test]
    fn the_windows_judge_dials_rdp_and_the_streams_named_ports() {
        let j = judge();
        assert_eq!(
            j.ports,
            [
                ("windows_rdp".to_owned(), 3389),
                ("sunshine_https".to_owned(), 47984),
                ("sunshine".to_owned(), 47989),
                ("sunshine_rtsp".to_owned(), 48010)
            ]
        );
        assert_eq!(j.timeout, std::time::Duration::from_millis(300));
        // No probe declared: no judge; a broken reference or template is refused.
        let mut d: Value = toml::from_str(WINDOWS).unwrap();
        let remote = d["windows"]["remote"].as_table_mut().unwrap();
        remote.remove("probe_keys");
        remote.remove("probe_streams");
        assert_eq!(WindowsJudge::from_doc(&d).unwrap(), None);
        let broken = |from: &str, to: &str| {
            WindowsJudge::from_doc(&toml::from_str(&WINDOWS.replacen(from, to, 1)).unwrap())
                .unwrap_err()
        };
        assert!(broken("[\"mios-sunshine\"]", "[\"nope\"]").contains("does not exist"));
        assert!(broken("{account} on {host}", "{user} on {host}").contains("{account}"));
        assert!(broken("probe_timeout_ms = 300", "probe_timeout_ms = 0").contains("1..10000"));
        // Steam's fixed band is a range: nothing to dial by name.
        assert!(
            broken("[\"mios-sunshine\"]", "[\"mios-steam-remote-play\"]")
                .contains("no tcp port key")
        );
    }

    #[test]
    fn a_refused_port_rules_out_its_rows_and_a_silent_one_only_from_the_tailnet() {
        let j = judge();
        let answered = reach(&[
            ("windows_rdp", Reach::Answered),
            ("sunshine_https", Reach::Answered),
            ("sunshine", Reach::Answered),
            ("sunshine_rtsp", Reach::Answered),
        ]);
        let rep = j.report("mios-1", None, &answered, true);
        assert!(rep.probed && rep.data.is_empty());
        assert_eq!(rep.windows_blocker(None, "windows_rdp"), None);
        assert!(rep.stream("mios-sunshine").unwrap().available);
        let mut refused = answered.clone();
        refused.insert("windows_rdp".into(), Reach::Refused);
        refused.insert("sunshine".into(), Reach::Refused);
        let rep = j.report("mios-1", None, &refused, false);
        assert_eq!(
            rep.windows_blocker(None, "windows_rdp").as_deref(),
            Some(
                "nothing listens on mios-1:3389 ([ports].windows_rdp): the connection was refused"
            )
        );
        let sunshine = rep.stream("mios-sunshine").unwrap();
        assert!(!sunshine.available);
        assert_eq!(
            sunshine.reason.as_deref(),
            Some("MiOS Sunshine is not serving on mios-1: nothing listens on mios-1:47989 ([ports].sunshine): the connection was refused")
        );
        // Silent to a NAT guest says nothing; silent to a tailnet host rules the row out.
        let mut silent = answered.clone();
        silent.insert("windows_rdp".into(), Reach::Silent);
        assert_eq!(
            j.report("mios-1", None, &silent, false)
                .windows_blocker(None, "windows_rdp"),
            None
        );
        let rep = j.report("mios-1", None, &silent, true);
        assert!(rep
            .windows_blocker(None, "windows_rdp")
            .unwrap()
            .contains("did not answer this host within 300 ms"));
        // An unprobed host (no IP to dial) reports no port and no stream: nothing is judged.
        let rep = j.report("mios-1", None, &BTreeMap::new(), true);
        assert!(!rep.probed && rep.streams.is_empty());
        assert_eq!(rep.windows_blocker(None, "windows_rdp"), None);
        // The report travels with the peer inventory.
        let back: Report = serde_json::from_str(&serde_json::to_string(&rep).unwrap()).unwrap();
        assert_eq!(back, rep);
    }

    #[test]
    fn rdp_as_a_microsoft_linked_or_missing_account_is_ruled_out_with_the_fix() {
        let text = "tmux line\r\nMIOS-WINDOWS-FACTS {\"console_user\":\"MIOS-1\\\\user\",\"accounts\":{\"user\":\"MicrosoftAccount\",\"admin\":\"Local\",\"ghost\":\"Missing\",\"corp\":\"AzureAD\"}}\r\n";
        let facts = WindowsFacts::from_output(text).unwrap();
        assert_eq!(facts.console_user, "MIOS-1\\user");
        assert_eq!(WindowsFacts::from_output("a\tb\tc\n"), None);
        let rep = judge().report("mios-1", Some(&facts), &BTreeMap::new(), true);
        let why = rep.windows_blocker(Some("USER"), "windows_rdp").unwrap();
        assert_eq!(
            why,
            "user on mios-1 is linked to a Microsoft account: switch it (Settings > Accounts > Your info > Sign in with a local account instead)."
        );
        assert_eq!(rep.windows_blocker(Some("admin"), "windows_rdp"), None);
        assert!(rep
            .windows_blocker(Some("ghost"), "")
            .unwrap()
            .contains("no local account ghost"));
        assert!(rep
            .windows_blocker(Some("corp"), "")
            .unwrap()
            .contains("AzureAD account, not a local one"));
        // An account the inventory did not report is not judged.
        assert_eq!(rep.windows_blocker(Some("other"), ""), None);
        let windows = rep.windows.as_ref().unwrap();
        assert_eq!(windows.console_user, "MIOS-1\\user");
        assert!(windows.ports.is_empty());
    }

    #[test]
    fn the_tcp_probe_tells_an_answer_from_a_refusal_and_dials_only_addresses() {
        let open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open_port = open.local_addr().unwrap().port();
        let closed_port = {
            let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            gone.local_addr().unwrap().port()
        };
        let ports = [
            ("open".to_owned(), open_port),
            ("closed".to_owned(), closed_port),
        ];
        let timeout = std::time::Duration::from_millis(500);
        let got = probe_tcp("127.0.0.1", &ports, timeout);
        assert_eq!(got.get("open"), Some(&Reach::Answered));
        // WSL2 mirrored networking forwards unbound 127.0.0.1 ports over loopback0 to the
        // Windows host, which stealth-drops SYNs (Silent) rather than sending RST (Refused).
        if std::path::Path::new("/sys/class/net/loopback0").exists() {
            assert!(matches!(
                got.get("closed"),
                Some(Reach::Refused | Reach::Silent)
            ));
        } else {
            assert_eq!(got.get("closed"), Some(&Reach::Refused));
        }
        assert!(probe_tcp("mios-1.tailnet.ts.net", &ports, timeout).is_empty());
        if let Ok(open6) = std::net::TcpListener::bind("[::1]:0") {
            let open6_port = open6.local_addr().unwrap().port();
            let closed6_port = {
                let gone6 = std::net::TcpListener::bind("[::1]:0").unwrap();
                gone6.local_addr().unwrap().port()
            };
            let v6 = probe_tcp(
                "[::1]",
                &[
                    ("open".to_owned(), open6_port),
                    ("closed".to_owned(), closed6_port),
                ],
                timeout,
            );
            assert_eq!(v6.get("open"), Some(&Reach::Answered));
            assert_eq!(v6.get("closed"), Some(&Reach::Refused));
        } else {
            assert_eq!(
                probe_tcp("[::1]", &[("v6".to_owned(), closed_port)], timeout).len(),
                1
            );
        }
    }


    /// A WSL guest's report carries how it is reached: its Windows host's tailnet address,
    /// on which its transports' (forwarded) ports answer; or why no address is known.
    #[test]
    fn a_report_carries_the_hosts_tailnet_reach() {
        let wsl = HostFacts::assumed("wsl").unwrap();
        let mut rep = report(&data(), None, &wsl, &Live::default(), None).unwrap();
        rep.tailnet = Some(TailnetReach {
            object: "mios.tailnet_reach".into(),
            via: "windows-host".into(),
            host: "win-fixture".into(),
            dns_name: "win-fixture.tail0000.ts.net".into(),
            address: "100.64.0.10".into(),
            peers: 3,
            reason: None,
        });
        let j = serde_json::to_value(&rep).unwrap();
        assert_eq!(j["tailnet"]["via"], "windows-host");
        assert_eq!(j["tailnet"]["address"], "100.64.0.10");
        assert!(j["tailnet"].get("reason").is_none());
        assert_eq!(serde_json::from_value::<Report>(j).unwrap(), rep);
        // An older peer's report (no tailnet key) still reads.
        let mut old =
            serde_json::to_value(report(&data(), None, &wsl, &Live::default(), None).unwrap())
                .unwrap();
        old.as_object_mut().unwrap().remove("tailnet");
        assert!(serde_json::from_value::<Report>(old)
            .unwrap()
            .tailnet
            .is_none());
    }
}
