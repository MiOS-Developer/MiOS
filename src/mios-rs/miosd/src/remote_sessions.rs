// AI-hint: Remote-session catalogue ([remote.sessions]): validates the SSOT roles, transports and entries, gates them by a host's roles, and resolves a selector choice to a credential-free launch target (rdp:// URI plus a generated .rdp, moonlight://, steam://, ssh://, a Guacamole/ttyd browser URL on the host's tailscale serve route, or the IDE's code-server URL plus its ssh port forward and the phone client's command).
// AI-related: usr/share/mios/mios.toml [remote.sessions], src/mios-rs/miosd/src/sessions.rs, src/mios-rs/miosd/src/remote_login.rs, tools/native/mios-service-core/src/remote_avail.rs
// AI-functions: Catalogue::from_doc, Catalogue::roles_for, Catalogue::offers, Catalogue::resolve, Catalogue::ssh_reach, ThisNode::is, ThisNode::roles, run

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mios_service_core::remote_avail::{
    client_path, connection_id, host_label, report, stream_launch, HostFacts, Live, Report,
    StreamLaunch,
};
use serde::{Deserialize, Serialize};
use toml::Value;

/// The [ports] key the tailnet HTTPS front door listens on ([tailscale.serve] front_door routes).
const FRONT_DOOR_PORT_KEY: &str = "tailnet_https";

/// How a client reaches a session. Closed vocabulary: each kind has its own target form.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
#[value(rename_all = "kebab-case")]
pub enum Kind {
    Rdp,
    Vnc,
    Sunshine,
    Steam,
    GuacamoleBrowser,
    Terminal,
    /// A web app on the host's loopback (the IDE's code-server): its serve route, else an ssh
    /// port forward over the terminal transport.
    CodeServer,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Rdp => "rdp",
            Kind::Vnc => "vnc",
            Kind::Sunshine => "sunshine",
            Kind::Steam => "steam",
            Kind::GuacamoleBrowser => "guacamole-browser",
            Kind::Terminal => "terminal",
            Kind::CodeServer => "code-server",
        }
    }
    /// Streams encoded on the serving host's GPU from its own display: only hardware owners serve them.
    fn needs_display(self) -> bool {
        matches!(self, Kind::Sunshine | Kind::Steam)
    }
    /// Delivered as a browser URL only (no client app target).
    fn browser_only(self) -> bool {
        matches!(self, Kind::GuacamoleBrowser)
    }
    /// A web app a host serves beside its sessions ([remote.sessions].web_apps).
    pub fn web_app(self) -> bool {
        matches!(self, Kind::CodeServer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionType {
    Graphical,
    Terminal,
    /// The IDE: a web app row ([remote.sessions].web_apps), never a desktop session type.
    Ide,
    Options,
}

/// Where a graphical selection opens: the client's default app, a browser stream, or both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    Both,
    App,
    Browser,
}

impl Delivery {
    pub fn label(self) -> &'static str {
        match self {
            Delivery::Both => "default app and browser stream",
            Delivery::App => "default app",
            Delivery::Browser => "browser stream",
        }
    }
    fn admits(self, kind: Kind) -> bool {
        match self {
            Delivery::Both => true,
            Delivery::App => !kind.browser_only(),
            // A terminal target carries its web terminal and the IDE is a browser app, so both
            // stay in a browser-only view (the delivery choice is for graphical sessions).
            Delivery::Browser => kind.browser_only() || kind == Kind::Terminal || kind.web_app(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Role {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tailscale_tag: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tailscale_tags: Vec<String>,
    #[serde(default)]
    pub peer_backends: Vec<String>,
    #[serde(default)]
    pub tailscale_os: Vec<String>,
    #[serde(default)]
    pub virtualization: Vec<String>,
    #[serde(default)]
    pub owns_display: bool,
    #[serde(default)]
    pub default: bool,
    /// This node only: the role holds while /etc/mios/blade.d names a Blade capability (true)
    /// or names none (false). A peer's markers are never known; its own inventory says.
    #[serde(default)]
    pub blade_markers: Option<bool>,
    /// With no tailnet address of its own, a host of this role is dialled through a mesh host
    /// holding one of these roles (MiOS-DEV behind its Windows host's port forward).
    #[serde(default)]
    pub reach_via: Vec<String>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Transport {
    pub id: Kind,
    pub label: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub roles: Vec<String>,
    /// [ports] key of the app target; empty = the client's protocol default.
    #[serde(default)]
    pub port: String,
    /// [tailscale.serve.routes] key of the browser target.
    #[serde(default)]
    pub route: String,
    #[serde(default)]
    pub path: String,
    /// Extra .rdp lines (name:type:value); the resolver owns address and account.
    #[serde(default)]
    pub settings: Vec<String>,
    /// Host roles that run no browser-stream server: this node's (the gateway's) serves them.
    #[serde(default)]
    pub relay_roles: Vec<String>,
    /// Dotted SSOT path of the table whose boolean `enabled` switches this transport's server
    /// (e.g. "remote.vnc"); its false disables the transport here. "" = `enabled` alone.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provided_by: String,
    /// The [streaming.hosts.<name>] a stream transport (sunshine, steam) launches: its
    /// launch_uri, launch_cli, launch_port and launch_help, never a copy of them here.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stream_host: String,
    /// The phone terminal client a web app's URL opens in, and its command line, a template
    /// over {url} (Blink Shell's `code {url}`): both or neither, on a web app only.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_command: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: SessionType,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub session_key: String,
    pub roles: Vec<String>,
    #[serde(default)]
    pub transports: Vec<Kind>,
    /// Overrides the transport's [ports] key; "" = the client's protocol default.
    #[serde(default)]
    pub port: Option<String>,
    #[serde(default)]
    pub account_key: String,
    #[serde(default)]
    pub account_format: String,
    #[serde(default)]
    pub console_key: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub warning: String,
    #[serde(default)]
    pub delivery: Vec<Delivery>,
}

#[derive(Clone, Debug)]
struct Route {
    enabled: bool,
    port: u16,
    path: String,
}

/// The browser stream's Guacamole ([guacamole]): its serve route, web path and data source, and
/// the Tailscale Service carrying that route when one is enabled.
#[derive(Clone, Debug)]
struct Guacamole {
    route: String,
    url_path: String,
    data_source: String,
    service: Option<String>,
    https_port: Option<u16>,
    /// The Portal's own proxy to this Guacamole ([guacamole].portal_route, portal_proxy and
    /// [ports].guacamole_web): the browser stream while Guacamole has no tailnet route of its
    /// own, behind the Portal's sign-in (owner, 5 December 04:50).
    portal: Option<PortalProxy>,
}

/// <portal route>/<proxy path>/<Guacamole's port>: where a Portal serves its machine's Guacamole.
#[derive(Clone, Debug)]
struct PortalProxy {
    route: String,
    prefix: String,
    port: u16,
}

#[derive(Clone, Debug)]
pub struct Catalogue {
    pub title: String,
    pub roles: Vec<Role>,
    pub transports: Vec<Transport>,
    pub entries: Vec<Entry>,
    ports: BTreeMap<String, u16>,
    routes: BTreeMap<String, Route>,
    values: BTreeMap<String, String>,
    /// [streaming.hosts.<name>] launch hints the stream transports name.
    streams: BTreeMap<String, StreamLaunch>,
    /// [guacamole.sessions.<entry>].port_key: the server a browser row's connection dials.
    guacamole_ports: BTreeMap<String, String>,
    guacamole: Option<Guacamole>,
    /// [ports] key -> the enabled Tailscale Service ([tailscale.services.<label>]) one of whose
    /// routes leads to it: the tailnet-wide name a native client dials (rdp-gnome.<tailnet>:8340).
    services: BTreeMap<String, String>,
    /// The availability report of a host nobody probed, by its roles' virtualization class
    /// ("wsl" = MiOS-DEV, "none" = a Blade): hardware assumed, nothing live.
    assumed: BTreeMap<String, Report>,
    /// [network].loopback: where a web app listens on its host (an ssh tunnel's far end).
    loopback: Option<String>,
}

/// What discovery knows about a host; roles_for turns it into catalogue roles.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts<'a> {
    pub tags: &'a [String],
    pub os: &'a str,
    pub backend: &'a str,
    /// systemd-detect-virt of this node; never known for a peer.
    pub virtualization: Option<&'a str>,
    /// Whether this node names a Blade capability in /etc/mios/blade.d; never known for a peer.
    pub blade_markers: Option<bool>,
}

/// A host as the selector shows it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Host {
    pub name: String,
    /// The OS hostname (a Windows computer name prefixes local accounts).
    pub host_name: String,
    /// MagicDNS name; tailnet HTTPS certificates are issued for it.
    pub dns_name: String,
    pub address: String,
    pub roles: Vec<String>,
    /// What the host can serve ([remote.sessions] availability): its own probe when it reported
    /// one, else its roles' assumed hardware; None = nothing known, no row is gated.
    #[serde(skip)]
    pub availability: Option<Report>,
}

/// The mesh a target is resolved in: this node (which relays browser streams of hosts that
/// serve none) and every host the selector knows (port-forward hosts for reach_via roles).
#[derive(Clone, Copy, Debug, Default)]
pub struct Mesh<'a> {
    pub gateway: Option<&'a Host>,
    pub hosts: &'a [Host],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub entry: String,
    pub transport: Option<Kind>,
}

/// A credential-free launch target: addresses, account names and links only.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Target {
    pub entry: String,
    pub label: String,
    pub transport: Option<Kind>,
    pub host: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rdp_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    /// The same server under the Tailscale Service that carries it, host:port
    /// (rdp-gnome.<tailnet>:8340): the address a native client keeps when machines change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Shown and confirmed before the target is opened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// A stream's client command line ([streaming.hosts.*].launch_cli), run on a local seat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch: Option<Vec<String>>,
    /// The host:port a stream client dials (its launch_port).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The application a stream opens (the path of a moonlight:// target: Sunshine's Desktop).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application: Option<String>,
    /// What to do where the client cannot be launched from here ([streaming.hosts.*].launch_help).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    /// A web app's ssh port forward from the client to its loopback listener on the host, and
    /// the URL it opens on the client then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<String>,
    /// The phone terminal client and its command that opens the target (the browser URL, else
    /// the tunnel's): client_label and client_command filled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
}

fn at<'a>(doc: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(doc, |value, part| value.get(part))
}

fn printable(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}

fn id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn port_of(doc: &Value, key: &str) -> Result<u16, String> {
    let base = at(doc, &format!("ports.{key}"))
        .and_then(Value::as_integer)
        .ok_or_else(|| format!("[ports].{key} is not a port"))?;
    u16::try_from(base + mios_resolver::stack_offset_of(doc))
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| format!("[ports].{key} is out of range"))
}

fn route_of(doc: &Value, key: &str) -> Result<Route, String> {
    let route = at(doc, &format!("tailscale.serve.routes.{key}"))
        .and_then(Value::as_table)
        .ok_or_else(|| format!("[tailscale.serve.routes.{key}] does not exist"))?;
    if route.get("proto").and_then(Value::as_str) != Some("https") {
        return Err(format!(
            "[tailscale.serve.routes.{key}] must be an https route for a browser target"
        ));
    }
    let upstream = route
        .get("upstream")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("[tailscale.serve.routes.{key}] has no upstream"))?;
    // Same listener rule as mios-tailscale-sync: a front-door route serves under its path on
    // the tailnet HTTPS port, any other route on its upstream's port.
    let front = route
        .get("front_door")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let path = route
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("/")
        .to_owned();
    if !path.starts_with('/') || !printable(&path) || path.contains(char::is_whitespace) {
        return Err(format!(
            "[tailscale.serve.routes.{key}].path must be an absolute URL path"
        ));
    }
    Ok(Route {
        enabled: route
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        port: port_of(doc, if front { FRONT_DOOR_PORT_KEY } else { upstream })?,
        path,
    })
}

/// A local account name: never a Microsoft account (user@domain) or a pre-qualified name.
fn local_account(doc: &Value, key: &str) -> Result<String, String> {
    let value = at(doc, key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{key} is not an account name"))?;
    if value.is_empty()
        || value.len() > 64
        || value.starts_with(['-', '.'])
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(format!(
            "{key} must be a plain local account name (never a Microsoft account)"
        ));
    }
    Ok(value.to_owned())
}

/// One .rdp setting line the catalogue may add: name:type:value, no credential and no field the
/// resolver owns. The b (binary) type is refused: it carries password blobs.
fn rdp_setting_ok(line: &str) -> bool {
    let mut parts = line.splitn(3, ':');
    let (Some(name), Some(kind), Some(value)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    printable(name)
        && !value.chars().any(char::is_control)
        && matches!(kind, "s" | "i")
        && !lower.contains("password")
        && !matches!(lower.as_str(), "full address" | "username" | "domain")
}

fn template_ok(text: &str, allowed: &[&str]) -> bool {
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let Some(end) = rest[start..].find('}') else {
            return false;
        };
        if !allowed.contains(&&rest[start + 1..start + end]) {
            return false;
        }
        rest = &rest[start + end + 1..];
    }
    !rest.contains('}')
}

