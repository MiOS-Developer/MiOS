// AI-hint: Root helper around a GameMode session: once a game window is mapped it writes an overlay of the peer endpoints that answer 2xx, stops heavy non-protected units, tunes oom_score_adj and reclaims RAM, and it undoes it all when the last game process is gone.
// AI-related: usr/share/mios/mios.toml [gaming.offload], etc/gamemode.ini, usr/libexec/mios/mios-gamemode, usr/libexec/mios/mios-gamemode-watch
use crate::support::{http, quiet_pipe, run, Json, Outcome};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-gamemode-helper", main)];

const USAGE: &str = "usage: mios-gamemode-helper [-h] [--root ROOT] [--proc-root PROC_ROOT] [--state-dir STATE_DIR] [--overlay-path OVERLAY_PATH] [--mesh-lanes-path MESH_LANES_PATH] [--systemctl SYSTEMCTL] [--game-pid GAME_PID] [--dry-run] {start,end}";
const AGENT: &str = "mios-gamemode-helper/1";
const COMMAND_LIMIT: Duration = Duration::from_secs(15);
/// Holds each user's runtime directory, where mios-gamemode-watch puts its stamp.
const USER_RUNTIME: &str = "/run/user";

/// Units that must keep running whatever the configuration asks.
const PROTECTED: &str = "mios-k3s mios-k3s-cluster-config mios-system-pod mios-gamemode-start mios-gamemode-end systemd-journald systemd-logind dbus dbus-broker polkit firewalld";
/// As above, together with their `-suffix` and `@instance` units.
const PROTECTED_STEMS: &str = "k3s tailscaled sshd NetworkManager mios-login-db mios-pgvector mios-agent-pipe greetd mios-inputd pipewire wireplumber mios-shell mios-framerate";

/// Used for the keys no `[gaming.offload]` layer sets.
const DEFAULTS: &str = r#"
enabled = true
overlay_path = "/etc/mios/mios.d/98-gamemode-offload.toml"
mesh_lanes_path = "/etc/mios/mios.d/67-mesh-lanes.toml"
state_dir = "/run/mios-power"
active_marker = "/run/mios-power/gamemode.active"
paused_units_file = "/run/mios-power/gamemode-paused-units.json"
status_file = "/run/mios-power/gamemode-status.json"
placed_stamp = "/run/mios-power/gamemode.placed"
require_placement = true
zram_pressure_swap_free_frac = 0.15
probe_timeout_s = 1.5
drop_caches = true
compact_memory = true
game_oom_score_adj = -500
bg_oom_score_adj = 300
bg_process_names = ["opencode.exe", "codex", "gnome-software"]
quiesce_system_units = [
    "mios-cpu-node.service", "mios-llm-igpu.service", "mios-llm-light.service",
    "mios-searxng.service", "mios-webtools-crawl4ai.service",
    "mios-webtools-firecrawl-api.service", "mios-webtools-firecrawl-worker.service",
    "mios-webtools-redis.service", "mios-whisper.service", "mios-piper.service",
    "mios-guacamole.service", "mios-guacd.service", "mios-forge.service",
    "mios-agents.service", "hermes-dashboard.service",
    "mios-hermes-browser.service", "mios-otelcol.service",
]
"#;

type Rows = Vec<(String, Json)>;

struct Args {
    start: bool,
    dry_run: bool,
    game_pids: HashSet<i64>,
    root: PathBuf,
    proc_root: PathBuf,
    systemctl: String,
    /// The configuration keys the command line replaces.
    set: toml::Table,
}

fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut args = Args {
        start: false,
        dry_run: false,
        game_pids: HashSet::new(),
        root: "/".into(),
        proc_root: "/proc".into(),
        systemctl: "/usr/bin/systemctl".into(),
        set: toml::Table::new(),
    };
    let mut action = None;
    let mut rest = argv.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--dry-run" => args.dry_run = true,
            "start" | "end" if action.is_none() => action = Some(arg == "start"),
            _ if !arg.starts_with('-') && action.is_none() => {
                return Err(format!(
                    "argument action: invalid choice: '{arg}' (choose from start, end)"
                ));
            }
            _ => {
                let (name, inline) = arg
                    .split_once('=')
                    .map_or((arg.as_str(), None), |(n, v)| (n, Some(v)));
                let mut value = || {
                    inline
                        .or_else(|| {
                            let next = rest.next()?.as_str();
                            (!next.starts_with('-') || next.parse::<f64>().is_ok()).then_some(next)
                        })
                        .ok_or_else(|| format!("argument {name}: expected one argument"))
                };
                match name {
                    "--root" => args.root = value()?.into(),
                    "--proc-root" => args.proc_root = value()?.into(),
                    "--systemctl" => args.systemctl = value()?.into(),
                    "--state-dir" | "--overlay-path" | "--mesh-lanes-path" => {
                        let key = name[2..].replace('-', "_");
                        args.set.insert(key, value()?.into());
                    }
                    "--game-pid" => {
                        let value = value()?;
                        let pid = value.trim().parse();
                        args.game_pids.insert(pid.map_err(|_| {
                            format!("argument --game-pid: invalid int value: '{value}'")
                        })?);
                    }
                    _ => return Err(format!("unrecognized arguments: {arg}")),
                }
            }
        }
    }
    args.start = action.ok_or("the following arguments are required: action")?;
    Ok(args)
}

struct Config(toml::Table);

