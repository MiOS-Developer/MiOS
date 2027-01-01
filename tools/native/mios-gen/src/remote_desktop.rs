// AI-hint: [remote.sessions] + [remote.transports] + [remote.vnc] consumer: the desktop session type -> remote transport map with per-host availability and how a client reaches the host on the tailnet (`transports`; a WSL guest: its Windows host's address), the VNC transport -- wayvnc attached per connection to the person's own desktop without a screen (nested_headless.rs) or, on [ports].vnc_live, to the live one, PAM auth inside VeNCrypt X.509 TLS with a host certificate generated on first start (`vnc-enabled`, `vnc-config`, `vnc-serve`) -- and its tailnet-only firewalld allowance (`firewall`).
// AI-related: tools/native/mios-gen/src/nested_headless.rs, tools/native/mios-service-core/src/remote_avail.rs, tools/native/mios-service-core/src/tailnet.rs, usr/share/mios/mios.toml [remote.vnc], usr/lib/systemd/user/mios-vnc.service, usr/lib/systemd/system/mios-vnc-firewall.service, usr/lib/pam.d/wayvnc, usr/libexec/mios/mios-rdp, tests/test-remote-desktop.py, usr/share/doc/mios/remote-desktop.md
// AI-functions: Vnc, wayvnc_config, wayvnc_argv, HostFacts, attach, sessions_report, Firewall, firewall_apply, run
//! `mios-gen remote-desktop transports|vnc-enabled|vnc-config|vnc-serve|session|firewall`.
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

// The session map and host facts are shared with render-guacamole and the session selector.
#[cfg(any(unix, test))]
pub use mios_service_core::remote_avail::live_instance;
pub use mios_service_core::remote_avail::{plain_name, port_of, HostFacts, Live};
use mios_service_core::tailnet;

/// firewalld service name of the VNC opening (one service, so a scrub finds every opening).
pub const FW_SERVICE: &str = "mios-vnc";
/// PAM service wayvnc authenticates through (wayvnc's own pam_start name).
pub const PAM_SERVICE: &str = "wayvnc";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The person's own desktop without a screen ([desktop.nested.targets.headless]).
    Own,
    /// An output of the live session.
    Mirror,
}