impl Catalogue {
    /// The validated catalogue; None when [remote.sessions] is absent or disabled.
    pub fn from_doc(doc: &Value) -> Result<Option<Self>, String> {
        let Some(table) = at(doc, "remote.sessions") else {
            return Ok(None);
        };
        match table.get("enabled").and_then(Value::as_bool) {
            Some(true) => {}
            Some(false) => return Ok(None),
            None => return Err("remote.sessions.enabled must be boolean".into()),
        }
        let title = table
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| printable(s))
            .ok_or("remote.sessions.title must be printable text")?
            .to_owned();
        let list = |name: &str| table.get(name).cloned().unwrap_or(Value::Array(Vec::new()));
        let mut catalogue = Catalogue {
            title,
            roles: list("roles")
                .try_into()
                .map_err(|e| format!("remote.sessions.roles: {e}"))?,
            transports: list("transports")
                .try_into()
                .map_err(|e| format!("remote.sessions.transports: {e}"))?,
            entries: list("entries")
                .try_into()
                .map_err(|e| format!("remote.sessions.entries: {e}"))?,
            ports: BTreeMap::new(),
            routes: BTreeMap::new(),
            values: BTreeMap::new(),
            streams: BTreeMap::new(),
            guacamole_ports: BTreeMap::new(),
            guacamole: None,
            services: BTreeMap::new(),
            assumed: BTreeMap::new(),
            loopback: None,
        };
        catalogue.validate(doc)?;
        catalogue.services = services_by_port(doc);
        // A browser row opens the entry's own Guacamole connection (entry ids are its sessions).
        for entry in &catalogue.entries {
            if let Some(key) = at(doc, &format!("guacamole.sessions.{}.port_key", entry.id))
                .and_then(Value::as_str)
            {
                catalogue
                    .guacamole_ports
                    .insert(entry.id.clone(), key.to_owned());
            }
        }
        // Without the type map ([remote.sessions].order) there is nothing to judge a host by.
        if table.get("order").is_some() {
            for virt in catalogue.roles.iter().flat_map(|role| &role.virtualization) {
                if let Some(facts) = HostFacts::assumed(virt) {
                    let assumed = report(doc, None, &facts, &Live::default(), None)
                        .map_err(|e| format!("remote.sessions availability: {e}"))?;
                    catalogue.assumed.insert(virt.clone(), assumed);
                }
            }
        }
        Ok(Some(catalogue))
    }

    fn validate(&mut self, doc: &Value) -> Result<(), String> {
        let mut role_ids = BTreeSet::new();
        for role in &self.roles {
            if !id_ok(&role.id) || !role_ids.insert(role.id.clone()) {
                return Err(format!(
                    "remote.sessions.roles: invalid or duplicate id {:?}",
                    role.id
                ));
            }
            if !printable(&role.label)
                || [
                    &role.peer_backends,
                    &role.tailscale_os,
                    &role.virtualization,
                ]
                .into_iter()
                .flatten()
                .any(|value| !id_ok(value))
            {
                return Err(format!(
                    "remote.sessions.roles {}: label and match values must be printable ids",
                    role.id
                ));
            }
        }
        if self.roles.iter().filter(|role| role.default).count() != 1 {
            return Err("remote.sessions.roles needs exactly one default role".into());
        }
        for role in &self.roles {
            if role
                .reach_via
                .iter()
                .any(|via| *via == role.id || !role_ids.contains(via))
            {
                return Err(format!(
                    "remote.sessions.roles {}: reach_via must name other declared roles",
                    role.id
                ));
            }
        }
        let host_tags: Option<Vec<&str>> = at(doc, "tailscale.services.host_tags")
            .and_then(Value::as_array)
            .map(|tags| tags.iter().filter_map(Value::as_str).collect());
        for role in &self.roles {
            let role_tags = (!role.tailscale_tag.is_empty())
                .then_some(role.tailscale_tag.as_str())
                .into_iter()
                .chain(role.tailscale_tags.iter().map(String::as_str));
            for tag in role_tags {
                if !tag.starts_with("tag:")
                    || host_tags.as_ref().is_some_and(|tags| !tags.contains(&tag))
                {
                    return Err(format!(
                        "remote.sessions.roles {}: tailscale_tag must be one of [tailscale.services].host_tags",
                        role.id
                    ));
                }
            }
        }
        let owns_display: BTreeMap<&str, bool> = self
            .roles
            .iter()
            .map(|role| (role.id.as_str(), role.owns_display))
            .collect();
        let mut kinds = BTreeSet::new();
        let mut switched_off = Vec::new();
        for transport in &self.transports {
            let id = transport.id.as_str();
            if !kinds.insert(transport.id) || !printable(&transport.label) {
                return Err(format!(
                    "remote.sessions.transports: duplicate or unlabelled {id}"
                ));
            }
            if transport.roles.is_empty()
                || transport
                    .roles
                    .iter()
                    .chain(&transport.relay_roles)
                    .any(|role| !role_ids.contains(role))
                || transport
                    .relay_roles
                    .iter()
                    .any(|role| !transport.roles.contains(role))
            {
                return Err(format!(
                    "remote.sessions transport {id}: roles must name [[remote.sessions.roles]] ids (relay roles among them)"
                ));
            }
            if transport.id.needs_display() {
                if let Some(role) = transport
                    .roles
                    .iter()
                    .find(|role| !owns_display.get(role.as_str()).copied().unwrap_or(false))
                {
                    return Err(format!(
                        "remote.sessions transport {id} encodes on the host's GPU from its display, which role {role} does not own (the Blade owns the hardware)"
                    ));
                }
            }
            // A stream launches its [streaming.hosts.*] hint: the port and the path are the hint's.
            let stream = matches!(transport.id, Kind::Sunshine | Kind::Steam);
            if stream != !transport.stream_host.is_empty()
                || (stream && (!transport.port.is_empty() || !transport.path.is_empty()))
            {
                return Err(format!(
                    "remote.sessions transport {id}: a stream (sunshine, steam) names its [streaming.hosts] stream_host and no port or path of its own; no other transport names one"
                ));
            }
            if stream {
                let at_ = format!("[streaming.hosts.{}]", transport.stream_host);
                let spec = at(doc, &format!("streaming.hosts.{}", transport.stream_host))
                    .and_then(Value::as_table)
                    .ok_or_else(|| {
                        format!("remote.sessions transport {id}: {at_} does not exist")
                    })?;
                let launch = stream_launch(doc, spec, &at_)?.ok_or_else(|| {
                    format!("remote.sessions transport {id}: {at_} declares no launch_uri")
                })?;
                self.streams.insert(transport.stream_host.clone(), launch);
            }
            if !transport.port.is_empty() {
                self.ports
                    .insert(transport.port.clone(), port_of(doc, &transport.port)?);
            }
            if transport.id == Kind::GuacamoleBrowser {
                // One copy: the browser stream opens [guacamole]'s own connections.
                if !transport.route.is_empty() || !transport.path.is_empty() {
                    return Err(format!(
                        "remote.sessions transport {id}: its route and web path are [guacamole]'s (serve_route, url_path), never a copy"
                    ));
                }
                let text = |key: &str| {
                    at(doc, &format!("guacamole.{key}"))
                        .and_then(Value::as_str)
                        .filter(|v| printable(v) && !v.contains(char::is_whitespace))
                        .map(str::to_owned)
                        .ok_or_else(|| format!("remote.sessions transport {id}: [guacamole].{key} must be a plain string"))
                };
                let route = text("serve_route")?;
                self.routes.insert(route.clone(), route_of(doc, &route)?);
                let on = |path: &str| at(doc, path).and_then(Value::as_bool) == Some(true);
                let service =
                    at(doc, "tailscale.services")
                        .and_then(Value::as_table)
                        .filter(|_| on("tailscale.services.enabled"))
                        .and_then(|services| {
                            services.iter().find(|(_, svc)| {
                                svc.get("enabled").and_then(Value::as_bool) == Some(true)
                                    && svc.get("routes").and_then(Value::as_array).is_some_and(
                                        |r| r.iter().any(|r| r.as_str() == Some(route.as_str())),
                                    )
                            })
                        })
                        .map(|(label, _)| label.clone());
                // Optional: without portal_route the stream needs Guacamole's own route, as before.
                let portal = match at(doc, "guacamole.portal_route") {
                    None => None,
                    Some(_) => {
                        let portal_route = text("portal_route")?;
                        let prefix = text("portal_proxy")?;
                        if !prefix.starts_with('/') || prefix.ends_with('/') {
                            return Err(format!(
                                "remote.sessions transport {id}: [guacamole].portal_proxy must be a URL path without a trailing /"
                            ));
                        }
                        self.routes
                            .insert(portal_route.clone(), route_of(doc, &portal_route)?);
                        Some(PortalProxy {
                            route: portal_route,
                            prefix,
                            port: port_of(doc, "guacamole_web")?,
                        })
                    }
                };
                self.guacamole = Some(Guacamole {
                    url_path: text("url_path")?,
                    data_source: text("data_source")?,
                    route,
                    service,
                    https_port: port_of(doc, FRONT_DOOR_PORT_KEY).ok(),
                    portal,
                });
            } else if !transport.route.is_empty() {
                self.routes
                    .insert(transport.route.clone(), route_of(doc, &transport.route)?);
            } else if transport.id.browser_only() {
                return Err(format!(
                    "remote.sessions transport {id} needs a [tailscale.serve.routes] route"
                ));
            }
            if transport.id.web_app() {
                // Reached on its serve route, else through an ssh port forward to its loopback
                // listener: it names both, and the address it listens on is [network].loopback.
                if transport.route.is_empty() || transport.port.is_empty() {
                    return Err(format!(
                        "remote.sessions transport {id}: a web app names its [tailscale.serve.routes] route and its [ports] key"
                    ));
                }
                let loopback = at(doc, "network.loopback")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty() && host_ok(v))
                    .ok_or_else(|| {
                        format!("remote.sessions transport {id}: [network].loopback must name the address a web app listens on")
                    })?;
                self.loopback = Some(loopback.to_owned());
            }
            if transport.client_label.is_empty() != transport.client_command.is_empty()
                || (!transport.client_command.is_empty()
                    && (!transport.id.web_app()
                        || !printable(&transport.client_label)
                        || !printable(&transport.client_command)
                        || !transport.client_command.contains("{url}")
                        || !template_ok(&transport.client_command, &["url"])))
            {
                return Err(format!(
                    "remote.sessions transport {id}: client_label and client_command come together, on a web app only, the command a printable template placing {{url}}"
                ));
            }
            if !transport.path.is_empty()
                && (!printable(&transport.path)
                    || transport.path.contains(char::is_whitespace)
                    || transport.path.contains("://"))
            {
                return Err(format!(
                    "remote.sessions transport {id}: path must be a plain URL path"
                ));
            }
            if (transport.id != Kind::Rdp && !transport.settings.is_empty())
                || !transport.settings.iter().all(|line| rdp_setting_ok(line))
            {
                return Err(format!(
                    "remote.sessions transport {id}: settings are .rdp name:type:value lines without credentials"
                ));
            }
            if !transport.provided_by.is_empty() {
                let switch = at(doc, &transport.provided_by)
                    .and_then(Value::as_table)
                    .and_then(|table| table.get("enabled"))
                    .and_then(Value::as_bool)
                    .ok_or_else(|| {
                        format!(
                            "remote.sessions transport {id}: provided_by names [{}], which has no boolean enabled",
                            transport.provided_by
                        )
                    })?;
                if !switch {
                    switched_off.push(transport.id);
                }
            }
        }
        // One copy of each server switch: the provider's enabled = false hides its transport.
        for transport in &mut self.transports {
            if switched_off.contains(&transport.id) {
                transport.enabled = false;
            }
        }
        let mut entry_ids = BTreeSet::new();
        for index in 0..self.entries.len() {
            let entry = self.entries[index].clone();
            let id = entry.id.as_str();
            if !id_ok(id) || !entry_ids.insert(id.to_owned()) || !printable(&entry.label) {
                return Err(format!(
                    "remote.sessions.entries: invalid, duplicate or unlabelled {id:?}"
                ));
            }
            if entry.roles.is_empty() || entry.roles.iter().any(|role| !role_ids.contains(role)) {
                return Err(format!(
                    "remote.sessions entry {id}: roles must name [[remote.sessions.roles]] ids"
                ));
            }
            if let Some(kind) = entry.transports.iter().find(|kind| !kinds.contains(kind)) {
                return Err(format!(
                    "remote.sessions entry {id}: transport {} is not declared",
                    kind.as_str()
                ));
            }
            let shape = match entry.kind {
                SessionType::Graphical => {
                    !entry.transports.is_empty()
                        && !entry.transports.contains(&Kind::Terminal)
                        && !entry.transports.iter().any(|kind| kind.web_app())
                        && entry.delivery.is_empty()
                }
                SessionType::Terminal => {
                    entry.transports == [Kind::Terminal] && entry.delivery.is_empty()
                }
                SessionType::Ide => {
                    !entry.transports.is_empty()
                        && entry.transports.iter().all(|kind| kind.web_app())
                        && entry.delivery.is_empty()
                }
                SessionType::Options => {
                    entry.transports.is_empty()
                        && !entry.delivery.is_empty()
                        && entry
                            .delivery
                            .iter()
                            .enumerate()
                            .all(|(i, d)| !entry.delivery[..i].contains(d))
                }
            };
            if !shape {
                return Err(format!(
                    "remote.sessions entry {id}: a graphical entry names graphical transports, a terminal entry only terminal, an ide entry only web apps, options only delivery choices"
                ));
            }
            if let Some(key) = entry.port.as_ref().filter(|key| !key.is_empty()) {
                self.ports.insert(key.clone(), port_of(doc, key)?);
            }
            if !entry.session.is_empty() && !entry.session_key.is_empty() {
                return Err(format!(
                    "remote.sessions entry {id}: name the session or its SSOT key, not both"
                ));
            }
            if !entry.session_key.is_empty() {
                let session = at(doc, &entry.session_key)
                    .and_then(Value::as_str)
                    .filter(|s| id_ok(s))
                    .ok_or_else(|| {
                        format!(
                            "remote.sessions entry {id}: {} is not a session id",
                            entry.session_key
                        )
                    })?;
                self.values
                    .insert(entry.session_key.clone(), session.to_owned());
            } else if !entry.session.is_empty() && !id_ok(&entry.session) {
                return Err(format!(
                    "remote.sessions entry {id}: session must be a session id"
                ));
            }
            for key in [&entry.account_key, &entry.console_key] {
                if !key.is_empty() {
                    self.values.insert(key.clone(), local_account(doc, key)?);
                }
            }
            if entry.account_key.is_empty()
                && (!entry.account_format.is_empty()
                    || !entry.console_key.is_empty()
                    || !entry.warning.is_empty())
            {
                return Err(format!(
                    "remote.sessions entry {id}: an account format, console or warning needs account_key"
                ));
            }
            if !entry.account_key.is_empty()
                && (!entry.account_format.contains("{account}")
                    || !template_ok(&entry.account_format, &["account", "host"])
                    || entry.account_format.contains(['@', ' ']))
            {
                return Err(format!(
                    "remote.sessions entry {id}: account_format must place {{account}} (and may place {{host}}); never a Microsoft account"
                ));
            }
            for text in [&entry.note, &entry.warning] {
                if !text.is_empty()
                    && (!printable(text) || !template_ok(text, &["account", "console", "host"]))
                {
                    return Err(format!(
                        "remote.sessions entry {id}: note and warning are printable templates of {{account}}, {{console}}, {{host}}"
                    ));
                }
            }
            if entry.warning.contains("{console}") && entry.console_key.is_empty() {
                return Err(format!(
                    "remote.sessions entry {id}: the warning names {{console}} but no console_key"
                ));
            }
        }
        Ok(())
    }

    fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn entry_label<'a>(&'a self, id: &'a str) -> &'a str {
        self.entry(id)
            .map(|entry| entry.label.as_str())
            .unwrap_or(id)
    }

    fn transport(&self, kind: Kind) -> Option<&Transport> {
        self.transports
            .iter()
            .find(|transport| transport.id == kind)
    }

    pub fn transport_label(&self, kind: Kind) -> &str {
        self.transport(kind)
            .map(|transport| transport.label.as_str())
            .unwrap_or(kind.as_str())
    }

    pub fn role_label<'a>(&'a self, id: &'a str) -> &'a str {
        self.roles
            .iter()
            .find(|role| role.id == id)
            .map(|role| role.label.as_str())
            .unwrap_or(id)
    }

    /// The local accounts the entries sign in as (account_key and console_key values): what a
    /// Windows host's inventory reports the PrincipalSource of.
    pub fn windows_accounts(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for entry in &self.entries {
            for key in [&entry.account_key, &entry.console_key] {
                if let Some(name) = self.values.get(key).filter(|_| !key.is_empty()) {
                    if !out.contains(name) {
                        out.push(name.clone());
                    }
                }
            }
        }
        out
    }

    /// Whether a host with these roles offers a Moonlight stream (the row a PIN pairs).
    pub fn pairs_moonlight(&self, roles: &[String]) -> bool {
        self.entries
            .iter()
            .any(|entry| self.offered(entry, Some(Kind::Sunshine), roles))
    }

    /// Delivery choices of the options entry, its first the default.
    pub fn delivery_choices(&self) -> Vec<Delivery> {
        self.entries
            .iter()
            .find(|entry| entry.kind == SessionType::Options)
            .map(|entry| entry.delivery.clone())
            .filter(|choices| !choices.is_empty())
            .unwrap_or_else(|| vec![Delivery::Both])
    }

    /// The report a host with these roles is judged by when it reported none of its own: the
    /// first role whose virtualization class has assumed hardware (MiOS-DEV's WSL guest, a
    /// Blade's bare metal). None = nothing is assumed (a hosted node, a Windows host).
    pub fn assumed_report(&self, roles: &[String]) -> Option<Report> {
        self.roles
            .iter()
            .filter(|role| roles.contains(&role.id))
            .flat_map(|role| &role.virtualization)
            .find_map(|virt| self.assumed.get(virt))
            .cloned()
    }

    /// Every role whose match rule holds; none = the default role.
    pub fn roles_for(&self, facts: &Facts) -> Vec<String> {
        let mut roles: Vec<String> = self
            .roles
            .iter()
            .filter(|role| {
                ((!role.tailscale_tag.is_empty() && facts.tags.contains(&role.tailscale_tag))
                    || role
                        .tailscale_tags
                        .iter()
                        .any(|tag| facts.tags.contains(tag)))
                    || (!facts.backend.is_empty()
                        && role.peer_backends.iter().any(|b| b == facts.backend))
                    || (!facts.os.is_empty()
                        && role
                            .tailscale_os
                            .iter()
                            .any(|os| os.eq_ignore_ascii_case(facts.os)))
                    || (facts
                        .virtualization
                        .is_some_and(|virt| role.virtualization.iter().any(|v| v == virt))
                        && role
                            .blade_markers
                            .is_none_or(|want| facts.blade_markers == Some(want)))
            })
            .map(|role| role.id.clone())
            .collect();
        if roles.is_empty() {
            roles.extend(
                self.roles
                    .iter()
                    .filter(|role| role.default)
                    .map(|role| role.id.clone()),
            );
        }
        roles
    }

    /// Display rank of a host: the position of its first role in [[remote.sessions.roles]], so
    /// the selector lists Blades, then Nodes, then hosted nodes, in the catalogue's order.
    pub fn rank(&self, roles: &[String]) -> usize {
        self.roles
            .iter()
            .position(|role| roles.contains(&role.id))
            .unwrap_or(self.roles.len())
    }

    /// One role of the host must offer both the entry and the transport: a host holding
    /// two roles never combines one role's session with another role's hardware.
    fn offered(&self, entry: &Entry, kind: Option<Kind>, roles: &[String]) -> bool {
        match kind {
            None => {
                entry.kind == SessionType::Options && entry.roles.iter().any(|r| roles.contains(r))
            }
            Some(kind) => {
                entry.transports.contains(&kind)
                    && self.transport(kind).is_some_and(|transport| {
                        transport.enabled
                            && entry
                                .roles
                                .iter()
                                .any(|r| roles.contains(r) && transport.roles.contains(r))
                    })
            }
        }
    }

    /// The entry and transport pairs a host with these roles offers, in catalogue order.
    pub fn offers(&self, roles: &[String], delivery: Delivery) -> Vec<Offer> {
        let mut out = Vec::new();
        for entry in &self.entries {
            if entry.kind == SessionType::Options {
                if self.offered(entry, None, roles) {
                    out.push(Offer {
                        entry: entry.id.clone(),
                        transport: None,
                    });
                }
                continue;
            }
            for kind in &entry.transports {
                if delivery.admits(*kind) && self.offered(entry, Some(*kind), roles) {
                    out.push(Offer {
                        entry: entry.id.clone(),
                        transport: Some(*kind),
                    });
                }
            }
        }
        out
    }

    fn app_port(&self, entry: &Entry, transport: &Transport) -> Option<u16> {
        // An entry's port overrides the port of a port-dialled transport (GNOME's RDP on
        // [ports].rdp_gnome, Windows RDP on the protocol default) and never gives a route-reached
        // one (the Guacamole browser stream) a port.
        let key = if transport.port.is_empty() {
            ""
        } else {
            entry.port.as_deref().unwrap_or(&transport.port)
        };
        if key.is_empty() {
            None
        } else {
            self.ports.get(key).copied()
        }
    }

    /// What `host`'s availability says about `entry` over `kind`: Err(reason) when the server
    /// behind the row cannot answer there; Ok(Some(port)) = the port a client app reaches that
    /// server on there. The server is the type map's transport on the row's [ports] key (a
    /// browser row: the key its Guacamole connection dials), or the stream's [streaming.hosts]
    /// surface. A Windows host's report judges its RDP rows -- and the browser rows its
    /// Guacamole connection dials over RDP -- on the port the selector's host reached there and
    /// on the account they sign in as (a local MiOS account, never a Microsoft one); its streams
    /// on their ports. A host with no availability, or a row nothing describes (a MiOS host's
    /// relayed browser stream), is not judged here.
    fn served(
        &self,
        entry: &Entry,
        kind: Kind,
        transport: &Transport,
        host: &Host,
    ) -> Result<Option<u16>, String> {
        let Some(report) = &host.availability else {
            return Ok(None);
        };
        if report.windows.is_some() && matches!(kind, Kind::Rdp | Kind::GuacamoleBrowser) {
            let key = match kind {
                Kind::Rdp if !transport.port.is_empty() => {
                    entry.port.clone().unwrap_or_else(|| transport.port.clone())
                }
                Kind::GuacamoleBrowser => self
                    .guacamole_ports
                    .get(&entry.id)
                    .cloned()
                    .unwrap_or_default(),
                _ => String::new(),
            };
            let account = self
                .values
                .get(&entry.account_key)
                .filter(|_| !entry.account_key.is_empty());
            return match report.windows_blocker(account.map(String::as_str), &key) {
                Some(reason) => Err(reason),
                None => Ok(None),
            };
        }
        let key = match kind {
            Kind::Sunshine | Kind::Steam => {
                return match report.stream(&transport.stream_host) {
                    Some(stream) if !stream.available => Err(stream
                        .reason
                        .clone()
                        .unwrap_or_else(|| format!("{} is closed here", transport.stream_host))),
                    _ => Ok(None),
                };
            }
            Kind::GuacamoleBrowser => {
                if transport
                    .relay_roles
                    .iter()
                    .any(|role| host.roles.contains(role))
                {
                    return Ok(None);
                }
                match self.guacamole_ports.get(&entry.id) {
                    Some(key) => key.clone(),
                    None => return Ok(None),
                }
            }
            Kind::Rdp | Kind::Vnc | Kind::Terminal => {
                if transport.port.is_empty() {
                    return Ok(None);
                }
                entry.port.clone().unwrap_or_else(|| transport.port.clone())
            }
            // A web app is no session type: the report judges it in its web_apps.
            Kind::CodeServer => {
                return match report.web_app(&transport.port) {
                    Some(app) if !app.available => Err(app
                        .reason
                        .clone()
                        .unwrap_or_else(|| format!("{} cannot serve it", app.name))),
                    Some(app) => Ok(Some(app.port)),
                    None => Ok(None),
                };
            }
        };
        if key.is_empty() {
            return Ok(None);
        }
        match report.transport(&entry.id, &key) {
            Some(served) if !served.available => Err(served
                .reason
                .clone()
                .unwrap_or_else(|| format!("{} cannot serve it", served.name))),
            Some(served) if kind != Kind::GuacamoleBrowser => Ok(Some(served.port)),
            _ => Ok(None),
        }
    }

    /// The address a client app dials: the host's own, else -- for a role with reach_via -- a
    /// mesh host of one of those roles, whose port forward reaches it, named in a note.
    fn app_reach(&self, host: &Host, mesh: &Mesh) -> Result<(String, Option<String>), String> {
        let error = match reach(host) {
            Ok(address) => return Ok((address, None)),
            Err(error) => error,
        };
        let via: Vec<&String> = self
            .roles
            .iter()
            .filter(|role| host.roles.contains(&role.id))
            .flat_map(|role| &role.reach_via)
            .collect();
        mesh.hosts
            .iter()
            .filter(|other| other.name != host.name && other.roles.iter().any(|r| via.contains(&r)))
            .find_map(|other| {
                reach(other).ok().map(|address| {
                    (
                        address,
                        Some(format!(
                            "Reached through the port forward of {} to {}.",
                            other.name, host.name
                        )),
                    )
                })
            })
            .ok_or(error)
    }

    /// Where a client's ssh reaches `host`'s sshd: the address and port its terminal row dials
    /// (a WSL guest's forwarded key, a reach_via port forward named in the note); None when the
    /// host offers no terminal or its sshd cannot answer there.
    fn ssh_reach(&self, host: &Host, mesh: &Mesh) -> Option<(String, u16, Option<String>)> {
        let transport = self
            .transport(Kind::Terminal)
            .filter(|t| t.enabled && !t.port.is_empty())?;
        let entry = self.entries.iter().find(|entry| {
            entry.kind == SessionType::Terminal
                && self.offered(entry, Some(Kind::Terminal), &host.roles)
        })?;
        let port = match self.served(entry, Kind::Terminal, transport, host) {
            Ok(Some(port)) => port,
            Ok(None) => self.app_port(entry, transport)?,
            Err(_) => return None,
        };
        let (address, via) = self.app_reach(host, mesh).ok()?;
        Some((address, port, via))
    }

    /// Resolve one offer for `host` to its launch target. `mesh.gateway` is this node: it serves
    /// the browser stream of a host holding one of the transport's relay roles.
    pub fn resolve(
        &self,
        entry_id: &str,
        kind: Option<Kind>,
        host: &Host,
        mesh: &Mesh,
    ) -> Result<Target, String> {
        let gateway = mesh.gateway;
        let entry = self
            .entry(entry_id)
            .ok_or_else(|| format!("no remote session entry {entry_id}"))?;
        if !self.offered(entry, kind, &host.roles) {
            return Err(format!(
                "{} is not offered on {} (roles: {})",
                entry.label,
                host.name,
                host.roles.join(", ")
            ));
        }
        let computer = computer_name(host);
        let value = |key: &str| self.values.get(key).cloned().unwrap_or_default();
        let account = (!entry.account_key.is_empty()).then(|| {
            entry
                .account_format
                .replace("{host}", &computer)
                .replace("{account}", &value(&entry.account_key))
        });
        let fill = |text: &str| -> Option<String> {
            (!text.is_empty()).then(|| {
                text.replace("{account}", account.as_deref().unwrap_or_default())
                    .replace("{console}", &value(&entry.console_key))
                    .replace("{host}", &computer)
            })
        };
        let mut target = Target {
            entry: entry.id.clone(),
            label: entry.label.clone(),
            transport: kind,
            host: host.name.clone(),
            session: if entry.session_key.is_empty() {
                (!entry.session.is_empty()).then(|| entry.session.clone())
            } else {
                Some(value(&entry.session_key))
            },
            // Only a client that signs in to the desktop server is told an account: a stream
            // shows the session as it is, and Guacamole's connection holds its own sign-in.
            account: account
                .clone()
                .filter(|_| matches!(kind, Some(Kind::Rdp | Kind::Vnc))),
            note: fill(&entry.note),
            warning: fill(&entry.warning),
            ..Target::default()
        };
        let Some(kind) = kind else {
            return Ok(target);
        };
        let transport = self
            .transport(kind)
            .ok_or_else(|| format!("transport {} is not declared", kind.as_str()))?;
        // A row whose server cannot answer on this host is unavailable, with the host's reason;
        // one that can is dialled on the port that server is reached on there (a WSL guest's
        // forwarded key).
        let port = match self.served(entry, kind, transport, host)? {
            Some(port) => Some(port),
            None => self.app_port(entry, transport),
        };
        let with_port = |reach: &str| match port {
            Some(port) => format!("{}:{port}", bracket(reach)),
            None => bracket(reach),
        };
        let mut dial = || -> Result<String, String> {
            let (address, via) = self.app_reach(host, mesh)?;
            if let Some(via) = via {
                target.note = Some(match target.note.take() {
                    Some(note) => format!("{note} {via}"),
                    None => via,
                });
            }
            Ok(address)
        };
        match kind {
            Kind::Rdp => {
                let full = with_port(&dial()?);
                target.rdp_file = Some(rdp_file(&full, account.as_deref(), &transport.settings));
                target.app = Some(rdp_uri(&full, account.as_deref(), &transport.settings));
                target.service = self.service_address(entry, transport, host);
            }
            Kind::Vnc => {
                let user = account
                    .as_deref()
                    .map(|a| format!("{}@", encode(a)))
                    .unwrap_or_default();
                target.app = Some(format!("vnc://{user}{}", with_port(&dial()?)));
            }
            Kind::Sunshine | Kind::Steam => {
                // The streaming launch hint ([streaming.hosts.*]), filled for this host: the URI
                // for the client's default app, launch_cli for a local seat, launch_help for a
                // remote terminal. {host} is the address a client dials where the hint dials one
                // (moonlight://<host>:<port>/Desktop); a steam:// hint names none, so its help
                // names the computer.
                let launch = self
                    .streams
                    .get(&transport.stream_host)
                    .ok_or_else(|| format!("transport {} has no launch hint", kind.as_str()))?;
                let dials = launch.uri.contains("{host}")
                    || launch.cli.iter().any(|a| a.contains("{host}"));
                let host_text = if dials {
                    bracket(&dial()?)
                } else {
                    computer.clone()
                };
                let (uri, cli, help) = launch.filled(&host_text);
                target.endpoint = launch
                    .port
                    .as_ref()
                    .filter(|_| dials)
                    .map(|(_, port)| format!("{host_text}:{port}"));
                target.application = uri
                    .split_once("://")
                    .filter(|_| launch.scheme() == "moonlight")
                    .and_then(|(_, rest)| rest.split_once('/'))
                    .map(|(_, app)| app.trim_matches('/').to_owned())
                    .filter(|app| !app.is_empty());
                target.app = Some(uri);
                target.launch = Some(cli);
                target.help = (!help.is_empty()).then_some(help);
            }
            Kind::GuacamoleBrowser => {
                let relayed = transport
                    .relay_roles
                    .iter()
                    .any(|role| host.roles.contains(role));
                let server = if relayed {
                    let gateway = gateway.ok_or_else(|| {
                        format!("{} has no browser-stream server of its own", host.name)
                    })?;
                    if !gateway.roles.iter().any(|role| {
                        transport.roles.contains(role) && !transport.relay_roles.contains(role)
                    }) {
                        return Err(format!(
                            "this node ({}) serves no browser stream to relay {}",
                            gateway.name, host.name
                        ));
                    }
                    target.note = Some(format!(
                        "{}Guacamole on {} opens {computer}; its connection holds the sign-in.",
                        target.note.map(|n| format!("{n} ")).unwrap_or_default(),
                        gateway.name
                    ));
                    gateway
                } else {
                    host
                };
                target.browser = Some(self.guacamole_url(&entry.id, host, server)?);
            }
            Kind::Terminal => {
                if let Some(port) = port {
                    let address = dial()?;
                    target.app = Some(format!("ssh://{}:{port}", bracket(&address)));
                }
                // The web terminal is optional beside ssh: a disabled route only drops it.
                target.browser = self.browser_url(transport, host).ok();
            }
            Kind::CodeServer => {
                // code-server asks for its own login: the target carries none. Its tailnet URL is
                // the serve route on the host's MagicDNS name while that route is on; beside it,
                // and alone while it is off, an ssh port forward over the host's terminal
                // transport opens the loopback listener on the client's own localhost. A WSL
                // guest runs no `tailscale serve` ([tailscale.serve]): it has the tunnel only.
                let wsl_guest = host
                    .availability
                    .as_ref()
                    .is_some_and(|report| report.host.wsl);
                target.browser = if wsl_guest {
                    None
                } else {
                    self.browser_url(transport, host).ok()
                };
                let loopback = self.loopback.clone().unwrap_or_default();
                let remote_port = self
                    .app_port(entry, transport)
                    .filter(|_| !loopback.is_empty());
                if let Some(port) = remote_port {
                    if let Some((address, ssh_port, via)) = self.ssh_reach(host, mesh) {
                        let user = account
                            .as_deref()
                            .map(|account| format!("{account}@"))
                            .unwrap_or_default();
                        target.tunnel = Some(format!(
                            "ssh -L {port}:{}:{port} -p {ssh_port} {user}{address}",
                            bracket(&loopback)
                        ));
                        target.local = Some(format!("http://localhost:{port}/"));
                        if let Some(via) = via {
                            target.note = Some(match target.note.take() {
                                Some(note) => format!("{note} {via}"),
                                None => via,
                            });
                        }
                    }
                }
                if target.browser.is_none() && target.tunnel.is_none() {
                    return Err(format!(
                        "{} on {} has no tailnet URL (it needs [tailscale.serve.routes.{}] on and a MagicDNS name) and no ssh path to its loopback listener",
                        entry.label, host.name, transport.route
                    ));
                }
                if let Some(url) = target.browser.as_ref().or(target.local.as_ref()) {
                    if !transport.client_command.is_empty() {
                        target.client = Some(transport.client_command.replace("{url}", url));
                        target.client_label = Some(transport.client_label.clone());
                    }
                }
            }
        }
        Ok(target)
    }

    /// The Guacamole client URL of connection `<session>@<host label>` as `server`'s Guacamole
    /// serves it: on the Tailscale Service carrying [guacamole].serve_route when one is enabled
    /// (https://<service>.<tailnet>), else on that route of the server's own MagicDNS name. The id
    /// and URL are render-guacamole's (the shared helpers), so the row opens that connection.
    fn guacamole_url(&self, session: &str, host: &Host, server: &Host) -> Result<String, String> {
        let g = self
            .guacamole
            .as_ref()
            .ok_or("the browser stream has no [guacamole]")?;
        let name = server.dns_name.trim_end_matches('.');
        let origin = match &g.service {
            Some(service) => {
                let suffix = name
                    .split_once('.')
                    .map(|(_, suffix)| suffix)
                    .filter(|suffix| !suffix.is_empty() && host_ok(suffix))
                    .ok_or_else(|| {
                        format!(
                            "{} has no MagicDNS name to find the tailnet's svc:{service}",
                            server.name
                        )
                    })?;
                match g.https_port {
                    Some(443) | None => format!("https://{service}.{suffix}"),
                    Some(port) => format!("https://{service}.{suffix}:{port}"),
                }
            }
            None => {
                let route = self
                    .routes
                    .get(&g.route)
                    .ok_or_else(|| format!("[tailscale.serve.routes.{}] is unknown", g.route))?;
                // Guacamole's own route off (the owner's choice: only behind the Portal's sign-in):
                // the server's Portal serves it through its proxy, on the Portal's route.
                let portal = g
                    .portal
                    .as_ref()
                    .and_then(|p| self.routes.get(&p.route).map(|r| (p, r)))
                    .filter(|(_, r)| r.enabled);
                if !route.enabled && portal.is_none() {
                    return Err(format!(
                        "the browser stream needs [tailscale.serve.routes.{}] (or the Tailscale Service carrying it, or the Portal's route [guacamole].portal_route) enabled",
                        g.route
                    ));
                }
                if name.is_empty() || !host_ok(name) {
                    return Err(format!(
                        "{} has no MagicDNS name for its tailnet HTTPS certificate",
                        server.name
                    ));
                }
                match portal.filter(|_| !route.enabled) {
                    Some((p, r)) => format!(
                        "https://{name}{}{}{}/{}",
                        if r.port == 443 {
                            String::new()
                        } else {
                            format!(":{}", r.port)
                        },
                        r.path.trim_end_matches('/'),
                        p.prefix,
                        p.port
                    ),
                    None => format!("https://{name}:{}", route.port),
                }
            }
        };
        // The host as Guacamole labels it: its tailnet HostName (its own render's self label).
        let label = [
            host.host_name.as_str(),
            host.dns_name.split('.').next().unwrap_or_default(),
            host.name.as_str(),
        ]
        .into_iter()
        .map(host_label)
        .find(|label| !label.is_empty())
        .ok_or_else(|| format!("{} has no name Guacamole labels", host.name))?;
        let id = connection_id(session, &label);
        Ok(format!(
            "{origin}{}",
            client_path(&g.url_path, &id, &g.data_source)
        ))
    }

    /// `<service>.<tailnet>:<port>` of the enabled Tailscale Service that carries the server of
    /// this row (its [ports] key), on `host`'s tailnet; None when no service carries it.
    fn service_address(&self, entry: &Entry, transport: &Transport, host: &Host) -> Option<String> {
        let key = if transport.port.is_empty() {
            return None;
        } else {
            entry.port.as_deref().unwrap_or(&transport.port)
        };
        let label = self.services.get(key)?;
        let port = self.ports.get(key)?;
        let suffix = host
            .dns_name
            .trim_end_matches('.')
            .split_once('.')
            .map(|(_, suffix)| suffix)
            .filter(|suffix| !suffix.is_empty() && host_ok(suffix))?;
        Some(format!("{label}.{suffix}:{port}"))
    }

    fn browser_url(&self, transport: &Transport, server: &Host) -> Result<String, String> {
        let route = self
            .routes
            .get(&transport.route)
            .ok_or_else(|| format!("transport {} has no route", transport.id.as_str()))?;
        if !route.enabled {
            return Err(format!(
                "the browser stream needs [tailscale.serve.routes.{}] enabled",
                transport.route
            ));
        }
        let name = server.dns_name.trim_end_matches('.');
        if name.is_empty() || !host_ok(name) {
            return Err(format!(
                "{} has no MagicDNS name for its tailnet HTTPS certificate",
                server.name
            ));
        }
        Ok(format!(
            "https://{name}:{}{}/{}",
            route.port,
            route.path.trim_end_matches('/'),
            transport.path.trim_start_matches('/')
        ))
    }
}