impl Config {
    /// Vendor then host `[gaming.offload]` under --root, whole keys replaced, then the command line.
    fn load(args: &Args) -> Outcome<Config> {
        let mut cfg: toml::Table = toml::from_str(DEFAULTS)?;
        for rel in ["usr/share/mios/mios.toml", "etc/mios/mios.toml"] {
            let doc = load_toml(&args.root.join(rel))?;
            let section = doc.get("gaming").and_then(|g| g.get("offload"));
            if let Some(section) = section.and_then(toml::Value::as_table) {
                cfg.extend(section.clone());
            }
        }
        for (key, value) in &args.set {
            let Some(value) = value.as_str().filter(|value| !value.is_empty()) else {
                continue;
            };
            cfg.insert(key.clone(), value.into());
            if key == "state_dir" {
                for (key, file) in [
                    ("active_marker", "gamemode.active"),
                    ("paused_units_file", "gamemode-paused-units.json"),
                    ("status_file", "gamemode-status.json"),
                    ("placed_stamp", "gamemode.placed"),
                ] {
                    cfg.insert(key.into(), format!("{value}/{file}").into());
                }
            }
        }
        Ok(Config(cfg))
    }
    fn path(&self, key: &str) -> Outcome<PathBuf> {
        let text = self.0.get(key).and_then(toml::Value::as_str);
        let text = text.ok_or_else(|| format!("[gaming.offload] {key} is not a path"))?;
        // Through components() so doubled and trailing slashes go, as in the paths Python reported.
        Ok(Path::new(text).components().collect())
    }
    fn number(&self, key: &str) -> Outcome<f64> {
        match self.0.get(key) {
            Some(toml::Value::Integer(value)) => Some(*value as f64),
            Some(toml::Value::Float(value)) => Some(*value),
            Some(toml::Value::String(value)) => value.trim().parse().ok(),
            _ => None,
        }
        .ok_or_else(|| format!("[gaming.offload] {key} is not a number").into())
    }
    fn on(&self, key: &str) -> bool {
        match self.0.get(key) {
            Some(toml::Value::Boolean(value)) => *value,
            Some(toml::Value::Integer(value)) => *value != 0,
            Some(toml::Value::String(value)) => !value.is_empty(),
            _ => true,
        }
    }
    fn strings(&self, key: &str) -> impl Iterator<Item = &str> {
        let rows = self.0.get(key).and_then(toml::Value::as_array);
        rows.into_iter().flatten().filter_map(toml::Value::as_str)
    }
}

/// Empty when the file is missing or malformed; one that is not UTF-8 is an error.
fn load_toml(path: &Path) -> Outcome<toml::Table> {
    let text = String::from_utf8(fs::read(path).unwrap_or_default())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(toml::from_str(&text).unwrap_or_default())
}

fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn is_protected_unit(unit: &str) -> bool {
    let stem = unit.trim();
    let stem = stem.strip_suffix(".service").unwrap_or(stem);
    PROTECTED.split(' ').any(|name| name == stem)
        || PROTECTED_STEMS.split(' ').any(|name| {
            stem.strip_prefix(name)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '@']))
        })
}

fn is_valid_unit(unit: &str) -> bool {
    unit.ends_with(".service")
        && unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@_.:-".contains(&b))
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn texts<S: AsRef<str>>(rows: &[S]) -> Json {
    Json::List(rows.iter().map(|row| text(row.as_ref())).collect())
}

fn ints(rows: impl IntoIterator<Item = i64>) -> Json {
    Json::List(rows.into_iter().map(Json::Int).collect())
}

fn rows<const N: usize>(pairs: [(&str, Json); N]) -> Rows {
    pairs.map(|(key, value)| (key.to_owned(), value)).into()
}

fn set(rows: &mut Rows, key: &str, value: Json) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.into(), value)),
    }
}

fn items<'a>(rows: &'a Rows, key: &str) -> &'a [Json] {
    match rows.iter().find(|row| row.0 == key) {
        Some((_, Json::List(list))) => list,
        _ => &[],
    }
}

/// The object in a state file; empty when the file is missing or damaged.
fn read_state(path: &Path) -> Rows {
    let text = fs::read_to_string(path).unwrap_or_default();
    match Json::parse(&text) {
        Ok(Json::Dict(rows)) => rows,
        _ => Vec::new(),
    }
}

fn write_state(path: &Path, rows: Rows) -> Outcome<()> {
    write_atomic(path, &(Json::Dict(rows).pretty(2, false, true) + "\n"))
}

fn write_marker(path: &Path, started_at: Json) -> Outcome<()> {
    let marker = Json::Dict(rows([
        ("active", Json::Bool(true)),
        ("started_at", started_at),
    ]));
    write_atomic(path, &(marker.dumps(false, true) + "\n"))
}

fn write_atomic(path: &Path, text: &str) -> Outcome<()> {
    let put = || {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let tmp = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
        fs::write(&tmp, text)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644))?;
        fs::rename(&tmp, path)
    };
    put().map_err(|e: std::io::Error| format!("{}: {e}", path.display()).into())
}

fn remove_if_file(path: &Path) -> Outcome<()> {
    if path.is_file() {
        fs::remove_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn read_lossy(path: PathBuf) -> std::io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

/// Fields of /proc/meminfo in KiB; 0 when unknown.
fn meminfo<const N: usize>(proc_root: &Path, keys: [&str; N]) -> [i64; N] {
    let info = read_lossy(proc_root.join("meminfo")).unwrap_or_default();
    keys.map(|key| {
        info.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|row| row.0 == key)
            .and_then(|row| row.1.split_whitespace().next()?.parse().ok())
            .unwrap_or(0)
    })
}

/// Dropping caches would only push more pages into a zram swap that is nearly full.
fn zram_under_pressure(cfg: &Config, proc_root: &Path) -> Outcome<bool> {
    let [total, free] = meminfo(proc_root, ["SwapTotal", "SwapFree"]);
    Ok(total > 0 && (free as f64 / total as f64) < cfg.number("zram_pressure_swap_free_frac")?)
}

/// `work` over `items` on at most eight threads, results in order.
fn parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        while let Some((index, item)) = {
            let index = next.fetch_add(1, Ordering::Relaxed);
            items.get(index).map(|item| (index, item))
        } {
            done.push((index, work(item)));
        }
        done
    };
    let mut done: Vec<_> = std::thread::scope(|scope| {
        let pool: Vec<_> = (0..items.len().min(8))
            .map(|_| scope.spawn(worker))
            .collect();
        pool.into_iter()
            .flat_map(|thread| thread.join().unwrap_or_default())
            .collect()
    });
    done.sort_by_key(|row| row.0);
    done.into_iter().map(|row| row.1).collect()
}

