// AI-hint: miosd sessions: explicit global tmux session selector (local and tailnet nodes), drawn as a mesh tree (each Blade or host with the nodes it runs nested under it: [terminal.sessions.hosted_on], shared addresses, WSL guests; every [tailscale.services].host_tags peer listed, silent devices SSH-only in a closed group) on four tabs (Systems, Remote desktop, Apps, All; Left/Right fold), with the shared Apps and TUIs launcher section and the per-host remote-session catalogue ([remote.sessions]: each MiOS host's IDE (code-server) row included; Windows hosts judged on their local-account facts and a TCP probe; Options pairs a Moonlight client by its PIN); keyboard, controller vocabulary and mouse driven, Linux-console safe. Also the web terminal's logon hop (web_entry).
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-terminal, usr/libexec/mios/mios-ttyd-launch, tools/native/mios-resolver/src/terminal_tuis.rs, src/mios-rs/miosd/src/remote_sessions.rs, src/mios-rs/miosd/src/stream_pair.rs
//! Global tmux session selector (`miosd sessions`): the explicit picker (`mios-terminal --picker`).
//! Lists [terminal.desktop].namespace sessions on this node and on tailnet MiOS
//! nodes ([terminal.sessions]), starts new bare Tmux-OS sessions, opens the MiOS AI workspace
//! and the TUIs of [[terminal.tuis]] in Tmux-OS. The complete native desktop catalogue and\n//! freshly witnessed local/registered execution targets are searchable from the first screen.

use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, MouseButton,
    MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Frame;
use toml::Value;

use crate::remote_sessions::{Catalogue, Delivery, Facts, Host, Kind, Mesh, Target};
use mios_service_core::remote_avail::{self, Report};
use mios_service_core::tailnet::{self, Source};

const TERMINAL: &str = "/usr/libexec/mios/mios-terminal";
const FORMAT: &str = "#{session_name}\t#{session_windows}\t#{session_attached}";

// Bounds on remote discovery. The selector runs with the terminal in raw mode, so no peer
// query may block it (it lists this node at once and polls for the peers): the deadline for
// the whole tailnet sweep is [terminal.sessions].query_timeout_s, never less than ssh_timeout_s
// (the SSOT connect timeout) plus PEER_DEADLINE_GRACE for the remote inventory round trip. A
// loaded peer (MiOS-DEV under a build) needs seconds to log in AND seconds to answer, so the
// connect timeout alone timed every such peer out. Every ssh child still running at the
// deadline is killed (its whole process group) and reported as timed out.
const PEER_DEADLINE_GRACE: Duration = Duration::from_secs(2);
/// Local `tmux list-sessions` bound (a wedged local tmux server must not freeze the selector).
const LOCAL_DEADLINE: Duration = Duration::from_secs(2);
/// ssh keepalive: a peer that stops answering mid-session is dropped after
/// SERVER_ALIVE_INTERVAL_S * SERVER_ALIVE_COUNT_MAX seconds instead of TCP's minutes.
const SERVER_ALIVE_INTERVAL_S: u32 = 1;
const SERVER_ALIVE_COUNT_MAX: u32 = 2;

#[derive(Clone)]
struct Config {
    socket: String,
    socket_root: String,
    default_session: String,
    node_os: Vec<String>,
    node_glob: String,
    ssh_user: String,
    ssh_port: i64,
    ssh_timeout: i64,
    /// [terminal.sessions].query_timeout_s: the whole tailnet sweep's budget (0 = connect
    /// timeout + PEER_DEADLINE_GRACE).
    query_timeout: i64,
    peers: Vec<PeerConfig>,
    inventory_program: String,
    tmux_binary: PathBuf,
    powershell: String,
    windows_tmux: String,
    windows_socket: String,
    remote_term: String,
    palette: [Color; 5],
    /// Session-name prefixes no picker lists (float shells, agent worker parking).
    hidden: Vec<String>,
    /// TUIs installed on this node that this terminal can show ([[terminal.tuis]], console-filtered).
    apps: Vec<App>,
    /// This terminal is a Linux console: named colours, plain borders, ASCII glyphs, argv_vt TUIs.
    console: bool,
    /// The TERM a nested tmux client on that console attaches with ([theme.tmux] console terms).
    console_term: String,
    root: PathBuf,
    menu: MenuConfig,
    discovery_timeout_ms: u64,
    known_hosts_file: Option<String>,
    host_ca_enabled: bool,
    node_port: u16,
    require_node_probe: bool,
    /// [remote.sessions]: None when disabled; an invalid catalogue keeps the selector and says why.
    remote: Option<Catalogue>,
    remote_error: Option<String>,
    /// systemd-detect-virt of this node (a [[remote.sessions.roles]] match input).
    virtualization: String,
    /// What this node can serve now ([remote.sessions] availability, probed here): its own rows'
    /// gate, and what `--list --local` reports to the selector of every other node.
    availability: Option<Report>,
    /// How a Windows peer's rows are judged ([windows.remote] probe): None = not judged.
    windows_judge: Option<remote_avail::WindowsJudge>,
    /// The local accounts a Windows peer's inventory reports the PrincipalSource of.
    windows_accounts: Vec<String>,
    /// This node has a tailnet address of its own (set when the tailnet view arrives): a port
    /// silent to it is silent to tailnet clients too.
    from_tailnet: bool,
    /// [remote.sunshine.windows].host_probe: on a WSL guest, its Windows host's computer name.
    windows_host_probe: String,
    /// Where the tailnet view comes from ([tailscale.status]): this node's tailscaled, or a WSL
    /// guest's Windows host. Err = an invalid table, which costs only the tailnet rows.
    tailnet: Result<tailnet::Settings, String>,
    /// The account's mesh SSH identity ([terminal.sessions].mesh_identity_file, "~/" = $HOME)
    /// when it exists: a peer that names no identity_file, and the web terminal hop, use it.
    mesh_identity: Option<String>,
    /// [tailscale.services].host_tags: a tailnet peer carrying one is a MiOS host and is
    /// always listed (offline, Windows, or with no MiOS node service answering), never dropped.
    host_tags: Vec<String>,
    /// [guacamole].guest_suffix: a tagged Windows peer holding a WSL-guest role also carries its
    /// MiOS-DEV guest, listed under it as "<host><guest_suffix>" ("" = none).
    guest_suffix: String,
    /// [ports].ssh_wsl: the port a Windows host forwards to its WSL guest's sshd.
    guest_ssh_port: Option<u16>,
    /// [terminal.sessions.hosted_on]: node name -> the Blade or host that runs it (the tree's
    /// explicit nesting; shared tailnet addresses and WSL guests nest by themselves).
    hosted_on: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
struct PeerConfig {
    node: String,
    #[serde(default)]
    address: Option<String>,
    #[serde(default)]
    identity_file: Option<String>,
    #[serde(default)]
    known_hosts_file: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    backend: PeerBackend,
    #[serde(default)]
    ssh_user: Option<String>,
    #[serde(default)]
    ssh_port: Option<u16>,
    #[serde(default)]
    inventory_program: Option<String>,
    #[serde(default)]
    host_key_alias: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum PeerBackend {
    #[default]
    Native,
    WindowsInterop,
    NativeWindows,
}

#[derive(Clone, serde::Deserialize)]
struct MenuConfig {
    title: String,
    apps_title: String,
    systems_title: String,
    /// Tab labels in MenuView::ORDER: Systems, Remote desktop, Apps, All. An older three-label
    /// list (Systems, Apps, All) still loads: config() puts "Remote desktop" second.
    #[serde(default)]
    tabs: Option<Vec<String>>,
    inventory_program: String,
    launch_program: String,
    probe_program: String,
}

/// The selector's tabs, in display order (see MenuView::index).
const TABS: usize = 4;

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
enum MenuView {
    All,
    Apps,
    Systems,
    /// Remote desktops and streams of every host, nested by Blade and hosted node.
    Remote,
}

impl MenuView {
    const ORDER: [MenuView; TABS] = [
        MenuView::Systems,
        MenuView::Remote,
        MenuView::Apps,
        MenuView::All,
    ];

    fn index(&self) -> usize {
        Self::ORDER
            .iter()
            .position(|view| view == self)
            .unwrap_or(0)
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
struct GlobalApp {
    id: String,
    name: String,
    kind: String,
    available: bool,
    #[serde(default)]
    reason: String,
}

#[derive(Clone, Debug, serde::Serialize)]
struct DesktopSystem {
    selector: String,
    label: String,
    ready: bool,
    remote: bool,
    operator: bool,
    error: String,
}

#[derive(Clone, Default, serde::Serialize)]
struct MenuDiscovery {
    apps: Vec<GlobalApp>,
    systems: Vec<DesktopSystem>,
    errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct App {
    id: String,
    label: String,
    section: String,
    mode: String,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct Session {
    pub name: String,
    pub windows: u32,
    pub attached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
}

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct Node {
    name: String,
    address: String,
    local: bool,
    online: bool,
    error: Option<String>,
    sessions: Vec<Session>,
    /// MagicDNS name (tailnet HTTPS certificates are issued for it).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    dns_name: String,
    /// OS hostname: a Windows computer name prefixes its local accounts.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    host_name: String,
    /// [[remote.sessions.roles]] this host holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    roles: Vec<String>,
    /// What the host can serve, probed on the host itself (this node, or a peer's own
    /// `--list --local` report); absent from an older peer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    availability: Option<Report>,
    /// The Windows host a WSL guest's tailnet view comes from: the mesh host whose port forward
    /// reaches this guest. It runs no MiOS session inventory; a configured endpoint is asked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    windows_host: bool,
    /// This node only: how it meets the tailnet (through its Windows host's port forward), or
    /// why it sees none (interop off, no Windows tailscale, the interop account).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tailnet: Option<String>,
    /// The ssh port this host is dialled on when it is not [terminal.sessions].ssh_port (a WSL
    /// guest behind its Windows host's forward of [ports].ssh_wsl).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_port: Option<u16>,
    /// The name its sshd host key is trusted under when the address is another host's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_key_alias: Option<String>,
    /// The host that runs this one, when discovery itself knows (a synthesized WSL guest).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
    /// Listed, but asked for no MiOS session inventory, and why: a Windows host, or a tailnet
    /// device whose MiOS node service did not answer. It still offers an SSH shell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ssh_only: Option<String>,
    /// It carries one of [tailscale.services].host_tags (a MiOS host by the tailnet's word).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    tagged: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct NestedSession {
    pub seat: String,
    pub user: String,
    pub target: String,
    pub tmux_socket: String,
    pub tmux_root: Option<String>,
    pub sessions: Vec<Session>,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
enum Choice {
    View(MenuView),
    SelectSystem(String),
    GlobalLaunch {
        name: String,
        session: String,
    },
    Notice(String),
    Attach {
        node: usize,
        session: String,
    },
    AttachSocket {
        node: usize,
        socket: String,
        session: String,
    },
    AttachNested {
        socket: String,
        session: String,
        tmux_root: Option<String>,
    },
    New {
        node: usize,
    },
    NewNested {
        socket: String,
        tmux_root: Option<String>,
    },
    /// Open the MiOS AI application workspace, independent of existing session names.
    Workspace,
    App {
        id: String,
    },
    Shell,
    /// A [remote.sessions] entry on one host over one transport (None = no transport).
    Remote {
        node: usize,
        entry: String,
        transport: Option<Kind>,
    },
    /// Cycle where graphical selections open ([remote.sessions] options entry).
    RemoteOptions,
    /// Options: pair a Moonlight client with a host's Sunshine by the PIN Moonlight shows.
    PairStream,
    /// Open or close one branch of the mesh tree (a host, its remote desktop submenu, a group).
    Toggle(String),
    /// A plain ssh login on a host that has no MiOS session inventory.
    SshShell {
        node: usize,
    },
    /// Sign in to a host whose sessions this account could not list (its key refused, the
    /// query timed out): an interactive ssh login that may ask for a password or second factor,
    /// landing in that host's own session selector (a Windows host: its MiOS-Tmux).
    SignIn {
        node: usize,
    },
}

/// Glyphs that the Linux console font cannot draw get ASCII stand-ins there.
struct Glyphs {
    sep: &'static str,
    more: &'static str,
    pick: &'static str,
    help: &'static str,
    /// Tree branch marks: an open branch, a closed one.
    open: &'static str,
    closed: &'static str,
}

const UNICODE: Glyphs = Glyphs {
    sep: "  \u{b7}  ",
    more: "\u{2026}",
    pick: "\u{203a} ",
    help: "\u{2191}\u{2193} PgUp PgDn select \u{b7} Enter open \u{b7} \u{2190}\u{2192} fold \u{b7} / search \u{b7} e apps \u{b7} Tab/n new \u{b7} S-Tab section \u{b7} r refresh \u{b7} s shell",
    open: "\u{25be} ",
    closed: "\u{25b8} ",
};
const ASCII: Glyphs = Glyphs {
    sep: "  -  ",
    more: "...",
    pick: "> ",
    help: "Up/Down PgUp/PgDn select - Enter open - Left/Right fold - / search - e apps - Tab/n new - S-Tab section - r refresh - s shell",
    open: "[-] ",
    closed: "[+] ",
};

fn text<'a>(v: &'a Value, path: &str) -> Result<&'a Value, String> {
    path.split('.')
        .try_fold(v, |cur, key| cur.get(key))
        .ok_or_else(|| format!("missing SSOT key {path}"))
}

fn string(v: &Value, path: &str) -> Result<String, String> {
    text(v, path)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{path} must be a string"))
}

/// The miosd a peer runs `sessions --list` with: `[terminal.remote_login].worker`, which names
/// `${MIOS_TERMINAL_SESSIONS_PROGRAM}`. Resolved first, then held to the rule a peer's own
/// `inventory_program` meets (absolute, no control characters), so a reference to nothing or to
/// a relative name is refused rather than sent to a peer's shell as text.
fn inventory_program(v: &Value) -> Result<String, String> {
    let key = "terminal.remote_login.worker";
    let program = mios_resolver::emit::resolve_sole_reference(v, &string(v, key)?)
        .map_err(|e| format!("{key}: {e}"))?;
    if !Path::new(&program).is_absolute() || program.chars().any(char::is_control) {
        return Err(format!("{key} must be an absolute program"));
    }
    Ok(program)
}

fn integer(v: &Value, path: &str) -> Result<i64, String> {
    text(v, path)?
        .as_integer()
        .ok_or_else(|| format!("{path} must be an integer"))
}

pub(crate) fn color(hex: &str) -> Color {
    let h = hex.trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
    Color::Rgb(byte(0), byte(2), byte(4))
}

/// The terminal this selector is really drawn on. Inside a tmux pane TERM is tmux's own
/// (tmux-256color), which says nothing about the screen: the tmux client attached to that pane
/// may be the Linux console. Ask that client (bounded) and fall back to TERM.
fn effective_term(tmux: &str) -> String {
    effective_term_from(
        std::env::var("TERM").unwrap_or_default(),
        std::env::var_os("TMUX").is_some_and(|v| !v.is_empty()),
        tmux,
    )
}

fn effective_term_from(term: String, in_tmux: bool, tmux: &str) -> String {
    if !in_tmux {
        return term;
    }
    run_bounded(
        Command::new(tmux).args(["display-message", "-p", "#{client_termname}"]),
        Instant::now() + LOCAL_DEADLINE,
    )
    .ok()
    .filter(|out| out.status.success())
    .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    .filter(|client| !client.is_empty())
    .unwrap_or(term)
}

/// The TERM a nested tmux client drawn on the Linux console attaches with, so the inner theme's
/// console test (client_termname) holds and it draws ASCII, not glyphs the console font lacks.
fn console_term(v: &Value) -> String {
    mios_unit_gen::tmux_os::console_terms(v)
        .ok()
        .and_then(|terms| terms.into_iter().find(|t| !t.contains(['*', '?'])))
        .unwrap_or_else(|| "linux".into())
}

fn config(root: &Path) -> Result<Config, String> {
    let v = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
    let ssh = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty()));
    let tmux_binary = string(&v, "keybindings.tmux.desktop.binary")?;
    let console = mios_unit_gen::tmux_os::console_client(&v, &effective_term(&tmux_binary), ssh)?;
    let launcher = mios_resolver::terminal_tuis::launcher(&v)?;
    let catalog = mios_resolver::terminal_tuis::runtime_catalog(&v)?;
    let apps = if launcher.enabled {
        mios_resolver::terminal_tuis::visible(
            &catalog,
            console,
            mios_resolver::terminal_tuis::is_installed,
        )
        .into_iter()
        .map(|t| App {
            id: t.id.clone(),
            label: t.label.clone(),
            section: t.section.clone(),
            mode: t.mode.as_str().into(),
        })
        .collect()
    } else {
        Vec::new()
    };
    let node_os = text(&v, "terminal.sessions.node_os")?
        .as_array()
        .ok_or("terminal.sessions.node_os must be an array")?
        .iter()
        .filter_map(|o| o.as_str().map(str::to_owned))
        .collect();
    let user = string(&v, "terminal.sessions.ssh_user")?;
    let menu: MenuConfig = text(&v, "terminal.sessions.menu")?
        .clone()
        .try_into()
        .map_err(|e| format!("invalid terminal.sessions.menu: {e}"))?;
    if [
        &menu.title,
        &menu.apps_title,
        &menu.systems_title,
        &menu.inventory_program,
        &menu.launch_program,
        &menu.probe_program,
    ]
    .iter()
    .any(|v| v.trim().is_empty() || v.chars().any(char::is_control))
    {
        return Err("terminal.sessions.menu fields must be nonempty printable strings".into());
    }
    let mut menu = menu;
    if let Some(tabs) = menu.tabs.as_mut() {
        if tabs.len() == TABS - 1 {
            tabs.insert(1, "Remote desktop".into());
        }
    }
    if menu.tabs.as_ref().is_some_and(|tabs| {
        tabs.len() != TABS
            || tabs
                .iter()
                .any(|label| label.trim().is_empty() || label.chars().any(char::is_control))
    }) {
        return Err(
            "terminal.sessions.menu.tabs must contain four nonempty printable labels (Systems, Remote desktop, Apps, All)".into(),
        );
    }
    let peers: Vec<PeerConfig> = v
        .get("terminal")
        .and_then(|t| t.get("sessions"))
        .and_then(|t| t.get("peers"))
        .cloned()
        .map(|value| {
            value
                .try_into()
                .map_err(|e| format!("invalid terminal.sessions.peers: {e}"))
        })
        .transpose()?
        .unwrap_or_default();
    let mut names = std::collections::HashSet::new();
    for peer in &peers {
        if peer.node.is_empty()
            || peer
                .node
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
            || !names.insert(peer.label.as_ref().unwrap_or(&peer.node).clone())
            || peer.ssh_port == Some(0)
            || peer
                .label
                .as_ref()
                .is_some_and(|label| label.trim().is_empty() || label.chars().any(char::is_control))
            || peer.ssh_user.as_ref().is_some_and(|user| {
                user.is_empty() || user.chars().any(|ch| ch.is_control() || ch.is_whitespace())
            })
            || peer.address.as_ref().is_some_and(|address| {
                address.is_empty()
                    || address.starts_with('-')
                    || !address
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | ':' | '-' | '_'))
            })
            || [&peer.identity_file, &peer.known_hosts_file]
                .into_iter()
                .flatten()
                .any(|path| !Path::new(path).is_absolute() || path.chars().any(char::is_control))
            || peer.inventory_program.as_ref().is_some_and(|program| {
                !Path::new(program).is_absolute() || program.chars().any(char::is_control)
            })
            || peer.host_key_alias.as_ref().is_some_and(|alias| {
                alias.is_empty()
                    || alias.starts_with('-')
                    || alias
                        .chars()
                        .any(|ch| ch.is_control() || ch.is_whitespace())
            })
        {
            return Err("terminal.sessions.peers needs unique node names, valid identities and absolute inventory programs".into());
        }
    }
    // The selector is every login's entry: a bad catalogue removes only its own rows.
    let (remote, remote_error) = match Catalogue::from_doc(&v) {
        Ok(remote) => (remote, None),
        Err(error) => (None, Some(error)),
    };
    // A broken [windows.remote] probe leaves Windows rows unjudged and says why.
    let (windows_judge, remote_error) = match remote
        .as_ref()
        .map(|_| remote_avail::WindowsJudge::from_doc(&v))
        .transpose()
    {
        Ok(judge) => (judge.flatten(), remote_error),
        Err(error) => (None, remote_error.or(Some(error))),
    };
    let host = remote_avail::HostFacts::probe(Path::new("/sys"), Path::new("/proc"));
    let host_tags = v
        .get("tailscale")
        .and_then(|t| t.get("services"))
        .and_then(|s| s.get("host_tags"))
        .and_then(Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .filter(|tag| tag.starts_with("tag:"))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let hosted_on = match v
        .get("terminal")
        .and_then(|t| t.get("sessions"))
        .and_then(|s| s.get("hosted_on"))
    {
        None => std::collections::BTreeMap::new(),
        Some(table) => {
            let map: std::collections::BTreeMap<String, String> = table
                .clone()
                .try_into()
                .map_err(|e| format!("invalid terminal.sessions.hosted_on: {e}"))?;
            if map.iter().any(|(child, parent)| {
                child == parent
                    || [child, parent].iter().any(|name| {
                        name.is_empty()
                            || name.chars().any(|ch| ch.is_control() || ch.is_whitespace())
                    })
            }) {
                return Err(
                    "terminal.sessions.hosted_on maps node names to other node names".into(),
                );
            }
            map
        }
    };
    Ok(Config {
        host_tags,
        hosted_on,
        guest_suffix: v
            .get("guacamole")
            .and_then(|g| g.get("guest_suffix"))
            .and_then(Value::as_str)
            .filter(|suffix| {
                suffix
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
            })
            .unwrap_or_default()
            .to_owned(),
        guest_ssh_port: v
            .get("ports")
            .and_then(|p| p.get("ssh_wsl"))
            .and_then(Value::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|p| *p > 0),
        windows_accounts: remote
            .as_ref()
            .map(Catalogue::windows_accounts)
            .unwrap_or_default(),
        windows_judge,
        from_tailnet: false,
        windows_host_probe: v
            .get("remote")
            .and_then(|r| r.get("sunshine"))
            .and_then(|s| s.get("windows"))
            .and_then(|w| w.get("host_probe"))
            .and_then(Value::as_str)
            .filter(|p| p.starts_with('/'))
            .unwrap_or_default()
            .to_owned(),
        tailnet: tailnet::Settings::from_doc(&v, host.wsl),
        mesh_identity: mesh_identity(&v, std::env::var_os("HOME").as_deref()),
        root: root.to_path_buf(),
        discovery_timeout_ms: integer(&v, "desktop.launch.overall_timeout_ms")?.clamp(1000, 60000)
            as u64,
        menu,
        socket: string(&v, "terminal.desktop.namespace")?,
        socket_root: string(&v, "terminal.desktop.socket_root")?,
        default_session: string(&v, "terminal.desktop.session")?,
        node_os,
        node_glob: string(&v, "terminal.sessions.node_host_glob")?,
        ssh_user: if user.is_empty() {
            std::env::var("USER").unwrap_or_default()
        } else {
            user
        },
        ssh_port: integer(&v, "terminal.sessions.ssh_port")?,
        ssh_timeout: integer(&v, "terminal.sessions.ssh_timeout_s")?,
        query_timeout: v
            .get("terminal")
            .and_then(|t| t.get("sessions"))
            .and_then(|s| s.get("query_timeout_s"))
            .and_then(Value::as_integer)
            .unwrap_or(0),
        peers,
        inventory_program: inventory_program(&v)?,
        tmux_binary: PathBuf::from(tmux_binary),
        console_term: console_term(&v),
        powershell: string(&v, "paths.powershell_exe")?,
        windows_tmux: string(&v, "terminal.windows.executable")?,
        windows_socket: string(&v, "terminal.desktop.env.windows.namespace")?,
        remote_term: string(&v, "theme.tmux.remote_term")?,
        palette: if console {
            // The kernel console has 8/16 colours: RGB would collapse; mios-controls uses the same set.
            [
                Color::Black,
                Color::White,
                Color::Yellow,
                Color::Gray,
                Color::DarkGray,
            ]
        } else {
            [
                color(&string(&v, "colors.bg").unwrap_or_default()),
                color(&string(&v, "colors.fg").unwrap_or_default()),
                color(&string(&v, "colors.cursor").unwrap_or_default()),
                color(&string(&v, "colors.subtle").unwrap_or_default()),
                color(&string(&v, "colors.muted").unwrap_or_default()),
            ]
        },
        hidden: mios_unit_gen::tmux_os::hidden_session_prefixes(&v)?,
        apps,
        console,
        known_hosts_file: {
            let kh = v
                .get("terminal")
                .and_then(|t| t.get("sessions"))
                .and_then(|s| s.get("known_hosts_file"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(ref p) = kh {
                if !Path::new(p).is_absolute() || p.chars().any(char::is_control) {
                    return Err(
                        "terminal.sessions.known_hosts_file must be an absolute path".into(),
                    );
                }
            }
            kh
        },
        host_ca_enabled: v
            .get("ssh")
            .and_then(|s| s.get("host_ca"))
            .and_then(|h| h.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        node_port: v
            .get("ports")
            .and_then(|p| p.get("node"))
            .and_then(Value::as_integer)
            .and_then(|n| u16::try_from(n).ok())
            .filter(|p| *p > 0)
            .unwrap_or(8650),
        require_node_probe: v
            .get("terminal")
            .and_then(|t| t.get("sessions"))
            .and_then(|s| s.get("require_node_probe"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        virtualization: if remote.is_some() {
            detect_virtualization()
        } else {
            String::new()
        },
        // The same report `mios-gen remote-desktop transports` prints: hardware, units,
        // programs, the Windows forward of a WSL guest, and what is live here now.
        availability: remote.as_ref().and_then(|_| {
            let live = remote_avail::Live::probe(&v, root, Path::new("/proc"));
            remote_avail::report(&v, Some(root), &host, &live, None).ok()
        }),
        remote,
        remote_error,
    })
}

/// [terminal.sessions].mesh_identity_file for this caller ("~/" = its `home`), when the file
/// exists (`mios-ssh-ca mesh-identity` makes it).
fn mesh_identity(v: &Value, home: Option<&std::ffi::OsStr>) -> Option<String> {
    let file = v
        .get("terminal")?
        .get("sessions")?
        .get("mesh_identity_file")?
        .as_str()?;
    let path = match file.strip_prefix("~/") {
        Some(rest) => Path::new(home?).join(rest),
        None => PathBuf::from(file),
    };
    let text = path.to_str()?.to_owned();
    (path.is_absolute() && path.is_file() && !text.chars().any(char::is_control)).then_some(text)
}

/// systemd-detect-virt prints "none" on bare metal (exiting 1); an absent tool is unknown.
fn detect_virtualization() -> String {
    run_bounded(
        &mut Command::new("systemd-detect-virt"),
        Instant::now() + LOCAL_DEADLINE,
    )
    .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    .unwrap_or_default()
}

fn local_roles(c: &Config, tags: &[String]) -> Vec<String> {
    c.remote
        .as_ref()
        .map(|catalogue| {
            catalogue.roles_for(&Facts {
                tags,
                virtualization: Some(c.virtualization.as_str()).filter(|v| !v.is_empty()),
                blade_markers: Some(blade_markers(&c.root)),
                ..Facts::default()
            })
        })
        .unwrap_or_default()
}

/// Whether this node names a Blade capability in etc/mios/blade.d under the selector's root.
fn blade_markers(root: &Path) -> bool {
    std::fs::read_dir(root.join("etc/mios/blade.d"))
        .is_ok_and(|mut entries| entries.next().is_some())
}

/// Internal sessions (float shells, worker parking) are never offered for attaching.
fn visible_sessions(c: &Config, sessions: Vec<Session>) -> Vec<Session> {
    sessions
        .into_iter()
        .filter(|s| !mios_unit_gen::tmux_os::is_hidden_session(&c.hidden, &s.name))
        .collect()
}

fn parse_sessions(out: &str) -> Vec<Session> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            Some(Session {
                name: f.next()?.to_owned(),
                windows: f.next()?.parse().ok()?,
                attached: f.next()? != "0",
                socket: None,
                target: None,
                unavailable: None,
            })
        })
        .collect()
}

fn glob(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern.eq_ignore_ascii_case(name),
        Some((pre, post)) => {
            let n = name.to_ascii_lowercase();
            n.len() >= pre.len() + post.len()
                && n.starts_with(&pre.to_ascii_lowercase())
                && n.ends_with(&post.to_ascii_lowercase())
        }
    }
}

/// Run `cmd` to completion or until `deadline`, whichever comes first. The child runs in its
/// own process group (so it never reads the selector's tty and never receives its job-control
/// signals); at the deadline the whole group is SIGKILLed and reaped, and Err("timed out").
pub(crate) fn run_bounded(cmd: &mut Command, deadline: Instant) -> Result<Output, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => break None,
        }
    };
    let Some(status) = status else {
        // SAFETY: kill(2) on the child's own process group (pgid == child pid via process_group(0)).
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
        return Err("timed out".into());
    };
    Ok(Output {
        status,
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// POSIX shell single-quoting: `'` becomes `'\''`, so any string is one literal word.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Machine records retain UTF-8 and field separators even for a C-locale caller.
/// Human attach/new-session clients keep their own terminal encoding policy.
pub(crate) fn tmux_query_command() -> Command {
    let mut command = Command::new("tmux");
    command.arg("-u");
    command
}

fn local_sessions(c: &Config) -> Result<Vec<Session>, String> {
    let out = run_bounded(
        tmux_query_command()
            .env("TMUX_TMPDIR", &c.socket_root)
            .args(["-L", &c.socket, "list-sessions", "-F", FORMAT]),
        Instant::now() + LOCAL_DEADLINE,
    )
    .map_err(|e| format!("tmux: {e}"))?;
    // No server yet is an empty list, not an error.
    let mut sessions = visible_sessions(c, parse_sessions(&String::from_utf8_lossy(&out.stdout)));
    if let Ok(doc) = mios_resolver::resolve_merged(Some(&c.root), false) {
        sessions.extend(crate::desktop::discover_sessions(
            &c.root,
            &doc,
            LOCAL_DEADLINE,
        ));
    }
    Ok(sessions)
}

fn peer_config<'a>(c: &'a Config, name: &str, address: &str) -> Option<&'a PeerConfig> {
    c.peers
        .iter()
        .find(|peer| peer.label.as_deref().unwrap_or(&peer.node) == name || peer.node == address)
}

/// [`ssh_args`] for a listed host: its own port and host key name where discovery fixed them
/// (a WSL guest behind its Windows host's forward).
fn node_ssh_args(c: &Config, node: &Node) -> Vec<String> {
    ssh_args_with(
        c,
        &node.address,
        &node.name,
        node.ssh_port,
        node.host_key_alias.as_deref(),
    )
}

/// [`node_ssh_args`] for an interactive sign-in: the same host, port, keys and host-key trust,
/// but ssh may prompt (BatchMode off), so a password or keyboard-interactive login works where
/// the mesh key alone was refused.
fn sign_in_ssh_args(c: &Config, node: &Node) -> Vec<String> {
    node_ssh_args(c, node)
        .into_iter()
        .map(|arg| {
            if arg == "BatchMode=yes" {
                "BatchMode=no".into()
            } else {
                arg
            }
        })
        .collect()
}

fn ssh_args(c: &Config, address: &str, name: &str) -> Vec<String> {
    ssh_args_with(c, address, name, None, None)
}

/// [`ssh_args`] with the port and the host key's name fixed by the caller: a WSL guest's own
/// sshd behind its Windows host's port forward is dialled on the forwarded port, and its host
/// key is trusted under the guest's own name rather than the Windows host's address.
fn ssh_args_with(
    c: &Config,
    address: &str,
    name: &str,
    port: Option<u16>,
    alias: Option<&str>,
) -> Vec<String> {
    let peer = peer_config(c, name, address);
    let user = peer
        .and_then(|p| p.ssh_user.as_deref())
        .unwrap_or(&c.ssh_user);
    let port = port
        .or_else(|| peer.and_then(|p| p.ssh_port))
        .map(i64::from)
        .unwrap_or(c.ssh_port);
    let mut args = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        format!("ConnectTimeout={}", c.ssh_timeout),
        "-o".into(),
        format!("ServerAliveInterval={SERVER_ALIVE_INTERVAL_S}"),
        "-o".into(),
        format!("ServerAliveCountMax={SERVER_ALIVE_COUNT_MAX}"),
        "-p".into(),
        port.to_string(),
        "-l".into(),
        user.into(),
    ];
    if let Some(path) = peer.and_then(|p| p.identity_file.as_deref()) {
        args.extend([
            "-i".into(),
            path.into(),
            "-o".into(),
            "IdentitiesOnly=yes".into(),
        ]);
    } else if let Some(path) = c.mesh_identity.as_deref() {
        // Beside ssh's own default keys (no IdentitiesOnly): a key a peer already trusts still works.
        args.extend(["-i".into(), path.into()]);
    }
    if let Some(path) = c.known_hosts_file.as_deref().filter(|p| !p.is_empty()) {
        args.extend(["-o".into(), format!("GlobalKnownHostsFile={path}")]);
    }
    if let Some(path) = peer.and_then(|p| p.known_hosts_file.as_deref()) {
        args.extend(["-o".into(), format!("UserKnownHostsFile={path}")]);
    }
    if let Some(alias) = alias.or_else(|| peer.and_then(|p| p.host_key_alias.as_deref())) {
        args.extend(["-o".into(), format!("HostKeyAlias={alias}")]);
    } else if peer.is_none()
        && c.host_ca_enabled
        && !name.is_empty()
        && !name.starts_with('-')
        && !name.chars().any(|ch| ch.is_control() || ch.is_whitespace())
    {
        args.extend(["-o".into(), format!("HostKeyAlias={name}")]);
    }
    args.extend([
        "-o".into(),
        "StrictHostKeyChecking=yes".into(),
        address.into(),
    ]);
    args
}

fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The read-only Windows facts a Windows host's rows are judged by (no elevation, nothing
/// changed): the console user and each MiOS account's PrincipalSource (Get-LocalUser), printed
/// as one marked JSON line before the tmux listing. It never throws: a host that cannot say
/// prints no line, and its rows are judged on the TCP probe alone.
fn windows_facts_script(c: &Config) -> String {
    let names: Vec<String> = c
        .windows_accounts
        .iter()
        .map(|name| powershell_quote(name))
        .collect();
    format!(
        "try {{ $mf=@{{console_user='';accounts=@{{}}}}; try {{ $mf.console_user=[string](Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction Stop).UserName }} catch {{}}; foreach ($mn in @({})) {{ $mu=Get-LocalUser -Name $mn -ErrorAction SilentlyContinue -ErrorVariable me; if ($mu) {{ $mf.accounts[$mn]=[string]$mu.PrincipalSource }} elseif ($me -and [string]$me[0].FullyQualifiedErrorId -like 'UserNotFound*') {{ $mf.accounts[$mn]='Missing' }} }}; Write-Output ({} + ($mf | ConvertTo-Json -Compress)) }} catch {{}}; ",
        names.join(","),
        powershell_quote(remote_avail::WINDOWS_FACTS_MARKER)
    )
}

fn windows_inventory_command(c: &Config) -> String {
    let script = format!(
        "$ErrorActionPreference='Stop'; {}& {} -L {} list-sessions -F '{}'; if ($LASTEXITCODE -ne 0) {{ exit $LASTEXITCODE }}",
        windows_facts_script(c), powershell_quote(&c.windows_tmux), powershell_quote(&c.windows_socket), FORMAT
    );
    format!(
        "{} -NoLogo -NoProfile -NonInteractive -Command {}",
        shell_quote(&c.powershell),
        shell_quote(&script)
    )
}

fn base64_bytes(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as usize;
        let b = chunk.get(1).copied().unwrap_or(0) as usize;
        let d = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(TABLE[a >> 2] as char);
        out.push(TABLE[((a & 3) << 4) | (b >> 4)] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((b & 15) << 2) | (d >> 6)] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[d & 63] as char
        } else {
            '='
        });
    }
    out
}

fn native_windows_command(c: &Config, session: Option<&str>) -> String {
    let action = match session {
        Some(session) => format!("attach-session -t {}", powershell_quote(session)),
        None => format!("list-sessions -F {}", powershell_quote(FORMAT)),
    };
    // The listing (not an attach) carries the host's read-only facts line first.
    let facts = if session.is_none() {
        windows_facts_script(c)
    } else {
        String::new()
    };
    let script = format!(
        "$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; {facts}$exe=(Get-Command {} -CommandType Application -ErrorAction Stop).Source; $item=Get-Item -LiteralPath $exe -Force; if($item.LinkType -eq 'SymbolicLink' -and $item.Target){{$exe=[string]@($item.Target)[0]}}; $env:TERM={}; & $exe -L {} {}; exit $LASTEXITCODE",
        powershell_quote(&c.windows_tmux), powershell_quote(&c.remote_term), powershell_quote(&c.windows_socket), action
    );
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let powershell = Path::new(&c.powershell)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("powershell.exe");
    format!(
        "{powershell} -NoLogo -NoProfile -NonInteractive -EncodedCommand {}",
        base64_bytes(&bytes)
    )
}

