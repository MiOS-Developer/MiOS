// AI-hint: `mios-gen render-guacamole` renders mios-guacamole's GUACAMOLE_HOME template from [guacamole]: user-mapping.xml (one connection per mesh host and session type; guacd's credentials are read server-side from secrets.env at render time; root:<file_group> 0640 under /run) and connections.json (the secret-free catalog of stable ids and client URLs the session selector links to). `mios-gen guacamole-url` prints one id and URL from the SSOT alone.
// AI-related: usr/share/mios/mios.toml, usr/share/doc/mios/guides/guacamole-connections.md, tools/native/mios-service-core/src/remote_avail.rs, tools/native/mios-service-core/src/tailnet.rs
// AI-functions: label, connection_id, client_identifier, client_path, settings, hosts, hosts_seen, plan, gate, render, origin, origin_seen, run_render, run_url
use mios_service_core::tailnet::{self, Source, View};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

/// The JSON report's target label (the real path is /run/<[guacamole].runtime_dir>/).
pub const TARGET: &str = "/run/<guacamole.runtime_dir>/user-mapping.xml";
#[cfg_attr(not(unix), allow(dead_code))]
pub const MAPPING_FILE: &str = "user-mapping.xml";
#[cfg_attr(not(unix), allow(dead_code))]
pub const CATALOG_FILE: &str = "connections.json";
const PROTOCOLS: [&str; 3] = ["rdp", "vnc", "ssh"];
/// guacd parameters a session table may not set: the renderer owns the target and
/// every credential comes from secrets.env, never from an SSOT value.
const RESERVED: [&str; 7] = [
    "hostname",
    "port",
    "username",
    "password",
    "domain",
    "private-key",
    "passphrase",
];

fn get<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(data, |v, k| v.get(k))
}

fn text(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").to_string()
}

fn texts(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// A non-empty string at a dotted SSOT path.
fn required(data: &Value, path: &str) -> Result<String, String> {
    match text(get(data, path)) {
        v if v.is_empty() => Err(format!("{path} must be a non-empty string in the SSOT")),
        v => Ok(v),
    }
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Integer(n) => Some(n.to_string()),
        Value::Boolean(b) => Some(b.to_string()),
        _ => None,
    }
}

// Host labels, connection ids and client URLs are shared with the session selector, which
// deep-links to the same `<session>@<host>` connections (mios_service_core::remote_avail).
#[cfg(test)]
use mios_service_core::remote_avail::{b64_encode, client_identifier};
pub use mios_service_core::remote_avail::{client_path, connection_id, host_label as label};

/// Standard or URL-safe base64, whitespace ignored; None on any other byte.
fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in input.bytes().filter(|c| !c.is_ascii_whitespace()) {
        if c == b'=' {
            break;
        }
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Single-quote a word for the SSH session's remote shell unless it is plain.
fn shell_word(w: &str) -> String {
    if !w.is_empty()
        && w.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-=:,+@".contains(c))
    {
        w.to_string()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// `*` and `?` glob over a host label.
fn glob_match(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[derive(Debug, Clone)]
pub struct Session {
    pub key: String,
    pub label: String,
    pub protocol: String,
    pub port_key: String,
    /// The login name [guacamole.sessions.*].username_source resolves to.
    pub username: String,
    pub username_key: String,
    pub password_key: String,
    pub private_key_key: String,
    pub passphrase_key: String,
    /// The secrets.env keys hold each host's OWN sign-in, generated there
    /// ([guacamole.sessions.*].credentials_scope = "host"): only this host's connection carries
    /// them; a peer's connection asks. "mesh" (the default): one sign-in for every host.
    pub host_credentials: bool,
    pub domain: String,
    /// The SSH command [guacamole.sessions.*].command_source resolves to.
    pub command: String,
    pub warning: String,
    pub parameters: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub name: String,
    pub address: String,
    pub kind: String,
    pub sessions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub connections: bool,
    pub runtime_dir: String,
    #[cfg_attr(not(unix), allow(dead_code))]
    pub file_group: String,
    pub data_source: String,
    pub url_path: String,
    pub login_user: String,
    pub login_password_keys: Vec<String>,
    pub self_name: String,
    pub self_kind: String,
    pub discover: bool,
    pub guest_suffix: String,
    pub offer: BTreeMap<String, Vec<String>>,
    pub sessions: BTreeMap<String, Session>,
    pub hosts: Vec<Host>,
    pub ports: BTreeMap<String, u16>,
    pub loopback: String,
    /// The private local WayVNC capture uses the software fallback.
    pub local_private_vnc_software: bool,
    pub host_glob: String,
    /// [guacamole].peer_tags: a discovered peer must carry one of these tailnet tags (every MiOS host is tagged,
    /// [tailscale.services].host_tags); empty = no tag filter. Cloud and agent nodes without one are left out.
    pub peer_tags: Vec<String>,
    /// [guacamole].skip_offline: a peer the tailnet reports offline gets no connection.
    pub skip_offline: bool,
    /// [guacamole].local_vnc_hostname: the name every VNC connection to this host uses instead
    /// of loopback ("" = loopback). A patched guacd that pins X509Plain by host name
    /// (tools/patches/guacamole) then verifies the private and the shared screen alike.
    pub local_vnc_hostname: String,
    pub etc_dir: String,
    /// svc:<label> of the enabled Tailscale Service that carries serve_route.
    pub service: Option<String>,
    /// [tailscale.serve.routes.<serve_route>] is on: the web app on this node's name.
    pub node_route: bool,
    pub web_port: Option<u16>,
}

/// A guacd parameter table: string, integer or boolean values, never a key the renderer owns.
fn parameters_of(
    p: Option<&Value>,
    at: &str,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    if let Some(p) = p.and_then(Value::as_table) {
        for (k, v) in p {
            if RESERVED.contains(&k.as_str()) {
                return Err(format!(
                    "{at}.{k}: the renderer sets it (a credential is a secrets.env key, never an SSOT value)"
                ));
            }
            let v = scalar(v)
                .ok_or_else(|| format!("{at}.{k} must be a string, integer or boolean"))?;
            out.insert(k.clone(), v);
        }
    }
    Ok(())
}

/// The (user, password) secrets.env key names of the transport that serves session type `key` on
/// [ports] key `port_key` ([remote.sessions.<key>].transports, [remote.transports.<t>].secrets).
fn transport_keys(data: &Value, key: &str, port_key: &str) -> Result<(String, String), String> {
    let names = texts(get(data, &format!("remote.sessions.{key}.transports")));
    let t = names
        .iter()
        .find(|n| text(get(data, &format!("remote.transports.{n}.port"))) == port_key)
        .ok_or_else(|| {
            format!("no [remote.sessions.{key}].transports entry is served on [ports].{port_key}")
        })?;
    let paths = texts(get(data, &format!("remote.transports.{t}.secrets")));
    let resolved: Vec<String> = paths.iter().map(|p| text(get(data, p))).collect();
    match resolved.as_slice() {
        [user, pass] if !user.is_empty() && !pass.is_empty() => Ok((user.clone(), pass.clone())),
        _ => Err(format!(
            "[remote.transports.{t}].secrets must name two secrets.env keys (user, password)"
        )),
    }
}

/// One [guacamole.sessions.<key>] table over [guacamole.defaults]: a session key overrides the
/// default of the same name; parameters start from the protocol's defaults and the session's own
/// override them per parameter.
fn session_of(
    data: &Value,
    key: &str,
    t: &Value,
    defaults: Option<&Value>,
) -> Result<Session, String> {
    let at = |k: &str| format!("[guacamole.sessions.{key}].{k}");
    let field = |k: &str| t.get(k).or_else(|| defaults.and_then(|d| d.get(k)));
    if label(key) != key {
        return Err(format!(
            "[guacamole.sessions.{key}]: a session key is a lowercase [a-z0-9-] label"
        ));
    }
    let protocol = text(t.get("protocol"));
    if !PROTOCOLS.contains(&protocol.as_str()) {
        return Err(format!(
            "{} = {protocol:?}: one of {}",
            at("protocol"),
            PROTOCOLS.join(", ")
        ));
    }
    let port_key = text(t.get("port_key"));
    if port_key.is_empty() {
        return Err(format!("{} must name a [ports] key", at("port_key")));
    }
    let username = match text(field("username_source")).as_str() {
        "" => String::new(),
        src => text(get(data, src)),
    };
    let command = match text(t.get("command_source")).as_str() {
        "" => String::new(),
        src => match get(data, src) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(Value::as_str)
                .map(shell_word)
                .collect::<Vec<_>>()
                .join(" "),
            _ => {
                return Err(format!(
                    "{} = {src:?} names no string or array in the SSOT",
                    at("command_source")
                ))
            }
        },
    };
    let scope = text(field("credentials_scope"));
    if !matches!(scope.as_str(), "" | "mesh" | "host") {
        return Err(format!(
            "{} = {scope:?}: \"mesh\" (one sign-in for every host) or \"host\" (each host's own)",
            at("credentials_scope")
        ));
    }
    let host_credentials = scope == "host";
    // transport_credentials: the session signs in with the secrets.env keys its server's own
    // transport names ([remote.transports.<t>].secrets: [user key, password key]), the
    // [remote.sessions.<key>] transport on this session's port_key -- one copy of the key names.
    let (username_key, password_key) = match t.get("transport_credentials") {
        None | Some(Value::Boolean(false)) => {
            (text(t.get("username_key")), text(t.get("password_key")))
        }
        Some(Value::Boolean(true)) => {
            if t.get("username_key").is_some() || t.get("password_key").is_some() {
                return Err(format!(
                    "{}: give transport_credentials or username_key/password_key, not both",
                    at("transport_credentials")
                ));
            }
            transport_keys(data, key, &port_key)
                .map_err(|e| format!("{}: {e}", at("transport_credentials")))?
        }
        Some(_) => return Err(format!("{} must be a boolean", at("transport_credentials"))),
    };
    let mut parameters = BTreeMap::new();
    parameters_of(
        defaults
            .and_then(|d| d.get("parameters"))
            .and_then(|p| p.get(&protocol)),
        &format!("[guacamole.defaults.parameters.{protocol}]"),
        &mut parameters,
    )?;
    parameters_of(t.get("parameters"), &at("parameters"), &mut parameters)?;
    Ok(Session {
        key: key.to_string(),
        label: match text(t.get("label")).as_str() {
            "" => key.to_string(),
            l => l.to_string(),
        },
        protocol,
        port_key,
        username,
        username_key,
        password_key,
        private_key_key: text(t.get("private_key_key")),
        passphrase_key: text(t.get("passphrase_key")),
        host_credentials,
        domain: text(t.get("domain")),
        command,
        warning: text(t.get("warning")),
        parameters,
    })
}

/// [guacamole] and everything it names, from a merged SSOT.
pub fn settings(data: &Value) -> Result<Settings, String> {
    let g = data
        .get("guacamole")
        .filter(|g| g.is_table())
        .ok_or("[guacamole] is missing from the SSOT")?;
    let need = |k: &str| -> Result<String, String> {
        match text(g.get(k)) {
            v if v.is_empty() => Err(format!("[guacamole].{k} must be a non-empty string")),
            v => Ok(v),
        }
    };
    let runtime_dir = need("runtime_dir")?;
    if runtime_dir.contains('/') || runtime_dir.starts_with('.') {
        return Err(format!(
            "[guacamole].runtime_dir = {runtime_dir:?}: one directory name under /run"
        ));
    }

    let mut sessions = BTreeMap::new();
    let table = g
        .get("sessions")
        .and_then(Value::as_table)
        .filter(|t| !t.is_empty())
        .ok_or("guacamole.sessions must hold at least one session table")?;
    let defaults = g.get("defaults").filter(|d| d.is_table());
    for (key, t) in table {
        sessions.insert(key.clone(), session_of(data, key, t, defaults)?);
    }

    let mut offer = BTreeMap::new();
    if let Some(t) = g.get("offer").and_then(Value::as_table) {
        for (kind, list) in t {
            offer.insert(kind.clone(), texts(Some(list)));
        }
    }

    let mut hosts = Vec::new();
    for (i, h) in g
        .get("hosts")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let name = label(&text(h.get("name")));
        let address = text(h.get("address"));
        if name.is_empty() || address.is_empty() {
            return Err(format!("guacamole.hosts[{i}] needs a name and an address"));
        }
        let kind = match text(h.get("kind")).as_str() {
            "" => "blade".to_string(),
            k => k.to_string(),
        };
        let sessions = match h.get("sessions") {
            Some(list) => texts(Some(list)),
            None => offer.get(&kind).cloned().unwrap_or_default(),
        };
        hosts.push(Host {
            name,
            address,
            kind,
            sessions,
        });
    }

    let offset = mios_resolver::stack_offset_of(data);
    let mut ports = BTreeMap::new();
    if let Some(t) = data.get("ports").and_then(Value::as_table) {
        for (k, v) in t {
            if k == "stack_id" {
                continue;
            }
            if let Some(p) = v
                .as_integer()
                .and_then(|n| u16::try_from(n + offset).ok())
                .filter(|p| *p > 0)
            {
                ports.insert(k.clone(), p);
            }
        }
    }

    let route = text(g.get("serve_route"));
    let on = |path: &str| get(data, path).and_then(Value::as_bool) == Some(true);
    let service = if on("tailscale.services.enabled") && !route.is_empty() {
        get(data, "tailscale.services")
            .and_then(Value::as_table)
            .and_then(|t| {
                t.iter().find(|(_, svc)| {
                    svc.get("enabled").and_then(Value::as_bool) == Some(true)
                        && texts(svc.get("routes")).contains(&route)
                })
            })
            .map(|(k, _)| k.clone())
    } else {
        None
    };
    let route_path = format!("tailscale.serve.routes.{route}");
    let node_route =
        !route.is_empty() && on("tailscale.serve.enabled") && on(&format!("{route_path}.enabled"));
    let web_port = ports
        .get(&text(get(data, &format!("{route_path}.upstream"))))
        .copied();

    let login_user = match text(g.get("login_user_source")).as_str() {
        "" => String::new(),
        src => text(get(data, src)),
    };
    let host_glob = match text(get(data, "terminal.sessions.node_host_glob")).as_str() {
        "" => "*".to_string(),
        g => g.to_string(),
    };

    Ok(Settings {
        connections: g
            .get("connections")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        runtime_dir,
        file_group: need("file_group")?,
        data_source: need("data_source")?,
        url_path: need("url_path")?,
        login_user,
        login_password_keys: texts(g.get("login_password_keys")),
        self_name: label(&text(g.get("self_name"))),
        self_kind: match text(g.get("self_kind")).as_str() {
            "" => "blade".to_string(),
            k => k.to_string(),
        },
        discover: g.get("discover").and_then(Value::as_bool).unwrap_or(true),
        guest_suffix: text(g.get("guest_suffix")),
        offer,
        sessions,
        hosts,
        ports,
        loopback: required(data, "network.loopback")?,
        local_private_vnc_software: get(data, "remote.vnc.mode").and_then(Value::as_str)
            == Some("own")
            && get(data, "remote.vnc.capture_dmabuf").and_then(Value::as_bool) == Some(false),
        host_glob,
        peer_tags: texts(g.get("peer_tags")),
        skip_offline: g
            .get("skip_offline")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        local_vnc_hostname: text(g.get("local_vnc_hostname")),
        etc_dir: required(data, "paths.etc_dir")?,
        service,
        node_route,
        web_port,
    })
}

fn status_text<'a>(status: Option<&'a Json>, path: &[&str]) -> &'a str {
    let mut v = match status {
        Some(v) => v,
        None => return "",
    };
    for k in path {
        v = match v.get(k) {
            Some(n) => n,
            None => return "",
        };
    }
    v.as_str().unwrap_or("")
}

