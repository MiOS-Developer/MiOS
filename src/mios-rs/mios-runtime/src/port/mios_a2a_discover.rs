// AI-hint: A2A peer discovery: probes the SSOT, LAN and tailnet candidates for AgentCards, writes the live peer list, and announces or browses this service over mDNS.
// AI-related: usr/libexec/mios/mios-a2a-discover, usr/libexec/mios/mios-a2a-mdns, usr/lib/mios/mios_tools/a2a_mdns.py, usr/lib/mios/avahi/mios-a2a.service.in
use crate::support::{at, config, http, run, standard_flags, Json, Outcome};
use std::{
    io::{ErrorKind, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-a2a-discover", discover), ("mios-a2a-mdns", mdns)];

const CARD_PATHS: [&str; 2] = ["/.well-known/agent-card.json", "/.well-known/agent.json"];
const MAX_SWEEP: usize = 256;
const MAX_PROBES: usize = 32;
const MDNS_DOC: &str =
    "mios-a2a-mdns [advertise|browse|reload|refresh] -- avahi/mDNS side of A2A peer discovery

advertise  write or withdraw the avahi service file, per [a2a].mdns_advertise
browse     print the peers avahi resolves, when [a2a].mdns_discovery is true
reload     ask the local agent-pipe to re-read its peer list
refresh    all three (the default)";

/// A closed stdout must not stop the peer list from being written.
fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

/// Python's bool() of `[a2a].key`; None when the key is absent.
fn flag(cfg: &Value, key: &str) -> Option<bool> {
    Some(match cfg.get("a2a")?.get(key)? {
        Value::Boolean(on) => *on,
        Value::Integer(n) => *n != 0,
        Value::Float(n) => *n != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Table(rows) => !rows.is_empty(),
        Value::Datetime(_) => true,
    })
}

fn text(cfg: &Value, dotted: &str) -> String {
    match at(cfg, dotted) {
        Some(Value::String(text)) => text.trim().into(),
        Some(Value::Integer(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// The agent-pipe port, or "" when nothing names it: a guessed port is never probed or announced.
fn port(cfg: &Value, overrides: &[&str]) -> String {
    overrides
        .iter()
        .filter_map(|name| env(name))
        .map(|value| value.trim().to_owned())
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| text(cfg, "ports.agent_pipe"))
}

fn origin(ip: IpAddr, port: &str) -> String {
    match ip {
        IpAddr::V4(ip) => format!("http://{ip}:{port}"),
        IpAddr::V6(ip) => format!("http://[{ip}]:{port}"),
    }
}

fn write_in(path: &str, body: &str) -> std::io::Result<()> {
    if let Some(folder) = Path::new(path).parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, body)
}

fn replace(path: &str, body: &str) -> std::io::Result<()> {
    let held = format!("{path}.tmp");
    write_in(&held, body)?;
    std::fs::rename(held, path)
}

fn discover(_args: &[String]) -> i32 {
    match refresh_peers() {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios-a2a-discover: {error}");
            1
        }
    }
}

fn refresh_peers() -> Outcome<()> {
    let cfg = config()?;
    let out = env_or("MIOS_A2A_PEERS", "/etc/mios/ai/v1/a2a-peers.json");
    let port = port(&cfg, &["MIOS_A2A_PORT", "MIOS_PORTS_AGENT_PIPE"]);
    let own = env("MIOS_A2A_SELF")
        .or_else(|| (!port.is_empty()).then(|| format!("http://127.0.0.1:{port}")))
        .unwrap_or_default();

    let mut found = vec![own.clone()];
    if let Some(nodes) = at(&cfg, "a2a.nodes").and_then(Value::as_array) {
        found.extend(nodes.iter().filter_map(Value::as_str).map(str::to_owned));
    }
    if !port.is_empty() {
        let cidr = at(&cfg, "a2a.discover_cidr").and_then(Value::as_str);
        let hosts = cidr.and_then(sweep).unwrap_or_default();
        found.extend(hosts.into_iter().map(|ip| origin(ip, &port)));
    }
    found.extend(browse(&cfg));
    if !port.is_empty() && tailnet_wanted(&cfg) {
        found.extend(tailnet(&port).unwrap_or_default());
    }
    let mut candidates: Vec<String> = Vec::new();
    for url in found {
        if !url.is_empty() && !candidates.contains(&url) {
            candidates.push(url);
        }
    }

    let mut peers = Vec::new();
    for (url, card) in candidates.iter().zip(probe_all(&candidates)) {
        let Some(card) = card else { continue };
        let (id, note) = if *url == own {
            ("mios-local".into(), "loopback self-peer".into())
        } else {
            let version = card.get("protocolVersion").map_or("?".into(), plain);
            let name = card.get("name").filter(|name| truthy(name));
            (
                slug(&name.map_or_else(|| url.clone(), plain)),
                format!("discovered A2A node ({version})"),
            )
        };
        say(&format!("  live: {url} -> {id}"));
        peers.push(Json::Dict(vec![
            ("id".into(), Json::Str(id)),
            ("url".into(), Json::Str(url.clone())),
            ("note".into(), Json::Str(note)),
        ]));
    }
    let live = peers.len();
    let list = Json::Dict(vec![("peers".into(), Json::List(peers))]);
    crate::support::write_changed(Path::new(&out), &list.pretty(2, false, true))
        .map_err(|error| format!("{out}: {error}"))?;
    say(&format!(
        "mios-a2a-discover: {live} live peer(s) probed from {} candidate(s) -> {out}",
        candidates.len()
    ));
    Ok(())
}

/// Each URL's AgentCard, in the order given.
fn probe_all(urls: &[String]) -> Vec<Option<Json>> {
    let next = AtomicUsize::new(0);
    let mut cards = vec![None; urls.len()];
    std::thread::scope(|scope| {
        let work = || {
            let mut mine = Vec::new();
            while let Some((index, url)) = {
                let index = next.fetch_add(1, Ordering::Relaxed);
                urls.get(index).map(|url| (index, url))
            } {
                mine.push((index, probe(url)));
            }
            mine
        };
        let workers: Vec<_> = (0..urls.len().min(MAX_PROBES))
            .map(|_| scope.spawn(work))
            .collect();
        for (index, card) in workers
            .into_iter()
            .flat_map(|w| w.join().unwrap_or_default())
        {
            cards[index] = card;
        }
    });
    cards
}

fn probe(url: &str) -> Option<Json> {
    CARD_PATHS.iter().find_map(|path| {
        let url = format!("{}{path}", url.trim_end_matches('/'));
        let reply = http("GET", &url, &[], None, Duration::from_secs(4)).ok()?;
        if !(200..300).contains(&reply.status) {
            return None;
        }
        let card = Json::parse(std::str::from_utf8(&reply.body).ok()?).ok()?;
        let named = |key| card.get(key).is_some_and(truthy);
        (named("name") || named("protocolVersion")).then_some(card)
    })
}

fn truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(on) => *on,
        Json::Int(n) => *n != 0,
        Json::Float(n) => *n != 0.0,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
    }
}

/// Python's str() of a card field, as far as it can matter in a note.
fn plain(value: &Json) -> String {
    match value {
        Json::Str(text) => text.clone(),
        Json::Null => "None".into(),
        Json::Bool(on) => if *on { "True" } else { "False" }.into(),
        other => other.dumps(false, true),
    }
}

fn slug(name: &str) -> String {
    let kept: String = name
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    match kept.trim_matches('-') {
        "" => "peer".into(),
        slug => slug.into(),
    }
}

/// The first usable hosts of a network, as `ipaddress.ip_network(cidr, strict=False).hosts()`.
fn sweep(cidr: &str) -> Option<Vec<IpAddr>> {
    let (address, mask) = cidr
        .split_once('/')
        .map_or((cidr, None), |(a, m)| (a, Some(m)));
    let address: IpAddr = address.parse().ok()?;
    let (bits, base) = match address {
        IpAddr::V4(ip) => (32, u128::from(u32::from(ip))),
        IpAddr::V6(ip) => (128, u128::from(ip)),
    };
    let prefix = match mask {
        None => bits,
        Some(mask) => match mask.parse::<Ipv4Addr>() {
            Ok(mask) if bits == 32 => {
                let mask = u32::from(mask);
                (mask.leading_ones() == mask.count_ones()).then(|| mask.count_ones())?
            }
            _ => mask.parse::<u32>().ok().filter(|prefix| *prefix <= bits)?,
        },
    };
    let span = 1_u128
        .checked_shl(bits - prefix)
        .map_or(u128::MAX, |size| size - 1);
    let (first, last) = (base & !span, base | span);
    // Network and broadcast addresses are no hosts, except on a point-to-point or single-host net.
    let hosts = match (span, bits) {
        (0 | 1, _) => first..=last,
        (_, 32) => first + 1..=last - 1,
        _ => first + 1..=last,
    };
    let host = |n: u128| match bits {
        32 => IpAddr::V4(Ipv4Addr::from(n as u32)),
        _ => IpAddr::V6(Ipv6Addr::from(n)),
    };
    Some(hosts.take(MAX_SWEEP).map(host).collect())
}

fn tailnet_wanted(cfg: &Value) -> bool {
    match env_or("MIOS_A2A_TAILNET_DISCOVER", "").trim() {
        "" => flag(cfg, "tailnet_discover").unwrap_or(true),
        set => ["1", "true", "yes"].contains(&set.to_lowercase().as_str()),
    }
}

fn tailnet(port: &str) -> Outcome<Vec<String>> {
    let limit = Some(Duration::from_secs(5));
    let done = run(&["tailscale", "status", "--json"], None, limit)?;
    if done.code != 0 {
        return Ok(Vec::new());
    }
    Ok(online_peers(
        &Json::parse(std::str::from_utf8(&done.stdout)?)?,
        port,
    ))
}

fn online_peers(status: &Json, port: &str) -> Vec<String> {
    let Some(Json::Dict(peers)) = status.get("Peer") else {
        return Vec::new();
    };
    peers
        .iter()
        .filter(|(_, peer)| peer.get("Online").is_some_and(truthy))
        .filter_map(|(_, peer)| match peer.get("TailscaleIPs")? {
            Json::List(ips) => ips.first()?.as_str()?.trim().parse().ok(),
            _ => None,
        })
        .map(|ip| origin(ip, port))
        .collect()
}

fn mdns(args: &[String]) -> i32 {
    if let Some(code) = standard_flags("mios-a2a-mdns", MDNS_DOC, args) {
        return code;
    }
    let command = args.first().map_or("refresh", String::as_str);
    if !["advertise", "browse", "reload", "refresh"].contains(&command) {
        eprintln!("usage: mios-a2a-mdns [advertise|browse|reload|refresh]");
        return 2;
    }
    let cfg = match config() {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("mios-a2a-mdns: {error}");
            return 1;
        }
    };
    let asked = |half| command == half || command == "refresh";
    if asked("advertise") {
        if let Err(error) = advertise(&cfg) {
            say(&format!("  mdns advertise: degraded ({error})"));
        }
    }
    if asked("browse") {
        browse(&cfg).iter().for_each(|url| say(url));
    }
    if asked("reload") {
        reload(&cfg);
    }
    0
}