/// [ports] key -> the first enabled [tailscale.services.<label>] (label order) whose routes lead
/// to it ([tailscale.serve.routes.<route>].upstream), while [tailscale.services].enabled.
fn services_by_port(doc: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    if at(doc, "tailscale.services.enabled").and_then(Value::as_bool) != Some(true) {
        return out;
    }
    let Some(services) = at(doc, "tailscale.services").and_then(Value::as_table) else {
        return out;
    };
    for (label, svc) in services {
        if !id_ok(label) || svc.get("enabled").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        for route in svc
            .get("routes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(upstream) =
                at(doc, &format!("tailscale.serve.routes.{route}.upstream")).and_then(Value::as_str)
            {
                out.entry(upstream.to_owned())
                    .or_insert_with(|| label.clone());
            }
        }
    }
    out
}

fn computer_name(host: &Host) -> String {
    [
        host.host_name.as_str(),
        host.dns_name.split('.').next().unwrap_or_default(),
        host.name.as_str(),
    ]
    .into_iter()
    .find(|name| !name.is_empty() && host_ok(name) && !name.contains(['.', ':']))
    .unwrap_or_default()
    .to_owned()
}

fn host_ok(name: &str) -> bool {
    name.len() <= 253
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:%".contains(&b))
        && !name.starts_with(['-', '.'])
}

