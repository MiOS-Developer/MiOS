// AI-hint: Finds the owner's other MiOS machines on the tailnet and writes the AI lanes they serve into the host tier as [nodes.*].
// AI-related: usr/lib/systemd/system/mios-mesh-lanes.service, usr/share/mios/mios.toml [tailscale.ai_lanes] [nodes.*], src/mios-rs/mios-runtime/src/shared/mios_fleet_peers.rs
use crate::{
    shared::mios_fleet_peers::{eligible_peer, load_policy},
    support::{self, at, Json, Outcome},
};
use mios_resolver::{emit, runtime::expand_refs_with, stack_offset_of};
use regex::Regex;
use std::{
    cell::LazyCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-mesh-lanes", main)];

const DOC: &str = "mios-mesh-lanes: the AI lanes of the owner's other MiOS machines.

Writes /etc/mios/mios.d/67-mesh-lanes.toml with the lanes ([tailscale.ai_lanes].nodes) of every machine
on the tailnet that has a MiOS name and belongs to the owner of this one. A lane is added once it serves
its model and stays while its machine is on the tailnet: the agent pipe's health gate skips a lane that is
off. A lane that another host file already names is left to that file.
";
const OUT: &str = "mios.d/67-mesh-lanes.toml";

/// A lane every MiOS machine serves, taken from this machine's own [nodes.*].
struct Lane<'a> {
    port: i64,
    model: String,
    node: &'a Value,
}

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    if let Some(code) = support::standard_flags(TOOLS[0].0, DOC, args) {
        return code;
    }
    if let Some(first) = args.first() {
        eprintln!("{DOC}");
        return if first == "-h" { 0 } else { 2 };
    }
    update().map_or_else(
        |error| {
            eprintln!("mios-mesh-lanes: {error}");
            1
        },
        |()| 0,
    )
}

fn update() -> Outcome<()> {
    let config = support::config()?;
    if !need(&config, "tailscale.ai_lanes.enabled", Value::as_bool)? {
        return Ok(());
    }
    sync(Path::new("/etc/mios"), &config, load_policy(), || {
        ask_tailnet(&config)
    })
}

/// Nobody is asked anything until it is known whose machines may be trusted.
fn sync(
    host: &Path,
    config: &Value,
    policy: Outcome<BTreeSet<String>>,
    status: impl FnOnce() -> Outcome<Json>,
) -> Outcome<()> {
    let trusted = policy.map_err(|_| "trusted fleet policy is unavailable")?;
    match status() {
        Ok(status) => refresh(host, config, &status, &trusted),
        Err(error) => {
            println!("mios-mesh-lanes: this machine is not on the tailnet ({error})");
            Ok(())
        }
    }
}

fn ask_tailnet(config: &Value) -> Outcome<Json> {
    let mut tailscale = vec!["tailscale"];
    if Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists() || Path::new("/run/WSL").is_dir() {
        // A WSL guest has no tailnet of its own: its Windows host answers.
        let user = need(config, "identity.username", Value::as_str)?;
        let cli = need(config, "tailscale.status.windows_cli", Value::as_str)?;
        tailscale = vec!["runuser", "-u", user, "--", cli];
    }
    tailnet_status(&tailscale)
}

/// The setting at `key`, which has to exist with the type `kind` reads.
fn need<'a, T>(table: &'a Value, key: &str, kind: fn(&'a Value) -> Option<T>) -> Outcome<T> {
    at(table, key)
        .and_then(kind)
        .ok_or_else(|| format!("mios.toml has no usable {key}").into())
}

fn tailnet_status(tailscale: &[&str]) -> Outcome<Json> {
    // timeout(1) ends the whole process group; a killed runuser alone would leave its child holding our pipe.
    let argv = [
        &["timeout", "-s", "KILL", "20"],
        tailscale,
        &["status", "--json"],
    ]
    .concat();
    // It runs outside the terminal's foreground group, so reading our stdin there would stop it: give it an empty one.
    let done = support::run(&argv, Some(b""), None)?;
    if done.code != 0 {
        return Err(format!("its status command ended with {}", done.code).into());
    }
    Ok(serde_json::from_slice(&done.stdout)?)
}