/// The validated [remote.vnc] table plus the [ports].vnc port and the shared tailnet definition
/// ([remote.rdp].tailscale_interface / tailscale_cidrs / lan_cidrs: one canonical copy).
#[derive(Debug, Clone, PartialEq)]
pub struct Vnc {
    pub enabled: bool,
    pub operator_uid: u32,
    pub mode: Mode,
    pub output: String,
    pub share_live: bool,
    pub listen_address: String,
    pub port: u16,
    pub live_port: u16,
    pub max_fps: u32,
    pub keyboard_layout: String,
    pub capture_dmabuf: bool,
    pub auth: String,
    pub cert_dir: String,
    pub cert_days: u32,
    pub wayvnc_binary: String,
    /// "auto"'s candidates in order ([remote.transports.vnc].binaries: the upstream build, then
    /// the distro package) -- the same list the availability report checks.
    pub wayvnc_candidates: Vec<String>,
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

impl Vnc {
    pub fn from_ssot(data: &Value) -> Result<Self, String> {
        let ctx = "remote.vnc";
        let t = table(data, &["remote", "vnc"]).ok_or("[remote.vnc] missing")?;
        let rdp = table(data, &["remote", "rdp"])
            .ok_or("[remote.rdp] missing (it holds the tailnet definition)")?;
        // The VNC listener binds [ports].vnc (port_of applies the stack shift).
        for k in ["vnc", "vnc_live"] {
            data.get("ports")
                .and_then(|p| p.get(k))
                .ok_or(format!("[ports].{k} missing"))?;
        }
        let mode = match s(t, "mode", ctx)?.as_str() {
            // "virtual" (a second display in the live session) is the old name of what "own" now does.
            "own" | "virtual" => Mode::Own,
            "mirror" => Mode::Mirror,
            other => return Err(format!("[{ctx}].mode {other:?} (own|mirror)")),
        };
        let v = Self {
            enabled: b(t, "enabled", ctx)?,
            operator_uid: int(t, "operator_uid", ctx, 1, 4_294_967_294)? as u32,
            mode,
            output: s(t, "output", ctx)?,
            share_live: b(t, "share_live", ctx)?,
            listen_address: s(t, "listen_address", ctx)?,
            port: port_of(data, "vnc")?,
            live_port: port_of(data, "vnc_live")?,
            max_fps: int(t, "max_fps", ctx, 1, 240)? as u32,
            keyboard_layout: s(t, "keyboard_layout", ctx)?,
            capture_dmabuf: b(t, "capture_dmabuf", ctx)?,
            auth: s(t, "auth", ctx)?,
            cert_dir: s(t, "cert_dir", ctx)?,
            cert_days: int(t, "cert_days", ctx, 1, 36500)? as u32,
            wayvnc_binary: s(t, "wayvnc_binary", ctx)?,
            wayvnc_candidates: table(data, &["remote", "transports", "vnc"])
                .ok_or("[remote.transports.vnc] missing (its binaries are wayvnc's candidates)")
                .and_then(|t| {
                    strs(t, "binaries", "remote.transports.vnc").map_err(|_| {
                        "[remote.transports.vnc].binaries must list wayvnc's absolute paths"
                    })
                })?,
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
        if self.wayvnc_candidates.is_empty()
            || self.wayvnc_candidates.iter().any(|b| !b.starts_with('/'))
        {
            return Err(
                "[remote.transports.vnc].binaries must list wayvnc's absolute paths".into(),
            );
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

    /// The wayvnc binary: "auto" = the first installed candidate ([remote.transports.vnc].binaries:
    /// the upstream build of automation/70-bake-wayvnc-upstream.sh, else the distro package); an
    /// explicit path must exist. Paths are under `root`.
    pub fn binary(&self, root: &Path) -> Option<PathBuf> {
        if self.wayvnc_binary == "auto" {
            self.wayvnc_candidates
                .iter()
                .map(|r| root.join(r.trim_start_matches('/')))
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

/// wayvnc config: authenticated listener on [remote.vnc].listen_address and `port`. enable_auth
/// and enable_pam are unconditional and the X.509 pair is always given, so the only security type
/// offered is VeNCrypt X509Plain (TLS, then the PAM-checked username/password) -- never None.
pub fn wayvnc_config(v: &Vnc, p: &Paths, port: u16) -> String {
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
        port,
        p.cert().display(),
        p.key().display()
    )
}

/// wayvnc argv. It starts detached (-D): a signed-in client is what attaches it to a desktop. The live screen is never
/// resized (-R): a wlr-output-management resize re-lists every head and Hyprland then replaced the physical monitor's rule.
pub fn wayvnc_argv(v: &Vnc, binary: &Path, p: &Paths, live: bool) -> Vec<String> {
    let mut a = vec![
        binary.display().to_string(),
        "-D".into(),
        "-C".into(),
        p.config().display().to_string(),
        "-S".into(),
        p.control().display().to_string(),
        "-f".into(),
        v.max_fps.to_string(),
        "-k".into(),
        v.keyboard_layout.clone(),
        "-L".into(),
        "info".into(),
    ];
    if live {
        a.push("-R".into());
    }
    if v.capture_dmabuf {
        a.push("-g".into());
    }
    a
}

/// [`wayvnc_argv`] for this host. A WSL guest has no GPU render node wayvnc can allocate dmabufs on
/// (vgem's cannot back a rendered buffer, vkms has none: the MiOS desktop renders in software
/// there, [wsl2.kernel]), so it captures into shared memory whatever capture_dmabuf says.
pub fn wayvnc_argv_for(
    v: &Vnc,
    host: &HostFacts,
    binary: &Path,
    p: &Paths,
    live: bool,
) -> Vec<String> {
    let mut a = wayvnc_argv(v, binary, p, live);
    if host.wsl {
        a.retain(|x| x != "-g");
    }
    a
}

// ------------------------------------------------------------------ host facts + session map

/// The session type -> transport map ([remote.sessions]), each transport resolved for this host
/// from its durable facts under `root` (units, binaries, provider switches, the Windows forward
/// of a WSL guest). OpenAI list shape: {"object": "list", "host": ..., "data": [...]}; a
/// session's `default` is its first available transport. The `transports` verb adds what is
/// live (mios_service_core::remote_avail::Live::probe).
#[cfg(test)]
pub fn sessions_report(
    data: &Value,
    root: &Path,
    host: &HostFacts,
    only: Option<&str>,
) -> Result<Json, String> {
    sessions_report_live(data, root, host, &Live::default(), only)
}

/// [`sessions_report`] with what was probed live on this host.
pub fn sessions_report_live(
    data: &Value,
    root: &Path,
    host: &HostFacts,
    live: &Live,
    only: Option<&str>,
) -> Result<Json, String> {
    let report = mios_service_core::remote_avail::report(data, Some(root), host, live, only)?;
    serde_json::to_value(report).map_err(|e| e.to_string())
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
    let mut ports = vec![format!("{}/tcp", v.port)];
    if v.share_live {
        ports.push(format!("{}/tcp", v.live_port));
    }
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
        "--set-description=VNC into the MiOS desktop (wayvnc, [remote.vnc])",
    ]));
    for p in fw
        .query(&a(&["--permanent", &svc, "--get-ports"]))
        .unwrap_or_default()
        .split_whitespace()
    {
        if !ports.iter().any(|x| x == p) {
            fw.apply(&a(&["--permanent", &svc, &format!("--remove-port={p}")]));
        }
    }
    for p in &ports {
        fw.apply(&a(&["--permanent", &svc, &format!("--add-port={p}")]));
    }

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
        for port in [v.port, v.live_port].map(|p| format!("{p}/tcp")) {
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
// live_instance (the operator's Hyprland session, as mios-rdp's _live_instance) is shared:
// mios_service_core::remote_avail, re-exported above.

#[cfg_attr(not(unix), allow(dead_code))]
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

#[cfg_attr(not(unix), allow(dead_code))]
fn monitors(sig: &str, wl: &str) -> Vec<Json> {
    hyprctl(sig, wl, &["-j", "monitors", "all"])
        .ok()
        .and_then(|t| serde_json::from_str::<Json>(&t).ok())
        .and_then(|j| j.as_array().cloned())
        .unwrap_or_default()
}

#[cfg_attr(not(unix), allow(dead_code))]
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
#[cfg_attr(not(unix), allow(dead_code))]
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

#[cfg_attr(not(unix), allow(dead_code))]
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
    live: bool,
    runtime: Option<PathBuf>,
    state: Option<PathBuf>,
) -> Result<Paths, String> {
    let runtime = runtime
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .map(|r| PathBuf::from(r).join(if live { "mios-vnc-live" } else { "mios-vnc" }))
        })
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

#[cfg_attr(not(unix), allow(dead_code))]
fn short_hostname() -> String {
    fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|h| h.trim().split('.').next().unwrap_or("").to_owned())
        .filter(|h| plain_name(h))
        .unwrap_or_else(|| "mios".into())
}

/// What wayvnc shows its clients: the display (and output) it is attached to, held while somebody is connected.
#[cfg(unix)]
struct Shown {
    display: PathBuf,
    output: String,
    _desktop: Option<crate::nested_headless::Session>,
}

/// The desktop a connection gets: the person's own without a screen, or (`live`) an output of the live session.
#[cfg(unix)]
fn shown(v: &Vnc, data: &Value, rt: &Path, live: bool) -> Result<Shown, String> {
    if !live {
        let d = crate::nested_headless::Session::open(data, rt)?;
        return Ok(Shown {
            display: d.display.clone(),
            output: d.output.clone(),
            _desktop: Some(d),
        });
    }
    let (sig, wl) = live_instance(rt, Path::new("/proc")).ok_or("no live Hyprland session")?;
    let output = if v.output.is_empty() {
        monitors(&sig, &wl)
            .iter()
            .find(|m| m["focused"] == Json::Bool(true))
            .and_then(|m| m["name"].as_str().map(str::to_owned))
            .ok_or("no focused output to share")?
    } else {
        v.output.clone()
    };
    Ok(Shown {
        display: rt.join(wl),
        output,
        _desktop: None,
    })
}

/// One wayvnc control command (wayvnc(1), "wayvncctl").
#[cfg(unix)]
fn control(socket: &Path, method: &str, params: Json) -> Result<Json, String> {
    use std::io::Write;
    let mut c = std::os::unix::net::UnixStream::connect(socket).map_err(|e| e.to_string())?;
    c.write_all(
        json!({"method": method, "params": params})
            .to_string()
            .as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    let r = serde_json::Deserializer::from_reader(c)
        .into_iter::<Json>()
        .next()
        .ok_or("wayvnc closed its control socket")?
        .map_err(|e| e.to_string())?;
    if r["code"] == 0 {
        Ok(r["data"].clone())
    } else {
        Err(format!(
            "wayvnc {method}: {}",
            r["data"]["error"].as_str().unwrap_or("refused")
        ))
    }
}

/// Follow wayvnc's events: the first client that signed in attaches it, the last one leaving detaches it. `open` gives
/// what to show; a client nothing can be shown to is disconnected.
#[cfg(unix)]
fn attach<T>(
    socket: &Path,
    open: impl Fn() -> Result<(PathBuf, String, T), String>,
) -> Result<(), String> {
    use std::io::Write;
    let mut events = std::os::unix::net::UnixStream::connect(socket).map_err(|e| e.to_string())?;
    events
        .write_all(br#"{"method":"event-receive"}"#)
        .map_err(|e| e.to_string())?;
    let mut held: Option<T> = None;
    for event in serde_json::Deserializer::from_reader(events).into_iter::<Json>() {
        let event = event.map_err(|e| e.to_string())?;
        let clients = event["params"]["connection_count"].as_u64();
        match event["method"].as_str() {
            Some("client-connected") if held.is_none() => {
                let r = open().and_then(|(display, output, t)| {
                    control(
                        socket,
                        "attach",
                        json!({"display": display, "output": output}),
                    )?;
                    eprintln!("[mios-vnc] a client sees {output} of {}", display.display());
                    Ok(t)
                });
                match r {
                    Ok(t) => held = Some(t),
                    Err(e) => {
                        eprintln!("[mios-vnc] nothing to show: {e}");
                        for c in control(socket, "client-list", json!({}))?
                            .as_array()
                            .into_iter()
                            .flatten()
                        {
                            let _ = control(socket, "client-disconnect", json!({"id": c["id"]}));
                        }
                    }
                }
            }
            Some("client-disconnected") if clients == Some(0) && held.is_some() => {
                let _ = control(socket, "detach", json!({}));
                held = None;
            }
            // The desktop ended under its clients; the next connection gets a new one.
            Some("detached") if held.take().is_some() => {
                for c in control(socket, "client-list", json!({}))?
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let _ = control(socket, "client-disconnect", json!({"id": c["id"]}));
                }
            }
            _ => {}
        }
    }
    Err("wayvnc ended".into())
}

/// ExecStart of mios-vnc.service and (`live`) mios-vnc-live.service: TLS material once, the rendered config, wayvnc and
/// what it is attached to.
#[cfg(unix)]
fn serve(v: &Vnc, data: &Value, root: &Path, paths: &Paths, live: bool) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    check_enabled(v, root)?;
    if live && !v.share_live {
        return Err("[remote.vnc].share_live = false".into());
    }
    if current_uid() != Some(v.operator_uid) {
        return Err(format!(
            "not the operator (uid {}); the VNC transport serves only the operator's desktops",
            v.operator_uid
        ));
    }
    let rt = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or("XDG_RUNTIME_DIR missing")?;
    let host = HostFacts::probe(Path::new("/sys"), Path::new("/proc"));
    // A WSL guest has no screen: its one MiOS session (mios-wsl-desktop.service) is the desktop without one.
    let screen = live || v.mode == Mode::Mirror || host.wsl;
    let bin = v.binary(root).ok_or("no wayvnc binary")?;
    ensure_tls(v, paths, &short_hostname())?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&paths.runtime)
        .map_err(|e| format!("{}: {e}", paths.runtime.display()))?;
    let _ = fs::remove_file(paths.control());
    let port = if live { v.live_port } else { v.port };
    write_private(&paths.config(), &wayvnc_config(v, paths, port))?;
    let argv = wayvnc_argv_for(v, &host, &bin, paths, screen);
    let mut wayvnc = Command::new("setpriv")
        .args(["--pdeathsig", "TERM", "--"])
        .args(&argv)
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    while std::os::unix::net::UnixStream::connect(paths.control()).is_err() {
        if let Some(s) = wayvnc.try_wait().map_err(|e| e.to_string())? {
            return Err(format!("wayvnc ended: {s}"));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    eprintln!(
        "[mios-vnc] listening on {}:{port} (PAM over TLS), {}",
        v.listen_address,
        if screen {
            "the live screen"
        } else {
            "a desktop without a screen"
        }
    );
    let r = attach(&paths.control(), || {
        let s = shown(v, data, &rt, screen)?;
        Ok((s.display.clone(), s.output.clone(), s))
    });
    let _ = wayvnc.kill();
    let _ = wayvnc.wait();
    r
}

#[cfg(not(unix))]
fn serve(_v: &Vnc, _data: &Value, _root: &Path, _paths: &Paths, _live: bool) -> Result<(), String> {
    Err("vnc-serve runs only on Linux".into())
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
    // Facts read from another /sys or /proc describe a fixture, not this host: its tailnet
    // reach (which asks this host's real tailscale) is then not asked.
    let this_host = sys.is_none() && proc_dir.is_none();
    let sys = sys.unwrap_or_else(|| PathBuf::from("/sys"));
    let proc_ = proc_dir.unwrap_or_else(|| PathBuf::from("/proc"));
    match action {
        "transports" => {
            // This host's own answer: durable facts under `root`, then what is live now.
            let host = HostFacts::probe(&sys, &proc_);
            let live = Live::probe(&data, root, &proc_);
            let mut report = sessions_report_live(&data, root, &host, &live, session)?;
            // How a client reaches this host ([tailscale.status]): its own tailnet node, or -- a
            // WSL guest -- its Windows host's address, on which the forwarded ports above answer.
            if this_host {
                let view = match tailnet::Settings::from_doc(&data, host.wsl) {
                    Ok(settings) => tailnet::View::discover(&settings),
                    Err(reason) => tailnet::View {
                        reason: Some(reason),
                        ..tailnet::View::default()
                    },
                };
                report["tailnet"] =
                    serde_json::to_value(view.reach()).map_err(|e| e.to_string())?;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        "provisioners" => {
            // One unit per line: what role-apply presets once on this host (a Blade, MiOS-DEV).
            let host = HostFacts::probe(&sys, &proc_);
            for unit in mios_service_core::remote_avail::provisioners(&data, &host)? {
                println!("{unit}");
            }
            Ok(())
        }
        "vnc-enabled" => {
            let v = Vnc::from_ssot(&data)?;
            #[cfg(unix)]
            if current_uid() != Some(v.operator_uid) {
                return Err(format!("not the operator (uid {})", v.operator_uid));
            }
            if session == Some("live") && !v.share_live {
                return Err("[remote.vnc].share_live = false; the live screen is not shared".into());
            }
            eprintln!("[mios-vnc] {}", check_enabled(&v, root)?);
            Ok(())
        }
        "vnc-config" => {
            // Read-only: the rendered config and argv as JSON; creates no file and no output.
            let v = Vnc::from_ssot(&data)?;
            let paths = default_paths(&v, false, runtime_dir, state_dir)?;
            // None installed: show the last candidate (the distro package's path).
            let bin = v.binary(root).unwrap_or_else(|| {
                PathBuf::from(v.wayvnc_candidates.last().cloned().unwrap_or_default())
            });
            let host = HostFacts::probe(&sys, &proc_);
            let live = v.mode == Mode::Mirror || host.wsl;
            let argv = wayvnc_argv_for(&v, &host, &bin, &paths, live);
            let doc = json!({
                "object": "mios.remote_vnc_config",
                "enabled": v.enabled,
                "port": v.port,
                "listen_address": v.listen_address,
                "mode": if live { "mirror" } else { "own" },
                "live_port": v.share_live.then_some(v.live_port),
                "config_path": paths.config(),
                "config": wayvnc_config(&v, &paths, v.port),
                "argv": argv,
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
            let live = session == Some("live");
            let paths = default_paths(&v, live, runtime_dir, state_dir)?;
            serve(&v, &data, root, &paths, live)
        }
        #[cfg(unix)]
        "session" => {
            // The person's desktop for remote connections, started when none runs: where a server finds it.
            let rt = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR missing")?;
            let s = crate::nested_headless::Session::open(&data, Path::new(&rt))?;
            println!("{}", json!({"runtime": s.runtime, "instance": s.instance, "display": s.display, "output": s.output}));
            Ok(())
        }
        "session-path" => {
            // Where that desktop is or will be, and its output; starts nothing.
            let rt = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR missing")?;
            let t = crate::nested_session::headless_table(&data["desktop"]["nested"])?;
            let k = "desktop.nested.targets.headless";
            let dir = crate::nested_headless::runtime(Path::new(&rt), &s(t, "seat", k)?);
            println!("{} {}", dir.display(), s(t, "output", k)?);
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
            "unknown action {other:?} (transports, vnc-enabled, vnc-config, vnc-serve, session, session-path, firewall)"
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
vnc_live = 8360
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
mode = "own"
output = ""
share_live = true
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
[remote.clients]
rdp = ["Windows App"]
vnc = ["TigerVNC"]
ssh = ["OpenSSH"]
http = ["browser"]
[remote.transports.rdp-live]
protocol = "rdp"
port = "rdp"
unit = "xrdp.service"
scope = "system"
provided_by = "remote.rdp"
[remote.transports.vnc]
protocol = "vnc"
port = "vnc"
unit = "mios-vnc.service"
scope = "user"
provided_by = "remote.vnc"
binaries = ["/usr/libexec/mios/wayvnc/wayvnc", "/usr/bin/wayvnc"]
[remote.transports.grd-remote-login]
protocol = "rdp"
port = "rdp"
unit = "gnome-remote-desktop.service"
scope = "system"
provided_by = ""
[remote.transports.ssh]
protocol = "ssh"
port = "ssh"
unit = "sshd.service"
scope = "system"
provided_by = ""
[remote.transports.ttyd]
protocol = "http"
port = "ttyd_bash"
unit = "mios-ttyd-bash.service"
scope = "system"
provided_by = ""
"#;

    /// The fixture's [remote.transports.vnc].binaries, in order.
    const UPSTREAM_WAYVNC: &str = "usr/libexec/mios/wayvnc/wayvnc";
    const DISTRO_WAYVNC: &str = "usr/bin/wayvnc";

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
        let c = wayvnc_config(&v, &p, v.port);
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
        let bin = Path::new("/usr/libexec/mios/wayvnc/wayvnc");
        let argv = wayvnc_argv(&v, bin, &p, false);
        // It shows nothing until somebody signed in, and its own desktop follows the client's size.
        assert_eq!(
            &argv[..6],
            &[
                "/usr/libexec/mios/wayvnc/wayvnc",
                "-D",
                "-C",
                "/run/user/1000/mios-vnc/wayvnc.config",
                "-S",
                "/run/user/1000/mios-vnc/control.sock",
            ]
        );
        assert!(!argv.contains(&"-R".to_owned()) && argv.contains(&"-g".to_owned()));
        // Negative: a client never resizes the live screen.
        assert!(wayvnc_argv(&v, bin, &p, true).contains(&"-R".to_owned()));
        // The positional listen address is never passed: the authenticated config owns address+port.
        assert!(!argv.iter().any(|a| a == "::" || a == "0.0.0.0"));
        // A WSL guest (vkms, software rendering) captures into shared memory; a Blade keeps -g.
        let wsl = HostFacts::assumed("wsl").unwrap();
        let blade = HostFacts::assumed("none").unwrap();
        let on_wsl = wayvnc_argv_for(&v, &wsl, bin, &p, false);
        assert!(!on_wsl.contains(&"-g".to_owned()), "{on_wsl:?}");
        assert_eq!(on_wsl.len() + 1, argv.len());
        assert_eq!(wayvnc_argv_for(&v, &blade, bin, &p, false), argv);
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
            ("output", Value::String("DP-1\"); os.exit(".into())),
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

    /// The first client that signed in gets a desktop, the last one leaving gives it back, and a client nothing can be
    /// shown to is disconnected (a stub of wayvnc's control socket; events are dropped from it as wayvnc sends them).
    #[cfg(unix)]
    #[test]
    fn a_signed_in_client_attaches_and_the_last_one_detaches() {
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};
        let d = tempfile::tempdir().unwrap();
        let sock = d.path().join("ctl");
        let l = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let server = std::thread::spawn(move || {
            let (mut events, _) = l.accept().unwrap();
            let mut b = [0u8; 256];
            assert!(events.read(&mut b).unwrap() > 0);
            let ev = |e: &mut std::os::unix::net::UnixStream, m: &str, n: u32| {
                let t = json!({"method": m, "params": {"id": "1", "connection_count": n}});
                e.write_all(t.to_string().as_bytes()).unwrap();
            };
            let mut answer = |l: &std::os::unix::net::UnixListener, data: Json| {
                let (mut c, _) = l.accept().unwrap();
                let n = c.read(&mut b).unwrap();
                let q: Json = serde_json::from_slice(&b[..n]).unwrap();
                seen.lock().unwrap().push(format!(
                    "{} {}",
                    q["method"].as_str().unwrap(),
                    q["params"]["output"]
                ));
                c.write_all(json!({"code": 0, "data": data}).to_string().as_bytes())
                    .unwrap();
            };
            ev(&mut events, "client-connected", 1);
            answer(&l, json!({}));
            ev(&mut events, "client-connected", 2);
            ev(&mut events, "client-disconnected", 1);
            ev(&mut events, "client-disconnected", 0);
            answer(&l, json!({}));
            ev(&mut events, "client-connected", 1);
            answer(&l, json!([{"id": "7"}]));
            answer(&l, json!({}));
        });
        let opened = std::cell::Cell::new(0);
        let r = attach(&sock, || {
            opened.set(opened.get() + 1);
            if opened.get() == 1 {
                Ok(("/run/x/wayland-1".into(), "HEADLESS-MIOS".into(), ()))
            } else {
                Err("no memory".into())
            }
        });
        server.join().unwrap();
        assert_eq!(r, Err("wayvnc ended".into()));
        assert_eq!(
            *log.lock().unwrap(),
            [
                "attach \"HEADLESS-MIOS\"",
                "detach null",
                "client-list null",
                "client-disconnect null"
            ]
        );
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

    #[test]
    fn wayvnc_candidates_are_the_transports_binaries() {
        let v = Vnc::from_ssot(&data()).unwrap();
        assert_eq!(
            v.wayvnc_candidates,
            [format!("/{UPSTREAM_WAYVNC}"), format!("/{DISTRO_WAYVNC}")]
        );
        // Negative: "auto" with no candidate list, or a relative one, is refused.
        for bad in [
            Value::Array(Vec::new()),
            Value::Array(vec!["bin/wayvnc".into()]),
        ] {
            let mut d = data();
            d["remote"]["transports"]["vnc"]
                .as_table_mut()
                .unwrap()
                .insert("binaries".into(), bad);
            assert!(Vnc::from_ssot(&d).unwrap_err().contains("binaries"));
        }
    }
}