/// The address a remote client dials: the MagicDNS name, else the tailnet/configured address.
fn reach(host: &Host) -> Result<String, String> {
    let name = host.dns_name.trim_end_matches('.');
    let candidate = if name.is_empty() {
        host.address.as_str()
    } else {
        name
    };
    let local = candidate.eq_ignore_ascii_case("localhost")
        || candidate
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified());
    if candidate.is_empty() || !host_ok(candidate) || local {
        return Err(format!(
            "{} has no tailnet address a remote client can reach",
            host.name
        ));
    }
    Ok(candidate.to_owned())
}

fn bracket(host: &str) -> String {
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

/// Percent-encode all but RFC 3986 unreserved characters and ':' (kept as rdp:// type separators).
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~:".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn rdp_lines(full: &str, account: Option<&str>, settings: &[String]) -> Vec<String> {
    let mut lines = vec![format!("full address:s:{full}")];
    if let Some(account) = account {
        lines.push(format!("username:s:{account}"));
    }
    lines.extend(settings.iter().cloned());
    lines
}

/// A .rdp file: address, account name and catalogue settings; the client prompts for the password.
fn rdp_file(full: &str, account: Option<&str>, settings: &[String]) -> String {
    let mut text = rdp_lines(full, account, settings).join("\r\n");
    text.push_str("\r\n");
    text
}

/// The Remote Desktop URI scheme: rdp://name=type:value&... with each name and value encoded.
fn rdp_uri(full: &str, account: Option<&str>, settings: &[String]) -> String {
    let params: Vec<String> = rdp_lines(full, account, settings)
        .iter()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ':');
            Some(format!(
                "{}={}:{}",
                encode(parts.next()?),
                parts.next()?,
                encode(parts.next()?)
            ))
        })
        .collect();
    format!("rdp://{}", params.join("&"))
}

#[derive(clap::ValueEnum, Clone, Copy, Debug)]
pub enum Format {
    Json,
    Rdp,
    Uri,
    Url,
}

#[derive(clap::Subcommand, Debug, Clone)]
pub enum Action {
    /// Print the validated [remote.sessions] catalogue as JSON (exit 1 when it is invalid).
    Catalogue {
        #[arg(long, default_value = "/")]
        root: PathBuf,
    },
    /// Resolve one entry and transport on a host to its credential-free launch target.
    // Boxed: its arguments would make every Action (and miosd's Commands) that large.
    Resolve(Box<ResolveArgs>),
}

/// `miosd remote-session resolve`: the host, its roles and the mesh hosts that reach it.
#[derive(clap::Args, Debug, Clone)]
pub struct ResolveArgs {
    #[arg(long, default_value = "/")]
    root: PathBuf,
    #[arg(long)]
    entry: String,
    #[arg(long, value_enum)]
    transport: Option<Kind>,
    /// The host's selector name.
    #[arg(long)]
    host: String,
    #[arg(long, default_value = "")]
    host_name: String,
    #[arg(long, default_value = "")]
    dns_name: String,
    #[arg(long, default_value = "")]
    address: String,
    /// Host roles; none given = derive them from --tag, --os and --backend, or, with none of those either, for this
    /// node (named by its tailnet name, its MagicDNS name or its OS hostname) from its own tags, virtualization and
    /// Blade markers.
    #[arg(long = "role")]
    roles: Vec<String>,
    #[arg(long = "tag")]
    tags: Vec<String>,
    #[arg(long, default_value = "")]
    os: String,
    #[arg(long, default_value = "")]
    backend: String,
    /// This node, which relays browser streams of hosts that serve none.
    #[arg(long, default_value = "")]
    gateway_name: String,
    #[arg(long, default_value = "")]
    gateway_dns_name: String,
    #[arg(long = "gateway-role")]
    gateway_roles: Vec<String>,
    /// A mesh host whose port forward reaches a host without a tailnet address of its own.
    #[arg(long, default_value = "")]
    via_name: String,
    #[arg(long, default_value = "")]
    via_dns_name: String,
    #[arg(long, default_value = "")]
    via_address: String,
    #[arg(long = "via-role")]
    via_roles: Vec<String>,
    #[arg(long, value_enum, default_value = "json")]
    format: Format,
}

/// What this node knows of itself: its tailnet names and tags (its own tailscaled), its virtualization and its Blade
/// markers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThisNode {
    pub host_name: String,
    pub dns_name: String,
    pub tags: Vec<String>,
    pub virtualization: String,
    pub blade_markers: bool,
}

impl ThisNode {
    /// Whether `host` names this node: its tailnet HostName, the first label of its MagicDNS name, or its OS hostname.
    pub fn is(&self, host: &str, os_hostname: &str) -> bool {
        let host = host.trim().trim_end_matches('.');
        !host.is_empty()
            && [
                self.host_name.as_str(),
                self.dns_name.trim_end_matches('.'),
                self.dns_name.split('.').next().unwrap_or_default(),
                os_hostname.trim(),
            ]
            .iter()
            .any(|name| !name.is_empty() && name.eq_ignore_ascii_case(host))
    }

    pub fn roles(&self, catalogue: &Catalogue) -> Vec<String> {
        catalogue.roles_for(&Facts {
            tags: &self.tags,
            virtualization: Some(self.virtualization.as_str()).filter(|v| !v.is_empty()),
            blade_markers: Some(self.blade_markers),
            ..Facts::default()
        })
    }
}