/// A peer's tailnet address: its first IPv4, else its first address, else its DNS name.
fn tailnet_address(peer: &Json) -> Option<String> {
    let ips: Vec<&str> = peer
        .get("TailscaleIPs")
        .and_then(Json::as_array)
        .map(|a| a.iter().filter_map(Json::as_str).collect())
        .unwrap_or_default();
    ips.iter()
        .find(|ip| ip.contains('.'))
        .or_else(|| ips.first())
        .map(|ip| ip.to_string())
        .or_else(|| {
            peer.get("DNSName")
                .and_then(Json::as_str)
                .map(|d| d.trim_end_matches('.').to_string())
                .filter(|d| !d.is_empty())
        })
}

/// Every mesh host, sorted by label: this host (over loopback), the host tier's
/// [[guacamole.hosts]], then tailnet peers (`status` = `tailscale status --json`) of
/// tailnet OS linux (kind blade) or windows (kind windows, plus its MiOS-DEV guest).
/// Shared nodes and hosted exit nodes (a Location) are no MiOS hosts and are left out.
#[cfg(test)]
pub fn hosts(
    st: &Settings,
    status: Option<&Json>,
    os_hostname: &str,
    notes: &mut Vec<String>,
) -> Vec<Host> {
    hosts_seen(st, status, false, os_hostname, notes)
}

/// [`hosts`] from a tailnet view. `guest` = the status is a WSL guest's Windows host's (its Self
/// is that host, never this one): the Windows host is then listed with its own sessions at its
/// tailnet address, and this guest is labelled as every other host labels it --
/// "<windows host><guest_suffix>" -- taking the guest offer, so no second guest is derived.
pub fn hosts_seen(
    st: &Settings,
    status: Option<&Json>,
    guest: bool,
    os_hostname: &str,
    notes: &mut Vec<String>,
) -> Vec<Host> {
    let offer = |kind: &str| st.offer.get(kind).cloned().unwrap_or_default();
    let mut by_name: BTreeMap<String, Host> = BTreeMap::new();
    let windows_host = if guest {
        label(status_text(status, &["Self", "HostName"]))
    } else {
        String::new()
    };
    if st.discover && !windows_host.is_empty() && glob_match(&st.host_glob, &windows_host) {
        match status.and_then(|s| s.get("Self")).and_then(tailnet_address) {
            Some(address) => {
                by_name.insert(
                    windows_host.clone(),
                    Host {
                        name: windows_host.clone(),
                        address,
                        kind: "windows".to_string(),
                        sessions: offer("windows"),
                    },
                );
            }
            None => notes.push(format!(
                "this guest's Windows host {windows_host}: no address -- skipped"
            )),
        }
    }
    if st.discover {
        if let Some(peers) = status.and_then(|s| s.get("Peer")).and_then(Json::as_object) {
            for peer in peers.values() {
                if peer.get("ShareeNode").and_then(Json::as_bool) == Some(true)
                    || peer.get("Location").is_some_and(|l| !l.is_null())
                {
                    continue;
                }
                let name = label(peer.get("HostName").and_then(Json::as_str).unwrap_or(""));
                if name.is_empty() || !glob_match(&st.host_glob, &name) {
                    continue;
                }
                if !st.peer_tags.is_empty() {
                    let tagged = peer.get("Tags").and_then(Json::as_array).is_some_and(|t| {
                        t.iter()
                            .filter_map(Json::as_str)
                            .any(|t| st.peer_tags.iter().any(|w| w == t))
                    });
                    if !tagged {
                        notes.push(format!("tailnet peer {name}: no MiOS host tag -- skipped"));
                        continue;
                    }
                }
                if st.skip_offline && peer.get("Online").and_then(Json::as_bool) == Some(false) {
                    notes.push(format!("tailnet peer {name}: offline -- skipped"));
                    continue;
                }
                // The Windows host is this view's Self: a peer reusing its HostName (a stale
                // node of the same machine) never replaces it.
                if !windows_host.is_empty() && name == windows_host {
                    notes.push(format!(
                        "tailnet peer {name}: has this guest's Windows host's name -- skipped"
                    ));
                    continue;
                }
                let kind = match peer.get("OS").and_then(Json::as_str).unwrap_or("") {
                    "linux" => "blade",
                    "windows" => "windows",
                    _ => continue,
                };
                let Some(address) = tailnet_address(peer) else {
                    notes.push(format!("tailnet peer {name}: no address -- skipped"));
                    continue;
                };
                if kind == "windows" && !st.guest_suffix.is_empty() && !offer("guest").is_empty() {
                    let guest = label(&format!("{name}{}", st.guest_suffix));
                    by_name.insert(
                        guest.clone(),
                        Host {
                            name: guest,
                            address: address.clone(),
                            kind: "guest".to_string(),
                            sessions: offer("guest"),
                        },
                    );
                }
                by_name.insert(
                    name.clone(),
                    Host {
                        name,
                        address,
                        kind: kind.to_string(),
                        sessions: offer(kind),
                    },
                );
            }
        }
    }
    for h in &st.hosts {
        by_name.insert(h.name.clone(), h.clone());
    }
    // A guest's own label is the one every other host derives for it from its Windows host.
    let derived = if guest {
        if !windows_host.is_empty() && !st.guest_suffix.is_empty() {
            label(&format!("{windows_host}{}", st.guest_suffix))
        } else {
            Default::default()
        }
    } else {
        label(status_text(status, &["Self", "HostName"]))
    };
    let me = [st.self_name.clone(), derived, label(os_hostname)]
        .into_iter()
        .find(|n| !n.is_empty());
    let kind = if guest && st.offer.contains_key("guest") {
        "guest".to_string()
    } else {
        st.self_kind.clone()
    };
    match me {
        Some(name) => {
            let sessions = st
                .hosts
                .iter()
                .find(|h| h.name == name)
                .map(|h| h.sessions.clone())
                .unwrap_or_else(|| offer(&kind));
            by_name.insert(
                name.clone(),
                Host {
                    name,
                    address: st.loopback.clone(),
                    kind,
                    sessions,
                },
            );
        }
        None => notes.push(
            "this host has no label (set [guacamole].self_name) -- its own sessions are skipped"
                .to_string(),
        ),
    }
    by_name.into_values().collect()
}

#[derive(Debug, Clone)]
pub struct Planned {
    pub id: String,
    pub host: Host,
    pub session: Session,
    pub port: u16,
}

