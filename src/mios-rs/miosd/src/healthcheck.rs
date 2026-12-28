// AI-hint: `miosd healthcheck`: the typed boot-health SLA greenboot runs as a warn-only wanted.d check -- core Quadlet units active and the Hermes gateway answering on /v1 -- driven by [greenboot.healthcheck] in mios.toml; absent units degrade open, a loaded-but-dead one makes the check fail (greenboot warns).
// AI-related: usr/lib/greenboot/check/wanted.d/45-mios-healthcheck.sh, automation/78-greenboot.sh, usr/share/mios/mios.toml, tests/test-task-1630-give-greenboot-real-required.py
//
// Follow-on: greenboot-rs (Fedora 43) replaces the shell runner; this binary stays
// the check body, so only the wanted.d entry point changes.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// What `systemctl show` says about one unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitState {
    /// No unit file: the role or archetype does not ship it.
    NotInstalled,
    Active,
    Inactive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub core_units: Vec<String>,
    pub hermes_unit: String,
    pub hermes_port: u16,
    pub hermes_path: String,
    pub wait_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass(String),
    Skip(String),
    Fail(String),
}

pub trait Probe {
    fn unit(&self, name: &str) -> UnitState;
    /// True once `GET path` on loopback `port` answers 2xx within `wait`.
    fn http_ok(&self, port: u16, path: &str, wait: Duration) -> bool;
}