/// Bring the lane file below `host` up to date; it is replaced only when its text changes.
fn refresh(host: &Path, config: &Value, status: &Json, trusted: &BTreeSet<String>) -> Outcome<()> {
    let out = host.join(OUT);
    let (mut previous, mut before, mut others) = (Json::Null, None, BTreeSet::new());
    let mut files = vec![host.join("mios.toml")];
    for entry in fs::read_dir(host.join("mios.d")).into_iter().flatten() {
        let name = entry?.file_name();
        let name = name.to_string_lossy();
        if name.ends_with(".toml") && !name.starts_with('.') {
            files.push(host.join("mios.d").join(&*name));
        }
    }
    for path in files.iter().filter(|path| path.is_file()) {
        // The parser's own message quotes the line, which can hold a secret.
        let unreadable = |_| format!("{} is not readable TOML", path.display());
        let text = fs::read_to_string(path)?;
        let layer: Json = toml::from_str(&text).map_err(unreadable)?;
        let nodes = layer.get("nodes").cloned().unwrap_or(Json::Null);
        if *path == out {
            (previous, before) = (nodes, Some(text));
        } else if let Json::Dict(nodes) = nodes {
            let endpoints = nodes.iter().map(|(_, node)| word(node, "endpoint"));
            others.extend(endpoints.map(|url| url.trim_end_matches('/').to_owned()));
        }
    }
    let nodes = nodes(config, status, &previous, &others, trusted)?;
    let mut after =
        "# Written by mios-mesh-lanes: the AI lanes of the other MiOS machines on this tailnet.\n"
            .to_owned();
    for (name, node) in &nodes {
        let bare = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
        let key = if name.chars().all(bare) {
            name.clone()
        } else {
            Json::Str(name.clone()).dumps(false, true)
        };
        after += &format!("\n[nodes.{key}]\n");
        if let Json::Dict(rows) = node {
            for (key, value) in rows {
                // JSON escapes a character past U+FFFF in two halves, which TOML refuses: that text goes in as it is.
                let halves = value
                    .as_str()
                    .is_some_and(|text| text.chars().any(|c| c > '\u{ffff}'));
                after += &format!("{key} = {}\n", value.dumps(false, !halves));
            }
        }
    }
    if before.as_ref() != Some(&after) {
        let new = host.join(format!("{OUT}.new"));
        fs::write(&new, &after)
            .and_then(|()| fs::set_permissions(&new, fs::Permissions::from_mode(0o644)))
            .and_then(|()| fs::rename(&new, &out))
            .map_err(|error| format!("cannot replace {}: {error}", out.display()))?;
        println!("mios-mesh-lanes: {} lanes of other machines", nodes.len());
    }
    Ok(())
}

