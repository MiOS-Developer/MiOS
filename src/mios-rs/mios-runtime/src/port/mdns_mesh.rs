// AI-hint: Prints this node's mesh announcement, lists discovered peers, or writes the WireGuard configuration for the edge mesh.
// AI-related: usr/lib/systemd/system/mios-mdns-mesh.service, usr/lib/tmpfiles.d/50-mios.conf
use crate::support::{Json, Outcome};
use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mdns_mesh.py", main)];

const MESH_IP: &str = "10.42.0.1";
const PORT: u16 = 51820;
const USAGE: &str = "usage: mdns_mesh.py [-h] [--announce] [--discover] [--render-config]
                    [--output OUTPUT] [--node-id NODE_ID] [--mock] [--json]
";
const HELP: &str = "
MiOS mDNS Mesh & WireGuard Daemon

options:
  -h, --help         show this help message and exit
  --announce         Print local mDNS announcement record
  --discover         Discover active mesh peers on LAN
  --render-config    Render wireguard wg0.conf
  --output OUTPUT    Output wg0.conf file path
  --node-id NODE_ID  Local node identifier
  --mock             Run with mock network fixtures
  --json             Output in structured JSON
";

const OPTIONS: [&str; 8] = [
    "--help",
    "--announce",
    "--discover",
    "--render-config",
    "--output",
    "--node-id",
    "--mock",
    "--json",
];

#[derive(Default)]
struct Options {
    help: bool,
    announce: bool,
    render: bool,
    mock: bool,
    json: bool,
    output: Option<String>,
    node_id: Option<String>,
}

/// argparse's rule: a leading dash is a value only as "-", "-5", "-.5" or text with a space that names no option.
fn is_value(arg: &str) -> bool {
    let Some(tail) = arg.strip_prefix('-') else {
        return true;
    };
    let (whole, part) = tail.split_once('.').unwrap_or(("", tail));
    let digits = |s: &str| s.chars().all(char::is_numeric);
    let name = arg.split('=').next().unwrap_or(arg);
    let option = tail.starts_with('h')
        || (tail.starts_with('-') && OPTIONS.iter().any(|option| option.starts_with(name)));
    tail.is_empty()
        || (arg.contains(' ') && !option)
        || (!part.is_empty() && digits(whole) && digits(part))
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut opts = Options::default();
    let mut unknown: Vec<&str> = Vec::new();
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        if arg == "--" {
            unknown.push(arg);
            unknown.extend(rest.by_ref());
            break;
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        if name == "--" {
            let all = OPTIONS.join(", ");
            return Err(format!("ambiguous option: {arg} could match {all}"));
        }
        // Any longer abbreviation is unambiguous: no two options share a first letter.
        let is = |option: &str| name.len() > 2 && option.starts_with(name);
        let slot = match name {
            _ if is("--output") => Some(("--output", &mut opts.output)),
            _ if is("--node-id") => Some(("--node-id", &mut opts.node_id)),
            _ => None,
        };
        if let Some((option, slot)) = slot {
            let value = inline.or_else(|| rest.next().filter(|v| is_value(v)));
            let value = value.ok_or(format!("argument {option}: expected one argument"))?;
            *slot = Some(value.to_owned());
            continue;
        }
        let mut discover = false; // The default action, so asking for it changes nothing.
        let mut inline = inline;
        let (option, flag) = match name {
            _ if is("--help") => ("-h/--help", &mut opts.help),
            _ if name.starts_with("-h") => {
                // "-hx" is -h with a stray letter, but "-h=x" and "-h-x" give it a value.
                let tail = arg[2..].trim_start_matches('h');
                inline = tail
                    .strip_prefix('=')
                    .or(Some(tail).filter(|t| t.starts_with('-')));
                ("-h/--help", &mut opts.help)
            }
            _ if is("--announce") => ("--announce", &mut opts.announce),
            _ if is("--render-config") => ("--render-config", &mut opts.render),
            _ if is("--mock") => ("--mock", &mut opts.mock),
            _ if is("--json") => ("--json", &mut opts.json),
            _ if is("--discover") => ("--discover", &mut discover),
            _ => {
                unknown.push(arg);
                continue;
            }
        };
        if let Some(value) = inline {
            return Err(format!(
                "argument {option}: ignored explicit argument '{value}'"
            ));
        }
        *flag = true;
        if opts.help {
            return Ok(opts);
        }
    }
    if unknown.is_empty() {
        Ok(opts)
    } else {
        Err(format!("unrecognized arguments: {}", unknown.join(" ")))
    }
}

struct Peer {
    node_id: String,
    hostname: String,
    address: String,
    pubkey: String,
    mesh_ip: String,
}