struct Peer {
    kind: &'static str,
    name: String,
    host: String,
    port: u16,
    url: String,
    /// The lane's own table, for a node.
    node: toml::Table,
}

/// GET without reading the body: a slow page behind a good status is still healthy.
fn probe(url: &str, timeout: Duration) -> Outcome<u16> {
    // curl reads a limit of 0.000 as no limit at all.
    if timeout < Duration::from_millis(1) {
        return Err("timed out".into());
    }
    if url.starts_with("https:") {
        return Ok(http("GET", url, &[("User-Agent", AGENT)], None, timeout)?.status);
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .max_redirects_will_error(false)
        .user_agent(AGENT)
        .build()
        .into();
    Ok(agent.get(url).call()?.status().as_u16())
}

fn bracketed(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.into()
    }
}

/// Scheme, bare host and port of an endpoint that names all three.
fn endpoint_parts(endpoint: &str) -> Option<(String, String, u16)> {
    // Only the part before the path counts: the probe replaces the path, whatever it holds.
    let (scheme, rest) = endpoint.trim().split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let uri: ureq::http::Uri = format!("{scheme}://{authority}").parse().ok()?;
    let scheme = uri.scheme_str()?.to_lowercase();
    let host = uri.host()?.trim_matches(['[', ']']).to_lowercase();
    let port = uri.port_u16().filter(|port| *port != 0)?;
    (matches!(scheme.as_str(), "http" | "https") && !host.is_empty())
        .then_some((scheme, host, port))
}

fn peers(cfg: &Config, root: &Path) -> Outcome<Vec<Peer>> {
    // join() keeps an absolute path as it is.
    let mesh = load_toml(&root.join(cfg.path("mesh_lanes_path")?))?;
    let mut nodes: Vec<_> = mesh
        .get("nodes")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .collect();
    nodes.sort_by_key(|row| row.0);

    let mut peers: Vec<Peer> = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    for (name, node) in nodes {
        let endpoint = node.get("endpoint").and_then(toml::Value::as_str);
        let (Some(node), Some((scheme, host, port))) =
            (node.as_table(), endpoint.and_then(endpoint_parts))
        else {
            continue;
        };
        if !hosts.contains(&host) {
            hosts.push(host.clone());
        }
        peers.push(Peer {
            kind: "node",
            name: name.clone(),
            url: format!("{scheme}://{}:{port}/health", bracketed(&host)),
            host,
            port,
            node: node.clone(),
        });
    }
    for host in cfg.strings("extra_peer_hosts") {
        if !host.is_empty() && !hosts.iter().any(|known| known == host) {
            hosts.push(host.into());
        }
    }
    hosts.retain(|host| !["127.0.0.1", "::1", "localhost"].contains(&host.as_str()));
    for host in hosts {
        for (kind, port, path) in [("ai_pipe", 8700, "/health"), ("searxng", 8800, "/")] {
            let url = format!("http://{}:{port}{path}", bracketed(&host));
            if !peers.iter().any(|peer| peer.url == url) {
                peers.push(Peer {
                    kind,
                    name: format!("{kind}-{host}"),
                    host: host.clone(),
                    port,
                    url,
                    node: toml::Table::new(),
                });
            }
        }
    }
    Ok(peers)
}

/// The report row of every peer, and the peers that answered 2xx.
fn probe_peers(cfg: &Config, root: &Path) -> Outcome<(Vec<Json>, Vec<Peer>)> {
    let peers = peers(cfg, root)?;
    // A limit that is no duration fails the probes, not the session.
    let timeout = Duration::try_from_secs_f64(cfg.number("probe_timeout_s")?).unwrap_or_default();
    let answers = parallel(&peers, |peer| probe(&peer.url, timeout));
    let (mut report, mut healthy) = (Vec::new(), Vec::new());
    for (peer, answer) in peers.into_iter().zip(answers) {
        let ok = matches!(answer, Ok(200..=299));
        let (status, error) = match answer {
            Ok(code) if ok => (Json::Int(code.into()), Json::Null),
            Ok(code) => (Json::Int(code.into()), text(format!("HTTP {code}"))),
            Err(error) => (Json::Null, text(error.to_string())),
        };
        report.push(Json::Dict(rows([
            ("kind", text(peer.kind)),
            ("name", text(&peer.name)),
            ("host", text(&peer.host)),
            ("port", Json::Int(peer.port.into())),
            ("probe_url", text(&peer.url)),
            ("url", text(&peer.url)),
            ("status", status),
            ("ok", Json::Bool(ok)),
            ("error", error),
        ])));
        if ok {
            healthy.push(peer);
        }
    }
    Ok((report, healthy))
}