/// One connection per host and offered session whose [ports] key resolves, sorted by id.
pub fn plan(st: &Settings, hosts: &[Host], notes: &mut Vec<String>) -> Vec<Planned> {
    let mut out = Vec::new();
    let mut no_port: BTreeSet<(String, String)> = BTreeSet::new();
    for h in hosts {
        for key in &h.sessions {
            let Some(session) = st.sessions.get(key) else {
                notes.push(format!(
                    "{}: session {key:?} has no [guacamole.sessions.{key}] table -- skipped",
                    h.name
                ));
                continue;
            };
            let Some(port) = st.ports.get(&session.port_key) else {
                no_port.insert((key.clone(), session.port_key.clone()));
                continue;
            };
            out.push(Planned {
                id: connection_id(key, &h.name),
                host: h.clone(),
                session: session.clone(),
                port: *port,
            });
        }
    }
    for (key, port_key) in no_port {
        notes.push(format!(
            "session {key:?}: [ports].{port_key} is not set -- its connections are skipped until it is"
        ));
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// A planned connection the target cannot serve, and why (connections.json `unavailable`).
#[derive(Debug, Clone, PartialEq)]
pub struct Skipped {
    pub id: String,
    pub host: String,
    pub session: String,
    pub label: String,
    pub reason: String,
}

/// The shared availability report ([remote.sessions] type map) a host of this kind is judged by:
/// this host is probed (`root`'s durable facts: units, binaries, secrets.env), a guest is a WSL
/// guest and a Blade bare metal by assumption, and a Windows host has no MiOS session map.
/// Transient facts (a desktop not running now) are left to the selector: the render outlives them.
fn kind_report(
    data: &Value,
    root: &Path,
    st: &Settings,
    host: &Host,
) -> Option<mios_service_core::remote_avail::Report> {
    use mios_service_core::remote_avail::{report, HostFacts, Live};
    if host.address == st.loopback {
        let facts = HostFacts::probe(&root.join("sys"), &root.join("proc"));
        return report(data, Some(root), &facts, &Live::durable(data, root), None).ok();
    }
    let virt = match host.kind.as_str() {
        "guest" => "wsl",
        "blade" => "none",
        _ => return None,
    };
    report(
        data,
        None,
        &HostFacts::assumed(virt)?,
        &Live::default(),
        None,
    )
    .ok()
}

/// SKIP_IF_UNAVAILABLE for connections: a planned connection whose session the target cannot
/// serve (no compositor, no forward from the Windows host, a server not installed, its sign-in
/// unset) is not rendered and is listed with its reason instead; an available one dials the
/// port the target is reached on (a guest's sshd on the forwarded [ports].ssh_wsl).
pub fn gate(
    data: &Value,
    root: &Path,
    st: &Settings,
    planned: Vec<Planned>,
    notes: &mut Vec<String>,
) -> (Vec<Planned>, Vec<Skipped>) {
    let mut reports: BTreeMap<String, Option<mios_service_core::remote_avail::Report>> =
        BTreeMap::new();
    let (mut keep, mut skipped) = (Vec::new(), Vec::new());
    for mut p in planned {
        let report = reports
            .entry(p.host.name.clone())
            .or_insert_with(|| kind_report(data, root, st, &p.host));
        let Some(t) = report
            .as_ref()
            .and_then(|r| r.transport(&p.session.key, &p.session.port_key))
        else {
            keep.push(p);
            continue;
        };
        match &t.reason {
            None => {
                p.port = t.port;
                keep.push(p);
            }
            Some(reason) => {
                notes.push(format!("{}: skipped -- {reason}", p.id));
                skipped.push(Skipped {
                    id: p.id.clone(),
                    host: p.host.name.clone(),
                    session: p.session.key.clone(),
                    label: p.session.label.clone(),
                    reason: reason.clone(),
                });
            }
        }
    }
    (keep, skipped)
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The value of secrets.env key `key`; None for no key, an absent key or an empty value.
fn secret<'a>(secrets: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if key.is_empty() {
        return None;
    }
    secrets
        .get(key)
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

/// user-mapping.xml and the catalog. `secrets` are the secrets.env pairs; `origin` the
/// catalog's URL origin. Notes name keys and connections, never a value.
pub fn render(
    st: &Settings,
    planned: &[Planned],
    secrets: &BTreeMap<String, String>,
    origin: Option<&str>,
    notes: &mut Vec<String>,
) -> (String, Json) {
    let secret = |key: &str| secret(secrets, key);
    let password = st.login_password_keys.iter().find_map(|k| secret(k));
    let login = match (st.login_user.is_empty(), password) {
        (false, Some(p)) => Some((st.login_user.clone(), sha256_hex(p))),
        (true, _) => {
            notes.push(
                "[guacamole].login_user_source names no login -- no file login is rendered"
                    .to_string(),
            );
            None
        }
        (false, None) => {
            notes.push(format!(
                "no Guacamole login: set one of {} in secrets.env -- no file login is rendered",
                st.login_password_keys.join(", ")
            ));
            None
        }
    };

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!-- GENERATED by `mios-gen render-guacamole` from mios.toml [guacamole] and secrets.env; do not edit; re-render. -->\n\
         <user-mapping>\n",
    );
    let mut entries = Vec::new();
    let mut body = String::new();
    for p in planned {
        let s = &p.session;
        let mut params: BTreeMap<String, String> = s.parameters.clone();
        // Software capture in the separate local seat uses the tested raw
        // encoding and a fixed framebuffer, unless the host's own session
        // parameters say otherwise. Do not alter a peer's encoding, the
        // shared screen, or any connection/authentication parameters here.
        if st.local_private_vnc_software
            && p.host.address == st.loopback
            && s.key == "mios"
            && s.protocol == "vnc"
            && s.port_key == "vnc"
        {
            params.entry("encodings".into()).or_insert("raw".into());
            params
                .entry("disable-display-resize".into())
                .or_insert("true".into());
        }
        let hostname = if s.protocol == "vnc"
            && p.host.address == st.loopback
            && !st.local_vnc_hostname.is_empty()
        {
            st.local_vnc_hostname.clone()
        } else {
            p.host.address.clone()
        };
        params.insert("hostname".into(), hostname);
        params.insert("port".into(), p.port.to_string());
        let mut prompts = Vec::new();
        // A host-scoped sign-in is this host's own (generated here, e.g. by mios-rdp gnome): only
        // this host's connection carries it, a peer's asks for the peer's.
        let own = !s.host_credentials || p.host.address == st.loopback;
        let secret = |key: &str| if own { secret(key) } else { None };
        let user = secret(&s.username_key)
            .map(str::to_string)
            .unwrap_or_else(|| s.username.clone());
        if !user.is_empty() {
            params.insert("username".into(), user);
        }
        if !s.domain.is_empty() {
            params.insert("domain".into(), s.domain.replace("{host}", &p.host.name));
        }
        if !s.command.is_empty() {
            params.insert("command".into(), s.command.clone());
        }
        if !s.password_key.is_empty() {
            match secret(&s.password_key) {
                Some(v) => {
                    params.insert("password".into(), v.to_string());
                }
                None => prompts.push(s.password_key.clone()),
            }
        }
        if !s.private_key_key.is_empty() {
            let key = secret(&s.private_key_key)
                .map(|v| b64_decode(v).and_then(|b| String::from_utf8(b).ok()));
            match key {
                Some(Some(pem)) if !pem.trim().is_empty() => {
                    params.insert("private-key".into(), pem);
                }
                Some(_) => {
                    notes.push(format!(
                        "{}: {} is not the base64 of a text private key -- skipped",
                        p.id, s.private_key_key
                    ));
                    continue;
                }
                None if s.protocol == "ssh" => {
                    notes.push(format!(
                        "{}: {} is unset in secrets.env and sshd takes public keys only -- skipped",
                        p.id, s.private_key_key
                    ));
                    continue;
                }
                None => prompts.push(s.private_key_key.clone()),
            }
            if let Some(v) = secret(&s.passphrase_key) {
                params.insert("passphrase".into(), v.to_string());
            }
        }
        if !prompts.is_empty() && !own {
            notes.push(format!(
                "{}: {} is {}'s own sign-in (host-scoped) -- Guacamole asks for it",
                p.id,
                prompts.join(", "),
                p.host.name
            ));
        } else if !prompts.is_empty() {
            notes.push(format!(
                "{}: {} unset in secrets.env -- Guacamole asks for it",
                p.id,
                prompts.join(", ")
            ));
        }
        body.push_str(&format!(
            "    <connection name=\"{}\">\n      <protocol>{}</protocol>\n",
            xml_escape(&p.id),
            xml_escape(&s.protocol)
        ));
        for (k, v) in &params {
            body.push_str(&format!(
                "      <param name=\"{}\">{}</param>\n",
                xml_escape(k),
                xml_escape(v)
            ));
        }
        body.push_str("    </connection>\n");
        let path = client_path(&st.url_path, &p.id, &st.data_source);
        entries.push(json!({
            "id": p.id,
            "object": "guacamole.connection",
            "host": p.host.name,
            "kind": p.host.kind,
            "session": s.key,
            "label": s.label,
            "protocol": s.protocol,
            "path": path,
            "url": origin.map(|o| format!("{}{path}", o.trim_end_matches('/'))),
            "credentials": if prompts.is_empty() { "server" } else { "prompt" },
            "warning": (!s.warning.is_empty()).then(|| s.warning.clone()),
        }));
    }
    match &login {
        Some((user, hash)) => {
            xml.push_str(&format!(
                "  <authorize username=\"{}\" password=\"{hash}\" encoding=\"sha256\">\n",
                xml_escape(user)
            ));
            xml.push_str(&body);
            xml.push_str("  </authorize>\n");
        }
        None => xml.push_str("  <!-- no login: see [guacamole].login_password_keys -->\n"),
    }
    xml.push_str("</user-mapping>\n");
    let catalog = json!({
        "object": "list",
        "data_source": st.data_source,
        "login": if login.is_some() { "configured" } else { "unset" },
        "data": if login.is_some() { entries } else { Vec::new() },
    });
    (xml, catalog)
}

/// KEY=value pairs of a root-owned 0600 secrets.env (mios_credentials._env_file's
/// rules); anything else is refused and reads as no credential set.
#[cfg(unix)]
fn read_secrets(path: &Path, notes: &mut Vec<String>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    {
        use rustix::fs::{Mode, OFlags};
        use std::io::Read;
        use std::os::unix::fs::MetadataExt;
        let fd = match rustix::fs::open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(e) => {
                notes.push(format!(
                    "{}: not readable ({e}) -- no credential is set",
                    path.display()
                ));
                return out;
            }
        };
        let mut file = fs::File::from(fd);
        let refuse = match file.metadata() {
            Err(e) => Some(format!("cannot stat it ({e})")),
            Ok(m) if !m.is_file() => Some("not a regular file".to_string()),
            Ok(m) if m.mode() & 0o7777 != 0o600 => {
                Some(format!("mode {:04o}, want 0600", m.mode() & 0o7777))
            }
            Ok(m) if m.uid() != 0 && m.uid() != rustix::process::geteuid().as_raw() => {
                Some(format!("owned by uid {}, want root", m.uid()))
            }
            Ok(_) => None,
        };
        if let Some(why) = refuse {
            notes.push(format!(
                "refusing {}: {why} -- no credential is set",
                path.display()
            ));
            return out;
        }
        let mut raw = String::new();
        if file.read_to_string(&mut raw).is_err() {
            notes.push(format!(
                "{}: not UTF-8 -- no credential is set",
                path.display()
            ));
            return out;
        }
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let mut v = v.trim();
            if v.len() >= 2 && (v.starts_with('"') || v.starts_with('\'')) && v.ends_with(&v[..1]) {
                v = &v[1..v.len() - 1];
            }
            out.insert(k.trim().to_string(), v.to_string());
        }
    }
    out
}

#[cfg(not(unix))]
fn read_secrets(path: &Path, notes: &mut Vec<String>) -> BTreeMap<String, String> {
    notes.push(format!(
        "{}: secrets.env is read on Linux only -- no credential is set",
        path.display()
    ));
    BTreeMap::new()
}

/// The catalog's URL origin: the Tailscale Service carrying serve_route, else this
/// node's route; None while neither is published or the tailnet name is unknown.
#[cfg(test)]
pub fn origin(st: &Settings, status: Option<&Json>) -> Option<String> {
    origin_seen(st, status, false)
}

/// [`origin`] from a tailnet view; `guest` = a WSL guest's Windows host's status, whose Self
/// is that host: no `tailscale serve` route of this guest's runs there, so only a Service names one.
pub fn origin_seen(st: &Settings, status: Option<&Json>, guest: bool) -> Option<String> {
    let suffix = status_text(status, &["MagicDNSSuffix"]).trim_matches('.');
    if let Some(svc) = &st.service {
        if !suffix.is_empty() {
            return Some(format!("https://{svc}.{suffix}"));
        }
    }
    if guest {
        return None;
    }
    let dns = status_text(status, &["Self", "DNSName"]).trim_end_matches('.');
    match (st.node_route, dns.is_empty(), st.web_port) {
        (true, false, Some(port)) => Some(format!("https://{dns}:{port}")),
        _ => None,
    }
}

#[cfg(unix)]
fn group_id(root: &Path, name: &str) -> Option<u32> {
    ["etc/group", "usr/lib/group"].iter().find_map(|f| {
        fs::read_to_string(root.join(f)).ok().and_then(|t| {
            t.lines().find_map(|line| {
                let mut it = line.split(':');
                (it.next() == Some(name))
                    .then(|| it.nth(1).and_then(|g| g.trim().parse().ok()))
                    .flatten()
            })
        })
    })
}