/// A Windows peer's tmux sessions (or why it lists none) and the facts line its listing printed.
fn windows_sessions(
    c: &Config,
    node: &Node,
    deadline: Instant,
) -> (
    Result<Vec<Session>, String>,
    Option<remote_avail::WindowsFacts>,
) {
    let native = peer_config(c, &node.name, &node.address)
        .is_some_and(|peer| peer.backend == PeerBackend::NativeWindows);
    let out = match run_bounded(
        Command::new("ssh")
            .args(node_ssh_args(c, node))
            .arg(if native {
                native_windows_command(c, None)
            } else {
                windows_inventory_command(c)
            }),
        deadline,
    ) {
        Ok(out) => out,
        Err(error) => return (Err(error), None),
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let facts = remote_avail::WindowsFacts::from_output(&stdout);
    if !out.status.success() {
        return (
            Err(String::from_utf8_lossy(&out.stderr)
                .lines()
                .last()
                .unwrap_or("Windows inventory unavailable")
                .trim()
                .into()),
            facts,
        );
    }
    let listing: Vec<&str> = stdout
        .lines()
        .filter(|line| !line.starts_with(remote_avail::WINDOWS_FACTS_MARKER))
        .collect();
    let mut sessions = visible_sessions(c, parse_sessions(&listing.join("\n")));
    if !native && sessions.is_empty() {
        return (
            Err(
                "No live native Windows sessions; creation requires the native Windows endpoint"
                    .into(),
            ),
            facts,
        );
    }
    for session in sessions.iter_mut().filter(|_| !native) {
        session.unavailable = Some("Native Windows session is live; attach needs an authorized Windows ConPTY endpoint. Linux SSH PTY cannot attach it.".into());
    }
    (Ok(sessions), facts)
}

/// The name a Windows host's reasons give it: its computer name, else what the selector shows.
fn windows_display_name(node: &Node) -> String {
    [
        node.host_name.as_str(),
        node.dns_name.split('.').next().unwrap_or_default(),
        node.name.as_str(),
    ]
    .into_iter()
    .find(|name| !name.is_empty())
    .unwrap_or_default()
    .to_owned()
}

/// A Windows peer, judged ([windows.remote] probe): its inventory over ssh and -- at the same
/// time, from this host -- how its RDP and Sunshine ports answer. Its rows are judged even when
/// it lists no tmux session.
fn windows_peer(c: &Config, node: &Node, deadline: Instant) -> PeerInventory {
    let (listing, facts, reach) = std::thread::scope(|scope| {
        let probe = c.windows_judge.as_ref().map(|judge| {
            let timeout = judge
                .timeout
                .min(deadline.saturating_duration_since(Instant::now()))
                .max(Duration::from_millis(50));
            let address = node.address.clone();
            scope.spawn(move || remote_avail::probe_tcp(&address, &judge.ports, timeout))
        });
        let (listing, facts) = windows_sessions(c, node, deadline);
        let reach = probe.and_then(|dial| dial.join().ok()).unwrap_or_default();
        (listing, facts, reach)
    });
    let availability = c.windows_judge.as_ref().map(|judge| {
        judge.report(
            &windows_display_name(node),
            facts.as_ref(),
            &reach,
            c.from_tailnet,
        )
    });
    match listing {
        Ok(sessions) => PeerInventory {
            sessions,
            availability,
            error: None,
            roles: Vec::new(),
            ssh_port: None,
        },
        Err(error) => PeerInventory {
            sessions: Vec::new(),
            availability,
            error: Some(error),
            roles: Vec::new(),
            ssh_port: None,
        },
    }
}

/// A peer's answer: its sessions and, from a MiOS node new enough to say, what it can serve;
/// `error` = why it lists no session although it answered (a Windows host judged regardless);
/// `ssh_port` = the verified fallback SSH port that answered, persisted on `Node` so attach,
/// new-session, and pairing reuse the exact same trusted transport.
#[derive(Default)]
struct PeerInventory {
    sessions: Vec<Session>,
    availability: Option<Report>,
    error: Option<String>,
    /// The roles a MiOS peer reports for itself; empty = the viewer's tailnet facts decide.
    roles: Vec<String>,
    /// Resolved SSH port when a fallback transport succeeded (None = default/configured port).
    ssh_port: Option<u16>,
}

impl From<Vec<Session>> for PeerInventory {
    fn from(sessions: Vec<Session>) -> Self {
        Self {
            sessions,
            availability: None,
            error: None,
            roles: Vec::new(),
            ssh_port: None,
        }
    }
}

/// A peer's `sessions --list --local` answer: its own node's sessions and availability probe.
fn peer_inventory(c: &Config, value: &serde_json::Value) -> Result<PeerInventory, String> {
    let mut sessions = Vec::new();
    let mut availability = None;
    let mut roles: Vec<String> = Vec::new();
    for node in value["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| node["local"] == true)
    {
        for item in node["sessions"].as_array().into_iter().flatten() {
            sessions.push(
                serde_json::from_value::<Session>(item.clone())
                    .map_err(|error| error.to_string())?,
            );
        }
        // The peer's own probe: an unreadable one is the same as none (its roles decide).
        availability = availability
            .or_else(|| serde_json::from_value::<Report>(node["availability"].clone()).ok());
        // Its own roles: only ids this catalogue knows, so an older or newer peer cannot invent one.
        for role in node["roles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str())
        {
            let known = c
                .remote
                .as_ref()
                .is_some_and(|catalogue| catalogue.roles.iter().any(|known| known.id == role));
            if known && !roles.iter().any(|r| r == role) {
                roles.push(role.to_owned());
            }
        }
    }
    Ok(PeerInventory {
        sessions: visible_sessions(c, sessions),
        availability,
        error: None,
        roles,
        ssh_port: None,
    })
}

/// Candidate SSH ports for a native peer's inventory, in order.
/// A peer whose port is explicitly pinned (via discovery, e.g. a WSL guest on `[ports].ssh_wsl`,
/// or via `[[terminal.sessions.peers]].ssh_port`) tries only that port. Otherwise the primary
/// mesh sshd port (`[terminal.sessions].ssh_port`) is tried first, followed by the protocol-pinned
/// standard SSH transport (`[ports].ssh_wsl`, which Tailscale SSH intercepts on tailnet nodes)
/// under the exact same `BatchMode=yes` and `StrictHostKeyChecking=yes` guarantees.
fn candidate_ssh_ports(c: &Config, node: &Node) -> Vec<u16> {
    let peer = peer_config(c, &node.name, &node.address);
    if let Some(port) = node.ssh_port.or_else(|| peer.and_then(|p| p.ssh_port)) {
        return vec![port];
    }
    let Ok(primary @ 1..) = u16::try_from(c.ssh_port) else {
        return Vec::new();
    };
    let mut ports = vec![primary];
    if let Some(standard) = c.guest_ssh_port {
        if standard > 0 && !ports.contains(&standard) {
            ports.push(standard);
        }
    }
    ports
}

/// Whether ssh stderr reports a host-key verification or identity trust failure.
/// Trust failures always fail closed and never trigger a port fallback.
fn ssh_trust_failure(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("host key verification failed")
        || lower.contains("remote host identification has changed")
        || lower.contains("no matching host key")
        || lower.contains("host key for")
        || lower.contains("strict checking")
        || lower.contains("offending")
        || lower.contains("dns spoofing")
}

/// OpenSSH exits with 255 for a transport failure. Never retry arbitrary diagnostics
/// from the remote inventory program or local key files on another port.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SshRetry {
    AuthDenied,
    Refused,
}

fn ssh_retry(status: Option<i32>, stderr: &str) -> Option<SshRetry> {
    if status != Some(255) || ssh_trust_failure(stderr) {
        return None;
    }
    let line = stderr.lines().last()?.trim();
    if let Some((target, methods)) = line.split_once(": Permission denied (") {
        if target.contains('@') && methods.ends_with(").") {
            return Some(SshRetry::AuthDenied);
        }
    }
    if line.starts_with("ssh: connect to host ") && line.ends_with(": Connection refused") {
        return Some(SshRetry::Refused);
    }
    None
}

fn remote_sessions(c: &Config, node: &Node, deadline: Instant) -> Result<PeerInventory, String> {
    remote_sessions_with(c, node, deadline, |args, remote, until| {
        run_bounded(Command::new("ssh").args(args).arg(remote), until)
    })
}

fn remote_sessions_with<F>(
    c: &Config,
    node: &Node,
    deadline: Instant,
    run_ssh: F,
) -> Result<PeerInventory, String>
where
    F: Fn(&[String], &str, Instant) -> Result<Output, String>,
{
    if peer_config(c, &node.name, &node.address).is_some_and(|peer| {
        matches!(
            peer.backend,
            PeerBackend::WindowsInterop | PeerBackend::NativeWindows
        )
    }) {
        return Ok(windows_peer(c, node, deadline));
    }

    let ports = candidate_ssh_ports(c, node);
    if ports.is_empty() {
        return Err("terminal.sessions.ssh_port is not a port".into());
    }
    let remote = inventory_command(&inventory_programs(c, node));
    let mut first_error: Option<String> = None;
    let mut first_was_auth = false;

    for (idx, port) in ports.iter().copied().enumerate() {
        if idx > 0 && Instant::now() >= deadline {
            break;
        }
        let args = ssh_args_with(
            c,
            &node.address,
            &node.name,
            Some(port),
            node.host_key_alias.as_deref(),
        );
        let out = match run_ssh(&args, &remote, deadline) {
            Ok(out) => out,
            Err(e) => {
                return Err(if idx > 0 {
                    first_error.unwrap_or_else(|| format!("ssh: {e}"))
                } else {
                    format!("ssh: {e}")
                });
            }
        };
        if out.status.success() {
            let value: serde_json::Value = serde_json::from_slice(&out.stdout)
                .map_err(|error| format!("native session inventory: {error}"))?;
            let mut inventory = peer_inventory(c, &value)?;
            if idx > 0 {
                inventory.ssh_port = Some(port);
            }
            return Ok(inventory);
        }
        let error = String::from_utf8_lossy(&out.stderr);
        if out.status.code() == Some(2) && error.contains("unexpected argument '--local'") {
            // Older MiOS nodes retain their legacy human inventory. Resolve their own
            // SSOT socket policy over the exact same verified SSH transport.
            let legacy = format!(
                "r=$(/usr/bin/mios-toml-get terminal.desktop socket_root) && s=$(/usr/bin/mios-toml-get terminal.desktop namespace) && TMUX_TMPDIR=\"$r\" tmux -u -L \"$s\" list-sessions -F {} 2>/dev/null; true",
                shell_quote(FORMAT)
            );
            let out = run_ssh(&args, &legacy, deadline)
                .map_err(|e| format!("legacy session inventory: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().into());
            }
            let mut inventory: PeerInventory =
                visible_sessions(c, parse_sessions(&String::from_utf8_lossy(&out.stdout))).into();
            if idx > 0 {
                inventory.ssh_port = Some(port);
            }
            return Ok(inventory);
        }
        let last_line = error
            .lines()
            .last()
            .unwrap_or("unreachable")
            .trim()
            .to_owned();
        let retry = ssh_retry(out.status.code(), &error);
        if idx == 0 {
            if retry.is_none() || ports.len() == 1 {
                return Err(last_line);
            }
            first_error = Some(last_line);
            first_was_auth = retry == Some(SshRetry::AuthDenied);
            continue;
        }
        if first_was_auth && retry == Some(SshRetry::Refused) {
            return Err(first_error.unwrap_or(last_line));
        }
        return Err(last_line);
    }

    Err(first_error.unwrap_or_else(|| "unreachable".into()))
}

/// The programs a peer's native inventory is asked of, in order: its own route's
/// `inventory_program`, then this node's ([terminal.remote_login].worker), deduplicated. A route
/// can name a helper that falls behind the peer's SSOT (an old miosd copy that can no longer
/// parse [terminal.sessions.menu]); the peer's installed worker then still answers.
fn inventory_programs(c: &Config, node: &Node) -> Vec<String> {
    let mut programs: Vec<String> = Vec::new();
    let own =
        peer_config(c, &node.name, &node.address).and_then(|peer| peer.inventory_program.clone());
    for program in own.into_iter().chain([c.inventory_program.clone()]) {
        if !programs.contains(&program) {
            programs.push(program);
        }
    }
    programs
}

/// One remote shell command trying each program in turn: the first whose `sessions --list
/// --local` prints a JSON object answers (exit 0); a missing program is skipped, and a failing
/// one leaves its stderr and status, so the last failure is what the selector reports (and an
/// older miosd's "unexpected argument '--local'" still selects the legacy listing).
fn inventory_command(programs: &[String]) -> String {
    let list: Vec<String> = programs.iter().map(|p| shell_quote(p)).collect();
    format!(
        "s=127; for p in {}; do [ -x \"$p\" ] || continue; o=$(\"$p\" sessions --root / --list --local); s=$?; if [ $s -eq 0 ]; then case $o in '{{'*) printf '%s\\n' \"$o\"; exit 0;; esac; echo \"$p: no session inventory in its answer\" >&2; s=3; fi; done; exit $s",
        list.join(" ")
    )
}

/// Deadline for one whole tailnet sweep (see PEER_DEADLINE_GRACE): query_timeout_s, but never
/// less than the connect timeout plus the round-trip grace.
fn peer_deadline(c: &Config) -> Duration {
    let floor = Duration::from_secs(c.ssh_timeout.clamp(1, 60) as u64) + PEER_DEADLINE_GRACE;
    floor.max(Duration::from_secs(c.query_timeout.clamp(0, 120) as u64))
}

/// This node only (bounded; shown before any peer answers).
fn local_node(c: &Config) -> Node {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_default()
        .trim()
        .to_owned();
    let (sessions, error) = match local_sessions(c) {
        Ok(s) => (s, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    Node {
        host_name: host.clone(),
        name: host,
        address: String::new(),
        local: true,
        online: true,
        error,
        sessions,
        roles: local_roles(c, &[]),
        availability: c.availability.clone(),
        ..Node::default()
    }
}

/// This node's tailnet identity, from the same view as the peer sweep. A WSL guest seen through
/// its Windows host has no node of its own: only its reach (that host's address).
#[derive(Clone, Default)]
struct SelfView {
    dns_name: String,
    host_name: String,
    address: String,
    tags: Vec<String>,
    /// How a client reaches this node, or why the view lists no tailnet.
    reach: Option<remote_avail::TailnetReach>,
}

fn string_list(value: &serde_json::Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// A recorded `tailscale status --json` of this node's own tailscaled.
#[cfg(test)]
fn own_view(status_stdout: &[u8]) -> tailnet::View {
    tailnet::View::from_status(
        Source::Tailscaled,
        serde_json::from_slice(status_stdout).unwrap_or_default(),
    )
}

#[cfg(test)]
fn self_view(status_stdout: &[u8]) -> SelfView {
    self_view_of(&own_view(status_stdout))
}

fn self_view_of(view: &tailnet::View) -> SelfView {
    let me = view.own();
    let text = |key: &str| {
        me.and_then(|node| node.get(key))
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    SelfView {
        dns_name: text("DNSName").trim_end_matches('.').to_owned(),
        host_name: text("HostName"),
        address: me.and_then(tailnet::ipv4).unwrap_or_default(),
        tags: me.map(|node| string_list(node, "Tags")).unwrap_or_default(),
        reach: Some(view.reach()),
    }
}

/// What the selector says about this node's reach: through its Windows host's port forward,
/// or why it sees no tailnet. A node on the tailnet itself needs no word.
fn reach_note(reach: &remote_avail::TailnetReach) -> Option<String> {
    match (&reach.reason, reach.via.as_str()) {
        (Some(reason), _) => Some(format!("no tailnet view: {reason}")),
        (None, "windows-host") => Some(format!(
            "reached through the port forward of {}",
            reach.host
        )),
        _ => None,
    }
}

/// The local node learns its MagicDNS name, tag roles and reach when the tailnet view arrives;
/// its availability report (in the `--list` inventory) carries the reach too.
fn apply_self(c: &Config, local: &mut Node, view: &SelfView) {
    local.dns_name = view.dns_name.clone();
    local.roles = local_roles(c, &view.tags);
    local.tailnet = view.reach.as_ref().and_then(reach_note);
    if let (Some(report), Some(reach)) = (local.availability.as_mut(), &view.reach) {
        report.tailnet = Some(reach.clone());
    }
}

/// The selector's view of a node: its own availability report when it gave one, else what its
/// roles' hardware is assumed to allow (MiOS-DEV's WSL guest, a Blade's bare metal).
fn remote_host(c: &Config, node: &Node) -> Host {
    Host {
        name: node.name.clone(),
        host_name: node.host_name.clone(),
        dns_name: node.dns_name.clone(),
        address: node.address.clone(),
        roles: node.roles.clone(),
        availability: node.availability.clone().or_else(|| {
            c.remote
                .as_ref()
                .and_then(|catalogue| catalogue.assumed_report(&node.roles))
        }),
    }
}

fn nested_sessions_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("MIOS_NESTED_SESSIONS_DIR") {
        std::path::PathBuf::from(d)
    } else if let Ok(rt) = std::env::var("XDG_RUNTIME_DIR") {
        std::path::PathBuf::from(rt).join("mios/nested-sessions")
    } else {
        std::path::PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() }))
            .join("mios/nested-sessions")
    }
}

fn launcher_pid_alive(entry: &serde_json::Value) -> bool {
    let Some(pid) = entry
        .get("launcher_pid")
        .and_then(|v| v.as_u64())
        .map(|p| p as u32)
    else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    if let Some(expected_start) = entry.get("launcher_start").and_then(|v| v.as_u64()) {
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some((_, rest)) = stat.rsplit_once(')') {
                let actual_start = rest
                    .split_whitespace()
                    .nth(19)
                    .and_then(|f| f.parse::<u64>().ok());
                return actual_start == Some(expected_start);
            }
        }
        false
    } else {
        Path::new(&format!("/proc/{pid}")).exists()
    }
}

fn discover_nested(c: &Config) -> Vec<NestedSession> {
    let dir = nested_sessions_dir();
    let entries = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let data = match std::fs::read_to_string(&p) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let val: serde_json::Value = match serde_json::from_str(&data) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if !launcher_pid_alive(&val) {
            continue;
        }
        let seat = val
            .get("seat")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let user = val
            .get("user")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let target = val
            .get("target")
            .or_else(|| val.get("layout"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let tmux_socket = if let Some(sock) = val.get("tmux_socket").and_then(|v| v.as_str()) {
            sock.to_owned()
        } else if let Some(desc_path) = val.get("descriptor").and_then(|v| v.as_str()) {
            std::fs::read_to_string(desc_path)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|d| {
                    d.get("tmux_socket")
                        .and_then(|v| v.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| {
                    if !seat.is_empty() {
                        format!("mios-nested-{seat}")
                    } else {
                        "mios-nested".to_owned()
                    }
                })
        } else if !seat.is_empty() {
            format!("mios-nested-{seat}")
        } else {
            "mios-nested".to_owned()
        };
        let tmux_root = val
            .get("runtime")
            .and_then(|v| v.as_str())
            .map(|r| format!("{r}/tmux"))
            .filter(|p| std::path::Path::new(p).exists())
            .or_else(|| {
                val.get("tmux_root")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            });

        let root = tmux_root.as_deref().unwrap_or(&c.socket_root);
        let mut cmd = tmux_query_command();
        cmd.env("TMUX_TMPDIR", root)
            .args(["-L", &tmux_socket, "list-sessions", "-F", FORMAT]);
        let sessions = match run_bounded(&mut cmd, Instant::now() + LOCAL_DEADLINE) {
            Ok(output) => {
                visible_sessions(c, parse_sessions(&String::from_utf8_lossy(&output.stdout)))
            }
            Err(_) => Vec::new(),
        };

        out.push(NestedSession {
            seat,
            user,
            target,
            tmux_socket,
            tmux_root,
            sessions,
        });
    }
    out.sort_by(|a, b| a.seat.cmp(&b.seat).then(a.tmux_socket.cmp(&b.tmux_socket)));
    out
}

/// This node first, then tailnet MiOS nodes queried in parallel (bounded by peer_deadline).
fn discover(c: &Config) -> Vec<Node> {
    let mut local = local_node(c);
    let (view, peers) = tailnet_view(c, Instant::now() + peer_deadline(c));
    apply_self(c, &mut local, &view);
    let mut nodes = vec![local];
    nodes.extend(peers);
    nodes
}

/// Label a peer by its tailnet machine name (unique) rather than its OS hostname, which
/// repeats across machines (three peers all reporting "fedora").
fn peer_name(dns_name: &str, host_name: &str) -> String {
    dns_name
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(host_name)
        .to_owned()
}

const MIOS_NODE_MAGIC: u16 = 0x4D49;
const MIOS_NODE_VERSION: u8 = 0x01;
const MIOS_NODE_HEADER_SIZE: usize = 16;
const MIOS_NODE_STATE_SYNC: u8 = 0x05;
const MIOS_NODE_STATE_ACK: u8 = 0x06;
const MIOS_NODE_EMPTY_SYNC: &[u8] = br#"{"vector_clock":{"clocks":{}},"mutations":[]}"#;

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = flate2::Crc::new();
    crc.update(bytes);
    crc.sum()
}

fn encode_state_sync_probe() -> Vec<u8> {
    let payload = MIOS_NODE_EMPTY_SYNC;
    let mut buf = vec![0u8; MIOS_NODE_HEADER_SIZE + payload.len()];
    buf[0..2].copy_from_slice(&MIOS_NODE_MAGIC.to_be_bytes());
    buf[2] = MIOS_NODE_VERSION;
    buf[3] = MIOS_NODE_STATE_SYNC;
    buf[4..8].copy_from_slice(&0u32.to_be_bytes());
    buf[8..12].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    buf[12..16].copy_from_slice(&crc32_ieee(payload).to_be_bytes());
    buf[MIOS_NODE_HEADER_SIZE..].copy_from_slice(payload);
    buf
}

fn decode_state_ack_probe(buf: &[u8]) -> bool {
    if buf.len() < MIOS_NODE_HEADER_SIZE {
        return false;
    }
    if u16::from_be_bytes([buf[0], buf[1]]) != MIOS_NODE_MAGIC
        || buf[2] != MIOS_NODE_VERSION
        || buf[3] != MIOS_NODE_STATE_ACK
    {
        return false;
    }
    let payload_len = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]) as usize;
    if buf.len() < MIOS_NODE_HEADER_SIZE.saturating_add(payload_len) {
        return false;
    }
    let checksum = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
    let payload = &buf[MIOS_NODE_HEADER_SIZE..MIOS_NODE_HEADER_SIZE + payload_len];
    if crc32_ieee(payload) != checksum {
        return false;
    }
    serde_json::from_slice::<serde_json::Value>(payload)
        .ok()
        .is_some_and(|doc| {
            doc.get("node_id").and_then(|v| v.as_u64()).is_some()
                && doc.get("applied_count").and_then(|v| v.as_u64()).is_some()
        })
}

fn probe_mios_node_udp(address: &str, port: u16, deadline: Instant) -> bool {
    use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};

    let Ok(mut addrs) = (address, port).to_socket_addrs() else {
        return false;
    };
    let Some(target) = addrs.next() else {
        return false;
    };
    let bind_addr: SocketAddr = if target.is_ipv4() {
        ([0, 0, 0, 0], 0).into()
    } else {
        ([0u16; 8], 0).into()
    };
    let Ok(sock) = UdpSocket::bind(bind_addr) else {
        return false;
    };
    let frame = encode_state_sync_probe();
    let mut buf = [0u8; 2048];
    for _attempt in 0..2 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let step = remaining.min(Duration::from_millis(400));
        if sock.set_read_timeout(Some(step)).is_err() {
            return false;
        }
        if sock.send_to(&frame, target).is_err() {
            return false;
        }
        if let Ok((n, _)) = sock.recv_from(&mut buf) {
            return decode_state_ack_probe(&buf[..n]);
        }
    }
    false
}

/// Parse a recorded `tailscale status --json` of this node's own tailscaled.
#[cfg(test)]
fn collect_tailscale_candidates(c: &Config, status_stdout: &[u8]) -> Vec<(Node, bool)> {
    collect_view_candidates(c, &own_view(status_stdout))
}

/// One tailnet node as `(Node, configured)` candidates: one per [[terminal.sessions.peers]]
/// route naming it, else itself. A peer carrying one of [tailscale.services].host_tags is a
/// MiOS host and is always kept (offline, or Windows: then listed without a MiOS inventory),
/// and a tagged Windows host holding a role that is reached through it (MiOS-DEV) also brings
/// its WSL guest, "<host><guest_suffix>", on its forward of [ports].ssh_wsl. Any other
/// unconfigured peer that is offline, or whose OS or HostName is no MiOS node's, is dropped; a
/// WSL guest's Windows host (`windows_host`) never is.
fn peer_candidates(c: &Config, peer: &serde_json::Value, windows_host: bool) -> Vec<(Node, bool)> {
    let field = |k: &str| {
        peer.get(k)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned()
    };
    let name = peer_name(&field("DNSName"), &field("HostName"));
    let routes: Vec<_> = c.peers.iter().filter(|route| route.node == name).collect();
    let online = peer
        .get("Online")
        .and_then(|value| value.as_bool())
        .unwrap_or(windows_host);
    let configured = !routes.is_empty();
    let tags = string_list(peer, "Tags");
    let tagged = tags.iter().any(|tag| c.host_tags.contains(tag));
    if !configured
        && !windows_host
        && !tagged
        && (!online
            || !(c.node_os.iter().any(|os| *os == field("OS"))
                && glob(&c.node_glob, &field("HostName"))))
    {
        return Vec::new();
    }
    let address =
        tailnet::ipv4(peer).unwrap_or_else(|| field("DNSName").trim_end_matches('.').to_owned());
    let names: Vec<_> = if routes.is_empty() {
        vec![(name, &PeerBackend::Native)]
    } else {
        routes
            .iter()
            .map(|route| {
                (
                    route.label.clone().unwrap_or_else(|| name.clone()),
                    &route.backend,
                )
            })
            .collect()
    };
    let os = field("OS");
    // An unconfigured tagged peer that runs no MiOS node OS (a Windows host) is listed with its
    // rows, but no MiOS session inventory is asked of it.
    let foreign = !configured && !windows_host && !c.node_os.contains(&os);
    let mut out: Vec<(Node, bool)> = names
        .into_iter()
        .map(|(name, backend)| {
            (
                Node {
                    name,
                    address: address.clone(),
                    local: false,
                    online,
                    error: None,
                    sessions: Vec::new(),
                    dns_name: field("DNSName").trim_end_matches('.').to_owned(),
                    host_name: field("HostName"),
                    roles: peer_roles(c, &tags, &os, backend),
                    availability: None,
                    windows_host,
                    tailnet: None,
                    ssh_only: foreign
                        .then(|| format!("{os} host: no MiOS session inventory; SSH shell only")),
                    tagged,
                    ..Node::default()
                },
                configured,
            )
        })
        .collect();
    // A Windows peer named by several [[terminal.sessions.peers]] routes (its native-windows
    // shell AND a native ssh route to its WSL guest on the forwarded port) is one machine: the
    // native route is the guest and keeps only the roles reached through a host (MiOS-DEV),
    // the Windows routes keep the rest, and the guest nests under the Windows route -- one
    // host with its MiOS-DEV inside, not two look-alike roots carrying the same roles.
    if configured && !windows_host && !c.node_os.contains(&os) {
        let guest_roles: Vec<String> = c
            .remote
            .as_ref()
            .map(|catalogue| {
                catalogue
                    .roles
                    .iter()
                    .filter(|role| !role.reach_via.is_empty())
                    .map(|role| role.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let host = routes
            .iter()
            .zip(out.iter())
            .find(|(route, _)| route.backend != PeerBackend::Native)
            .map(|(_, (node, _))| node.name.clone());
        if let Some(host) = host {
            for (route, (node, _)) in routes.iter().zip(out.iter_mut()) {
                if route.backend == PeerBackend::Native {
                    let mine: Vec<String> = node
                        .roles
                        .iter()
                        .filter(|role| guest_roles.contains(role))
                        .cloned()
                        .collect();
                    if !mine.is_empty() {
                        node.roles = mine;
                    }
                    if node.parent.is_none() && !c.hosted_on.contains_key(&node.name) {
                        node.parent = Some(host.clone());
                    }
                } else if node.roles.iter().any(|role| !guest_roles.contains(role)) {
                    node.roles.retain(|role| !guest_roles.contains(role));
                }
            }
        }
    }
    // Its WSL guest (MiOS-DEV) has no tailnet address of its own: it is reached through this
    // host's forward of [ports].ssh_wsl, its host key trusted under the guest's own name.
    if foreign && !windows_host && !c.guest_suffix.is_empty() {
        if let (Some(port), Some(catalogue)) = (c.guest_ssh_port, c.remote.as_ref()) {
            let guest_roles: Vec<String> = catalogue
                .roles
                .iter()
                .filter(|role| !role.reach_via.is_empty())
                .filter(|role| {
                    (!role.tailscale_tag.is_empty() && tags.contains(&role.tailscale_tag))
                        || role.tailscale_tags.iter().any(|tag| tags.contains(tag))
                })
                .map(|role| role.id.clone())
                .collect();
            let parent = out.first().map(|(node, _)| node.name.clone());
            if let (false, Some(parent)) = (guest_roles.is_empty(), parent) {
                // The guest's roles are the guest's: its host keeps only its own.
                for (host, _) in out.iter_mut() {
                    if host.roles.iter().any(|role| !guest_roles.contains(role)) {
                        host.roles.retain(|role| !guest_roles.contains(role));
                    }
                }
                let guest = format!("{parent}{}", c.guest_suffix);
                let guest_routes: Vec<&PeerConfig> = c
                    .peers
                    .iter()
                    .filter(|route| {
                        route.node == guest
                            || route.label.as_deref() == Some(guest.as_str())
                            || (route.backend == PeerBackend::Native
                                && route.address.as_deref() == Some(address.as_str())
                                && route.ssh_port.unwrap_or(port) == port)
                    })
                    .collect();
                if guest_routes.is_empty() {
                    out.push((
                        Node {
                            name: guest.clone(),
                            address: address.clone(),
                            online,
                            dns_name: String::new(),
                            host_name: guest.clone(),
                            roles: guest_roles,
                            ssh_port: Some(port),
                            host_key_alias: Some(guest),
                            parent: Some(parent),
                            tagged,
                            ..Node::default()
                        },
                        true,
                    ));
                } else {
                    for route in guest_routes {
                        let route_name = route.label.clone().unwrap_or_else(|| route.node.clone());
                        out.push((
                            Node {
                                name: route_name,
                                address: route.address.clone().unwrap_or_else(|| address.clone()),
                                online,
                                dns_name: String::new(),
                                host_name: route.node.clone(),
                                roles: guest_roles.clone(),
                                ssh_port: Some(route.ssh_port.unwrap_or(port)),
                                host_key_alias: Some(
                                    route
                                        .host_key_alias
                                        .clone()
                                        .unwrap_or_else(|| guest.clone()),
                                ),
                                parent: Some(parent.clone()),
                                tagged,
                                ..Node::default()
                            },
                            true,
                        ));
                    }
                }
            }
        }
    }
    out
}

/// The view's tailnet peers as `(Node, configured)` candidates, then -- on a WSL guest -- its
/// Windows host, then the [[terminal.sessions.peers]] endpoints the view does not list.
/// Unconfigured offline peers are dropped; configured ones are kept regardless of state.
fn collect_view_candidates(c: &Config, view: &tailnet::View) -> Vec<(Node, bool)> {
    let mut remote: Vec<(Node, bool)> = view
        .peers()
        .into_iter()
        .flat_map(|peer| peer_candidates(c, peer, false))
        .collect();
    // A WSL guest's Windows host is no peer of the guest but the host whose port forward reaches
    // it: always listed (its own rows, and the guest's rows dial its address), never as a MiOS node.
    if let Some(host) = view.windows_host() {
        remote.extend(peer_candidates(c, host, true));
    }
    // Explicit SSOT endpoints also work on peers without a local Tailscale daemon
    // and for a second OS served by the physical node's own tailnet address.
    for route in &c.peers {
        let Some(address) = &route.address else {
            continue;
        };
        let name = route.label.as_ref().unwrap_or(&route.node);
        let route_port = route.ssh_port.map(i64::from).unwrap_or(c.ssh_port);
        let already_present = remote.iter().any(|(node, _)| {
            if &node.name == name {
                return true;
            }
            if node.address != *address {
                return false;
            }
            let existing_peer = peer_config(c, &node.name, &node.address);
            let existing_port = node
                .ssh_port
                .or_else(|| existing_peer.and_then(|p| p.ssh_port))
                .map(i64::from)
                .unwrap_or(c.ssh_port);
            let existing_backend = existing_peer
                .map(|p| &p.backend)
                .unwrap_or(&PeerBackend::Native);
            existing_port == route_port && existing_backend == &route.backend
        });
        if !already_present {
            remote.push((
                Node {
                    name: name.clone(),
                    address: address.clone(),
                    local: false,
                    online: true,
                    error: None,
                    sessions: Vec::new(),
                    dns_name: String::new(),
                    host_name: route.node.clone(),
                    roles: peer_roles(c, &[], "", &route.backend),
                    ..Node::default()
                },
                true,
            ));
        }
    }
    remote
}

fn backend_name(backend: &PeerBackend) -> &'static str {
    match backend {
        PeerBackend::Native => "native",
        PeerBackend::WindowsInterop => "windows-interop",
        PeerBackend::NativeWindows => "native-windows",
    }
}

fn peer_roles(c: &Config, tags: &[String], os: &str, backend: &PeerBackend) -> Vec<String> {
    c.remote
        .as_ref()
        .map(|catalogue| {
            catalogue.roles_for(&Facts {
                tags,
                os,
                backend: backend_name(backend),
                virtualization: None,
                blade_markers: None,
            })
        })
        .unwrap_or_default()
}

fn query_candidate_nodes<P, Q, R>(
    c: &Config,
    candidates: Vec<(Node, bool)>,
    deadline: Instant,
    probe_fn: P,
    query_fn: Q,
) -> Vec<Node>
where
    P: Fn(&str, u16, Instant) -> bool + Sync,
    Q: Fn(&Config, &Node, Instant) -> Result<R, String> + Sync,
    R: Into<PeerInventory>,
{
    let mut slots = candidates;
    std::thread::scope(|s| {
        for (node, configured) in slots.iter_mut() {
            // A WSL guest's Windows host runs no MiOS inventory: only a configured endpoint is
            // asked; neither is a host listed SSH-only.
            if !node.online || (node.windows_host && !*configured) || node.ssh_only.is_some() {
                continue;
            }
            s.spawn(|| {
                let mut silent = false;
                if !*configured
                    && c.require_node_probe
                    && !probe_fn(&node.address, c.node_port, deadline)
                {
                    silent = true;
                    // No MiOS node service answered: a tagged MiOS host is still listed (its
                    // inventory is asked anyway); any other device is listed SSH-only.
                    if !node.tagged {
                        node.ssh_only = Some(format!(
                            "no MiOS node service answered on port {}; SSH shell only",
                            c.node_port
                        ));
                        return;
                    }
                }
                match query_fn(c, node, deadline).map(Into::into) {
                    Ok(PeerInventory {
                        sessions,
                        availability,
                        error,
                        roles,
                        ssh_port,
                    }) => {
                        node.sessions = sessions;
                        node.availability = availability;
                        node.error = error;
                        if !roles.is_empty() {
                            node.roles = roles;
                        }
                        if let Some(port) = ssh_port {
                            node.ssh_port = Some(port);
                        }
                    }
                    // A tagged host that runs neither the MiOS node service nor the session
                    // sshd (an etcd VM carrying a MiOS tag) has no MiOS sessions to list: say
                    // that, not a raw ssh error.
                    Err(e) if silent && e.contains("Connection refused") => {
                        node.error = Some(format!(
                            "no MiOS session service (nothing on MiOS node port {} or session SSH port {})",
                            c.node_port,
                            node.ssh_port.map(i64::from).unwrap_or(c.ssh_port)
                        ))
                    }
                    Err(e) => node.error = Some(e),
                }
            });
        }
    });
    // Nobody is dropped here: a device that does not answer is listed with its reason.
    let mut remote: Vec<Node> = slots.into_iter().map(|(node, _)| node).collect();
    // Blades, then Nodes, then hosted nodes ([[remote.sessions.roles]] order); online first.
    let rank = |node: &Node| {
        c.remote
            .as_ref()
            .map_or(usize::MAX, |cat| cat.rank(&node.roles))
    };
    remote.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then(b.online.cmp(&a.online))
            .then(a.name.cmp(&b.name))
    });
    remote
}

