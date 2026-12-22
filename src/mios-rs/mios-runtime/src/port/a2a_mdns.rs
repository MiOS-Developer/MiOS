// AI-hint: Announces this node's A2A endpoint through an avahi service file, browses the LAN for peers' endpoints and asks the agent-pipe to reload its peers, as the [a2a] mdns keys allow.
// AI-related: usr/lib/mios/mios_tools/a2a_mdns.py, usr/libexec/mios/mios-a2a-mdns, usr/libexec/mios/mios-a2a-discover, usr/lib/mios/avahi/mios-a2a.service.in, usr/lib/systemd/system/mios-aios-refresh.service
use crate::support::{at, run, Json, Outcome};
use std::{
    fs,
    io::{ErrorKind, Write},
    net::{Ipv4Addr, Ipv6Addr},
    path::Path,
    time::{Duration, SystemTime},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("a2a_mdns.py", main)];

pub fn main(args: &[String]) -> i32 {
    let command = args.first().map_or("refresh", String::as_str);
    if !["advertise", "browse", "reload", "refresh"].contains(&command) {
        let _ = writeln!(
            std::io::stderr(),
            "usage: mios-a2a-mdns [advertise|browse|reload|refresh]"
        );
        return 2;
    }
    let config = match mios_resolver::resolve_merged_readable(None, false) {
        Ok((config, refused)) => {
            for layer in refused {
                let _ = writeln!(
                    std::io::stderr(),
                    "mios-a2a-mdns: not readable, left out: {}",
                    layer.display()
                );
            }
            config
        }
        // Acting on half a configuration could withdraw an announce the operator asked for.
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "mios-a2a-mdns: {e}");
            return 1;
        }
    };
    let asked = |name| command == name || command == "refresh";
    if asked("advertise") {
        let service = env_or(
            "MIOS_A2A_AVAHI_SERVICE",
            "/etc/avahi/services/mios-a2a.service",
        );
        let template = env_or(
            "MIOS_A2A_AVAHI_TEMPLATE",
            "/usr/lib/mios/avahi/mios-a2a.service.in",
        );
        if let Err(e) = advertise(&config, &service, &template) {
            log(&format!("  mdns advertise: degraded ({e})"));
        }
    }
    if asked("browse") {
        browse(&config).iter().for_each(|url| log(url));
    }
    if asked("reload") {
        reload_peers(&config);
    }
    0
}

