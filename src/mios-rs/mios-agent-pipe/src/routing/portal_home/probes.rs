// AI-hint: Every live probe behind the Portal home: tailnet, units, lanes, web apps, other Portals, this machine's system facts, and the published session inventory.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, src/mios-rs/mios-agent-pipe/src/portal_status.rs, src/mios-rs/miosd/src/sessions.rs
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::CString,
    path::Path,
    process::Stdio,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use futures_util::future::join_all;
use regex::Regex;
use serde_json::{json, Map, Value};

use super::{
    blocking, entries, name, on, pattern, rows, str_map, str_of, strs, text, text_or_null,
    MAX_LIST, MAX_OUT, MAX_TEXT,
};
use crate::{
    app::App,
    http,
    kernel::config::Config,
    portal_status, py,
    routing::{portal, vision::splitlines},
};

const MAX_SNAPSHOT: u64 = 1 << 20;
const UNIT_PROPERTIES: [&str; 10] = [
    "Id",
    "LoadState",
    "ActiveState",
    "SubState",
    "UnitFileState",
    "Description",
    "Result",
    "ConditionResult",
    "ConditionTimestampMonotonic",
    "FragmentPath",
];
const LOCAL_FS: [&str; 6] = ["btrfs", "ext4", "f2fs", "vfat", "xfs", "zfs"];
const NETWORK_FS: [&str; 10] = [
    "9p",
    "ceph",
    "cifs",
    "fuse.ceph",
    "fuse.sshfs",
    "glusterfs",
    "nfs",
    "nfs4",
    "smb3",
    "virtiofs",
];

/// (exit code, stdout) of a probe program; -1 and nothing when it is absent or hangs, nothing when it says too much.
pub(super) async fn run(argv: &[&str], timeout: f64) -> (i32, Vec<u8>) {
    let failed = (-1, Vec::new());
    let Some((program, args)) = argv.split_first() else {
        return failed;
    };
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let limit = Duration::try_from_secs_f64(timeout).unwrap_or_default();
    match tokio::time::timeout(limit, command.output()).await {
        Ok(Ok(done)) => {
            let said = if done.stdout.len() <= MAX_OUT {
                done.stdout
            } else {
                Vec::new()
            };
            (done.status.code().unwrap_or(-1), said)
        }
        _ => failed,
    }
}

fn read(path: impl AsRef<Path>, limit: u64) -> String {
    use std::io::Read;
    let mut bytes = Vec::new();
    match std::fs::File::open(path).and_then(|file| file.take(limit).read_to_end(&mut bytes)) {
        Ok(_) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => String::new(),
    }
}

// ---- the tailnet and the other machines -------------------------------------------------------------

/// `tailscale status --json` reduced to names, MagicDNS names, OS, tags, online and the first address, IPv4 if any.
fn parse_tailnet(raw: &[u8]) -> Option<Value> {
    let node = |p: &Value| {
        let host = name(&p["HostName"]);
        if host.is_empty() {
            return None;
        }
        let ips = strs(&p["TailscaleIPs"], 4);
        let address = ips.iter().find(|ip| ip.contains('.')).or(ips.first());
        Some(
            json!({"name": host, "dns_name": name(&p["DNSName"]), "os": text(&p["OS"], 32), "tags": strs(&p["Tags"], 16),
                    "online": on(&p["Online"]), "address": address.map_or("", String::as_str)}),
        )
    };
    let doc: Value = serde_json::from_str(&String::from_utf8_lossy(raw)).ok()?;
    if !doc.is_object() {
        return None;
    }
    let peers: Vec<_> = entries(&doc["Peer"])
        .take(MAX_LIST)
        .filter_map(|(_, p)| node(p))
        .collect();
    let mut suffix = name(&doc["MagicDNSSuffix"]);
    if suffix.is_empty() {
        suffix = name(&doc["CurrentTailnet"]["MagicDNSSuffix"]);
    }
    Some(json!({"suffix": suffix, "self": node(&doc["Self"]), "peers": peers}))
}