/// This host's tailnet view ([tailscale.status]): its own tailscaled, or a WSL guest's Windows
/// host's tailscale; an invalid table is a view with only its reason.
fn discover_tailnet(c: &Config, deadline: Instant) -> tailnet::View {
    match &c.tailnet {
        Ok(settings) => tailnet::View::discover_until(settings, deadline),
        Err(error) => tailnet::View {
            reason: Some(error.clone()),
            ..tailnet::View::default()
        },
    }
}

/// This node's tailnet identity and the tailnet MiOS nodes, every query concurrent and
/// finished (or killed) by `deadline`.
fn tailnet_view(c: &Config, deadline: Instant) -> (SelfView, Vec<Node>) {
    let tailnet_view = discover_tailnet(c, deadline);
    let candidates = collect_view_candidates(c, &tailnet_view);
    let view = self_view_of(&tailnet_view);
    // A Windows peer's silent port rules its rows out only when this node dials it from the
    // tailnet itself (a NAT guest is filtered where tailnet clients are not).
    let mut c = c.clone();
    c.from_tailnet = !view.address.is_empty();
    let nodes = query_candidate_nodes(
        &c,
        candidates,
        deadline,
        probe_mios_node_udp,
        remote_sessions,
    );
    (view, nodes)
}

/// Query the tailnet on a worker thread; the selector polls the receiver between frames.
fn spawn_remote(c: &Config) -> mpsc::Receiver<(SelfView, Vec<Node>)> {
    let (tx, rx) = mpsc::channel();
    let c = c.clone();
    std::thread::spawn(move || {
        let _ = tx.send(tailnet_view(&c, Instant::now() + peer_deadline(&c)));
    });
    rx
}

fn menu_text(value: &str, console: bool) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .map(|ch| if console && !ch.is_ascii() { '?' } else { ch })
        .collect()
}

fn target_label(value: &serde_json::Value) -> Option<String> {
    let target = &value["execution_target"];
    let fields: Option<Vec<&str>> = ["id", "platform", "session_id", "backend"]
        .iter()
        .map(|key| {
            target[*key]
                .as_str()
                .filter(|v| !v.is_empty() && !v.chars().any(char::is_control))
        })
        .collect();
    let fields = fields?;
    Some(format!("{} / {} ({})", fields[1], fields[2], fields[3]))
}

fn menu_inventory(c: &Config) -> MenuDiscovery {
    let mut discovery = MenuDiscovery::default();
    let command = |mode: &str| {
        let until =
            Instant::now() + Duration::from_millis(c.discovery_timeout_ms) + PEER_DEADLINE_GRACE;
        let mut cmd = Command::new(&c.menu.inventory_program);
        cmd.args(["app-preflight", mode, "--root"])
            .arg(&c.root)
            .env_remove("MIOS_EXECUTION_SESSION");
        run_bounded(&mut cmd, until)
            .ok()
            .filter(|r| r.status.success())
            .and_then(|r| serde_json::from_slice::<serde_json::Value>(&r.stdout).ok())
            .filter(|j| j["ok"] == true)
    };
    if let Some(value) = command("--catalog") {
        if let Ok(apps) = serde_json::from_value::<Vec<GlobalApp>>(value["apps"].clone()) {
            discovery.apps = apps
                .into_iter()
                .filter(|a| {
                    !a.id.is_empty()
                        && !a.id.starts_with('-')
                        && !a.id.chars().any(char::is_control)
                })
                .collect();
        } else {
            discovery
                .errors
                .push("Application catalogue returned an invalid receipt".into());
        }
    } else {
        discovery
            .errors
            .push("Application catalogue unavailable; refresh to retry".into());
    }
    if let Some(value) = command("--sessions") {
        for row in value["sessions"].as_array().into_iter().flatten() {
            if let (Some(label), Some(selector)) =
                (target_label(row), row["execution_target"]["id"].as_str())
            {
                discovery.systems.push(DesktopSystem {
                    selector: selector.into(),
                    label,
                    ready: row["available"] == true && row["probed"] == true,
                    remote: false,
                    operator: row["scope"] == "operator",
                    error: String::new(),
                });
            }
        }
        for row in value["registered_endpoints"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(id) = row["registration_id"]
                .as_str()
                .filter(|id| !id.chars().any(char::is_control))
            else {
                continue;
            };
            discovery.systems.push(DesktopSystem {
                selector: id.into(),
                label: id.into(),
                ready: false,
                remote: true,
                operator: false,
                error: if row["endpoint"].as_str().is_some() {
                    "probe required".into()
                } else {
                    "unavailable: invalid registered endpoint".into()
                },
            });
        }
        for row in value["unavailable"].as_array().into_iter().flatten() {
            discovery.systems.push(DesktopSystem {
                selector: String::new(),
                label: row["session_id"].as_str().unwrap_or("Local desktop").into(),
                ready: false,
                remote: false,
                operator: false,
                error: "unavailable: native session probe failed".into(),
            });
        }
        if value["truncated"] == true {
            discovery
                .errors
                .push("System discovery incomplete; native safety bound reached".into());
        }
    } else {
        discovery
            .errors
            .push("Desktop system inventory unavailable; refresh to retry".into());
    }
    discovery
}

fn spawn_menu(c: &Config) -> mpsc::Receiver<MenuDiscovery> {
    let (tx, rx) = mpsc::channel();
    let c = c.clone();
    std::thread::spawn(move || {
        let _ = tx.send(menu_inventory(&c));
    });
    rx
}

type SystemProbeResult = Result<(String, String), String>;
struct PendingSystemProbe {
    selector: String,
    receiver: mpsc::Receiver<SystemProbeResult>,
}

fn probe_system(c: &Config, selector: &str) -> SystemProbeResult {
    let output = run_bounded(
        Command::new(&c.menu.probe_program)
            .args(["window-list", "--json"])
            .env("MIOS_EXECUTION_SESSION", selector),
        Instant::now() + peer_deadline(c),
    )?;
    if !output.status.success() {
        return Err("Session unavailable; executor did not confirm the requested target".into());
    }
    let receipt: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "Invalid session probe receipt")?;
    if receipt["windows"].as_array().is_none()
        || ["ok", "success", "available"]
            .iter()
            .any(|k| receipt.get(*k).is_some_and(|v| v != true))
    {
        return Err("Session probe did not confirm availability".into());
    }
    let label = target_label(&receipt)
        .ok_or_else(|| "Session probe did not identify its execution target".to_owned())?;
    let selector = receipt["execution_target"]["id"]
        .as_str()
        .ok_or_else(|| "Session probe did not identify its execution target".to_owned())?;
    Ok((label, selector.to_owned()))
}

struct MenuContext<'a> {
    c: &'a Config,
    nodes: &'a [Node],
    querying: bool,
    nested: &'a [NestedSession],
    discovery: &'a MenuDiscovery,
    view: &'a MenuView,
    query: &'a str,
    selected: Option<&'a DesktopSystem>,
    g: &'a Glyphs,
    delivery: Delivery,
    /// Tree headers flipped from their default open/closed state.
    toggled: &'a std::collections::BTreeSet<String>,
}

/// One selector row: what Enter does (None = a heading), its text, its style.
type Row = (Option<Choice>, Line<'static>, Style);

/// `rows` with every line moved right by `indent`.
fn indented(rows: Vec<Row>, indent: &str) -> Vec<Row> {
    rows.into_iter()
        .map(|(choice, line, style)| (choice, Line::from(format!("{indent}{line}")), style))
        .collect()
}

/// One host's [remote.sessions] rows, unindented: every entry and transport its roles offer,
/// each resolved now so an unreachable target is a notice with its reason. Also the options
/// entry this host's roles carry (offered once, by the selector's own node).
fn host_offer_rows(
    c: &Config,
    catalogue: &Catalogue,
    hosts: &[Host],
    index: usize,
    delivery: Delivery,
    g: &Glyphs,
) -> (Vec<Row>, Option<String>) {
    let dim = Style::default().add_modifier(Modifier::DIM);
    let mesh = Mesh {
        gateway: hosts.first(),
        hosts,
    };
    let host = &hosts[index];
    let mut out = Vec::new();
    let mut options = None;
    for offer in catalogue.offers(&host.roles, delivery) {
        let Some(kind) = offer.transport else {
            options = Some(offer.entry);
            continue;
        };
        let label = menu_text(
            &format!(
                "{} {} {}",
                catalogue.entry_label(&offer.entry),
                g.sep.trim(),
                catalogue.transport_label(kind)
            ),
            c.console,
        );
        match catalogue.resolve(&offer.entry, Some(kind), host, &mesh) {
            Ok(target) => out.push((
                Some(Choice::Remote {
                    node: index,
                    entry: offer.entry,
                    transport: Some(kind),
                }),
                Line::from(if target.warning.is_some() {
                    format!("{label} [warning: confirm first]")
                } else {
                    label
                }),
                Style::default(),
            )),
            Err(reason) => out.push((
                Some(Choice::Notice(reason.clone())),
                Line::from(format!("{label} [unavailable: {reason}]")),
                dim,
            )),
        }
    }
    (out, options)
}

/// The options rows (where graphical sessions open; Moonlight pairing where a host streams).
fn options_rows(
    c: &Config,
    catalogue: &Catalogue,
    hosts: &[Host],
    entry: &str,
    delivery: Delivery,
    g: &Glyphs,
) -> Vec<Row> {
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let label = menu_text(catalogue.entry_label(entry), c.console);
    let mut out = vec![(
        Some(Choice::RemoteOptions),
        Line::from(format!(
            "{label}{}open graphical sessions in: {}",
            g.sep,
            delivery.label()
        )),
        bold,
    )];
    // Pairing is one step here, never Sunshine's web UI: offered where a host streams.
    if hosts
        .iter()
        .any(|host| catalogue.pairs_moonlight(&host.roles))
    {
        out.push((
            Some(Choice::PairStream),
            Line::from(format!(
                "{label}{}Pair a Moonlight client (enter the PIN Moonlight shows)",
                g.sep
            )),
            bold,
        ));
    }
    out
}

/// [remote.sessions] rows: per host, every entry and transport its roles offer, each resolved
/// now so an unreachable target is a notice with its reason; then the options row once.
#[cfg(test)]
fn remote_rows(c: &Config, nodes: &[Node], delivery: Delivery, g: &Glyphs) -> Vec<Row> {
    let mut out = Vec::new();
    let dim = Style::default().add_modifier(Modifier::DIM);
    let bold = Style::default().add_modifier(Modifier::BOLD);
    if let Some(error) = &c.remote_error {
        out.push((
            Some(Choice::Notice(error.clone())),
            Line::from(format!("Remote sessions unavailable: {error}")),
            dim,
        ));
    }
    let Some(catalogue) = &c.remote else {
        return out;
    };
    let hosts: Vec<Host> = nodes.iter().map(|node| remote_host(c, node)).collect();
    let mut options = None;
    for (index, node) in nodes.iter().enumerate() {
        let (offers, entry) = host_offer_rows(c, catalogue, &hosts, index, delivery, g);
        if index == 0 {
            options = entry;
        }
        if offers.is_empty() {
            continue;
        }
        let roles: Vec<_> = hosts[index]
            .roles
            .iter()
            .map(|role| catalogue.role_label(role))
            .collect();
        out.push((
            None,
            Line::from(menu_text(
                &format!(
                    "{}{}{} ({})",
                    catalogue.title,
                    g.sep,
                    node.name,
                    roles.join(", ")
                ),
                c.console,
            )),
            bold,
        ));
        out.extend(indented(offers, "    "));
    }
    if let Some(entry) = options {
        out.extend(options_rows(c, catalogue, &hosts, &entry, delivery, g));
    }
    out
}

/// The mesh tree: each node's parent (the Blade or host that runs it), or None for a root.
/// In order: [terminal.sessions.hosted_on]; the host discovery names (a WSL guest synthesized
/// under its Windows host); this WSL guest's own Windows host; "<host><guest_suffix>"; and a
/// node sharing a display-owning host's tailnet address (a second OS on the same machine).
fn hosting(c: &Config, nodes: &[Node]) -> Vec<Option<usize>> {
    let by_name = |name: &str| nodes.iter().position(|node| node.name == name);
    let owns = |node: &Node| {
        c.remote
            .as_ref()
            .is_some_and(|catalogue| catalogue.owns_display(&node.roles))
    };
    let mut parent: Vec<Option<usize>> = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            c.hosted_on
                .get(&node.name)
                .and_then(|host| by_name(host))
                .or_else(|| node.parent.as_deref().and_then(by_name))
                .or_else(|| {
                    node.local
                        .then(|| nodes.iter().position(|n| n.windows_host))
                        .flatten()
                })
                .or_else(|| {
                    (!c.guest_suffix.is_empty())
                        .then(|| node.name.strip_suffix(&c.guest_suffix))
                        .flatten()
                        .filter(|host| !host.is_empty())
                        .and_then(by_name)
                })
                .or_else(|| {
                    (!node.address.is_empty() && !owns(node))
                        .then(|| {
                            nodes
                                .iter()
                                .enumerate()
                                .position(|(j, n)| j != i && n.address == node.address && owns(n))
                        })
                        .flatten()
                })
                .filter(|&p| p != i)
        })
        .collect();
    // A loop in the map (a hosted on b, b hosted on a) leaves the node that closes it a root.
    for i in 0..parent.len() {
        let mut seen = vec![false; parent.len()];
        seen[i] = true;
        let mut at = i;
        while let Some(p) = parent[at] {
            if seen[p] {
                parent[i] = None;
                break;
            }
            seen[p] = true;
            at = p;
        }
    }
    parent
}

/// What the selector's tree is drawn for (one tab).
struct Tree<'a> {
    c: &'a Config,
    nodes: &'a [Node],
    nested: &'a [NestedSession],
    parent: Vec<Option<usize>>,
    hosts: Vec<Host>,
    view: &'a MenuView,
    /// Headers the user flipped from their default (open/closed).
    toggled: &'a std::collections::BTreeSet<String>,
    /// A search is running: every branch is open so a nested row can match.
    searching: bool,
    delivery: Delivery,
    workspace: Option<&'a str>,
    g: &'a Glyphs,
}