fn os_hostname(root: &Path) -> String {
    let mut name = fs::read_to_string(root.join("etc/hostname")).unwrap_or_default();
    if name.trim().is_empty() && root == Path::new("/") {
        name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    }
    name.lines().next().unwrap_or("").trim().to_string()
}

/// This host's tailnet view ([tailscale.status]): its own tailscaled, or -- a WSL guest --
/// its Windows host's tailscale through interop. `path` is a recorded status
/// (`--tailscale-status`), read as this host's source prints it. Why there is none is a note.
fn load_view(data: &Value, wsl: bool, path: Option<&Path>, notes: &mut Vec<String>) -> View {
    let settings = match tailnet::Settings::from_doc(data, wsl) {
        Ok(s) => s,
        Err(e) => {
            notes.push(format!("{e} -- no tailnet peers"));
            return View::default();
        }
    };
    let none = || View {
        source: settings.source,
        ..View::default()
    };
    let view = match path {
        Some(p) => match fs::read_to_string(p) {
            Ok(raw) => match serde_json::from_str(&raw) {
                Ok(status) => View::from_status(settings.source, status),
                Err(e) => {
                    notes.push(format!(
                        "tailscale status is not JSON ({e}) -- no tailnet peers"
                    ));
                    return none();
                }
            },
            Err(e) => {
                notes.push(format!("{}: {e} -- no tailnet peers", p.display()));
                return none();
            }
        },
        None => View::discover(&settings),
    };
    if let Some(reason) = &view.reason {
        notes.push(format!("{reason} -- no tailnet peers"));
    }
    view
}

/// Write `body` to dir/name through a same-directory rename, so Guacamole (which re-reads
/// user-mapping.xml when it changes) never reads half a file. `group` = Some(gid) makes
/// it root:<gid> 0640; None keeps it 0600, readable by nobody but root.
#[cfg(unix)]
fn write_atomic(
    dir: &Path,
    name: &str,
    body: &str,
    private: bool,
    group: Option<u32>,
) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = dir.join(format!(".{name}.{}", std::process::id()));
    let fin = dir.join(name);
    let res = (|| -> std::io::Result<()> {
        let _ = fs::remove_file(&tmp);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        let mode = match (private, group) {
            (false, _) => 0o644,
            (true, Some(gid)) => {
                std::os::unix::fs::chown(&tmp, None, Some(gid))?;
                0o640
            }
            (true, None) => 0o600,
        };
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        fs::rename(&tmp, &fin)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("{}: {e}", fin.display()))
}

/// user-mapping.xml (root:<file_group> 0640) and connections.json (0644) into `dir`.
#[cfg(unix)]
fn write_template(
    root: &Path,
    dir: &Path,
    st: &Settings,
    xml: &str,
    catalog: &Json,
    report: &mut Vec<String>,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if !dir.is_dir() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let gid = group_id(root, &st.file_group);
    if gid.is_none() {
        report.push(format!(
            "[render-guacamole] group {:?} is unknown -- {MAPPING_FILE} stays root-only 0600 and Guacamole cannot read it",
            st.file_group
        ));
    }
    write_atomic(dir, MAPPING_FILE, xml, true, gid)?;
    let mut cat = serde_json::to_string_pretty(catalog).map_err(|e| e.to_string())?;
    cat.push('\n');
    write_atomic(dir, CATALOG_FILE, &cat, false, None)
}

#[cfg(not(unix))]
fn write_template(
    _root: &Path,
    _dir: &Path,
    _st: &Settings,
    _xml: &str,
    _catalog: &Json,
    _report: &mut Vec<String>,
) -> Result<(), String> {
    Err("render-guacamole writes the GUACAMOLE_HOME template on Linux only".to_string())
}

#[derive(Debug, Default, Clone)]
pub struct Options {
    pub out: Option<PathBuf>,
    pub secrets: Option<PathBuf>,
    pub tailscale_status: Option<PathBuf>,
    pub dry_run: bool,
}

/// `mios-gen render-guacamole`: vendor + host tiers only (root code takes nothing from a
/// user tier). Fails open: a missing credential, peer list or group is a note, and
/// Guacamole still starts with whatever rendered.
pub fn run_render(root: &Path, opts: &Options) -> Result<String, String> {
    let data = mios_resolver::resolve_projection(root).map_err(|e| e.to_string())?;
    let st = settings(&data)?;
    let mut notes = Vec::new();
    let wsl =
        mios_service_core::remote_avail::HostFacts::probe(&root.join("sys"), &root.join("proc"))
            .wsl;
    let view = load_view(&data, wsl, opts.tailscale_status.as_deref(), &mut notes);
    let guest = view.source == Source::WindowsHost;
    let status = view.status;
    let hosts = hosts_seen(&st, status.as_ref(), guest, &os_hostname(root), &mut notes);
    let (planned, skipped) = if st.connections {
        let planned = plan(&st, &hosts, &mut notes);
        gate(&data, root, &st, planned, &mut notes)
    } else {
        notes.push("[guacamole].connections = false -- no connections rendered".to_string());
        (Vec::new(), Vec::new())
    };
    let secrets_path = opts.secrets.clone().unwrap_or_else(|| {
        root.join(st.etc_dir.trim_start_matches('/'))
            .join("secrets.env")
    });
    let secrets = read_secrets(&secrets_path, &mut notes);
    let (xml, mut catalog) = render(
        &st,
        &planned,
        &secrets,
        origin_seen(&st, status.as_ref(), guest).as_deref(),
        &mut notes,
    );
    // What was not rendered, and why: the selector shows these rows as unavailable.
    catalog["unavailable"] = Json::Array(
        skipped
            .iter()
            .map(|s| {
                json!({"id": s.id, "object": "guacamole.connection", "host": s.host,
                       "session": s.session, "label": s.label, "available": false,
                       "reason": s.reason})
            })
            .collect(),
    );
    let count = catalog["data"].as_array().map_or(0, Vec::len);
    let mut report: Vec<String> = notes
        .iter()
        .map(|n| format!("[render-guacamole] {n}"))
        .collect();
    if opts.dry_run {
        report.push(serde_json::to_string_pretty(&catalog).map_err(|e| e.to_string())?);
        return Ok(report.join("\n"));
    }
    let dir = opts
        .out
        .clone()
        .unwrap_or_else(|| root.join("run").join(&st.runtime_dir));
    write_template(root, &dir, &st, &xml, &catalog, &mut report)?;
    report.push(format!(
        "[render-guacamole] {count} connection(s) for {} host(s) into {} (login {})",
        hosts.len(),
        dir.display(),
        catalog["login"].as_str().unwrap_or("unset")
    ));
    Ok(report.join("\n"))
}