fn advertise(cfg: &Value) -> Outcome<()> {
    let service = env_or(
        "MIOS_A2A_AVAHI_SERVICE",
        "/etc/avahi/services/mios-a2a.service",
    );
    if !flag(cfg, "mdns_advertise").unwrap_or(false) {
        if Path::new(&service).exists() {
            std::fs::remove_file(&service).map_err(|error| format!("{service}: {error}"))?;
            say(&format!("  mdns advertise OFF -> withdrew {service}"));
        }
        return Ok(());
    }
    let port = port(cfg, &["MIOS_PORTS_AGENT_PIPE"]);
    let kind = text(cfg, "a2a.mdns_service_type");
    if port.is_empty() || kind.is_empty() {
        say("  mdns advertise: missing port or service_type in SSOT -- skipping (no guessed announce)");
        return Ok(());
    }
    let template = env_or(
        "MIOS_A2A_AVAHI_TEMPLATE",
        "/usr/lib/mios/avahi/mios-a2a.service.in",
    );
    let rendered = std::fs::read_to_string(&template)
        .map_err(|error| format!("{template}: {error}"))?
        .replace("${MIOS_PORTS_AGENT_PIPE}", &port)
        .replace("${MIOS_A2A_MDNS_SERVICE_TYPE}", &kind);
    // avahi-daemon watches the folder, so it must never see half a file.
    replace(&service, &rendered).map_err(|error| format!("{service}: {error}"))?;
    say(&format!(
        "  mdns advertise ON -> {service} (type={kind} port={port})"
    ));
    Ok(())
}