fn render_overlay(healthy: &[Peer]) -> Option<String> {
    if healthy.is_empty() {
        return None;
    }
    // A JSON string is also a TOML basic string.
    let quoted = |value: &str| text(value).dumps(false, true);
    let first = |kind: &str| {
        let peer = healthy.iter().find(|peer| peer.kind == kind)?;
        Some(format!("http://{}:{}", bracketed(&peer.host), peer.port))
    };
    let mut out = String::from(
        "# Managed by mios-gamemode-helper (SSOT: [gaming.offload]).\n\
         # Contains ONLY peer endpoints verified HTTP 2xx at GameMode start.\n\
         # Removed automatically on GameMode end.\n",
    );
    if let Some(base) = first("ai_pipe") {
        let endpoint = quoted(&format!("{base}/v1"));
        out += &format!("\n[ai]\nendpoint = {endpoint}\n");
    }
    if let Some(base) = first("searxng") {
        let endpoint = quoted(&format!("{base}/"));
        out += &format!("\n[search]\nendpoint = {endpoint}\n");
        out += &format!("\n[urls]\nsearxng = {}\n", quoted(&base));
    }
    for peer in healthy.iter().filter(|peer| peer.kind == "node") {
        let bare = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        if !peer.name.is_empty() && peer.name.bytes().all(bare) {
            out += &format!("\n[nodes.{}]\n", peer.name);
        } else {
            out += &format!("\n[nodes.{}]\n", quoted(&peer.name));
        }
        for key in [
            "endpoint", "model", "lane", "api", "blade", "sub_lane", "role",
        ] {
            if let Some(value) = peer.node.get(key).and_then(toml::Value::as_str) {
                out += &format!("{key} = {}\n", quoted(value));
            }
        }
        out += "health_gate = true\n";
    }
    Some(out)
}

/// The unit's paused-units record, or None when systemd has no usable unit of that name.
fn unit_state(systemctl: &str, unit: &str) -> Outcome<Option<Rows>> {
    let show = "show -p LoadState -p ActiveState -p SubState";
    let mut argv = vec![systemctl];
    argv.extend(show.split(' ').chain([unit]));
    let done = run(&argv, None, Some(COMMAND_LIMIT)).map_err(|e| format!("{systemctl}: {e}"))?;
    if done.timed_out {
        return Err(format!("{systemctl} show {unit}: timed out").into());
    }
    let shown = String::from_utf8_lossy(&done.stdout);
    let field = |key: &str| {
        let mut lines = shown.lines().filter_map(|line| line.split_once('='));
        lines
            .find(|row| row.0 == key)
            .map_or("", |row| row.1.trim())
    };
    let load = field("LoadState");
    if done.code != 0 || matches!(load, "not-found" | "masked" | "") {
        return Ok(None);
    }
    Ok(Some(rows([
        ("unit", text(unit)),
        ("load_state", text(load)),
        ("active_state", text(field("ActiveState"))),
        ("sub_state", text(field("SubState"))),
    ])))
}

/// `systemctl VERB` for each unit; the units it succeeded for.
fn change_units(systemctl: &str, verb: &str, units: &[String]) -> Outcome<Vec<String>> {
    let done = parallel(units, |unit| {
        run(&[systemctl, verb, unit], None, Some(COMMAND_LIMIT))
            .map(|done| done.code == 0 && !done.timed_out)
    });
    let mut changed = Vec::new();
    for (unit, ok) in units.iter().zip(done) {
        if ok.map_err(|e| format!("{systemctl}: {e}"))? {
            changed.push(unit.clone());
        }
    }
    Ok(changed)
}

/// Field 22 of /proc/PID/stat, which tells a reused pid from the original.
fn start_time(proc_dir: &Path) -> Json {
    let stat = read_lossy(proc_dir.join("stat")).unwrap_or_default();
    stat.rsplit_once(')')
        .and_then(|(_, fields)| fields.split_whitespace().nth(19))
        .map_or(Json::Null, text)
}

fn write_oom_adj(proc_dir: &Path, value: i64, dry_run: bool) -> bool {
    dry_run || fs::write(proc_dir.join("oom_score_adj"), format!("{value}\n")).is_ok()
}

/// Pids of the games and of the configured background hogs, each in order; chat apps are in neither.
fn classify(
    cfg: &Config,
    proc_root: &Path,
    named: &HashSet<i64>,
) -> (BTreeSet<i64>, BTreeSet<i64>) {
    let lower =
        |key: &str| -> HashSet<String> { cfg.strings(key).map(str::to_lowercase).collect() };
    let (background, preserved) = (lower("bg_process_names"), lower("preserved_process_names"));
    let chat = |name: &str| {
        !name.is_empty()
            && (preserved.contains(name)
                || ["vesktop", "com.openai.chat"].contains(&name)
                || name.starts_with("discord")
                || name.starts_with("chatgpt"))
    };
    let (mut games, mut hogs) = (BTreeSet::new(), BTreeSet::new());
    for entry in fs::read_dir(proc_root).into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .filter(|name| name.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let read = |name: &str| read_lossy(entry.path().join(name));
        let (Ok(comm), Ok(cgroup), Ok(cmdline)) = (read("comm"), read("cgroup"), read("cmdline"))
        else {
            continue;
        };
        let (comm, comm_lower) = (comm.trim(), comm.trim().to_lowercase());
        let argv0 = cmdline.split('\0').next().unwrap_or_default();
        let argv0 = argv0.rsplit('/').next().unwrap_or_default().to_lowercase();
        if chat(&comm_lower) || chat(&argv0) {
            continue;
        }
        let windows_game = || {
            let line = cmdline.to_lowercase();
            comm_lower.ends_with(".exe")
                && (line.contains("proton")
                    || line.contains("wine")
                    || comm_lower.contains("forza"))
        };
        if named.contains(&pid)
            || cgroup.contains("app-steam-app")
            || comm == "gamescope"
            || cmdline.contains("steam_app_")
            || cmdline.contains("steamapps/common/")
            || windows_game()
        {
            games.insert(pid);
        } else if background.contains(&comm_lower) || background.contains(&argv0) {
            hogs.insert(pid);
        }
    }
    (games, hogs)
}