/// This machine's view of the tailnet, or null while `tailscale` does not give one.
pub(crate) async fn tailnet(timeout: f64) -> Value {
    let (code, said) = run(&["tailscale", "status", "--json"], timeout).await;
    let said = (code == 0).then_some(said);
    said.and_then(|said| parse_tailnet(&said)).into()
}

/// Whether [nanokvm].devices names this host: a KVM device, never a MiOS node.
pub(super) fn is_device(host: &Value, ssot: &Value) -> bool {
    let named = str_of(&host["name"]).to_lowercase();
    let dns = str_of(&host["dns_name"]).to_lowercase();
    let dns = dns.split('.').next().unwrap_or("");
    rows(&ssot["nanokvm"]["devices"]).iter().any(|device| {
        let device = str_of(device).to_lowercase();
        device == named || device == dns
    })
}

/// {MagicDNS name or address: Portal URL} of the MiOS machines that are on, where links.ts portalRoot sends the browser.
fn portal_probe_targets(ssot: &Value, tailnet: &Value) -> Map<String, Value> {
    let route = &ssot["serve"]["routes"]["portal"];
    let front = on(&ssot["serve"]["enabled"])
        && on(&route["enabled"])
        && route["proto"] == "https"
        && on(&route["front_door"]);
    let is_node = |p: &Value| {
        let os = str_of(&p["os"]).to_lowercase();
        let tagged = rows(&p["tags"])
            .iter()
            .any(|tag| rows(&ssot["host_tags"]).contains(tag));
        tagged
            || rows(&ssot["node_os"])
                .iter()
                .any(|node| str_of(node).to_lowercase() == os)
    };
    let mut out = Map::new();
    for p in rows(&tailnet["peers"]) {
        let dns = str_of(&p["dns_name"]);
        let host = if dns.is_empty() {
            str_of(&p["address"])
        } else {
            dns
        };
        if !on(&p["online"]) || host.is_empty() || is_device(p, ssot) || !is_node(p) {
            continue;
        }
        let url = if front && !dns.is_empty() {
            format!("https://{dns}/login")
        } else {
            format!("http://{host}:{}/login", ssot["ports"]["agent_pipe"])
        };
        out.insert(host.into(), url.into());
    }
    out
}

/// {[tailscale.services] name: its shared address} of every name with a web page, whichever machine serves it: this
/// machine's switches say what it offers, not what the mesh does (links.ts serviceHref).
fn service_probe_targets(ssot: &Value, tailnet: &Value) -> Map<String, Value> {
    let suffix = str_of(&tailnet["suffix"]).trim_matches('.');
    let web = |route: &Value| ssot["serve"]["routes"][str_of(route)]["proto"] == "https";
    entries(&ssot["services"]["items"])
        .filter(|(_, s)| !suffix.is_empty() && rows(&s["routes"]).iter().any(web))
        .map(|(label, _)| (label.clone(), format!("https://{label}.{suffix}/").into()))
        .collect()
}

/// (ports key, scheme, port, path) of every https serve route and port-templated [urls] entry, minus hide_apps.
pub(super) fn app_probe_targets(
    ssot: &Value,
    urls: &Map<String, Value>,
) -> Vec<(String, String, i64, String)> {
    static LOCAL: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"^(https?)://(?:localhost|127\.0\.0\.1):\$\{MIOS_PORTS_([A-Z0-9_]+)\}(/\S*)?$")
    });
    let home = &ssot["home"];
    let hidden = |key: &str| rows(&home["hide_apps"]).iter().any(|hide| hide == key);
    let mut out: Vec<(String, String, i64, String)> = Vec::new();
    let mut add = |id: &str, key: &str, scheme: &str, path: &str| {
        let Some(port) = ssot["ports"][key]
            .as_i64()
            .filter(|_| !hidden(id) && !hidden(key))
        else {
            return;
        };
        let path = home["app_paths"][key].as_str().unwrap_or(path);
        let row = (key.to_owned(), scheme.to_owned(), port, path.to_owned());
        match out.iter_mut().find(|have| have.0 == key) {
            Some(have) => *have = row,
            None => out.push(row),
        }
    };
    for (id, route) in entries(&ssot["serve"]["routes"]) {
        if route["proto"] == "https" {
            add(id, str_of(&route["upstream"]), "http", "/");
        }
    }
    for (id, url) in urls {
        if let Some(found) = LOCAL.captures(str_of(url)) {
            let path = found.get(3).map_or("/", |path| path.as_str());
            add(id, &found[2].to_lowercase(), &found[1], path);
        }
    }
    out
}