/// `mios-gen guacamole-url`: one connection's id and client path (and URL under `base`),
/// from the SSOT alone -- no secret, no tailnet state.
pub fn run_url(
    root: &Path,
    host: &str,
    session: &str,
    base: Option<&str>,
) -> Result<String, String> {
    let data = mios_resolver::resolve_projection(root).map_err(|e| e.to_string())?;
    let st = settings(&data)?;
    if !st.sessions.contains_key(session) {
        return Err(format!(
            "session {session:?} is not one of [guacamole.sessions]: {}",
            st.sessions.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let host = label(host);
    if host.is_empty() {
        return Err("--host must contain a letter or digit".to_string());
    }
    let id = connection_id(session, &host);
    let path = client_path(&st.url_path, &id, &st.data_source);
    let url = base.map(|b| format!("{}{path}", b.trim_end_matches('/')));
    Ok(json!({
        "id": id,
        "object": "guacamole.connection",
        "host": host,
        "session": session,
        "path": path,
        "url": url,
    })
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal SSOT shaped like the shipped [guacamole] block.
    const SSOT: &str = r#"
[identity]
username = "user"
admin_username = "admin"

[network]
loopback = "127.0.0.1"

[paths]
etc_dir = "/etc/mios"

[ports]
ssh = 8100
rdp = 8300
guacamole_web = 8220

[terminal.sessions]
node_host_glob = "*"

[terminal.remote_login]
session_command = ["/usr/bin/miosd", "sessions", "--root", "/"]

[tailscale.serve]
enabled = false
[tailscale.serve.routes.guacamole]
enabled = false
upstream = "guacamole_web"
[tailscale.services]
enabled = true
[tailscale.services.guacamole]
enabled = true
routes = ["guacamole"]

[guacamole]
connections = true
runtime_dir = "mios-guacamole"
file_group = "mios-guacamole"
data_source = "default"
url_path = "/guacamole"
serve_route = "guacamole"
login_user_source = "identity.username"
login_password_keys = ["MIOS_GUACAMOLE_PASSWORD", "MIOS_OPERATOR_PASSWORD"]
self_name = ""
self_kind = "blade"
discover = true
guest_suffix = "-dev"
hosts = []

[guacamole.offer]
blade = ["mios", "gnome", "tmux-os"]
windows = ["windows", "windows-admin"]
guest = ["mios", "gnome", "tmux-os"]

[guacamole.sessions.mios]
label = "MiOS (Hyprland)"
protocol = "vnc"
port_key = "vnc"
username_source = "identity.username"
password_key = "MIOS_GUACAMOLE_VNC_PASSWORD"

[guacamole.sessions.gnome]
label = "GNOME"
protocol = "rdp"
port_key = "rdp"
username_source = "identity.username"
username_key = "MIOS_GUACAMOLE_RDP_USER"
password_key = "MIOS_GUACAMOLE_RDP_PASSWORD"
parameters = { security = "any", ignore-cert = "true" }

[guacamole.sessions.tmux-os]
label = "tmux-os"
protocol = "ssh"
port_key = "ssh"
username_source = "identity.username"
private_key_key = "MIOS_GUACAMOLE_SSH_KEY"
passphrase_key = "MIOS_GUACAMOLE_SSH_PASSPHRASE"
command_source = "terminal.remote_login.session_command"

[guacamole.sessions.windows]
label = "Windows (console user)"
protocol = "rdp"
port_key = "windows_rdp"
username_source = "identity.username"
domain = "{host}"
password_key = "MIOS_GUACAMOLE_WINDOWS_PASSWORD"

[guacamole.sessions.windows-admin]
label = "Windows (admin)"
protocol = "rdp"
port_key = "windows_rdp"
username_source = "identity.admin_username"
domain = "."
password_key = "MIOS_GUACAMOLE_WINDOWS_ADMIN_PASSWORD"
warning = "disconnects the console session"
"#;

    const PEM: &str =
        "-----BEGIN OPENSSH PRIVATE KEY-----\nstub-not-a-key\n-----END OPENSSH PRIVATE KEY-----\n";
    /// Stub values only: the renderer must carry them into user-mapping.xml and
    /// nowhere else (not the catalog, not a note).
    const STUB_LOGIN: &str = "stub-login-<&\"'>";
    const STUB_RDP: &str = "stub-rdp-pass";
    const STUB_VNC: &str = "stub-vnc-pass";
    const STUB_WIN: &str = "stub-win-pass";

    fn status(peers: &[(&str, &str, &str)]) -> Json {
        let mut map = serde_json::Map::new();
        for (i, (host, os, ip)) in peers.iter().enumerate() {
            map.insert(
                format!("nodekey:{i}"),
                json!({"HostName": host, "OS": os, "TailscaleIPs": [ip, "fd7a::1"], "DNSName": format!("{host}.tail0000.ts.net."), "Tags": ["tag:mios-blade"]}),
            );
        }
        // An exit node a VPN provider hosts, and a node shared in from another tailnet.
        map.insert(
            "nodekey:mullvad".into(),
            json!({"HostName": "us-nyc-wg-301", "OS": "linux", "TailscaleIPs": ["100.64.0.122"], "Location": {"City": "New York"}}),
        );
        map.insert(
            "nodekey:shared".into(),
            json!({"HostName": "friend-box", "OS": "linux", "TailscaleIPs": ["100.64.0.121"], "ShareeNode": true}),
        );
        json!({
            "MagicDNSSuffix": "tail0000.ts.net",
            "Self": {"HostName": "B550", "DNSName": "b550.tail0000.ts.net.", "OS": "linux"},
            "Peer": map,
        })
    }

    fn st() -> Settings {
        settings(&toml::from_str::<Value>(SSOT).unwrap()).unwrap()
    }

    fn secrets_all() -> BTreeMap<String, String> {
        [
            ("MIOS_GUACAMOLE_PASSWORD", STUB_LOGIN.to_string()),
            ("MIOS_GUACAMOLE_RDP_PASSWORD", STUB_RDP.to_string()),
            ("MIOS_GUACAMOLE_VNC_PASSWORD", STUB_VNC.to_string()),
            ("MIOS_GUACAMOLE_WINDOWS_PASSWORD", STUB_WIN.to_string()),
            ("MIOS_GUACAMOLE_SSH_KEY", b64_encode(PEM.as_bytes())),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    fn rendered(
        st: &Settings,
        status: &Json,
        secrets: &BTreeMap<String, String>,
    ) -> (String, Json, Vec<String>) {
        let mut notes = Vec::new();
        let hosts = hosts(st, Some(status), "", &mut notes);
        let planned = plan(st, &hosts, &mut notes);
        let (xml, cat) = render(
            st,
            &planned,
            secrets,
            origin(st, Some(status)).as_deref(),
            &mut notes,
        );
        (xml, cat, notes)
    }

    fn ids(cat: &Json) -> Vec<String> {
        cat["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn client_identifiers_are_fixed_vectors() {
        // base64("gnome@b550\0c\0default") and base64("tmux-os@x570-dev\0c\0default"):
        // a change here breaks every link the session selector already handed out.
        assert_eq!(
            client_identifier("gnome@b550", "default"),
            "Z25vbWVAYjU1MABjAGRlZmF1bHQ%3D"
        );
        assert_eq!(
            client_path("/guacamole/", "tmux-os@x570-dev", "default"),
            "/guacamole/#/client/dG11eC1vc0B4NTcwLWRldgBjAGRlZmF1bHQ%3D"
        );
        // Every base64 byte that is not URL-safe is percent-encoded.
        let cid = client_identifier("?>?@a", "default");
        assert!(!cid.contains(['+', '/', '=']), "{cid}");
        assert_eq!(
            b64_decode(
                &cid.replace("%2B", "+")
                    .replace("%2F", "/")
                    .replace("%3D", "=")
            )
            .unwrap(),
            b"?>?@a\0c\0default"
        );
    }

    #[test]
    fn base64_round_trips() {
        for s in ["", "a", "ab", "abc", "abcd", PEM] {
            assert_eq!(b64_decode(&b64_encode(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert_eq!(b64_encode(b"user"), "dXNlcg==");
        assert!(b64_decode("not base64!").is_none());
    }

    #[test]
    fn labels_and_globs() {
        assert_eq!(label("MiOS_DEV.local"), "mios-dev-local");
        assert_eq!(label("--X570--"), "x570");
        assert!(glob_match("*", "b550"));
        assert!(glob_match("mios-*", "mios-1"));
        assert!(!glob_match("mios-*", "b550"));
        assert!(glob_match("b5?0", "b550"));
    }

    #[test]
    fn every_mesh_host_gets_its_sessions_with_server_side_credentials() {
        let st = st();
        let s = status(&[
            ("PS5", "linux", "100.64.0.102"),
            ("X570", "windows", "100.64.0.103"),
            ("phone", "iOS", "100.64.0.105"),
        ]);
        let (xml, cat, notes) = rendered(&st, &s, &secrets_all());
        // Self over loopback, the Blade peer, the Windows host's MiOS-DEV guest; mios is
        // skipped (no [ports].vnc here) and so are the Windows sessions (no windows_rdp).
        assert_eq!(
            ids(&cat),
            [
                "gnome@b550",
                "gnome@ps5",
                "gnome@x570-dev",
                "tmux-os@b550",
                "tmux-os@ps5",
                "tmux-os@x570-dev"
            ]
        );
        assert!(
            notes.iter().any(|n| n.contains("[ports].vnc is not set")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("[ports].windows_rdp is not set")),
            "{notes:?}"
        );
        assert!(!xml.contains("us-nyc") && !xml.contains("friend-box") && !xml.contains("phone"));
        // guacd holds the logins; the browser-facing catalog and the notes hold none.
        assert!(xml.contains(&format!(
            "password=\"{}\" encoding=\"sha256\"",
            sha256_hex(STUB_LOGIN)
        )));
        assert!(!xml.contains("stub-login"), "the login is stored hashed");
        assert!(xml.contains(&format!("<param name=\"password\">{STUB_RDP}</param>")));
        assert!(xml.contains("<param name=\"private-key\">-----BEGIN OPENSSH PRIVATE KEY-----"));
        assert!(xml.contains("<param name=\"command\">/usr/bin/miosd sessions --root /</param>"));
        assert!(xml.contains("<param name=\"hostname\">127.0.0.1</param>"));
        assert!(
            xml.contains("<param name=\"hostname\">100.64.0.103</param>"),
            "the guest rides its Windows host's address"
        );
        assert!(xml.contains("<param name=\"ignore-cert\">true</param>"));
        let public = format!("{cat}{}", notes.join("\n"));
        for stub in [
            STUB_LOGIN,
            STUB_RDP,
            STUB_VNC,
            STUB_WIN,
            "stub-not-a-key",
            "BEGIN OPENSSH",
        ] {
            assert!(
                !public.contains(stub),
                "{stub} leaked into the catalog or a note"
            );
        }
        let first = &cat["data"][0];
        assert_eq!(first["credentials"], "server");
        assert_eq!(
            first["path"],
            "/guacamole/#/client/Z25vbWVAYjU1MABjAGRlZmF1bHQ%3D"
        );
        assert_eq!(
            first["url"],
            "https://guacamole.tail0000.ts.net/guacamole/#/client/Z25vbWVAYjU1MABjAGRlZmF1bHQ%3D"
        );
        assert_eq!(cat["object"], "list");
        assert_eq!(cat["login"], "configured");
    }

    #[test]
    fn a_session_whose_port_key_resolves_renders_on_every_kind_that_offers_it() {
        let ssot = SSOT.replace(
            "guacamole_web = 8220",
            "guacamole_web = 8220\nvnc = 8350\nwindows_rdp = 3389",
        );
        let st = settings(&toml::from_str::<Value>(&ssot).unwrap()).unwrap();
        let s = status(&[("X570", "windows", "100.64.0.103")]);
        let (xml, cat, _) = rendered(&st, &s, &secrets_all());
        let ids = ids(&cat);
        for want in [
            "mios@b550",
            "mios@x570-dev",
            "windows@x570",
            "windows-admin@x570",
        ] {
            assert!(
                ids.contains(&want.to_string()),
                "{want} missing from {ids:?}"
            );
        }
        assert!(xml.contains("<param name=\"domain\">x570</param>"));
        assert!(xml.contains("<param name=\"domain\">.</param>"));
        assert!(xml.contains("<param name=\"username\">admin</param>"));
        let admin = cat["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == "windows-admin@x570")
            .unwrap();
        assert_eq!(admin["warning"], "disconnects the console session");
        assert_eq!(admin["credentials"], "prompt", "its password key is unset");
    }

    #[test]
    fn software_capture_fallback_applies_only_to_the_local_private_vnc_connection() {
        let ssot =
            SSOT.replace(
                "guacamole_web = 8220",
                "guacamole_web = 8220\nvnc = 8350\nvnc_shared = 8360",
            )
            .replace(
                r#"blade = ["mios", "gnome", "tmux-os"]"#,
                r#"blade = ["mios", "gnome", "tmux-os", "shared"]"#,
            ) + r#"
[guacamole.sessions.shared]
protocol = "vnc"
port_key = "vnc_shared"

[remote.vnc]
mode = "own"
capture_dmabuf = false
"#;
        let peers = status(&[("PS5", "linux", "100.64.0.102")]);
        let mut secrets = secrets_all();
        secrets.remove("MIOS_GUACAMOLE_VNC_PASSWORD");
        for (source, expected) in [
            (ssot.clone(), true),
            (
                ssot.replace("capture_dmabuf = false", "capture_dmabuf = true"),
                false,
            ),
            (ssot.replace(r#"mode = "own""#, r#"mode = "mirror""#), false),
        ] {
            let st = settings(&toml::from_str::<Value>(&source).unwrap()).unwrap();
            let (xml, cat, _) = rendered(&st, &peers, &secrets);
            let own = connection(&xml, "mios@b550");
            assert!(own.contains("<param name=\"hostname\">127.0.0.1</param>"));
            assert!(own.contains("<param name=\"port\">8350</param>"));
            assert!(!own.contains("<param name=\"password\">"));
            assert!(!own.contains("<param name=\"ignore-cert\">"));
            for (parameter, value) in [("encodings", "raw"), ("disable-display-resize", "true")] {
                let tag = format!("<param name=\"{parameter}\">{value}</param>");
                assert_eq!(own.contains(&tag), expected, "{own}");
                for id in ["mios@ps5", "gnome@b550", "tmux-os@b550", "shared@b550"] {
                    assert!(
                        !connection(&xml, id).contains(&tag),
                        "{id} inherited {parameter}"
                    );
                }
            }
            // The host's own parameter wins over the fallback.
            let sized = ssot.clone()
                + "[guacamole.sessions.mios.parameters]\ndisable-display-resize = false\n";
            let st = settings(&toml::from_str::<Value>(&sized).unwrap()).unwrap();
            let (xml, _, _) = rendered(&st, &peers, &secrets);
            let own = connection(&xml, "mios@b550");
            assert!(own.contains("<param name=\"disable-display-resize\">false</param>"));
            assert!(own.contains("<param name=\"encodings\">raw</param>"));
            let public = cat["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["id"] == "mios@b550")
                .unwrap();
            assert_eq!(public["credentials"], "prompt");
        }
    }

    #[test]
    fn local_vnc_hostname_names_every_local_vnc_connection_and_nothing_else() {
        let ssot =
            SSOT.replace(
                "guacamole_web = 8220",
                "guacamole_web = 8220\nvnc = 8350\nvnc_shared = 8360",
            )
            .replace(
                r#"blade = ["mios", "gnome", "tmux-os"]"#,
                r#"blade = ["mios", "gnome", "tmux-os", "shared"]"#,
            ) + r#"
[guacamole.sessions.shared]
protocol = "vnc"
port_key = "vnc_shared"
"#;
        let peers = status(&[("PS5", "linux", "100.64.0.102")]);
        let secrets = secrets_all();
        let host = |xml: &str, id: &str| {
            let c = connection(xml, id);
            let start = c.find("<param name=\"hostname\">").expect("hostname") + 23;
            c[start..start + c[start..].find('<').unwrap()].to_string()
        };
        // Unset: loopback, as before.
        let st = settings(&toml::from_str::<Value>(&ssot).unwrap()).unwrap();
        let (xml, _, _) = rendered(&st, &peers, &secrets);
        assert_eq!(host(&xml, "mios@b550"), "127.0.0.1");
        assert_eq!(host(&xml, "shared@b550"), "127.0.0.1");
        // Set: both local VNC listeners use the name; other protocols and peers do not.
        let named = ssot.replace(
            "[guacamole]\n",
            "[guacamole]\nlocal_vnc_hostname = \"mios-4ae60\"\n",
        );
        assert_ne!(named, ssot, "fixture has a [guacamole] table");
        let st = settings(&toml::from_str::<Value>(&named).unwrap()).unwrap();
        let (xml, _, _) = rendered(&st, &peers, &secrets);
        assert_eq!(host(&xml, "mios@b550"), "mios-4ae60");
        assert_eq!(host(&xml, "shared@b550"), "mios-4ae60");
        assert_eq!(host(&xml, "gnome@b550"), "127.0.0.1");
        assert_eq!(host(&xml, "mios@ps5"), "100.64.0.102");
    }

    #[test]
    fn unset_credentials_fail_open_with_named_keys() {
        let st = st();
        let s = status(&[("PS5", "linux", "100.64.0.102")]);
        let (xml, cat, notes) = rendered(&st, &s, &BTreeMap::new());
        assert!(
            !xml.contains("<authorize"),
            "no file login without a password"
        );
        assert!(xml.contains("<user-mapping>") && xml.ends_with("</user-mapping>\n"));
        assert_eq!(cat["login"], "unset");
        assert!(
            notes.iter().any(|n| n.contains("MIOS_GUACAMOLE_PASSWORD")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("tmux-os@ps5") && n.contains("MIOS_GUACAMOLE_SSH_KEY")),
            "{notes:?}"
        );

        // A login but no session credentials: RDP renders and asks, SSH is skipped.
        let only_login: BTreeMap<_, _> =
            [("MIOS_OPERATOR_PASSWORD".to_string(), "stub".to_string())].into();
        let (xml, cat, notes) = rendered(&st, &s, &only_login);
        assert_eq!(ids(&cat), ["gnome@b550", "gnome@ps5"]);
        assert!(cat["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["credentials"] == "prompt"));
        assert!(!xml.contains("name=\"password\""));
        assert!(
            notes
                .iter()
                .any(|n| n.contains("gnome@ps5: MIOS_GUACAMOLE_RDP_PASSWORD unset")),
            "{notes:?}"
        );
    }

    /// The `<connection>` block of connection `id` in user-mapping.xml.
    fn connection<'a>(xml: &'a str, id: &str) -> &'a str {
        let start = xml
            .find(&format!("<connection name=\"{id}\">"))
            .unwrap_or_else(|| panic!("{id} not rendered: {xml}"));
        let len = xml[start..].find("</connection>").unwrap();
        &xml[start..start + len]
    }

    #[test]
    fn transport_credentials_read_the_servers_own_key_names_once() {
        let remote = "\n[remote.gnome]\nusername_key = \"MIOS_RDP_GNOME_USER\"\npassword_key = \"MIOS_RDP_GNOME_PASSWORD\"\n\
                      [remote.sessions.gnome]\ntransports = [\"other\", \"grd-remote-login\"]\n\
                      [remote.transports.other]\nport = \"ssh\"\nsecrets = []\n\
                      [remote.transports.grd-remote-login]\nport = \"rdp\"\n\
                      secrets = [\"remote.gnome.username_key\", \"remote.gnome.password_key\"]\n";
        let ssot = format!(
            "{}{remote}",
            SSOT.replace(
                "username_key = \"MIOS_GUACAMOLE_RDP_USER\"\npassword_key = \"MIOS_GUACAMOLE_RDP_PASSWORD\"",
                "transport_credentials = true",
            )
        );
        let st = settings(&toml::from_str::<Value>(&ssot).unwrap()).unwrap();
        let g = &st.sessions["gnome"];
        // The transport on the session's own port_key ([ports].rdp here), not the first listed.
        assert_eq!(
            (g.username_key.as_str(), g.password_key.as_str()),
            ("MIOS_RDP_GNOME_USER", "MIOS_RDP_GNOME_PASSWORD")
        );
        // A second copy beside it, no transport on the port, or a transport without both keys: refused.
        let both = ssot.replace(
            "transport_credentials = true",
            "transport_credentials = true\npassword_key = \"MIOS_X\"",
        );
        assert!(settings(&toml::from_str::<Value>(&both).unwrap())
            .unwrap_err()
            .contains("not both"));
        let off_port = ssot.replace("port = \"rdp\"\n", "port = \"vnc\"\n");
        assert!(settings(&toml::from_str::<Value>(&off_port).unwrap())
            .unwrap_err()
            .contains("served on [ports].rdp"));
        let one_key = ssot.replace(", \"remote.gnome.password_key\"]", "]");
        assert!(settings(&toml::from_str::<Value>(&one_key).unwrap())
            .unwrap_err()
            .contains("two secrets.env keys"));
        let not_bool = ssot.replace(
            "transport_credentials = true",
            "transport_credentials = \"yes\"",
        );
        assert!(settings(&toml::from_str::<Value>(&not_bool).unwrap())
            .unwrap_err()
            .contains("must be a boolean"));
    }

    #[test]
    fn a_host_scoped_sign_in_reaches_only_this_hosts_own_connection() {
        // GNOME remote login's handshake credentials are generated per host (mios-rdp gnome): this
        // host's guacd dials its own GNOME Remote Desktop with them, a peer's connection asks.
        let ssot = SSOT
            .replace(
                "username_key = \"MIOS_GUACAMOLE_RDP_USER\"\npassword_key = \"MIOS_GUACAMOLE_RDP_PASSWORD\"",
                "username_key = \"MIOS_RDP_GNOME_USER\"\npassword_key = \"MIOS_RDP_GNOME_PASSWORD\"\ncredentials_scope = \"host\"",
            );
        let st = settings(&toml::from_str::<Value>(&ssot).unwrap()).unwrap();
        assert!(st.sessions["gnome"].host_credentials && !st.sessions["tmux-os"].host_credentials);
        let mut secrets = secrets_all();
        secrets.insert("MIOS_RDP_GNOME_USER".into(), "stub-gnome-user".into());
        secrets.insert("MIOS_RDP_GNOME_PASSWORD".into(), "stub-gnome-pass".into());
        let s = status(&[("PS5", "linux", "100.64.0.102")]);
        let (xml, cat, notes) = rendered(&st, &s, &secrets);
        let own = connection(&xml, "gnome@b550");
        assert!(
            own.contains("<param name=\"hostname\">127.0.0.1</param>"),
            "{own}"
        );
        assert!(
            own.contains("<param name=\"username\">stub-gnome-user</param>"),
            "{own}"
        );
        assert!(
            own.contains("<param name=\"password\">stub-gnome-pass</param>"),
            "{own}"
        );
        let peer = connection(&xml, "gnome@ps5");
        assert!(
            !peer.contains("stub-gnome"),
            "a peer never gets this host's sign-in: {peer}"
        );
        assert!(
            peer.contains("<param name=\"username\">user</param>"),
            "username_source still names the account: {peer}"
        );
        assert!(!peer.contains("name=\"password\""), "{peer}");
        let cred = |id: &str| {
            cat["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"] == id)
                .unwrap()["credentials"]
                .clone()
        };
        assert_eq!(
            (cred("gnome@b550"), cred("gnome@ps5")),
            (json!("server"), json!("prompt"))
        );
        assert!(
            notes.iter().any(|n| n == "gnome@ps5: MIOS_RDP_GNOME_PASSWORD is ps5's own sign-in (host-scoped) -- Guacamole asks for it"),
            "{notes:?}"
        );
        // Mesh-scoped sessions are untouched: the SSH key still reaches every host.
        assert!(connection(&xml, "tmux-os@ps5").contains("<param name=\"private-key\">"));
        let public = format!("{cat}{}", notes.join("\n"));
        assert!(!public.contains("stub-gnome"), "{public}");
        // An unknown scope is refused rather than guessed.
        let bad = ssot.replace(
            "credentials_scope = \"host\"",
            "credentials_scope = \"peer\"",
        );
        assert!(settings(&toml::from_str::<Value>(&bad).unwrap())
            .unwrap_err()
            .contains("credentials_scope"));
    }

    #[test]
    fn values_are_escaped_into_the_xml() {
        let st = st();
        let mut secrets = secrets_all();
        secrets.insert("MIOS_GUACAMOLE_RDP_PASSWORD".into(), "a<b&c\"d'e>".into());
        let (xml, _, _) = rendered(&st, &status(&[]), &secrets);
        assert!(
            xml.contains("<param name=\"password\">a&lt;b&amp;c&quot;d&apos;e&gt;</param>"),
            "{xml}"
        );
    }

    #[test]
    fn rendered_xml_parses_and_round_trips_escaped_values() {
        use quick_xml::{events::Event, Reader, XmlVersion};

        /// The outermost elements, the users who may sign in, and each parameter with its value.
        type Parsed = (Vec<String>, Vec<Option<String>>, Vec<(String, String)>);
        fn parse(xml: &str) -> Result<Parsed, quick_xml::Error> {
            let mut reader = Reader::from_str(xml);
            reader.config_mut().check_comments = true;
            let (mut open, mut parsed) = (Vec::<String>::new(), Parsed::default());
            loop {
                let event = reader.read_event()?;
                match &event {
                    Event::Start(tag) | Event::Empty(tag) => {
                        let attribute = |name: &str| -> Result<Option<String>, quick_xml::Error> {
                            for own in tag.attributes() {
                                let own = own?;
                                if own.key.as_ref() == name.as_bytes() {
                                    return Ok(Some(
                                        own.normalized_value(XmlVersion::Implicit1_0)?.into_owned(),
                                    ));
                                }
                            }
                            Ok(None)
                        };
                        match tag.name().as_ref() {
                            b"authorize" => parsed.1.push(attribute("username")?),
                            b"param" => parsed
                                .2
                                .push((attribute("name")?.unwrap_or_default(), String::new())),
                            _ => {}
                        }
                        if matches!(event, Event::Start(_)) {
                            open.push(String::from_utf8_lossy(tag.name().as_ref()).into_owned());
                            if open.len() == 1 {
                                parsed.0.push(open[0].clone());
                            }
                        }
                    }
                    Event::End(_) => drop(open.pop()),
                    Event::Text(text) if open.last().is_some_and(|tag| tag == "param") => {
                        parsed.2.last_mut().unwrap().1 += &text.decode()?;
                    }
                    Event::GeneralRef(part) if open.last().is_some_and(|tag| tag == "param") => {
                        let whole = format!("&{};", part.decode()?);
                        parsed.2.last_mut().unwrap().1 += &quick_xml::escape::unescape(&whole)?;
                    }
                    Event::Eof => return Ok(parsed),
                    _ => {}
                }
            }
        }

        let mut st = st();
        st.login_user = "operator<&\"'>".into();
        let password = "a<b&c\"d'e>";
        let mut secrets = secrets_all();
        secrets.insert("MIOS_GUACAMOLE_RDP_PASSWORD".into(), password.into());
        let (xml, _, _) = rendered(&st, &status(&[]), &secrets);
        let (roots, users, parameters) = parse(&xml).unwrap();
        assert_eq!(roots, ["user-mapping"]);
        assert_eq!(users, [Some(st.login_user.clone())]);
        assert!(parameters.contains(&("password".into(), password.into())));

        // The former generated comment is rejected even with correctly escaped
        // credentials: XML forbids an internal double hyphen in a comment.
        let former = xml.replacen("; do not edit;", " -- do not edit;", 1);
        assert_ne!(former, xml);
        assert!(parse(&former).is_err());

        let (without_login, _, _) = rendered(&st, &status(&[]), &BTreeMap::new());
        assert_eq!(parse(&without_login).unwrap().1, []);
    }

    #[test]
    fn only_tagged_mios_hosts_are_discovered_and_offline_ones_on_request() {
        // Kabu (Dec 12): one unified set across the mesh, not every node of the tailnet: cloud and agent
        // nodes carry no MiOS host tag, and an offline host is left out when skip_offline is on.
        let mut status = status(&[]);
        let peers = status["Peer"].as_object_mut().unwrap();
        peers.insert("k1".into(), json!({"HostName": "mios-x570", "OS": "windows", "TailscaleIPs": ["100.64.0.2"], "Tags": ["tag:mios-dev"], "Online": true}));
        peers.insert("k2".into(), json!({"HostName": "codex-environment-1", "OS": "linux", "TailscaleIPs": ["100.64.0.3"], "Tags": ["tag:mios"], "Online": true}));
        peers.insert("k3".into(), json!({"HostName": "claude-cloud", "OS": "linux", "TailscaleIPs": ["100.64.0.4"], "Online": true}));
        peers.insert("k4".into(), json!({"HostName": "mios-x870e", "OS": "linux", "TailscaleIPs": ["100.64.0.5"], "Tags": ["tag:mios-blade"], "Online": false}));
        let mut st = st();
        st.peer_tags = vec![
            "tag:mios-blade".into(),
            "tag:mios-full".into(),
            "tag:mios-dev".into(),
        ];
        let names = |st: &Settings| {
            let mut notes = Vec::new();
            let got: Vec<String> = hosts(st, Some(&status), "b550", &mut notes)
                .into_iter()
                .map(|h| h.name)
                .collect();
            (got, notes)
        };
        let (got, notes) = names(&st);
        assert!(
            got.contains(&"mios-x570".to_string()) && got.contains(&"mios-x570-dev".to_string()),
            "{got:?}"
        );
        assert!(
            got.contains(&"mios-x870e".to_string()),
            "offline kept while skip_offline is off: {got:?}"
        );
        assert!(
            !got.iter()
                .any(|n| n.starts_with("codex") || n.starts_with("claude")),
            "{got:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("codex-environment-1: no MiOS host tag")),
            "{notes:?}"
        );
        st.skip_offline = true;
        let (got, notes) = names(&st);
        assert!(!got.contains(&"mios-x870e".to_string()), "{got:?}");
        assert!(
            notes.iter().any(|n| n.contains("mios-x870e: offline")),
            "{notes:?}"
        );
        st.peer_tags.clear();
        st.skip_offline = false;
        let (got, _) = names(&st);
        assert!(
            got.contains(&"codex-environment-1".to_string()),
            "no tag list = no tag filter: {got:?}"
        );
    }

    #[test]
    fn ids_and_urls_are_stable_across_renders_and_peer_order() {
        let st = st();
        let a = status(&[
            ("PS5", "linux", "100.64.0.102"),
            ("X570", "windows", "100.64.0.103"),
        ]);
        let b = status(&[
            ("X570", "windows", "100.64.0.103"),
            ("PS5", "linux", "100.64.0.102"),
        ]);
        let (xa, ca, _) = rendered(&st, &a, &secrets_all());
        let (xb, cb, _) = rendered(&st, &b, &secrets_all());
        assert_eq!(xa, xb);
        assert_eq!(ca, cb);
        // A peer coming or going never renames anyone else's connection.
        let (_, cc, _) = rendered(
            &st,
            &status(&[("PS5", "linux", "100.64.0.102")]),
            &secrets_all(),
        );
        for e in cc["data"].as_array().unwrap() {
            assert!(ca["data"].as_array().unwrap().contains(e), "{e} changed");
        }
    }

    #[test]
    fn host_tier_hosts_and_self_name_override_discovery() {
        let ssot = SSOT
            .replace("self_name = \"\"", "self_name = \"x570-dev\"\nself_kind = \"guest\"")
            .replace("self_kind = \"blade\"\n", "")
            .replace(
                "hosts = []",
                "hosts = [{ name = \"B550\", address = \"b550.tail0000.ts.net\", kind = \"blade\", sessions = [\"gnome\"] }]",
            );
        let st = settings(&toml::from_str::<Value>(&ssot).unwrap()).unwrap();
        let mut notes = Vec::new();
        // MiOS-DEV has no tailscale CLI: no status at all.
        let hosts = hosts(&st, None, "mios-dev", &mut notes);
        let names: Vec<_> = hosts
            .iter()
            .map(|h| (h.name.as_str(), h.address.as_str(), h.kind.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("b550", "b550.tail0000.ts.net", "blade"),
                ("x570-dev", "127.0.0.1", "guest")
            ]
        );
        assert_eq!(hosts[0].sessions, ["gnome"]);
        assert_eq!(origin(&st, None), None, "no tailnet name, no absolute URL");
    }

    #[test]
    fn a_credential_in_the_ssot_is_refused() {
        let bad = SSOT.replace(
            "parameters = { security = \"any\", ignore-cert = \"true\" }",
            "parameters = { security = \"any\", password = \"hunter2\" }",
        );
        let err = settings(&toml::from_str::<Value>(&bad).unwrap()).unwrap_err();
        assert!(
            err.contains("secrets.env key") && !err.contains("hunter2"),
            "{err}"
        );
        let bad = SSOT.replace("protocol = \"vnc\"", "protocol = \"telnet\"");
        assert!(settings(&toml::from_str::<Value>(&bad).unwrap()).is_err());
    }

    #[test]
    fn sessions_take_the_shared_defaults_and_override_them() {
        let ssot = SSOT
            .replace(
                "[guacamole.offer]",
                "[guacamole.defaults]\nusername_source = \"identity.admin_username\"\n[guacamole.defaults.parameters.rdp]\nsecurity = \"nla\"\nresize-method = \"display-update\"\n\n[guacamole.offer]",
            )
            .replace(
                "username_source = \"identity.username\"\nusername_key = \"MIOS_GUACAMOLE_RDP_USER\"",
                "username_key = \"MIOS_GUACAMOLE_RDP_USER\"",
            );
        let st = settings(&toml::from_str::<Value>(&ssot).unwrap()).unwrap();
        let gnome = &st.sessions["gnome"];
        assert_eq!(
            gnome.username, "admin",
            "the default's account where the session names none"
        );
        assert_eq!(
            st.sessions["mios"].username, "user",
            "a session's own source wins"
        );
        // rdp parameters: the defaults, then the session's own per parameter.
        assert_eq!(gnome.parameters["security"], "any");
        assert_eq!(gnome.parameters["resize-method"], "display-update");
        assert_eq!(gnome.parameters["ignore-cert"], "true");
        assert_eq!(st.sessions["windows"].parameters["security"], "nla");
        // Defaults are per protocol: VNC and SSH sessions take no rdp parameter.
        assert!(st.sessions["mios"].parameters.is_empty());
        assert!(!st.sessions["tmux-os"].parameters.contains_key("security"));
        // A credential is never an SSOT value, in the defaults either.
        let bad = ssot.replace("security = \"nla\"", "password = \"hunter2\"");
        let err = settings(&toml::from_str::<Value>(&bad).unwrap()).unwrap_err();
        assert!(
            err.contains("[guacamole.defaults.parameters.rdp].password"),
            "{err}"
        );
    }

    /// The shipped sessions declare their shared values once ([guacamole.defaults]).
    #[test]
    fn the_shipped_sessions_inherit_one_copy_of_their_shared_values() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let data = mios_resolver::resolve_vendor_projection(&root).unwrap();
        let st = settings(&data).unwrap();
        let user = text(get(&data, "identity.username"));
        for (session, account, security) in [
            ("gnome", user.clone(), "any"),
            ("windows", user.clone(), "nla"),
            (
                "windows-admin",
                text(get(&data, "identity.admin_username")),
                "nla",
            ),
        ] {
            let s = &st.sessions[session];
            assert_eq!(s.username, account, "{session}");
            assert_eq!(s.parameters["security"], security, "{session}");
            assert_eq!(s.parameters["ignore-cert"], "true", "{session}");
            assert_eq!(s.parameters["resize-method"], "display-update", "{session}");
        }
        for (key, t) in get(&data, "guacamole.sessions")
            .and_then(Value::as_table)
            .unwrap()
        {
            assert!(
                t.get("username_source").is_none() || key == "windows-admin",
                "[guacamole.sessions.{key}] repeats the default username_source"
            );
        }
    }

    #[cfg(unix)]
    fn root_with(ssot: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        fs::create_dir_all(d.path().join("usr/share/mios")).unwrap();
        fs::create_dir_all(d.path().join("etc/mios")).unwrap();
        fs::write(d.path().join("usr/share/mios/mios.toml"), ssot).unwrap();
        fs::write(d.path().join("etc/hostname"), "B550\n").unwrap();
        let gid = rustix::process::getgid().as_raw();
        fs::write(
            d.path().join("etc/group"),
            format!("wheel:x:10:\nmios-guacamole:x:{gid}:\n"),
        )
        .unwrap();
        let secrets = d.path().join("etc/mios/secrets.env");
        let mut body = String::from("# stub credentials\n");
        for (k, v) in secrets_all() {
            body.push_str(&format!("{k}={v}\n"));
        }
        fs::write(&secrets, body).unwrap();
        fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(
            d.path().join("status.json"),
            status(&[("PS5", "linux", "100.64.0.102")]).to_string(),
        )
        .unwrap();
        d
    }

    #[cfg(unix)]
    #[test]
    fn the_render_writes_a_private_mapping_and_a_public_catalog() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let d = root_with(SSOT);
        let opts = Options {
            tailscale_status: Some(d.path().join("status.json")),
            ..Default::default()
        };
        let report = run_render(d.path(), &opts).unwrap();
        let dir = d.path().join("run/mios-guacamole");
        let mapping = fs::metadata(dir.join(MAPPING_FILE)).unwrap();
        assert_eq!(mapping.mode() & 0o777, 0o640);
        assert_eq!(mapping.gid(), rustix::process::getgid().as_raw());
        assert_eq!(
            fs::metadata(dir.join(CATALOG_FILE)).unwrap().mode() & 0o777,
            0o644
        );
        let xml = fs::read_to_string(dir.join(MAPPING_FILE)).unwrap();
        assert!(xml.contains(STUB_RDP));
        let cat = fs::read_to_string(dir.join(CATALOG_FILE)).unwrap();
        for stub in [STUB_RDP, STUB_VNC, "stub-login", "stub-not-a-key"] {
            assert!(
                !cat.contains(stub) && !report.contains(stub),
                "{stub} leaked"
            );
        }
        assert!(report.contains("4 connection(s) for 2 host(s)"), "{report}");
        // Re-rendering is byte-identical; a dry run writes nothing.
        run_render(d.path(), &opts).unwrap();
        assert_eq!(fs::read_to_string(dir.join(MAPPING_FILE)).unwrap(), xml);
        let other = d.path().join("dry");
        let dry = run_render(
            d.path(),
            &Options {
                out: Some(other.clone()),
                dry_run: true,
                ..opts.clone()
            },
        )
        .unwrap();
        assert!(!other.exists() && dry.contains("\"object\": \"list\""));
        // A secrets.env anyone can read is refused, and every credential reads as unset.
        let secrets = d.path().join("etc/mios/secrets.env");
        fs::set_permissions(&secrets, fs::Permissions::from_mode(0o644)).unwrap();
        let report = run_render(d.path(), &opts).unwrap();
        assert!(report.contains("mode 0644, want 0600"), "{report}");
        assert!(!fs::read_to_string(dir.join(MAPPING_FILE))
            .unwrap()
            .contains(STUB_RDP));
    }

    #[cfg(unix)]
    #[test]
    fn an_unknown_group_keeps_the_mapping_root_only() {
        use std::os::unix::fs::MetadataExt;
        let d = root_with(&SSOT.replace(
            "file_group = \"mios-guacamole\"",
            "file_group = \"no-such-group\"",
        ));
        let opts = Options {
            tailscale_status: Some(d.path().join("status.json")),
            ..Default::default()
        };
        let report = run_render(d.path(), &opts).unwrap();
        assert!(report.contains("\"no-such-group\" is unknown"), "{report}");
        let m = fs::metadata(d.path().join("run/mios-guacamole").join(MAPPING_FILE)).unwrap();
        assert_eq!(m.mode() & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn guacamole_url_matches_the_rendered_catalog() {
        let d = root_with(SSOT);
        let opts = Options {
            tailscale_status: Some(d.path().join("status.json")),
            dry_run: true,
            ..Default::default()
        };
        let dry = run_render(d.path(), &opts).unwrap();
        let url: Json = serde_json::from_str(
            &run_url(
                d.path(),
                "PS5",
                "gnome",
                Some("https://guacamole.tail0000.ts.net/"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(url["id"], "gnome@ps5");
        assert!(dry.contains(url["path"].as_str().unwrap()));
        assert!(dry.contains(url["url"].as_str().unwrap()));
        assert!(run_url(d.path(), "ps5", "no-such", None).is_err());
    }

    /// The shipped vendor SSOT parses, and its sessions plan for a Blade.
    #[test]
    fn the_shipped_ssot_plans_mesh_connections() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let data = mios_resolver::resolve_vendor_projection(&root).unwrap();
        let st = settings(&data).unwrap();
        assert_eq!(st.data_source, "default");
        let mut notes = Vec::new();
        let hosts = hosts(
            &st,
            Some(&status(&[("PS5", "linux", "100.64.0.102")])),
            "",
            &mut notes,
        );
        let planned = plan(&st, &hosts, &mut notes);
        for want in ["mios@ps5", "gnome@ps5", "tmux-os@ps5"] {
            assert!(
                planned.iter().any(|p| p.id == want),
                "{want} not planned: {notes:?}"
            );
        }
        // The Windows sessions dial the declared [ports].windows_rdp, so they render too.
        let mut notes = Vec::new();
        let hosts = super::hosts(
            &st,
            Some(&status(&[("X570", "windows", "100.64.0.103")])),
            "",
            &mut notes,
        );
        let planned = plan(&st, &hosts, &mut notes);
        let windows_rdp = get(&data, "ports.windows_rdp").and_then(Value::as_integer);
        for want in ["windows@x570", "windows-admin@x570"] {
            let p = planned.iter().find(|p| p.id == want);
            assert!(p.is_some(), "{want} not planned: {notes:?}");
            assert_eq!(p.map(|p| i64::from(p.port)), windows_rdp, "{want}");
        }
        assert!(
            !notes.iter().any(|n| n.contains("is not set")),
            "no shipped session names an undeclared port: {notes:?}"
        );
        for s in st.sessions.values() {
            assert!(
                st.offer.values().any(|o| o.contains(&s.key)),
                "{} is offered nowhere",
                s.key
            );
        }
    }

    /// The shipped SSOT renders only what each target can serve and marks the rest: a WSL
    /// guest cannot run Hyprland and is reached on its Windows host's forwards, and this host
    /// (a bare root here: no unit, no DRM device) names what it lacks.
    #[test]
    fn the_shipped_ssot_gates_connections_by_what_each_target_serves() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let data = mios_resolver::resolve_vendor_projection(&root).unwrap();
        let st = settings(&data).unwrap();
        let mut notes = Vec::new();
        let hosts = hosts(
            &st,
            Some(&status(&[
                ("PS5", "linux", "100.64.0.102"),
                ("X570", "windows", "100.64.0.103"),
            ])),
            "",
            &mut notes,
        );
        let planned = plan(&st, &hosts, &mut notes);
        let bare = tempfile::tempdir().unwrap();
        let (kept, skipped) = gate(&data, bare.path(), &st, planned, &mut notes);
        let reason = |id: &str| {
            skipped
                .iter()
                .find(|s| s.id == id)
                .map(|s| s.reason.clone())
                .unwrap_or_default()
        };
        let kept_ids: Vec<&str> = kept.iter().map(|p| p.id.as_str()).collect();
        assert!(reason("mios@x570-dev").contains("WSL guest"), "{skipped:?}");
        assert!(reason("mios@x570-dev").contains("miosd desktop"));
        for id in [
            "gnome@x570-dev",
            "tmux-os@x570-dev",
            "mios@ps5",
            "windows@x570",
        ] {
            assert!(kept_ids.contains(&id), "{id} not kept: {skipped:?}");
        }
        let ssh_wsl = get(&data, "ports.ssh_wsl").and_then(Value::as_integer);
        let guest_ssh = kept.iter().find(|p| p.id == "tmux-os@x570-dev").unwrap();
        assert_eq!(
            Some(i64::from(guest_ssh.port)),
            ssh_wsl,
            "the guest's sshd is its Windows host's forward, never [ports].ssh"
        );
        // This (bare) host: no DRM device, no units -- each named, none rendered.
        assert!(reason("mios@b550").contains("KMS"), "{skipped:?}");
        assert!(reason("gnome@b550").contains("render node"), "{skipped:?}");
        assert!(reason("tmux-os@b550").contains("sshd.service is not installed"));
        assert!(notes
            .iter()
            .any(|n| n.starts_with("mios@x570-dev: skipped -- ")));
    }

    /// The shipped GNOME session signs in with the handshake credentials mios-rdp gnome generates
    /// ([remote.gnome]'s own keys, one copy), as each host's own: the operator types nothing.
    #[test]
    fn the_shipped_gnome_session_signs_in_with_the_generated_credentials() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let data = mios_resolver::resolve_vendor_projection(&root).unwrap();
        let st = settings(&data).unwrap();
        let g = &st.sessions["gnome"];
        assert_eq!(
            g.username_key,
            text(get(&data, "remote.gnome.username_key"))
        );
        assert_eq!(
            g.password_key,
            text(get(&data, "remote.gnome.password_key"))
        );
        assert!(
            g.host_credentials,
            "each host generates its own GNOME sign-in"
        );
        // One copy of the key names: the session takes its transport's instead of repeating them.
        let shipped = get(&data, "guacamole.sessions.gnome").unwrap();
        assert_eq!(
            shipped
                .get("transport_credentials")
                .and_then(Value::as_bool),
            Some(true)
        );
        assert!(shipped.get("username_key").is_none() && shipped.get("password_key").is_none());
        assert_eq!(
            get(&data, "remote.gnome.generate_credentials").and_then(Value::as_bool),
            Some(true)
        );
        // The generated user name is the account Guacamole names for a peer's connection.
        assert_eq!(
            text(get(&data, "remote.gnome.username_source")),
            "identity.username"
        );
        assert_eq!(g.username, text(get(&data, "identity.username")));
    }

    /// A recorded `tailscale.exe status --json` of a WSL guest's Windows host (fake names and
    /// addresses): Self is the Windows host X570, PS5 a peer.
    fn windows_host_status() -> Json {
        let mut s = status(&[("PS5", "linux", "100.64.0.102")]);
        s["Self"] = json!({"HostName": "X570", "DNSName": "x570.tail0000.ts.net.", "OS": "windows",
                           "TailscaleIPs": ["100.64.0.103", "fd7a::7"]});
        s
    }

    /// MiOS-DEV seen through its Windows host: it labels itself as every other host derives it
    /// ("<windows host><guest_suffix>"), takes the guest offer over loopback, and lists its
    /// Windows host's own sessions at that host's tailnet address -- no host tier needed.
    #[test]
    fn a_wsl_guest_seen_through_its_windows_host_labels_itself_as_the_mesh_does() {
        let st = st();
        let s = windows_host_status();
        let mut notes = Vec::new();
        let hosts = hosts_seen(&st, Some(&s), true, "dev-guest", &mut notes);
        let names: Vec<_> = hosts
            .iter()
            .map(|h| (h.name.as_str(), h.address.as_str(), h.kind.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("ps5", "100.64.0.102", "blade"),
                ("x570", "100.64.0.103", "windows"),
                ("x570-dev", "127.0.0.1", "guest")
            ]
        );
        assert_eq!(hosts[2].sessions, st.offer["guest"]);
        // A stale peer reusing the Windows host's HostName never replaces it.
        let mut stale = s.clone();
        stale["Peer"]["nodekey:stale"] = json!({"HostName": "X570", "OS": "linux", "Online": false, "TailscaleIPs": ["100.64.0.70"]});
        let mut notes = Vec::new();
        let seen = hosts_seen(&st, Some(&stale), true, "dev-guest", &mut notes);
        let x570 = seen.iter().find(|h| h.name == "x570").unwrap();
        assert_eq!(
            (x570.kind.as_str(), x570.address.as_str()),
            ("windows", "100.64.0.103")
        );
        assert!(notes
            .iter()
            .any(|n| n.contains("has this guest's Windows host's name")));
        // A Blade's render of the same mesh derives the same guest id, at the Windows address.
        let blade = status(&[
            ("PS5", "linux", "100.64.0.102"),
            ("X570", "windows", "100.64.0.103"),
        ]);
        assert!(hosts_seen(&st, Some(&blade), false, "", &mut notes)
            .iter()
            .any(|h| h.name == "x570-dev" && h.kind == "guest" && h.address == "100.64.0.103"));
        // The catalog's origin: the Tailscale Service, never the Windows host's node route.
        assert_eq!(
            origin_seen(&st, Some(&s), true).as_deref(),
            Some("https://guacamole.tail0000.ts.net")
        );
        let node_route = Settings {
            service: None,
            node_route: true,
            web_port: Some(8220),
            ..st.clone()
        };
        assert_eq!(origin_seen(&node_route, Some(&s), true), None);
        assert_eq!(
            origin(&node_route, Some(&s)).as_deref(),
            Some("https://x570.tail0000.ts.net:8220"),
            "read as this node's own status, Self is this node"
        );
        // An explicit host-tier self_name still wins; no guest suffix leaves the OS hostname.
        let named = Settings {
            self_name: "x570-dev2".into(),
            ..st.clone()
        };
        assert!(hosts_seen(&named, Some(&s), true, "dev-guest", &mut notes)
            .iter()
            .any(|h| h.name == "x570-dev2" && h.kind == "guest"));
        let unsuffixed = Settings {
            guest_suffix: String::new(),
            ..st.clone()
        };
        assert!(
            hosts_seen(&unsuffixed, Some(&s), true, "dev-guest", &mut notes)
                .iter()
                .any(|h| h.name == "dev-guest" && h.address == "127.0.0.1")
        );
    }

    /// render-guacamole on a WSL guest root ([tailscale.status] on, the kernel says WSL) reads
    /// a recorded Windows-host status as such and renders the guest's own connections under the
    /// mesh's id for it.
    #[cfg(unix)]
    #[test]
    fn the_render_on_a_wsl_guest_reads_its_windows_hosts_view() {
        let ssot = format!(
            "{SSOT}\n[tailscale.status]\ntimeout_ms = 1000\nwsl_source = \"windows-host\"\nwindows_cli = \"/mnt/c/fixture/tailscale.exe\"\n"
        );
        let d = root_with(&ssot);
        fs::create_dir_all(d.path().join("proc")).unwrap();
        fs::write(
            d.path().join("proc/version"),
            "Linux version 6.6.0-fixture-microsoft-standard-WSL2\n",
        )
        .unwrap();
        fs::write(
            d.path().join("status.json"),
            windows_host_status().to_string(),
        )
        .unwrap();
        let opts = Options {
            tailscale_status: Some(d.path().join("status.json")),
            dry_run: true,
            ..Default::default()
        };
        let dry = run_render(d.path(), &opts).unwrap();
        for id in ["tmux-os@x570-dev", "gnome@x570-dev", "tmux-os@ps5"] {
            assert!(dry.contains(&format!("\"id\": \"{id}\"")), "{id}: {dry}");
        }
        assert!(
            !dry.contains("\"id\": \"tmux-os@b550\""),
            "the guest never claims its etc/hostname label when the mesh derives one"
        );
        // The same root without the WSL kernel reads the status as its own (Self = this host).
        fs::remove_file(d.path().join("proc/version")).unwrap();
        let own = run_render(d.path(), &opts).unwrap();
        assert!(own.contains("\"id\": \"tmux-os@x570\""), "{own}");
    }

    /// Each shipped Linux session dials the port and protocol of the server that serves it
    /// ([remote.transports.*]): MiOS the wayvnc listener, GNOME the GRD remote login, tmux-os sshd.
    #[test]
    fn the_shipped_sessions_dial_their_remote_transports() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let data = mios_resolver::resolve_vendor_projection(&root).unwrap();
        let st = settings(&data).unwrap();
        for (session, transport) in [
            ("mios", "vnc"),
            ("gnome", "grd-remote-login"),
            ("tmux-os", "ssh"),
        ] {
            let s = &st.sessions[session];
            let t = |key: &str| {
                get(&data, &format!("remote.transports.{transport}.{key}")).and_then(Value::as_str)
            };
            assert_eq!(
                Some(s.port_key.as_str()),
                t("port"),
                "[guacamole.sessions.{session}].port_key vs [remote.transports.{transport}].port"
            );
            assert_eq!(
                Some(s.protocol.as_str()),
                t("protocol"),
                "[guacamole.sessions.{session}].protocol vs [remote.transports.{transport}].protocol"
            );
        }
    }
}