/// The game pids adjusted, and a record of each adjusted background process to undo it by.
fn tune_oom_scores(cfg: &Config, args: &Args) -> Outcome<(BTreeSet<i64>, Vec<Json>)> {
    let game_adj = cfg.number("game_oom_score_adj")? as i64;
    let hog_adj = cfg.number("bg_oom_score_adj")? as i64;
    let (mut games, hogs) = classify(cfg, &args.proc_root, &args.game_pids);
    let dir = |pid: i64| args.proc_root.join(pid.to_string());
    games.retain(|pid| write_oom_adj(&dir(*pid), game_adj, args.dry_run));
    let mut records = Vec::new();
    for pid in hogs {
        let dir = dir(pid);
        let previous = read_lossy(dir.join("oom_score_adj"))
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0);
        let started = start_time(&dir);
        if write_oom_adj(&dir, hog_adj, args.dry_run) {
            records.push(Json::Dict(rows([
                ("pid", Json::Int(pid)),
                ("starttime", started),
                ("prev_adj", Json::Int(previous)),
            ])));
        }
    }
    Ok((games, records))
}

fn reclaim_memory(cfg: &Config, args: &Args) -> Outcome<Json> {
    let pressed = !args.dry_run && zram_under_pressure(cfg, &args.proc_root)?;
    let act = !args.dry_run && !pressed;
    if act {
        // SAFETY: sync() takes no arguments and cannot fail.
        unsafe { libc::sync() };
    }
    let put = |key: &str, value: &str| {
        let file = args.proc_root.join("sys/vm").join(key);
        Json::Bool(act && cfg.on(key) && fs::write(file, value).is_ok())
    };
    Ok(Json::Dict(rows([
        ("drop_caches", put("drop_caches", "3\n")),
        ("compact_memory", put("compact_memory", "1\n")),
        ("skipped_zram_pressure", Json::Bool(pressed)),
    ])))
}

/// Where a mapped game window is on record: the configured stamp, and for the live state directory each user's own.
fn placement_stamps(cfg: &Config, user_runtime: &Path) -> Vec<PathBuf> {
    let text = |key: &str| cfg.0.get(key).and_then(toml::Value::as_str).unwrap_or("");
    let configured = Some(text("placed_stamp")).filter(|path| !path.is_empty());
    let live = Path::new(text("state_dir")) == Path::new("/run/mios-power");
    let users = live.then(|| fs::read_dir(user_runtime));
    let users = users.into_iter().flatten().flatten().flatten();
    configured
        .map(PathBuf::from)
        .into_iter()
        .chain(users.map(|user| user.path().join("mios/gamemode.placed")))
        .collect()
}

/// The state files, with the session lock held until this is dropped.
struct Session {
    marker: PathBuf,
    paused: PathBuf,
    status: PathBuf,
    overlay: PathBuf,
    _lock: fs::File,
}

impl Session {
    fn open(cfg: &Config) -> Outcome<Session> {
        let dir = cfg.path("state_dir")?;
        let lock = fs::create_dir_all(&dir)
            .and_then(|()| {
                fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(dir.join(".lock"))
            })
            .and_then(|file| file.lock().map(|()| file))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Session {
            marker: cfg.path("active_marker")?,
            paused: cfg.path("paused_units_file")?,
            status: cfg.path("status_file")?,
            overlay: cfg.path("overlay_path")?,
            _lock: lock,
        })
    }
}

/// A second start only tunes processes that appeared since; the first record of paused units stands.
fn refresh(cfg: &Config, args: &Args, session: &Session) -> Outcome<()> {
    let mut paused = read_state(&session.paused);
    let (games, records) = tune_oom_scores(cfg, args)?;
    if !session.marker.is_file() {
        let started = paused.iter().find(|row| row.0 == "started_at");
        let started = started.map_or_else(|| text(now_iso()), |row| row.1.clone());
        write_marker(&session.marker, started)?;
    }
    let mut status = read_state(&session.status);
    status.retain(|row| !row.0.starts_with("pending_"));
    set(&mut status, "active", Json::Bool(true));
    set(&mut status, "refreshed_at", text(now_iso()));
    let known = items(&status, "oom_adjusted_game_pids").iter();
    let all: BTreeSet<i64> = known
        .filter_map(|pid| match pid {
            Json::Int(pid) => Some(*pid),
            _ => None,
        })
        .chain(games)
        .collect();
    set(&mut status, "oom_adjusted_game_pids", ints(all));

    let mut adjusted = items(&paused, "bg_adjusted").to_vec();
    let same = |a: &Json, b: &Json| {
        a.get("pid") == b.get("pid") && a.get("starttime") == b.get("starttime")
    };
    for record in records {
        if !adjusted.iter().any(|known| same(known, &record)) {
            adjusted.push(record);
        }
    }
    set(&mut paused, "bg_adjusted", Json::List(adjusted));
    write_state(&session.paused, paused)?;
    write_state(&session.status, status)
}