impl Tree<'_> {
    /// Remote-desktop submenus and the other-devices group start closed (except on the Remote
    /// desktop tab, where hosts list their rows directly); hosts start open.
    fn open(&self, key: &str) -> bool {
        if self.searching {
            return true;
        }
        let closed = key == OTHER_DEVICES || key == OFFLINE_HOSTS || key.starts_with("rd:");
        closed == self.toggled.contains(key)
    }

    fn mark(&self, key: &str) -> &'static str {
        if self.open(key) {
            self.g.open
        } else {
            self.g.closed
        }
    }

    /// A device listed only because it is on the tailnet (no MiOS host tag, no route, no MiOS
    /// node service answering) goes in the closed "Other tailnet devices" group.
    fn other(&self, i: usize) -> bool {
        let node = &self.nodes[i];
        !node.local
            && !node.tagged
            && node.ssh_only.is_some()
            && !self.parent.contains(&Some(i))
            && self.parent[i].is_none()
    }

    /// A remote host that is offline, and so is every node nested under it.
    fn offline(&self, i: usize) -> bool {
        let node = &self.nodes[i];
        !node.local && !node.online && self.children(i).into_iter().all(|j| self.offline(j))
    }

    fn children(&self, i: usize) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&j| self.parent[j] == Some(i))
            .collect()
    }

    fn state(&self, n: &Node) -> String {
        if n.local {
            match &n.tailnet {
                Some(note) => format!("this node ({note})"),
                None => "this node".to_owned(),
            }
        } else if !n.online {
            "offline".to_owned()
        } else if let Some(e) = &n.error {
            format!("unreachable: {e}")
        } else if n.windows_host {
            format!("{} (this guest's Windows host)", n.address)
        } else if let Some(port) = n.ssh_port {
            format!("{}:{port}", n.address)
        } else {
            n.address.clone()
        }
    }

    fn roles(&self, n: &Node) -> String {
        self.c
            .remote
            .as_ref()
            .map(|catalogue| {
                n.roles
                    .iter()
                    .map(|role| catalogue.role_label(role).to_owned())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default()
    }

    /// This host's remote desktop rows (unindented), empty when it offers none.
    fn offers(&self, i: usize) -> Vec<Row> {
        match &self.c.remote {
            Some(catalogue) => {
                host_offer_rows(self.c, catalogue, &self.hosts, i, self.delivery, self.g).0
            }
            None => Vec::new(),
        }
    }

    /// Does this host, or any host it runs, have something to show on this tab?
    fn shows(&self, i: usize) -> bool {
        *self.view != MenuView::Remote
            || !self.offers(i).is_empty()
            || self.children(i).into_iter().any(|j| self.shows(j))
    }

    /// One host and, nested under it, what it runs: its sessions, an SSH shell where it has no
    /// MiOS inventory, its remote desktops (a submenu, or directly on the Remote desktop tab),
    /// its nested seats (this node), then the nodes it hosts, each the same way one level in.
    fn node(&self, i: usize, depth: usize, out: &mut Vec<Row>) {
        if !self.shows(i) {
            return;
        }
        let n = &self.nodes[i];
        let bold = Style::default().add_modifier(Modifier::BOLD);
        let dim = Style::default().add_modifier(Modifier::DIM);
        let pad = "    ".repeat(depth);
        let inner = "    ".repeat(depth + 1);
        let key = format!("node:{}", n.name);
        let roles = self.roles(n);
        let roles = if roles.is_empty() {
            String::new()
        } else {
            format!("{roles}{}", self.g.sep)
        };
        out.push((
            Some(Choice::Toggle(key.clone())),
            Line::from(menu_text(
                &format!(
                    "{pad}{}{}{}{roles}{}",
                    self.mark(&key),
                    n.name,
                    self.g.sep,
                    self.state(n)
                ),
                self.c.console,
            )),
            if n.online {
                bold
            } else {
                bold.add_modifier(Modifier::DIM)
            },
        ));
        if !self.open(&key) {
            return;
        }
        let offers = self.offers(i);
        if *self.view == MenuView::Remote {
            out.extend(indented(offers, &inner));
        } else {
            out.extend(indented(node_rows(n, i, self.workspace), &inner));
            if let Some(reason) = &n.ssh_only {
                if n.online && !n.local {
                    out.push((
                        Some(Choice::SshShell { node: i }),
                        Line::from(format!("{inner}SSH shell{}{reason}", self.g.sep)),
                        Style::default(),
                    ));
                }
            }
            if n.local {
                out.extend(indented(nested_rows(self.nested), &inner));
            }
            if !offers.is_empty() {
                let rd = format!("rd:{}", n.name);
                out.push((
                    Some(Choice::Toggle(rd.clone())),
                    Line::from(format!(
                        "{inner}{}Remote desktop{}{}",
                        self.mark(&rd),
                        self.g.sep,
                        offers.len()
                    )),
                    bold,
                ));
                if self.open(&rd) {
                    out.extend(indented(offers, &format!("{inner}    ")));
                }
            }
            if !n.online && !n.local {
                out.push((
                    Some(Choice::Notice(format!("{} is offline", n.name))),
                    Line::from(format!("{inner}offline: nothing to open until it is back")),
                    dim,
                ));
            }
        }
        for child in self.children(i) {
            self.node(child, depth + 1, out);
        }
    }

    /// Every root host (the one holding this node first), then the other-devices group.
    fn rows(&self) -> Vec<Row> {
        let mut out = Vec::new();
        let root_of = |mut i: usize| {
            while let Some(p) = self.parent[i] {
                i = p;
            }
            i
        };
        let local_root = self.nodes.iter().position(|n| n.local).map(root_of);
        let mut roots: Vec<usize> = (0..self.nodes.len())
            .filter(|&i| self.parent[i].is_none() && !self.other(i))
            .collect();
        if let Some(first) = local_root {
            roots.retain(|&i| i != first);
            roots.insert(0, first);
        }
        // Hosts that are offline with everything they run go in one closed group at the end, so
        // the hosts that can be opened now lead the list.
        let (offline, live): (Vec<usize>, Vec<usize>) =
            roots.into_iter().partition(|&i| self.offline(i));
        for root in live {
            self.node(root, 0, &mut out);
        }
        if !offline.is_empty() {
            out.push((
                Some(Choice::Toggle(OFFLINE_HOSTS.into())),
                Line::from(format!(
                    "{}Offline{}{}",
                    self.mark(OFFLINE_HOSTS),
                    self.g.sep,
                    offline
                        .iter()
                        .map(|&i| self.nodes[i].name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
                Style::default().add_modifier(Modifier::BOLD | Modifier::DIM),
            ));
            if self.open(OFFLINE_HOSTS) {
                for i in offline {
                    self.node(i, 1, &mut out);
                }
            }
        }
        let others: Vec<usize> = (0..self.nodes.len()).filter(|&i| self.other(i)).collect();
        if !others.is_empty() && *self.view != MenuView::Remote {
            out.push((
                Some(Choice::Toggle(OTHER_DEVICES.into())),
                Line::from(format!(
                    "{}Other tailnet devices{}{} (no MiOS node service answered)",
                    self.mark(OTHER_DEVICES),
                    self.g.sep,
                    others.len()
                )),
                Style::default().add_modifier(Modifier::BOLD),
            ));
            if self.open(OTHER_DEVICES) {
                for i in others {
                    self.node(i, 1, &mut out);
                }
            }
        }
        out
    }
}

/// The closed group of tailnet devices that are not (yet) MiOS hosts.
const OTHER_DEVICES: &str = "group:other";
/// The closed group of hosts that are offline with every node they run.
const OFFLINE_HOSTS: &str = "group:offline";

fn menu_rows(context: MenuContext<'_>) -> Vec<Row> {
    let MenuContext {
        c,
        nodes,
        querying,
        nested,
        discovery,
        view,
        query,
        selected,
        g,
        delivery,
        toggled,
    } = context;
    let bold = Style::default().add_modifier(Modifier::BOLD);
    let dim = Style::default().add_modifier(Modifier::DIM);
    let remote_count = {
        let hosts: Vec<Host> = nodes.iter().map(|node| remote_host(c, node)).collect();
        c.remote.as_ref().map_or(0, |catalogue| {
            (0..nodes.len())
                .map(|i| {
                    host_offer_rows(c, catalogue, &hosts, i, delivery, g)
                        .0
                        .len()
                })
                .sum::<usize>()
        })
    };
    let mut out: Vec<Row> = MenuView::ORDER
        .iter()
        .map(|tab| {
            let text = match tab {
                MenuView::Systems => format!(
                    "[ {} ]  {} nodes / {} sessions",
                    c.menu.systems_title,
                    nodes.len(),
                    nodes.iter().map(|n| n.sessions.len()).sum::<usize>()
                ),
                MenuView::Remote => format!("[ Remote desktop ]  {remote_count} targets"),
                MenuView::Apps => format!(
                    "[ {} ]  {} local desktop / {} TUI",
                    c.menu.apps_title,
                    discovery.apps.len(),
                    c.apps.len()
                ),
                MenuView::All => "[ All apps and sessions ]".to_owned(),
            };
            (Some(Choice::View(tab.clone())), Line::from(text), bold)
        })
        .collect();
    let tree = Tree {
        c,
        nodes,
        nested,
        parent: hosting(c, nodes),
        hosts: nodes.iter().map(|node| remote_host(c, node)).collect(),
        view,
        toggled,
        searching: !query.is_empty(),
        delivery,
        workspace: Some(c.default_session.as_str()),
        g,
    };
    let mut body = Vec::new();
    if matches!(view, MenuView::Systems | MenuView::All | MenuView::Remote) {
        if *view == MenuView::Remote {
            if let Some(error) = &c.remote_error {
                body.push((
                    Some(Choice::Notice(error.clone())),
                    Line::from(format!("Remote sessions unavailable: {error}")),
                    dim,
                ));
            }
        }
        body.extend(tree.rows());
        if querying {
            body.push((
                None,
                Line::from(format!("tailnet nodes{}querying{}", g.sep, g.more)),
                dim,
            ));
        }
    }
    if matches!(view, MenuView::Remote | MenuView::All) {
        if let Some(catalogue) = &c.remote {
            let entry = (0..nodes.len().min(1))
                .find_map(|i| host_offer_rows(c, catalogue, &tree.hosts, i, delivery, g).1);
            if let Some(entry) = entry {
                body.extend(options_rows(c, catalogue, &tree.hosts, &entry, delivery, g));
            }
        }
        if *view == MenuView::Remote && remote_count == 0 && c.remote_error.is_none() {
            body.push((
                Some(Choice::Notice(
                    "No remote desktop is offered on the mesh".into(),
                )),
                Line::from("    No host offers a remote desktop or stream right now"),
                dim,
            ));
        }
    }
    if matches!(view, MenuView::Apps | MenuView::All) {
        body.push((
            None,
            Line::from(format!("{} - run apps on", c.menu.systems_title)),
            bold,
        ));
        if discovery.systems.is_empty() {
            body.push((
                Some(Choice::Notice("No ready desktop systems discovered".into())),
                Line::from(
                    "    No ready desktop systems; configured guests are not assumed running",
                ),
                dim,
            ));
        }
        for system in &discovery.systems {
            let status = if system.ready { "ready" } else { &system.error };
            let action = if system.ready || (system.remote && system.error == "probe required") {
                Choice::SelectSystem(system.selector.clone())
            } else {
                Choice::Notice(format!("{}: {status}", system.label))
            };
            let mark = if selected.is_some_and(|s| s.selector == system.selector) {
                g.pick
            } else {
                ""
            };
            body.push((
                Some(action),
                Line::from(format!(
                    "    {mark}{} [{}]",
                    menu_text(&system.label, c.console),
                    status
                )),
                Style::default(),
            ));
        }
        body.push((
            None,
            Line::from(format!("{} - local catalogue", c.menu.apps_title)),
            bold,
        ));
        for app in &discovery.apps {
            let remote_target = selected.is_some_and(|s| s.ready && s.remote);
            let choice = if app.available || remote_target {
                selected
                    .filter(|s| s.ready)
                    .map(|s| Choice::GlobalLaunch {
                        name: if s.remote {
                            app.name.clone()
                        } else {
                            app.id.clone()
                        },
                        session: s.selector.clone(),
                    })
                    .unwrap_or_else(|| {
                        Choice::Notice(format!(
                            "{}: select a ready desktop system to launch this app",
                            app.id
                        ))
                    })
            } else {
                Choice::Notice(format!("{}: {}", app.id, app.reason))
            };
            body.push((
                Some(choice),
                Line::from(format!(
                    "    {:<30} {}{}",
                    menu_text(&app.name, c.console),
                    app.kind,
                    if app.available {
                        ""
                    } else if remote_target {
                        " [not installed locally; resolve remotely]"
                    } else {
                        " [unavailable]"
                    }
                )),
                Style::default(),
            ));
        }
        body.push((None, Line::from("TUI apps - this terminal"), bold));
        for app in &c.apps {
            body.push((
                Some(Choice::App { id: app.id.clone() }),
                Line::from(format!(
                    "    {:<30} {} {}",
                    app.label, app.section, app.mode
                )),
                Style::default(),
            ));
        }
    }
    if matches!(view, MenuView::Systems | MenuView::All) {
        body.push((
            Some(Choice::Shell),
            Line::from("MiOS-Tmux shell"),
            Style::default(),
        ));
    }
    let query_lower = query.to_lowercase();
    let mut matches = 0;
    for row in body {
        if query.is_empty() || row.1.to_string().to_lowercase().contains(&query_lower) {
            matches += usize::from(row.0.is_some());
            out.push(row);
        }
    }
    if !query.is_empty() && matches!(view, MenuView::Apps | MenuView::All) {
        if matches == 0 {
            out.push((
                None,
                Line::from("No catalogue match; request an app by name below"),
                Style::default(),
            ));
        }
        let choice = selected
            .filter(|s| s.ready)
            .map(|s| Choice::GlobalLaunch {
                name: query.into(),
                session: s.selector.clone(),
            })
            .unwrap_or_else(|| {
                Choice::Notice("Select a ready system before requesting an app".into())
            });
        out.push((
            Some(choice),
            Line::from(format!("Launch by name: {}", menu_text(query, c.console))),
            bold,
        ));
    }
    for error in &discovery.errors {
        out.push((
            Some(Choice::Notice(error.clone())),
            Line::from(error.clone()),
            dim,
        ));
    }
    out
}

// ---- terminal restoration on every exit path -------------------------------------------
// ratatui::init installs a panic hook that restores the terminal; TermGuard's Drop covers
// early `?` returns; the signal handlers cover SIGINT/SIGTERM/SIGHUP/SIGQUIT (raw mode
// disables ISIG, but a parent, `kill` or a hung-up ssh/tty still delivers them).

static SAVED_TERMIOS: OnceLock<libc::termios> = OnceLock::new();
const RESTORE_SIGNALS: [libc::c_int; 4] =
    [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];
/// Leave the alternate screen, show the cursor (what ratatui::restore does, async-signal-safe).
const RESTORE_SEQ: &[u8] = b"\x1b[?1049l\x1b[?25h";

extern "C" fn restore_on_signal(sig: libc::c_int) {
    // Only async-signal-safe calls: tcsetattr, write, signal, raise.
    if let Some(t) = SAVED_TERMIOS.get() {
        // SAFETY: plain syscalls on fds 0/1 with a termios captured before raw mode.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, t) };
    }
    unsafe {
        libc::write(1, RESTORE_SEQ.as_ptr().cast(), RESTORE_SEQ.len());
        libc::signal(sig, libc::SIG_DFL);
        libc::raise(sig);
    }
}

pub(crate) struct TermGuard {
    previous: Vec<(libc::c_int, libc::sigaction)>,
}

impl TermGuard {
    /// Capture cooked-mode termios and arm the signal handlers BEFORE entering raw mode.
    pub(crate) fn arm() -> Self {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: tcgetattr writes into a valid termios; failure (no tty) leaves SAVED unset.
        if unsafe { libc::tcgetattr(0, &mut t) } == 0 {
            let _ = SAVED_TERMIOS.set(t);
        }
        let mut previous = Vec::new();
        for sig in RESTORE_SIGNALS {
            // SAFETY: installing a handler that only performs async-signal-safe calls.
            unsafe {
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = restore_on_signal as *const () as usize;
                libc::sigemptyset(&mut new.sa_mask);
                let mut old: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(sig, &new, &mut old) == 0 {
                    previous.push((sig, old));
                }
            }
        }
        TermGuard { previous }
    }
}

impl Drop for TermGuard {
    fn drop(&mut self) {
        // ratatui::restore leaves mouse reporting on; the exec'd tmux or shell must get a clean terminal.
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
        ratatui::restore();
        for (sig, old) in &self.previous {
            // SAFETY: reinstating the disposition sigaction returned earlier.
            unsafe { libc::sigaction(*sig, old, std::ptr::null_mut()) };
        }
    }
}

/// A node's own rows, unindented: the MiOS AI Workspace (this node), its tmux sessions and a
/// new bare Tmux-OS session where it can start one.
fn node_rows(n: &Node, i: usize, workspace: Option<&str>) -> Vec<Row> {
    let mut out = Vec::new();
    // Application entry stays first even when the default session is active.
    // A bare session with the same name is not proof of a workspace.
    if n.local && workspace.is_some() {
        out.push((
            Some(Choice::Workspace),
            Line::from("MiOS AI Workspace"),
            Style::default(),
        ));
    }
    for s in &n.sessions {
        let mark = if s.unavailable.is_some() {
            "attach unavailable (Windows ConPTY required)"
        } else if s.attached {
            "attached"
        } else {
            "detached"
        };
        out.push((
            Some(session_choice(i, s)),
            Line::from(format!("{}   {} window(s), {mark}", s.name, s.windows)),
            Style::default(),
        ));
    }
    // A WSL guest's Windows host starts no bare Tmux-OS session over a MiOS node's ssh, and a
    // host listed SSH-only has no Tmux-OS to start.
    if n.online
        && n.error.is_none()
        && !n.windows_host
        && n.ssh_only.is_none()
        && !n
            .sessions
            .iter()
            .any(|session| session.unavailable.is_some())
    {
        out.push((
            Some(Choice::New { node: i }),
            Line::from("+ new bare Tmux-OS session"),
            Style::default(),
        ));
    }
    // Sessions are listed with this account's mesh key and no prompt; where that did not work
    // the host is still one login away, and its own selector lists every session there.
    if !n.local && n.online && n.error.is_some() && n.ssh_only.is_none() {
        out.push((
            Some(Choice::SignIn { node: i }),
            Line::from("\u{2192} sign in to list and open its sessions"),
            Style::default(),
        ));
    }
    out
}

/// This node's nested seats and their sessions, unindented.
fn nested_rows(nested: &[NestedSession]) -> Vec<Row> {
    let mut out = Vec::new();
    for n in nested {
        let label = if !n.seat.is_empty() {
            format!("seat {}", n.seat)
        } else {
            format!("socket {}", n.tmux_socket)
        };
        let mut meta = Vec::new();
        if !n.target.is_empty() {
            meta.push(n.target.clone());
        }
        if !n.user.is_empty() {
            meta.push(format!("user:{}", n.user));
        }
        let info = if meta.is_empty() {
            label
        } else {
            format!("{label} ({})", meta.join(", "))
        };
        out.push((
            None,
            Line::from(format!("Nested {info}")),
            Style::default().add_modifier(Modifier::DIM),
        ));
        for s in &n.sessions {
            let mark = if s.unavailable.is_some() {
                "attach unavailable (Windows ConPTY required)"
            } else if s.attached {
                "attached"
            } else {
                "detached"
            };
            out.push((
                Some(Choice::AttachNested {
                    socket: n.tmux_socket.clone(),
                    session: s.name.clone(),
                    tmux_root: n.tmux_root.clone(),
                }),
                Line::from(format!("    {}   {} window(s), {mark}", s.name, s.windows)),
                Style::default(),
            ));
        }
        out.push((
            Some(Choice::NewNested {
                socket: n.tmux_socket.clone(),
                tmux_root: n.tmux_root.clone(),
            }),
            Line::from("    + new bare Tmux-OS session"),
            Style::default(),
        ));
    }
    out
}

/// The flat session list (each node's heading, then its rows; this node's TUIs after its own
/// block): what `--list` reasons about, and the shape older callers test.
#[cfg(test)]
fn rows(
    nodes: &[Node],
    querying: bool,
    apps: &[App],
    nested: &[NestedSession],
    workspace: Option<&str>,
    g: &Glyphs,
) -> Vec<Row> {
    let mut out = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        let state = if n.local {
            match &n.tailnet {
                Some(note) => format!("this node ({note})"),
                None => "this node".to_owned(),
            }
        } else if !n.online {
            "offline".to_owned()
        } else if let Some(e) = &n.error {
            format!("unreachable: {e}")
        } else if n.windows_host {
            format!("{} (this guest's Windows host)", n.address)
        } else {
            n.address.clone()
        };
        out.push((
            None,
            Line::from(format!("{}{}{state}", n.name, g.sep)),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        out.extend(indented(
            node_rows(n, i, workspace.filter(|_| i == 0)),
            "    ",
        ));
        // This node's TUIs follow its own block at once, so tailnet rows arriving later never move them.
        if i == 0 && !apps.is_empty() {
            out.push((
                None,
                Line::from(format!("TUI apps{}this node", g.sep)),
                Style::default().add_modifier(Modifier::BOLD),
            ));
            for a in apps {
                out.push((
                    Some(Choice::App { id: a.id.clone() }),
                    Line::from(format!("    {:<28} {} {}", a.label, a.section, a.mode)),
                    Style::default(),
                ));
            }
        }
    }
    if !nested.is_empty() {
        out.push((
            None,
            Line::from(format!("Nested sessions{}this node", g.sep)),
            Style::default().add_modifier(Modifier::BOLD),
        ));
        out.extend(indented(nested_rows(nested), "    "));
    }
    if querying {
        out.push((
            None,
            Line::from(format!("tailnet nodes{}querying{}", g.sep, g.more)),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    out.push((
        Some(Choice::Shell),
        Line::from("MiOS-Tmux shell"),
        Style::default(),
    ));
    out
}

/// Index of the selected row for the next frame: the remembered choice where it still is (rows may shift
/// when tailnet peers arrive), else the default session, else the first selectable row.
fn select_index(
    table: &[(Option<Choice>, Line<'static>, Style)],
    remembered: Option<&Choice>,
    default_session: &str,
) -> Option<usize> {
    remembered
        .and_then(|want| table.iter().position(|r| r.0.as_ref() == Some(want)))
        .or_else(|| table.iter().position(|r| matches!(&r.0, Some(Choice::Attach { session, .. }) if session == default_session)))
        .or_else(|| table.iter().position(|r| r.0.is_some()))
}

/// Keyboard/controller navigation over selectable rows: arrows, PgUp/PgDn, Home/End, BackTab (next section;
/// Tab is "new session" so the controller's West button reaches it, FINAL.md C-33), and `e` (first TUI app).
fn navigate(
    table: &[(Option<Choice>, Line<'static>, Style)],
    cur: usize,
    key: KeyCode,
    page: usize,
) -> usize {
    if table
        .get(cur)
        .is_some_and(|row| matches!(row.0, Some(Choice::View(_))))
    {
        match key {
            KeyCode::Left => return cur.saturating_sub(1),
            KeyCode::Right => return (cur + 1).min(TABS - 1),
            KeyCode::Down => {
                return table
                    .iter()
                    .enumerate()
                    .skip(TABS)
                    .find(|(_, row)| row.0.is_some())
                    .map_or(cur, |(index, _)| index)
            }
            _ => {}
        }
    }
    let selectable: Vec<usize> = table
        .iter()
        .enumerate()
        .filter(|r| r.1 .0.is_some())
        .map(|r| r.0)
        .collect();
    let first_after = |i: usize| selectable.iter().copied().find(|&s| s > i);
    let last_before = |i: usize| selectable.iter().rev().copied().find(|&s| s < i);
    let section_starts: Vec<usize> = table
        .iter()
        .enumerate()
        .filter(|r| r.1 .0.is_none())
        .filter_map(|r| first_after(r.0))
        .chain(selectable.last().copied())
        .collect();
    let pos = selectable.iter().position(|&s| s == cur).unwrap_or(0);
    match key {
        KeyCode::Down | KeyCode::Char('j') => first_after(cur).unwrap_or(cur),
        KeyCode::Up | KeyCode::Char('k') => last_before(cur).unwrap_or(cur),
        KeyCode::PageDown => selectable
            .get((pos + page).min(selectable.len().saturating_sub(1)))
            .copied()
            .unwrap_or(cur),
        KeyCode::PageUp => selectable
            .get(pos.saturating_sub(page))
            .copied()
            .unwrap_or(cur),
        KeyCode::Home => selectable.first().copied().unwrap_or(cur),
        KeyCode::End => selectable.last().copied().unwrap_or(cur),
        KeyCode::BackTab => section_starts
            .iter()
            .copied()
            .find(|&s| s > cur)
            .or_else(|| section_starts.first().copied())
            .unwrap_or(cur),
        KeyCode::Char('e') => table
            .iter()
            .position(|r| matches!(r.0, Some(Choice::App { .. } | Choice::GlobalLaunch { .. })))
            .unwrap_or(cur),
        _ => cur,
    }
}

/// Layout and hit targets share physical terminal cells, including after resize.
#[derive(Clone, Copy, Default)]
struct SelectorHitboxes {
    viewport: Rect,
    navigation: [Rect; TABS],
    content: Rect,
    content_start: usize,
    footer: Rect,
}

impl SelectorHitboxes {
    fn row_at(&self, x: u16, y: u16, offset: usize) -> Option<usize> {
        let position = ratatui::layout::Position::new(x, y);
        if self.footer.contains(position) {
            return None;
        }
        self.navigation
            .iter()
            .position(|area| area.contains(position))
            .or_else(|| {
                self.content.contains(position).then(|| {
                    self.content_start + offset + usize::from(y.saturating_sub(self.content.y))
                })
            })
    }
}

#[derive(Clone, Copy)]
struct SelectorFrame<'a> {
    c: &'a Config,
    table: &'a [(Option<Choice>, Line<'static>, Style)],
    view: &'a MenuView,
    target: Option<&'a DesktopSystem>,
    query: &'a str,
    searching: bool,
    status: &'a str,
    g: &'a Glyphs,
}

/// Width is measured in terminal cells, not UTF-8 bytes. A search shows its tail
/// so the text being edited remains visible even on a narrow remote terminal.
fn clip_cells(value: &str, width: u16, tail: bool) -> String {
    let mut chars = Vec::new();
    let mut used = 0;
    let add = |ch: char, chars: &mut Vec<char>, used: &mut usize| {
        let cells = Line::from(ch.to_string()).width();
        if used.saturating_add(cells) > usize::from(width) {
            return false;
        }
        *used += cells;
        chars.push(ch);
        true
    };
    if tail {
        for ch in value.chars().rev() {
            if !add(ch, &mut chars, &mut used) {
                break;
            }
        }
        chars.reverse();
    } else {
        for ch in value.chars() {
            if !add(ch, &mut chars, &mut used) {
                break;
            }
        }
    }
    chars.into_iter().collect()
}

fn selector_footer(
    context: SelectorFrame<'_>,
    state: &ListState,
    area: Rect,
) -> Vec<Line<'static>> {
    let SelectorFrame {
        c,
        table,
        target,
        query,
        searching,
        status,
        g,
        ..
    } = context;
    let help = if area.width >= 180 {
        g.help
    } else if area.width >= 58 {
        "Enter open  Left/Right fold  / Find  Tab new  Esc shell"
    } else if area.width >= 34 {
        "Enter open  / Find  Esc shell"
    } else if area.width >= 24 {
        "Enter open /Find Esc"
    } else {
        "Enter open Esc"
    };
    if area.height < 2 {
        return vec![Line::from(clip_cells(help, area.width, false))];
    }
    let summary = if searching || !query.is_empty() {
        let prefix = if searching { "/ " } else { "Find: " };
        format!(
            "{prefix}{}",
            clip_cells(
                &menu_text(query, c.console),
                area.width.saturating_sub(prefix.len() as u16),
                true
            )
        )
    } else {
        let selected = state.selected().and_then(|index| table.get(index));
        let position = state.selected().map_or(0, |index| {
            table
                .iter()
                .take(index.saturating_add(1))
                .filter(|row| row.0.is_some())
                .count()
        });
        let total = table.iter().filter(|row| row.0.is_some()).count();
        let note = if !matches!(
            status,
            "Discovering apps and running systems"
                | "Select Apps or Systems; / searches the complete menu"
        ) {
            menu_text(status, c.console)
        } else {
            target
                .filter(|system| {
                    selected.is_some_and(|row| {
                        matches!(&row.0,
                Some(Choice::SelectSystem(selector)) if selector == &system.selector)
                    })
                })
                .map_or_else(String::new, |system| {
                    if system.ready {
                        "Ready".into()
                    } else {
                        "Unavailable".into()
                    }
                })
        };
        if note.is_empty() {
            format!("{position}/{total}")
        } else {
            format!("{position}/{total} | {note}")
        }
    };
    vec![
        Line::from(clip_cells(&summary, area.width, false)),
        Line::from(clip_cells(help, area.width, false)),
    ]
}

/// The system chooser is a full-viewport surface. Other MiOS popups still use
/// their shared launch policy; reserving their compact rectangle here hid the
/// selectable systems underneath four persistent metadata/help rows.
fn paint_selector(
    frame: &mut Frame,
    context: SelectorFrame<'_>,
    state: &mut ListState,
) -> SelectorHitboxes {
    let SelectorFrame {
        c, table, view, g, ..
    } = context;
    let [bg, fg, accent, subtle, muted] = c.palette;
    let viewport = frame.area();
    let footer_rows = if viewport.height >= 6 {
        2
    } else {
        u16::from(viewport.height >= 4)
    };
    let [body, footer] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(footer_rows)]).areas(viewport);
    let block = Block::default()
        .borders(if body.width >= 4 && body.height >= 3 {
            Borders::ALL
        } else {
            Borders::NONE
        })
        .border_type(if c.console {
            BorderType::Plain
        } else {
            BorderType::Rounded
        })
        .border_style(Style::default().fg(subtle))
        .title(Span::styled(
            format!(" {} ", c.menu.title),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(bg).fg(fg));
    let inner = block.inner(body);
    frame.render_widget(block, body);
    let tabs_visible = inner.height >= 2 && inner.width >= 12;
    let [navigation, content] = Layout::vertical([
        Constraint::Length(u16::from(tabs_visible)),
        Constraint::Min(1),
    ])
    .areas(inner);
    let navigation = if tabs_visible {
        Layout::horizontal([Constraint::Ratio(1, TABS as u32); TABS]).areas(navigation)
    } else {
        [Rect::default(); TABS]
    };
    let content_start = if tabs_visible { TABS } else { 0 };
    let highlight = Style::default()
        .bg(accent)
        .fg(bg)
        .add_modifier(Modifier::BOLD);
    if tabs_visible {
        let defaults = [
            c.menu.systems_title.as_str(),
            "Remote desktop",
            c.menu.apps_title.as_str(),
            "All",
        ];
        let labels: Vec<&str> = match c.menu.tabs.as_ref() {
            Some(tabs) if tabs.len() == TABS => tabs.iter().map(String::as_str).collect(),
            _ => defaults.to_vec(),
        };
        let active = view.index();
        for (index, area) in navigation.iter().enumerate() {
            let style = if state.selected() == Some(index) {
                highlight
            } else if index == active {
                Style::default()
                    .fg(accent)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(fg).bg(bg)
            };
            frame.render_widget(
                Paragraph::new(clip_cells(labels[index], area.width, false)).style(style),
                *area,
            );
        }
    }
    let items: Vec<ListItem> = table
        .iter()
        .skip(content_start)
        .map(|(choice, line, style)| {
            let value = menu_text(&line.to_string(), c.console);
            // Tree depth survives the whitespace squeeze: four leading spaces are one level,
            // drawn two cells deep.
            let lead = value.len() - value.trim_start_matches(' ').len();
            let indent = " ".repeat(lead.div_ceil(2));
            let value = format!(
                "{indent}{}",
                value.split_whitespace().collect::<Vec<_>>().join(" ")
            );
            ListItem::new(clip_cells(
                &value,
                content
                    .width
                    .saturating_sub(Line::from(g.pick).width() as u16),
                false,
            ))
            .style(if matches!(choice, None | Some(Choice::Toggle(_))) {
                style.fg(accent)
            } else {
                style.fg(fg)
            })
        })
        .collect();
    let mut content_state = ListState::default();
    *content_state.offset_mut() = state.offset();
    content_state.select(
        state
            .selected()
            .filter(|index| *index >= content_start)
            .map(|index| index - content_start),
    );
    frame.render_stateful_widget(
        List::new(items)
            .highlight_style(highlight)
            .highlight_symbol(g.pick),
        content,
        &mut content_state,
    );
    *state.offset_mut() = content_state.offset();
    if footer.height > 0 {
        frame.render_widget(
            Paragraph::new(selector_footer(context, state, footer))
                .style(Style::default().fg(muted).bg(bg)),
            footer,
        );
    }
    SelectorHitboxes {
        viewport,
        navigation,
        content,
        content_start,
        footer,
    }
}

/// Flip one tree branch from its default open/closed state (or back).
fn flip(toggled: &mut std::collections::BTreeSet<String>, key: &str) {
    if !toggled.remove(key) {
        toggled.insert(key.to_owned());
    }
}

fn pick(initial: &Config) -> Result<(Choice, Vec<Node>), String> {
    let mut current = initial.clone();
    let c = &mut current;
    let guard = TermGuard::arm();
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    // This node renders immediately; tailnet peers arrive from a worker when they answer
    // (or time out), so a slow peer never holds the raw-mode terminal.
    let mut nodes = vec![local_node(c)];
    let mut nested = discover_nested(c);
    let mut pending = Some(spawn_remote(c));
    let mut menu_pending = Some(spawn_menu(c));
    let mut discovery = MenuDiscovery::default();
    let mut view = MenuView::Systems;
    let mut toggled = std::collections::BTreeSet::new();
    let mut query = String::new();
    let mut searching = false;
    let mut focus_content = false;
    let mut selected = std::env::var("MIOS_EXECUTION_SESSION").unwrap_or_default();
    let mut status = "Discovering apps and running systems".to_owned();
    let mut probe_pending: Option<PendingSystemProbe> = None;
    let mut state = ListState::default();
    let mut remembered: Option<Choice> = None;
    let mut last_click: Option<(usize, Instant)> = None;
    let g = if c.console { &ASCII } else { &UNICODE };
    let deliveries = c
        .remote
        .as_ref()
        .map(Catalogue::delivery_choices)
        .unwrap_or_default();
    let mut delivery = deliveries.first().copied().unwrap_or(Delivery::Both);
    let result = loop {
        if let Some(rx) = &pending {
            match rx.try_recv() {
                Ok((view, remote)) => {
                    nodes.truncate(1);
                    apply_self(c, &mut nodes[0], &view);
                    nodes.extend(remote);
                    pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &menu_pending {
            if let Ok(result) = rx.try_recv() {
                discovery = result;
                if selected.is_empty() {
                    let operators: Vec<_> = discovery
                        .systems
                        .iter()
                        .filter(|s| s.operator && s.ready)
                        .collect();
                    if operators.len() == 1 {
                        selected = operators[0].selector.clone();
                    }
                }
                status = "Select Apps or Systems; / searches the complete menu".into();
                menu_pending = None;
            }
        }
        if let Some(probe) = &probe_pending {
            let selector = &probe.selector;
            if let Ok(result) = probe.receiver.try_recv() {
                if let Some(system) = discovery
                    .systems
                    .iter_mut()
                    .find(|s| &s.selector == selector && selected == *selector)
                {
                    match result {
                        Ok((label, target)) => {
                            system.label = format!("{label} via {selector}");
                            system.selector = target.clone();
                            system.ready = true;
                            system.error.clear();
                            selected = target;
                            view = MenuView::Apps;
                            query.clear();
                            focus_content = true;
                        }
                        Err(error) => {
                            system.ready = false;
                            system.error = error.clone();
                            status = error;
                        }
                    }
                }
                probe_pending = None;
            }
        }
        let target = discovery.systems.iter().find(|s| s.selector == selected);
        let table = menu_rows(MenuContext {
            c,
            nodes: &nodes,
            querying: pending.is_some(),
            nested: &nested,
            discovery: &discovery,
            view: &view,
            query: &query,
            selected: target,
            g,
            delivery,
            toggled: &toggled,
        });
        state.select(
            remembered
                .as_ref()
                .and_then(|want| table.iter().position(|r| r.0.as_ref() == Some(want)))
                .or_else(|| {
                    if query.is_empty() && !focus_content {
                        select_index(&table, None, "")
                    } else {
                        table
                            .iter()
                            .enumerate()
                            .skip(TABS)
                            .find(|(_, r)| r.0.is_some())
                            .map(|(i, _)| i)
                    }
                }),
        );
        focus_content = false;
        let context = SelectorFrame {
            c,
            table: &table,
            view: &view,
            target,
            query: &query,
            searching,
            status: &status,
            g,
        };
        let mut hitboxes = SelectorHitboxes::default();
        terminal
            .draw(|frame| hitboxes = paint_selector(frame, context, &mut state))
            .map_err(|error| error.to_string())?;
        if !event::poll(Duration::from_millis(250)).map_err(|e| e.to_string())? {
            continue;
        }
        let cur = state.selected().unwrap_or(0);
        let input = event::read().map_err(|e| e.to_string())?;
        if matches!(input, Event::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left))
            && terminal.size().map_err(|error| error.to_string())? != hitboxes.viewport.as_size()
        {
            terminal
                .draw(|frame| hitboxes = paint_selector(frame, context, &mut state))
                .map_err(|error| error.to_string())?;
        }
        let page = hitboxes.content.height.max(1) as usize;
        let mut activate = false;
        let next = match input {
            Event::Key(key) if key.kind == KeyEventKind::Press && searching => {
                match key.code {
                    KeyCode::Esc => {
                        searching = false;
                        query.clear();
                        remembered = None;
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        remembered = None;
                    }
                    KeyCode::Enter => {
                        searching = false;
                        activate = true;
                    }
                    KeyCode::Char(ch) if !ch.is_control() && query.len() < 4096 => {
                        query.push(ch);
                        remembered = None;
                    }
                    code => {
                        let next = navigate(&table, cur, code, page);
                        remembered = table.get(next).and_then(|r| r.0.clone());
                    }
                }
                if !activate {
                    continue;
                }
                cur
            }
            Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Char('/') => {
                    searching = true;
                    cur
                }
                KeyCode::Enter => {
                    activate = true;
                    cur
                }
                KeyCode::Char('n') | KeyCode::Tab => break Ok(Choice::New { node: 0 }),
                KeyCode::Char('r') => {
                    c.apps = config(&c.root)?.apps;
                    nodes[0] = local_node(c);
                    nested = discover_nested(c);
                    if menu_pending.is_none() {
                        menu_pending = Some(spawn_menu(c));
                    }
                    if pending.is_none() {
                        pending = Some(spawn_remote(c));
                    }
                    cur
                }
                KeyCode::Char('s') | KeyCode::Char('q') | KeyCode::Esc => break Ok(Choice::Shell),
                // Left folds the branch the selection is in (its own, or the nearest enclosing
                // one), Right unfolds a closed branch; elsewhere they move between tabs.
                code @ (KeyCode::Left | KeyCode::Right)
                    if !table
                        .get(cur)
                        .is_some_and(|row| matches!(row.0, Some(Choice::View(_)))) =>
                {
                    let open = |row: &Row| row.1.to_string().contains(g.open.trim());
                    let lead = |row: &Row| {
                        let text = row.1.to_string();
                        text.len() - text.trim_start().len()
                    };
                    match (code, table.get(cur)) {
                        (KeyCode::Right, Some(row @ (Some(Choice::Toggle(key)), _, _)))
                            if !open(row) =>
                        {
                            flip(&mut toggled, key);
                            cur
                        }
                        (KeyCode::Left, Some(row @ (Some(Choice::Toggle(key)), _, _)))
                            if open(row) =>
                        {
                            flip(&mut toggled, key);
                            cur
                        }
                        (KeyCode::Left, Some(row)) => {
                            let depth = lead(row);
                            table[..cur]
                                .iter()
                                .rposition(|r| {
                                    matches!(r.0, Some(Choice::Toggle(_))) && lead(r) < depth
                                })
                                .unwrap_or(cur)
                        }
                        _ => cur,
                    }
                }
                code => navigate(&table, cur, code, page),
            },
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollDown => navigate(&table, cur, KeyCode::Down, page),
                MouseEventKind::ScrollUp => navigate(&table, cur, KeyCode::Up, page),
                MouseEventKind::Down(MouseButton::Left) => {
                    let row = hitboxes.row_at(m.column, m.row, state.offset());
                    let inside = row.is_some();
                    let row = row.unwrap_or(cur);
                    if inside && table.get(row).is_some_and(|r| r.0.is_some()) {
                        // A second click on the same row within half a second opens it.
                        activate = row < hitboxes.content_start
                            || last_click.is_some_and(|(r, t)| {
                                r == row && t.elapsed() < Duration::from_millis(500)
                            });
                        last_click = Some((row, Instant::now()));
                        row
                    } else {
                        cur
                    }
                }
                _ => cur,
            },
            _ => cur,
        };
        remembered = table.get(next).and_then(|r| r.0.clone());
        if activate {
            if let Some(choice) = remembered.clone() {
                match choice {
                    Choice::View(next) => {
                        view = next;
                        query.clear();
                        focus_content = true;
                        remembered = None;
                    }
                    Choice::Notice(message) => {
                        status = message;
                    }
                    Choice::Toggle(key) => flip(&mut toggled, &key),
                    Choice::RemoteOptions => {
                        let at = deliveries.iter().position(|d| *d == delivery).unwrap_or(0);
                        delivery = deliveries
                            .get((at + 1) % deliveries.len().max(1))
                            .copied()
                            .unwrap_or(Delivery::Both);
                        status = format!("Graphical sessions open in: {}", delivery.label());
                    }
                    Choice::SelectSystem(selector) => {
                        if discovery
                            .systems
                            .iter()
                            .any(|s| s.selector == selector && s.ready)
                        {
                            selected = selector;
                            view = MenuView::Apps;
                            query.clear();
                            focus_content = true;
                            remembered = None;
                        } else if probe_pending.is_none() {
                            selected = selector.clone();
                            let (tx, rx) = mpsc::channel();
                            let config = c.clone();
                            let requested = selector.clone();
                            std::thread::spawn(move || {
                                let _ = tx.send(probe_system(&config, &requested));
                            });
                            status =
                                "Probing the selected system; no application has been launched"
                                    .into();
                            probe_pending = Some(PendingSystemProbe {
                                selector,
                                receiver: rx,
                            });
                        }
                    }
                    other => break Ok(other),
                }
            }
        }
    };
    drop(guard);
    result.map(|choice| (choice, nodes))
}

/// A session window change affects every attached client of that session. Bind
/// in-pane TUI launches to the sole attached client of the exact invoking pane;
/// never infer an operator client from the configured discovery server.
fn unique_pane_client(pane: &str, session: &str, rows: &str) -> Result<String, String> {
    let mut clients = Vec::new();
    for row in rows.lines() {
        let columns: Vec<_> = row.split('\t').collect();
        if columns.len() != 3 {
            return Err("Malformed tmux client identity".into());
        }
        if columns[1] == session {
            if !crate::launcher::client_ok(columns[0]) {
                return Err("Invalid tmux client identity".into());
            }
            clients.push((columns[0].to_owned(), columns[2]));
        }
    }
    match clients.as_slice() {
        [(client, current)] if *current == pane => Ok(client.clone()),
        [] => Err("No attached tmux client owns this selector pane".into()),
        [_] => Err("The attached tmux client is viewing another pane".into()),
        _ => Err("Multiple attached tmux clients share this selector session".into()),
    }
}

fn current_tmux_client() -> Result<Option<String>, String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let Some(witness) = std::env::var_os("TMUX") else {
        return Ok(None);
    };
    let witness = witness.to_str().ok_or("Invalid TMUX identity")?;
    let socket = witness.split(',').next().unwrap_or_default();
    if !socket.starts_with('/') || socket.chars().any(char::is_control) {
        return Err("Invalid TMUX socket identity".into());
    }
    let metadata = std::fs::symlink_metadata(socket).map_err(|e| format!("TMUX socket: {e}"))?;
    if !metadata.file_type().is_socket() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err("TMUX socket is not owned by this selector user".into());
    }
    let pane = std::env::var("TMUX_PANE").map_err(|_| "TMUX_PANE is required inside tmux")?;
    if !pane.starts_with('%') || pane.len() < 2 || !pane[1..].bytes().all(|c| c.is_ascii_digit()) {
        return Err("Invalid TMUX_PANE identity".into());
    }
    let deadline = Instant::now() + LOCAL_DEADLINE;
    let query = |args: &[&str]| -> Result<String, String> {
        let output = run_bounded(
            tmux_query_command().args(["-S", socket]).args(args),
            deadline,
        )?;
        if !output.status.success() {
            return Err(format!(
                "Cannot verify selector client: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        String::from_utf8(output.stdout)
            .map(|value| value.trim_end_matches('\n').to_owned())
            .map_err(|_| "Invalid tmux identity encoding".into())
    };
    let identity = query(&[
        "display-message",
        "-p",
        "-t",
        &pane,
        "#{pane_id}\t#{session_id}",
    ])?;
    let Some((actual_pane, session)) = identity.split_once('\t') else {
        return Err("Cannot verify the selector pane session".into());
    };
    if actual_pane != pane
        || !session.starts_with('$')
        || session.len() < 2
        || !session[1..].bytes().all(|c| c.is_ascii_digit())
    {
        return Err("Selector pane session identity changed".into());
    }
    let rows = query(&[
        "list-clients",
        "-F",
        "#{client_name}\t#{session_id}\t#{pane_id}",
    ])?;
    unique_pane_client(&pane, session, &rows).map(Some)
}

fn app_command(id: &str, console: bool) -> Result<Command, String> {
    let mut command = Command::new(TERMINAL);
    command.args(["--app", id, "--console", if console { "1" } else { "0" }]);
    if let Some(client) = current_tmux_client()? {
        command.args(["--client", &client]);
    }
    Ok(command)
}

fn session_choice(node: usize, session: &Session) -> Choice {
    if let Some(reason) = &session.unavailable {
        return Choice::Notice(reason.clone());
    }
    match &session.socket {
        Some(socket) => Choice::AttachSocket {
            node,
            socket: socket.clone(),
            session: session
                .target
                .clone()
                .unwrap_or_else(|| session.name.clone()),
        },
        None => Choice::Attach {
            node,
            session: session.name.clone(),
        },
    }
}

/// Build the remote SSH command for attach, new-session, socket-attach, SSH shell, or sign-in.
/// Reuses the exact `Node` transport metadata (including any verified fallback `ssh_port`
/// resolved during discovery) without weakening `BatchMode` or `StrictHostKeyChecking`.
fn remote_exec_command(choice: &Choice, nodes: &[Node], c: &Config) -> Option<Command> {
    let mut cmd = Command::new("ssh");
    match choice {
        Choice::SshShell { node } => {
            cmd.arg("-t").args(node_ssh_args(c, &nodes[*node]));
        }
        Choice::SignIn { node } => {
            let windows = peer_config(c, &nodes[*node].name, &nodes[*node].address)
                .is_some_and(|peer| peer.backend == PeerBackend::NativeWindows);
            let remote = if windows {
                native_windows_command(c, None)
            } else {
                format!("{TERMINAL} --picker")
            };
            cmd.arg(if windows { "-tt" } else { "-t" })
                .args(sign_in_ssh_args(c, &nodes[*node]))
                .arg(remote);
        }
        Choice::AttachSocket {
            node,
            socket,
            session,
        } if !nodes[*node].local => {
            cmd.arg("-t")
                .args(node_ssh_args(c, &nodes[*node]))
                .arg(format!(
                    "{} sessions --root / --attach-socket {} --attach-session {}",
                    shell_quote(
                        peer_config(c, &nodes[*node].name, &nodes[*node].address)
                            .and_then(|peer| peer.inventory_program.as_deref())
                            .unwrap_or(&c.inventory_program)
                    ),
                    shell_quote(socket),
                    shell_quote(session)
                ));
        }
        Choice::Attach { node, session }
            if !nodes[*node].local
                && peer_config(c, &nodes[*node].name, &nodes[*node].address)
                    .is_some_and(|peer| peer.backend == PeerBackend::NativeWindows) =>
        {
            cmd.arg("-tt")
                .args(node_ssh_args(c, &nodes[*node]))
                .arg(native_windows_command(c, Some(session)));
        }
        Choice::Attach { node, session } if !nodes[*node].local => {
            cmd.arg("-t")
                .args(node_ssh_args(c, &nodes[*node]))
                .arg(format!("{TERMINAL} --session {}", shell_quote(session)));
        }
        Choice::New { node } if !nodes[*node].local => {
            cmd.arg("-t")
                .args(node_ssh_args(c, &nodes[*node]))
                .arg(format!("{TERMINAL} --bare"));
        }
        _ => return None,
    }
    Some(cmd)
}

fn exec(choice: Choice, nodes: &[Node], c: &Config) -> String {
    if let Some(mut command) = remote_exec_command(&choice, nodes, c) {
        return format!("exec failed: {}", command.exec());
    }
    let err = match choice {
        Choice::GlobalLaunch { name, session } => Command::new(&c.menu.launch_program)
            .arg(name)
            .env("MIOS_EXECUTION_SESSION", session)
            .exec(),
        Choice::View(_)
        | Choice::SelectSystem(_)
        | Choice::Notice(_)
        | Choice::RemoteOptions
        | Choice::Toggle(_) => return "Menu selection is not an execution request".into(),
        Choice::Remote {
            node,
            entry,
            transport,
        } => return remote_handoff(c, nodes, node, &entry, transport),
        Choice::PairStream => return pair_handoff(c, nodes),
        Choice::Attach { node, session } if nodes[node].local => {
            Command::new(TERMINAL).args(["--session", &session]).exec()
        }
        Choice::AttachSocket {
            node,
            socket,
            session,
        } if nodes[node].local => {
            return crate::desktop::attach_existing(&c.root, Path::new(&socket), &session)
                .map(|_| String::new())
                .unwrap_or_else(|error| error);
        }
        Choice::AttachNested {
            socket,
            session,
            tmux_root,
        } => {
            let mut cmd = Command::new("tmux");
            let root = tmux_root.as_deref().unwrap_or(&c.socket_root);
            cmd.env("TMUX_TMPDIR", root)
                .args(["-L", &socket, "attach-session", "-t", &session])
                .exec()
        }
        Choice::Workspace => Command::new(TERMINAL).arg("--workspace").exec(),
        Choice::App { id } => match app_command(&id, c.console) {
            Ok(mut command) => command.exec(),
            Err(error) => return error,
        },
        Choice::New { node } if nodes[node].local => Command::new(TERMINAL).arg("--bare").exec(),
        Choice::NewNested { socket, tmux_root } => {
            let mut cmd = Command::new("tmux");
            let root = tmux_root.as_deref().unwrap_or(&c.socket_root);
            cmd.env("TMUX_TMPDIR", root)
                .args(["-L", &socket, "new-session"])
                .exec()
        }
        Choice::Shell => Command::new(TERMINAL).arg("--bare").exec(),
        Choice::SshShell { .. }
        | Choice::SignIn { .. }
        | Choice::Attach { .. }
        | Choice::AttachSocket { .. }
        | Choice::New { .. } => unreachable!("handled by remote_exec_command"),
    };
    format!("exec failed: {err}")
}

/// A terminal hyperlink (OSC 8) whose text is the URL itself, so a terminal without OSC 8
/// still shows something to copy; the Linux console gets the plain URL.
fn link(url: &str, console: bool) -> String {
    if console {
        url.to_owned()
    } else {
        format!("\x1b]8;;{url}\x1b\\{url}\x1b]8;;\x1b\\")
    }
}

/// The graphical seat this selector runs on, found the repo's way: never over SSH
/// (SSH_CONNECTION, SSH_CLIENT, SSH_TTY -- the web terminal reaches the selector through its ssh
/// hop as well), and only in a logind session of type wayland or x11 (XDG_SESSION_TYPE, the Type
/// loginctl shows) that has its display (WAYLAND_DISPLAY or DISPLAY). Some(type) when it does.
fn graphical_seat(env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let set = |key: &str| env(key).is_some_and(|value| !value.is_empty());
    if over_ssh(&env) {
        return None;
    }
    let kind = env("XDG_SESSION_TYPE").filter(|t| t == "wayland" || t == "x11")?;
    (set("WAYLAND_DISPLAY") || set("DISPLAY")).then_some(kind)
}

/// This selector runs over SSH (SSH_CONNECTION, SSH_CLIENT, SSH_TTY; the web terminal's hop
/// included): a remote terminal such as the operator's phone, which opens links itself.
fn over_ssh(env: impl Fn(&str) -> Option<String>) -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|key| env(key).is_some_and(|value| !value.is_empty()))
}

/// A web app target's lines (the IDE): its tailnet URL as a terminal link, the ssh port forward
/// and the URL it opens on the client, and -- from a remote terminal -- the phone client's
/// command for it ([[remote.sessions.transports]] client_label / client_command).
fn web_app_lines(target: &Target, remote: bool, console: bool) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(url) = &target.browser {
        out.push(format!("  Open:              {}", link(url, console)));
    }
    if let (Some(tunnel), Some(local)) = (&target.tunnel, &target.local) {
        out.push(format!("  ssh tunnel:        {tunnel}"));
        out.push(format!("  then open:         {}", link(local, console)));
    }
    if remote {
        if let (Some(label), Some(command)) = (&target.client_label, &target.client) {
            let label = format!("{label}:");
            out.push(menu_text(&format!("  {label:<18} {command}"), console));
        }
    }
    out
}

/// `program` as PATH would run it: a path is taken as given, a bare name searched in $PATH.
fn on_path(program: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let runs = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return runs(Path::new(program));
    }
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| runs(&dir.join(program))))
}

/// Start a stream client on this seat, detached from the selector's terminal.
fn launch_detached(argv: &[String]) -> Result<(), String> {
    let (program, args) = argv.split_first().ok_or("empty launch command")?;
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map(|_client| ())
        .map_err(|error| format!("{program}: {error}"))
}

fn read_answer() -> String {
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line.trim().to_ascii_lowercase()
}

/// Print a resolved remote target for the client's default app and/or browser, confirming a
/// warning first, then return to the selector. The terminal is cooked here (the selector ran in
/// its own private tmux); no credential is ever printed: the client signs in at the remote side.
fn remote_handoff(
    c: &Config,
    nodes: &[Node],
    node: usize,
    entry: &str,
    kind: Option<Kind>,
) -> String {
    use std::io::Write;
    let (Some(catalogue), Some(chosen)) = (&c.remote, nodes.get(node)) else {
        return "Remote sessions are not configured".into();
    };
    let hosts: Vec<Host> = nodes.iter().map(|node| remote_host(c, node)).collect();
    let mesh = Mesh {
        gateway: hosts.first(),
        hosts: &hosts,
    };
    let target = match catalogue.resolve(entry, kind, &remote_host(c, chosen), &mesh) {
        Ok(target) => target,
        Err(error) => return error,
    };
    let mut out = std::io::stdout();
    let title = match kind {
        Some(kind) => format!(
            "{} on {} via {}",
            target.label,
            target.host,
            catalogue.transport_label(kind)
        ),
        None => format!("{} on {}", target.label, target.host),
    };
    let _ = writeln!(out, "\n{}", menu_text(&title, c.console));
    let proceed = match &target.warning {
        Some(warning) => {
            let _ = write!(out, "\nWARNING: {warning}\nContinue? [y/N] ");
            let _ = out.flush();
            matches!(read_answer().as_str(), "y" | "yes")
        }
        None => true,
    };
    if proceed {
        if let Some(account) = &target.account {
            let _ = writeln!(
                out,
                "  Sign in as:        {account} (the client asks for the password)"
            );
        }
        if let Some(app) = &target.app {
            let _ = writeln!(out, "  Default app:       {}", link(app, c.console));
        }
        // A stream: on this graphical seat its client starts here; from a remote terminal the
        // client is yours to open, so say where it connects and how (launch_help).
        if let Some(argv) = target.launch.as_ref().filter(|argv| !argv.is_empty()) {
            let seat = graphical_seat(|key| std::env::var(key).ok());
            let started = match &seat {
                Some(_) if on_path(&argv[0]) => launch_detached(argv),
                Some(seat) => Err(format!("{} is not installed on this {seat} seat", argv[0])),
                None => Err(String::new()),
            };
            match started {
                Ok(()) => {
                    let _ = writeln!(
                        out,
                        "  Started on this {} seat: {}",
                        seat.as_deref().unwrap_or_default(),
                        menu_text(&argv.join(" "), c.console)
                    );
                }
                Err(why) => {
                    if !why.is_empty() {
                        let _ = writeln!(out, "  Not started here: {why}");
                    }
                    if let Some(endpoint) = &target.endpoint {
                        let _ = writeln!(out, "  Host:              {endpoint}");
                    }
                    if let Some(application) = &target.application {
                        let _ = writeln!(out, "  Application:       {application}");
                    }
                    if let Some(help) = &target.help {
                        let _ = writeln!(out, "  {}", menu_text(help, c.console));
                    }
                }
            }
        }
        if let Some(file) = &target.rdp_file {
            let _ = writeln!(out, "  .rdp file (save as a .rdp to open it):");
            for line in file.lines() {
                let _ = writeln!(out, "      {line}");
            }
        }
        if kind.is_some_and(Kind::web_app) {
            let remote = over_ssh(|key| std::env::var(key).ok());
            for line in web_app_lines(&target, remote, c.console) {
                let _ = writeln!(out, "{line}");
            }
        } else if let Some(browser) = &target.browser {
            let _ = writeln!(out, "  Browser stream:    {}", link(browser, c.console));
        }
        if let Some(note) = &target.note {
            let _ = writeln!(out, "  {note}");
        }
        // Moonlight asks to pair a host it has not paired yet: its PIN is entered here, and the
        // host's Sunshine takes it through its local API (never its web UI).
        if kind == Some(Kind::Sunshine) {
            let _ = write!(
                out,
                "\n  If Moonlight shows a pairing PIN, enter it here (Enter skips): "
            );
            let _ = out.flush();
            let pin = read_answer();
            if !pin.is_empty() {
                pair_and_report(c, chosen, &pin, &mut out);
            }
        }
    } else {
        let _ = writeln!(out, "Cancelled; nothing was opened.");
    }
    back_to_selector(c, &mut out)
}

/// "Enter: back to the session selector", then the selector again.
fn back_to_selector(c: &Config, out: &mut std::io::Stdout) -> String {
    use std::io::Write;
    let _ = write!(out, "\nEnter: back to the session selector ");
    let _ = out.flush();
    let _ = read_answer();
    let error = match std::env::current_exe() {
        Ok(selector) => Command::new(selector)
            .args(["sessions", "--root"])
            .arg(&c.root)
            .exec(),
        Err(error) => error,
    };
    format!("exec failed: {error}")
}

/// This WSL guest's Windows host: its computer name through interop ([remote.sunshine.windows]
/// host_probe), bounded; None off a WSL guest or when it cannot say.
fn this_windows_host(c: &Config) -> Option<String> {
    if c.virtualization != "wsl" || c.windows_host_probe.is_empty() {
        return None;
    }
    let out = run_bounded(
        &mut Command::new(&c.windows_host_probe),
        Instant::now() + LOCAL_DEADLINE,
    )
    .ok()
    .filter(|out| out.status.success())?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!name.is_empty()).then_some(name)
}

/// The `miosd stream pair` that pairs on `node`: run here (this host's Sunshine, or this WSL
/// guest's Windows host's through interop), or over the mesh SSH path on the host whose
/// Sunshine it is (a Windows host's through its windows-interop guest). Its own output reports.
fn pair_command(
    c: &Config,
    node: &Node,
    pin: &str,
    name: Option<&str>,
    pairing_id: Option<&str>,
) -> Result<Command, String> {
    crate::stream_pair::check_request(pin, name, pairing_id)?;
    let backend = peer_config(c, &node.name, &node.address).map(|peer| peer.backend.clone());
    let windows = matches!(
        backend,
        Some(PeerBackend::WindowsInterop | PeerBackend::NativeWindows)
    );
    let mut tail: Vec<String> = vec!["stream".into(), "pair".into(), "--pin".into(), pin.into()];
    if windows {
        tail.push("--windows".into());
    }
    if let Some(name) = name {
        tail.extend(["--name".into(), name.into()]);
    }
    if let Some(id) = pairing_id {
        tail.extend(["--pairing-id".into(), id.into()]);
    }
    let own_windows_host = windows
        && this_windows_host(c).is_some_and(|computer| {
            [
                node.host_name.as_str(),
                node.dns_name.split('.').next().unwrap_or_default(),
                node.name.as_str(),
            ]
            .iter()
            .any(|n| n.eq_ignore_ascii_case(&computer))
        });
    if node.local || own_windows_host {
        let exe = std::env::current_exe().map_err(|e| format!("miosd: {e}"))?;
        let mut command = Command::new(exe);
        // `--root` belongs to the verb (stream pair), not to miosd itself.
        command
            .args(&tail[..2])
            .arg("--root")
            .arg(&c.root)
            .args(&tail[2..]);
        return Ok(command);
    }
    match backend {
        Some(PeerBackend::NativeWindows) => Err(format!(
            "{} is reached through its native Windows endpoint, which holds no Sunshine login: pair it from its WSL guest (a windows-interop peer), or on that guest: miosd stream pair --windows --pin <PIN>",
            node.name
        )),
        _ => {
            let program = peer_config(c, &node.name, &node.address)
                .and_then(|peer| peer.inventory_program.as_deref())
                .unwrap_or(&c.inventory_program);
            let remote: Vec<String> = std::iter::once(shell_quote(program))
                .chain(tail.iter().map(|arg| shell_quote(arg)))
                .collect();
            let mut command = Command::new("ssh");
            command
                .args(node_ssh_args(c, node))
                .arg(remote.join(" "));
            Ok(command)
        }
    }
}

/// Pair on `node` now, the result printed by the pairing itself; a failure to start it here.
fn pair_and_report(c: &Config, node: &Node, pin: &str, out: &mut std::io::Stdout) {
    use std::io::Write;
    match pair_command(c, node, pin, None, None).and_then(|mut command| {
        command
            .status()
            .map_err(|error| format!("{}: {error}", command.get_program().to_string_lossy()))
    }) {
        Ok(status) if status.success() => {}
        Ok(_) => {
            let _ = writeln!(
                out,
                "  Not paired: start pairing in Moonlight again and enter the new PIN."
            );
        }
        Err(error) => {
            let _ = writeln!(out, "  Not paired: {}", menu_text(&error, c.console));
        }
    }
}

/// Options > Pair a Moonlight client: the host whose Sunshine pairs (asked when several stream),
/// then the PIN Moonlight shows once pairing starts there (add the host, select it).
fn pair_handoff(c: &Config, nodes: &[Node]) -> String {
    use std::io::Write;
    let mut out = std::io::stdout();
    let Some(catalogue) = &c.remote else {
        return "Remote sessions are not configured".into();
    };
    let hosts: Vec<&Node> = nodes
        .iter()
        .filter(|node| catalogue.pairs_moonlight(&node.roles))
        .collect();
    let _ = writeln!(out, "\nPair a Moonlight client");
    let chosen = match hosts.as_slice() {
        [] => {
            let _ = writeln!(out, "  No host here streams to Moonlight.");
            None
        }
        [one] => Some(*one),
        many => {
            for (index, node) in many.iter().enumerate() {
                let _ = writeln!(out, "  {}. {}", index + 1, menu_text(&node.name, c.console));
            }
            let _ = write!(out, "  Which host's Sunshine [1-{}]: ", many.len());
            let _ = out.flush();
            read_answer()
                .parse::<usize>()
                .ok()
                .and_then(|n| many.get(n.wrapping_sub(1)))
                .copied()
        }
    };
    match chosen {
        Some(node) => {
            let _ = write!(
                out,
                "  In Moonlight, add {} and select it to start pairing; then enter the PIN it shows (Enter cancels): ",
                menu_text(
                    if node.dns_name.is_empty() { &node.name } else { &node.dns_name },
                    c.console
                )
            );
            let _ = out.flush();
            let pin = read_answer();
            if pin.is_empty() {
                let _ = writeln!(out, "  Cancelled; nothing was paired.");
            } else {
                pair_and_report(c, node, &pin, &mut out);
            }
        }
        None if !hosts.is_empty() => {
            let _ = writeln!(out, "  Cancelled; nothing was paired.");
        }
        None => {}
    }
    back_to_selector(c, &mut out)
}

/// `miosd stream pair --host <h>`: find `host` among this node and its mesh hosts (the tailnet
/// and [[terminal.sessions.peers]], no inventory query) and pair there.
pub fn pair_on_host(args: &crate::stream_pair::PairArgs, host: &str) -> Result<String, String> {
    crate::stream_pair::check_request(&args.pin, args.name.as_deref(), args.pairing_id.as_deref())?;
    let c = config(&args.root)?;
    let me = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .unwrap_or_default()
        .trim()
        .to_owned();
    if host.eq_ignore_ascii_case("localhost") || host.eq_ignore_ascii_case(&me) {
        let here = crate::stream_pair::PairArgs {
            host: None,
            ..args.clone()
        };
        return crate::stream_pair::pair_here(&here);
    }
    let tailnet_view = discover_tailnet(&c, Instant::now() + Duration::from_secs(60));
    let view = self_view_of(&tailnet_view);
    if host.eq_ignore_ascii_case(&view.dns_name)
        || host.eq_ignore_ascii_case(&view.host_name)
        || (!view.address.is_empty() && host == view.address)
    {
        let here = crate::stream_pair::PairArgs {
            host: None,
            ..args.clone()
        };
        return crate::stream_pair::pair_here(&here);
    }
    let wanted = host.trim_end_matches('.');
    let node = collect_view_candidates(&c, &tailnet_view)
        .into_iter()
        .map(|(node, _)| node)
        .find(|node| {
            [
                node.name.as_str(),
                node.host_name.as_str(),
                node.dns_name.as_str(),
                node.dns_name.split('.').next().unwrap_or_default(),
                node.address.as_str(),
            ]
            .iter()
            .any(|n| !n.is_empty() && n.eq_ignore_ascii_case(wanted))
        })
        .ok_or_else(|| {
            format!("no mesh host {host} here (tailnet peers and [[terminal.sessions.peers]])")
        })?;
    let mut command = pair_command(
        &c,
        &node,
        &args.pin,
        args.name.as_deref(),
        args.pairing_id.as_deref(),
    )?;
    let status = command
        .status()
        .map_err(|error| format!("{}: {error}", command.get_program().to_string_lossy()))?;
    if status.success() {
        Ok(String::new())
    } else {
        Err(crate::stream_pair::REPORTED.into())
    }
}

/// The web terminal logon's hop to this node's own sshd, and where it goes (for a refusal).
#[derive(Debug, PartialEq)]
struct Hop {
    target: String,
    args: Vec<String>,
}

/// The port a WSL guest's Windows host forwards to the guest's sshd: the ssh transport of this
/// node's own availability report (its wsl_port key there), else [terminal.sessions].ssh_port.
fn forwarded_ssh_port(c: &Config) -> Result<u16, String> {
    let ssh = c.availability.as_ref().and_then(|report| {
        report
            .data
            .iter()
            .flat_map(|session| &session.transports)
            .find(|transport| transport.protocol == "ssh")
    });
    match ssh {
        Some(t) if t.available => Ok(t.port),
        Some(t) => Err(format!(
            "this guest's sshd cannot be reached through its Windows host: {}",
            t.reason
                .as_deref()
                .unwrap_or("its ssh transport is unavailable")
        )),
        None => u16::try_from(c.ssh_port)
            .map_err(|_| "terminal.sessions.ssh_port is not a port".to_owned()),
    }
}

/// The hop's ssh arguments. On this node's tailnet address; on a WSL guest seen through its
/// Windows host, on that host's tailnet address at the port it forwards to this guest's sshd,
/// with the guest's own host key trusted under its own name (HostKeyAlias, which provisioning
/// writes into [terminal.sessions].known_hosts_file).
fn web_hop(c: &Config, view: &tailnet::View, os_hostname: &str) -> Result<Hop, String> {
    match view.source {
        Source::Tailscaled => {
            let me = self_view_of(view);
            if me.address.is_empty() {
                return Err(format!(
                    "this node has no tailnet address{}; the web terminal logon reaches the remote login through this node's sshd on the tailnet",
                    view.reason
                        .as_ref()
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default()
                ));
            }
            let name = peer_name(&me.dns_name, &me.host_name);
            Ok(Hop {
                args: ssh_args(c, &me.address, &name),
                target: me.address,
            })
        }
        Source::WindowsHost => {
            let reach = view.reach();
            if let Some(reason) = reach.reason {
                return Err(format!(
                    "this WSL guest sees no tailnet ({reason}); the web terminal logon reaches the remote login through its Windows host's port forward to this guest's sshd"
                ));
            }
            let port = forwarded_ssh_port(c)?;
            let alias = tailnet::guest_alias(os_hostname);
            if alias.is_empty() {
                return Err(
                    "this WSL guest has no hostname to trust its own sshd host key under".into(),
                );
            }
            Ok(Hop {
                args: ssh_args_with(c, &reach.address, &alias, Some(port), Some(&alias)),
                target: format!(
                    "{}:{port}, the port forward of {} to this guest",
                    reach.address, reach.host
                ),
            })
        }
    }
}

/// The web terminal's logon ([terminal.remote_login].web_entry; the ttyd bash terminal and the
/// Portal terminal run it). ttyd's own login authenticated only the browser transport, so this
/// hops over this node's own sshd on its tailnet address with the account's mesh SSH identity
/// (as for [terminal.sessions] peers, never a password): there the unchanged SSH-origin remote
/// login runs tuigreet over real PAM, the single sign-on, and its session command opens the
/// user's configured default app (`mios-terminal --default`). A WSL guest (MiOS-DEV) has no tailnet address of its own: it hops through its
/// Windows host's port forward to its own sshd (see [`web_hop`]). Policy is read only from the
/// trusted vendor and host tiers.
pub fn web_entry(root: &Path) -> Result<(), String> {
    let trusted = mios_resolver::resolve_projection(Path::new("/"))
        .map_err(|error| format!("trusted web terminal policy: {error}"))?;
    let enabled = trusted
        .get("terminal")
        .and_then(|t| t.get("remote_login"))
        .and_then(|r| r.get("web_entry"))
        .and_then(Value::as_bool);
    if enabled != Some(true) {
        return Err("the web terminal logon is off ([terminal.remote_login].web_entry)".into());
    }
    if unsafe { libc::isatty(0) } != 1 || unsafe { libc::isatty(1) } != 1 {
        return Err("the web terminal logon needs an interactive terminal".into());
    }
    let c = config(root)?;
    // Bounded by [tailscale.status].timeout_ms itself.
    let view = discover_tailnet(&c, Instant::now() + Duration::from_secs(60));
    let host_name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let hop = web_hop(&c, &view, &host_name)?;
    let code = Command::new("ssh")
        .arg("-tt")
        .args(&hop.args)
        .arg(TERMINAL)
        .status()
        .map_err(|error| format!("ssh: {error}"))?
        .code();
    // 255 is ssh's own failure; any other status is how the signed-in session ended.
    if code == Some(255) {
        return Err(format!(
            "ssh to this node ({}) was refused: the web terminal logon needs this account's mesh SSH identity and a trusted host key, as for [terminal.sessions] peers",
            hop.target
        ));
    }
    Ok(())
}

#[derive(serde::Deserialize, serde::Serialize)]
struct Selection {
    choice: Choice,
    nodes: Vec<Node>,
}

static SELECTOR_INTERRUPTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

extern "C" fn selector_interrupt(_: libc::c_int) {
    SELECTOR_INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

struct SelectorSignals(Vec<(libc::c_int, libc::sigaction)>);

impl SelectorSignals {
    fn arm() -> Result<Self, String> {
        SELECTOR_INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut guard = Self(Vec::new());
        for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
            // The handler only stores a lock-free flag. Executed children restore
            // caught dispositions to default, so their own terminal handling is retained.
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
            action.sa_sigaction = selector_interrupt as *const () as usize;
            unsafe {
                libc::sigemptyset(&mut action.sa_mask);
            }
            if unsafe { libc::sigaction(signal, &action, &mut previous) } != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            guard.0.push((signal, previous));
        }
        Ok(guard)
    }
}

impl Drop for SelectorSignals {
    fn drop(&mut self) {
        for (signal, previous) in self.0.iter().rev() {
            unsafe {
                libc::sigaction(*signal, previous, std::ptr::null_mut());
            }
        }
    }
}

fn portal_selection(c: &Config) -> Result<Selection, String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    let uid = unsafe { libc::getuid() };
    let runtime = PathBuf::from(format!("/run/user/{uid}"));
    let metadata = std::fs::symlink_metadata(&runtime).map_err(|error| error.to_string())?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err("session selector needs the caller's private runtime directory".into());
    }
    let mut random = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut random))
        .map_err(|error| error.to_string())?;
    let nonce: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let directory = runtime.join(format!("mios-selector-{nonce}"));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .map_err(|error| error.to_string())?;
    let socket = directory.join("tmux.sock");
    let selection_path = directory.join("selection.json");
    let result = (|| {
        let projection = run_bounded(
            Command::new("/usr/bin/mios-gen")
                .args(["render-tmux-theme", "--root"])
                .arg(&c.root)
                .arg("--runtime")
                .arg(&directory),
            Instant::now() + Duration::from_millis(c.discovery_timeout_ms),
        )
        .map_err(|error| format!("selector theme projection: {error}"))?;
        if !projection.status.success() {
            return Err("selector SSOT theme projection failed".into());
        }
        let conf = directory.join("tmux.conf");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&conf)
            .map_err(|error| error.to_string())?;
        writeln!(
            file,
            "\nset -g @mios-bare 1\nset -s exit-empty on\nset -g exit-unattached on"
        )
        .map_err(|error| error.to_string())?;
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let _signals = SelectorSignals::arm()?;
        let mut client = Command::new(&c.tmux_binary);
        client
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env("MIOS_OMP_THEME", directory.join("mios.omp.json"));
        // Drawn on the Linux console (even through an outer tmux pane): the private selector
        // server's client says so, or its theme draws Nerd/powerline glyphs the console lacks.
        if c.console {
            client.env("TERM", &c.console_term);
        }
        let mut client = client
            .args(["-S"])
            .arg(&socket)
            .arg("-f")
            .arg(&conf)
            .args([
                "new-session",
                "-s",
                "selector",
                "-e",
                "TMUXOS_SESSION_BARE=1",
                "--",
            ])
            .arg(executable)
            .args(["sessions", "--root"])
            .arg(&c.root)
            .arg("--selection-output")
            .arg(&selection_path)
            .spawn()
            .map_err(|error| format!("native tmux selector: {error}"))?;
        let status = loop {
            if SELECTOR_INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = client.kill();
                let _ = client.wait();
                return Err("session selector terminal disconnected".into());
            }
            match client.try_wait().map_err(|error| error.to_string())? {
                Some(status) => break status,
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        if !status.success() {
            return Err(format!("session selector exited with {status}"));
        }
        let input = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&selection_path)
            .map_err(|_| "session selector closed without a choice".to_owned())?;
        let metadata = input.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
            || metadata.len() > 1024 * 1024
        {
            return Err("session selector choice is not a private bounded record".into());
        }
        serde_json::from_reader(input).map_err(|error| format!("session selection: {error}"))
    })();
    // Only this invocation's private selector server is closed; chosen sessions are never touched.
    let _ = run_bounded(
        Command::new(&c.tmux_binary)
            .arg("-S")
            .arg(&socket)
            .arg("kill-server"),
        Instant::now() + LOCAL_DEADLINE,
    );
    let _ = std::fs::remove_dir_all(&directory);
    result
}