/// One GET. `models` also lists what a lane serves; `plain` asks again without TLS, since `tailscale serve` proxies
/// plain HTTP and a loopback listener may speak only that.
async fn http_probe(
    mut url: String,
    models: bool,
    plain: bool,
    timeout: f64,
    verify: bool,
) -> Value {
    let limit = Duration::try_from_secs_f64(timeout).unwrap_or_default();
    loop {
        let start = Instant::now();
        let ask = async {
            // The client allows the connect and the read limit together for the headers; a probe gets one of them.
            let asked = http::get(&url).timeout(timeout).verify(verify).send();
            let reply = tokio::time::timeout(limit, asked)
                .await
                .map_err(|_| http::Error::ReadTimeout("no answer in time".into()))??;
            let status = reply.status;
            Ok::<_, http::Error>((status, reply.bytes().await?))
        };
        let answer = ask.await;
        let ms = start.elapsed().as_millis() as u64;
        match (answer, url.strip_prefix("https://")) {
            (Ok((status, body)), _) => {
                let mut out = json!({"ok": status < 500, "ms": ms, "status": status});
                let list = (models && status < 400).then(|| served(&body)).flatten();
                if let Some(list) = list {
                    out["models"] = list.into();
                }
                return out;
            }
            (Err(_), Some(rest)) if plain => url = format!("http://{rest}"),
            (Err(_), _) => return json!({"ok": false, "ms": ms}),
        }
    }
}

/// The model names of a /v1/models answer; None when it is not one.
fn served(body: &[u8]) -> Option<Vec<String>> {
    let doc = portal_status::parse(body)?;
    if py::truthy(&doc) && !doc.is_object() {
        return None;
    }
    let ids = rows(&doc["data"]).iter().take(8).map(|m| &m["id"]);
    Some(
        ids.filter(|id| py::truthy(id))
            .map(|id| py::head(&py::str(id), 96).to_owned())
            .collect(),
    )
}

// ---- this machine -----------------------------------------------------------------------------------

/// `systemctl show` blocks as {unit: state}. `unmet` holds the start conditions of a unit that was skipped for them.
/// Reads unit files, so call it off the async threads.
fn parse_units(raw: &str) -> Map<String, Value> {
    static CONDITION: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?m)^Condition([A-Za-z]+=\S.*)$"));
    let mut out = Map::new();
    for block in raw.split("\n\n") {
        let kv: HashMap<_, _> = splitlines(block)
            .into_iter()
            .filter_map(|line| line.split_once('='))
            .collect();
        let get = |key: &str| kv.get(key).copied().unwrap_or("");
        if get("Id").is_empty() {
            continue;
        }
        let mut unmet: Vec<String> = Vec::new();
        // ConditionResult is also "no" before the first start, when ConditionTimestampMonotonic is still 0.
        if get("ConditionResult") == "no"
            && !["", "0"].contains(&get("ConditionTimestampMonotonic"))
        {
            let unit = read(get("FragmentPath"), 1 << 18);
            unmet.extend(
                CONDITION
                    .captures_iter(&unit)
                    .take(3)
                    .map(|found| found[1].to_owned()),
            );
            if unmet.is_empty() {
                unmet.push("a start condition".into());
            }
        }
        let state = json!({"load": get("LoadState"), "active": get("ActiveState"), "sub": get("SubState"),
                           "file": get("UnitFileState"), "desc": py::head(get("Description"), MAX_TEXT),
                           "result": py::head(get("Result"), 32), "unmet": unmet});
        out.insert(get("Id").into(), state);
    }
    out
}

fn first(text: &str, line: &Regex) -> String {
    line.captures(text)
        .map_or_else(String::new, |found| found[1].to_owned())
}