/// The [nodes.*] of the other machines. A lane that does not answer keeps its `previous` entry.
fn nodes(
    config: &Value,
    status: &Json,
    previous: &Json,
    others: &BTreeSet<String>,
    trusted: &BTreeSet<String>,
) -> Outcome<Vec<(String, Json)>> {
    let pattern = need(config, "tailscale.ai_lanes.hosts", Value::as_str)?;
    let machines = machines(status, pattern, trusted)?;
    let mut nodes = Vec::new();
    if machines.is_empty() {
        return Ok(nodes);
    }
    let lanes = lane_templates(config)?;
    let seconds = |v: &Value| v.as_float().or_else(|| v.as_integer().map(|n| n as f64));
    let timeout =
        Duration::try_from_secs_f64(need(config, "tailscale.ai_lanes.timeout_s", seconds)?)?;
    for (machine, address) in &machines {
        for (lane, Lane { port, model, node }) in &lanes {
            let name = format!("{machine}-{lane}");
            let endpoint = format!("http://{address}:{port}/v1");
            if others.contains(&endpoint) {
                continue;
            }
            if let Some(model) = lane_model(model, &served_models(&endpoint, timeout)) {
                let text = |text: &str| Json::Str(text.into());
                let rows = [
                    ("endpoint", text(&endpoint)),
                    ("model", text(model)),
                    ("lane", text(need(node, "lane", Value::as_str)?)),
                    ("api", text(need(node, "api", Value::as_str)?)),
                    ("blade", text(machine)),
                    ("sub_lane", text(&name)),
                    ("role", text("research")),
                    ("health_gate", Json::Bool(true)),
                ];
                let rows = rows.map(|(key, value)| (key.to_owned(), value));
                put(&mut nodes, name, Json::Dict(rows.into()));
            } else if let Some(kept) = previous
                .get(&name)
                .filter(|node| word(node, "endpoint") == endpoint)
            {
                put(&mut nodes, name, kept.clone());
            }
        }
    }
    Ok(nodes)
}

/// The text at `key` of `node`, empty when there is none.
fn word<'a>(node: &'a Json, key: &str) -> &'a str {
    node.get(key).and_then(Json::as_str).unwrap_or_default()
}

/// Two names can meet (`a-b` + `c`, `a` + `b-c`); a table written twice would make the file invalid.
fn put<T>(rows: &mut Vec<(String, T)>, name: String, value: T) {
    match rows.iter_mut().find(|row| row.0 == name) {
        Some(row) => row.1 = value,
        None => rows.push((name, value)),
    }
}

/// {name: tailnet IPv4} of the owner's other MiOS machines. Prompts go to these lanes, so a machine of another
/// account or tailnet never counts. Tags hide the owner, so a tagged machine must also be in this one's tailnet.
fn machines(
    status: &Json,
    pattern: &str,
    trusted: &BTreeSet<String>,
) -> Outcome<BTreeMap<String, String>> {
    let own = status
        .get("Self")
        .filter(|own| matches!(own, Json::Dict(_)));
    let own = own.ok_or("the tailnet status does not describe this machine")?;
    let tailnet = |node| {
        word(node, "DNSName")
            .split_once('.')
            .map_or("", |name| name.1)
    };
    // A shell pattern as a regular expression; one that does not compile matches no name.
    let mut shape = regex::escape(pattern);
    for (from, to) in [
        (r"\*", ".*"),
        (r"\?", "."),
        (r"\[!", "[^"),
        (r"\[", "["),
        (r"\]", "]"),
        (r"\-", "-"),
    ] {
        shape = shape.replace(from, to);
    }
    let shape = Regex::new(&format!("^(?:{shape})$"));
    let mut found = BTreeMap::new();
    let Some(Json::Dict(peers)) = status.get("Peer") else {
        return Ok(found);
    };
    for (_, peer) in peers {
        let full = [word(peer, "DNSName"), word(peer, "HostName")];
        let full = full.into_iter().find(|name| !name.is_empty());
        let full = full.unwrap_or_default().to_lowercase();
        let name = full.split('.').next().unwrap_or_default();
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        let tagged = matches!(peer.get("Tags"), Some(Json::List(tags)) if !tags.is_empty());
        if name.is_empty()
            || !name.bytes().all(plain)
            || !shape.as_ref().is_ok_and(|shape| shape.is_match(name))
            || !eligible_peer(own, peer, trusted)
            || tagged && (tailnet(own).is_empty() || tailnet(peer) != tailnet(own))
        {
            continue;
        }
        if let Some(Json::List(addresses)) = peer.get("TailscaleIPs") {
            for address in addresses {
                let address = address.as_str().unwrap_or_default();
                let parsed: IpAddr = address
                    .parse()
                    .map_err(|_| format!("{name} has an invalid address"))?;
                if parsed.is_ipv4() {
                    found.insert(name.to_owned(), address.to_owned());
                }
            }
        }
    }
    Ok(found)
}