/// Every host's offered [remote.sessions] targets (or why each is unavailable), credential-free.
fn remote_inventory(c: &Config, nodes: &[Node]) -> serde_json::Value {
    let Some(catalogue) = &c.remote else {
        return serde_json::json!({ "error": c.remote_error });
    };
    let known: Vec<Host> = nodes.iter().map(|node| remote_host(c, node)).collect();
    let mesh = Mesh {
        gateway: known.first(),
        hosts: &known,
    };
    let hosts: Vec<_> = nodes
        .iter()
        .zip(&known)
        .map(|(node, host)| {
            let targets: Vec<_> = catalogue
                .offers(&host.roles, Delivery::Both)
                .into_iter()
                .filter(|offer| offer.transport.is_some())
                .map(
                    |offer| match catalogue.resolve(&offer.entry, offer.transport, host, &mesh) {
                        Ok(target) => serde_json::json!(target),
                        Err(error) => serde_json::json!({ "entry": offer.entry,
                            "transport": offer.transport, "unavailable": error }),
                    },
                )
                .collect();
            serde_json::json!({ "node": node.name, "roles": node.roles, "targets": targets })
        })
        .collect();
    serde_json::json!({ "title": catalogue.title, "hosts": hosts })
}

/// `list` prints the discovery as JSON (scripts, Portal); otherwise run the selector and exec the choice.
/// The `--list` inventory: this node's (and, unless `local_only`, every tailnet MiOS node's) sessions,
/// nested sessions, launcher apps and the global menu, as pretty JSON.
fn inventory_json(c: &Config, local_only: bool) -> Result<String, String> {
    let nested = discover_nested(c);
    let nodes = if local_only {
        vec![local_node(c)]
    } else {
        discover(c)
    };
    let global = if local_only {
        MenuDiscovery::default()
    } else {
        menu_inventory(c)
    };
    let out = serde_json::json!({ "nodes": nodes, "nested": nested, "apps": c.apps,
        "uid": unsafe { libc::getuid() }, "global": global,
        "remote": if local_only { serde_json::Value::Null } else { remote_inventory(c, &nodes) } });
    serde_json::to_string_pretty(&out).map_err(|e| e.to_string())
}

/// `miosd sessions --publish`: the `--list` inventory, exactly as `--list` prints it, published for
/// the Portal home -- which runs as an unprivileged service user and can reach neither this caller's
/// tmux sockets nor its mesh SSH identity -- as `<dir>/sessions-<uid>.json`: written beside it as
/// 0644, synced, then renamed into place, so a reader never sees a partial inventory.
fn publish_inventory(dir: &Path, uid: u32, text: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let writable = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0);
    if !dir.is_dir() || !writable {
        return Err(format!(
            "{} is not a writable directory (tmpfiles creates it for the mios-ai group)",
            dir.display()
        ));
    }
    let target = dir.join(format!("sessions-{uid}.json"));
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let staged = dir.join(format!(".sessions-{uid}.{}.{nonce:x}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&staged)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()
        })
        .and_then(|()| std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o644)))
        .and_then(|()| std::fs::rename(&staged, &target));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&staged);
        return Err(format!("cannot publish {}: {error}", target.display()));
    }
    Ok(target)
}