/// Only the fixtures: no LAN browse is implemented, so without --mock there are no peers.
fn discover(mock: bool) -> Vec<Peer> {
    let fixtures: &[u8] = if mock { &[2, 3] } else { &[] };
    fixtures
        .iter()
        .map(|n| Peer {
            node_id: format!("mios-node-0{n}"),
            hostname: format!("blade-0{n}.local"),
            address: format!("192.168.1.10{n}"),
            pubkey: format!("mock_peer_pubkey_0{n}_1234567890abcdef123456="),
            mesh_ip: format!("10.42.0.{n}"),
        })
        .collect()
}

fn wireguard_conf(peers: &[Peer]) -> String {
    let mut conf = format!(
        "# MiOS Edge Mesh WireGuard Configuration\n\
         # Automatically generated by mdns_mesh.py\n\
         [Interface]\nAddress = {MESH_IP}/24\nListenPort = {PORT}\n\
         PrivateKey = mock_private_key_0123456789abcdef=\n"
    );
    for p in peers {
        conf.push_str(&format!(
            "\n# Peer: {} ({})\n[Peer]\nPublicKey = {}\nEndpoint = {}:{PORT}\n\
             AllowedIPs = {}/32\nPersistentKeepalive = 25\n",
            p.node_id, p.hostname, p.pubkey, p.address, p.mesh_ip
        ));
    }
    conf
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // An existing file keeps its old mode on open; narrow it before the key goes in.
    let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    file.write_all(text.as_bytes())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Vec<(String, Json)> {
    rows.map(|(key, value)| (key.into(), value)).into()
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn report(opts: &Options) -> Outcome<String> {
    let (action, fields, plain) = if opts.announce {
        let node_id = opts.node_id.as_deref().unwrap_or("mios-primary");
        let pubkey = if opts.mock {
            "mock_wg_pubkey_abcdef1234567890abcdef1234567890="
        } else {
            "real_pubkey"
        };
        let record = dict([
            ("service", text("_mios-mesh._udp.local.")),
            ("node_id", text(node_id)),
            ("port", Json::Int(PORT.into())),
            ("mesh_ip", text(MESH_IP)),
            ("wg_pubkey", text(pubkey)),
            ("version", text("1.0")),
        ]);
        let plain = format!("[mdns-mesh] Announcement: {node_id} ({MESH_IP}:{PORT})");
        ("announce", dict([("record", Json::Dict(record))]), plain)
    } else if opts.render {
        let peers = discover(opts.mock);
        let conf = wireguard_conf(&peers);
        let output = opts.output.as_deref();
        if let Some(path) = output.filter(|path| !path.is_empty()) {
            // Rebuilt from its parts, as pathlib does, so a trailing slash is dropped.
            let target: PathBuf = Path::new(path).components().collect();
            write_private(&target, &conf).map_err(|error| format!("{path}: {error}"))?;
        }
        let count = peers.len();
        let fields = dict([
            ("output_path", output.map_or(Json::Null, text)),
            ("peers_count", Json::Int(count as i64)),
            ("config", text(&conf)),
        ]);
        let plain = format!("[mdns-mesh] Rendered WireGuard configuration with {count} peers.");
        ("render_config", fields, plain)
    } else {
        let peers = discover(opts.mock);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64();
        let mut plain = format!("[mdns-mesh] Discovered {} peer(s):", peers.len());
        let mut rows = Vec::new();
        for p in &peers {
            plain.push_str(&format!(
                "\n  - {} ({}) -> {}:{PORT} (Mesh: {})",
                p.node_id, p.hostname, p.address, p.mesh_ip
            ));
            rows.push(Json::Dict(dict([
                ("node_id", text(&p.node_id)),
                ("hostname", text(&p.hostname)),
                ("ip_address", text(&p.address)),
                ("port", Json::Int(PORT.into())),
                ("wg_pubkey", text(&p.pubkey)),
                ("mesh_ip", text(&p.mesh_ip)),
                ("last_seen", Json::Float(now)),
                ("state", text("active")),
            ])));
        }
        let count = Json::Int(peers.len() as i64);
        let fields = dict([("peers_found", count), ("peers", Json::List(rows))]);
        ("discover", fields, plain)
    };
    if !opts.json {
        return Ok(plain + "\n");
    }
    let mut all = dict([("status", text("success")), ("action", text(action))]);
    all.extend(fields);
    all.extend(dict([("mock", Json::Bool(opts.mock))]));
    Ok(Json::Dict(all).pretty(2, false, true) + "\n")
}

fn main(args: &[String]) -> i32 {
    let opts = match parse(args) {
        Ok(opts) => opts,
        Err(error) => {
            eprintln!("{USAGE}mdns_mesh.py: error: {error}");
            return 2;
        }
    };
    let shown = if opts.help {
        Ok(format!("{USAGE}{HELP}"))
    } else {
        report(&opts)
    };
    let written = shown.and_then(|out| Ok(std::io::stdout().lock().write_all(out.as_bytes())?));
    match written {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mdns_mesh.py: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(line: &str) -> Result<Options, String> {
        parse(&line.split(' ').map(String::from).collect::<Vec<_>>())
    }

    // Captured from the Python: --render-config --mock --output FILE.
    const MOCK_CONF: &str = "# MiOS Edge Mesh WireGuard Configuration
# Automatically generated by mdns_mesh.py
[Interface]
Address = 10.42.0.1/24
ListenPort = 51820
PrivateKey = mock_private_key_0123456789abcdef=

# Peer: mios-node-02 (blade-02.local)
[Peer]
PublicKey = mock_peer_pubkey_02_1234567890abcdef123456=
Endpoint = 192.168.1.102:51820
AllowedIPs = 10.42.0.2/32
PersistentKeepalive = 25

# Peer: mios-node-03 (blade-03.local)
[Peer]
PublicKey = mock_peer_pubkey_03_1234567890abcdef123456=
Endpoint = 192.168.1.103:51820
AllowedIPs = 10.42.0.3/32
PersistentKeepalive = 25
";

    #[test]
    fn rendering_replaces_the_file_and_makes_it_private() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display();
        let render =
            |path: &str| report(&opts(&format!("--render-config --mock --output={path}")).unwrap());
        let path = dir.path().join("etc/wireguard/wg0.conf");
        let name = path.to_str().unwrap();
        render(name).unwrap();
        fs::write(&path, "old ".repeat(999)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            render(name).unwrap(),
            "[mdns-mesh] Rendered WireGuard configuration with 2 peers.\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), MOCK_CONF);
        let shown = opts(&format!("--render-config --mock --json --output={name}")).unwrap();
        let shown = Json::parse(&report(&shown).unwrap()).unwrap();
        assert_eq!(shown.get("config"), Some(&text(MOCK_CONF)));
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);

        render(&format!("{root}/slash.conf/")).unwrap();
        assert!(dir.path().join("slash.conf").is_file());
        let refused = render(&root.to_string());
        assert!(refused.is_err(), "a directory is not a config file");
    }

    #[test]
    fn arguments_and_reports_match_the_python() {
        for case in [
            "--mock --bogus x --y=1 => unrecognized arguments: --bogus x --y=1",
            "--node-id --mock => argument --node-id: expected one argument",
            "--render-config --output => argument --output: expected one argument",
            "--mo=1 => argument --mock: ignored explicit argument '1'",
            "-h=1 => argument -h/--help: ignored explicit argument '1'",
            "--node-id -1e3 => argument --node-id: expected one argument",
            "--output -inf => argument --output: expected one argument",
        ] {
            let (line, error) = case.split_once(" => ").unwrap();
            assert_eq!(opts(line).err().as_deref(), Some(error), "{line}");
        }
        for value in ["-", "-5", "-.5"] {
            let asked = opts(&format!("--node-id {value}")).unwrap();
            assert_eq!(asked.node_id.as_deref(), Some(value));
        }

        let shown = |line: &str| report(&opts(line).unwrap()).unwrap();
        for (line, want) in [
            (
                "--ann --js --node-id=é",
                r#"{
  "status": "success",
  "action": "announce",
  "record": {
    "service": "_mios-mesh._udp.local.",
    "node_id": "\u00e9",
    "port": 51820,
    "mesh_ip": "10.42.0.1",
    "wg_pubkey": "real_pubkey",
    "version": "1.0"
  },
  "mock": false
}
"#,
            ),
            (
                "--discover --mock",
                "[mdns-mesh] Discovered 2 peer(s):
  - mios-node-02 (blade-02.local) -> 192.168.1.102:51820 (Mesh: 10.42.0.2)
  - mios-node-03 (blade-03.local) -> 192.168.1.103:51820 (Mesh: 10.42.0.3)
",
            ),
        ] {
            assert_eq!(shown(line), want, "{line}");
        }
        let rendered = shown("--render-config --json --output=");
        let head = "{\n  \"status\": \"success\",\n  \"action\": \"render_config\",\n  \"output_path\": \"\",\n  \"peers_count\": 0,\n";
        assert!(rendered.starts_with(head), "{rendered}");
        let alone = shown("--render-config --node-id=standalone-node --json --output=");
        let alone = Json::parse(&alone).unwrap();
        let interface = MOCK_CONF.split_once("\n# Peer").unwrap().0;
        assert_eq!(
            alone.get("config"),
            Some(&text(interface)),
            "no peers: only the interface"
        );

        let found = Json::parse(&shown("--mock --json")).unwrap();
        assert_eq!(found.get("peers_found"), Some(&Json::Int(2)));
        let Some(Json::List(peers)) = found.get("peers") else {
            panic!("no peers in {found:?}");
        };
        assert_eq!(peers[1].get("mesh_ip"), Some(&text("10.42.0.3")));
        assert!(matches!(peers[1].get("last_seen"), Some(Json::Float(at)) if *at > 1e9));
    }
}