/// A reader that closes the pipe early must not stop the work still to do.
fn log(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn agent_pipe_port(config: &Value) -> String {
    let named = std::env::var("MIOS_PORTS_AGENT_PIPE").unwrap_or_default();
    if !named.trim().is_empty() {
        return named.trim().into();
    }
    match at(config, "ports.agent_pipe") {
        Some(Value::String(port)) => port.trim().into(),
        Some(port) => port.to_string(),
        None => String::new(),
    }
}

fn service_type(config: &Value) -> &str {
    at(config, "a2a.mdns_service_type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

/// Python's bool(): anything not empty or zero is on, the string "false" included.
fn enabled(config: &Value, key: &str) -> bool {
    match at(config, key) {
        Some(Value::Boolean(on)) => *on,
        Some(Value::Integer(n)) => *n != 0,
        Some(Value::Float(n)) => *n != 0.0,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(rows)) => !rows.is_empty(),
        Some(Value::Table(rows)) => !rows.is_empty(),
        Some(Value::Datetime(_)) => true,
        None => false,
    }
}

/// Write `text` beside `path` and rename it in, so avahi never reads half a file.
fn replace(path: &str, text: &str) -> std::io::Result<()> {
    if let Some(parent) = Path::new(path).parent() {
        fs::create_dir_all(parent)?;
    }
    let staged = format!("{path}.tmp");
    fs::write(&staged, text)?;
    fs::rename(&staged, path)
}

/// avahi-daemon watches the directory, so writing or removing the file is the whole switch.
fn advertise(config: &Value, service: &str, template: &str) -> Outcome<()> {
    if !enabled(config, "a2a.mdns_advertise") {
        if Path::new(service).exists() {
            fs::remove_file(service).map_err(|e| format!("{service}: {e}"))?;
            log(&format!("  mdns advertise OFF -> withdrew {service}"));
        }
        return Ok(());
    }
    let (port, kind) = (agent_pipe_port(config), service_type(config));
    if port.is_empty() || kind.is_empty() {
        log("  mdns advertise: missing port or service_type in SSOT -- skipping (no guessed announce)");
        return Ok(());
    }
    let text = fs::read_to_string(template)
        .map_err(|e| format!("{template}: {e}"))?
        .replace("${MIOS_PORTS_AGENT_PIPE}", &port)
        .replace("${MIOS_A2A_MDNS_SERVICE_TYPE}", kind);
    replace(service, &text).map_err(|e| format!("{service}: {e}"))?;
    log(&format!(
        "  mdns advertise ON -> {service} (type={kind} port={port})"
    ));
    Ok(())
}

/// The address as a URL host.
fn url_host(field: &str) -> Option<String> {
    let field = field.trim();
    if let Ok(ip) = field.parse::<Ipv4Addr>() {
        return Some(ip.to_string());
    }
    let (address, scope) = field.split_once('%').unwrap_or((field, "-"));
    let ip: Ipv6Addr = address.parse().ok()?;
    match scope {
        "-" => Some(format!("[{ip}]")),
        _ if scope.is_empty() || scope.contains('%') => None,
        _ => Some(format!("[{ip}%{scope}]")),
    }
}

/// The URL in one resolved record of `avahi-browse -p`:
/// `=;iface;proto;name;type;domain;hostname;ADDRESS;PORT;txt...`.
/// Where those two fields do not hold an address and a port, the first address
/// in the record and the first port after it are used.
fn parse_resolved(line: &str) -> Option<String> {
    if !line.starts_with('=') {
        return None;
    }
    let fields: Vec<&str> = line.split(';').collect();
    let port = |field: &&str| field.trim().parse::<u16>().ok().filter(|port| *port > 0);
    let documented = fields.get(7).and_then(|f| url_host(f));
    let (host, port) = match documented.zip(fields.get(8).and_then(port)) {
        Some(found) => found,
        None => {
            let (index, host) = fields
                .iter()
                .enumerate()
                .find_map(|(index, field)| Some((index, url_host(field)?)))?;
            (host, fields[index + 1..].iter().find_map(port)?)
        }
    };
    Some(format!("http://{host}:{port}"))
}

/// Seconds a live browse stays good for; 0 browses live every time.
fn refresh_floor(config: &Value) -> u64 {
    match at(config, "a2a.mdns_refresh_sec") {
        Some(Value::Integer(n)) => (*n).try_into().unwrap_or(0),
        Some(Value::Float(n)) => *n as u64,
        Some(Value::Boolean(on)) => u64::from(*on),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// The last live result, while it is younger than `floor` seconds and for this service type.
fn cache_read(cache: &str, kind: &str, floor: u64) -> Option<Vec<String>> {
    let written = fs::metadata(cache).ok()?.modified().ok()?;
    let age = SystemTime::now()
        .duration_since(written)
        .unwrap_or_default();
    if age >= Duration::from_secs(floor) {
        return None;
    }
    let blob = Json::parse(&fs::read_to_string(cache).ok()?).ok()?;
    if blob.get("type")?.as_str() != Some(kind) {
        return None;
    }
    match blob.get("urls") {
        Some(Json::List(urls)) => Some(
            urls.iter()
                .filter_map(|url| url.as_str().map(str::to_owned))
                .collect(),
        ),
        None | Some(Json::Null) => Some(Vec::new()),
        _ => None,
    }
}

/// Candidate peer URLs on the LAN, in the order seen. A candidate is only a
/// claim: the caller must check its AgentCard before trusting it.
pub fn browse(config: &Value) -> Vec<String> {
    if !enabled(config, "a2a.mdns_discovery") {
        return Vec::new();
    }
    let kind = service_type(config);
    if kind.is_empty() {
        log("  mdns browse: [a2a].mdns_service_type empty -- skipping");
        return Vec::new();
    }
    let cache = env_or("MIOS_A2A_MDNS_CACHE", "/run/mios/a2a-mdns-candidates.json");
    let floor = refresh_floor(config);
    if let Some(urls) = cache_read(&cache, kind, floor) {
        log(&format!(
            "  mdns browse: {} cached candidate(s) reused (< {floor}s since last live browse)",
            urls.len()
        ));
        return urls;
    }
    let limit = Duration::from_secs(15);
    let failure = match run(&["avahi-browse", "-p", "-r", "-t", kind], None, Some(limit)) {
        Ok(done) if !done.timed_out => {
            let urls = String::from_utf8_lossy(&done.stdout)
                .lines()
                .filter_map(parse_resolved)
                .fold(Vec::new(), |mut urls, url| {
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                    urls
                });
            let blob = Json::Dict(vec![
                ("type".into(), Json::Str(kind.into())),
                (
                    "urls".into(),
                    Json::List(urls.iter().cloned().map(Json::Str).collect()),
                ),
            ]);
            // Without a cache the next browse is simply live again.
            let _ = replace(&cache, &blob.dumps(false, true));
            log(&format!(
                "  mdns browse: {} candidate(s) resolved for {kind}",
                urls.len()
            ));
            return urls;
        }
        Ok(_) => format!("degraded (avahi-browse timed out after {limit:?})"),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            "avahi-browse not installed -- skipping".into()
        }
        Err(e) => format!("degraded (avahi-browse: {e})"),
    };
    log(&format!("  mdns browse: {failure}"));
    Vec::new()
}

fn reload_peers(config: &Value) {
    let port = agent_pipe_port(config);
    if port.is_empty() {
        return;
    }
    // The HTTP client would fall back to port 80.
    if port.parse::<u16>().is_err() {
        return log(&format!("  mdns: peer reload skipped (not a port: {port})"));
    }
    let url = format!("http://127.0.0.1:{port}/a2a/peers/reload");
    log(&match post_reload(&url) {
        Ok(status) if (200..300).contains(&status) => {
            format!("  mdns: hot-reloaded peers via {url}")
        }
        Ok(status) => format!("  mdns: peer reload skipped (HTTP {status})"),
        Err(e) => format!("  mdns: peer reload skipped ({e})"),
    });
}

/// `support::http` sends even a loopback request to a proxy named in the
/// environment and waits for the whole body; only the status matters here.
fn post_reload(url: &str) -> Outcome<u16> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let reply = agent
        .post(url)
        .header("Content-Type", "application/json")
        .send("{}")?;
    Ok(reply.status().as_u16())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_give_the_urls_python_gave() {
        let head = "=;eth0;IPv4;MiOS\\032A2A;_mios-a2a._tcp;local";
        for (line, url) in [
            (
                format!("{head};n.local;192.0.2.7;8700;\"proto=a2a\""),
                Some("http://192.0.2.7:8700"),
            ),
            (
                format!("{head};n.local;2001:DB8::1;8700;"),
                Some("http://[2001:db8::1]:8700"),
            ),
            (
                format!("{head};n.local;fe80::1%eth0;8700;"),
                Some("http://[fe80::1%eth0]:8700"),
            ),
            (
                format!("{head};192.0.2.8;x;8701"),
                Some("http://192.0.2.8:8701"),
            ),
            (
                format!("{head};n.local;192.0.2.7;0;70000;81"),
                Some("http://192.0.2.7:81"),
            ),
            (format!("{head};n.local;192.0.2.7;65536"), None),
            (format!("{head};n.local;fe80::1%;8700"), None),
            (format!("{head};n.local;host;8700"), None),
            ("+;eth0;IPv4;n;t;local;n.local;192.0.2.7;8700".into(), None),
        ] {
            assert_eq!(parse_resolved(&line).as_deref(), url, "{line}");
        }
    }

    #[test]
    fn the_announce_follows_the_flag_and_survives_a_missing_template() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        let (service, template) = (path("services/a.service"), path("in"));
        let config = |on: bool| -> Value {
            toml::from_str(&format!(
                "[a2a]\nmdns_advertise = {on}\nmdns_service_type = ' _x._tcp '\n"
            ))
            .unwrap()
        };
        // No port anywhere: nothing is announced.
        advertise(&config(true), &service, &template).unwrap();
        assert!(!Path::new(&service).exists());

        let mut on = config(true);
        on.as_table_mut()
            .unwrap()
            .insert("ports".into(), toml::from_str("agent_pipe = 8700").unwrap());
        assert!(advertise(&on, &service, &template).is_err());
        assert!(!Path::new(&service).exists());

        fs::write(
            &template,
            "<${MIOS_A2A_MDNS_SERVICE_TYPE}:${MIOS_PORTS_AGENT_PIPE}>\n",
        )
        .unwrap();
        advertise(&on, &service, &template).unwrap();
        assert_eq!(fs::read_to_string(&service).unwrap(), "<_x._tcp:8700>\n");
        assert!(!Path::new(&format!("{service}.tmp")).exists());

        advertise(&config(false), &service, &template).unwrap();
        assert!(!Path::new(&service).exists());
    }

    #[test]
    fn the_cache_serves_only_its_own_type_while_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("c.json").display().to_string();
        let urls = || Some(vec!["http://192.0.2.7:8700".to_owned()]);
        // The bytes Python writes.
        let text = r#"{"type": "_x._tcp", "urls": ["http://192.0.2.7:8700"]}"#;
        replace(&cache, text).unwrap();
        assert_eq!(cache_read(&cache, "_x._tcp", 300), urls());
        assert_eq!(cache_read(&cache, "_y._tcp", 300), None);
        assert_eq!(cache_read(&cache, "_x._tcp", 0), None);
        fs::write(&cache, "{").unwrap();
        assert_eq!(cache_read(&cache, "_x._tcp", 300), None);
    }

    #[test]
    fn a_flag_is_on_as_in_python() {
        for (value, on) in [
            ("true", true),
            ("false", false),
            ("0", false),
            ("0.0", false),
            ("0.5", true),
            ("'false'", true),
            ("''", false),
            ("[]", false),
            ("[0]", true),
        ] {
            let config: Value = toml::from_str(&format!("[a2a]\nflag = {value}\n")).unwrap();
            assert_eq!(enabled(&config, "a2a.flag"), on, "{value}");
        }
        assert!(!enabled(&Value::Table(Default::default()), "a2a.flag"));
    }

    #[test]
    fn the_reload_is_a_json_post_whose_status_is_reported() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a2a/peers/reload", server.server_addr());
        let worker = std::thread::spawn(move || {
            let mut request = server.recv().unwrap();
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let json = request
                .headers()
                .iter()
                .any(|h| h.field.equiv("Content-Type") && h.value == "application/json");
            let seen = (
                request.method().to_string(),
                request.url().to_owned(),
                body,
                json,
            );
            request.respond(tiny_http::Response::empty(503)).unwrap();
            seen
        });
        assert_eq!(post_reload(&url).unwrap(), 503);
        let path = "/a2a/peers/reload".to_owned();
        assert_eq!(
            worker.join().unwrap(),
            ("POST".into(), path, "{}".into(), true)
        );
    }
}