/// The local lanes named by [tailscale.ai_lanes].nodes; an empty list means each one whose port
/// [firewall].open_ports opens to the tailnet, so a lane other machines cannot reach is never probed.
fn lane_templates(config: &Value) -> Outcome<Vec<(String, Lane<'_>)>> {
    let list =
        |key| need(config, key, Value::as_array).map(|rows| rows.iter().filter_map(Value::as_str));
    let nodes = need(config, "nodes", Value::as_table)?;
    let mut names: Vec<&str> = list("tailscale.ai_lanes.nodes")?.collect();
    let every = names.is_empty();
    if every {
        names = nodes.keys().map(String::as_str).collect();
        names.sort_unstable();
    }
    let open: BTreeSet<_> = list("firewall.open_ports").into_iter().flatten().collect();
    let local =
        Regex::new(r"^https?://(?:localhost|127\.0\.0\.1):(?:\$\{MIOS_PORTS_(\w+)\}|([0-9]+))/")?;
    // A node's model can name another key; peers are compared with the text install.env carries for it.
    let exports = LazyCell::new(|| {
        let mut exports = emit::build_exports_map(config, stack_offset_of(config));
        emit::resolve_cross_references(&mut exports);
        exports
    });
    let mut lanes = Vec::new();
    for name in names {
        let Some(node) = nodes.get(name) else {
            continue;
        };
        let word = |key| node.get(key).and_then(Value::as_str).unwrap_or_default();
        let model = word("model");
        let Some(found) = local
            .captures(word("endpoint"))
            .filter(|_| !model.is_empty())
        else {
            continue;
        };
        let key = found.get(1).map(|key| key.as_str().to_lowercase());
        if every && !key.as_deref().is_some_and(|key| open.contains(key)) {
            continue;
        }
        let port = match key {
            Some(key) => need(config, &format!("ports.{key}"), Value::as_integer)?,
            None => found[2].parse()?,
        };
        let model = expand_refs_with(model, |name| exports.get(name).cloned())?;
        if model.contains("${") {
            return Err(format!("the model of [nodes.{name}] does not resolve").into());
        }
        let lane = name.strip_prefix("local-").unwrap_or(name).to_owned();
        put(&mut lanes, lane, Lane { port, model, node });
    }
    Ok(lanes)
}

/// The model a peer's lane answers with: this machine's own for that lane, else the model of a lane that serves
/// exactly one (a machine may run another tier there). An id with a "/" only passes a question on to another lane.
fn lane_model<'a>(own: &'a str, served: &'a [String]) -> Option<&'a str> {
    let one = match served {
        _ if !own.contains('/') && served.iter().any(|id| id == own) => own,
        [one] => one,
        _ => return None,
    };
    (!one.is_empty() && !one.contains('/')).then_some(one)
}