fn str_list(v: Option<&toml::Value>) -> Vec<String> {
    v.and_then(toml::Value::as_array)
        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

/// Read the SLA from the merged SSOT text. `env_port` is `MIOS_PORT_HERMES`
/// (the AI-endpoint canon); it beats `[ports].hermes`, which beats 8642.
pub fn parse_config(ssot: &str, env_port: Option<&str>) -> Result<Config, String> {
    let doc: toml::Value = ssot.parse().map_err(|e| format!("SSOT unparsable: {e}"))?;
    let hc = doc.get("greenboot").and_then(|g| g.get("healthcheck"));
    let hc = hc.ok_or("SSOT has no [greenboot.healthcheck]")?;
    let port = env_port
        .and_then(|p| p.trim().parse::<u16>().ok())
        .or_else(|| {
            doc.get("ports")
                .and_then(|p| p.get("hermes"))
                .and_then(toml::Value::as_integer)
                .and_then(|n| u16::try_from(n).ok())
        })
        .unwrap_or(8642);
    Ok(Config {
        core_units: str_list(hc.get("core_units")),
        hermes_unit: hc
            .get("hermes_unit")
            .and_then(toml::Value::as_str)
            .unwrap_or("hermes-worker.service")
            .to_string(),
        hermes_port: port,
        hermes_path: hc
            .get("hermes_path")
            .and_then(toml::Value::as_str)
            .unwrap_or("/v1/models")
            .to_string(),
        wait_secs: hc
            .get("wait_secs")
            .and_then(toml::Value::as_integer)
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(60),
    })
}

pub fn evaluate(cfg: &Config, probe: &dyn Probe) -> Vec<Outcome> {
    let mut out = Vec::new();
    for u in &cfg.core_units {
        out.push(match probe.unit(u) {
            UnitState::Active => Outcome::Pass(format!("{u} active")),
            UnitState::NotInstalled => Outcome::Skip(format!("{u} not installed on this node")),
            UnitState::Inactive => Outcome::Fail(format!("{u} installed but not active")),
        });
    }
    out.push(match probe.unit(&cfg.hermes_unit) {
        UnitState::NotInstalled => Outcome::Skip(format!("{} not installed", cfg.hermes_unit)),
        UnitState::Inactive => Outcome::Fail(format!("{} installed but not active", cfg.hermes_unit)),
        UnitState::Active => {
            let wait = Duration::from_secs(cfg.wait_secs);
            if probe.http_ok(cfg.hermes_port, &cfg.hermes_path, wait) {
                Outcome::Pass(format!("Hermes answers on :{}{}", cfg.hermes_port, cfg.hermes_path))
            } else {
                Outcome::Fail(format!(
                    "Hermes did not answer on :{}{} within {}s",
                    cfg.hermes_port, cfg.hermes_path, cfg.wait_secs
                ))
            }
        }
    });
    out
}

pub struct SystemProbe;

impl Probe for SystemProbe {
    fn unit(&self, name: &str) -> UnitState {
        let bin = std::env::var("MIOS_HEALTHCHECK_SYSTEMCTL").unwrap_or_else(|_| "systemctl".into());
        let Ok(o) = Command::new(bin)
            .args(["show", "-p", "LoadState", "-p", "ActiveState", "--value", name])
            .output()
        else {
            return UnitState::NotInstalled;
        };
        let text = String::from_utf8_lossy(&o.stdout);
        let mut lines = text.lines();
        let (load, active) = (lines.next().unwrap_or(""), lines.next().unwrap_or(""));
        if load == "not-found" || load.is_empty() {
            UnitState::NotInstalled
        } else if active == "active" {
            UnitState::Active
        } else {
            UnitState::Inactive
        }
    }

    fn http_ok(&self, port: u16, path: &str, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        loop {
            if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) {
                let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
                let req = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n");
                let mut head = [0u8; 12];
                if s.write_all(req.as_bytes()).is_ok() && s.read_exact(&mut head).is_ok() {
                    // "HTTP/1.x 2xx"
                    if head.starts_with(b"HTTP/1.") && head[9] == b'2' {
                        return true;
                    }
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    }
}

/// Run the check against the layered SSOT; Err means the check fails (greenboot warns).
pub fn run() -> Result<(), String> {
    let path = std::env::var("MIOS_HEALTHCHECK_SSOT")
        .ok()
        .or_else(|| {
            ["/etc/mios/mios.toml", "/usr/share/mios/mios.toml"]
                .iter()
                .find(|p| std::path::Path::new(p).exists())
                .map(|p| p.to_string())
        })
        .ok_or("no mios.toml found")?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let cfg = parse_config(&text, std::env::var("MIOS_PORT_HERMES").ok().as_deref())?;
    let mut red = 0;
    for o in evaluate(&cfg, &SystemProbe) {
        match o {
            Outcome::Pass(m) => println!("[healthcheck] ok   {m}"),
            Outcome::Skip(m) => println!("[healthcheck] skip {m}"),
            Outcome::Fail(m) => {
                eprintln!("[healthcheck] FAIL {m}");
                red += 1;
            }
        }
    }
    if red > 0 {
        Err(format!("{red} SLA check(s) failed"))
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeKind {
    Tcp,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiPlaneService {
    pub name: String,
    pub unit: String,
    pub kind: ProbeKind,
    pub path: String,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiPlaneConfig {
    pub services: Vec<AiPlaneService>,
    pub blade_reachability_critical: bool,
    pub blade_ai_endpoint: Option<String>,
    pub blade_auth_posture: Option<String>,
    pub core_units: Vec<String>,
    pub timeout_secs: u64,
    pub poll_secs: u64,
    pub probe_timeout_secs: u64,
}

pub trait AiPlaneProbe {
    fn blade_activates(&self, unit: &str) -> bool;
    fn is_enabled(&self, unit: &str) -> bool;
    fn tcp_up(&self, host: &str, port: u16, timeout: Duration) -> bool;
    fn http_up(&self, host: &str, port: u16, path: &str, timeout: Duration) -> bool;
    fn core_unit_status(&self, unit: &str) -> (String, String);
}

fn is_valid_service_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn is_valid_unit_name(name: &str) -> bool {
    let Some((stem, suffix)) = name.rsplit_once('.') else {
        return false;
    };
    if !matches!(suffix, "service" | "timer" | "socket" | "path" | "target") || stem.is_empty() {
        return false;
    }
    stem.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '@' | '-'))
}

fn is_mios_target(name: &str) -> bool {
    let Some(stem) = name.strip_prefix("mios-").and_then(|s| s.strip_suffix(".target")) else {
        return false;
    };
    !stem.is_empty() && stem.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn parse_boolish(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
}

pub fn parse_endpoint_host_port(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (s, r),
        None => ("http", url),
    };
    let hostport = rest.split('/').next().unwrap_or("");
    if hostport.is_empty() {
        return None;
    }
    let (host, port_str) = if let Some(after_bracket) = hostport.strip_prefix('[') {
        let (h, tail) = after_bracket.split_once(']')?;
        let p = tail.strip_prefix(':').unwrap_or("");
        (format!("[{h}]"), p)
    } else if let Some((h, p)) = hostport.split_once(':') {
        (h.to_string(), p)
    } else {
        (hostport.to_string(), "")
    };
    if host.is_empty() {
        return None;
    }
    let port = if port_str.is_empty() {
        if scheme == "https" { 443 } else { 80 }
    } else {
        port_str.parse::<u16>().ok()?
    };
    Some((host, port))
}

pub fn derive_core_units(doc: &toml::Value) -> Vec<String> {
    let Some(units) = doc.get("units").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let mut out = BTreeSet::new();
    for (name, body) in units {
        if !is_valid_unit_name(name) {
            continue;
        }
        let wanted = body
            .as_table()
            .and_then(|t| t.get("Install"))
            .and_then(toml::Value::as_table)
            .and_then(|t| t.get("WantedBy"))
            .map(|v| match v {
                toml::Value::String(s) => s.split_whitespace().map(str::to_string).collect::<Vec<_>>(),
                toml::Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        if wanted.iter().any(|w| w == "multi-user.target") || is_mios_target(name) {
            out.insert(name.clone());
        }
    }
    out.into_iter().collect()
}

#[allow(dead_code)]
pub fn parse_ai_plane_config(
    ssot: &str,
    env_map: &HashMap<String, String>,
) -> Result<AiPlaneConfig, String> {
    let doc: toml::Value = ssot.parse().map_err(|e| format!("SSOT unparsable: {e}"))?;
    parse_ai_plane_value(&doc, env_map)
}

pub fn parse_ai_plane_value(
    doc: &toml::Value,
    env_map: &HashMap<String, String>,
) -> Result<AiPlaneConfig, String> {
    let gb = doc.get("greenboot");
    let critical_raw: Vec<String> = if let Some(v) = env_map.get("MIOS_GREENBOOT_CRITICAL_SERVICES") {
        if v.trim().is_empty() {
            Vec::new()
        } else {
            v.split([',', ' '])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        }
    } else {
        let arr = gb
            .and_then(|g| g.get("critical_services"))
            .and_then(toml::Value::as_array)
            .ok_or("SSOT has no [greenboot].critical_services")?;
        arr.iter()
            .map(|x| x.as_str().map(str::to_string).ok_or("invalid critical service entry"))
            .collect::<Result<Vec<String>, _>>()?
    };

    let probes_tbl = gb.and_then(|g| g.get("probe")).and_then(toml::Value::as_table);
    let ports_tbl = doc.get("ports").and_then(toml::Value::as_table);

    let mut services = Vec::with_capacity(critical_raw.len());
    for svc in critical_raw {
        if !is_valid_service_name(&svc) {
            return Err(format!("invalid critical service name: {svc}"));
        }
        let key_lower = svc.replace('-', "_");
        let key_upper = key_lower.to_ascii_uppercase();
        let probe_tbl = probes_tbl
            .and_then(|t| t.get(&key_lower).or_else(|| t.get(&svc)))
            .and_then(toml::Value::as_table);

        let unit = env_map
            .get(&format!("MIOS_GREENBOOT_PROBE_{key_upper}_UNIT"))
            .filter(|s| !s.is_empty())
            .cloned()
            .or_else(|| {
                probe_tbl
                    .and_then(|t| t.get("unit"))
                    .and_then(toml::Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("mios-{svc}.service"));

        let kind_str = env_map
            .get(&format!("MIOS_GREENBOOT_PROBE_{key_upper}_KIND"))
            .filter(|s| !s.is_empty())
            .map(String::as_str)
            .or_else(|| probe_tbl.and_then(|t| t.get("kind")).and_then(toml::Value::as_str))
            .unwrap_or("tcp");
        let kind = if kind_str.eq_ignore_ascii_case("http") {
            ProbeKind::Http
        } else {
            ProbeKind::Tcp
        };

        let path = env_map
            .get(&format!("MIOS_GREENBOOT_PROBE_{key_upper}_PATH"))
            .cloned()
            .or_else(|| {
                probe_tbl
                    .and_then(|t| t.get("path"))
                    .and_then(toml::Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();

        let port = env_map
            .get(&format!("MIOS_GREENBOOT_PROBE_{key_upper}_PORT"))
            .and_then(|s| s.trim().parse::<u16>().ok())
            .or_else(|| {
                probe_tbl
                    .and_then(|t| t.get("port"))
                    .and_then(toml::Value::as_integer)
                    .and_then(|n| u16::try_from(n).ok())
            })
            .or_else(|| {
                env_map
                    .get(&format!("MIOS_PORTS_{key_upper}"))
                    .and_then(|s| s.trim().parse::<u16>().ok())
            })
            .or_else(|| {
                env_map
                    .get(&format!("MIOS_PORT_{key_upper}"))
                    .and_then(|s| s.trim().parse::<u16>().ok())
            })
            .or_else(|| {
                ports_tbl
                    .and_then(|t| t.get(&key_lower).or_else(|| t.get(&svc)))
                    .and_then(toml::Value::as_integer)
                    .and_then(|n| u16::try_from(n).ok())
            });

        services.push(AiPlaneService { name: svc, unit, kind, path, port });
    }

    let blade_reachability_critical = env_map
        .get("MIOS_GREENBOOT_BLADE_REACHABILITY_CRITICAL")
        .map(|s| parse_boolish(s))
        .unwrap_or_else(|| {
            gb.and_then(|g| g.get("blade_reachability_critical"))
                .and_then(toml::Value::as_bool)
                .unwrap_or(false)
        });

    let blade_ai_endpoint = env_map
        .get("MIOS_BLADE_AI_ENDPOINT")
        .filter(|s| !s.trim().is_empty())
        .cloned();
    let blade_auth_posture = env_map
        .get("MIOS_BLADE_AUTH_POSTURE")
        .filter(|s| !s.trim().is_empty())
        .cloned();

    let timeout_secs = env_map
        .get("MIOS_GREENBOOT_TIMEOUT_SECS")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(60);
    let poll_secs = env_map
        .get("MIOS_GREENBOOT_POLL_SECS")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(3);
    let probe_timeout_secs = env_map
        .get("MIOS_GREENBOOT_PROBE_TIMEOUT_SECS")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(3);

    Ok(AiPlaneConfig {
        services,
        blade_reachability_critical,
        blade_ai_endpoint,
        blade_auth_posture,
        core_units: derive_core_units(&doc),
        timeout_secs,
        poll_secs,
        probe_timeout_secs,
    })
}

pub fn evaluate_ai_plane(cfg: &AiPlaneConfig, probe: &dyn AiPlaneProbe) -> Vec<Outcome> {
    let mut out = Vec::new();
    let probe_timeout = Duration::from_secs(cfg.probe_timeout_secs.max(1));

    for svc in &cfg.services {
        if !probe.blade_activates(&svc.unit) {
            out.push(Outcome::Skip(format!("{} not activated by this blade type", svc.unit)));
            continue;
        }
        if !probe.is_enabled(&svc.unit) {
            out.push(Outcome::Skip(format!("{} not enabled on this role", svc.unit)));
            continue;
        }
        let Some(port) = svc.port else {
            out.push(Outcome::Fail(format!("{}: port unresolved from the SSOT", svc.unit)));
            continue;
        };
        let deadline = Instant::now() + Duration::from_secs(cfg.timeout_secs);
        let healthy = loop {
            let up = match svc.kind {
                ProbeKind::Http => probe.http_up("127.0.0.1", port, &svc.path, probe_timeout),
                ProbeKind::Tcp => probe.tcp_up("127.0.0.1", port, probe_timeout),
            };
            if up {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            if cfg.poll_secs > 0 {
                std::thread::sleep(Duration::from_secs(cfg.poll_secs));
            }
        };
        if healthy {
            out.push(Outcome::Pass(format!("{}: healthy", svc.unit)));
        } else {
            let kind = match svc.kind {
                ProbeKind::Http => "http",
                ProbeKind::Tcp => "tcp",
            };
            out.push(Outcome::Fail(format!(
                "{} did not answer {kind} 127.0.0.1:{}{} within {}s.",
                svc.unit, port, svc.path, cfg.timeout_secs
            )));
        }
    }

    if let Some(ep) = cfg.blade_ai_endpoint.as_deref() {
        if cfg.blade_auth_posture.as_deref() != Some("local") {
            if let Some((host, port)) = parse_endpoint_host_port(ep) {
                if probe.tcp_up(&host, port, probe_timeout) {
                    out.push(Outcome::Pass(format!("blade {host}:{port} reachable")));
                } else if cfg.blade_reachability_critical {
                    out.push(Outcome::Fail(format!(
                        "blade {host}:{port} UNREACHABLE -- this seat offloads to it"
                    )));
                } else {
                    out.push(Outcome::Skip(format!(
                        "blade {host}:{port} unreachable (recorded, non-critical)"
                    )));
                }
            }
        }
    }

    if cfg.core_units.is_empty() {
        out.push(Outcome::Fail("the SSOT yielded no core units".to_string()));
    } else {
        let mut bad = 0usize;
        for unit in &cfg.core_units {
            let (load, state) = probe.core_unit_status(unit);
            if load != "loaded" {
                out.push(Outcome::Fail(format!(
                    "core unit {unit} LoadState={}",
                    if load.is_empty() { "unknown" } else { &load }
                )));
                bad += 1;
                continue;
            }
            match state.as_str() {
                "masked" | "masked-runtime" | "bad" | "not-found" | "" => {
                    out.push(Outcome::Fail(format!(
                        "core unit {unit} is-enabled={}",
                        if state.is_empty() { "unknown" } else { &state }
                    )));
                    bad += 1;
                }
                "disabled" => {
                    out.push(Outcome::Skip(format!("{unit} disabled (role-gated)")));
                }
                _ => {}
            }
        }
        if bad == 0 {
            out.push(Outcome::Pass(format!(
                "core units loadable ({} checked)",
                cfg.core_units.len()
            )));
        }
    }

    out
}

pub struct SystemAiPlaneProbe {
    pub systemctl_bin: String,
    pub systemd_dir: String,
    pub blade_dir: String,
    pub blade_caps: String,
}

impl Default for SystemAiPlaneProbe {
    fn default() -> Self {
        Self {
            systemctl_bin: std::env::var("MIOS_HEALTHCHECK_SYSTEMCTL")
                .unwrap_or_else(|_| "systemctl".into()),
            systemd_dir: "/usr/lib/systemd/system".into(),
            blade_dir: "/etc/mios/blade.d".into(),
            blade_caps: std::env::var("MIOS_BLADE_CAPS").unwrap_or_default(),
        }
    }
}

pub fn probe_http_under_500(host: &str, port: u16, path: &str, timeout: Duration) -> bool {
    let clean_host = host.trim_start_matches('[').trim_end_matches(']');
    let Ok(mut addrs) = (clean_host, port).to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    let Ok(mut s) = TcpStream::connect_timeout(&addr, timeout) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    let req_path = if path.is_empty() { "/" } else { path };
    let req = format!("GET {req_path} HTTP/1.0\r\nHost: {host}\r\n\r\n");
    if s.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0u8; 16];
    let Ok(n) = s.read(&mut head) else {
        return false;
    };
    let line = String::from_utf8_lossy(&head[..n]);
    let mut parts = line.split_whitespace();
    let Some(proto) = parts.next() else {
        return false;
    };
    if !proto.starts_with("HTTP/1.") {
        return false;
    }
    parts
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .is_some_and(|code| (100..500).contains(&code))
}

impl AiPlaneProbe for SystemAiPlaneProbe {
    fn blade_activates(&self, unit: &str) -> bool {
        let blade_path = Path::new(&self.blade_dir);
        if self.blade_caps.trim().is_empty() && !blade_path.is_dir() {
            return true;
        }
        let dropin_dir = Path::new(&self.systemd_dir).join(format!("{unit}.d"));
        let Ok(entries) = std::fs::read_dir(&dropin_dir) else {
            return true;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name();
            let Some(name) = fname.to_str() else { continue };
            if let Some(cap) = name.strip_prefix("50-blade-").and_then(|s| s.strip_suffix(".conf")) {
                if !blade_path.join(cap).exists() {
                    return false;
                }
            }
        }
        true
    }

    fn is_enabled(&self, unit: &str) -> bool {
        Command::new(&self.systemctl_bin)
            .args(["is-enabled", "--quiet", unit])
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn tcp_up(&self, host: &str, port: u16, timeout: Duration) -> bool {
        let clean_host = host.trim_start_matches('[').trim_end_matches(']');
        let Ok(mut addrs) = (clean_host, port).to_socket_addrs() else {
            return false;
        };
        let Some(addr) = addrs.next() else {
            return false;
        };
        TcpStream::connect_timeout(&addr, timeout).is_ok()
    }

    fn http_up(&self, host: &str, port: u16, path: &str, timeout: Duration) -> bool {
        probe_http_under_500(host, port, path, timeout)
    }

    fn core_unit_status(&self, unit: &str) -> (String, String) {
        let load = Command::new(&self.systemctl_bin)
            .args(["show", "-p", "LoadState", "--value", unit])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let state = Command::new(&self.systemctl_bin)
            .args(["is-enabled", unit])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        (load, state)
    }
}

fn split_shell_words(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = line.chars().peekable();

    while let Some(c) = chars.next() {
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                current.push(c);
            }
        } else if in_double {
            if c == '"' {
                in_double = false;
            } else if c == '\\' {
                match chars.next() {
                    Some(next @ ('"' | '\\' | '$' | '`')) => current.push(next),
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    }
                    None => return Err("unterminated escape in double-quoted string".to_string()),
                }
            } else {
                current.push(c);
            }
        } else if c.is_whitespace() {
            if in_token {
                words.push(std::mem::take(&mut current));
                in_token = false;
            }
        } else if c == '#' && !in_token {
            break;
        } else if c == '\'' {
            in_single = true;
            in_token = true;
        } else if c == '"' {
            in_double = true;
            in_token = true;
        } else if c == '\\' {
            in_token = true;
            match chars.next() {
                Some(next) => current.push(next),
                None => return Err("trailing backslash".to_string()),
            }
        } else {
            in_token = true;
            current.push(c);
        }
    }

    if in_single || in_double {
        return Err("unterminated quote".to_string());
    }
    if in_token {
        words.push(current);
    }
    Ok(words)
}

fn is_mios_env_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("MIOS_") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn expand_blade_env_value(raw: &str, env_map: &HashMap<String, String>) -> Result<String, String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            return Err("malformed ${...} reference in runtime posture".to_string());
        };
        let var_name = &after[..end];
        if !is_mios_env_name(var_name) {
            return Err(format!("invalid runtime posture reference: ${{{var_name}}}"));
        }
        let rep = env_map
            .get(var_name)
            .ok_or_else(|| format!("unresolved runtime posture reference: ${{{var_name}}}"))?;
        out.push_str(rep);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    if out.contains('$') || out.contains('`') || out.contains('\0') {
        return Err("unresolved runtime posture expression".to_string());
    }
    Ok(out)
}

fn load_env_with_blade_runtime(
    base_env: &HashMap<String, String>,
    ssot_exports: &BTreeMap<String, String>,
    blade_env_path: &Path,
) -> Result<HashMap<String, String>, String> {
    let mut env_map = base_env.clone();
    for (k, v) in ssot_exports {
        env_map.entry(k.clone()).or_insert_with(|| v.clone());
    }
    let text = match std::fs::read_to_string(blade_env_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(env_map),
        Err(e) => return Err(format!("{}: {e}", blade_env_path.display())),
    };
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let fields = split_shell_words(line)
            .map_err(|e| format!("{}:{line_no}: {e}", blade_env_path.display()))?;
        if fields.is_empty() {
            continue;
        }
        let key = fields[0].split_once('=').map_or(fields[0].as_str(), |(k, _)| k);
        if !matches!(key, "MIOS_BLADE_AUTH_POSTURE" | "MIOS_BLADE_AI_ENDPOINT") {
            continue;
        }
        if fields.len() != 1 {
            return Err(format!(
                "{}:{line_no}: invalid runtime posture field for {key}",
                blade_env_path.display()
            ));
        }
        let Some((k, raw_v)) = fields[0].split_once('=') else {
            return Err(format!(
                "{}:{line_no}: invalid runtime posture field for {key}",
                blade_env_path.display()
            ));
        };
        let val = expand_blade_env_value(raw_v, &env_map)
            .map_err(|e| format!("{}:{line_no}: {k}: {e}", blade_env_path.display()))?;
        env_map.insert(k.to_string(), val);
    }
    Ok(env_map)
}

fn load_ai_plane_config_from(
    root_dir: Option<&Path>,
    override_ssot: Option<&Path>,
    blade_env_path: &Path,
    base_env: &HashMap<String, String>,
) -> Result<AiPlaneConfig, String> {
    let doc: toml::Value = if let Some(path) = override_ssot {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        text.parse().map_err(|e| format!("{}: SSOT unparsable: {e}", path.display()))?
    } else {
        if mios_resolver::layers::resolve_layer_paths(root_dir).is_empty() {
            return Err("no mios.toml found".to_string());
        }
        mios_resolver::resolve_merged(root_dir, false)
            .map_err(|e| format!("SSOT resolution failed: {e}"))?
    };

    let mut exports =
        mios_resolver::emit::build_exports_map(&doc, mios_resolver::stack_offset_of(&doc));
    mios_resolver::emit::resolve_cross_references(&mut exports);

    let env_map = load_env_with_blade_runtime(base_env, &exports, blade_env_path)?;
    parse_ai_plane_value(&doc, &env_map)
}

/// Run the greenboot AI-plane health check (`40-mios-ai-plane.sh` Rust port, task_1665).
pub fn run_ai_plane() -> Result<(), String> {
    let override_ssot = std::env::var("MIOS_CORE_UNITS_SSOT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("MIOS_HEALTHCHECK_SSOT")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .map(std::path::PathBuf::from);
    let blade_env = std::env::var("MIOS_BLADE_ENV")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/run/mios/blade.env".into());
    let base_env: HashMap<String, String> = std::env::vars().collect();
    let cfg = load_ai_plane_config_from(
        None,
        override_ssot.as_deref(),
        Path::new(&blade_env),
        &base_env,
    )?;
    let probe = SystemAiPlaneProbe::default();
    let mut red = 0usize;
    for o in evaluate_ai_plane(&cfg, &probe) {
        match o {
            Outcome::Pass(m) | Outcome::Skip(m) => println!("[mios-greenboot] {m}"),
            Outcome::Fail(m) => {
                eprintln!("[mios-greenboot] FAIL: {m}");
                red += 1;
            }
        }
    }
    if red > 0 {
        Err(format!("{red} AI-plane check(s) failed"))
    } else {
        println!("[mios-greenboot] AI plane healthy");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(UnitState, bool);
    impl Probe for Fake {
        fn unit(&self, _: &str) -> UnitState {
            self.0
        }
        fn http_ok(&self, _: u16, _: &str, _: Duration) -> bool {
            self.1
        }
    }

    fn cfg() -> Config {
        parse_config(
            "[ports]\nhermes=8720\n[greenboot.healthcheck]\ncore_units=[\"a.service\"]\nwait_secs=0\n",
            None,
        )
        .expect("cfg")
    }

    #[test]
    fn hermes_down_is_red_and_port_precedence_holds() {
        assert_eq!(cfg().hermes_port, 8720);
        assert_eq!(parse_config("[greenboot.healthcheck]\n", None).expect("c").hermes_port, 8642);
        let c = parse_config("[ports]\nhermes=1\n[greenboot.healthcheck]\n", Some("9")).expect("c");
        assert_eq!(c.hermes_port, 9);
        let r = evaluate(&cfg(), &Fake(UnitState::Active, false));
        assert!(matches!(r.last(), Some(Outcome::Fail(_))));
        let r = evaluate(&cfg(), &Fake(UnitState::Active, true));
        assert!(r.iter().all(|o| matches!(o, Outcome::Pass(_))));
        let r = evaluate(&cfg(), &Fake(UnitState::NotInstalled, false));
        assert!(r.iter().all(|o| matches!(o, Outcome::Skip(_))));
    }

    struct FakeAiPlane {
        activated: Vec<&'static str>,
        enabled: Vec<&'static str>,
        up_ports: Vec<u16>,
        masked_units: Vec<&'static str>,
    }

    impl AiPlaneProbe for FakeAiPlane {
        fn blade_activates(&self, unit: &str) -> bool {
            self.activated.is_empty() || self.activated.contains(&unit)
        }
        fn is_enabled(&self, unit: &str) -> bool {
            self.enabled.contains(&unit)
        }
        fn tcp_up(&self, _host: &str, port: u16, _timeout: Duration) -> bool {
            self.up_ports.contains(&port)
        }
        fn http_up(&self, _host: &str, port: u16, _path: &str, _timeout: Duration) -> bool {
            self.up_ports.contains(&port)
        }
        fn core_unit_status(&self, unit: &str) -> (String, String) {
            if self.masked_units.contains(&unit) {
                ("loaded".into(), "masked".into())
            } else {
                ("loaded".into(), "enabled".into())
            }
        }
    }

    const AI_SSOT: &str = r#"
[ports]
agent_pipe = 8700
llm_light = 8500
pgvector = 8600

[greenboot]
critical_services = ["agent-pipe", "llm-light", "pgvector"]
blade_reachability_critical = false

[greenboot.probe]
agent_pipe = { kind = "http", path = "/v1/models" }

[units."mios-a.service".Install]
WantedBy = "multi-user.target"
[units."mios-root.target".Unit]
Description = "root"
"#;

    #[test]
    fn ai_plane_all_up_one_down_disabled_and_unresolved_port() {
        let mut env = HashMap::new();
        env.insert("MIOS_GREENBOOT_TIMEOUT_SECS".into(), "0".into());
        env.insert("MIOS_GREENBOOT_POLL_SECS".into(), "0".into());
        let cfg = parse_ai_plane_config(AI_SSOT, &env).expect("ai cfg");
        assert_eq!(cfg.services.len(), 3);
        assert_eq!(cfg.services[0].kind, ProbeKind::Http);
        assert_eq!(cfg.services[0].path, "/v1/models");
        assert_eq!(cfg.services[0].port, Some(8700));
        assert_eq!(cfg.core_units, vec!["mios-a.service", "mios-root.target"]);

        // 1. all-up fixture -> 0 failures
        let all_up = FakeAiPlane {
            activated: vec![],
            enabled: vec![
                "mios-agent-pipe.service",
                "mios-llm-light.service",
                "mios-pgvector.service",
            ],
            up_ports: vec![8700, 8500, 8600],
            masked_units: vec![],
        };
        let res = evaluate_ai_plane(&cfg, &all_up);
        assert!(!res.iter().any(|o| matches!(o, Outcome::Fail(_))), "{res:?}");

        // 2. one-down fixture -> 1 failure
        let one_down = FakeAiPlane {
            up_ports: vec![8700, 8600],
            ..all_up
        };
        let res = evaluate_ai_plane(&cfg, &one_down);
        assert_eq!(res.iter().filter(|o| matches!(o, Outcome::Fail(_))).count(), 1);

        // 3. unit-disabled fixture -> skipped, 0 failures
        let disabled = FakeAiPlane {
            activated: vec![],
            enabled: vec!["mios-agent-pipe.service", "mios-pgvector.service"],
            up_ports: vec![8700, 8600],
            masked_units: vec![],
        };
        let res = evaluate_ai_plane(&cfg, &disabled);
        assert!(!res.iter().any(|o| matches!(o, Outcome::Fail(_))), "{res:?}");
        assert!(res.iter().any(|o| matches!(o, Outcome::Skip(m) if m.contains("not enabled"))));

        // 4. port-unresolved fixture -> fails matching bash 40-mios-ai-plane.sh
        let unresolved_ssot = r#"
[greenboot]
critical_services = ["agent-pipe"]
[units."mios-root.target".Unit]
Description = "root"
"#;
        let unresolved_cfg = parse_ai_plane_config(unresolved_ssot, &env).expect("unresolved cfg");
        assert_eq!(unresolved_cfg.services[0].port, None);
        let res = evaluate_ai_plane(&unresolved_cfg, &disabled);
        assert!(res
            .iter()
            .any(|o| matches!(o, Outcome::Fail(m) if m.contains("port unresolved"))));
    }

    #[test]
    fn ai_plane_endpoint_parsing_and_http_under_500() {
        assert_eq!(
            parse_endpoint_host_port("http://10.0.0.5:8700/v1"),
            Some(("10.0.0.5".into(), 8700))
        );
        assert_eq!(
            parse_endpoint_host_port("https://blade.local/v1"),
            Some(("blade.local".into(), 443))
        );
        assert_eq!(
            parse_endpoint_host_port("http://[::1]:8700/v1"),
            Some(("[::1]".into(), 8700))
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            for status in ["HTTP/1.1 404 Not Found\r\n\r\n", "HTTP/1.1 503 Unavailable\r\n\r\n"] {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 128];
                    let _ = stream.read(&mut buf);
                    let _ = stream.write_all(status.as_bytes());
                }
            }
        });
        assert!(probe_http_under_500("127.0.0.1", port, "/v1/models", Duration::from_secs(2)));
        assert!(!probe_http_under_500("127.0.0.1", port, "/v1/models", Duration::from_secs(2)));
        let _ = handle.join();
    }

    #[test]
    fn ai_plane_missing_critical_services_fails_closed_while_empty_passes() {
        let env = HashMap::new();
        assert!(parse_ai_plane_config("[greenboot]\n", &env).is_err());
        let empty = parse_ai_plane_config("[greenboot]\ncritical_services = []\n", &env).expect("empty ok");
        assert!(empty.services.is_empty());
    }

    #[test]
    fn ai_plane_partial_host_override_merges_with_vendor_ssot() {
        let root = tempfile::tempdir().expect("tempdir");
        let vendor_path = root.path().join("usr/share/mios/mios.toml");
        let host_path = root.path().join("etc/mios/mios.toml");
        let blade_env = root.path().join("run/mios/blade.env");
        std::fs::create_dir_all(vendor_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(host_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(blade_env.parent().unwrap()).unwrap();

        std::fs::write(&vendor_path, AI_SSOT).unwrap();
        // Partial /etc/mios/mios.toml override: no [greenboot].critical_services and no [units.*].
        std::fs::write(
            &host_path,
            r#"
[identity]
hostname = "blade-partial"

[ports]
agent_pipe = 9700

[greenboot]
blade_reachability_critical = true
"#,
        )
        .unwrap();
        std::fs::write(
            &blade_env,
            "MIOS_BLADE_AUTH_POSTURE=\"cluster\"\nMIOS_BLADE_AI_ENDPOINT=\"http://localhost:${MIOS_PORTS_AGENT_PIPE}/v1\"\n",
        )
        .unwrap();

        let cfg = load_ai_plane_config_from(Some(root.path()), None, &blade_env, &HashMap::new())
            .expect("merged vendor + partial host override");
        assert_eq!(
            cfg.services.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["agent-pipe", "llm-light", "pgvector"]
        );
        assert_eq!(cfg.services[0].kind, ProbeKind::Http);
        assert_eq!(cfg.services[0].path, "/v1/models");
        assert_eq!(cfg.services[0].port, Some(9700));
        assert_eq!(cfg.services[1].port, Some(8500));
        assert_eq!(cfg.services[2].port, Some(8600));
        assert!(cfg.blade_reachability_critical);
        assert_eq!(cfg.core_units, vec!["mios-a.service", "mios-root.target"]);
        assert_eq!(cfg.blade_auth_posture.as_deref(), Some("cluster"));
        assert_eq!(
            cfg.blade_ai_endpoint.as_deref(),
            Some("http://localhost:9700/v1")
        );
    }

    #[test]
    fn ai_plane_blade_env_fails_closed_on_malformed_or_unresolved_vars() {
        let root = tempfile::tempdir().expect("tempdir");
        let vendor_path = root.path().join("usr/share/mios/mios.toml");
        std::fs::create_dir_all(vendor_path.parent().unwrap()).unwrap();
        std::fs::write(&vendor_path, AI_SSOT).unwrap();

        let blade_env = root.path().join("blade.env");
        let base_env = HashMap::new();
        let exports = BTreeMap::from([("MIOS_PORTS_AGENT_PIPE".to_string(), "8700".to_string())]);

        // Positive control: valid ${MIOS_PORTS_*} reference + unrelated key + inline comment.
        std::fs::write(
            &blade_env,
            concat!(
                "MIOS_BLADE_TYPE=\"blade\"\n",
                "MIOS_BLADE_AUTH_POSTURE=\"local\" # comment\n",
                "MIOS_BLADE_AI_ENDPOINT=\"http://localhost:${MIOS_PORTS_AGENT_PIPE}/v1\"\n",
            ),
        )
        .unwrap();
        let ok_env = load_env_with_blade_runtime(&base_env, &exports, &blade_env)
            .expect("valid blade.env should load");
        assert_eq!(
            ok_env.get("MIOS_BLADE_AI_ENDPOINT").map(String::as_str),
            Some("http://localhost:8700/v1")
        );

        let bad_cases = [
            "MIOS_BLADE_AI_ENDPOINT=\"http://localhost:${MIOS_PORTS_UNKNOWN}/v1\"\n",
            "MIOS_BLADE_AI_ENDPOINT=\"http://localhost:${MIOS_PORTS_AGENT_PIPE/v1\"\n",
            "MIOS_BLADE_AI_ENDPOINT=\"http://localhost:${}/v1\"\n",
            "MIOS_BLADE_AI_ENDPOINT=\"http://localhost:${lowercase}/v1\"\n",
            "MIOS_BLADE_AI_ENDPOINT=\"$(touch /tmp/must-not-run)\"\n",
            "MIOS_BLADE_AI_ENDPOINT=\"`id`\"\n",
            "MIOS_BLADE_AI_ENDPOINT=\"unclosed\n",
            "MIOS_BLADE_AI_ENDPOINT=\"http://localhost:8700/v1\" extra_token\n",
            "MIOS_BLADE_AI_ENDPOINT\n",
        ];
        for case in bad_cases {
            std::fs::write(&blade_env, case).unwrap();
            assert!(
                load_env_with_blade_runtime(&base_env, &exports, &blade_env).is_err(),
                "expected fail-closed error for blade.env: {case:?}"
            );
            assert!(
                load_ai_plane_config_from(Some(root.path()), None, &blade_env, &base_env).is_err(),
                "expected run_ai_plane loader to fail closed for blade.env: {case:?}"
            );
        }
    }
}