/// The sum of one whitespace-separated column.
fn column(lines: &[Vec<&str>], at: usize) -> u64 {
    lines
        .iter()
        .filter_map(|v| v.get(at)?.parse::<u64>().ok())
        .sum()
}

/// What this machine is, and its counters since boot (the page turns two readings into a rate).
fn system_facts() -> Map<String, Value> {
    static RELEASE: LazyLock<Regex> = LazyLock::new(|| pattern(r#"(?m)^PRETTY_NAME="?([^"\n]+)"#));
    static CPU: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?m)^model name\s*:\s*(.+)$"));
    static SELF_BUILT: LazyLock<Regex> =
        LazyLock::new(|| pattern("(?i)^(?:system product|to be filled|default string|$)"));
    static NETWORK: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?m)^\s*(\S+):(.+)$"));
    static SWAP: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?m)^(Swap(?:Total|Free)):\s+([0-9]+)"));
    let mut out = Map::new();
    out.insert(
        "kernel".into(),
        read("/proc/sys/kernel/osrelease", 200).trim().into(),
    );
    let dmi = |key: &str| {
        read(format!("/sys/class/dmi/id/{key}"), 200)
            .trim()
            .to_owned()
    };
    let mut product = dmi("product_name");
    if SELF_BUILT.is_match(&product) {
        product = dmi("board_name");
    }
    for (key, value) in [
        ("os", first(&read("/etc/os-release", 1 << 18), &RELEASE)),
        ("cpu_model", first(&read("/proc/cpuinfo", 8192), &CPU)),
        (
            "model",
            format!("{} {product}", dmi("sys_vendor")).trim().to_owned(),
        ),
    ] {
        if !value.is_empty() {
            out.insert(key.into(), py::head(&value, MAX_TEXT).into());
        }
    }
    let stat = read("/proc/stat", 4096);
    let ticks = stat
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .skip(1)
        .take(8);
    let ticks: Vec<u64> = ticks.filter_map(|v| v.parse().ok()).collect();
    if ticks.len() >= 5 {
        let all: u64 = ticks.iter().sum();
        // busy = not idle and not waiting for a disk
        out.insert("cpu_ticks".into(), json!([all - ticks[3] - ticks[4], all]));
    }
    let memory = read("/proc/meminfo", 1 << 18);
    let swap: HashMap<_, _> = SWAP
        .captures_iter(&memory)
        .map(|found| (found[1].to_owned(), found[2].parse().unwrap_or(0.0)))
        .collect();
    let swap = |key: &str| swap.get(key).copied().unwrap_or(0.0_f64);
    if swap("SwapTotal") > 0.0 {
        let used = 100.0 - 100.0 * swap("SwapFree") / swap("SwapTotal");
        out.insert(
            "swap_used_pct".into(),
            (used.round_ties_even() as i64).into(),
        );
    }
    let network = read("/proc/net/dev", 1 << 18);
    let network: Vec<Vec<&str>> = NETWORK
        .captures_iter(&network)
        .filter_map(|found| Some((found.get(1)?.as_str(), found.get(2)?.as_str())))
        .filter(|(name, _)| Path::new(&format!("/sys/class/net/{name}/device")).exists())
        .map(|(_, counters)| counters.split_whitespace().collect())
        .collect();
    out.insert(
        "net_bytes".into(),
        json!([column(&network, 0), column(&network, 8)]),
    );
    let disks = read("/proc/diskstats", 1 << 18);
    let disks: Vec<Vec<&str>> = disks
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|v| v.len() > 9 && Path::new(&format!("/sys/block/{}/device", v[2])).exists())
        .collect();
    out.insert(
        "disk_bytes".into(),
        json!([512 * column(&disks, 5), 512 * column(&disks, 9)]),
    );
    out
}