/// The model ids `endpoint` lists; none when it is off or answers anything else.
fn served_models(endpoint: &str, timeout: Duration) -> Vec<String> {
    let ask = || {
        let reply = support::http("GET", &format!("{endpoint}/models"), &[], None, timeout).ok()?;
        let reply: Json = serde_json::from_slice(&reply.body)
            .ok()
            .filter(|_| reply.status < 300)?;
        let Some(Json::List(rows)) = reply.get("data") else {
            return None;
        };
        let ids = rows
            .iter()
            .map(|row| Some(row.get("id")?.as_str()?.to_owned()));
        ids.collect::<Option<_>>()
    };
    ask().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// A peer lane on loopback that lists `ids` for as long as the test runs.
    fn serve(ids: &str) -> u16 {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let body = ids.to_owned();
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let _ = request.respond(tiny_http::Response::from_string(&body));
            }
        });
        port
    }

    fn config(text: &str) -> Value {
        toml::from_str(text).unwrap()
    }

    fn trusted() -> BTreeSet<String> {
        ["tag:mios-blade".into(), "tag:mios-dev".into()].into()
    }

    #[test]
    fn only_the_owners_mios_machines_count() {
        let status = |own: &str| {
            let peers = r#"
                "a":{"DNSName":"MIOS-x1.net.","UserID":1,"TailscaleIPs":["100.64.0.2","fd7a::1"]},
                "b":{"DNSName":"","HostName":"mios-x2","UserID":1,"TailscaleIPs":["100.64.0.3"]},
                "c":{"DNSName":"pixel.net.","UserID":1,"TailscaleIPs":["100.64.0.4"]},
                "d":{"DNSName":"mios-stranger.net.","UserID":2,"TailscaleIPs":["100.64.0.5"]},
                "e":{"DNSName":"mios-dev.net.","UserID":9,"Tags":["tag:mios-dev"],"TailscaleIPs":["100.64.0.6"]},
                "f":{"DNSName":"mios-far.other.","UserID":9,"Tags":["tag:mios-dev"],"TailscaleIPs":["100.64.0.7"]},
                "g":{"DNSName":"mios-odd.net.","UserID":9,"Tags":["tag:other"],"TailscaleIPs":["100.64.0.8"]}"#;
            Json::parse(&format!(r#"{{"Self":{own},"Peer":{{{peers}}}}}"#)).unwrap()
        };
        let names = |own: &str, pattern: &str| -> Vec<String> {
            let found = machines(&status(own), pattern, &trusted()).unwrap();
            found
                .into_iter()
                .map(|(name, ip)| format!("{name} {ip}"))
                .collect()
        };
        let person = r#"{"DNSName":"mios-new.net.","UserID":1}"#;
        let blade = r#"{"DNSName":"mios-new.net.","UserID":9,"Tags":["tag:mios-blade"]}"#;
        let other = r#"{"DNSName":"mios-new.net.","UserID":9,"Tags":["tag:other"]}"#;
        assert_eq!(
            names(person, "mios-*"),
            ["mios-x1 100.64.0.2", "mios-x2 100.64.0.3"]
        );
        assert_eq!(names(person, "mios-?[!2]"), ["mios-x1 100.64.0.2"]);
        assert!(names(person, "mios-[").is_empty());
        assert_eq!(names(blade, "mios-*"), ["mios-dev 100.64.0.6"]);
        assert!(names(other, "mios-*").is_empty());
        assert!(machines(&Json::parse("{}").unwrap(), "*", &trusted()).is_err());
    }

    #[test]
    fn the_lane_file_follows_the_other_machines() {
        let heavy = serve(r#"{"data":[{"id":"mios-heavy"},{"id":"other"}]}"#);
        let cpu = serve(r#"{"data":[{"id":"another-tier 😀"}]}"#);
        let proxy = serve(r#"{"data":[{"id":"cpu-node/x"}]}"#);
        let broken = serve(r#"{"data":[{"id":1}]}"#);
        let mut text = "[tailscale.ai_lanes]\nhosts = 'mios-*'\ntimeout_s = 4\nnodes = ['local-heavy', 'cpu', 'proxy', 'broken', 'absent']\n".to_owned();
        for (name, port) in [
            ("local-heavy", heavy),
            ("cpu", cpu),
            ("proxy", proxy),
            ("broken", broken),
        ] {
            text += &format!("[nodes.{name}]\nendpoint = 'http://localhost:{port}/v1'\nmodel = 'mios-heavy'\nlane = 'gpu'\napi = 'llamacpp'\n");
        }
        let config = config(&text);
        let status = r#"{"Self":{"UserID":1},"Peer":{"a":{"DNSName":"mios-x1.net.","UserID":1,"TailscaleIPs":["127.0.0.1"]}}}"#;
        let status = Json::parse(status).unwrap();
        let host = tempfile::tempdir().unwrap();
        let out = host.path().join(OUT);
        let run = |status: &Json| refresh(host.path(), &config, status, &trusted());
        assert!(run(&status).is_err(), "no directory to write to");
        fs::create_dir(host.path().join("mios.d")).unwrap();

        // An entry of a lane that is off stays as it was; one of a lane that moved or left does not.
        let kept = format!("\n[nodes.mios-x1-broken]\nendpoint = \"http://127.0.0.1:{broken}/v1\"\nmodel = \"m\\u00e9\"\nzeta = true\nlane = \"gpu\"\n");
        let gone = "\n[nodes.mios-x1-proxy]\nendpoint = \"http://127.0.0.1:1/v1\"\n";
        fs::write(&out, format!("{kept}{gone}")).unwrap();
        run(&status).unwrap();
        let lane = |lane: &str, port: u16, model: &str| {
            format!("\n[nodes.mios-x1-{lane}]\nendpoint = \"http://127.0.0.1:{port}/v1\"\nmodel = \"{model}\"\nlane = \"gpu\"\napi = \"llamacpp\"\nblade = \"mios-x1\"\nsub_lane = \"mios-x1-{lane}\"\nrole = \"research\"\nhealth_gate = true\n")
        };
        let head = "# Written by mios-mesh-lanes: the AI lanes of the other MiOS machines on this tailnet.\n";
        let (heavy_lane, cpu_lane) = (
            lane("heavy", heavy, "mios-heavy"),
            lane("cpu", cpu, "another-tier 😀"),
        );
        assert_eq!(
            fs::read_to_string(&out).unwrap(),
            format!("{head}{heavy_lane}{cpu_lane}{kept}")
        );
        let written = fs::metadata(&out).unwrap();
        assert_eq!(written.mode() & 0o777, 0o644);

        run(&status).unwrap();
        assert_eq!(
            fs::metadata(&out).unwrap().ino(),
            written.ino(),
            "same text, same file"
        );

        let mine = format!("[nodes.mine]\nendpoint = 'http://127.0.0.1:{heavy}/v1/'\n");
        fs::write(host.path().join("mios.d/10-mine.toml"), mine).unwrap();
        run(&status).unwrap();
        assert_eq!(
            fs::read_to_string(&out).unwrap(),
            format!("{head}{cpu_lane}{kept}")
        );

        let odd = text
            .replace("nodes.cpu]", "nodes.'a.b c']")
            .replace("'cpu'", "'a.b c'");
        refresh(host.path(), &self::config(&odd), &status, &trusted()).unwrap();
        let written: Value = toml::from_str(&fs::read_to_string(&out).unwrap()).unwrap();
        let odd = &written["nodes"]["mios-x1-a.b c"];
        assert_eq!(odd["model"].as_str(), Some("another-tier 😀"));

        fs::write(host.path().join("mios.toml"), "token = \"hunter2\n").unwrap();
        let error = run(&status).unwrap_err().to_string();
        assert!(
            error.contains("mios.toml") && !error.contains("hunter2"),
            "{error}"
        );
        fs::remove_file(host.path().join("mios.toml")).unwrap();

        run(&Json::parse(r#"{"Self":{"UserID":1},"Peer":null}"#).unwrap()).unwrap();
        assert_eq!(fs::read_to_string(&out).unwrap(), head);
    }

    #[test]
    fn without_a_list_every_lane_the_tailnet_reaches_is_a_template() {
        let mut config = config(
            r#"
            [ai]
            micro_model = "tiny"
            [firewall]
            open_ports = ["llm_light"]
            [ports]
            llm_light = 8500
            llm_igpu = 8540
            [tailscale.ai_lanes]
            nodes = []
            [nodes.local-light]
            endpoint = "http://localhost:${MIOS_PORTS_LLM_LIGHT}/v1"
            model = "${MIOS_AI_MICRO_MODEL}"
            [nodes.local-closed]
            endpoint = "http://localhost:${MIOS_PORTS_LLM_IGPU}/v1"
            model = "m"
            [nodes.far]
            endpoint = "http://10.0.0.1:${MIOS_PORTS_LLM_LIGHT}/v1"
            model = "m"
            [nodes.hardware]
            pins = [4]"#,
        );
        let lanes = lane_templates(&config).unwrap();
        let lanes: Vec<_> = lanes
            .iter()
            .map(|(name, l)| (name.as_str(), l.port, l.model.as_str()))
            .collect();
        assert_eq!(lanes, [("light", 8500, "tiny")]);
        config["nodes"]["local-light"]["model"] = Value::String("${MIOS_NO_SUCH_KEY}".into());
        assert!(lane_templates(&config).is_err());
    }

    #[test]
    fn the_shipped_lanes_are_every_local_one_the_tailnet_reaches() {
        let root = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
        let read = |file: &str| fs::read_to_string(root.join(file)).unwrap();
        let mut config = config(&read("usr/share/mios/mios.toml"));
        let listed = at(&config, "tailscale.ai_lanes.nodes").and_then(Value::as_array);
        assert!(listed.unwrap().is_empty(), "the vendor list is derived");
        let mut expected = BTreeSet::new();
        for port in at(&config, "firewall.open_ports")
            .and_then(Value::as_array)
            .unwrap()
        {
            let port = port.as_str().unwrap();
            let address = format!(":${{MIOS_PORTS_{}}}/", port.to_uppercase());
            for (name, node) in config["nodes"].as_table().unwrap() {
                let word = |key| node.get(key).and_then(Value::as_str).unwrap_or_default();
                if word("endpoint").contains(&address) && !word("model").is_empty() {
                    expected.insert(name.trim_start_matches("local-").to_owned());
                }
            }
        }
        let names = |config: &Value| -> BTreeSet<String> {
            let lanes = lane_templates(config).unwrap();
            lanes.into_iter().map(|(name, _)| name).collect()
        };
        assert!(!expected.is_empty());
        assert_eq!(names(&config), expected);
        config["firewall"]["open_ports"] = Value::Array(Vec::new());
        assert!(names(&config).is_empty());
        // The running agent pipe reads the new lanes without a restart.
        assert!(read("usr/lib/mios/agent-pipe/server.py").contains(&format!("\"/etc/mios/{OUT}\"")));
    }

    #[test]
    fn a_lane_that_only_passes_questions_on_does_not_count() {
        for (own, served, model) in [
            ("a", &["b", "a"][..], Some("a")),
            ("a", &["b"], Some("b")),
            ("a", &["b", "c"], None),
            ("a", &["cpu-node/x"], None),
            ("cpu-node/x", &["cpu-node/x", "embedder"], None),
            ("a", &[], None),
        ] {
            let served: Vec<String> = served.iter().map(|id| (*id).to_owned()).collect();
            assert_eq!(lane_model(own, &served), model, "{own} {served:?}");
        }
    }

    #[test]
    fn without_a_trusted_policy_nobody_is_asked() {
        let host = tempfile::tempdir().unwrap();
        let config = config("");
        let asked = || panic!("the tailnet was asked");
        assert!(sync(host.path(), &config, Err("fixture".into()), asked).is_err());
        let off = || Err("off".into());
        assert!(sync(host.path(), &config, Ok(trusted()), off).is_ok());
        assert_eq!(fs::read_dir(host.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_status_command_that_fails_or_talks_nonsense_is_no_tailnet() {
        assert!(tailnet_status(&["sh", "-c", "test -p /dev/stdin && echo {}"]).is_ok());
        assert!(tailnet_status(&["false"]).is_err());
        assert!(tailnet_status(&["echo"]).is_err());
        assert!(tailnet_status(&["mios-no-such-command"]).is_err());
    }
}