/// Candidate URLs from one avahi browse, or from the last one while it is younger than
/// [a2a].mdns_refresh_sec. They are unverified: discovery probes each for a card.
fn browse(cfg: &Value) -> Vec<String> {
    let cache = env_or("MIOS_A2A_MDNS_CACHE", "/run/mios/a2a-mdns-candidates.json");
    browse_with(cfg, &cache)
}

/// `browse`, with the last answer kept in the file `cache`.
fn browse_with(cfg: &Value, cache: &str) -> Vec<String> {
    if !flag(cfg, "mdns_discovery").unwrap_or(false) {
        return Vec::new();
    }
    let kind = text(cfg, "a2a.mdns_service_type");
    if kind.is_empty() {
        say("  mdns browse: [a2a].mdns_service_type empty -- skipping");
        return Vec::new();
    }
    let floor = text(cfg, "a2a.mdns_refresh_sec").parse().unwrap_or(0);
    if let Some(urls) = cached(cache, &kind, floor) {
        say(&format!(
            "  mdns browse: {} cached candidate(s) reused (< {floor}s since last live browse)",
            urls.len()
        ));
        return urls;
    }
    let limit = Some(Duration::from_secs(15));
    let done = match run(&["avahi-browse", "-p", "-r", "-t", &kind], None, limit) {
        Ok(done) if done.timed_out => {
            say("  mdns browse: degraded (avahi-browse timed out after 15 seconds)");
            return Vec::new();
        }
        Ok(done) => done,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            say("  mdns browse: avahi-browse not installed -- skipping");
            return Vec::new();
        }
        Err(error) => {
            say(&format!("  mdns browse: degraded ({error})"));
            return Vec::new();
        }
    };
    let mut urls: Vec<String> = Vec::new();
    for url in String::from_utf8_lossy(&done.stdout)
        .lines()
        .filter_map(resolved)
    {
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    let kept = Json::Dict(vec![
        ("type".into(), Json::Str(kind.clone())),
        (
            "urls".into(),
            Json::List(urls.iter().cloned().map(Json::Str).collect()),
        ),
    ]);
    let _ = replace(cache, &kept.dumps(false, true));
    say(&format!(
        "  mdns browse: {} candidate(s) resolved for {kind}",
        urls.len()
    ));
    urls
}