fn start(cfg: &Config, args: &Args) -> Outcome<()> {
    if !cfg.on("enabled") {
        return Ok(());
    }
    let session = Session::open(cfg)?;
    let placed = || {
        let stamps = placement_stamps(cfg, Path::new(USER_RUNTIME));
        stamps.iter().any(|stamp| stamp.is_file())
    };
    if cfg.on("require_placement") && !placed() {
        let waiting = rows([
            ("active", Json::Bool(false)),
            ("pending_placement", Json::Bool(true)),
            ("checked_at", text(now_iso())),
        ]);
        return write_state(&session.status, waiting);
    }
    if session.paused.is_file() {
        return refresh(cfg, args, &session);
    }
    let memory = || meminfo(&args.proc_root, ["MemAvailable", "SwapFree"]);
    let [mem_before, swap_before] = memory();
    let started_at = text(now_iso());
    write_marker(&session.marker, started_at.clone())?;

    let (probed, healthy) = probe_peers(cfg, &args.root)?;
    let overlay = render_overlay(&healthy);
    match &overlay {
        Some(overlay) => write_atomic(&session.overlay, overlay)?,
        None => remove_if_file(&session.overlay)?,
    }

    let (mut paused, mut to_stop, mut protected) = (Vec::new(), Vec::new(), Vec::new());
    for unit in cfg.strings("quiesce_system_units") {
        if !is_valid_unit(unit) {
            continue;
        }
        if is_protected_unit(unit) {
            protected.push(unit);
            continue;
        }
        let Some(state) = unit_state(&args.systemctl, unit)?.map(Json::Dict) else {
            continue;
        };
        let active = state.get("active_state").and_then(Json::as_str);
        if matches!(active, Some("active" | "activating" | "reloading")) {
            paused.push(state);
            to_stop.push(unit.to_owned());
        }
    }

    let (games, records) = tune_oom_scores(cfg, args)?;
    let hogs: Vec<Json> = records
        .iter()
        .filter_map(|r| r.get("pid").cloned())
        .collect();
    // On disk before anything stops, so an interrupted start can still be undone.
    write_state(
        &session.paused,
        rows([
            ("started_at", started_at.clone()),
            ("units", Json::List(paused.clone())),
            ("bg_adjusted", Json::List(records)),
        ]),
    )?;
    let stopped = if args.dry_run {
        Vec::new()
    } else {
        change_units(&args.systemctl, "stop", &to_stop)?
    };

    let reclaim = reclaim_memory(cfg, args)?;
    let [mem_after, swap_after] = memory();
    let urls: Vec<&str> = healthy.iter().map(|peer| peer.url.as_str()).collect();
    write_state(
        &session.status,
        rows([
            ("active", Json::Bool(true)),
            ("started_at", started_at),
            ("dry_run", Json::Bool(args.dry_run)),
            ("mem_before_kib", Json::Int(mem_before)),
            ("mem_after_kib", Json::Int(mem_after)),
            ("mem_delta_kib", Json::Int(mem_after - mem_before)),
            ("swap_before_kib", Json::Int(swap_before)),
            ("swap_after_kib", Json::Int(swap_after)),
            ("swap_delta_kib", Json::Int(swap_after - swap_before)),
            ("probed_endpoints", Json::List(probed)),
            ("healthy_endpoints", texts(&urls)),
            ("overlay_path", text(session.overlay.to_string_lossy())),
            ("overlay_written", Json::Bool(overlay.is_some())),
            ("paused_units", Json::List(paused)),
            ("stopped_units", texts(&stopped)),
            ("skipped_protected", texts(&protected)),
            ("oom_adjusted_game_pids", ints(games)),
            ("oom_adjusted_bg_pids", Json::List(hogs)),
            ("reclaim", reclaim),
        ]),
    )
}

fn end(cfg: &Config, args: &Args) -> Outcome<()> {
    let session = Session::open(cfg)?;
    let (games, _) = classify(cfg, &args.proc_root, &HashSet::new());
    if !games.is_empty() {
        let mut status = read_state(&session.status);
        set(&mut status, "active", Json::Bool(session.marker.is_file()));
        set(&mut status, "pending_exit", Json::Bool(true));
        set(&mut status, "checked_at", text(now_iso()));
        return write_state(&session.status, status);
    }
    remove_if_file(&session.overlay)?;
    remove_if_file(&session.marker)?;
    for stamp in placement_stamps(cfg, Path::new(USER_RUNTIME)) {
        let _ = remove_if_file(&stamp);
    }

    let paused = read_state(&session.paused);
    let (mut to_restore, mut unhealthy, mut hogs) = (Vec::new(), Vec::new(), Vec::new());
    for state in items(&paused, "units") {
        let field = |key: &str| state.get(key).and_then(Json::as_str);
        let unit = field("unit").unwrap_or_default();
        if !is_valid_unit(unit) || is_protected_unit(unit) {
            continue;
        }
        if field("active_state") == Some("active") && field("sub_state") != Some("auto-restart") {
            to_restore.push(unit.to_owned());
        } else {
            unhealthy.push(unit);
        }
    }
    let restored = if args.dry_run {
        to_restore
    } else {
        change_units(&args.systemctl, "start", &to_restore)?
    };
    for record in items(&paused, "bg_adjusted") {
        let Some(Json::Int(pid)) = record.get("pid") else {
            continue;
        };
        let previous = match record.get("prev_adj") {
            Some(Json::Int(value)) => *value,
            _ => 0,
        };
        let dir = args.proc_root.join(pid.to_string());
        if dir.is_dir()
            && start_time(&dir) == *record.get("starttime").unwrap_or(&Json::Null)
            && write_oom_adj(&dir, previous, args.dry_run)
        {
            hogs.push(*pid);
        }
    }
    remove_if_file(&session.paused)?;

    let [mem, swap] = meminfo(&args.proc_root, ["MemAvailable", "SwapFree"]);
    let mut status = read_state(&session.status);
    status.retain(|row| !row.0.starts_with("pending_"));
    for (key, value) in rows([
        ("active", Json::Bool(false)),
        ("ended_at", text(now_iso())),
        ("overlay_written", Json::Bool(false)),
        ("restored_units", texts(&restored)),
        ("skipped_unhealthy_units", texts(&unhealthy)),
        ("restored_bg_pids", ints(hogs)),
        ("mem_after_end_kib", Json::Int(mem)),
        ("swap_after_end_kib", Json::Int(swap)),
    ]) {
        set(&mut status, &key, value);
    }
    write_state(&session.status, status)
}