/// /proc/self/mountinfo as one row per device (its shortest mount point) and per network mount, sizes still unknown.
fn parse_volumes(mountinfo: &str) -> Vec<Value> {
    let mut found: Vec<(&str, String, &str)> = Vec::new();
    for line in mountinfo.lines() {
        let (left, right) = line.split_once(" - ").unwrap_or((line, ""));
        let (Some(mount), mut right) = (left.split_whitespace().nth(4), right.split_whitespace())
        else {
            continue;
        };
        let (Some(kind), Some(source)) = (right.next(), right.next()) else {
            continue;
        };
        if !LOCAL_FS.contains(&kind) && !NETWORK_FS.contains(&kind) {
            continue;
        }
        let mount = py::head(&mount.replace("\\040", " "), MAX_TEXT).to_owned();
        match found.iter_mut().find(|row| row.0 == source) {
            Some(row) if py::len(&mount) < py::len(&row.1) => *row = (source, mount, kind),
            Some(_) => {}
            None => found.push((source, mount, kind)),
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found.truncate(MAX_LIST);
    let row = |(source, mount, kind): (&str, String, &str)| {
        json!({"mount": mount, "source": py::head(source, MAX_TEXT), "type": kind, "size_gb": null, "used_pct": null,
               "network": NETWORK_FS.contains(&kind)})
    };
    found.into_iter().map(row).collect()
}

/// The mounted file systems with their use. A network one is never measured: a dead server would hang the call.
fn volumes() -> Vec<Value> {
    let mut volumes = parse_volumes(&read("/proc/self/mountinfo", 1 << 18));
    for v in volumes.iter_mut().filter(|v| !on(&v["network"])) {
        let Some(st) = CString::new(str_of(&v["mount"])).ok().and_then(|path| {
            // SAFETY: statvfs is plain numbers, so zeroes are a valid value; `path` is NUL-terminated and outlives the call.
            let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
            (unsafe { libc::statvfs(path.as_ptr(), &mut st) } == 0 && st.f_blocks > 0).then_some(st)
        }) else {
            continue;
        };
        let used = st.f_blocks.saturating_sub(st.f_bfree) as f64;
        let size = st.f_blocks as f64 * st.f_frsize as f64 / 1e9;
        let share = 100.0 * used / (used + st.f_bavail as f64).max(1.0);
        v["size_gb"] = (size.round_ties_even() as i64).into();
        v["used_pct"] = (share.round_ties_even() as i64).into();
    }
    volumes
}

/// `ip -j -s address` as the interfaces a person knows: no loopback, no container ends; global addresses only.
fn parse_interfaces(raw: &[u8]) -> Option<Vec<Value>> {
    let doc = portal_status::parse(raw)?;
    let known = rows(&doc).iter().filter_map(|i| {
        let name = text(&i["ifname"], 32);
        if name.is_empty() || i["link_type"] == "loopback" || name.starts_with("veth") {
            return None;
        }
        let speed = if name.contains('/') { String::new() } else { read(format!("/sys/class/net/{name}/speed"), 16) };
        let speed = speed.trim().parse::<u32>().ok().filter(|speed| *speed > 0);
        let up = i["operstate"] == "UP"
            || i["operstate"] == "UNKNOWN" && rows(&i["flags"]).iter().any(|flag| flag == "UP");
        let global = rows(&i["addr_info"]).iter().filter(|a| a["scope"] == "global");
        let addresses: Vec<_> = global.take(8).map(|a| text(&a["local"], 64)).collect();
        let bytes = |way: &str| py::int(&i["stats64"][way]["bytes"]).unwrap_or(0);
        Some(json!({"name": name, "state": if up { "up" } else { "down" }, "speed_mbps": speed, "addresses": addresses,
                    "rx": bytes("rx"), "tx": bytes("tx")}))
    });
    Some(known.take(MAX_LIST).collect())
}

/// The Portal's container snapshot as rows: name, state, image and host ports; never its command or environment.
fn containers(podman: &Value) -> Vec<Value> {
    let mut ports: HashMap<&str, BTreeSet<i64>> = HashMap::new();
    for (port, c) in entries(&podman["port"]) {
        if let Ok(port) = port.parse() {
            ports
                .entry(str_of(&c["container"]))
                .or_default()
                .insert(port);
        }
    }
    let named: BTreeMap<_, _> = entries(&podman["name"]).collect();
    let row = |(name, c): (&String, &Value)| {
        let ports = ports
            .get(str_of(&c["container"]))
            .into_iter()
            .flatten()
            .take(8);
        json!({"name": py::head(name, 96), "state": text(&c["state"], 32), "image": text(&c["image"], MAX_TEXT),
               "ports": ports.collect::<Vec<_>>()})
    };
    named.into_iter().take(4 * MAX_LIST).map(row).collect()
}

/// The records of the passwd or group database. A static binary sees only the file; getent also knows the accounts that
/// other sources of nsswitch.conf have.
async fn records(table: &str, key: Option<&str>, timeout: f64) -> Vec<Vec<String>> {
    let argv: Vec<&str> = ["getent", "--", table].into_iter().chain(key).collect();
    let (code, mut said) = run(&argv, timeout).await;
    if code == -1 {
        said = tokio::fs::read(format!("/etc/{table}"))
            .await
            .unwrap_or_default();
    }
    let said = String::from_utf8_lossy(&said);
    said.lines()
        .map(|line| line.split(':').map(str::to_owned).collect())
        .collect()
}

/// The accounts that can sign in here, from passwd records: names and roles; no password field is read.
fn accounts(users: &[Vec<String>], admins: &[&str]) -> Vec<Value> {
    const NO_LOGIN: [&str; 7] = [
        "nologin",
        "false",
        "sync",
        "halt",
        "shutdown",
        "git-shell",
        "",
    ];
    let mut out = Vec::new();
    for user in users {
        let [name, _password, uid, _group, gecos, _home, shell] = &user[..] else {
            continue;
        };
        let shell = shell.rsplit('/').next().unwrap_or("");
        let Some(uid) = uid
            .parse::<u32>()
            .ok()
            .filter(|uid| *uid == 0 || (1000..60000).contains(uid))
        else {
            continue;
        };
        if NO_LOGIN.contains(&shell) {
            continue;
        }
        let role = match name.split('-').next() {
            _ if uid == 0 => "system administrator",
            Some("mios") => "MiOS system account",
            _ => "person",
        };
        let full = gecos.split(',').next().unwrap_or("");
        out.push(
            json!({"name": py::head(name, 64), "full": py::head(full, MAX_TEXT), "uid": uid,
                        "admin": uid == 0 || admins.contains(&name.as_str()), "role": role}),
        );
    }
    out.sort_by_key(|a| (a["uid"] == 0, str_of(&a["name"]).to_owned()));
    out.truncate(MAX_LIST);
    out
}

// ---- the operator's published sessions ----------------------------------------------------------------

fn no_sessions(state: &str, detail: &str) -> Value {
    json!({"state": state, "detail": detail, "age_s": null, "nodes": [], "systems": [], "nested": []})
}

fn sessions(value: &Value) -> Vec<Value> {
    let named = rows(value)
        .iter()
        .take(MAX_LIST)
        .filter(|s| s["name"].is_string());
    let row = |s: &Value| {
        let windows = s["windows"].as_i64().unwrap_or(0);
        let mut row = json!({"name": text(&s["name"], 96), "windows": windows, "attached": on(&s["attached"])});
        if s["unavailable"].is_string() {
            row["unavailable"] = text(&s["unavailable"], MAX_TEXT).into();
        }
        row
    };
    named.map(row).collect()
}

/// The operator's `miosd sessions --list` snapshot, whitelisted again field by field. `notes`, [portal.home.node_notes],
/// say what a machine without MiOS sessions is for, in place of the error that asking it for sessions gives.
fn parse_sessions(
    raw: &[u8],
    age_s: Option<i64>,
    stale_after_s: i64,
    notes: &Map<String, Value>,
) -> Value {
    let Some(doc) = portal_status::parse(raw) else {
        return no_sessions("corrupt", "snapshot unreadable");
    };
    if !doc["nodes"].is_array() {
        return no_sessions("corrupt", "snapshot schema mismatch");
    }
    let some = |value| {
        rows(value)
            .iter()
            .take(MAX_LIST)
            .filter(|row| row.is_object())
    };
    let nodes: Vec<_> = some(&doc["nodes"])
        .filter(|n| !name(&n["name"]).is_empty())
        .map(|n| {
            let named = name(&n["name"]);
            let note = notes.get(&named);
            let error = note.map_or_else(|| text_or_null(&n["error"], MAX_TEXT), |_| Value::Null);
            json!({"name": named, "address": name(&n["address"]), "local": on(&n["local"]), "online": on(&n["online"]),
                   "note": note.map_or("", str_of), "error": error, "sessions": sessions(&n["sessions"])})
        })
        .collect();
    let systems: Vec<_> = some(&doc["global"]["systems"])
        .map(|s| {
            json!({"selector": text(&s["selector"], 96), "label": text(&s["label"], MAX_TEXT), "ready": on(&s["ready"]),
                   "remote": on(&s["remote"]), "operator": on(&s["operator"]), "error": text(&s["error"], MAX_TEXT)})
        })
        .collect();
    let nested: Vec<_> = some(&doc["nested"])
        .map(|n| {
            json!({"seat": text(&n["seat"], 96), "user": text(&n["user"], 64), "target": text(&n["target"], 96),
                   "sessions": sessions(&n["sessions"])})
        })
        .collect();
    let stale = stale_after_s > 0 && age_s.is_some_and(|age| age > stale_after_s);
    let (state, detail) = if stale {
        ("stale", "snapshot stale")
    } else {
        ("ok", "snapshot fresh")
    };
    json!({"state": state, "detail": detail, "age_s": age_s, "nodes": nodes, "systems": systems, "nested": nested})
}

/// The operator's inventory, <[portal.status].snapshot_dir>/sessions-<uid>.json, which must belong to that uid.
/// `pinned` is the configuration whose directory and operator a person's own settings cannot change.
async fn read_sessions(pinned: Arc<Value>, timeout: f64) -> Value {
    let base = text(&pinned["portal"]["status"]["snapshot_dir"], 256);
    let operator = str_of(&pinned["identity"]["username"]).to_owned();
    let mut uid = None;
    if !base.is_empty() && !operator.is_empty() {
        let found = records("passwd", Some(&operator), timeout).await;
        let own = found.iter().find(|user| user[0] == operator);
        uid = own.and_then(|user| user.get(2)?.parse::<u32>().ok());
    }
    let Some(uid) = uid else {
        return no_sessions("unavailable", "configuration missing or invalid");
    };
    blocking(move || {
        let path = Path::new(&base).join(format!("sessions-{uid}.json"));
        let found = portal_status::read_bounded(&path, MAX_SNAPSHOT, Some(uid));
        let Some(raw) = found.raw else {
            return no_sessions(found.state, found.detail);
        };
        let age = found
            .mtime
            .map(|mtime| ((py::now() - mtime as f64) as i64).max(0));
        let stale = pinned["portal"]["status"]["stale_after_s"]
            .as_i64()
            .unwrap_or(0);
        parse_sessions(
            &raw,
            age,
            stale,
            &str_map(&pinned["portal"]["home"]["node_notes"]),
        )
    })
    .await
}

// ---- all at once ----------------------------------------------------------------------------------------

/// Every live probe at once, each bounded by `timeout`, [portal.home].probe_timeout_s.
pub(super) async fn collect(app: &Arc<App>, merged: &Value, ssot: &Value, timeout: f64) -> Value {
    let verify = app.part::<Config>().probe_verify_tls;
    let probe = |url: String, models, plain| http_probe(url, models, plain, timeout, verify);
    let loopback = text(&merged["network"]["loopback"], 64);
    let host = if loopback.contains(':') {
        format!("[{loopback}]")
    } else {
        loopback.clone()
    };

    let (mut lanes, mut apps) = (Vec::new(), Vec::new());
    if !loopback.is_empty() {
        for lane in rows(&ssot["home"]["lanes"]).iter().map(str_of) {
            if let Some(port) = ssot["ports"][lane].as_i64() {
                lanes.push((lane.to_owned(), format!("http://{host}:{port}/v1/models")));
            }
        }
        for (key, scheme, port, path) in app_probe_targets(ssot, &str_map(&merged["urls"])) {
            apps.push((key, format!("{scheme}://{host}:{port}{path}")));
        }
    }
    let all = |targets: Vec<(String, String)>, models, plain| async move {
        let ask = |(key, url)| async move { (key, probe(url, models, plain).await) };
        join_all(targets.into_iter().map(ask))
            .await
            .into_iter()
            .collect::<Map<_, _>>()
    };
    // The tailnet, then whether each other machine's sign-in page answers; no session goes with the question.
    let mesh = async {
        let tailnet = tailnet(timeout).await;
        let urls = |targets: Map<String, Value>| {
            targets
                .into_iter()
                .map(|(key, url)| (key, str_of(&url).to_owned()))
                .collect::<Vec<_>>()
        };
        let (portals, services) = tokio::join!(
            all(urls(portal_probe_targets(ssot, &tailnet)), false, true),
            all(urls(service_probe_targets(ssot, &tailnet)), false, false),
        );
        (tailnet, portals, services)
    };
    let units = async {
        let named: BTreeSet<&str> = entries(&ssot["units"])
            .map(|(_, unit)| str_of(unit))
            .filter(|unit| !unit.contains("${"))
            .collect();
        if named.is_empty() {
            return Map::new();
        }
        let mut argv = vec!["systemctl", "show"];
        argv.extend(UNIT_PROPERTIES.iter().flat_map(|property| ["-p", property]));
        argv.push("--");
        argv.extend(named);
        let (_, said) = run(&argv, timeout).await;
        blocking(move || parse_units(&String::from_utf8_lossy(&said))).await
    };
    let failed = async {
        let argv = [
            "systemctl",
            "list-units",
            "--state=failed",
            "--plain",
            "--no-legend",
            "--full",
        ];
        let (code, said) = run(&argv, timeout).await;
        let said = String::from_utf8_lossy(&said);
        let units = splitlines(&said)
            .into_iter()
            .filter_map(|line| line.split_whitespace().next());
        let units: Vec<_> = units
            .take(MAX_LIST)
            .map(|unit| py::head(unit, MAX_TEXT).to_owned())
            .collect();
        (code == 0).then_some(units)
    };
    let network = async {
        let (_, said) = run(&["ip", "-j", "-s", "address"], timeout).await;
        blocking(move || parse_interfaces(&said)).await
    };
    let machine = {
        blocking(move || {
            let mut host = portal::host_stats();
            if let Some(host) = host.as_object_mut() {
                host.extend(system_facts());
            }
            (host, volumes())
        })
    };
    let people = async {
        let (users, admins) = tokio::join!(
            records("passwd", None, timeout),
            records("group", Some("wheel"), timeout)
        );
        let admins = admins
            .iter()
            .find(|group| group[0] == "wheel")
            .and_then(|group| group.get(3));
        accounts(
            &users,
            &admins.map_or_else(Vec::new, |names| names.split(',').collect()),
        )
    };
    let sessions = async {
        let app = app.clone();
        let pinned = blocking(move || portal_status::ssot(&app)).await;
        read_sessions(pinned, timeout).await
    };
    let (mesh, units, failed, network, (host, volumes), people, sessions, podman, mut lanes, apps) = tokio::join!(
        mesh,
        units,
        failed,
        network,
        machine,
        people,
        sessions,
        portal::podman_ps(app),
        all(lanes, true, true),
        all(apps, false, true),
    );
    let (tailnet, portals, services) = mesh;
    // A lane that is also shown as an app is judged by its page.
    for (key, answer) in &mut lanes {
        if let Some(page) = apps.get(key) {
            answer.clone_from(page);
        }
    }
    json!({
        "host": host, "tailnet": tailnet, "portals": portals, "services": services, "units": units,
        "failed_units": failed, "volumes": volumes, "network": network, "containers": containers(&podman),
        "accounts": people, "lanes": lanes, "apps": apps, "sessions": sessions,
    })
}

#[cfg(test)]
mod tests;