fn cached(path: &str, kind: &str, floor: u64) -> Option<Vec<String>> {
    let written = std::fs::metadata(path).ok()?.modified().ok()?;
    if written.elapsed().unwrap_or_default() >= Duration::from_secs(floor) {
        return None;
    }
    let kept = Json::parse(&std::fs::read_to_string(path).ok()?).ok()?;
    if kept.get("type")?.as_str()? != kind {
        return None;
    }
    Some(match kept.get("urls") {
        Some(Json::List(urls)) => urls
            .iter()
            .filter_map(Json::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    })
}

/// The URL in one `=` record of `avahi-browse -p`: address and port are fields 8 and 9, or, should
/// a release order them otherwise, the first address and the first port after it.
fn resolved(line: &str) -> Option<String> {
    let fields: Vec<&str> = line.strip_prefix('=')?.split(';').map(str::trim).collect();
    let url = |ip: &str, port: &str| {
        let port = port.parse::<u16>().ok().filter(|port| *port > 0)?;
        Some(origin(ip.parse().ok()?, &port.to_string()))
    };
    if let Some(found) = fields
        .get(7)
        .zip(fields.get(8))
        .and_then(|(ip, port)| url(ip, port))
    {
        return Some(found);
    }
    let first = fields
        .iter()
        .position(|field| field.parse::<IpAddr>().is_ok())?;
    fields[first + 1..]
        .iter()
        .find_map(|port| url(fields[first], port))
}

fn reload(cfg: &Value) {
    let port = port(cfg, &["MIOS_PORTS_AGENT_PIPE"]);
    if port.is_empty() {
        return;
    }
    let url = format!("http://127.0.0.1:{port}/a2a/peers/reload");
    let headers = [("Content-Type", "application/json")];
    let why = match http("POST", &url, &headers, Some(b"{}"), Duration::from_secs(5)) {
        Ok(reply) if (200..300).contains(&reply.status) => {
            return say(&format!("  mdns: hot-reloaded peers via {url}"));
        }
        Ok(reply) => format!("HTTP {}", reply.status),
        Err(error) => error.to_string(),
    };
    say(&format!("  mdns: peer reload skipped ({why})"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_read_from_networks_records_and_status() {
        // Counts and ends printed by Python's ipaddress.
        for (cidr, count, first, last) in [
            ("10.0.0.77/29", 6, "10.0.0.73", "10.0.0.78"),
            ("10.0.0.4/31", 2, "10.0.0.4", "10.0.0.5"),
            ("10.0.0.4", 1, "10.0.0.4", "10.0.0.4"),
            ("10.0.0.9/255.255.255.252", 2, "10.0.0.9", "10.0.0.10"),
            ("10.1.0.0/16", 256, "10.1.0.1", "10.1.1.0"),
            ("fd00::9/126", 3, "fd00::9", "fd00::b"),
        ] {
            let hosts = sweep(cidr).unwrap();
            let ends = (hosts[0].to_string(), hosts[count - 1].to_string());
            assert_eq!(
                (hosts.len(), ends),
                (count, (first.into(), last.into())),
                "{cidr}"
            );
        }
        for bad in ["10.0.0.0/33", "10.0.0.0/255.0.255.0", "bad", ""] {
            assert_eq!(sweep(bad), None, "{bad}");
        }
        assert_eq!(sweep("::/0").unwrap().len(), MAX_SWEEP);

        for (line, url) in [
            (
                "=;eth0;IPv4;A\\0322;_t;local;b.local;10.0.0.7;8700;\"proto=a2a\"",
                Some("http://10.0.0.7:8700"),
            ),
            (
                "=;eth0;IPv6;x;_t;local;b.local;fd00::0:5;8700",
                Some("http://[fd00::5]:8700"),
            ),
            (
                "=;eth0;shift;x;_t;local;extra;b.local;10.0.0.9;0;18700",
                Some("http://10.0.0.9:18700"),
            ),
            ("=;eth0;IPv4;x;_t;local;b.local;nope;99999", None),
            ("+;eth0;IPv4;x;_t;local;b.local;10.0.0.7;8700", None),
        ] {
            assert_eq!(resolved(line).as_deref(), url, "{line}");
        }

        let status = r#"{"Peer":{"a":{"Online":true,"TailscaleIPs":["100.64.0.1","fd7a::1"]},
            "b":{"Online":false,"TailscaleIPs":["100.64.0.2"]},"c":{"Online":true,"TailscaleIPs":null}}}"#;
        let status = Json::parse(status).unwrap();
        assert_eq!(online_peers(&status, "87"), ["http://100.64.0.1:87"]);
        assert!(online_peers(&Json::Null, "87").is_empty());

        // Slugs match Python's.
        for (name, expected) in [
            (
                "MiOS Blädé #2 -- a really long peer name that is cut!",
                "mios-blädé--2----a-really-long-peer-name",
            ),
            ("--", "peer"),
            (plain(&Json::Bool(true)).as_str(), "true"),
        ] {
            assert_eq!(slug(name), expected, "{name}");
        }
        assert_eq!(plain(&Json::Null), "None");
    }

    /// The 15-minute refresh in a process of its own. A file written without a change would fill the record of settings
    /// changes ([security.config_watch]).
    #[test]
    fn a_second_refresh_writes_nothing_and_a_damaged_list_is_made_anew() {
        use std::os::unix::fs::MetadataExt;
        if let Some(out) = std::env::var_os("MIOS_TEST_REFRESH") {
            let tools = [TOOLS, crate::port::mios_flatpak_lockdown::TOOLS].concat();
            for tool in ["mios-gen-role-system", "mios-a2a-discover"] {
                let (_, main) = tools.iter().find(|(name, _)| *name == tool).unwrap();
                assert_eq!(main(&[]), 0, "{tool}");
            }
            return std::fs::write(out, "").unwrap();
        }
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        let (peers, roles, done) = (at("peers.json"), at("roles"), at("done"));
        let refresh = || {
            let name = "port::mios_a2a_discover::tests::a_second_refresh_writes_nothing_and_a_damaged_list_is_made_anew";
            let mut again = std::process::Command::new(std::env::current_exe().unwrap());
            let again = again
                .args(["--exact", name])
                .env("MIOS_TEST_REFRESH", &done)
                .env(
                    "MIOS_ROOT",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."),
                )
                .env(
                    "MIOS_TOML_ROOT",
                    concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."),
                )
                .env("MIOS_AGENT_PIPE", "http://127.0.0.1:9")
                .env("MIOS_A2A_SELF", "http://127.0.0.1:9")
                .env("MIOS_A2A_PEERS", &peers)
                .env("MIOS_ROLE_SYSTEMS_DIR", &roles)
                .output()
                .unwrap();
            assert!(again.status.success(), "{again:?}");
            std::fs::remove_file(&done).expect("it ran");
            let mut files: Vec<_> = std::fs::read_dir(&roles)
                .unwrap()
                .map(|file| file.unwrap().path())
                .collect();
            files.sort();
            files.push(peers.clone());
            let held = |path: std::path::PathBuf| {
                let held = std::fs::metadata(&path).unwrap();
                (path, held.ino(), held.mtime(), held.mtime_nsec())
            };
            files.into_iter().map(held).collect::<Vec<_>>()
        };
        let first = refresh();
        assert!(first.len() > 1);
        assert_eq!(refresh(), first);
        std::fs::write(&peers, "{").unwrap();
        refresh();
        let list = std::fs::read_to_string(&peers).unwrap();
        assert_eq!(
            Json::parse(&list).unwrap(),
            Json::parse(r#"{"peers": []}"#).unwrap()
        );
    }

    #[test]
    fn nodes_are_live_only_with_a_card_and_the_browse_cache_expires() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let live = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            for _ in 0..4 {
                let request = server.recv().unwrap();
                let (code, body) = match request.url() {
                    "/.well-known/agent.json" => (200, r#"{"name":"n"}"#),
                    "/bad/.well-known/agent-card.json" => (200, r#"{"name":""}"#),
                    _ => (404, r#"{"name":"error page"}"#),
                };
                let reply = tiny_http::Response::from_string(body).with_status_code(code);
                request.respond(reply).unwrap();
            }
        });
        let cards = probe_all(&[format!("{live}/bad"), format!("{live}/")]);
        worker.join().unwrap();
        assert_eq!(cards, [None, Some(Json::parse(r#"{"name":"n"}"#).unwrap())]);

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("run/c.json");
        let path = path.to_str().unwrap();
        assert_eq!(cached(path, "_t", 300), None, "no cache yet");
        replace(path, r#"{"type": "_t", "urls": ["http://1.2.3.4:5", 7]}"#).unwrap();
        for (kind, floor, urls) in [
            ("_t", 300, Some(vec!["http://1.2.3.4:5".to_owned()])),
            ("_other", 300, None),
            ("_t", 0, None),
        ] {
            assert_eq!(cached(path, kind, floor), urls, "{kind} {floor}");
        }
    }

    #[test]
    fn from_test_task_1715_replace_sourcefileloader_dynamic_import() {
        // A fresh cached answer makes a browse that should not have run visible.
        let folder = tempfile::tempdir().unwrap();
        let cache = folder.path().join("c.json").display().to_string();
        replace(&cache, r#"{"type": "_t", "urls": ["http://1.2.3.4:5"]}"#).unwrap();
        let on = "mdns_discovery = true";
        let kept = "mdns_service_type = '_t'\nmdns_refresh_sec = 300";
        for (config, want) in [
            (String::new(), &[][..]),
            (format!("[a2a]\n{kept}"), &[]),
            (format!("[a2a]\nmdns_discovery = false\n{kept}"), &[]),
            (format!("[a2a]\n{on}\nmdns_refresh_sec = 300"), &[]),
            (format!("[a2a]\n{on}\n{kept}"), &["http://1.2.3.4:5"]),
        ] {
            let got = browse_with(&config.parse().unwrap(), &cache);
            assert_eq!(got, want, "{config}");
        }
    }
}