fn main(argv: &[String]) -> i32 {
    if argv.iter().any(|arg| arg == "-h" || arg == "--help") {
        quiet_pipe();
        println!("{USAGE}\n\nMiOS GameMode offload & RAM helper");
        return 0;
    }
    let args = match parse_args(argv) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{USAGE}\nmios-gamemode-helper: error: {error}");
            return 2;
        }
    };
    let run = if args.start { start } else { end };
    let done = Config::load(&args).and_then(|cfg| run(&cfg, &args));
    if let Err(error) = &done {
        eprintln!("mios-gamemode-helper: {error}");
    }
    i32::from(done.is_err())
}

#[cfg(test)]
mod tests {
    use super::*;

    const STUB: &str = r#"#!/bin/sh
echo "$@" >> "$0.calls"
case "$*" in
show*whisper*) printf 'LoadState=loaded\nActiveState=active\nSubState=running\n' ;;
show*cpu*) printf 'LoadState=loaded\nActiveState=activating\nSubState=auto-restart\n' ;;
show*guacd*) printf 'LoadState=loaded\nActiveState=failed\nSubState=failed\n' ;;
show*) printf 'LoadState=not-found\nActiveState=inactive\nSubState=dead\n' ;;
esac
"#;
    const CONFIG: &str = r#"[gaming.offload]