pub fn run(
    root: &Path,
    list: bool,
    local_only: bool,
    publish: bool,
    selection_output: Option<&Path>,
) -> Result<(), String> {
    let c = config(root)?;
    if list {
        println!("{}", inventory_json(&c, local_only)?);
        return Ok(());
    }
    if publish {
        let v = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
        let dir = text(&v, "portal.status.snapshot_dir")
            .ok()
            .and_then(Value::as_str)
            .unwrap_or_default();
        if dir.is_empty() {
            return Err("[portal.status].snapshot_dir is not set".into());
        }
        let inventory = inventory_json(&c, false)?;
        let target = publish_inventory(Path::new(dir), unsafe { libc::getuid() }, &inventory)?;
        eprintln!(
            "[miosd] sessions --publish: published {} bytes to {}",
            inventory.len() + 1,
            target.display()
        );
        return Ok(());
    }
    if unsafe { libc::isatty(0) } != 1 || unsafe { libc::isatty(1) } != 1 {
        return Err("session selector needs an interactive terminal".into());
    }
    if let Some(path) = selection_output {
        use std::io::Write;
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let parent = path
            .parent()
            .ok_or("selector output has no private parent")?;
        let metadata = std::fs::symlink_metadata(parent).map_err(|error| error.to_string())?;
        if !metadata.is_dir()
            || metadata.uid() != unsafe { libc::getuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("selector output must belong to a private caller-owned directory".into());
        }
        let (choice, nodes) = pick(&c)?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|error| error.to_string())?;
        output
            .write_all(
                &serde_json::to_vec(&Selection { choice, nodes })
                    .map_err(|error| error.to_string())?,
            )
            .and_then(|_| output.sync_all())
            .map_err(|error| error.to_string())?;
        return Ok(());
    }
    let Selection { choice, nodes } = portal_selection(&c)?;
    let error = exec(choice, &nodes, &c);
    if error.is_empty() {
        Ok(())
    } else {
        Err(error)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn inventory_program_resolves_the_worker_reference_before_validating_it() {
        let doc = |worker: &str, program: &str| -> toml::Value {
            toml::from_str(&format!(
                "[terminal.sessions]\nprogram = {program:?}\n[terminal.remote_login]\nworker = {worker:?}\n"
            ))
            .unwrap()
        };
        let named = "${MIOS_TERMINAL_SESSIONS_PROGRAM}";
        assert_eq!(
            super::inventory_program(&doc(named, "/usr/bin/miosd")).unwrap(),
            "/usr/bin/miosd"
        );
        for (w, program) in [
            ("${MIOS_TERMINAL_SESSIONS_NOPE}", "/usr/bin/miosd"),
            (named, "miosd"),
            (named, "/usr/bin/miosd\n/bin/sh"),
            ("${MIOS_TERMINAL_SESSIONS_PROGRAM} --x", "/usr/bin/miosd"),
        ] {
            assert!(
                super::inventory_program(&doc(w, program)).is_err(),
                "{w} -> {program:?}"
            );
        }
    }

    #[test]
    fn publish_writes_the_inventory_atomically_as_0644_and_replaces_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let first = publish_inventory(dir.path(), 4242, "{\n  \"nodes\": []\n}").unwrap();
        assert_eq!(first, dir.path().join("sessions-4242.json"));
        assert_eq!(
            std::fs::read_to_string(&first).unwrap(),
            "{\n  \"nodes\": []\n}\n"
        );
        assert_eq!(
            std::fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            0o644
        );
        publish_inventory(dir.path(), 4242, "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "{}\n");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(
            names,
            ["sessions-4242.json"],
            "no staged file is left behind"
        );
    }

    #[test]
    fn publish_refuses_a_missing_or_non_directory_snapshot_dir() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        let error = publish_inventory(&missing, 1, "{}").unwrap_err();
        assert!(error.contains("is not a writable directory"), "{error}");
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(publish_inventory(&file, 1, "{}").is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn publish_refuses_a_directory_this_caller_cannot_write() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return; // root writes anywhere; the refusal is the unprivileged user's case
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let error = publish_inventory(dir.path(), 1, "{}").unwrap_err();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(error.contains("is not a writable directory"), "{error}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    fn selector_table(c: &Config) -> Vec<(Option<Choice>, Line<'static>, Style)> {
        let names: Vec<_> = (0..80).map(|index| format!("session-{index:03}")).collect();
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        menu_rows(MenuContext {
            c,
            nodes: &[local(&names)],
            querying: false,
            nested: &[],
            discovery: &MenuDiscovery::default(),
            view: &MenuView::All,
            query: "",
            selected: None,
            g: &ASCII,
            delivery: Delivery::Both,
            toggled: &Default::default(),
        })
    }

    #[test]
    fn windows_command_encodes_unicode_and_metacharacters_without_shell_interpolation() {
        assert_eq!(base64_bytes(b""), "");
        assert_eq!(base64_bytes(b"f"), "Zg==");
        assert_eq!(base64_bytes(b"fo"), "Zm8=");
        assert_eq!(base64_bytes(b"foo"), "Zm9v");
        assert_eq!(base64_bytes(b"foobar"), "Zm9vYmFy");
        assert_eq!(powershell_quote("a'b$()"), "'a''b$()'");
    }

    #[test]
    fn selector_uses_full_viewport_and_only_two_footer_rows_at_all_launch_sizes() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut c = cfg(3);
        c.console = true;
        let table = selector_table(&c);
        for (width, height) in [(20, 6), (34, 10), (80, 24), (200, 60)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut state = ListState::default();
            state.select(Some(3));
            let context = SelectorFrame {
                c: &c,
                table: &table,
                view: &MenuView::All,
                target: None,
                query: "",
                searching: false,
                status: "Select Apps or Systems; / searches the complete menu",
                g: &ASCII,
            };
            let mut hit = SelectorHitboxes::default();
            terminal
                .draw(|frame| hit = paint_selector(frame, context, &mut state))
                .unwrap();
            assert_eq!(hit.viewport, Rect::new(0, 0, width, height));
            assert_eq!(hit.footer, Rect::new(0, height - 2, width, 2));
            assert_eq!(hit.content.width, width - 2);
            assert!(hit.content.height >= 1);
            assert_eq!(hit.navigation[0].y, hit.navigation[2].y);
            assert_eq!(hit.navigation[0].height, 1);
            assert_eq!(terminal.backend().buffer()[(0, 0)].symbol(), "┌");
            assert_eq!(
                terminal.backend().buffer()[(width - 1, height - 3)].symbol(),
                "┘"
            );
            assert!(
                hit.row_at(0, height - 1, state.offset()).is_none(),
                "footer cannot select a hidden row"
            );
        }
    }

    #[test]
    fn selector_last_choice_survives_scroll_resize_and_current_cell_hit_testing() {
        use ratatui::{backend::TestBackend, Terminal};
        let c = cfg(3);
        let table = selector_table(&c);
        assert_eq!(navigate(&table, 0, KeyCode::Right, 1), 1);
        assert_eq!(navigate(&table, 1, KeyCode::Left, 1), 0);
        let first_content = navigate(&table, 0, KeyCode::Down, 1);
        assert!(first_content >= 3 && table[first_content].0.is_some());
        let wanted = Choice::Attach {
            node: 0,
            session: "session-079".into(),
        };
        let index = table
            .iter()
            .position(|row| row.0.as_ref() == Some(&wanted))
            .unwrap();
        let mut state = ListState::default();
        state.select(Some(index));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        for (width, height) in [(80, 24), (20, 6), (34, 10), (200, 60)] {
            terminal.backend_mut().resize(width, height);
            terminal.resize(Rect::new(0, 0, width, height)).unwrap();
            let context = SelectorFrame {
                c: &c,
                table: &table,
                view: &MenuView::All,
                target: None,
                query: "",
                searching: false,
                status: "",
                g: &ASCII,
            };
            let mut hit = SelectorHitboxes::default();
            terminal
                .draw(|frame| hit = paint_selector(frame, context, &mut state))
                .unwrap();
            assert_eq!(state.selected(), Some(index));
            let row = index - hit.content_start - state.offset();
            assert!(
                row < usize::from(hit.content.height),
                "selected last row must remain painted"
            );
            let clicked = hit
                .row_at(
                    hit.content.x + 2,
                    hit.content.y + row as u16,
                    state.offset(),
                )
                .unwrap();
            assert_eq!(
                table[clicked].0.as_ref(),
                Some(&wanted),
                "physical cells resolve the same choice after resize"
            );
            let line = (0..width)
                .map(|x| terminal.backend().buffer()[(x, hit.content.y + row as u16)].symbol())
                .collect::<String>();
            assert!(line.contains("session-079"), "{width}x{height}: {line}");
            for (tab, area) in hit.navigation.iter().enumerate() {
                assert_eq!(hit.row_at(area.x, area.y, state.offset()), Some(tab));
            }
            let end = navigate(
                &table,
                clicked,
                KeyCode::End,
                usize::from(hit.content.height),
            );
            assert!(table[end].0.is_some());
        }
    }

    #[test]
    fn selector_footer_keeps_search_tail_and_omits_long_target_identity() {
        let c = cfg(3);
        let table = selector_table(&c);
        let target = DesktopSystem {
            selector: "private-target".into(),
            label: "release-with-an-enormous-session-identifier".repeat(10),
            ready: false,
            remote: true,
            operator: false,
            error: "offline".into(),
        };
        let mut state = ListState::default();
        state.select(Some(3));
        for width in [20, 34, 80] {
            let context = SelectorFrame {
                c: &c,
                table: &table,
                view: &MenuView::All,
                target: Some(&target),
                query: "",
                searching: false,
                status: "Select Apps or Systems; / searches the complete menu",
                g: &ASCII,
            };
            let footer = selector_footer(context, &state, Rect::new(0, 0, width, 2));
            assert_eq!(footer.len(), 2);
            assert!(footer.iter().all(|line| line.width() <= usize::from(width)));
            assert!(!footer
                .iter()
                .any(|line| line.to_string().contains("release-")));
            assert!(footer[1].to_string().contains("Esc"));
            let query = format!("{}tail-final", "wide Ω界 ".repeat(12));
            let search = selector_footer(
                SelectorFrame {
                    query: &query,
                    searching: true,
                    ..context
                },
                &state,
                Rect::new(0, 0, width, 2),
            );
            assert!(search[0].to_string().ends_with("tail-final"));
            assert!(search.iter().all(|line| line.width() <= usize::from(width)));
        }
        assert!(Line::from(clip_cells("你好世界", 5, false)).width() <= 5);
    }

    #[test]
    fn selector_tiny_viewport_retains_a_selectable_list_without_footer_overlap() {
        use ratatui::{backend::TestBackend, Terminal};
        let c = cfg(3);
        let table = selector_table(&c);
        let mut terminal = Terminal::new(TestBackend::new(8, 3)).unwrap();
        let mut state = ListState::default();
        state.select(Some(0));
        let mut hit = SelectorHitboxes::default();
        terminal
            .draw(|frame| {
                hit = paint_selector(
                    frame,
                    SelectorFrame {
                        c: &c,
                        table: &table,
                        view: &MenuView::All,
                        target: None,
                        query: "",
                        searching: false,
                        status: "",
                        g: &ASCII,
                    },
                    &mut state,
                )
            })
            .unwrap();
        assert_eq!(hit.content_start, 0);
        assert_eq!(hit.footer.height, 0);
        assert!(hit.content.height >= 1);
        let row = hit
            .row_at(hit.content.x, hit.content.y, state.offset())
            .unwrap();
        assert_eq!(row, 0);
        assert!(table[row].0.is_some());
    }

    #[test]
    fn tui_client_requires_exact_pane_session_and_unique_attached_client() {
        assert_eq!(
            unique_pane_client("%7", "$2", "/dev/pts/8\t$2\t%7\n/dev/pts/9\t$3\t%8").unwrap(),
            "/dev/pts/8"
        );
        assert!(unique_pane_client("%7", "$2", "").is_err());
        assert!(unique_pane_client("%7", "$2", "/dev/pts/9\t$3\t%7").is_err());
        assert!(unique_pane_client("%7", "$2", "/dev/pts/8\t$2\t%8").is_err());
        assert!(unique_pane_client("%7", "$2", "/dev/pts/8\t$2\t%7\n/dev/pts/9\t$2\t%7").is_err());
        assert!(unique_pane_client("%7", "$2", "/dev/pts/8\t$2\t%7\n/dev/pts/9\t$2\t%8").is_err());
        assert!(unique_pane_client("%7", "$2", "untrusted\t$2\t%7").is_err());
        assert!(unique_pane_client("%7", "$2", "/dev/pts/8\t$2").is_err());
    }

    #[test]
    fn menu_inventory_gives_each_native_discovery_its_own_budget() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let program = temp.path().join("inventory");
        std::fs::write(&program, "#!/bin/sh\nsleep 1.1\ncase \"$2\" in\n--catalog) echo '{\"ok\":true,\"apps\":[]}' ;;\n--sessions) echo '{\"ok\":true,\"sessions\":[],\"registered_endpoints\":[],\"unavailable\":[]}' ;;\nesac\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut c = cfg(1);
        c.discovery_timeout_ms = 0; // private fixture uses only the shared two-second grace per child
        c.menu.inventory_program = program.to_string_lossy().into_owned();
        let result = menu_inventory(&c);
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }

    #[test]
    fn global_menu_first_screen_exposes_apps_and_systems_and_preserves_targets() {
        let mut c = cfg(3);
        c.apps = vec![app("registry-tui")];
        let system = DesktopSystem {
            selector: "exact-local-target".into(),
            label: "linux session".into(),
            ready: true,
            remote: false,
            operator: true,
            error: String::new(),
        };
        let discovery = MenuDiscovery {
            apps: vec![GlobalApp {
                id: "org.fixture.Any".into(),
                name: "Any fixture application".into(),
                kind: "flatpak".into(),
                available: true,
                reason: String::new(),
            }],
            systems: vec![system.clone()],
            errors: vec![],
        };
        let table = menu_rows(MenuContext {
            c: &c,
            nodes: &[local(&["mios"])],
            querying: false,
            nested: &[],
            discovery: &discovery,
            view: &MenuView::All,
            query: "",
            selected: Some(&system),
            g: &ASCII,
            delivery: Delivery::Both,
            toggled: &Default::default(),
        });
        // Systems lead (Blades, Nodes, hosted nodes); remote desktops, then the app catalogue.
        assert_eq!(table[0].0, Some(Choice::View(MenuView::Systems)));
        assert_eq!(table[1].0, Some(Choice::View(MenuView::Remote)));
        assert_eq!(table[2].0, Some(Choice::View(MenuView::Apps)));
        assert_eq!(table[3].0, Some(Choice::View(MenuView::All)));
        assert!(table.iter().any(|r| r.0
            == Some(Choice::GlobalLaunch {
                name: "org.fixture.Any".into(),
                session: "exact-local-target".into()
            })));
        assert!(table.iter().any(|r| r.0 == Some(Choice::New { node: 0 })));
        assert!(table.iter().any(|r| r.0
            == Some(Choice::App {
                id: "registry-tui".into()
            })));
        let blocked = menu_rows(MenuContext {
            c: &c,
            nodes: &[local(&[])],
            querying: false,
            nested: &[],
            discovery: &discovery,
            view: &MenuView::Apps,
            query: "",
            selected: None,
            g: &ASCII,
            delivery: Delivery::Both,
            toggled: &Default::default(),
        });
        assert!(
            !blocked
                .iter()
                .any(|r| matches!(r.0, Some(Choice::GlobalLaunch { .. }))),
            "a catalogue entry without a ready target must never dispatch"
        );
    }

    #[test]
    fn global_menu_search_and_registered_targets_are_explicit() {
        let c = cfg(3);
        let system = DesktopSystem {
            selector: "os_control.nodes.fixture".into(),
            label: "windows / fixture".into(),
            ready: true,
            remote: true,
            operator: false,
            error: String::new(),
        };
        let discovery = MenuDiscovery {
            apps: vec![GlobalApp {
                id: "org.fixture.Any".into(),
                name: "Any fixture application".into(),
                kind: "native".into(),
                available: true,
                reason: String::new(),
            }],
            systems: vec![system.clone()],
            errors: vec![],
        };
        let table = menu_rows(MenuContext {
            c: &c,
            nodes: &[local(&[])],
            querying: false,
            nested: &[],
            discovery: &discovery,
            view: &MenuView::Apps,
            query: "fixture application",
            selected: Some(&system),
            g: &ASCII,
            delivery: Delivery::Both,
            toggled: &Default::default(),
        });
        assert!(table.iter().any(|r| r.0
            == Some(Choice::GlobalLaunch {
                name: "Any fixture application".into(),
                session: system.selector.clone()
            })));
        let requested = menu_rows(MenuContext {
            c: &c,
            nodes: &[local(&[])],
            querying: false,
            nested: &[],
            discovery: &discovery,
            view: &MenuView::Apps,
            query: "Another requested application",
            selected: Some(&system),
            g: &ASCII,
            delivery: Delivery::Both,
            toggled: &Default::default(),
        });
        assert!(requested.iter().any(|r| r.0
            == Some(Choice::GlobalLaunch {
                name: "Another requested application".into(),
                session: system.selector.clone()
            })));
        let mut unavailable = system.clone();
        unavailable.ready = false;
        unavailable.error = "unavailable".into();
        let blocked = menu_rows(MenuContext {
            c: &c,
            nodes: &[local(&[])],
            querying: false,
            nested: &[],
            discovery: &discovery,
            view: &MenuView::Apps,
            query: "Any",
            selected: Some(&unavailable),
            g: &ASCII,
            delivery: Delivery::Both,
            toggled: &Default::default(),
        });
        assert!(!blocked
            .iter()
            .any(|r| matches!(r.0, Some(Choice::GlobalLaunch { .. }))));
        assert!(target_label(&serde_json::json!({"execution_target":{"id":"unproven"}})).is_none());
        assert_eq!(
            menu_text("Fixture\u{1b}[31m \u{03a9}", true),
            "Fixture[31m ?"
        );
    }

    #[test]
    fn peer_name_uses_unique_tailnet_name() {
        assert_eq!(
            super::peer_name("fedora-1.tail1234.ts.net.", "fedora"),
            "fedora-1"
        );
        assert_eq!(
            super::peer_name("fedora-2.tail1234.ts.net.", "fedora"),
            "fedora-2"
        );
    }

    #[test]
    fn peer_name_falls_back_to_hostname_without_dns_name() {
        assert_eq!(super::peer_name("", "fedora"), "fedora");
    }

    use super::*;

    #[test]
    fn real_tmux_session_records_survive_a_c_locale_query() {
        struct OwnedServer(std::path::PathBuf);
        impl Drop for OwnedServer {
            fn drop(&mut self) {
                let _ = tmux_query_command()
                    .arg("-S")
                    .arg(&self.0)
                    .arg("kill-server")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
        let root = tempfile::tempdir().unwrap();
        let server = OwnedServer(root.path().join("tmux"));
        let start = tmux_query_command()
            .arg("-S")
            .arg(&server.0)
            .args([
                "-f",
                "/dev/null",
                "new-session",
                "-d",
                "-s",
                "MiOS-\u{03c6}|chat",
                "sleep 30",
            ])
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        assert!(
            start.status.success(),
            "{}",
            String::from_utf8_lossy(&start.stderr)
        );
        let reply = tmux_query_command()
            .arg("-S")
            .arg(&server.0)
            .args(["list-sessions", "-F", FORMAT])
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .unwrap();
        assert!(reply.status.success());
        let rows = parse_sessions(std::str::from_utf8(&reply.stdout).unwrap());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "MiOS-\u{03c6}|chat");
        assert_eq!(rows[0].windows, 1);
        assert!(!rows[0].attached);
    }

    #[test]
    fn parses_tmux_session_lines_and_skips_malformed_ones() {
        let s = parse_sessions("mios\t3\t1\ntmux-os\t1\t0\nbroken\n");
        assert_eq!(s.len(), 2);
        assert!(s[0].attached && s[0].windows == 3);
        assert!(!s[1].attached && s[1].name == "tmux-os");
    }

    #[test]
    fn host_glob_matches_prefix_suffix_and_any() {
        assert!(glob("*", "fedora"));
        assert!(glob("mios-*", "MIOS-blade1"));
        assert!(!glob("mios-*", "fedora"));
        assert!(glob("fedora", "Fedora"));
    }

    fn cfg(ssh_timeout: i64) -> Config {
        Config {
            socket: "mios".into(),
            socket_root: "/tmp".into(),
            default_session: "mios".into(),
            node_os: vec!["linux".into()],
            node_glob: "*".into(),
            ssh_user: "u".into(),
            ssh_port: 22,
            ssh_timeout,
            query_timeout: 0,
            peers: Vec::new(),
            inventory_program: "/usr/bin/miosd".into(),
            tmux_binary: "/usr/libexec/mios/mios-tmux".into(),
            powershell: "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe".into(),
            windows_tmux: "tmux.exe".into(),
            windows_socket: "mios-windows".into(),
            remote_term: "xterm-256color".into(),
            palette: [Color::Reset; 5],
            hidden: vec!["mios-float-".into(), "mios-workspace-".into()],
            apps: vec![],
            console: false,
            console_term: "linux".into(),
            root: PathBuf::from("/"),
            discovery_timeout_ms: 15000,
            known_hosts_file: None,
            host_ca_enabled: false,
            node_port: 8650,
            require_node_probe: true,
            remote: None,
            remote_error: None,
            virtualization: String::new(),
            availability: None,
            windows_judge: None,
            windows_accounts: Vec::new(),
            from_tailnet: false,
            windows_host_probe: String::new(),
            tailnet: Ok(tailnet::Settings::default()),
            mesh_identity: None,
            // Unset here; remote_cfg() takes them from the vendor SSOT.
            host_tags: Vec::new(),
            guest_suffix: String::new(),
            guest_ssh_port: None,
            hosted_on: Default::default(),
            menu: MenuConfig {
                title: "MiOS systems and apps".into(),
                apps_title: "Global apps".into(),
                systems_title: "Systems and sessions".into(),
                tabs: Some(vec![
                    "Systems".into(),
                    "Remote desktop".into(),
                    "Apps".into(),
                    "All".into(),
                ]),
                inventory_program: "mios-gen".into(),
                launch_program: "/usr/libexec/mios/mios-launch".into(),
                probe_program: "/usr/libexec/mios/mios-computer-use".into(),
            },
        }
    }

    #[test]
    fn peer_endpoint_identity_does_not_replace_global_transport_defaults() {
        let mut config = cfg(3);
        config.peers = vec![
            PeerConfig {
                node: "mesh-node".into(),
                label: Some("Linux endpoint".into()),
                ssh_user: Some("operator".into()),
                ssh_port: Some(2222),
                identity_file: Some("/home/operator/.ssh/id_ed25519".into()),
                known_hosts_file: Some("/home/operator/.ssh/known_hosts".into()),
                ..PeerConfig::default()
            },
            PeerConfig {
                node: "mesh-node".into(),
                label: Some("Windows endpoint".into()),
                ssh_user: Some("desktop-user".into()),
                ssh_port: Some(3333),
                ..PeerConfig::default()
            },
        ];
        let linux = ssh_args(&config, "100.64.0.2", "Linux endpoint");
        assert!(linux
            .windows(2)
            .any(|a| a == ["-i", "/home/operator/.ssh/id_ed25519"]));
        assert!(linux.iter().any(|a| a == "StrictHostKeyChecking=yes"));
        assert!(linux
            .iter()
            .any(|a| a == "UserKnownHostsFile=/home/operator/.ssh/known_hosts"));
        let windows = ssh_args(&config, "100.64.0.2", "Windows endpoint");
        let ordinary = ssh_args(&config, "100.64.0.3", "another-node");
        let value = |args: &[String], key: &str| {
            args.windows(2).find(|pair| pair[0] == key).unwrap()[1].clone()
        };
        assert_eq!(value(&linux, "-l"), "operator");
        assert_eq!(value(&linux, "-p"), "2222");
        assert_eq!(value(&windows, "-l"), "desktop-user");
        assert_eq!(value(&windows, "-p"), "3333");
        assert_eq!(value(&ordinary, "-l"), "u");
        assert_eq!(value(&ordinary, "-p"), "22");
        assert_eq!(config.ssh_user, "u");
        assert_eq!(config.ssh_port, 22);
    }

    #[test]
    fn existing_desktop_choice_retains_exact_socket_and_session_identity() {
        let session = Session {
            name: "MiOS Desktop · login 7".into(),
            windows: 2,
            attached: true,
            socket: Some("/run/user/1000/owned/tmux.sock".into()),
            target: Some("$42".into()),
            unavailable: None,
        };
        assert_eq!(
            session_choice(3, &session),
            Choice::AttachSocket {
                node: 3,
                socket: "/run/user/1000/owned/tmux.sock".into(),
                session: "$42".into()
            }
        );
        let legacy: Session =
            serde_json::from_str(r#"{"name":"work","windows":2,"attached":false}"#).unwrap();
        assert_eq!(
            session_choice(1, &legacy),
            Choice::Attach {
                node: 1,
                session: "work".into()
            }
        );
        assert!(legacy.socket.is_none());
    }

    #[test]
    fn bounded_run_returns_output_of_a_fast_child() {
        let out = run_bounded(
            Command::new("sh").args(["-c", "echo hi; echo err >&2"]),
            Instant::now() + Duration::from_secs(5),
        )
        .expect("fast child completes");
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hi\n");
        assert_eq!(out.stderr, b"err\n");
    }

    #[test]
    fn bounded_run_kills_a_hung_peer_at_the_deadline() {
        // A peer that never answers (sh holding a grandchild sleep) is killed, group and all.
        let start = Instant::now();
        let r = run_bounded(
            Command::new("sh").args(["-c", "sleep 30; echo late"]),
            start + Duration::from_millis(300),
        );
        assert_eq!(r.unwrap_err(), "timed out");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "deadline not honoured: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn ssh_queries_carry_connect_and_keepalive_bounds() {
        let a = ssh_args(&cfg(3), "peer.ts.net", "peer").join(" ");
        assert!(a.contains("BatchMode=yes") && a.contains("ConnectTimeout=3"));
        assert!(a.contains("ServerAliveInterval=1") && a.contains("ServerAliveCountMax=2"));
        // Overall sweep deadline derives from the SSOT connect timeout and is clamped.
        assert_eq!(peer_deadline(&cfg(3)), Duration::from_secs(5));
        assert_eq!(peer_deadline(&cfg(0)), Duration::from_secs(3));
        assert_eq!(peer_deadline(&cfg(100_000)), Duration::from_secs(62));
        // query_timeout_s widens the sweep for slow peers; it never shrinks it below the floor.
        let mut slow = cfg(3);
        slow.query_timeout = 12;
        assert_eq!(peer_deadline(&slow), Duration::from_secs(12));
        slow.query_timeout = 1;
        assert_eq!(peer_deadline(&slow), Duration::from_secs(5));
    }

    /// Runs `inventory_command` in a real sh with fake programs: the first that prints a JSON
    /// object answers; a stale one that refuses the SSOT, or prints no JSON, falls through.
    fn run_inventory(programs: &[(&str, &str)]) -> (Option<i32>, String, String) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for (i, (name, body)) in programs.iter().enumerate() {
            let path = dir.path().join(format!("{i}-{name}"));
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            paths.push(path.display().to_string());
        }
        paths.insert(
            1.min(paths.len()),
            dir.path().join("missing").display().to_string(),
        );
        let out = Command::new("sh")
            .args(["-c", &inventory_command(&paths)])
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    #[test]
    fn inventory_falls_through_a_stale_helper_to_the_installed_worker() {
        let stale =
            "echo '[miosd] sessions: invalid terminal.sessions.menu: invalid length 4' >&2; exit 1";
        let good = r#"echo '{"nodes":[]}'"#;
        let (code, out, _) = run_inventory(&[("stale", stale), ("miosd", good)]);
        assert_eq!(code, Some(0));
        assert_eq!(out.trim(), r#"{"nodes":[]}"#);
        // Non-JSON on success is not an inventory either.
        let (code, out, _) = run_inventory(&[("chatty", "echo hello"), ("miosd", good)]);
        assert_eq!((code, out.trim()), (Some(0), r#"{"nodes":[]}"#));
        // Control: when every program fails, the last failure's status and stderr survive
        // (so an old miosd's "unexpected argument '--local'" still selects the legacy listing).
        let old = "echo \"error: unexpected argument '--local' found\" >&2; exit 2";
        let (code, out, err) = run_inventory(&[("stale", stale), ("old", old)]);
        assert_eq!(code, Some(2));
        assert!(out.is_empty());
        assert!(err.contains("unexpected argument '--local'"));
        let (code, _, err) = run_inventory(&[("chatty", "echo hello")]);
        assert_eq!(code, Some(3));
        assert!(err.contains("no session inventory"));
    }

    #[test]
    fn a_selector_inside_tmux_takes_the_attached_clients_terminal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("tmux");
        std::fs::write(&fake, "#!/bin/sh\necho linux\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let fake = fake.display().to_string();
        // Inside a pane on the Linux console: the client's terminal, not tmux's own TERM.
        assert_eq!(
            effective_term_from("tmux-256color".into(), true, &fake),
            "linux"
        );
        // Controls: outside tmux TERM stands; a tmux that cannot answer keeps TERM.
        assert_eq!(
            effective_term_from("xterm-256color".into(), false, &fake),
            "xterm-256color"
        );
        let gone = dir.path().join("missing").display().to_string();
        assert_eq!(
            effective_term_from("tmux-256color".into(), true, &gone),
            "tmux-256color"
        );
        assert_eq!(console_term(vendor_doc()), "linux");
    }

    #[test]
    fn a_host_whose_sessions_could_not_be_listed_offers_a_sign_in() {
        let c = cfg(3);
        let refused = Node {
            name: "x570".into(),
            address: "100.1.2.3".into(),
            online: true,
            error: Some("Permission denied (publickey)".into()),
            ..Node::default()
        };
        let rows = node_rows(&refused, 4, None);
        assert!(rows
            .iter()
            .any(|(choice, _, _)| *choice == Some(Choice::SignIn { node: 4 })));
        let args = sign_in_ssh_args(&c, &refused);
        assert!(args.iter().any(|a| a == "BatchMode=no"));
        assert!(!args.iter().any(|a| a == "BatchMode=yes"));
        // Controls: a listed host, an offline one and this node get no sign-in row.
        for node in [
            Node {
                error: None,
                ..refused.clone()
            },
            Node {
                online: false,
                ..refused.clone()
            },
            Node {
                local: true,
                ..refused.clone()
            },
        ] {
            assert!(!node_rows(&node, 4, None)
                .iter()
                .any(|(choice, _, _)| matches!(choice, Some(Choice::SignIn { .. }))));
        }
    }

    #[test]
    fn inventory_programs_put_the_route_helper_first_then_the_worker_once() {
        let mut c = cfg(3);
        let node = Node {
            name: "x570-dev".into(),
            address: "100.1.2.3".into(),
            ..Node::default()
        };
        assert_eq!(
            inventory_programs(&c, &node),
            vec!["/usr/bin/miosd".to_owned()]
        );
        c.peers.push(PeerConfig {
            node: "x570-dev".into(),
            inventory_program: Some("/usr/libexec/mios/mios-session-inventory".into()),
            ..PeerConfig::default()
        });
        assert_eq!(
            inventory_programs(&c, &node),
            vec![
                "/usr/libexec/mios/mios-session-inventory".to_owned(),
                "/usr/bin/miosd".to_owned()
            ]
        );
        c.peers[0].inventory_program = Some("/usr/bin/miosd".into());
        assert_eq!(
            inventory_programs(&c, &node),
            vec!["/usr/bin/miosd".to_owned()]
        );
    }

    fn through_sh(word: &str) -> String {
        let out = Command::new("sh")
            .args(["-c", &format!("printf %s {word}")])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    #[test]
    fn shell_quote_keeps_ordinary_session_names_literal() {
        assert_eq!(shell_quote("tmux-os-2"), "'tmux-os-2'");
        assert_eq!(through_sh(&shell_quote("my session")), "my session");
    }

    #[test]
    fn shell_quote_neutralises_hostile_remote_session_names() {
        let canary =
            std::env::temp_dir().join(format!("mios-sessions-canary-{}", std::process::id()));
        let hostile = format!("x'; touch {}; echo '$(id)`id`", canary.display());
        assert_eq!(through_sh(&shell_quote(&hostile)), hostile);
        assert!(!canary.exists(), "quoted session name executed a command");
        // The old interpolation would have run it (proves the control is meaningful).
        let _ = through_sh(&format!("'{hostile}'"));
        assert!(canary.exists());
        let _ = std::fs::remove_file(&canary);
    }

    #[test]
    fn term_guard_arms_restore_handlers_and_reinstates_previous_dispositions() {
        let disp = |sig| unsafe {
            let mut cur: libc::sigaction = std::mem::zeroed();
            libc::sigaction(sig, std::ptr::null(), &mut cur);
            cur.sa_sigaction
        };
        let before = disp(libc::SIGHUP);
        let guard = TermGuard::arm();
        assert_eq!(disp(libc::SIGHUP), restore_on_signal as *const () as usize);
        assert_eq!(disp(libc::SIGTERM), restore_on_signal as *const () as usize);
        drop(guard);
        assert_eq!(disp(libc::SIGHUP), before);
    }

    #[test]
    fn rows_show_a_querying_marker_while_peers_are_pending() {
        let local = Node {
            name: "here".into(),
            address: String::new(),
            local: true,
            online: true,
            error: None,
            sessions: vec![],
            ..Default::default()
        };
        assert!(
            rows(std::slice::from_ref(&local), true, &[], &[], None, &UNICODE)
                .iter()
                .any(|r| r.1.to_string().contains("querying"))
        );
        assert!(!rows(&[local], false, &[], &[], None, &UNICODE)
            .iter()
            .any(|r| r.1.to_string().contains("querying")));
    }

    #[test]
    fn rows_offer_new_session_only_on_reachable_nodes_and_always_a_shell() {
        let node = |online: bool, error: Option<String>| Node {
            name: "n".into(),
            address: "n.ts".into(),
            local: false,
            online,
            error,
            sessions: vec![],
            ..Default::default()
        };
        let table = rows(
            &[
                node(true, None),
                node(false, None),
                node(true, Some("denied".into())),
            ],
            false,
            &[],
            &[],
            None,
            &UNICODE,
        );
        let news = table
            .iter()
            .filter(|r| matches!(r.0, Some(Choice::New { .. })))
            .count();
        assert_eq!(news, 1);
        assert!(matches!(table.last().unwrap().0, Some(Choice::Shell)));
    }

    fn app(id: &str) -> App {
        App {
            id: id.into(),
            label: id.into(),
            section: "system".into(),
            mode: "window".into(),
        }
    }

    fn local(sessions: &[&str]) -> Node {
        Node {
            name: "here".into(),
            address: String::new(),
            local: true,
            online: true,
            error: None,
            sessions: sessions
                .iter()
                .map(|n| Session {
                    name: (*n).into(),
                    windows: 1,
                    attached: false,
                    socket: None,
                    target: None,
                    unavailable: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn peer(name: &str) -> Node {
        Node {
            name: name.into(),
            address: format!("{name}.ts"),
            local: false,
            online: true,
            error: None,
            sessions: vec![],
            ..Default::default()
        }
    }

    #[test]
    fn app_rows_follow_this_node_and_never_move_when_peers_arrive() {
        let apps = [app("btop"), app("top")];
        let before = rows(
            &[local(&["mios"])],
            true,
            &apps,
            &[],
            Some("mios"),
            &UNICODE,
        );
        let after = rows(
            &[local(&["mios"]), peer("a"), peer("b")],
            false,
            &apps,
            &[],
            Some("mios"),
            &UNICODE,
        );
        let pos = |t: &[(Option<Choice>, Line<'static>, Style)], id: &str| {
            t.iter()
                .position(|r| r.0 == Some(Choice::App { id: id.into() }))
                .unwrap()
        };
        assert_eq!(pos(&before, "btop"), pos(&after, "btop"));
        assert!(
            pos(&after, "top")
                < after
                    .iter()
                    .position(|r| matches!(r.0, Some(Choice::New { node: 1 })))
                    .unwrap()
        );
        assert!(matches!(after.last().unwrap().0, Some(Choice::Shell)));
    }

    #[test]
    fn selection_identity_survives_a_row_shift() {
        let apps = [app("btop")];
        let before = rows(&[local(&[])], true, &apps, &[], None, &UNICODE);
        let shell = Choice::Shell;
        let after = rows(
            &[local(&[]), peer("a"), peer("b")],
            false,
            &apps,
            &[],
            None,
            &UNICODE,
        );
        let i = select_index(&after, Some(&shell), "mios").unwrap();
        assert_eq!(after[i].0, Some(Choice::Shell));
        assert_ne!(
            select_index(&before, Some(&shell), "mios"),
            Some(i),
            "the row index did shift"
        );
    }

    #[test]
    fn hidden_sessions_are_filtered_and_ai_application_precedes_existing_sessions() {
        let c = cfg(3);
        let visible = visible_sessions(
            &c,
            parse_sessions(
                "mios\t2\t1\nmios-float-3\t1\t0\nmios-workspace-4\t1\t0\ntmux-os\t1\t0\n",
            ),
        );
        assert_eq!(
            visible.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["mios", "tmux-os"]
        );
        let without = rows(
            &[local(&["tmux-os"])],
            false,
            &[],
            &[],
            Some("mios"),
            &UNICODE,
        );
        assert!(without.iter().any(|r| r.0 == Some(Choice::Workspace)));
        let with = rows(&[local(&["mios"])], false, &[], &[], Some("mios"), &UNICODE);
        assert_eq!(with[1].0, Some(Choice::Workspace));
        assert_eq!(with[1].1.to_string().trim(), "MiOS AI Workspace");
        assert_eq!(
            with[2].0,
            Some(Choice::Attach {
                node: 0,
                session: "mios".into()
            })
        );
        assert!(with.iter().any(|r| r.0 == Some(Choice::New { node: 0 })));
    }

    #[test]
    fn controller_vocabulary_navigates_rows_and_sections() {
        let apps = [app("btop"), app("top"), app("vim")];
        let t = rows(
            &[local(&["mios", "tmux-os"])],
            false,
            &apps,
            &[],
            Some("mios"),
            &UNICODE,
        );
        let at = |c: Choice| t.iter().position(|r| r.0.as_ref() == Some(&c)).unwrap();
        let mios = at(Choice::Attach {
            node: 0,
            session: "mios".into(),
        });
        assert_eq!(
            navigate(&t, mios, KeyCode::Down, 5),
            at(Choice::Attach {
                node: 0,
                session: "tmux-os".into()
            })
        );
        let workspace = at(Choice::Workspace);
        assert_eq!(navigate(&t, mios, KeyCode::Up, 5), workspace);
        assert_eq!(navigate(&t, workspace, KeyCode::Up, 5), workspace);
        assert_eq!(navigate(&t, mios, KeyCode::End, 5), at(Choice::Shell));
        assert_eq!(navigate(&t, at(Choice::Shell), KeyCode::Home, 5), workspace);
        assert_eq!(
            navigate(&t, mios, KeyCode::Char('e'), 5),
            at(Choice::App { id: "btop".into() })
        );
        assert_eq!(
            navigate(&t, mios, KeyCode::BackTab, 5),
            at(Choice::App { id: "btop".into() }),
            "Shift-Tab jumps to the next section"
        );
        assert_eq!(
            navigate(
                &t,
                at(Choice::App { id: "btop".into() }),
                KeyCode::BackTab,
                5
            ),
            at(Choice::Shell)
        );
        assert_eq!(
            navigate(&t, at(Choice::Shell), KeyCode::BackTab, 5),
            workspace,
            "wraps to the first section"
        );
        assert_eq!(
            navigate(&t, mios, KeyCode::Tab, 5),
            mios,
            "Tab is handled by pick() as new session"
        );
        assert_eq!(
            navigate(&t, mios, KeyCode::PageDown, 2),
            at(Choice::New { node: 0 })
        );
        assert_eq!(
            navigate(&t, at(Choice::Shell), KeyCode::PageUp, 100),
            workspace
        );
        for r in &t {
            assert!(r.0.is_some() || r.1.to_string().contains("this node"));
        }
    }

    #[test]
    fn console_rows_and_help_are_ascii() {
        let t = rows(
            &[local(&["mios"]), peer("a")],
            true,
            &[app("btop")],
            &[],
            Some("mios"),
            &ASCII,
        );
        for r in &t {
            assert!(r.1.to_string().is_ascii(), "{}", r.1);
        }
        assert!(ASCII.help.is_ascii() && ASCII.pick.is_ascii());
        assert!(!UNICODE.help.is_ascii());
    }

    #[test]
    fn discover_nested_parses_attributes_and_filters_dead_pids() {
        let dir = std::env::temp_dir().join(format!("mios-nested-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let my_pid = std::process::id();
        let live_json = serde_json::json!({
            "seat": "seat-1",
            "user": "mios",
            "target": "pip",
            "tmux_socket": "mios-nested-seat-1",
            "launcher_pid": my_pid,
        });
        std::fs::write(
            dir.join("seat-1.json"),
            serde_json::to_string(&live_json).unwrap(),
        )
        .unwrap();
        let dead_json = serde_json::json!({
            "seat": "seat-dead",
            "user": "mios",
            "target": "output",
            "tmux_socket": "mios-nested-seat-dead",
            "launcher_pid": 99999999,
        });
        std::fs::write(
            dir.join("seat-dead.json"),
            serde_json::to_string(&dead_json).unwrap(),
        )
        .unwrap();

        std::env::set_var("MIOS_NESTED_SESSIONS_DIR", dir.to_str().unwrap());
        let c = cfg(3);
        let nested = discover_nested(&c);
        let _ = std::fs::remove_dir_all(&dir);
        std::env::remove_var("MIOS_NESTED_SESSIONS_DIR");

        assert_eq!(nested.len(), 1, "only live launcher pid is discovered");
        assert_eq!(nested[0].seat, "seat-1");
        assert_eq!(nested[0].user, "mios");
        assert_eq!(nested[0].target, "pip");
        assert_eq!(nested[0].tmux_socket, "mios-nested-seat-1");
    }

    #[test]
    fn rows_shows_nested_sessions_section_with_attach_and_new() {
        let nested = [NestedSession {
            seat: "p1".into(),
            user: "mios".into(),
            target: "pip".into(),
            tmux_socket: "mios-nested-p1".into(),
            tmux_root: None,
            sessions: vec![Session {
                name: "main".into(),
                windows: 1,
                attached: true,
                socket: None,
                target: None,
                unavailable: None,
            }],
        }];
        let t = rows(
            &[local(&["mios"])],
            false,
            &[],
            &nested,
            Some("mios"),
            &UNICODE,
        );
        assert!(
            t.iter()
                .any(|r| r.1.to_string().contains("Nested sessions")),
            "Nested sessions header present"
        );
        assert!(
            t.iter().any(|r| r.1.to_string().contains("seat p1")),
            "seat p1 metadata present"
        );
        assert!(t.iter().any(|r| matches!(&r.0, Some(Choice::AttachNested { socket, session, .. }) if socket == "mios-nested-p1" && session == "main")));
        assert!(t.iter().any(
            |r| matches!(&r.0, Some(Choice::NewNested { socket, .. }) if socket == "mios-nested-p1")
        ));
    }

    #[test]
    fn ssh_args_includes_global_known_hosts_file_and_optional_host_key_alias_preserving_strict_yes()
    {
        let mut c = cfg(3);
        c.known_hosts_file = Some("/etc/ssh/ssh_known_hosts".into());
        c.host_ca_enabled = false;
        c.peers = vec![PeerConfig {
            node: "mios-ps5".into(),
            host_key_alias: Some("mios-ps5-alias".into()),
            ..PeerConfig::default()
        }];

        let configured = ssh_args(&c, "100.64.0.114", "mios-ps5");
        assert!(configured
            .iter()
            .any(|a| a == "GlobalKnownHostsFile=/etc/ssh/ssh_known_hosts"));
        assert!(configured
            .iter()
            .any(|a| a == "HostKeyAlias=mios-ps5-alias"));
        assert!(configured.iter().any(|a| a == "StrictHostKeyChecking=yes"));
        assert!(!configured
            .iter()
            .any(|a| a.contains("StrictHostKeyChecking=no")));

        // Unconfigured peer without host_ca_enabled gets no HostKeyAlias.
        let raw_peer = ssh_args(&c, "100.64.0.115", "other-node");
        assert!(raw_peer
            .iter()
            .any(|a| a == "GlobalKnownHostsFile=/etc/ssh/ssh_known_hosts"));
        assert!(!raw_peer.iter().any(|a| a.starts_with("HostKeyAlias=")));
        assert!(raw_peer.iter().any(|a| a == "StrictHostKeyChecking=yes"));

        // Unconfigured peer with host_ca_enabled gets HostKeyAlias=<name>.
        c.host_ca_enabled = true;
        let ca_peer = ssh_args(&c, "100.64.0.115", "other-node");
        assert!(ca_peer.iter().any(|a| a == "HostKeyAlias=other-node"));
        assert!(ca_peer.iter().any(|a| a == "StrictHostKeyChecking=yes"));
    }

    #[test]
    fn parse_tailscale_peers_drops_offline_unconfigured_peers_and_keeps_configured_offline_peers() {
        let mut c = cfg(3);
        c.peers = vec![PeerConfig {
            node: "mios-1".into(),
            label: Some("mios-1 Â· Windows".into()),
            ..PeerConfig::default()
        }];
        let status = serde_json::json!({
            "Peer": {
                "p1": {
                    "DNSName": "offline-peer.example.ts.net.",
                    "HostName": "offline-peer",
                    "OS": "linux",
                    "Online": false,
                    "Tags": ["tag:mios"],
                    "TailscaleIPs": ["100.64.0.10"]
                },
                "p2": {
                    "DNSName": "mios-full.example.ts.net.",
                    "HostName": "mios-full",
                    "OS": "linux",
                    "Online": false,
                    "Tags": ["tag:mios-full"],
                    "TailscaleIPs": ["100.64.0.11"]
                },
                "p3": {
                    "DNSName": "mios-ps5.example.ts.net.",
                    "HostName": "mios-ps5",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.114"]
                },
                "p4": {
                    "DNSName": "kvm-0000.example.ts.net.",
                    "HostName": "kvm-0000",
                    "OS": "linux",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.117"]
                },
                "p5": {
                    "DNSName": "mios-1.example.ts.net.",
                    "HostName": "mios-1",
                    "OS": "windows",
                    "Online": false,
                    "TailscaleIPs": ["100.64.0.129"]
                }
            }
        });
        let candidates = collect_tailscale_candidates(&c, status.to_string().as_bytes());
        let names: Vec<(&str, bool, bool)> = candidates
            .iter()
            .map(|(n, conf)| (n.name.as_str(), n.online, *conf))
            .collect();
        assert!(!names.iter().any(|(n, _, _)| n.contains("offline-peer")));
        assert!(!names.iter().any(|(n, _, _)| *n == "mios-full"));
        assert!(names.contains(&("mios-ps5", true, false)));
        assert!(names.contains(&("kvm-0000", true, false)));
        assert!(names.contains(&("mios-1 Â· Windows", false, true)));
    }

    #[test]
    fn mios_node_udp_probe_accepts_valid_state_ack_and_rejects_timeout_or_garbage() {
        use std::net::UdpSocket;

        // 1. Valid StateAck responder
        let good_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let good_port = good_sock.local_addr().unwrap().port();
        let good_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, src) = good_sock.recv_from(&mut buf).unwrap();
            assert!(n >= MIOS_NODE_HEADER_SIZE);
            assert_eq!(u16::from_be_bytes([buf[0], buf[1]]), MIOS_NODE_MAGIC);
            assert_eq!(buf[2], MIOS_NODE_VERSION);
            assert_eq!(buf[3], MIOS_NODE_STATE_SYNC);
            let payload = br#"{"node_id":101,"applied_count":0}"#;
            let mut reply = vec![0u8; MIOS_NODE_HEADER_SIZE + payload.len()];
            reply[0..2].copy_from_slice(&MIOS_NODE_MAGIC.to_be_bytes());
            reply[2] = MIOS_NODE_VERSION;
            reply[3] = MIOS_NODE_STATE_ACK;
            reply[4..8].copy_from_slice(&101u32.to_be_bytes());
            reply[8..12].copy_from_slice(&(payload.len() as u32).to_be_bytes());
            reply[12..16].copy_from_slice(&crc32_ieee(payload).to_be_bytes());
            reply[MIOS_NODE_HEADER_SIZE..].copy_from_slice(payload);
            good_sock.send_to(&reply, src).unwrap();
        });
        assert!(probe_mios_node_udp(
            "127.0.0.1",
            good_port,
            Instant::now() + Duration::from_secs(2)
        ));
        good_thread.join().unwrap();

        // 2. Garbage responder
        let bad_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bad_port = bad_sock.local_addr().unwrap().port();
        let bad_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (_n, src) = bad_sock.recv_from(&mut buf).unwrap();
            bad_sock.send_to(b"not-mios-node", src).unwrap();
        });
        assert!(!probe_mios_node_udp(
            "127.0.0.1",
            bad_port,
            Instant::now() + Duration::from_secs(1)
        ));
        bad_thread.join().unwrap();

        // 3. Silent socket timeout
        let silent_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let silent_port = silent_sock.local_addr().unwrap().port();
        assert!(!probe_mios_node_udp(
            "127.0.0.1",
            silent_port,
            Instant::now() + Duration::from_millis(120)
        ));
    }

    #[test]
    fn filter_discovered_non_mios_peers_keeps_configured_errors_and_lists_silent_devices_ssh_only()
    {
        let c = cfg(3);
        let candidates = vec![
            (
                Node {
                    name: "kvm-0000".into(),
                    address: "100.64.0.117".into(),
                    local: false,
                    online: true,
                    error: None,
                    sessions: Vec::new(),
                    ..Default::default()
                },
                false,
            ),
            (
                Node {
                    name: "mios-ps5".into(),
                    address: "100.64.0.114".into(),
                    local: false,
                    online: true,
                    error: None,
                    sessions: Vec::new(),
                    ..Default::default()
                },
                false,
            ),
            (
                Node {
                    name: "mios-1 Â· Windows".into(),
                    address: "100.64.0.129".into(),
                    local: false,
                    online: true,
                    error: None,
                    sessions: Vec::new(),
                    ..Default::default()
                },
                true,
            ),
        ];
        let result = query_candidate_nodes(
            &c,
            candidates,
            Instant::now() + Duration::from_secs(2),
            |addr, _port, _deadline| addr == "100.64.0.114",
            |_c, node, _deadline| {
                if node.name == "mios-ps5" {
                    Ok(vec![Session {
                        name: "tmux-os".into(),
                        windows: 1,
                        attached: false,
                        socket: None,
                        target: None,
                        unavailable: None,
                    }])
                } else {
                    Err("Host key verification failed.".into())
                }
            },
        );
        // A device whose MiOS node service is silent is listed SSH-only, never asked for an
        // inventory (its query would have failed) and never dropped.
        let kvm = result.iter().find(|n| n.name == "kvm-0000").unwrap();
        assert!(kvm.ssh_only.as_deref().unwrap().contains("SSH shell only"));
        assert!(kvm.error.is_none() && kvm.sessions.is_empty());
        let ps5 = result.iter().find(|n| n.name == "mios-ps5").unwrap();
        assert_eq!(ps5.sessions.len(), 1);
        let win = result
            .iter()
            .find(|n| n.name == "mios-1 Â· Windows")
            .unwrap();
        assert_eq!(win.error.as_deref(), Some("Host key verification failed."));
    }

    /// The vendor SSOT, parsed once for every test that reads it: these tests run beside
    /// timing-bounded ones, and a parse of the whole SSOT is not free.
    fn vendor_doc() -> &'static Value {
        static DOC: OnceLock<Value> = OnceLock::new();
        DOC.get_or_init(|| {
            include_str!("../../../../usr/share/mios/mios.toml")
                .parse()
                .unwrap()
        })
    }

    /// The selector with the vendor [remote.sessions] catalogue, as shipped.
    fn remote_cfg() -> Config {
        let mut c = cfg(3);
        c.remote = Catalogue::from_doc(vendor_doc()).unwrap();
        assert!(c.remote.is_some(), "the vendor catalogue is enabled");
        let doc = vendor_doc();
        c.host_tags = doc["tailscale"]["services"]["host_tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tag| tag.as_str().unwrap().to_owned())
            .collect();
        c.guest_suffix = doc["guacamole"]["guest_suffix"].as_str().unwrap().into();
        c.guest_ssh_port = u16::try_from(doc_port("ssh_wsl")).ok();
        c.node_port = u16::try_from(doc_port("node")).unwrap();
        c
    }

    /// A [ports] value of the vendor SSOT.
    fn doc_port(key: &str) -> i64 {
        vendor_doc()["ports"][key].as_integer().unwrap()
    }

    fn with_host(mut node: Node, roles: &[&str], dns_name: &str) -> Node {
        node.roles = roles.iter().map(|r| (*r).to_owned()).collect();
        node.dns_name = dns_name.into();
        node
    }

    #[test]
    fn remote_rows_offer_role_gated_targets_and_keep_unavailable_reasons() {
        let c = remote_cfg();
        let mut windows = with_host(peer("mios-1"), &["windows"], "mios-1.tailnet.ts.net");
        windows.host_name = "MIOS-1".into();
        let nodes = [
            with_host(local(&[]), &["dev"], "mios-dev.tailnet.ts.net"),
            with_host(peer("mios-b550"), &["blade"], "mios-b550.tailnet.ts.net"),
            windows,
            with_host(peer("kvm-1"), &["node"], ""),
        ];
        let rows = remote_rows(&c, &nodes, Delivery::Both, &ASCII);
        let remote = |node: usize| -> Vec<(String, Option<Kind>)> {
            rows.iter()
                .filter_map(|row| match &row.0 {
                    Some(Choice::Remote {
                        node: n,
                        entry,
                        transport,
                    }) if *n == node => Some((entry.clone(), *transport)),
                    _ => None,
                })
                .collect()
        };
        // The Blade owns the hardware: its desktop streams; MiOS-DEV's never does.
        assert!(remote(1).contains(&("mios".into(), Some(Kind::Sunshine))));
        assert!(remote(1).contains(&("mios".into(), Some(Kind::Rdp))));
        // MiOS-DEV (reporting no probe here, so judged as the WSL guest its role is) cannot run
        // Hyprland: its MiOS rows stay, unavailable, naming what is missing and how it is served.
        assert!(!remote(0).iter().any(|(entry, _)| entry == "mios"));
        let mios_dev: Vec<&String> = rows
            .iter()
            .filter_map(|row| match &row.0 {
                Some(Choice::Notice(reason)) if row.1.to_string().contains("MiOS desktop") => {
                    Some(reason)
                }
                _ => None,
            })
            .collect();
        assert!(!mios_dev.is_empty());
        assert!(mios_dev
            .iter()
            .all(|reason| reason.contains("WSL guest") && reason.contains("miosd desktop")));
        assert!(remote(0).contains(&("gnome".into(), Some(Kind::Rdp))));
        assert!(!remote(0)
            .iter()
            .any(|(_, k)| matches!(k, Some(Kind::Sunshine | Kind::Steam))));
        assert!(remote(2).contains(&("windows".into(), Some(Kind::Sunshine))));
        assert!(remote(2).contains(&("windows".into(), Some(Kind::Rdp))));
        assert!(remote(3)
            .iter()
            .all(|(_, k)| matches!(k, Some(Kind::Terminal | Kind::CodeServer))));
        // One IDE row per MiOS host (MiOS-DEV, the Blade, a hosted node); a Windows host runs none.
        for node in [0, 1, 3] {
            assert!(
                remote(node).contains(&("ide".into(), Some(Kind::CodeServer))),
                "{node}"
            );
        }
        assert!(!remote(2).iter().any(|(entry, _)| entry == "ide"));
        let text: Vec<String> = rows.iter().map(|row| row.1.to_string()).collect();
        assert!(text
            .iter()
            .any(|t| t.contains("Windows RDP as another user")
                && t.contains("[warning: confirm first]")));
        // As shipped the Guacamole serve route is on (the operator's "Enable serve"): the browser
        // stream resolves, on the host itself and relayed for the Windows host.
        assert!(remote(0).contains(&("gnome".into(), Some(Kind::GuacamoleBrowser))));
        assert!(remote(2).contains(&("windows".into(), Some(Kind::GuacamoleBrowser))));
        let hosts: Vec<Host> = nodes.iter().map(|node| remote_host(&c, node)).collect();
        let mesh = Mesh {
            gateway: hosts.first(),
            hosts: &hosts,
        };
        let catalogue = c.remote.as_ref().unwrap();
        let browser = catalogue
            .resolve("gnome", Some(Kind::GuacamoleBrowser), &hosts[0], &mesh)
            .unwrap()
            .browser
            .unwrap();
        // Its own `<session>@<host>` connection, on Guacamole's shared name.
        assert_eq!(
            browser,
            format!(
                "https://guacamole.tailnet.ts.net{}",
                remote_avail::client_path("/guacamole", "gnome@mios-dev", "default")
            )
        );
        // Forced off, a browser stream is a notice naming the route to enable.
        let mut off = cfg(3);
        let mut doc = vendor_doc().clone();
        doc["tailscale"]["serve"]["routes"]["guacamole"]["enabled"] = Value::Boolean(false);
        doc["tailscale"]["services"]["guacamole"]["enabled"] = Value::Boolean(false);
        off.remote = Catalogue::from_doc(&doc).unwrap();
        let rows_off = remote_rows(&off, &nodes, Delivery::Both, &ASCII);
        assert!(
            rows_off.iter().any(|row| matches!(&row.0,
            Some(Choice::Notice(reason)) if reason.contains("[tailscale.serve.routes.guacamole]")))
        );
        assert!(!rows_off.iter().any(|row| matches!(
            &row.0,
            Some(Choice::Remote {
                transport: Some(Kind::GuacamoleBrowser),
                ..
            })
        )));
        assert_eq!(
            rows.iter()
                .filter(|row| row.0 == Some(Choice::RemoteOptions))
                .count(),
            1
        );
        let app = remote_rows(&c, &nodes, Delivery::App, &ASCII);
        assert!(!app
            .iter()
            .any(|row| row.1.to_string().contains("Browser stream")));
        // A broken catalogue costs only its own rows, with the reason.
        let mut broken = cfg(3);
        broken.remote_error = Some("remote.sessions.title must be printable text".into());
        let rows = remote_rows(&broken, &nodes, Delivery::Both, &ASCII);
        assert_eq!(rows.len(), 1);
        assert!(rows[0]
            .1
            .to_string()
            .contains("Remote sessions unavailable"));
    }

    /// A peer's `--list --local` carries its own probe, which gates its rows; an older peer that
    /// reports none is judged on its roles' hardware alone.
    #[test]
    fn a_peers_own_probe_gates_its_rows_and_an_old_peer_falls_back_to_its_roles() {
        let c = remote_cfg();
        let doc = vendor_doc();
        let blade = remote_avail::HostFacts::assumed("none").unwrap();
        let mut report =
            remote_avail::report(doc, None, &blade, &remote_avail::Live::default(), None).unwrap();
        let stopped = "the MiOS desktop is not running: uid 1000 has no live Hyprland session";
        for transport in report.data.iter_mut().flat_map(|s| s.transports.iter_mut()) {
            if transport.name == "rdp-live" {
                transport.available = false;
                transport.reason = Some(stopped.into());
            }
        }
        let probed = Node {
            name: "mios-b550".into(),
            local: true,
            online: true,
            roles: vec!["blade".into()],
            availability: Some(report.clone()),
            ..Node::default()
        };
        let inventory = peer_inventory(&c, &serde_json::json!({ "nodes": [probed] })).unwrap();
        assert_eq!(inventory.availability.as_ref(), Some(&report));
        let peer_node = Node {
            availability: inventory.availability,
            ..with_host(peer("mios-b550"), &["blade"], "mios-b550.tailnet.ts.net")
        };
        let nodes = [
            with_host(local(&[]), &["blade"], "mios-x.tailnet.ts.net"),
            peer_node,
        ];
        let rows = remote_rows(&c, &nodes, Delivery::Both, &ASCII);
        assert!(rows
            .iter()
            .any(|row| row.0 == Some(Choice::Notice(stopped.into()))));
        assert!(rows.iter().any(|row| matches!(&row.0,
            Some(Choice::Remote { node: 1, entry, transport: Some(Kind::Vnc) }) if entry == "mios")));
        // An older peer says nothing about what it serves: no availability, roles decide.
        let old = serde_json::json!({ "nodes": [{ "name": "b", "address": "", "local": true,
            "online": true, "error": null, "sessions": [] }] });
        assert!(peer_inventory(&c, &old).unwrap().availability.is_none());
    }

    /// The selector's entries are the session types: the type map's and Guacamole's, one id each.
    #[test]
    fn vendor_entry_ids_are_the_session_types() {
        let c = remote_cfg();
        let doc = vendor_doc();
        let ids: std::collections::BTreeSet<&str> = c
            .remote
            .as_ref()
            .unwrap()
            .entries
            .iter()
            .filter(|e| {
                !matches!(
                    e.kind,
                    crate::remote_sessions::SessionType::Options
                        | crate::remote_sessions::SessionType::Ide
                )
            })
            .map(|e| e.id.as_str())
            .collect();
        let guacamole: std::collections::BTreeSet<&str> = doc["guacamole"]["sessions"]
            .as_table()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(ids, guacamole);
        for session in doc["remote"]["sessions"]["order"].as_array().unwrap() {
            assert!(ids.contains(session.as_str().unwrap()), "{session}");
        }
    }

    /// One IDE row per MiOS host, gated by what that host serves, printed with its link and --
    /// from a remote terminal -- the phone client's command.
    #[test]
    fn ide_rows_follow_each_hosts_code_server_and_print_the_phone_command_remotely() {
        let c = remote_cfg();
        let doc = vendor_doc();
        let blade = remote_avail::HostFacts::assumed("none").unwrap();
        let mut report =
            remote_avail::report(doc, None, &blade, &remote_avail::Live::default(), None).unwrap();
        assert!(
            report.web_app("code_server").is_some(),
            "the vendor IDE is a web app"
        );
        let silent = "nothing listens on [ports].code_server here";
        for app in &mut report.web_apps {
            app.available = false;
            app.reason = Some(silent.into());
        }
        let nodes = [
            with_host(local(&[]), &["blade"], "mios-x.tailnet.ts.net"),
            Node {
                availability: Some(report),
                ..with_host(peer("mios-b550"), &["blade"], "mios-b550.tailnet.ts.net")
            },
            with_host(peer("mios-1"), &["windows"], "mios-1.tailnet.ts.net"),
        ];
        let rows = remote_rows(&c, &nodes, Delivery::Both, &ASCII);
        let ide = |node: usize| {
            rows.iter().any(|row| {
                matches!(&row.0, Some(Choice::Remote { node: n, entry, transport: Some(Kind::CodeServer) })
                    if *n == node && entry == "ide")
            })
        };
        assert!(ide(0), "this Blade serves its IDE");
        assert!(!ide(1));
        assert!(rows
            .iter()
            .any(|row| row.0 == Some(Choice::Notice(silent.into()))
                && row.1.to_string().contains("IDE (code-server)")));
        assert!(!ide(2), "a Windows host runs no IDE");
        // The printed target: the link always, the phone client's command only remotely.
        let hosts: Vec<Host> = nodes.iter().map(|node| remote_host(&c, node)).collect();
        let mesh = Mesh {
            gateway: hosts.first(),
            hosts: &hosts,
        };
        let catalogue = c.remote.as_ref().unwrap();
        let target = catalogue
            .resolve("ide", Some(Kind::CodeServer), &hosts[0], &mesh)
            .unwrap();
        let port = doc_port("code_server");
        let local = format!("http://localhost:{port}/");
        assert_eq!(target.local.as_deref(), Some(local.as_str()));
        let tunnel = target.tunnel.clone().unwrap();
        assert!(
            tunnel.starts_with(&format!("ssh -L {port}:"))
                && tunnel.ends_with("@mios-x.tailnet.ts.net"),
            "{tunnel}"
        );
        let here = web_app_lines(&target, false, false);
        assert!(
            here.iter()
                .any(|l| l.contains(&format!("\x1b]8;;{local}\x1b\\"))),
            "{here:?}"
        );
        let client = target.client.clone().unwrap();
        assert!(!here.iter().any(|l| l.contains(&client)), "{here:?}");
        let phone = web_app_lines(&target, true, true);
        assert!(phone.iter().any(|l| l.contains(&client)), "{phone:?}");
        assert!(
            phone.iter().all(|l| !l.contains('\x1b')),
            "the console gets plain URLs"
        );
        // The serve route on: the tailnet URL leads and the phone command opens it.
        let mut doc_on = doc.clone();
        doc_on["tailscale"]["serve"]["routes"]["code_server"]["enabled"] = Value::Boolean(true);
        let on = Catalogue::from_doc(&doc_on).unwrap().unwrap();
        let t = on
            .resolve("ide", Some(Kind::CodeServer), &hosts[0], &Mesh::default())
            .unwrap();
        // The vendor's svc:code-server carries it: one address, whichever machine serves it.
        let url = "https://code-server.tailnet.ts.net/".to_owned();
        assert_eq!(t.browser.as_deref(), Some(url.as_str()));
        assert!(web_app_lines(&t, true, false)[0].contains(&url));
        let command = catalogue
            .transports
            .iter()
            .find(|t| t.id == Kind::CodeServer)
            .map(|t| t.client_command.clone())
            .unwrap();
        assert_eq!(t.client, Some(command.replace("{url}", &url)));
        assert!(over_ssh(env_of(&[(
            "SSH_CONNECTION",
            "100.64.0.105 50000 100.64.0.1 8100"
        )])));
        assert!(!over_ssh(env_of(&[("XDG_SESSION_TYPE", "wayland")])));
    }

    fn env_of<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn streams_launch_on_a_graphical_seat_and_print_instructions_remotely() {
        let seat = |pairs: &[(&str, &str)]| graphical_seat(env_of(pairs));
        assert_eq!(
            seat(&[
                ("XDG_SESSION_TYPE", "wayland"),
                ("WAYLAND_DISPLAY", "wayland-1")
            ])
            .as_deref(),
            Some("wayland")
        );
        assert_eq!(
            seat(&[("XDG_SESSION_TYPE", "x11"), ("DISPLAY", ":0")]).as_deref(),
            Some("x11")
        );
        // Remote: SSH (the web terminal's hop included) never launches, whatever the display says.
        assert_eq!(
            seat(&[
                ("XDG_SESSION_TYPE", "wayland"),
                ("WAYLAND_DISPLAY", "wayland-1"),
                ("SSH_CONNECTION", "100.64.0.105 50000 100.64.0.1 8100"),
            ]),
            None
        );
        // A display without a graphical logind session (WSLg in a terminal), a tty, no display.
        assert_eq!(
            seat(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")]),
            None
        );
        assert_eq!(
            seat(&[("XDG_SESSION_TYPE", "tty"), ("DISPLAY", ":0")]),
            None
        );
        assert_eq!(seat(&[("XDG_SESSION_TYPE", "wayland")]), None);
        assert!(on_path("/bin/sh") && !on_path("/nonexistent/moonlight"));

        // The shipped stream targets carry both paths: launch_cli, and host:port, app and help.
        let c = remote_cfg();
        let doc = vendor_doc();
        let port = doc["ports"]["sunshine"].as_integer().unwrap();
        let blade = Host {
            name: "b550".into(),
            host_name: "b550".into(),
            dns_name: "b550.t.ts.net".into(),
            address: "100.64.0.102".into(),
            roles: vec!["blade".into()],
            ..Host::default()
        };
        let catalogue = c.remote.as_ref().unwrap();
        let sun = catalogue
            .resolve("mios", Some(Kind::Sunshine), &blade, &Mesh::default())
            .unwrap();
        let endpoint = format!("b550.t.ts.net:{port}");
        assert_eq!(
            sun.launch,
            Some(vec![
                "moonlight".to_owned(),
                "stream".to_owned(),
                endpoint.clone(),
                "Desktop".to_owned()
            ])
        );
        assert_eq!(
            sun.app.as_deref(),
            Some(format!("moonlight://{endpoint}/Desktop").as_str())
        );
        assert_eq!(sun.endpoint.as_deref(), Some(endpoint.as_str()));
        assert_eq!(sun.application.as_deref(), Some("Desktop"));
        assert!(sun.help.unwrap().contains(&endpoint));
        let steam = catalogue
            .resolve("mios", Some(Kind::Steam), &blade, &Mesh::default())
            .unwrap();
        assert_eq!(steam.app.as_deref(), Some("steam://open/bigpicture"));
        assert_eq!(steam.endpoint, None, "a steam:// hint dials no host");
        assert!(steam.help.unwrap().contains("b550"));
    }

    #[test]
    fn tailnet_self_view_gives_this_node_its_magicdns_name_and_tag_roles() {
        let c = remote_cfg();
        let status = serde_json::json!({ "Self": {
            "DNSName": "mios-b550.tailnet.ts.net.",
            "HostName": "mios-b550",
            "TailscaleIPs": ["fd7a:115c:a1e0::5", "100.64.0.102"],
            "Tags": ["tag:mios-blade"]
        }});
        let view = self_view(status.to_string().as_bytes());
        assert_eq!(view.address, "100.64.0.102");
        assert_eq!(view.dns_name, "mios-b550.tailnet.ts.net");
        let mut node = local(&[]);
        apply_self(&c, &mut node, &view);
        assert_eq!(node.roles, ["blade"]);
        assert_eq!(node.dns_name, "mios-b550.tailnet.ts.net");
        // Untagged with no known virtualization: the default role, never a hardware role.
        apply_self(&c, &mut node, &SelfView::default());
        assert_eq!(node.roles, ["node"]);
        let mut wsl = remote_cfg();
        wsl.virtualization = "wsl".into();
        apply_self(&wsl, &mut node, &SelfView::default());
        assert_eq!(node.roles, ["dev"]);
    }

    #[test]
    fn tailnet_peers_take_catalogue_roles_from_tags_os_and_configured_backends() {
        let mut c = remote_cfg();
        c.peers = vec![PeerConfig {
            node: "mios-1".into(),
            backend: PeerBackend::NativeWindows,
            ..PeerConfig::default()
        }];
        let status = serde_json::json!({ "Peer": {
            "a": { "DNSName": "mios-b550.t.ts.net.", "HostName": "mios-b550", "OS": "linux",
                   "Online": true, "Tags": ["tag:mios-blade"], "TailscaleIPs": ["100.64.0.1"] },
            "b": { "DNSName": "kvm-1.t.ts.net.", "HostName": "kvm-1", "OS": "linux",
                   "Online": true, "TailscaleIPs": ["100.64.0.2"] },
            "c": { "DNSName": "mios-1.t.ts.net.", "HostName": "MIOS-1", "OS": "windows",
                   "Online": true, "TailscaleIPs": ["100.64.0.3"] }
        }});
        let nodes = collect_tailscale_candidates(&c, status.to_string().as_bytes());
        let node = |name: &str| {
            nodes
                .iter()
                .find(|(node, _)| node.name == name)
                .map(|(node, _)| node.clone())
                .unwrap()
        };
        assert_eq!(node("mios-b550").roles, ["blade"]);
        assert_eq!(node("kvm-1").roles, ["node"]);
        let windows = node("mios-1");
        assert_eq!(windows.roles, ["windows"]);
        assert_eq!(windows.host_name, "MIOS-1");
        assert_eq!(windows.dns_name, "mios-1.t.ts.net");
    }

    #[test]
    fn a_windows_peers_two_routes_are_one_host_with_its_mios_dev_inside() {
        let mut c = remote_cfg();
        c.peers = vec![
            PeerConfig {
                node: "mios-x570".into(),
                label: Some("mios-x570 dev".into()),
                ssh_port: Some(22),
                ..PeerConfig::default()
            },
            PeerConfig {
                node: "mios-x570".into(),
                label: Some("mios-x570 windows".into()),
                backend: PeerBackend::NativeWindows,
                ..PeerConfig::default()
            },
        ];
        let status = serde_json::json!({ "Peer": {
            "c": { "DNSName": "mios-x570.t.ts.net.", "HostName": "X570", "OS": "windows",
                   "Online": true, "Tags": ["tag:mios-dev"], "TailscaleIPs": ["100.64.0.3"] }
        }});
        let nodes: Vec<Node> = collect_tailscale_candidates(&c, status.to_string().as_bytes())
            .into_iter()
            .map(|(node, _)| node)
            .collect();
        let dev = nodes.iter().find(|n| n.name == "mios-x570 dev").unwrap();
        let win = nodes
            .iter()
            .find(|n| n.name == "mios-x570 windows")
            .unwrap();
        assert_eq!(dev.roles, ["dev"]);
        assert!(win.roles.contains(&"windows".to_owned()), "{:?}", win.roles);
        assert!(!win.roles.contains(&"dev".to_owned()), "{:?}", win.roles);
        assert_eq!(dev.parent.as_deref(), Some("mios-x570 windows"));
        let mut all = vec![local(&["mios"])];
        all.extend(nodes);
        let parent = hosting(&c, &all);
        let (d, w) = (
            all.iter().position(|n| n.name == "mios-x570 dev").unwrap(),
            all.iter()
                .position(|n| n.name == "mios-x570 windows")
                .unwrap(),
        );
        assert_eq!(parent[d], Some(w));
        // Control: an unconfigured Windows peer keeps its own roles and nests nothing.
        c.peers.clear();
        let alone = collect_tailscale_candidates(&c, status.to_string().as_bytes());
        assert!(alone
            .iter()
            .all(|(node, _)| node.parent.is_none() || node.name.ends_with(&c.guest_suffix)));
    }

    #[test]
    fn offline_hosts_close_into_one_group_after_the_live_ones() {
        let c = remote_cfg();
        let f = Fleet::new();
        let (up, down) = (f.name("blade", 1), f.name("blade", 2));
        let mut gone = f.host(&down, 2, &["blade"]);
        gone.online = false;
        let nodes = vec![local(&["mios"]), gone, f.host(&up, 1, &["blade"])];
        let lines = texts(&tree_table(&c, &nodes, MenuView::Systems, &[], ""));
        let find = |needle: &str| lines.iter().position(|l| l.contains(needle));
        let group = find("Offline").unwrap_or_else(|| panic!("{lines:#?}"));
        assert!(find(&up).unwrap() < group, "{lines:#?}");
        assert!(lines[group].contains(&down));
        // Closed by default: the offline host has no row of its own until the group opens.
        assert_eq!(
            lines.iter().filter(|l| l.contains(&down)).count(),
            1,
            "{lines:#?}"
        );
        let opened = texts(&tree_table(
            &c,
            &nodes,
            MenuView::Systems,
            &[OFFLINE_HOSTS.to_owned()],
            "",
        ));
        assert!(
            opened.iter().filter(|l| l.contains(&down)).count() > 1,
            "{opened:#?}"
        );
    }

    /// The selector with the vendor catalogue and the vendor Windows judge, as config() builds it.
    fn windows_cfg() -> Config {
        let mut c = remote_cfg();
        c.windows_judge = remote_avail::WindowsJudge::from_doc(vendor_doc()).unwrap();
        assert!(
            c.windows_judge.is_some(),
            "the vendor SSOT judges Windows hosts"
        );
        c.windows_accounts = c.remote.as_ref().unwrap().windows_accounts();
        c
    }

    #[test]
    fn a_windows_listing_carries_its_read_only_facts_line_and_an_attach_does_not() {
        let c = windows_cfg();
        let doc = vendor_doc();
        let user = doc["identity"]["username"].as_str().unwrap();
        let facts = windows_facts_script(&c);
        assert!(facts.contains(&format!("'{user}'")), "{facts}");
        assert!(facts.contains("Get-LocalUser") && facts.contains("PrincipalSource"));
        assert!(facts.contains(&format!("'{}'", remote_avail::WINDOWS_FACTS_MARKER)));
        // Read-only: nothing that changes an account, a group or a setting.
        for verb in ["Set-", "New-", "Add-", "Remove-", "Enable-", "Disable-"] {
            assert!(!facts.contains(verb), "{verb} in {facts}");
        }
        assert!(windows_inventory_command(&c).contains("Get-LocalUser"));
        let decode = |command: String| -> String {
            let b64 = command.rsplit(' ').next().unwrap().to_owned();
            let table = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut bits = Vec::new();
            for ch in b64.bytes().filter(|b| *b != b'=') {
                bits.push(table.iter().position(|t| *t == ch).unwrap() as u32);
            }
            let mut bytes = Vec::new();
            for chunk in bits.chunks(4) {
                let n = chunk
                    .iter()
                    .enumerate()
                    .fold(0u32, |n, (i, v)| n | (v << (18 - 6 * i)));
                for i in 0..chunk.len().saturating_sub(1) {
                    bytes.push((n >> (16 - 8 * i)) as u8);
                }
            }
            let units: Vec<u16> = bytes
                .chunks(2)
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            String::from_utf16(&units).unwrap()
        };
        assert!(decode(native_windows_command(&c, None)).contains("Get-LocalUser"));
        assert!(!decode(native_windows_command(&c, Some("work"))).contains("Get-LocalUser"));
        // The listing still parses with the facts line in it; the line is not a session.
        let out = format!(
            "{}{{\"console_user\":\"MIOS-1\\\\{user}\",\"accounts\":{{\"{user}\":\"MicrosoftAccount\"}}}}\nwork\t2\t0\n",
            remote_avail::WINDOWS_FACTS_MARKER
        );
        let facts = remote_avail::WindowsFacts::from_output(&out).unwrap();
        assert_eq!(facts.accounts[user], "MicrosoftAccount");
        let listing: Vec<&str> = out
            .lines()
            .filter(|l| !l.starts_with(remote_avail::WINDOWS_FACTS_MARKER))
            .collect();
        assert_eq!(parse_sessions(&listing.join("\n")).len(), 1);
    }

    #[test]
    fn a_windows_peer_is_judged_even_when_it_lists_no_session() {
        let c = windows_cfg();
        let judge = c.windows_judge.clone().unwrap();
        let user = vendor_doc()["identity"]["username"]
            .as_str()
            .unwrap()
            .to_owned();
        let windows = Node {
            host_name: "MIOS-1".into(),
            roles: vec!["windows".into()],
            dns_name: "mios-1.tailnet.ts.net".into(),
            ..peer("mios-1")
        };
        let nodes = query_candidate_nodes(
            &c,
            vec![(windows, true)],
            Instant::now() + Duration::from_secs(2),
            |_, _, _| true,
            |_c, node, _deadline| -> Result<PeerInventory, String> {
                let facts = remote_avail::WindowsFacts {
                    console_user: format!("MIOS-1\\{user}"),
                    accounts: [(user.clone(), "MicrosoftAccount".to_owned())]
                        .into_iter()
                        .collect(),
                };
                let reach = judge
                    .ports
                    .iter()
                    .map(|(k, _)| (k.clone(), remote_avail::Reach::Answered))
                    .collect();
                Ok(PeerInventory {
                    sessions: Vec::new(),
                    availability: Some(judge.report(
                        &windows_display_name(node),
                        Some(&facts),
                        &reach,
                        true,
                    )),
                    error: Some("No live native Windows sessions".into()),
                    roles: Vec::new(),
                    ssh_port: None,
                })
            },
        );
        assert_eq!(
            nodes[0].error.as_deref(),
            Some("No live native Windows sessions")
        );
        let blade = with_host(local(&[]), &["blade"], "mios-b550.tailnet.ts.net");
        let all = [blade, nodes[0].clone()];
        let rows = remote_rows(&c, &all, Delivery::Both, &ASCII);
        // The console user is Microsoft-linked: its RDP row is a notice with the fix, and the
        // Sunshine stream (no sign-in) stays the way in.
        let rdp = rows
            .iter()
            .find_map(|row| match &row.0 {
                Some(Choice::Notice(reason))
                    if row.1.to_string().contains("Windows desktop (console user)")
                        && row.1.to_string().contains("RDP") =>
                {
                    Some(reason.clone())
                }
                _ => None,
            })
            .unwrap();
        assert!(
            rdp.contains("Microsoft account")
                && rdp.contains(
                    "Settings > Accounts > Your info > Sign in with a local account instead"
                )
                && rdp.contains("MIOS-1"),
            "{rdp}"
        );
        assert!(rows.iter().any(|row| matches!(&row.0,
            Some(Choice::Remote { node: 1, entry, transport: Some(Kind::Sunshine) }) if entry == "windows")));
        // Options offers pairing once, because a host here streams to Moonlight.
        assert_eq!(
            rows.iter()
                .filter(|row| row.0 == Some(Choice::PairStream))
                .count(),
            1
        );
        // Only hosts without a stream: no pairing row.
        let dev = [with_host(local(&[]), &["dev"], "mios-dev.tailnet.ts.net")];
        assert!(!remote_rows(&c, &dev, Delivery::Both, &ASCII)
            .iter()
            .any(|row| row.0 == Some(Choice::PairStream)));
    }

    #[test]
    fn pairing_runs_here_or_over_the_mesh_ssh_path_and_never_takes_a_bad_pin() {
        let mut c = windows_cfg();
        c.peers = vec![
            PeerConfig {
                node: "mios-1".into(),
                backend: PeerBackend::WindowsInterop,
                ..PeerConfig::default()
            },
            PeerConfig {
                node: "mios-2".into(),
                backend: PeerBackend::NativeWindows,
                ..PeerConfig::default()
            },
        ];
        let args = |command: &Command| -> Vec<String> {
            command
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let here = pair_command(&c, &local(&[]), "4321", Some("iPhone"), None).unwrap();
        assert_eq!(
            args(&here),
            ["stream", "pair", "--root", "/", "--pin", "4321", "--name", "iPhone"]
        );
        let blade = pair_command(&c, &peer("mios-b550"), "4321", None, None).unwrap();
        assert_eq!(blade.get_program(), "ssh");
        let blade = args(&blade);
        assert_eq!(
            blade.last().unwrap(),
            "'/usr/bin/miosd' 'stream' 'pair' '--pin' '4321'"
        );
        assert!(blade.contains(&"BatchMode=yes".to_owned()));
        // A Windows host pairs through its WSL guest (the windows-interop peer), via interop there.
        let windows = pair_command(&c, &peer("mios-1"), "4321", None, None).unwrap();
        assert_eq!(
            args(&windows).last().unwrap(),
            "'/usr/bin/miosd' 'stream' 'pair' '--pin' '4321' '--windows'"
        );
        assert!(pair_command(&c, &peer("mios-2"), "4321", None, None)
            .unwrap_err()
            .contains("WSL guest"));
        // A PIN that is not Moonlight's 4 digits, or a hostile name, never reaches a command.
        assert!(pair_command(&c, &peer("mios-b550"), "4321; reboot", None, None).is_err());
        assert!(pair_command(&c, &peer("mios-b550"), "4321", Some("a\nb"), None).is_err());
    }

    /// A recorded `tailscale.exe status --json` as a WSL guest's Windows host prints it (fake
    /// names and addresses): Self is the Windows host; a tagged Blade, an untagged node that is
    /// offline, and a phone are its peers.
    const WINDOWS_HOST_STATUS: &str = r#"{
      "BackendState": "Running",
      "MagicDNSSuffix": "tail0000.ts.net",
      "Self": { "HostName": "WIN-FIXTURE", "DNSName": "win-fixture.tail0000.ts.net.",
        "OS": "windows", "Online": true, "TailscaleIPs": ["100.64.0.10", "fd7a:115c:a1e0::a"] },
      "Peer": {
        "nodekey:a": { "HostName": "blade-a", "DNSName": "blade-a.tail0000.ts.net.", "OS": "linux",
          "Online": true, "Tags": ["tag:mios-blade"], "TailscaleIPs": ["100.64.0.11"] },
        "nodekey:b": { "HostName": "node-b", "DNSName": "node-b.tail0000.ts.net.", "OS": "linux",
          "Online": false, "TailscaleIPs": ["100.64.0.106"] },
        "nodekey:c": { "HostName": "phone-c", "DNSName": "phone-c.tail0000.ts.net.", "OS": "iOS",
          "Online": true, "TailscaleIPs": ["100.64.0.107"] }
      }
    }"#;

    fn windows_host_view() -> tailnet::View {
        tailnet::View::from_status(
            Source::WindowsHost,
            serde_json::from_str(WINDOWS_HOST_STATUS).unwrap(),
        )
    }

    /// MiOS-DEV's selector: its Windows host's peers, the Windows host itself (never queried
    /// as a MiOS node), and its own rows dialled through that host's port forward.
    #[test]
    fn a_wsl_guest_lists_its_windows_hosts_peers_and_is_reached_through_its_port_forward() {
        let mut c = remote_cfg();
        c.virtualization = "wsl".into();
        let view = windows_host_view();
        let candidates = collect_view_candidates(&c, &view);
        let names: Vec<(&str, bool)> = candidates
            .iter()
            .map(|(node, configured)| (node.name.as_str(), *configured))
            .collect();
        assert_eq!(names, [("blade-a", false), ("win-fixture", false)]);
        let blade = &candidates[0].0;
        assert_eq!(blade.roles, ["blade"]);
        assert_eq!(blade.address, "100.64.0.11");
        let windows = &candidates[1].0;
        assert!(windows.windows_host && windows.online);
        assert_eq!(windows.roles, ["windows"]);
        assert_eq!(windows.address, "100.64.0.10");
        // The Windows host is kept without a mios-node probe or a MiOS inventory query.
        let asked = std::sync::Mutex::new(Vec::new());
        let nodes = query_candidate_nodes(
            &c,
            candidates,
            Instant::now() + Duration::from_secs(5),
            |_, _, _| true,
            |_c, node, _deadline| {
                asked.lock().unwrap().push(node.name.clone());
                Ok::<Vec<Session>, String>(Vec::new())
            },
        );
        assert_eq!(*asked.lock().unwrap(), ["blade-a"]);
        assert!(nodes
            .iter()
            .any(|n| n.name == "win-fixture" && n.error.is_none()));
        // This guest: no tailnet node of its own, the dev role, reached through its Windows host.
        let mut me = local(&[]);
        me.availability = c
            .remote
            .as_ref()
            .unwrap()
            .assumed_report(&["dev".to_owned()]);
        apply_self(&c, &mut me, &self_view_of(&view));
        assert_eq!(me.roles, ["dev"]);
        assert!(me.dns_name.is_empty());
        assert_eq!(
            me.tailnet.as_deref(),
            Some("reached through the port forward of win-fixture")
        );
        let reach = me.availability.as_ref().unwrap().tailnet.as_ref().unwrap();
        assert_eq!(
            (reach.via.as_str(), reach.address.as_str()),
            ("windows-host", "100.64.0.10")
        );
        let mut all = vec![me];
        all.extend(nodes);
        let hosts: Vec<Host> = all.iter().map(|node| remote_host(&c, node)).collect();
        let mesh = Mesh {
            gateway: hosts.first(),
            hosts: &hosts,
        };
        let terminal = c
            .remote
            .as_ref()
            .unwrap()
            .resolve("tmux-os", Some(Kind::Terminal), &hosts[0], &mesh)
            .unwrap();
        assert_eq!(
            terminal.app,
            Some(format!(
                "ssh://win-fixture.tail0000.ts.net:{}",
                doc_port("ssh_wsl")
            ))
        );
        assert!(terminal
            .note
            .unwrap()
            .contains("Reached through the port forward of win-fixture"));
        // The rows say so, and the Windows host offers no bare Tmux-OS session.
        let table = rows(&all, false, &[], &[], None, &ASCII);
        let text: Vec<String> = table.iter().map(|row| row.1.to_string()).collect();
        assert!(text
            .iter()
            .any(|t| t.contains("this node (reached through the port forward of win-fixture)")));
        assert!(text
            .iter()
            .any(|t| t.contains("100.64.0.10 (this guest's Windows host)")));
        let windows_index = all.iter().position(|n| n.windows_host).unwrap();
        assert!(!table.iter().any(|row| row.0
            == Some(Choice::New {
                node: windows_index
            })));
        // The Windows host's own rows (Windows RDP) are offered.
        let remote = remote_rows(&c, &all, Delivery::Both, &ASCII);
        assert!(remote.iter().any(|row| matches!(&row.0,
            Some(Choice::Remote { node, entry, transport: Some(Kind::Rdp) })
                if *node == windows_index && entry == "windows")));
    }

    /// Without a tailnet view a WSL guest's rows say which piece is missing, and so does the
    /// web terminal logon.
    #[test]
    fn a_wsl_guest_without_a_tailnet_view_names_the_missing_piece() {
        let mut c = remote_cfg();
        c.virtualization = "wsl".into();
        let settings = tailnet::Settings {
            source: Source::WindowsHost,
            windows_cli: "/mnt/c/fixture/tailscale.exe".into(),
            ..tailnet::Settings::default()
        };
        let view = tailnet::View::from_run(
            &settings,
            Err(
                "WSL interop is off (fixture): this guest cannot ask its Windows host's tailscale"
                    .into(),
            ),
        );
        assert!(collect_view_candidates(&c, &view).is_empty());
        let mut me = local(&[]);
        me.availability = c
            .remote
            .as_ref()
            .unwrap()
            .assumed_report(&["dev".to_owned()]);
        apply_self(&c, &mut me, &self_view_of(&view));
        assert!(me
            .tailnet
            .as_deref()
            .unwrap()
            .starts_with("no tailnet view: WSL interop is off"));
        assert!(me.availability.unwrap().tailnet.unwrap().reason.is_some());
        let hop = web_hop(&c, &view, "dev-guest").unwrap_err();
        assert!(hop.contains("sees no tailnet (WSL interop is off"), "{hop}");
        // An invalid [tailscale.status] costs only the tailnet rows, with its reason.
        c.tailnet =
            Err("[tailscale.status].wsl_source \"x\" must be \"windows-host\" or \"guest\"".into());
        let invalid = discover_tailnet(&c, Instant::now() + Duration::from_secs(1));
        assert!(invalid.status.is_none() && invalid.reason.unwrap().contains("wsl_source"));
    }

    /// The web terminal logon hops to this node's own sshd: on a Blade at its tailnet address,
    /// on a WSL guest through its Windows host's forward of [ports].ssh_wsl, trusting the guest's
    /// host key under the guest's own name.
    #[test]
    fn the_web_terminal_hop_on_a_wsl_guest_rides_its_windows_hosts_port_forward() {
        let mut c = remote_cfg();
        c.ssh_port = doc_port("ssh");
        assert_ne!(
            c.ssh_port,
            doc_port("ssh_wsl"),
            "the two ports tell the hops apart"
        );
        c.known_hosts_file = Some("/etc/ssh/ssh_known_hosts".into());
        let wsl = remote_avail::HostFacts::assumed("wsl").unwrap();
        c.availability = Some(
            remote_avail::report(
                vendor_doc(),
                None,
                &wsl,
                &remote_avail::Live::default(),
                None,
            )
            .unwrap(),
        );
        let hop = web_hop(&c, &windows_host_view(), "Dev_Guest\n").unwrap();
        let port = doc_port("ssh_wsl").to_string();
        let at = |flag: &str| {
            hop.args
                .iter()
                .position(|a| a == flag)
                .map(|i| hop.args[i + 1].clone())
        };
        assert_eq!(at("-p").as_deref(), Some(port.as_str()));
        assert!(hop.args.iter().any(|a| a == "HostKeyAlias=dev-guest"));
        assert!(hop.args.iter().any(|a| a == "StrictHostKeyChecking=yes"));
        assert!(hop
            .args
            .iter()
            .any(|a| a == "GlobalKnownHostsFile=/etc/ssh/ssh_known_hosts"));
        assert_eq!(hop.args.last().map(String::as_str), Some("100.64.0.10"));
        assert!(hop.target.contains("the port forward of win-fixture"));
        // A Windows host that does not forward the guest's sshd is named, not dialled.
        let mut doc = vendor_doc().clone();
        doc["firewall"]["windows"]["expose"] = Value::Array(Vec::new());
        c.availability = Some(
            remote_avail::report(&doc, None, &wsl, &remote_avail::Live::default(), None).unwrap(),
        );
        let err = web_hop(&c, &windows_host_view(), "dev-guest").unwrap_err();
        assert!(err.contains("does not forward [ports].ssh_wsl"), "{err}");
        // A Blade hops to its own tailnet address on [terminal.sessions].ssh_port.
        let blade = own_view(
            br#"{"Self": {"HostName": "blade-a", "DNSName": "blade-a.t.ts.net.",
                 "TailscaleIPs": ["100.64.0.11"]}}"#,
        );
        let hop = web_hop(&c, &blade, "blade-a").unwrap();
        assert_eq!(hop.target, "100.64.0.11");
        assert_eq!(at_of(&hop.args, "-p"), Some(doc_port("ssh").to_string()));
        assert!(!hop.args.iter().any(|a| a.starts_with("HostKeyAlias=")));
        let none = web_hop(&c, &own_view(b"{}"), "blade-a").unwrap_err();
        assert!(none.contains("has no tailnet address"), "{none}");
    }

    /// The account's mesh SSH identity signs every ssh call whose peer names no identity_file
    /// (the web terminal hop included), beside ssh's own defaults; a peer's own identity wins.
    #[test]
    fn ssh_calls_offer_the_mesh_identity_where_a_peer_names_none() {
        let mut c = cfg(3);
        let none = ssh_args(&c, "100.64.0.11", "blade-a");
        assert!(!none.iter().any(|a| a == "-i"));
        c.mesh_identity = Some("/home/fixture/.ssh/mios_mesh_ed25519".into());
        let args = ssh_args(&c, "100.64.0.11", "blade-a");
        assert_eq!(
            at_of(&args, "-i").as_deref(),
            Some("/home/fixture/.ssh/mios_mesh_ed25519")
        );
        assert!(!args.iter().any(|a| a == "IdentitiesOnly=yes"));
        c.peers = vec![PeerConfig {
            node: "blade-a".into(),
            identity_file: Some("/home/fixture/.ssh/peer_key".into()),
            ..PeerConfig::default()
        }];
        let own = ssh_args(&c, "100.64.0.11", "blade-a");
        assert_eq!(
            at_of(&own, "-i").as_deref(),
            Some("/home/fixture/.ssh/peer_key")
        );
        assert_eq!(own.iter().filter(|a| *a == "-i").count(), 1);
        assert!(own.iter().any(|a| a == "IdentitiesOnly=yes"));
        // The SSOT path: "~/" is the caller's home, and only an existing file is offered.
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".ssh")).unwrap();
        let doc: Value = toml::from_str(
            "[terminal.sessions]\nmesh_identity_file = \"~/.ssh/mios_mesh_ed25519\"\n",
        )
        .unwrap();
        assert_eq!(mesh_identity(&doc, Some(home.path().as_os_str())), None);
        std::fs::write(home.path().join(".ssh/mios_mesh_ed25519"), "fixture\n").unwrap();
        assert_eq!(
            mesh_identity(&doc, Some(home.path().as_os_str())).map(PathBuf::from),
            Some(home.path().join(".ssh/mios_mesh_ed25519"))
        );
        assert_eq!(mesh_identity(&doc, None), None, "no home, no ~/ identity");
    }

    fn at_of(args: &[String], flag: &str) -> Option<String> {
        args.iter()
            .position(|a| a == flag)
            .map(|i| args[i + 1].clone())
    }

    /// A read-only run of this host's real tailnet view through the selector's peer mapping, as
    /// shipped ([tailscale.status]): it prints counts and roles only, never a name or address.
    #[test]
    #[ignore = "live: asks this host's real tailscale (a WSL guest's Windows host's, through interop)"]
    fn live_tailnet_view_maps_into_selector_candidates() {
        let facts = remote_avail::HostFacts::probe(Path::new("/sys"), Path::new("/proc"));
        let mut c = remote_cfg();
        c.virtualization = if facts.wsl {
            "wsl".into()
        } else {
            "none".into()
        };
        let settings = tailnet::Settings::from_doc(vendor_doc(), facts.wsl).unwrap();
        let view = tailnet::View::discover(&settings);
        let candidates = collect_view_candidates(&c, &view);
        let mut roles = std::collections::BTreeMap::<String, usize>::new();
        for (node, _) in &candidates {
            for role in &node.roles {
                *roles.entry(role.clone()).or_default() += 1;
            }
        }
        let mut me = local(&[]);
        apply_self(&c, &mut me, &self_view_of(&view));
        let reach = view.reach();
        eprintln!(
            "source={} reason={:?} tailnet_peers={} candidates={} windows_host={} roles={roles:?} self_roles={:?} reach_address={}",
            view.source.as_str(),
            view.reason,
            view.peers().len(),
            candidates.len(),
            candidates.iter().filter(|(n, _)| n.windows_host).count(),
            me.roles,
            !reach.address.is_empty(),
        );
        assert!(view.status.is_some() || view.reason.is_some());
    }

    /// The fixture mesh: every host name, tailnet address, tag, guest name and port these tree
    /// tests use is derived here, from the vendor SSOT, never written into a test.
    struct Fleet {
        base: std::net::Ipv4Addr,
    }

    impl Fleet {
        /// Addresses come from the first IPv4 range of [remote.rdp].tailscale_cidrs.
        fn new() -> Self {
            let cidr = vendor_doc()["remote"]["rdp"]["tailscale_cidrs"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .find_map(|cidr| cidr.split('/').next()?.parse().ok())
                .expect("[remote.rdp].tailscale_cidrs names an IPv4 range");
            Fleet { base: cidr }
        }

        /// The n-th fixture host playing `role`: "<role>-<n>".
        fn name(&self, role: &str, n: u32) -> String {
            format!("{role}-{n}")
        }

        /// The n-th tailnet address of the range.
        fn address(&self, n: u32) -> String {
            std::net::Ipv4Addr::from(u32::from(self.base) + n).to_string()
        }

        /// The WSL guest a Windows host carries ([guacamole].guest_suffix).
        fn guest(&self, host: &str) -> String {
            format!("{host}{}", remote_cfg().guest_suffix)
        }

        /// The tailnet tag of a [[remote.sessions.roles]] entry.
        fn tag(&self, role: &str) -> String {
            remote_cfg()
                .remote
                .unwrap()
                .roles
                .into_iter()
                .find(|r| r.id == role)
                .map(|r| r.tailscale_tag)
                .filter(|tag| !tag.is_empty())
                .unwrap_or_else(|| panic!("role {role} has a tailscale_tag"))
        }

        /// A listed host of `roles`, online.
        fn host(&self, name: &str, n: u32, roles: &[&str]) -> Node {
            Node {
                name: name.into(),
                address: self.address(n),
                online: true,
                roles: roles.iter().map(|r| (*r).to_owned()).collect(),
                ..Node::default()
            }
        }

        /// One `tailscale status` peer entry.
        fn peer(
            &self,
            name: &str,
            n: u32,
            os: &str,
            online: bool,
            tags: &[String],
        ) -> serde_json::Value {
            serde_json::json!({
                "DNSName": format!("{name}.fixture."),
                "HostName": name,
                "OS": os,
                "Online": online,
                "Tags": tags,
                "TailscaleIPs": [self.address(n)]
            })
        }
    }

    /// Tagged MiOS hosts are always listed: an offline Blade, and a Windows host (SSH-only) that
    /// also brings its WSL guest (MiOS-DEV) on its forward of [ports].ssh_wsl, nested under it.
    #[test]
    fn tagged_hosts_are_listed_and_a_windows_host_brings_its_wsl_guest() {
        let c = remote_cfg();
        let f = Fleet::new();
        let (blade, win, phone) = (f.name("blade", 1), f.name("windows", 1), f.name("phone", 1));
        let guest_name = f.guest(&win);
        let status = serde_json::json!({
            "Peer": {
                "p1": f.peer(&blade, 1, "linux", false, &[f.tag("blade")]),
                "p2": f.peer(&win, 2, "windows", true, &[f.tag("dev")]),
                "p3": f.peer(&phone, 3, "android", true, &[]),
            }
        });
        let candidates = collect_tailscale_candidates(&c, status.to_string().as_bytes());
        let found = candidates.iter().find(|(n, _)| n.name == blade).unwrap();
        assert!(!found.0.online && found.0.tagged);
        assert!(found.0.roles.contains(&"blade".to_owned()));
        let host = candidates.iter().find(|(n, _)| n.name == win).unwrap();
        assert!(host.0.ssh_only.as_deref().unwrap().contains("windows host"));
        assert!(host.0.roles.contains(&"windows".to_owned()));
        assert!(
            !host.0.roles.contains(&"dev".to_owned()),
            "the guest's role is the guest's"
        );
        let (guest, configured) = candidates
            .iter()
            .find(|(n, _)| n.name == guest_name)
            .unwrap();
        assert!(*configured, "the guest is asked without the node probe");
        assert_eq!(guest.address, f.address(2));
        assert_eq!(guest.ssh_port, c.guest_ssh_port);
        assert_eq!(guest.host_key_alias.as_deref(), Some(guest_name.as_str()));
        assert_eq!(guest.parent.as_deref(), Some(win.as_str()));
        assert_eq!(guest.roles, vec!["dev".to_owned()]);
        assert!(!candidates.iter().any(|(n, _)| n.name == phone));
        // The guest's queries dial the forward and trust the guest's own key name.
        let args = node_ssh_args(&c, guest).join(" ");
        let port = format!("-p {}", c.guest_ssh_port.unwrap());
        let alias = format!("HostKeyAlias={guest_name}");
        assert!(args.contains(&port) && args.contains(&alias), "{args}");
        // The SSH-only host is never asked for an inventory; the guest is.
        let nodes = query_candidate_nodes(
            &c,
            candidates,
            Instant::now() + Duration::from_secs(2),
            |_, _, _| false,
            |_c, node, _deadline| {
                assert_ne!(node.name, win, "a Windows host has no MiOS inventory");
                Ok(Vec::<Session>::new())
            },
        );
        assert!(nodes
            .iter()
            .any(|n| n.name == guest_name && n.error.is_none()));
    }

    fn texts(table: &[Row]) -> Vec<String> {
        table.iter().map(|row| row.1.to_string()).collect()
    }

    fn tree_table(
        c: &Config,
        nodes: &[Node],
        view: MenuView,
        toggled: &[String],
        query: &str,
    ) -> Vec<Row> {
        let toggled = toggled.iter().cloned().collect();
        menu_rows(MenuContext {
            c,
            nodes,
            querying: false,
            nested: &[],
            discovery: &MenuDiscovery::default(),
            view: &view,
            query,
            selected: None,
            g: &ASCII,
            delivery: Delivery::Both,
            toggled: &toggled,
        })
    }

    /// A tree header's text as the ASCII glyphs draw it.
    fn header(open: bool, name: &str) -> String {
        format!("{}{name}", if open { ASCII.open } else { ASCII.closed })
    }

    /// The Systems tab is one tree: each Blade with what it runs nested under it (hosted_on,
    /// a shared address, a WSL guest), this node's branch first, remote desktops in a closed
    /// submenu per host, devices that are not MiOS hosts in a closed group of their own.
    #[test]
    fn systems_tab_nests_hosted_nodes_under_their_blade() {
        let mut c = remote_cfg();
        let f = Fleet::new();
        let (blade, win, vm, second, kvm_name) = (
            f.name("blade", 1),
            f.name("windows", 1),
            f.name("vm", 1),
            f.name("second-os", 1),
            f.name("device", 1),
        );
        let guest_name = f.guest(&win);
        c.hosted_on.insert(vm.clone(), blade.clone());
        let mut host = f.host(&win, 2, &["windows"]);
        host.ssh_only = Some("windows host: no MiOS session inventory".into());
        host.tagged = true;
        let mut guest = f.host(&guest_name, 2, &["dev"]);
        guest.parent = Some(win.clone());
        guest.ssh_port = c.guest_ssh_port;
        let mut kvm = f.host(&kvm_name, 3, &["node"]);
        kvm.ssh_only = Some(format!(
            "no MiOS node service answered on port {}",
            c.node_port
        ));
        let here = local(&["mios"]);
        let nodes = vec![
            here.clone(),
            f.host(&blade, 1, &["blade"]),
            host,
            guest,
            f.host(&vm, 4, &["node"]),
            f.host(&second, 1, &["node"]),
            kvm,
        ];
        let parent = hosting(&c, &nodes);
        assert_eq!(
            parent,
            vec![None, None, None, Some(2), Some(1), Some(1), None]
        );
        let table = tree_table(&c, &nodes, MenuView::Systems, &[], "");
        let lines = texts(&table);
        let at = |prefix: &str| {
            lines
                .iter()
                .position(|l| l.trim_start().starts_with(prefix))
                .unwrap_or_else(|| panic!("{prefix} in {lines:#?}"))
        };
        // A host header is its name followed by the separator (a guest's name extends its host's).
        let node = |name: &str| at(&format!("{}{}", header(true, name), ASCII.sep));
        let depth = |i: usize| (lines[i].len() - lines[i].trim_start().len()) / 4;
        // This node first, then the Blade with its hosted nodes one level in.
        assert!(node(&here.name) < node(&blade));
        assert!(node(&blade) < node(&vm) && node(&vm) < node(&win));
        assert_eq!(depth(node(&blade)), 0);
        assert_eq!(depth(node(&vm)), 1);
        assert_eq!(depth(node(&second)), 1);
        assert_eq!(depth(node(&guest_name)), 1);
        let reach = format!("{}:{}", f.address(2), c.guest_ssh_port.unwrap());
        assert!(lines[node(&guest_name)].contains(&reach));
        // The Windows host offers an SSH shell, not a Tmux-OS session.
        assert_eq!(table[node(&win) + 1].0, Some(Choice::SshShell { node: 2 }));
        // Remote desktops are a closed submenu; the other-devices group is closed.
        assert!(lines
            .iter()
            .any(|l| l.trim_start().starts_with(&header(false, "Remote desktop"))));
        assert!(!table
            .iter()
            .any(|r| matches!(r.0, Some(Choice::Remote { .. }))));
        assert!(lines[at(&header(false, "Other tailnet devices"))].contains("1"));
        assert!(!lines.iter().any(|l| l.contains(&kvm_name)));
        // Opening them shows their rows, each one level deeper than its header.
        let open = tree_table(
            &c,
            &nodes,
            MenuView::Systems,
            &[format!("rd:{blade}"), OTHER_DEVICES.into()],
            "",
        );
        let open_lines = texts(&open);
        let rd = open_lines
            .iter()
            .position(|l| l.trim_start().starts_with(&header(true, "Remote desktop")))
            .unwrap();
        assert!(matches!(
            open[rd + 1].0,
            Some(Choice::Remote { node: 1, .. }) | Some(Choice::Notice(_))
        ));
        assert!(open_lines
            .iter()
            .any(|l| l.contains(&header(true, &kvm_name))));
        // Closing a host hides everything it runs.
        let closed = texts(&tree_table(
            &c,
            &nodes,
            MenuView::Systems,
            &[format!("node:{blade}")],
            "",
        ));
        assert!(closed.iter().any(|l| l.starts_with(&header(false, &blade))));
        assert!(!closed.iter().any(|l| l.contains(&vm)));
        // A search opens every branch so nested rows can match.
        let found = tree_table(&c, &nodes, MenuView::Systems, &[], &kvm_name);
        assert!(texts(&found).iter().any(|l| l.contains(&kvm_name)));
    }

    /// The Remote desktop tab lists each host's remote desktops directly under it, by Blade
    /// and hosted node, and leaves out hosts (and the device group) with nothing to offer.
    #[test]
    fn remote_desktop_tab_lists_offers_by_host() {
        let c = remote_cfg();
        let f = Fleet::new();
        let blade = f.name("blade", 1);
        let mut kvm = f.host(&f.name("device", 1), 3, &["node"]);
        kvm.ssh_only = Some("silent".into());
        let mut here = local(&[]);
        here.roles = vec!["blade".into()];
        let nodes = vec![here, f.host(&blade, 1, &["blade"]), kvm];
        let table = tree_table(&c, &nodes, MenuView::Remote, &[], "");
        let lines = texts(&table);
        let at = lines
            .iter()
            .position(|l| l.starts_with(&header(true, &blade)))
            .expect("the Blade offers remote desktops");
        assert!(matches!(
            table[at + 1].0,
            Some(Choice::Remote { node: 1, .. }) | Some(Choice::Notice(_))
        ));
        assert!(!lines.iter().any(|l| l.contains("Other tailnet devices")));
        assert!(!table
            .iter()
            .any(|r| matches!(r.0, Some(Choice::New { .. }))));
        assert!(table.iter().any(|r| r.0 == Some(Choice::RemoteOptions)));
        // The Apps tab lists no hosts.
        let apps = tree_table(&c, &nodes, MenuView::Apps, &[], "");
        assert!(!apps.iter().any(|r| matches!(r.0, Some(Choice::Toggle(_)))));
    }

    #[test]
    fn tabs_keep_their_order_and_a_loop_in_hosted_on_is_cut() {
        assert_eq!(MenuView::Systems.index(), 0);
        assert_eq!(MenuView::Remote.index(), 1);
        assert_eq!(MenuView::Apps.index(), 2);
        assert_eq!(MenuView::All.index(), 3);
        let mut c = remote_cfg();
        let f = Fleet::new();
        let (a, b) = (f.name("node", 1), f.name("node", 2));
        c.hosted_on.insert(a.clone(), b.clone());
        c.hosted_on.insert(b.clone(), a.clone());
        let nodes = vec![f.host(&a, 1, &["node"]), f.host(&b, 2, &["node"])];
        let parent = hosting(&c, &nodes);
        assert!(parent.iter().any(Option::is_none), "{parent:?}");
    }

    /// The painted tree keeps its depth: a hosted node is drawn deeper than its Blade, and each
    /// tab has its own cell in the tab row.
    #[test]
    fn painted_tree_keeps_nesting_and_four_tabs() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut c = remote_cfg();
        let f = Fleet::new();
        let (blade, vm) = (f.name("blade", 1), f.name("vm", 1));
        c.hosted_on.insert(vm.clone(), blade.clone());
        let nodes = vec![
            local(&["mios"]),
            f.host(&blade, 1, &["blade"]),
            f.host(&vm, 2, &["node"]),
        ];
        let table = tree_table(&c, &nodes, MenuView::Systems, &[format!("rd:{blade}")], "");
        let mut terminal = Terminal::new(TestBackend::new(90, 30)).unwrap();
        let mut state = ListState::default();
        state.select(Some(TABS));
        let context = SelectorFrame {
            c: &c,
            table: &table,
            view: &MenuView::Systems,
            target: None,
            query: "",
            searching: false,
            status: "Select Apps or Systems; / searches the complete menu",
            g: &ASCII,
        };
        let mut hit = SelectorHitboxes::default();
        terminal
            .draw(|frame| hit = paint_selector(frame, context, &mut state))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let screen: Vec<String> = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
            })
            .collect();
        let column = |name: &str| {
            let text = header(true, name);
            screen
                .iter()
                .find_map(|line| line.find(&text))
                .unwrap_or_else(|| panic!("{text} in {screen:#?}"))
        };
        assert!(column(&vm) > column(&blade));
        assert!(screen.iter().any(|l| l.contains("Remote desktop")));
        assert_eq!(hit.navigation.len(), TABS);
        assert!(hit.navigation[3].x > hit.navigation[1].x);
    }

    fn fake_output(code: i32, stdout: &[u8], stderr: &[u8]) -> Output {
        use std::os::unix::process::ExitStatusExt;
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: stdout.to_vec(),
            stderr: stderr.to_vec(),
        }
    }

    fn cmd_args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// When a tailnet peer refuses auth on `[terminal.sessions].ssh_port` (e.g. 8100 OpenSSH
    /// without cross-exchanged mesh keys), discovery falls back to `[ports].ssh_wsl` (22,
    /// where Tailscale SSH answers) while keeping `BatchMode=yes` and `StrictHostKeyChecking=yes`,
    /// and persists that verified port on `Node` so attach, new-session, socket-attach, and
    /// pairing reuse the exact same trusted transport.
    #[test]
    fn remote_discovery_and_attach_fall_back_from_auth_denial_to_standard_ssh_port_preserving_strict_trust(
    ) {
        let mut c = remote_cfg();
        c.ssh_port = doc_port("ssh");
        c.guest_ssh_port = u16::try_from(doc_port("ssh_wsl")).ok();
        c.known_hosts_file = Some("/etc/ssh/ssh_known_hosts".into());
        let primary = u16::try_from(c.ssh_port).unwrap();
        let standard = c.guest_ssh_port.unwrap();
        assert_ne!(primary, standard);

        let f = Fleet::new();
        let peer_name = f.name("blade", 1);
        let peer_addr = f.address(1);
        let candidate = Node {
            name: peer_name.clone(),
            address: peer_addr.clone(),
            online: true,
            tagged: true,
            roles: vec!["blade".into()],
            ..Node::default()
        };

        let seen_ports = std::sync::Mutex::new(Vec::new());
        let inventory_json = serde_json::json!({
            "nodes": [{
                "name": peer_name,
                "address": "",
                "local": true,
                "online": true,
                "error": null,
                "roles": ["blade"],
                "sessions": [{
                    "name": "mios",
                    "windows": 2,
                    "attached": true
                }]
            }]
        })
        .to_string();

        let nodes = query_candidate_nodes(
            &c,
            vec![(candidate, false)],
            Instant::now() + Duration::from_secs(5),
            |_, _, _| true,
            |cfg, node, deadline| {
                remote_sessions_with(cfg, node, deadline, |args, _remote, _until| {
                    assert!(args.iter().any(|a| a == "BatchMode=yes"), "{args:?}");
                    assert!(
                        args.iter().any(|a| a == "StrictHostKeyChecking=yes"),
                        "{args:?}"
                    );
                    assert!(
                        args.iter()
                            .any(|a| a == "GlobalKnownHostsFile=/etc/ssh/ssh_known_hosts"),
                        "{args:?}"
                    );
                    assert!(
                        !args.iter().any(|a| a.contains("StrictHostKeyChecking=no")),
                        "{args:?}"
                    );
                    let port: u16 = at_of(args, "-p").unwrap().parse().unwrap();
                    seen_ports.lock().unwrap().push(port);
                    if port == primary {
                        Ok(fake_output(
                            255,
                            b"",
                            format!(
                                "u@{peer_addr}: Permission denied (publickey,password,keyboard-interactive).\n"
                            )
                            .as_bytes(),
                        ))
                    } else if port == standard {
                        Ok(fake_output(0, inventory_json.as_bytes(), b""))
                    } else {
                        panic!("unexpected port {port}");
                    }
                })
            },
        );

        assert_eq!(*seen_ports.lock().unwrap(), vec![primary, standard]);
        assert_eq!(nodes.len(), 1);
        let discovered = &nodes[0];
        assert!(discovered.error.is_none(), "{:?}", discovered.error);
        assert_eq!(discovered.ssh_port, Some(standard));
        assert_eq!(discovered.sessions.len(), 1);
        assert_eq!(discovered.sessions[0].name, "mios");

        // Selection serialization (portal_selection -> exec) preserves the resolved ssh_port.
        let selection = Selection {
            choice: Choice::Attach {
                node: 0,
                session: "mios".into(),
            },
            nodes: nodes.clone(),
        };
        let roundtrip: Selection =
            serde_json::from_slice(&serde_json::to_vec(&selection).unwrap()).unwrap();
        assert_eq!(roundtrip.nodes[0].ssh_port, Some(standard));

        // Attach, AttachSocket, New, SshShell, and pairing all dial the verified fallback port
        // with strict host-key checking intact.
        for choice in [
            Choice::Attach {
                node: 0,
                session: "mios".into(),
            },
            Choice::AttachSocket {
                node: 0,
                socket: "/run/user/1000/owned/tmux.sock".into(),
                session: "$1".into(),
            },
            Choice::New { node: 0 },
            Choice::SshShell { node: 0 },
        ] {
            let cmd = remote_exec_command(&choice, &roundtrip.nodes, &c).unwrap();
            assert_eq!(cmd.get_program(), "ssh");
            let args = cmd_args(&cmd);
            assert_eq!(
                at_of(&args, "-p").as_deref(),
                Some(standard.to_string().as_str())
            );
            assert!(args.iter().any(|a| a == "BatchMode=yes"), "{args:?}");
            assert!(
                args.iter().any(|a| a == "StrictHostKeyChecking=yes"),
                "{args:?}"
            );
            assert!(
                !args.iter().any(|a| a.contains("StrictHostKeyChecking=no")),
                "{args:?}"
            );
        }
        let pair = pair_command(&c, &roundtrip.nodes[0], "4321", None, None).unwrap();
        let pair_args = cmd_args(&pair);
        assert_eq!(
            at_of(&pair_args, "-p").as_deref(),
            Some(standard.to_string().as_str())
        );
        assert!(pair_args.iter().any(|a| a == "StrictHostKeyChecking=yes"));
    }

    /// Failed host-key trust fails closed on both primary and fallback ports:
    /// - Untrusted or changed host key on the primary port never falls back to port 22.
    /// - Failed trust on the fallback port surfaces verbatim and never succeeds.
    /// - Auth denial on primary + connection refused on fallback preserves the auth error.
    /// - Primary port success never touches the fallback port and keeps `ssh_port = None`.
    #[test]
    fn failed_host_key_trust_never_falls_back_or_weakens_strict_checking() {
        let mut c = remote_cfg();
        c.ssh_port = doc_port("ssh");
        c.guest_ssh_port = u16::try_from(doc_port("ssh_wsl")).ok();
        let primary = u16::try_from(c.ssh_port).unwrap();
        let standard = c.guest_ssh_port.unwrap();
        let f = Fleet::new();
        let node = f.host(&f.name("blade", 2), 2, &["blade"]);

        // A remote program's exit or a local file error is not an SSH transport failure.
        for (code, diagnostic) in [
            (126, "inventory: Permission denied"),
            (1, "tmux: Connection refused"),
            (255, "Load key /home/u/.ssh/id: Permission denied"),
            (255, "banner: connection refused by policy"),
        ] {
            let _ = remote_sessions_with(
                &c,
                &node,
                Instant::now() + Duration::from_secs(5),
                |args, _, _| {
                    assert_eq!(at_of(args, "-p").unwrap(), primary.to_string());
                    Ok(fake_output(code, b"", diagnostic.as_bytes()))
                },
            )
            .err()
            .expect("non-transport error");
        }

        // 1. Unknown host key under StrictHostKeyChecking=yes on primary: fail closed, no retry.
        for trust_stderr in [
            "No ED25519 host key is known for [100.64.0.2]:8100 and you have requested strict checking.\nHost key verification failed.\n",
            "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nOffending ED25519 key in /home/u/.ssh/known_hosts:1\nHost key verification failed.\n",
        ] {
            let attempts = std::sync::Mutex::new(Vec::new());
            let err = remote_sessions_with(
                &c,
                &node,
                Instant::now() + Duration::from_secs(5),
                |args, _, _| {
                    let port: u16 = at_of(args, "-p").unwrap().parse().unwrap();
                    attempts.lock().unwrap().push(port);
                    Ok(fake_output(255, b"", trust_stderr.as_bytes()))
                },
            )
            .err()
            .expect("host-key trust failure must return Err");
            assert_eq!(
                *attempts.lock().unwrap(),
                vec![primary],
                "failed host-key trust on primary must never retry on another port"
            );
            assert!(err.contains("Host key verification failed"), "{err}");
        }

        // 2. Auth denied on primary, then host-key trust failure on fallback: fail closed and
        // surface the trust error verbatim (never hidden or weakened).
        let attempts = std::sync::Mutex::new(Vec::new());
        let err = remote_sessions_with(
            &c,
            &node,
            Instant::now() + Duration::from_secs(5),
            |args, _, _| {
                let port: u16 = at_of(args, "-p").unwrap().parse().unwrap();
                attempts.lock().unwrap().push(port);
                if port == primary {
                    Ok(fake_output(
                        255,
                        b"",
                        b"u@100.64.0.2: Permission denied (publickey).\n",
                    ))
                } else {
                    Ok(fake_output(
                        255,
                        b"",
                        b"No ED25519 host key is known for 100.64.0.2 and you have requested strict checking.\nHost key verification failed.\n",
                    ))
                }
            },
        )
        .err()
        .expect("fallback host-key failure must fail closed");
        assert_eq!(*attempts.lock().unwrap(), vec![primary, standard]);
        assert!(err.contains("Host key verification failed"), "{err}");

        // 3. Auth denied on primary, fallback port refused: keep the informative auth denial.
        let err = remote_sessions_with(
            &c,
            &node,
            Instant::now() + Duration::from_secs(5),
            |args, _, _| {
                let port: u16 = at_of(args, "-p").unwrap().parse().unwrap();
                if port == primary {
                    Ok(fake_output(
                        255,
                        b"",
                        b"u@100.64.0.2: Permission denied (publickey).\n",
                    ))
                } else {
                    Ok(fake_output(
                        255,
                        b"",
                        b"ssh: connect to host 100.64.0.2 port 22: Connection refused\n",
                    ))
                }
            },
        )
        .err()
        .expect("both ports failed");
        assert!(err.contains("Permission denied"), "{err}");

        // 4. Primary port succeeds: fallback is never touched and ssh_port stays None.
        let attempts = std::sync::Mutex::new(Vec::new());
        let inv = remote_sessions_with(
            &c,
            &node,
            Instant::now() + Duration::from_secs(5),
            |args, _, _| {
                let port: u16 = at_of(args, "-p").unwrap().parse().unwrap();
                attempts.lock().unwrap().push(port);
                Ok(fake_output(
                    0,
                    br#"{"nodes":[{"name":"blade-2","local":true,"online":true,"sessions":[]}]}"#,
                    b"",
                ))
            },
        )
        .unwrap();
        assert_eq!(*attempts.lock().unwrap(), vec![primary]);
        assert_eq!(inv.ssh_port, None);
    }

    #[test]
    fn pinned_peer_ports_never_fall_back_to_standard_ssh_port() {
        let mut c = remote_cfg();
        c.ssh_port = doc_port("ssh");
        c.guest_ssh_port = u16::try_from(doc_port("ssh_wsl")).ok();
        let standard = c.guest_ssh_port.unwrap();
        c.peers = vec![PeerConfig {
            node: "custom-peer".into(),
            ssh_port: Some(2222),
            ..PeerConfig::default()
        }];
        let custom = peer("custom-peer");
        assert_eq!(candidate_ssh_ports(&c, &custom), vec![2222]);

        let mut wsl_guest = peer("win-dev");
        wsl_guest.ssh_port = Some(standard);
        assert_eq!(candidate_ssh_ports(&c, &wsl_guest), vec![standard]);

        // Unconfigured native peer gets [primary, standard] deduplicated.
        let unconfigured = peer("blade-peer");
        assert_eq!(
            candidate_ssh_ports(&c, &unconfigured),
            vec![u16::try_from(c.ssh_port).unwrap(), standard]
        );
        c.ssh_port = i64::from(standard);
        assert_eq!(candidate_ssh_ports(&c, &unconfigured), vec![standard]);
    }

    /// Verify duplicate X570 / Windows+WSL guest alias handling:
    /// - Default discovery yields one Windows host + one nested WSL guest (two distinct OSes).
    /// - Explicit `[[terminal.sessions.peers]]` routes targeting the guest (by node name, by
    ///   custom label, without an address, or by matching address+port) bind once instead of
    ///   duplicating or dropping the WSL guest alias.
    #[test]
    fn windows_host_and_wsl_guest_aliases_do_not_duplicate_when_configured_in_peers() {
        let f = Fleet::new();
        let win = f.name("windows", 1);
        let guest_name = f.guest(&win);
        let addr = f.address(2);
        let status = serde_json::json!({
            "Peer": {
                "p": f.peer(&win, 2, "windows", true, &[f.tag("dev")])
            }
        });
        let status_bytes = status.to_string().into_bytes();

        // 1. Explicit guest route with a custom label AND static address: replaces synthesized
        //    guest instead of emitting both `<host>-dev` and `<label>`.
        let mut c = remote_cfg();
        c.peers = vec![PeerConfig {
            node: guest_name.clone(),
            label: Some(format!("{win} · MiOS-DEV")),
            address: Some(addr.clone()),
            ssh_user: Some("user".into()),
            ssh_port: c.guest_ssh_port,
            ..PeerConfig::default()
        }];
        let candidates = collect_tailscale_candidates(&c, &status_bytes);
        let dev_nodes: Vec<&Node> = candidates
            .iter()
            .map(|(n, _)| n)
            .filter(|n| n.roles.contains(&"dev".to_owned()))
            .collect();
        assert_eq!(
            dev_nodes.len(),
            1,
            "must not emit duplicate WSL guest aliases: {:?}",
            candidates.iter().map(|(n, _)| &n.name).collect::<Vec<_>>()
        );
        assert_eq!(dev_nodes[0].name, format!("{win} · MiOS-DEV"));
        assert_eq!(dev_nodes[0].parent.as_deref(), Some(win.as_str()));
        assert_eq!(dev_nodes[0].ssh_port, c.guest_ssh_port);

        // 2. Explicit guest route WITHOUT address (e.g. overriding ssh_user only): keeps the
        //    nested WSL guest with the Windows host's tailnet address instead of dropping it.
        let mut c = remote_cfg();
        c.peers = vec![PeerConfig {
            node: guest_name.clone(),
            ssh_user: Some("operator".into()),
            ..PeerConfig::default()
        }];
        let candidates = collect_tailscale_candidates(&c, &status_bytes);
        let dev_nodes: Vec<&Node> = candidates
            .iter()
            .map(|(n, _)| n)
            .filter(|n| n.roles.contains(&"dev".to_owned()))
            .collect();
        assert_eq!(dev_nodes.len(), 1);
        assert_eq!(dev_nodes[0].name, guest_name);
        assert_eq!(dev_nodes[0].address, addr);
        assert_eq!(dev_nodes[0].ssh_port, c.guest_ssh_port);

        // 3. Explicit two-route Windows+WSL host config PLUS a stray static guest alias on the
        //    same (address, ssh_wsl, Native) endpoint: deduplicated to one dev + one windows.
        let mut c = remote_cfg();
        c.peers = vec![
            PeerConfig {
                node: win.clone(),
                label: Some(format!("{win} · MiOS-DEV")),
                ssh_port: c.guest_ssh_port,
                ..PeerConfig::default()
            },
            PeerConfig {
                node: win.clone(),
                label: Some(format!("{win} · Windows")),
                ssh_port: u16::try_from(doc_port("ssh")).ok(),
                backend: PeerBackend::NativeWindows,
                ..PeerConfig::default()
            },
            PeerConfig {
                node: "guest-hostname-alias".into(),
                address: Some(addr.clone()),
                ssh_port: c.guest_ssh_port,
                ..PeerConfig::default()
            },
        ];
        let candidates = collect_tailscale_candidates(&c, &status_bytes);
        let names: Vec<&str> = candidates.iter().map(|(n, _)| n.name.as_str()).collect();
        assert_eq!(
            names.len(),
            2,
            "stray static alias for same address+port+backend must not duplicate: {names:?}"
        );
        assert!(names.contains(&format!("{win} · MiOS-DEV").as_str()));
        assert!(names.contains(&format!("{win} · Windows").as_str()));
    }
}