fn this_node(root: &std::path::Path) -> ThisNode {
    let virtualization = crate::sessions::detect_virtualization();
    let view = mios_resolver::resolve_merged(Some(root), false)
        .map_err(|e| e.to_string())
        .and_then(|doc| {
            mios_service_core::tailnet::Settings::from_doc(&doc, virtualization == "wsl")
        })
        .map(|settings| mios_service_core::tailnet::View::discover(&settings))
        .ok();
    let me = view.as_ref().and_then(|v| v.own());
    let text = |key: &str| {
        me.and_then(|node| node.get(key))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    ThisNode {
        host_name: text("HostName"),
        dns_name: text("DNSName").trim_end_matches('.').to_owned(),
        tags: me
            .and_then(|node| node.get("Tags"))
            .and_then(|tags| tags.as_array())
            .map(|tags| {
                tags.iter()
                    .filter_map(|t| t.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        virtualization,
        blade_markers: crate::sessions::blade_markers(root),
    }
}

fn load(root: &std::path::Path) -> Result<Catalogue, String> {
    let doc = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    Catalogue::from_doc(&doc)?
        .ok_or_else(|| "remote sessions are disabled ([remote.sessions].enabled)".into())
}

pub fn run(action: Action) -> Result<(), String> {
    match action {
        Action::Catalogue { root } => {
            let catalogue = load(&root)?;
            let out = serde_json::json!({
                "title": catalogue.title,
                "roles": catalogue.roles,
                "transports": catalogue.transports,
                "entries": catalogue.entries,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        Action::Resolve(args) => {
            let ResolveArgs {
                root,
                entry,
                transport,
                host,
                host_name,
                dns_name,
                address,
                roles,
                tags,
                os,
                backend,
                gateway_name,
                gateway_dns_name,
                gateway_roles,
                via_name,
                via_dns_name,
                via_address,
                via_roles,
                format,
            } = *args;
            let catalogue = load(&root)?;
            let (mut host_name, mut dns_name) = (host_name, dns_name);
            // A host named with no facts at all may be this node: it then holds the roles it gives itself.
            let me = (roles.is_empty() && tags.is_empty() && os.is_empty() && backend.is_empty())
                .then(|| this_node(&root))
                .filter(|me| {
                    let os_hostname =
                        std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
                    me.is(&host, &os_hostname)
                });
            let roles = if !roles.is_empty() {
                roles
            } else if let Some(me) = &me {
                if host_name.is_empty() {
                    host_name.clone_from(&me.host_name);
                }
                if dns_name.is_empty() {
                    dns_name.clone_from(&me.dns_name);
                }
                me.roles(&catalogue)
            } else {
                catalogue.roles_for(&Facts {
                    tags: &tags,
                    os: &os,
                    backend: &backend,
                    virtualization: None,
                    blade_markers: None,
                })
            };
            // Nobody probed this host here: it is judged on its roles' assumed hardware, as the
            // selector judges a peer that reports no availability of its own.
            let availability = catalogue.assumed_report(&roles);
            let host = Host {
                name: host,
                host_name,
                dns_name,
                address,
                roles,
                availability,
            };
            let gateway = (!gateway_name.is_empty()).then(|| Host {
                name: gateway_name,
                dns_name: gateway_dns_name,
                roles: gateway_roles,
                ..Host::default()
            });
            let via: Vec<Host> = (!via_name.is_empty())
                .then(|| Host {
                    name: via_name,
                    dns_name: via_dns_name,
                    address: via_address,
                    roles: via_roles,
                    ..Host::default()
                })
                .into_iter()
                .collect();
            let mesh = Mesh {
                gateway: gateway.as_ref(),
                hosts: &via,
            };
            let target = catalogue.resolve(&entry, transport, &host, &mesh)?;
            let text = match format {
                Format::Json => serde_json::to_string_pretty(&target).map_err(|e| e.to_string())?,
                Format::Rdp => target
                    .rdp_file
                    .clone()
                    .ok_or("this target has no .rdp file")?,
                Format::Uri => target.app.clone().ok_or("this target has no app URI")?,
                Format::Url => target
                    .browser
                    .clone()
                    .ok_or("this target has no browser URL")?,
            };
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    const SECRET: &str = "fixture-secret-never-in-a-target";

    fn fixture() -> String {
        format!(
            r#"
[identity]
username = "user"
admin_username = "admin"
default_password = "{SECRET}"
admin_password = "{SECRET}"

[desktop.greeter]
default_session = "hyprland"

[ports]
ssh = 8100
rdp = 8300
guacamole_web = 8220
ttyd_bash = 8310
tailnet_https = 443
sunshine = 47989

[streaming.hosts.mios-sunshine]
launch_uri = "moonlight://{{host}}:{{port}}/Desktop"
launch_cli = "moonlight stream {{host}}:{{port}} Desktop"
launch_port = "sunshine"
launch_help = "Pair {{host}}:{{port}} in Moonlight."

[streaming.hosts.mios-steam-remote-play]
launch_uri = "steam://open/bigpicture"
launch_cli = "steam steam://open/bigpicture"
launch_help = "Sign in to the same Steam account on {{host}}."

[tailscale.services]
host_tags = ["tag:mios-blade", "tag:mios-full", "tag:mios-dev"]

[tailscale.serve.routes.guacamole]
enabled = true
proto = "https"
upstream = "guacamole_web"

[tailscale.serve.routes.ttyd_bash]
enabled = false
proto = "https"
path = "/"
upstream = "ttyd_bash"

[remote.sessions]
enabled = true
title = "Remote sessions"

[[remote.sessions.roles]]
id = "blade"
label = "MiOS Blade"
tailscale_tag = "tag:mios-blade"
tailscale_tags = ["tag:mios-full"]
virtualization = ["none"]
owns_display = true

[[remote.sessions.roles]]
id = "dev"
label = "MiOS-DEV"
tailscale_tag = "tag:mios-dev"
virtualization = ["wsl"]
reach_via = ["windows"]

[[remote.sessions.roles]]
id = "node"
label = "Hosted node"
default = true

[[remote.sessions.roles]]
id = "windows"
label = "Windows host"
peer_backends = ["windows-interop", "native-windows"]
tailscale_os = ["windows"]
owns_display = true

[[remote.sessions.transports]]
id = "rdp"
label = "RDP"
roles = ["blade", "dev", "windows"]
port = "rdp"
settings = ["screen mode id:i:2", "prompt for credentials:i:1"]

[[remote.sessions.transports]]
id = "vnc"
label = "VNC"
enabled = false
roles = ["blade", "dev"]

[[remote.sessions.transports]]
id = "sunshine"
label = "Sunshine"
roles = ["blade", "windows"]
stream_host = "mios-sunshine"

[[remote.sessions.transports]]
id = "steam"
label = "Steam"
roles = ["blade", "windows"]
stream_host = "mios-steam-remote-play"

[[remote.sessions.transports]]
id = "guacamole-browser"
label = "Browser stream"
roles = ["blade", "dev", "windows"]
relay_roles = ["windows"]

[guacamole]
serve_route = "guacamole"
url_path = "/guacamole"
data_source = "default"

[[remote.sessions.transports]]
id = "terminal"
label = "Terminal"
roles = ["blade", "dev", "node", "windows"]
port = "ssh"
route = "ttyd_bash"

[[remote.sessions.entries]]
id = "mios"
label = "MiOS desktop"
type = "graphical"
session_key = "desktop.greeter.default_session"
roles = ["blade", "dev"]
transports = ["rdp", "sunshine", "steam", "guacamole-browser", "vnc"]

[[remote.sessions.entries]]
id = "gnome"
label = "GNOME"
type = "graphical"
session = "gnome"
roles = ["blade", "dev"]
transports = ["rdp", "guacamole-browser"]

[[remote.sessions.entries]]
id = "tmux-os"
label = "MiOS-Tmux"
type = "terminal"
roles = ["blade", "dev", "node", "windows"]
transports = ["terminal"]

[[remote.sessions.entries]]
id = "windows"
label = "Windows desktop (console user)"
type = "graphical"
roles = ["windows"]
transports = ["sunshine", "steam", "guacamole-browser", "rdp"]
port = ""
account_key = "identity.username"
account_format = "{{host}}\\{{account}}"
note = "The live console session of {{account}} on {{host}}."

[[remote.sessions.entries]]
id = "windows-admin"
label = "Windows RDP as another user"
type = "graphical"
roles = ["windows"]
transports = ["rdp", "guacamole-browser"]
port = ""
account_key = "identity.admin_username"
account_format = ".\\{{account}}"
console_key = "identity.username"
warning = "Signing in as {{account}} disconnects the console session of {{console}} on {{host}}."

[[remote.sessions.entries]]
id = "options"
label = "Options"
type = "options"
roles = ["blade", "dev", "node", "windows"]
delivery = ["both", "app", "browser"]
"#
        )
    }

    fn doc(text: &str) -> Value {
        text.parse().unwrap()
    }

    fn catalogue() -> Catalogue {
        Catalogue::from_doc(&doc(&fixture())).unwrap().unwrap()
    }

    fn host(name: &str, roles: &[&str]) -> Host {
        Host {
            name: name.into(),
            host_name: name.into(),
            dns_name: format!("{name}.tailnet.ts.net."),
            address: "100.64.0.108".into(),
            roles: roles.iter().map(|r| (*r).to_owned()).collect(),
            availability: None,
        }
    }

    fn broken(from: &str, to: &str) -> String {
        let text = fixture();
        assert!(text.contains(from), "fixture lacks {from}");
        Catalogue::from_doc(&doc(&text.replacen(from, to, 1))).unwrap_err()
    }

    #[test]
    fn catalogue_parses_the_vendor_shape_in_order() {
        let c = catalogue();
        assert_eq!(c.title, "Remote sessions");
        let ids: Vec<_> = c.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "mios",
                "gnome",
                "tmux-os",
                "windows",
                "windows-admin",
                "options"
            ]
        );
        assert_eq!(
            c.delivery_choices(),
            [Delivery::Both, Delivery::App, Delivery::Browser]
        );
        assert_eq!(c.ports.get("rdp"), Some(&8300));
        assert_eq!(
            c.values.get("identity.admin_username").map(String::as_str),
            Some("admin")
        );
    }

    #[test]
    fn absent_or_disabled_catalogue_is_none_and_malformed_enabled_fails() {
        assert!(Catalogue::from_doc(&doc("[ports]\nrdp = 1"))
            .unwrap()
            .is_none());
        let off = fixture().replacen("enabled = true\ntitle", "enabled = false\ntitle", 1);
        assert!(Catalogue::from_doc(&doc(&off)).unwrap().is_none());
        assert!(broken("enabled = true\ntitle", "enabled = 'yes'\ntitle").contains("boolean"));
    }

    #[test]
    fn catalogue_rejects_unknown_references_and_literal_free_violations() {
        assert!(broken("port = \"rdp\"", "port = \"nope\"").contains("[ports].nope"));
        assert!(
            broken("serve_route = \"guacamole\"", "serve_route = \"absent\"").contains("absent")
        );
        // The browser stream's route and path are [guacamole]'s: a copy on the transport is refused.
        assert!(broken(
            "relay_roles = [\"windows\"]",
            "relay_roles = [\"windows\"]\nroute = \"guacamole\""
        )
        .contains("[guacamole]'s"));
        assert!(broken(
            "roles = [\"blade\", \"dev\"]\ntransports = [\"rdp\", \"guacamole-browser\"]",
            "roles = [\"blade\", \"lab\"]\ntransports = [\"rdp\", \"guacamole-browser\"]"
        )
        .contains("roles"));
        assert!(broken(
            "transports = [\"rdp\", \"guacamole-browser\"]",
            "transports = [\"rdp\", \"terminal\"]"
        )
        .contains("graphical"));
        assert!(broken(
            "tailscale_tag = \"tag:mios-dev\"",
            "tailscale_tag = \"tag:other\""
        )
        .contains("host_tags"));
        assert!(broken("default = true", "default = false").contains("default role"));
        assert!(broken("id = \"vnc\"", "id = \"rdp\"").contains("duplicate"));
        assert!(broken("label = \"VNC\"", "label = \"VNC\"\nbogus = 1").contains("bogus"));
        assert!(broken(
            "session_key = \"desktop.greeter.default_session\"",
            "session_key = \"desktop.greeter.missing\""
        )
        .contains("session id"));
    }

    #[test]
    fn display_streams_are_unclaimable_by_roles_without_hardware() {
        // The Blade owns the hardware: a guest role can never list a GPU-encoded stream.
        let error = broken(
            "id = \"sunshine\"\nlabel = \"Sunshine\"\nroles = [\"blade\", \"windows\"]",
            "id = \"sunshine\"\nlabel = \"Sunshine\"\nroles = [\"blade\", \"dev\"]",
        );
        assert!(
            error.contains("dev") && error.contains("Blade owns the hardware"),
            "{error}"
        );
        let error = broken(
            "stream_host = \"mios-steam-remote-play\"",
            "stream_host = \"mios-steam-remote-play\"\nrelay_roles = [\"node\"]",
        );
        assert!(error.contains("relay"), "{error}");
    }

    #[test]
    fn rdp_settings_and_accounts_never_carry_credentials() {
        assert!(
            broken("\"prompt for credentials:i:1\"", "\"password 51:b:00ff\"")
                .contains("credentials")
        );
        assert!(broken(
            "\"prompt for credentials:i:1\"",
            "\"ClearTextPassword:s:x\""
        )
        .contains("credentials"));
        assert!(
            broken("\"prompt for credentials:i:1\"", "\"username:s:x\"").contains("credentials")
        );
        let microsoft = fixture().replacen(
            "admin_username = \"admin\"",
            "admin_username = \"someone@outlook.com\"",
            1,
        );
        let error = Catalogue::from_doc(&doc(&microsoft)).unwrap_err();
        assert!(error.contains("Microsoft account"), "{error}");
        assert!(broken(
            "account_format = \".\\\\{account}\"",
            "account_format = \"{account}@example.com\""
        )
        .contains("account_format"));
    }

    #[test]
    fn a_host_named_without_facts_is_this_node_with_the_roles_it_gives_itself() {
        let c = catalogue();
        // The B550: its tailnet name, its MagicDNS name and its OS hostname differ.
        let me = ThisNode {
            host_name: "mios-b550".into(),
            dns_name: "mios-b550.tailnet.ts.net".into(),
            tags: vec!["tag:mios-blade".into()],
            virtualization: "none".into(),
            blade_markers: true,
        };
        for name in [
            "mios-b550",
            "MIOS-B550",
            "mios-b550.tailnet.ts.net",
            "mios-b550.tailnet.ts.net.",
            "mios-4ae60",
        ] {
            assert!(me.is(name, "mios-4ae60\n"), "{name}");
        }
        assert!(!me.is("mios-x570", "mios-4ae60"));
        assert!(!me.is("", ""));
        assert_eq!(me.roles(&c), ["blade"]);
        let host = Host {
            name: "mios-b550".into(),
            roles: me.roles(&c),
            ..host("mios-b550", &[])
        };
        let offered = |h: &Host| {
            c.resolve("mios", Some(Kind::Rdp), h, &Mesh::default())
                .err()
                .is_none_or(|e| !e.contains("is not offered"))
        };
        assert!(offered(&host));
        // Without its own facts the host would be judged on the default role and offer no desktop.
        let unknown = Host {
            roles: c.roles_for(&Facts::default()),
            ..host.clone()
        };
        assert_eq!(unknown.roles, ["node"]);
        assert!(!offered(&unknown));
        // Untagged bare metal with Blade markers is a Blade too.
        let untagged = ThisNode {
            tags: Vec::new(),
            ..me
        };
        assert_eq!(untagged.roles(&c), ["blade"]);
    }

    #[test]
    fn blade_markers_split_bare_metal_into_blades_and_nodes_and_rank_follows_the_catalogue() {
        let mut c = catalogue();
        let blade = c
            .roles
            .iter()
            .position(|r| r.id == "blade")
            .expect("blade role");
        c.roles[blade].blade_markers = Some(true);
        let mut device = c.roles[blade].clone();
        device.id = "device".into();
        device.label = "MiOS Node".into();
        device.tailscale_tag.clear();
        device.tailscale_tags.clear();
        device.blade_markers = Some(false);
        c.roles.insert(blade + 1, device);
        let metal = |markers| Facts {
            virtualization: Some("none"),
            blade_markers: Some(markers),
            ..Facts::default()
        };
        assert_eq!(c.roles_for(&metal(true)), ["blade"]);
        assert_eq!(c.roles_for(&metal(false)), ["device"]);
        // A peer's markers are never known: bare-metal roles do not match on them.
        let peer = Facts {
            virtualization: Some("none"),
            ..Facts::default()
        };
        assert!(!c
            .roles_for(&peer)
            .iter()
            .any(|r| r == "blade" || r == "device"));
        assert_eq!(c.rank(&["blade".to_owned()]), blade);
        assert_eq!(c.rank(&["device".to_owned()]), blade + 1);
        let node = c
            .roles
            .iter()
            .position(|r| r.id == "node")
            .expect("node role");
        assert_eq!(
            c.rank(&["node".to_owned(), "blade".to_owned()]),
            blade.min(node)
        );
        assert_eq!(c.rank(&[]), c.roles.len());
    }

    #[test]
    fn roles_come_from_tags_backends_os_and_local_virtualization_else_the_default() {
        let c = catalogue();
        let tags = vec!["tag:mios-blade".to_owned()];
        assert_eq!(
            c.roles_for(&Facts {
                tags: &tags,
                ..Facts::default()
            }),
            ["blade"]
        );
        let full_tags = vec!["tag:mios-full".to_owned()];
        assert_eq!(
            c.roles_for(&Facts {
                tags: &full_tags,
                ..Facts::default()
            }),
            ["blade"]
        );
        let unknown_tags = vec!["tag:other".to_owned()];
        assert_eq!(
            c.roles_for(&Facts {
                tags: &unknown_tags,
                ..Facts::default()
            }),
            ["node"]
        );
        assert_eq!(
            c.roles_for(&Facts {
                backend: "native-windows",
                ..Facts::default()
            }),
            ["windows"]
        );
        assert_eq!(
            c.roles_for(&Facts {
                os: "Windows",
                ..Facts::default()
            }),
            ["windows"]
        );
        assert_eq!(
            c.roles_for(&Facts {
                virtualization: Some("wsl"),
                ..Facts::default()
            }),
            ["dev"]
        );
        assert_eq!(
            c.roles_for(&Facts {
                virtualization: Some("none"),
                ..Facts::default()
            }),
            ["blade"]
        );
        assert_eq!(
            c.roles_for(&Facts {
                virtualization: Some("kvm"),
                ..Facts::default()
            }),
            ["node"]
        );
        assert_eq!(c.roles_for(&Facts::default()), ["node"]);
    }

    #[test]
    fn role_gating_keeps_hardware_streams_on_hardware_owners() {
        let c = catalogue();
        let pairs = |roles: &[&str], delivery| -> Vec<(String, Option<Kind>)> {
            let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
            c.offers(&roles, delivery)
                .into_iter()
                .map(|o| (o.entry, o.transport))
                .collect()
        };
        let blade = pairs(&["blade"], Delivery::Both);
        assert!(blade.contains(&("mios".into(), Some(Kind::Sunshine))));
        assert!(blade.contains(&("mios".into(), Some(Kind::Steam))));
        assert!(blade.contains(&("gnome".into(), Some(Kind::Rdp))));
        assert!(!blade.iter().any(|(e, _)| e.starts_with("windows")));
        // Disabled transports are never offered.
        assert!(!blade.iter().any(|(_, k)| *k == Some(Kind::Vnc)));
        let dev = pairs(&["dev"], Delivery::Both);
        assert!(dev.contains(&("mios".into(), Some(Kind::Rdp))));
        assert!(dev.contains(&("gnome".into(), Some(Kind::GuacamoleBrowser))));
        assert!(!dev
            .iter()
            .any(|(_, k)| matches!(k, Some(Kind::Sunshine | Kind::Steam))));
        let node = pairs(&["node"], Delivery::Both);
        assert_eq!(
            node,
            [
                (String::from("tmux-os"), Some(Kind::Terminal)),
                (String::from("options"), None)
            ]
        );
        let windows = pairs(&["windows"], Delivery::Both);
        assert_eq!(windows[0], (String::from("tmux-os"), Some(Kind::Terminal)));
        assert!(windows.contains(&("windows".into(), Some(Kind::Sunshine))));
        assert!(windows.contains(&("windows-admin".into(), Some(Kind::Rdp))));
        // One role must offer both halves: dev's desktop never borrows windows' encoder.
        let mixed = pairs(&["dev", "windows"], Delivery::Both);
        assert!(!mixed.contains(&("mios".into(), Some(Kind::Sunshine))));
        // Delivery filters rows: app-only drops browser streams, browser-only keeps terminals.
        assert!(!pairs(&["blade"], Delivery::App)
            .iter()
            .any(|(_, k)| *k == Some(Kind::GuacamoleBrowser)));
        let browser = pairs(&["blade"], Delivery::Browser);
        assert!(browser
            .iter()
            .all(|(_, k)| matches!(k, None | Some(Kind::GuacamoleBrowser | Kind::Terminal))));
        assert!(c
            .resolve(
                "mios",
                Some(Kind::Sunshine),
                &host("mios-dev", &["dev"]),
                &Mesh::default()
            )
            .unwrap_err()
            .contains("not offered"));
    }

    #[test]
    fn rdp_resolves_to_an_rdp_uri_and_file_with_the_ssot_port_and_no_password() {
        let c = catalogue();
        let t = c
            .resolve(
                "mios",
                Some(Kind::Rdp),
                &host("mios-b550", &["blade"]),
                &Mesh::default(),
            )
            .unwrap();
        assert_eq!(t.session.as_deref(), Some("hyprland"));
        assert_eq!(t.account, None);
        let file = t.rdp_file.as_deref().unwrap();
        assert!(
            file.starts_with("full address:s:mios-b550.tailnet.ts.net:8300\r\n"),
            "{file}"
        );
        assert!(file.contains("prompt for credentials:i:1\r\n"));
        assert_eq!(
            t.app.as_deref(),
            Some("rdp://full%20address=s:mios-b550.tailnet.ts.net:8300&screen%20mode%20id=i:2&prompt%20for%20credentials=i:1")
        );
        let json = serde_json::to_string(&t).unwrap();
        assert!(
            !json.contains(SECRET) && !json.to_lowercase().contains("password"),
            "{json}"
        );
    }

    #[test]
    fn windows_rdp_uses_local_identity_accounts_and_warns_for_another_user() {
        let c = catalogue();
        let windows = Host {
            name: "mios-1 · Windows".into(),
            host_name: "MIOS-1".into(),
            dns_name: "mios-1.tailnet.ts.net".into(),
            address: "100.64.0.129".into(),
            roles: vec!["windows".into()],
            availability: None,
        };
        let console = c
            .resolve("windows", Some(Kind::Rdp), &windows, &Mesh::default())
            .unwrap();
        assert_eq!(console.account.as_deref(), Some("MIOS-1\\user"));
        assert!(console.warning.is_none());
        assert_eq!(
            console.note.as_deref(),
            Some("The live console session of MIOS-1\\user on MIOS-1.")
        );
        // Windows' own listener: the client's protocol default, never MiOS-DEV's [ports].rdp.
        let file = console.rdp_file.as_deref().unwrap();
        assert!(
            file.starts_with("full address:s:mios-1.tailnet.ts.net\r\nusername:s:MIOS-1\\user\r\n"),
            "{file}"
        );
        assert!(console
            .app
            .as_deref()
            .unwrap()
            .contains("username=s:MIOS-1%5Cuser"));
        let other = c
            .resolve("windows-admin", Some(Kind::Rdp), &windows, &Mesh::default())
            .unwrap();
        assert_eq!(other.account.as_deref(), Some(".\\admin"));
        assert_eq!(
            other.warning.as_deref(),
            Some("Signing in as .\\admin disconnects the console session of user on MIOS-1.")
        );
        for target in [&console, &other] {
            let json = serde_json::to_string(target).unwrap();
            assert!(!json.contains(SECRET) && !json.contains('@'), "{json}");
        }
        // The console user's stream shows the same session and signs nobody in.
        let stream = c
            .resolve("windows", Some(Kind::Sunshine), &windows, &Mesh::default())
            .unwrap();
        assert_eq!(stream.account, None);
        assert_eq!(stream.note, console.note);
    }

    #[test]
    fn streams_resolve_to_moonlight_steam_and_relayed_guacamole_urls() {
        let c = catalogue();
        let windows = host("mios-1", &["windows"]);
        let dev = host("mios-dev", &["dev"]);
        assert_eq!(
            c.resolve("windows", Some(Kind::Sunshine), &windows, &Mesh::default())
                .unwrap()
                .app
                .as_deref(),
            Some("moonlight://mios-1.tailnet.ts.net:47989/Desktop")
        );
        let steam = c
            .resolve("windows", Some(Kind::Steam), &windows, &Mesh::default())
            .unwrap();
        assert_eq!(steam.app.as_deref(), Some("steam://open/bigpicture"));
        assert_eq!(
            steam.help.as_deref(),
            Some("Sign in to the same Steam account on mios-1.")
        );
        // A Windows host runs no Guacamole: this node's serves its browser stream.
        assert!(c
            .resolve(
                "windows",
                Some(Kind::GuacamoleBrowser),
                &windows,
                &Mesh::default()
            )
            .is_err());
        let relayed = c
            .resolve(
                "windows",
                Some(Kind::GuacamoleBrowser),
                &windows,
                &Mesh {
                    gateway: Some(&dev),
                    hosts: &[],
                },
            )
            .unwrap();
        // It deep-links to the Windows host's own connection on this node's Guacamole.
        assert_eq!(
            relayed.browser,
            Some(format!(
                "https://mios-dev.tailnet.ts.net:8220{}",
                client_path("/guacamole", "windows@mios-1", "default")
            ))
        );
        assert!(relayed.app.is_none() && relayed.note.unwrap().contains("Guacamole on mios-dev"));
        let gnome = c
            .resolve(
                "gnome",
                Some(Kind::GuacamoleBrowser),
                &dev,
                &Mesh::default(),
            )
            .unwrap();
        assert_eq!(
            gnome.browser,
            Some(format!(
                "https://mios-dev.tailnet.ts.net:8220{}",
                client_path("/guacamole", "gnome@mios-dev", "default")
            ))
        );
        // Guacamole's Tailscale Service, once enabled, is the origin of every connection.
        let svc = fixture().replacen(
            "[tailscale.services]\n",
            "[tailscale.services]\nenabled = true\n",
            1,
        )
            + "\n[tailscale.services.guacamole]\nenabled = true\nroutes = [\"guacamole\"]\n";
        let svc = Catalogue::from_doc(&doc(&svc)).unwrap().unwrap();
        assert_eq!(
            svc.resolve(
                "gnome",
                Some(Kind::GuacamoleBrowser),
                &dev,
                &Mesh::default()
            )
            .unwrap()
            .browser,
            Some(format!(
                "https://guacamole.tailnet.ts.net{}",
                client_path("/guacamole", "gnome@mios-dev", "default")
            ))
        );
        assert_eq!(gnome.session.as_deref(), Some("gnome"));
        // HTTPS needs the MagicDNS name; a bare IP never gets a browser target.
        let bare = Host {
            dns_name: String::new(),
            ..dev.clone()
        };
        assert!(c
            .resolve(
                "gnome",
                Some(Kind::GuacamoleBrowser),
                &bare,
                &Mesh::default()
            )
            .unwrap_err()
            .contains("MagicDNS"));
        let off = fixture().replacen(
            "enabled = true\nproto = \"https\"\nupstream = \"guacamole_web\"",
            "enabled = false\nproto = \"https\"\nupstream = \"guacamole_web\"",
            1,
        );
        let off = Catalogue::from_doc(&doc(&off)).unwrap().unwrap();
        assert!(off
            .resolve(
                "gnome",
                Some(Kind::GuacamoleBrowser),
                &dev,
                &Mesh::default()
            )
            .unwrap_err()
            .contains("[tailscale.serve.routes.guacamole]"));
    }

    /// The fixture with Guacamole's own route off (the owner's 04:50 choice) and the Portal's
    /// route and proxy named, as the vendor SSOT has them.
    fn portal_only() -> String {
        fixture()
            .replacen(
                "enabled = true\nproto = \"https\"\nupstream = \"guacamole_web\"",
                "enabled = false\nproto = \"https\"\nupstream = \"guacamole_web\"",
                1,
            )
            .replacen(
                "data_source = \"default\"\n",
                "data_source = \"default\"\nportal_route = \"portal\"\nportal_proxy = \"/portal/proxy\"\n",
                1,
            )
            .replacen("tailnet_https = 443\n", "tailnet_https = 443\nportal_tailnet = 8090\n", 1)
            + "\n[tailscale.serve.routes.portal]\nenabled = true\nproto = \"https\"\nfront_door = true\npath = \"/\"\nupstream = \"portal_tailnet\"\n"
    }

    #[test]
    fn with_guacamoles_route_off_the_browser_stream_goes_through_the_portal() {
        let text = portal_only();
        let c = Catalogue::from_doc(&doc(&text)).unwrap().unwrap();
        let b550 = host("mios-b550", &["blade"]);
        for entry in ["mios", "gnome"] {
            let t = c
                .resolve(entry, Some(Kind::GuacamoleBrowser), &b550, &Mesh::default())
                .unwrap();
            // The Portal's own address on the front door (443 is left out), its proxy to this
            // machine's Guacamole, and the same connection id render-guacamole gives it.
            assert_eq!(
                t.browser,
                Some(format!(
                    "https://mios-b550.tailnet.ts.net/portal/proxy/8220{}",
                    client_path("/guacamole", &format!("{entry}@mios-b550"), "default")
                ))
            );
        }
        // A relayed Windows desktop opens on the gateway's Portal.
        let relayed = c
            .resolve(
                "windows",
                Some(Kind::GuacamoleBrowser),
                &host("mios-x570", &["windows"]),
                &Mesh {
                    gateway: Some(&b550),
                    hosts: &[],
                },
            )
            .unwrap();
        assert!(relayed
            .browser
            .unwrap()
            .starts_with("https://mios-b550.tailnet.ts.net/portal/proxy/8220/guacamole/#/client/"));
        // Guacamole's own route, when it is on, stays the stream's origin.
        let on = text.replacen(
            "enabled = false\nproto = \"https\"\nupstream = \"guacamole_web\"",
            "enabled = true\nproto = \"https\"\nupstream = \"guacamole_web\"",
            1,
        );
        let on = Catalogue::from_doc(&doc(&on)).unwrap().unwrap();
        assert!(on
            .resolve(
                "gnome",
                Some(Kind::GuacamoleBrowser),
                &b550,
                &Mesh::default()
            )
            .unwrap()
            .browser
            .unwrap()
            .starts_with("https://mios-b550.tailnet.ts.net:8220/guacamole/"));
        // With the Portal's route off too, there is no browser stream and the reason names both.
        let none = text.replacen(
            "[tailscale.serve.routes.portal]\nenabled = true",
            "[tailscale.serve.routes.portal]\nenabled = false",
            1,
        );
        let none = Catalogue::from_doc(&doc(&none)).unwrap().unwrap();
        assert!(none
            .resolve(
                "gnome",
                Some(Kind::GuacamoleBrowser),
                &b550,
                &Mesh::default()
            )
            .unwrap_err()
            .contains("[guacamole].portal_route"));
        // A proxy path is a path: no trailing slash, never a host.
        let bad = text.replacen(
            "portal_proxy = \"/portal/proxy\"",
            "portal_proxy = \"/portal/proxy/\"",
            1,
        );
        assert!(Catalogue::from_doc(&doc(&bad)).is_err());
    }

    #[test]
    fn rdp_rows_name_the_tailscale_service_that_carries_their_server() {
        let text = fixture()
            .replacen("[tailscale.services]\n", "[tailscale.services]\nenabled = true\n", 1)
            .replacen("rdp = 8300\n", "rdp = 8300\nrdp_gnome = 8340\n", 1)
            .replacen(
                "[[remote.sessions.entries]]\nid = \"gnome\"\nlabel = \"GNOME\"\ntype = \"graphical\"\n",
                "[[remote.sessions.entries]]\nid = \"gnome\"\nlabel = \"GNOME\"\ntype = \"graphical\"\nport = \"rdp_gnome\"\n",
                1,
            )
            + "\n[tailscale.serve.routes.rdp_gnome]\nenabled = false\nproto = \"tcp\"\nupstream = \"rdp_gnome\"\n"
            + "\n[tailscale.services.rdp-gnome]\nenabled = true\nroutes = [\"rdp_gnome\"]\n";
        let c = Catalogue::from_doc(&doc(&text)).unwrap().unwrap();
        let b550 = host("mios-b550", &["blade"]);
        let gnome = c
            .resolve("gnome", Some(Kind::Rdp), &b550, &Mesh::default())
            .unwrap();
        assert_eq!(
            gnome.service.as_deref(),
            Some("rdp-gnome.tailnet.ts.net:8340")
        );
        assert!(
            gnome.app.unwrap().contains("8340"),
            "the node's own address stays the app's"
        );
        // No service carries the MiOS desktop's RDP: it has none.
        let mios = c
            .resolve("mios", Some(Kind::Rdp), &b550, &Mesh::default())
            .unwrap();
        assert_eq!(mios.service, None);
        // A disabled service, or [tailscale.services] off, names none.
        let off = text.replacen(
            "[tailscale.services.rdp-gnome]\nenabled = true",
            "[tailscale.services.rdp-gnome]\nenabled = false",
            1,
        );
        let off = Catalogue::from_doc(&doc(&off)).unwrap().unwrap();
        assert_eq!(
            off.resolve("gnome", Some(Kind::Rdp), &b550, &Mesh::default())
                .unwrap()
                .service,
            None
        );
        assert_eq!(
            catalogue()
                .resolve("gnome", Some(Kind::Rdp), &b550, &Mesh::default())
                .unwrap()
                .service,
            None
        );
    }

    #[test]
    fn moonlight_targets_carry_the_launch_port_and_application() {
        let c = catalogue();
        let t = c
            .resolve(
                "mios",
                Some(Kind::Sunshine),
                &host("mios-b550", &["blade"]),
                &Mesh::default(),
            )
            .unwrap();
        assert_eq!(
            t.app.as_deref(),
            Some("moonlight://mios-b550.tailnet.ts.net:47989/Desktop")
        );
        assert_eq!(
            t.launch.as_deref(),
            Some(
                &[
                    "moonlight".to_owned(),
                    "stream".to_owned(),
                    "mios-b550.tailnet.ts.net:47989".to_owned(),
                    "Desktop".to_owned()
                ][..]
            )
        );
        assert_eq!(
            t.endpoint.as_deref(),
            Some("mios-b550.tailnet.ts.net:47989")
        );
        assert_eq!(t.application.as_deref(), Some("Desktop"));
        assert_eq!(
            t.help.as_deref(),
            Some("Pair mios-b550.tailnet.ts.net:47989 in Moonlight.")
        );
        // A stream names its hint and never a port or path of its own; the hint must exist.
        let own_port = "stream_host = \"mios-sunshine\"\nport = \"ssh\"";
        assert!(broken("stream_host = \"mios-sunshine\"", own_port).contains("stream_host"));
        assert!(broken(
            "stream_host = \"mios-sunshine\"",
            "stream_host = \"absent\""
        )
        .contains("[streaming.hosts.absent] does not exist"));
        assert!(broken("{host}:{port}/Desktop", "{host}:{port}/{app}").contains("token"));
        // Only streams name one.
        assert!(broken(
            "route = \"ttyd_bash\"",
            "route = \"ttyd_bash\"\nstream_host = \"mios-sunshine\""
        )
        .contains("stream_host"));
        let bad = fixture().replacen(
            "route = \"ttyd_bash\"",
            "route = \"ttyd_bash\"\npath = \"two words\"",
            1,
        );
        assert!(Catalogue::from_doc(&doc(&bad))
            .unwrap_err()
            .contains("plain URL path"));
    }

    #[test]
    fn terminal_and_vnc_targets_and_unreachable_hosts() {
        let c = catalogue();
        let node = host("kvm-0000", &["node"]);
        let t = c
            .resolve("tmux-os", Some(Kind::Terminal), &node, &Mesh::default())
            .unwrap();
        assert_eq!(t.app.as_deref(), Some("ssh://kvm-0000.tailnet.ts.net:8100"));
        assert_eq!(
            t.browser, None,
            "a disabled ttyd route only drops the web terminal"
        );
        let on = fixture().replacen(
            "enabled = false\nproto = \"https\"\npath = \"/\"",
            "enabled = true\nproto = \"https\"\npath = \"/\"",
            1,
        );
        let on = Catalogue::from_doc(&doc(&on)).unwrap().unwrap();
        assert_eq!(
            on.resolve("tmux-os", Some(Kind::Terminal), &node, &Mesh::default())
                .unwrap()
                .browser
                .as_deref(),
            Some("https://kvm-0000.tailnet.ts.net:8310/")
        );
        let vnc = fixture().replacen(
            "enabled = false\nroles = [\"blade\", \"dev\"]",
            "roles = [\"blade\", \"dev\"]",
            1,
        );
        let vnc = Catalogue::from_doc(&doc(&vnc)).unwrap().unwrap();
        let target = vnc
            .resolve(
                "mios",
                Some(Kind::Vnc),
                &Host {
                    dns_name: String::new(),
                    address: "fd7a:115c:a1e0::1".into(),
                    ..host("b", &["blade"])
                },
                &Mesh::default(),
            )
            .unwrap();
        assert_eq!(target.app.as_deref(), Some("vnc://[fd7a:115c:a1e0::1]"));
        let local = Host {
            dns_name: String::new(),
            address: "127.0.0.1".into(),
            ..host("self", &["blade"])
        };
        assert!(c
            .resolve("mios", Some(Kind::Rdp), &local, &Mesh::default())
            .unwrap_err()
            .contains("no tailnet address"));
        let options = c.resolve("options", None, &node, &Mesh::default()).unwrap();
        assert!(options.app.is_none() && options.browser.is_none());
    }

    /// One served transport of a host's availability report, as `mios-gen remote-desktop
    /// transports` prints it.
    fn served(kind: &str, name: &str, key: &str, port: u16, reason: Option<&str>) -> Report {
        serde_json::from_value(serde_json::json!({
            "object": "list",
            "host": {"wsl": false, "kms": true, "render_node": true},
            "probed": true,
            "data": [{
                "object": "mios.remote_session", "type": kind, "label": kind,
                "desktop_names": [], "session_files": [], "compositor": "",
                "available": reason.is_none(), "reason": reason, "default": null,
                "transports": [{
                    "object": "mios.remote_transport", "name": name, "protocol": "rdp",
                    "declared_port_key": key, "port_key": key, "port": port,
                    "uri_template": "", "unit": "x.service", "scope": "system",
                    "provided_by": "", "clients": [], "available": reason.is_none(),
                    "reason": reason
                }]
            }],
            "streams": [{"object": "mios.stream.launch_hint", "id": "mios-sunshine",
                         "available": false, "reason": "no stream-host marker"}]
        }))
        .unwrap()
    }

    #[test]
    fn a_hosts_availability_gates_its_rows_with_the_reason() {
        let c = catalogue();
        let stopped = Host {
            availability: Some(served(
                "mios",
                "rdp-live",
                "rdp",
                8300,
                Some("the MiOS desktop is not running"),
            )),
            ..host("mios-b550", &["blade"])
        };
        assert_eq!(
            c.resolve("mios", Some(Kind::Rdp), &stopped, &Mesh::default())
                .unwrap_err(),
            "the MiOS desktop is not running"
        );
        // A closed stream surface names its reason too; a transport the report does not
        // describe (gnome here) is not judged.
        assert_eq!(
            c.resolve("mios", Some(Kind::Sunshine), &stopped, &Mesh::default())
                .unwrap_err(),
            "no stream-host marker"
        );
        assert!(c
            .resolve("gnome", Some(Kind::Rdp), &stopped, &Mesh::default())
            .is_ok());
        // A served transport is dialled on the port it is reached on there (a WSL forward).
        let forwarded = Host {
            availability: Some(served("tmux-os", "ssh", "ssh", 22, None)),
            ..host("mios-dev", &["dev"])
        };
        assert_eq!(
            c.resolve(
                "tmux-os",
                Some(Kind::Terminal),
                &forwarded,
                &Mesh::default()
            )
            .unwrap()
            .app
            .as_deref(),
            Some("ssh://mios-dev.tailnet.ts.net:22")
        );
        // The browser row asks for the server its Guacamole connection dials.
        let text = format!(
            "{}\n[guacamole.sessions.gnome]\nport_key = \"rdp\"\n",
            fixture()
        );
        let with_guac = Catalogue::from_doc(&doc(&text)).unwrap().unwrap();
        let dead = Host {
            availability: Some(served(
                "gnome",
                "grd",
                "rdp",
                8300,
                Some("GRD is not serving"),
            )),
            ..host("mios-dev", &["dev"])
        };
        assert_eq!(
            with_guac
                .resolve(
                    "gnome",
                    Some(Kind::GuacamoleBrowser),
                    &dead,
                    &Mesh::default()
                )
                .unwrap_err(),
            "GRD is not serving"
        );
        // No type map in this fixture: nothing is assumed about an unprobed host.
        assert!(c.assumed_report(&["dev".to_owned()]).is_none());
    }

    #[test]
    fn a_transport_follows_its_providers_switch() {
        // [remote.vnc].enabled is the VNC server's own switch; the catalogue keeps no copy of it.
        let with = |switch: &str| {
            let text = fixture()
                .replacen(
                    "enabled = false\nroles = [\"blade\", \"dev\"]",
                    "roles = [\"blade\", \"dev\"]\nport = \"vnc\"\nprovided_by = \"remote.vnc\"",
                    1,
                )
                .replacen("ttyd_bash = 8310", "ttyd_bash = 8310\nvnc = 8350", 1);
            format!("{text}\n[remote.vnc]\n{switch}\n")
        };
        let blade = host("b550", &["blade"]);
        let roles = vec!["blade".to_owned()];
        let on = Catalogue::from_doc(&doc(&with("enabled = true")))
            .unwrap()
            .unwrap();
        assert!(on
            .offers(&roles, Delivery::Both)
            .iter()
            .any(|offer| offer.transport == Some(Kind::Vnc)));
        assert_eq!(
            on.resolve("mios", Some(Kind::Vnc), &blade, &Mesh::default())
                .unwrap()
                .app
                .as_deref(),
            Some("vnc://b550.tailnet.ts.net:8350")
        );
        let off = Catalogue::from_doc(&doc(&with("enabled = false")))
            .unwrap()
            .unwrap();
        assert!(!off
            .offers(&roles, Delivery::Both)
            .iter()
            .any(|offer| offer.transport == Some(Kind::Vnc)));
        assert!(off
            .resolve("mios", Some(Kind::Vnc), &blade, &Mesh::default())
            .unwrap_err()
            .contains("not offered"));
        let error = Catalogue::from_doc(&doc(&with("enabled = \"yes\""))).unwrap_err();
        assert!(
            error.contains("provided_by") && error.contains("[remote.vnc]"),
            "{error}"
        );
    }

    #[test]
    fn a_guest_without_a_tailnet_address_is_dialled_through_its_hosts_port_forward() {
        let c = catalogue();
        // MiOS-DEV behind NAT: no tailnet address of its own; its Windows host forwards [ports].rdp.
        let dev = Host {
            dns_name: String::new(),
            address: String::new(),
            ..host("mios-dev", &["dev"])
        };
        let windows = host("mios-1", &["windows"]);
        let blade = host("mios-b550", &["blade"]);
        let mesh = Mesh {
            gateway: Some(&dev),
            hosts: &[dev.clone(), blade, windows],
        };
        let rdp = c.resolve("mios", Some(Kind::Rdp), &dev, &mesh).unwrap();
        assert!(rdp
            .rdp_file
            .unwrap()
            .starts_with("full address:s:mios-1.tailnet.ts.net:8300\r\n"));
        assert_eq!(
            rdp.note.as_deref(),
            Some("Reached through the port forward of mios-1 to mios-dev.")
        );
        // A browser stream needs the serving host's own MagicDNS certificate: no forwarding.
        assert!(c
            .resolve("gnome", Some(Kind::GuacamoleBrowser), &dev, &mesh)
            .is_err());
        // Without a forwarding host in the mesh the target stays unavailable, with the reason.
        let alone = c.resolve("mios", Some(Kind::Rdp), &dev, &Mesh::default());
        assert!(alone.unwrap_err().contains("no tailnet address"));
        // Only declared roles forward: a hosted node is never dialled through a Blade.
        let guest = Host {
            dns_name: String::new(),
            address: String::new(),
            ..host("kvm-1", &["node"])
        };
        assert!(c
            .resolve("tmux-os", Some(Kind::Terminal), &guest, &mesh)
            .is_err());
        let error = broken("reach_via = [\"windows\"]", "reach_via = [\"dev\"]");
        assert!(error.contains("reach_via"), "{error}");
    }

    #[test]
    fn a_windows_hosts_rows_are_judged_on_its_ports_and_local_accounts() {
        use mios_service_core::remote_avail::{Reach, WindowsFacts, WindowsJudge};
        let text = fixture()
            .replacen(
                "sunshine = 47989",
                "sunshine = 47989\nsunshine_https = 47984\nsunshine_rtsp = 48010\nwindows_rdp = 3389",
                1,
            )
            .replacen(
                "launch_port = \"sunshine\"",
                "launch_port = \"sunshine\"\nshort = \"MiOS Sunshine\"\ntcp = [\"sunshine_https\", \"sunshine\", \"sunshine_rtsp\"]",
                1,
            )
            .replacen(
                "port = \"\"\naccount_key = \"identity.username\"",
                "port = \"windows_rdp\"\naccount_key = \"identity.username\"",
                1,
            )
            + "\n[guacamole.sessions.windows]\nport_key = \"windows_rdp\"\n\n[windows.remote]\nprobe_keys = [\"windows_rdp\"]\nprobe_streams = [\"mios-sunshine\"]\nmicrosoft_account_reason = \"{account} on {host} is linked to a Microsoft account: switch it to a local one; the Sunshine stream needs no sign-in.\"\n";
        let d = doc(&text);
        let c = Catalogue::from_doc(&d).unwrap().unwrap();
        assert_eq!(c.windows_accounts(), ["user", "admin"]);
        assert!(c.pairs_moonlight(&["windows".to_owned()]));
        assert!(!c.pairs_moonlight(&["dev".to_owned()]));
        let judge = WindowsJudge::from_doc(&d).unwrap().unwrap();
        let all = |answer: Reach| -> BTreeMap<String, Reach> {
            judge
                .ports
                .iter()
                .map(|(k, _)| (k.clone(), answer))
                .collect()
        };
        let facts = |source: &str| WindowsFacts {
            console_user: "MIOS-1\\user".into(),
            accounts: [
                ("user".to_owned(), source.to_owned()),
                ("admin".to_owned(), "Local".to_owned()),
            ]
            .into_iter()
            .collect(),
        };
        let windows = |report: Report| Host {
            availability: Some(report),
            ..host("mios-1", &["windows"])
        };
        let gateway = host("mios-b550", &["blade"]);
        let mesh = Mesh {
            gateway: Some(&gateway),
            hosts: &[],
        };
        // Everything answers and the accounts are local: every row resolves.
        let ok =
            windows(judge.report("mios-1", Some(&facts("Local")), &all(Reach::Answered), true));
        for kind in [
            Kind::Sunshine,
            Kind::Steam,
            Kind::GuacamoleBrowser,
            Kind::Rdp,
        ] {
            assert!(
                c.resolve("windows", Some(kind), &ok, &mesh).is_ok(),
                "{kind:?}"
            );
        }
        // A Microsoft-linked console user: RDP, and the browser row Guacamole dials over RDP, are
        // out with the fix; the stream, which signs nobody in, stays.
        let msa = windows(judge.report(
            "mios-1",
            Some(&facts("MicrosoftAccount")),
            &all(Reach::Answered),
            true,
        ));
        let why = c
            .resolve("windows", Some(Kind::Rdp), &msa, &mesh)
            .unwrap_err();
        assert_eq!(
            why,
            "user on mios-1 is linked to a Microsoft account: switch it to a local one; the Sunshine stream needs no sign-in."
        );
        assert_eq!(
            c.resolve("windows", Some(Kind::GuacamoleBrowser), &msa, &mesh)
                .unwrap_err(),
            why
        );
        assert!(c
            .resolve("windows", Some(Kind::Sunshine), &msa, &mesh)
            .is_ok());
        // Another user's RDP signs in as admin, a local account: still offered.
        assert!(c
            .resolve("windows-admin", Some(Kind::Rdp), &msa, &mesh)
            .is_ok());
        // Refused ports rule out RDP and the Sunshine stream, each with its reason.
        let down =
            windows(judge.report("mios-1", Some(&facts("Local")), &all(Reach::Refused), true));
        assert!(c
            .resolve("windows", Some(Kind::Rdp), &down, &mesh)
            .unwrap_err()
            .contains("mios-1:3389"));
        assert!(c
            .resolve("windows", Some(Kind::Sunshine), &down, &mesh)
            .unwrap_err()
            .starts_with("MiOS Sunshine is not serving on mios-1"));
        // Steam's band is not dialled: not judged.
        assert!(c
            .resolve("windows", Some(Kind::Steam), &down, &mesh)
            .is_ok());
        // A silent port seen from a NAT guest says nothing.
        let nat = windows(judge.report("mios-1", None, &all(Reach::Silent), false));
        assert!(c.resolve("windows", Some(Kind::Rdp), &nat, &mesh).is_ok());
        assert!(c
            .resolve("windows", Some(Kind::Sunshine), &nat, &mesh)
            .is_ok());
    }

    /// The fixture with the IDE: code-server on loopback, its serve route on or off.
    fn ide_fixture(route_on: bool) -> String {
        let text = fixture()
            .replacen("sunshine = 47989", "sunshine = 47989\ncode_server = 8900", 1)
            .replacen(
                "[guacamole]\nserve_route",
                "[[remote.sessions.transports]]\nid = \"code-server\"\nlabel = \"Browser IDE\"\nroles = [\"blade\", \"dev\", \"node\"]\nport = \"code_server\"\nroute = \"code_server\"\nclient_label = \"Blink Shell\"\nclient_command = \"code {url}\"\n\n[guacamole]\nserve_route",
                1,
            )
            .replacen(
                "[[remote.sessions.entries]]\nid = \"options\"",
                "[[remote.sessions.entries]]\nid = \"ide\"\nlabel = \"IDE (code-server)\"\ntype = \"ide\"\nroles = [\"blade\", \"dev\", \"node\"]\ntransports = [\"code-server\"]\naccount_key = \"identity.username\"\naccount_format = \"{account}\"\n\n[[remote.sessions.entries]]\nid = \"options\"",
                1,
            );
        format!(
            "{text}\n[network]\nloopback = \"127.0.0.1\"\n\n[tailscale.serve.routes.code_server]\nenabled = {route_on}\nproto = \"https\"\npath = \"/\"\nupstream = \"code_server\"\n"
        )
    }

    fn ide_catalogue(route_on: bool) -> Catalogue {
        Catalogue::from_doc(&doc(&ide_fixture(route_on)))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn the_ide_opens_on_its_serve_route_or_through_an_ssh_tunnel() {
        let off = ide_catalogue(false);
        let blade = host("b550", &["blade"]);
        let tunnel = "ssh -L 8900:127.0.0.1:8900 -p 8100 user@b550.tailnet.ts.net";
        // The route is off: the tunnel is the way in, and the phone opens its localhost end.
        let t = off
            .resolve("ide", Some(Kind::CodeServer), &blade, &Mesh::default())
            .unwrap();
        assert_eq!(t.browser, None);
        assert_eq!(t.tunnel.as_deref(), Some(tunnel));
        assert_eq!(t.local.as_deref(), Some("http://localhost:8900/"));
        assert_eq!(t.client.as_deref(), Some("code http://localhost:8900/"));
        assert_eq!(t.client_label.as_deref(), Some("Blink Shell"));
        assert_eq!(
            t.account, None,
            "the account only names the tunnel's ssh user"
        );
        // The route is on: the tailnet URL first, the tunnel beside it.
        let on = ide_catalogue(true);
        let t = on
            .resolve("ide", Some(Kind::CodeServer), &blade, &Mesh::default())
            .unwrap();
        assert_eq!(
            t.browser.as_deref(),
            Some("https://b550.tailnet.ts.net:8900/")
        );
        assert_eq!(
            t.client.as_deref(),
            Some("code https://b550.tailnet.ts.net:8900/")
        );
        assert_eq!(t.tunnel.as_deref(), Some(tunnel));
        // Every MiOS host offers it, in every delivery view; a Windows host runs none.
        for roles in [["blade"], ["dev"], ["node"]] {
            let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
            for delivery in [Delivery::Both, Delivery::App, Delivery::Browser] {
                assert!(off.offers(&roles, delivery).contains(&Offer {
                    entry: "ide".into(),
                    transport: Some(Kind::CodeServer),
                }));
            }
        }
        assert!(off
            .resolve(
                "ide",
                Some(Kind::CodeServer),
                &host("mios-1", &["windows"]),
                &Mesh::default()
            )
            .unwrap_err()
            .contains("not offered"));
        // No credential reaches the target.
        let json = serde_json::to_string(&t).unwrap();
        assert!(!json.contains(SECRET));
    }

    #[test]
    fn the_ide_tunnel_follows_the_hosts_sshd_and_its_availability() {
        let c = ide_catalogue(false);
        // MiOS-DEV behind NAT: the tunnel dials its Windows host's port forward, named in the note.
        let dev = Host {
            dns_name: String::new(),
            address: String::new(),
            ..host("mios-dev", &["dev"])
        };
        let windows = host("mios-1", &["windows"]);
        let mesh = Mesh {
            gateway: Some(&dev),
            hosts: &[dev.clone(), windows],
        };
        let t = c
            .resolve("ide", Some(Kind::CodeServer), &dev, &mesh)
            .unwrap();
        assert_eq!(
            t.tunnel.as_deref(),
            Some("ssh -L 8900:127.0.0.1:8900 -p 8100 user@mios-1.tailnet.ts.net")
        );
        assert_eq!(
            t.note.as_deref(),
            Some("Reached through the port forward of mios-1 to mios-dev.")
        );
        // Neither a route nor an ssh path: unavailable, naming the route to enable.
        let error = c
            .resolve("ide", Some(Kind::CodeServer), &dev, &Mesh::default())
            .unwrap_err();
        assert!(
            error.contains("[tailscale.serve.routes.code_server]"),
            "{error}"
        );
        // The host's own probe gates the row: code-server not serving there is its reason.
        let report: Report = serde_json::from_value(serde_json::json!({
            "object": "list", "host": {"wsl": false, "kms": true, "render_node": true},
            "probed": true, "data": [],
            "web_apps": [{
                "object": "mios.remote_transport", "name": "code-server", "protocol": "http",
                "declared_port_key": "code_server", "port_key": "code_server", "port": 8900,
                "uri_template": "", "unit": "mios-agents.service", "scope": "system",
                "provided_by": "", "clients": [], "available": false,
                "reason": "nothing listens on [ports].code_server (8900) here"
            }]
        }))
        .unwrap();
        let mut guest_report = report.clone();
        guest_report.host.wsl = true;
        guest_report.web_apps[0].available = true;
        guest_report.web_apps[0].reason = None;
        let silent = Host {
            availability: Some(report),
            ..host("b550", &["blade"])
        };
        // A WSL guest runs no `tailscale serve`: even with the route on it has the tunnel only.
        let guest = Host {
            availability: Some(guest_report),
            ..host("mios-dev", &["dev"])
        };
        let t = ide_catalogue(true)
            .resolve("ide", Some(Kind::CodeServer), &guest, &Mesh::default())
            .unwrap();
        assert_eq!(t.browser, None);
        assert!(t.tunnel.unwrap().ends_with("user@mios-dev.tailnet.ts.net"));
        assert_eq!(
            c.resolve("ide", Some(Kind::CodeServer), &silent, &Mesh::default())
                .unwrap_err(),
            "nothing listens on [ports].code_server (8900) here"
        );
    }

    #[test]
    fn ide_rows_take_only_web_apps_and_a_client_command_placing_the_url() {
        let bad = |from: &str, to: &str| {
            let text = ide_fixture(false);
            assert!(text.contains(from), "fixture lacks {from}");
            Catalogue::from_doc(&doc(&text.replacen(from, to, 1))).unwrap_err()
        };
        let error = bad(
            "client_command = \"code {url}\"",
            "client_command = \"code\"",
        );
        assert!(error.contains("client_command"), "{error}");
        let error = bad("client_label = \"Blink Shell\"\n", "");
        assert!(error.contains("come together"), "{error}");
        let error = bad(
            "transports = [\"code-server\"]\naccount_key",
            "transports = [\"terminal\"]\naccount_key",
        );
        assert!(error.contains("an ide entry only web apps"), "{error}");
        let error = bad(
            "transports = [\"rdp\", \"guacamole-browser\"]\n\n[[remote.sessions.entries]]\nid = \"tmux-os\"",
            "transports = [\"rdp\", \"code-server\"]\n\n[[remote.sessions.entries]]\nid = \"tmux-os\"",
        );
        assert!(error.contains("graphical entry"), "{error}");
        let error = bad("[network]\nloopback = \"127.0.0.1\"\n", "");
        assert!(error.contains("[network].loopback"), "{error}");
        let error = bad("route = \"code_server\"\nclient_label", "client_label");
        assert!(error.contains("route"), "{error}");
        // Another transport never carries a phone client command.
        let text = ide_fixture(false).replacen(
            "port = \"ssh\"\nroute = \"ttyd_bash\"",
            "port = \"ssh\"\nroute = \"ttyd_bash\"\nclient_label = \"x\"\nclient_command = \"open {url}\"",
            1,
        );
        assert!(Catalogue::from_doc(&doc(&text))
            .unwrap_err()
            .contains("on a web app only"));
    }
}