quiesce_system_units = ["mios-whisper.service", "mios-cpu-node.service", "mios-guacd.service", "k3s.service", "a b.service"]"#;
    /// As the Python wrote it, after the start time.
    const PAUSED: &str = r#""units": [
    {
      "unit": "mios-whisper.service",
      "load_state": "loaded",
      "active_state": "active",
      "sub_state": "running"
    },
    {
      "unit": "mios-cpu-node.service",
      "load_state": "loaded",
      "active_state": "activating",
      "sub_state": "auto-restart"
    }
  ],
  "bg_adjusted": [
    {
      "pid": 22,
      "starttime": "225",
      "prev_adj": 17
    }
  ]
}
"#;

    /// A host in a directory: one game, one background process, three peers and a stub systemctl.
    #[test]
    fn a_gamemode_session_is_undone_at_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let read = |name: &str| fs::read_to_string(at(name)).unwrap();
        let put = |name: &str, text: &str| {
            fs::create_dir_all(at(name).parent().unwrap()).unwrap();
            fs::write(at(name), text).unwrap();
        };
        for (pid, comm, cgroup) in [
            ("11", "g", "app-steam-app7.scope"),
            ("22", "Codex", ""),
            // Started from Steam, but still a chat app.
            ("33", "Discord", "app-steam-app7.scope"),
            ("44", "chatgpt", ""),
        ] {
            let stat = format!("{pid} (a) b) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {pid}5 0 0");
            for (file, text) in [
                ("comm", format!("{comm}\n").as_str()),
                ("cgroup", cgroup),
                ("cmdline", "x\0"),
                ("oom_score_adj", "17\n"),
                ("stat", stat.as_str()),
            ] {
                put(&format!("proc/{pid}/{file}"), text);
            }
        }
        put("root/etc/mios/mios.toml", CONFIG);
        put(
            "proc/meminfo",
            "SwapTotal: 7000000 kB\nSwapFree: 500000 kB\n",
        );
        put("proc/sys/vm/drop_caches", "");
        put("systemctl", STUB);
        fs::set_permissions(at("systemctl"), fs::Permissions::from_mode(0o755)).unwrap();
        let helper = |action: &str| {
            let options = [
                ("--root", "root"),
                ("--proc-root", "proc"),
                ("--state-dir", "state"),
                ("--overlay-path", "overlay.toml"),
                ("--mesh-lanes-path", "mesh.toml"),
                ("--systemctl", "systemctl"),
            ];
            let mut argv = vec![action.to_owned()];
            argv.extend(options.map(|(name, file)| format!("{name}={}", at(file).display())));
            main(&argv)
        };

        let mut mesh = String::new();
        let peers = [("up", 200_u16), ("down", 503)].map(|(name, code)| {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let address = server.server_addr().to_string();
            mesh += &format!("[nodes.{name}]\nendpoint = \"http://{address}/v1\"\nrole = \"r\"\n");
            let lane = std::thread::spawn(move || {
                let request = server.recv().unwrap();
                assert_eq!(request.url(), "/health");
                request.respond(tiny_http::Response::empty(code)).unwrap();
            });
            (address, lane)
        });
        // Nothing listens on the discard port.
        mesh += "[nodes.gone]\nendpoint = \"http://127.0.0.1:9/v1\"\nrole = \"r\"\n";
        put("mesh.toml", &mesh);
        let status = |key: &str| {
            let status = Json::parse(&read("state/gamemode-status.json")).unwrap();
            status.get(key).cloned()
        };
        let (yes, no) = (Some(Json::Bool(true)), Some(Json::Bool(false)));

        // Nothing changes before a game window is up.
        assert_eq!(helper("start"), 0);
        assert_eq!(
            (status("active"), status("pending_placement")),
            (no.clone(), yes.clone())
        );
        for later in ["gamemode.active", "gamemode-paused-units.json"] {
            assert!(!at("state").join(later).exists(), "{later}");
        }
        assert_eq!(read("proc/11/oom_score_adj"), "17\n");
        assert!(!at("systemctl.calls").exists());

        put("state/gamemode.placed", "");
        assert_eq!(helper("start"), 0);
        assert!(at("state/gamemode.active").is_file());
        let [up, _] = peers.map(|(address, lane)| {
            lane.join().unwrap();
            address
        });
        assert!(read("overlay.toml").ends_with(&format!(
            "end.\n\n[nodes.up]\nendpoint = \"http://{up}/v1\"\nrole = \"r\"\nhealth_gate = true\n"
        )));
        assert_eq!(read("proc/11/oom_score_adj"), "-500\n");
        assert_eq!(read("proc/22/oom_score_adj"), "300\n");
        for chat in ["33", "44"] {
            assert_eq!(read(&format!("proc/{chat}/oom_score_adj")), "17\n");
        }
        // Swap is nearly full.
        let reclaim = |key: &str| status("reclaim").unwrap().get(key).cloned();
        assert_eq!(
            (reclaim("skipped_zram_pressure"), reclaim("drop_caches")),
            (yes.clone(), no.clone())
        );
        assert_eq!(read("proc/sys/vm/drop_caches"), "");
        let paused = read("state/gamemode-paused-units.json");
        assert!(paused.ends_with(PAUSED), "{paused}");
        assert_eq!(helper("start"), 0);
        assert_eq!(read("state/gamemode-paused-units.json"), paused);

        // The game still runs.
        assert_eq!(helper("end"), 0);
        assert_eq!(
            (status("active"), status("pending_exit")),
            (yes.clone(), yes)
        );
        assert_eq!(read("proc/22/oom_score_adj"), "300\n");
        assert!(at("overlay.toml").is_file() && at("state/gamemode.placed").is_file());

        fs::remove_dir_all(at("proc/11")).unwrap();
        assert_eq!(helper("end"), 0);
        assert_eq!(read("proc/22/oom_score_adj"), "17\n");
        for gone in [
            "state/gamemode.placed",
            "overlay.toml",
            "state/gamemode.active",
            "state/gamemode-paused-units.json",
        ] {
            assert!(!at(gone).exists(), "{gone}");
        }
        let calls = read("systemctl.calls");
        assert!(!calls.contains("k3s"));
        let mut acted: Vec<_> = calls.lines().filter(|l| !l.starts_with("show ")).collect();
        // Units are stopped at the same time, in no fixed order.
        acted[..2].sort_unstable();
        let want = [
            "stop mios-cpu-node.service",
            "stop mios-whisper.service",
            "start mios-whisper.service",
        ];
        assert_eq!(acted, want);
        for (key, want) in [
            ("active", no.clone()),
            ("pending_exit", None),
            ("restored_units", Some(texts(&["mios-whisper.service"]))),
            (
                "skipped_unhealthy_units",
                Some(texts(&["mios-cpu-node.service"])),
            ),
        ] {
            assert_eq!(status(key), want, "{key}");
        }

        // The units to restore stay on record when systemctl is missing at the end.
        fs::remove_file(at("mesh.toml")).unwrap();
        put("state/gamemode.placed", "");
        put(
            "proc/meminfo",
            "SwapTotal: 7000000 kB\nSwapFree: 5000000 kB\n",
        );
        assert_eq!(helper("start"), 0);
        assert_eq!(reclaim("skipped_zram_pressure"), no);
        assert_eq!(read("proc/sys/vm/drop_caches"), "3\n");
        fs::remove_file(at("systemctl")).unwrap();
        assert_eq!(helper("end"), 1);
        assert!(at("state/gamemode-paused-units.json").is_file());
        assert_eq!(helper("stop"), 2);
    }

    #[test]
    fn only_the_live_state_directory_reads_the_users_stamps() {
        let users = tempfile::tempdir().unwrap();
        fs::create_dir(users.path().join("1000")).unwrap();
        for (options, theirs) in [
            (&[][..], 1),
            (&["--state-dir=/run/mios-power/"], 1),
            (&["--state-dir=/run/mios-power/x"], 0),
        ] {
            let mut argv = vec!["start".to_owned(), "--root=/nonexistent".into()];
            argv.extend(options.iter().map(|option| option.to_string()));
            let cfg = Config::load(&parse_args(&argv).unwrap()).unwrap();
            let state = cfg.path("state_dir").unwrap();
            let mut want = vec![state.join("gamemode.placed")];
            want.extend((0..theirs).map(|_| users.path().join("1000/mios/gamemode.placed")));
            assert_eq!(placement_stamps(&cfg, users.path()), want);
        }
    }

    #[test]
    fn units_and_peer_endpoints_are_vetted() {
        for (unit, protected) in [
            ("k3s.service", true),
            ("sshd@1.service", true),
            ("mios-pgvector-x.service", true),
            ("dbus.service", true),
            ("k3s-agent.service", true),
            ("mios-k3s.service", true),
            ("mios-k3s-cluster-config.service", true),
            ("mios-system-pod.service", true),
            ("k3sx.service", false),
            ("dbus-x.service", false),
            ("mios-gamemode-watch.service", false),
        ] {
            assert_eq!(is_protected_unit(unit), protected, "{unit}");
        }
        assert!(!is_valid_unit("a;b.service") && !is_valid_unit("a.timer"));

        for (url, want) in [
            ("http://u:p@Host:9/v1", Some(("host", 9))),
            ("https://[fd00::1]:9", Some(("fd00::1", 9))),
            ("http://h:9/v1 é", Some(("h", 9))),
            ("http://h/v1", None),
            ("ftp://h:3", None),
            ("http://h:0", None),
            ("http://h:99999", None),
            ("h", None),
        ] {
            let parts = endpoint_parts(url);
            let got = parts.as_ref().map(|p| (p.1.as_str(), p.2));
            assert_eq!(got, want, "{url}");
        }
        for host in ["fd00::1", "[fd00::1]"] {
            assert_eq!(bracketed(host), "[fd00::1]", "{host}");
        }
        assert!(probe("https://127.0.0.1:9/", Duration::ZERO)
            .is_err_and(|e| e.to_string() == "timed out"));
    }
}
