// AI-hint: Projects [k3s.cluster] into the k3s config drop-in, the agent-role marker and, on the first server, the shared cluster token.
// AI-related: usr/share/mios/mios.toml, usr/lib/systemd/system/k3s.service, usr/lib/systemd/system/k3s-agent.service, usr/lib/systemd/system/mios-k3s-cluster-config.service, usr/libexec/mios/mios-k3s-agent-guard
// AI-doc: usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md
use crate::support::{quiet_pipe, standard_flags, Json};
use mios_resolver::{layers, merge::deep_merge_table};
use std::{
    fs,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[(NAME, main)];

const NAME: &str = "mios-k3s-cluster-config";
const DOC: &str = r#"Render [k3s.cluster] as a k3s config.yaml.d drop-in.

role = ""            standalone: the drop-in is removed and k3s keeps its upstream defaults.
role = "server-init" the first server of the fleet: `cluster-init: true` (embedded etcd).
role = "server"      a further server: joins `server_url` with the shared token file.
role = "agent"       a worker: joins `server_url` as `k3s agent` (no etcd, no API server).

--check prints the drop-in and writes nothing. Exit 2: a refused configuration.
Exit 3: a joining node has no token file. MIOS_K3S_CONFIG_DIR moves /etc/rancher/k3s."#;

const DROPIN: &str = "config.yaml.d/50-mios-cluster.yaml";
/// The k3s units name this file in ConditionPathExists=.
const AGENT_MARKER: &str = "mios-agent-role";
pub const SERVER_ROLES: [&str; 2] = ["server-init", "server"];

type Failure = (i32, String);

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags(NAME, DOC, args) {
        return code;
    }
    match project(args.iter().any(|arg| arg == "--check")) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err((code, text)) => {
            eprintln!("{NAME}: {text}");
            code
        }
    }
}

fn project(check: bool) -> Result<String, Failure> {
    let doc = base_view().map_err(|text| (1, text))?;
    let dir = std::env::var_os("MIOS_K3S_CONFIG_DIR")
        .map_or_else(|| PathBuf::from("/etc/rancher/k3s"), PathBuf::from);
    settle(&doc, &dir, check)
}

/// Put `doc`'s cluster section into effect under `dir`; `check` only returns the drop-in.
fn settle(doc: &Table, dir: &Path, check: bool) -> Result<String, Failure> {
    let (section, text) = plan(doc).map_err(|text| (2, text))?;
    if check {
        return Ok(text.unwrap_or_else(|| "# standalone: no cluster drop-in\n".into()));
    }
    apply(dir, &section, text).map(|()| String::new())
}

/// Write or remove the drop-in and the marker under `dir`, and mint the first server's token.
fn apply(dir: &Path, section: &Table, text: Option<String>) -> Result<(), Failure> {
    let (dropin, marker) = (dir.join(DROPIN), dir.join(AGENT_MARKER));
    // mios-k3s.container bind-mounts it: it must exist even for a standalone node.
    make_dir(dir, 0o755)?;
    let Some(text) = text else {
        // Both go before anything is printed: a closed stdout must not leave one behind.
        let removed = [(remove(&marker)?, &marker), (remove(&dropin)?, &dropin)];
        for (_, path) in removed.iter().filter(|(gone, _)| *gone) {
            println!("{NAME}: standalone, removed {}", path.display());
        }
        return Ok(());
    };
    let role = string(section, "role").map_err(|text| (2, text))?;
    let token = string(section, "token_file").map_err(|text| (2, text))?;
    let created = ensure_token(Path::new(token), role)?;
    write_atomic(&dropin, &text)?;
    if role != "agent" {
        remove(&marker)?;
    } else if !marker.exists() {
        write_atomic(
            &marker,
            &format!("# Written by {NAME}: [k3s.cluster].role = \"agent\". Do not edit.\n"),
        )?;
    }
    println!(
        "{NAME}: wrote {} (role {role}{})",
        dropin.display(),
        if created { ", new token" } else { "" }
    );
    Ok(())
}

/// Vendor and host tiers only: root takes no cluster membership from a user's file. A layer
/// that exists but cannot be read fails here; skipping it would read as "standalone".
fn base_view() -> Result<Table, String> {
    // An empty override means unset; the resolver would take it as a path and drop that tier.
    for key in [
        "MIOS_VENDOR_TOML",
        "MIOS_TOML",
        "MIOS_VENDOR_TOML_D",
        "MIOS_HOST_TOML_D",
    ] {
        if std::env::var_os(key).is_some_and(|value| value.is_empty()) {
            std::env::remove_var(key);
        }
    }
    let (vendor, vendor_d, host, host_d, ..) = layers::resolve_tier_dirs(None);
    let mut paths = Vec::new();
    for (file, dir) in [(vendor, vendor_d), (host, host_d)] {
        let mut drops: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                name.ends_with(".toml") && !name.starts_with('.')
            })
            .collect();
        drops.sort();
        paths.extend(file.symlink_metadata().is_ok().then_some(file));
        paths.extend(drops);
    }
    merge(&paths)
}

/// Every layer in order. Only syntax can fail a layer: a bad colour or port elsewhere in the
/// file is not a reason to keep k3s down, and an error never quotes the line (a credential).
pub fn merge(paths: &[PathBuf]) -> Result<Table, String> {
    let mut merged = Table::new();
    for path in paths {
        let name = path.display();
        if !path.is_file() {
            return Err(format!("{name}: not a regular file"));
        }
        let bytes = fs::read(path).map_err(|error| format!("{name}: unreadable ({error})"))?;
        let layer = String::from_utf8(bytes)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| format!("{name}: does not parse as TOML"))?;
        deep_merge_table(&mut merged, layer);
    }
    if merged.is_empty() {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    Ok(merged)
}

/// This host's section with its role settled, and the drop-in text (None: standalone).
pub fn plan(doc: &Table) -> Result<(Table, Option<String>), String> {
    let empty = Table::new();
    let k3s = match doc.get("k3s") {
        None => &empty,
        Some(value) => value.as_table().ok_or("[k3s] must be a table")?,
    };
    let section = cluster_section(k3s)?;
    let text = render(&section, k3s.get("node_ip"))?;
    Ok((section, text))
}

fn string<'a>(section: &'a Table, key: &str) -> Result<&'a str, String> {
    match section.get(key) {
        None => Ok(""),
        Some(Value::String(text)) => Ok(text.trim()),
        Some(_) => Err(format!("[k3s.cluster].{key} must be a string")),
    }
}

fn strings(value: Option<&Value>) -> Option<Vec<&str>> {
    value.map_or(Some(Vec::new()), |value| {
        value.as_array()?.iter().map(Value::as_str).collect()
    })
}

/// The largest odd number of servers: two have the quorum of one and twice the exposure.
pub fn quorum(eligible: usize, servers: usize) -> usize {
    let count = eligible.min(servers);
    count.saturating_sub(1 - count % 2)
}

/// Whether this host already holds embedded-etcd member data: a sitting voter keeps its server role
/// when the roster shrinks the server count, because turning one of two live voters into an agent
/// loses quorum instead of avoiding it.
fn etcd_member(section: &Table) -> Result<bool, String> {
    // Unset reads as "", which no directory answers to.
    let path = string(section, "etcd_member_dir")?;
    Ok(fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some()))
}

/// The section as this host must run it: its place in the roster and its disk class decide
/// whether it may hold etcd.
pub fn cluster_section(k3s: &Table) -> Result<Table, String> {
    let mut section = match k3s.get("cluster") {
        None => Table::new(),
        Some(value) => value
            .as_table()
            .ok_or("[k3s.cluster] must be a table")?
            .clone(),
    };
    let classes = |key: &str| {
        strings(section.get(key))
            .filter(|list| !list.is_empty() && !list.contains(&""))
            .ok_or_else(|| format!("[k3s.cluster].{key} must be a non-empty list of disk classes"))
    };
    let (known, allowed) = (classes("storage_classes")?, classes("server_storage")?);
    if allowed.iter().any(|class| !known.contains(class)) {
        return Err("[k3s.cluster].server_storage names a class outside storage_classes".into());
    }
    let unlisted = section
        .get("unlisted_storage")
        .and_then(Value::as_str)
        .filter(|class| known.contains(class))
        .ok_or("[k3s.cluster].unlisted_storage must be one of storage_classes")?;
    let servers = section
        .get("servers")
        .and_then(Value::as_integer)
        .and_then(|count| usize::try_from(count).ok())
        .filter(|count| count % 2 == 1)
        .ok_or("[k3s.cluster].servers must be an odd positive integer: an even etcd membership adds no fault tolerance")?;

    let no_storage = Table::new();
    let storage = match section.get("storage") {
        None => Some(&no_storage),
        Some(value) => value.as_table(),
    }
    .filter(|map| {
        map.values()
            .all(|class| class.as_str().is_some_and(|class| known.contains(&class)))
    })
    .ok_or_else(|| format!("[k3s.cluster.storage] must map machine names to one of {known:?}"))?;
    let class_of = |name: &str| {
        storage
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or(unlisted)
    };

    let roster = |key: &str| -> Result<Vec<&str>, String> {
        let names = strings(k3s.get(key))
            .filter(|names| names.iter().all(|n| !n.is_empty() && n.trim() == *n))
            .ok_or("expected lists of nonempty machine names")?;
        if (1..names.len()).any(|at| names[..at].contains(&names[at])) {
            return Err("duplicate machine name".into());
        }
        Ok(names)
    };
    let (machines, agents) = (roster("machines")?, roster("agents")?);
    if agents.iter().any(|name| !machines.contains(name)) {
        return Err("[k3s].agents contains an unknown machine".into());
    }
    let mut voters: Vec<&str> = machines
        .iter()
        .copied()
        .filter(|name| !agents.contains(name) && allowed.contains(&class_of(name)))
        .collect();
    if voters.is_empty() && !machines.is_empty() {
        return Err(format!(
            "no eligible server among {} machines",
            machines.len()
        ));
    }
    voters.truncate(quorum(voters.len(), servers));

    let (local, role) = (string(k3s, "machine_name")?, string(&section, "role")?);
    let server = SERVER_ROLES.contains(&role);
    let refuse_class = || match class_of(local) {
        class if allowed.contains(&class) => Ok(()),
        class => Err(format!(
            "{local} ({class}) refused as a server: storage class not in {allowed:?}"
        )),
    };
    if machines.is_empty() {
        if server {
            if local.is_empty() && !storage.is_empty() {
                return Err("[k3s].machine_name is not set, so this host's disk class in [k3s.cluster.storage] is unknown: a server role is refused until it is named".into());
            }
            refuse_class()?;
        }
        return Ok(section);
    }
    if storage
        .keys()
        .any(|name| !machines.contains(&name.as_str()))
    {
        return Err("[k3s.cluster.storage] names a machine outside [k3s].machines".into());
    }
    if !machines.contains(&local) {
        return Err("explicit roster requires [k3s].machine_name in machines".into());
    }
    if !voters.contains(&local) {
        if !role.is_empty() && role != "agent" {
            refuse_class()?;
            if role == "server" && !agents.contains(&local) && etcd_member(&section)? {
                return Ok(section);
            }
            return Err(format!(
                "{local} configured as a server, but this fleet of {} machines runs {} server(s): {}",
                machines.len(),
                voters.len(),
                voters.join(", ")
            ));
        }
        section.insert("role".into(), "agent".into());
    } else if !server || (role == "server-init" && local != voters[0]) {
        return Err("voter requires an explicit compatible server role".into());
    }
    Ok(section)
}

/// [k3s].node_ip normalised: one unicast address, or one per IP family; "" when unset.
fn node_ip(value: Option<&Value>) -> Result<String, String> {
    let text = value
        .map_or(Some(""), Value::as_str)
        .ok_or("[k3s].node_ip must be a string")?
        .trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    let ips = text
        .split(',')
        .map(|part| part.trim().parse())
        .collect::<Result<Vec<IpAddr>, _>>()
        .map_err(|_| "[k3s].node_ip must contain IP address literals")?;
    let unusable = |ip: &IpAddr| {
        let ip = ip.to_canonical();
        ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() || ip == Ipv4Addr::BROADCAST
    };
    if ips.len() > 2
        || ips.iter().any(unusable)
        || (ips.len() == 2 && ips[0].is_ipv4() == ips[1].is_ipv4())
    {
        return Err("[k3s].node_ip requires one unicast address, or one per IP family".into());
    }
    Ok(ips
        .iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(","))
}

/// A bracketed host must hold an IPv6 literal (a zone may follow); any other must not be empty.
fn is_host(host: &str) -> bool {
    match host.strip_prefix('[') {
        None => !host.is_empty(),
        Some(rest) => rest
            .strip_suffix(']')
            .and_then(|text| text.split('%').next())
            .is_some_and(|text| text.parse::<Ipv6Addr>().is_ok()),
    }
}

fn render(section: &Table, node_address: Option<&Value>) -> Result<Option<String>, String> {
    // A JSON string is a valid YAML double-quoted scalar.
    let quoted = |text: &str| Json::Str(text.into()).dumps(false, true);
    let role = string(section, "role")?;
    if role.is_empty() {
        return Ok(None);
    }
    if role != "agent" && !SERVER_ROLES.contains(&role) {
        return Err(
            "[k3s.cluster].role must be one of '', 'server-init', 'server', 'agent'".into(),
        );
    }
    let token = string(section, "token_file")?;
    if !token.starts_with('/') {
        return Err("[k3s.cluster].token_file must be an absolute path".into());
    }
    let mut out = format!("# Generated by {NAME} from [k3s.cluster]. Do not edit.\n");
    if role == "server-init" {
        out += "cluster-init: true\n";
    } else {
        let url = string(section, "server_url")?;
        let joinable = url.parse::<ureq::http::Uri>().is_ok_and(|uri| {
            uri.scheme_str()
                .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https"))
                && uri.host().is_some_and(is_host)
                && uri.port_u16().is_some_and(|port| port != 0)
        });
        if !joinable {
            return Err(format!(
                "[k3s.cluster].server_url must be https://<host>:<port> for role = \"{role}\""
            ));
        }
        out += &format!("server: {}\n", quoted(url));
    }
    out += &format!("token-file: {}\n", quoted(token));

    let iface = string(section, "flannel_iface")?;
    if iface == "wsl-mirrored-node-ip" {
        return Err("mirrored WSL Flannel is supported only by the native K3s agent guard".into());
    }
    if iface.contains(['/', ' ']) {
        return Err("[k3s.cluster].flannel_iface must be an interface name".into());
    }
    if !iface.is_empty() {
        out += &format!("flannel-iface: {}\n", quoted(iface));
    }
    let ip = node_ip(node_address)?;
    if !ip.is_empty() {
        out += &format!("node-ip: {}\n", quoted(&ip));
    }
    if role == "agent" {
        // tls-san and etcd-* are server flags: `k3s agent` refuses them in its config.
        return Ok(Some(out));
    }

    let sans = strings(section.get("tls_san"))
        .filter(|sans| sans.iter().all(|san| !san.trim().is_empty()))
        .ok_or("[k3s.cluster].tls_san must be a list of non-empty strings")?;
    if !sans.is_empty() {
        out += "tls-san+:\n";
    }
    for san in sans {
        out += &format!("  - {}\n", quoted(san.trim()));
    }
    let count = |key: &str| {
        section
            .get(key)
            .map_or(Some(0), Value::as_integer)
            .filter(|count| *count >= 0)
            .ok_or_else(|| format!("[k3s.cluster].{key} must be a non-negative integer"))
    };
    let kept = count("etcd_snapshot_retention")?;
    if kept > 0 {
        out += &format!("etcd-snapshot-retention: {kept}\n");
    }

    // The upstream timings suit a LAN: over a tailnet one slow sync or relayed hop costs the
    // leader, and k3s then restarts on every voter at once.
    let mut list = |key: &str, flags: &[String]| {
        out += &format!("{key}+:\n");
        for flag in flags {
            out += &format!("  - {}\n", quoted(flag));
        }
    };
    let (beat, elect) = (count("etcd_heartbeat_ms")?, count("etcd_election_ms")?);
    if (beat, elect) != (0, 0) {
        if beat == 0 || elect / 5 < beat {
            return Err("[k3s.cluster].etcd_election_ms must be set with etcd_heartbeat_ms and be at least 5x it (etcd's own rule)".into());
        }
        let flags = [
            format!("heartbeat-interval={beat}"),
            format!("election-timeout={elect}"),
        ];
        list("etcd-arg", &flags);
    }
    let lease = count("lease_duration_s")?;
    let (renew, retry) = (count("lease_renew_s")?, count("lease_retry_s")?);
    if (lease, renew, retry) != (0, 0, 0) {
        if !(lease > renew && renew > retry && retry > 0) {
            return Err(
                "[k3s.cluster].lease_duration_s > lease_renew_s > lease_retry_s, all set".into(),
            );
        }
        let flags = [
            format!("leader-elect-lease-duration={lease}s"),
            format!("leader-elect-renew-deadline={renew}s"),
            format!("leader-elect-retry-period={retry}s"),
        ];
        for component in [
            "kube-controller-manager-arg",
            "kube-scheduler-arg",
            "kube-cloud-controller-manager-arg",
        ] {
            list(component, &flags);
        }
    }
    Ok(Some(out))
}

fn on(path: &Path) -> impl Fn(io::Error) -> Failure + '_ {
    move |error| (1, format!("{}: {error}", path.display()))
}

/// `mode` is the last directory's alone; the parents it creates get the umask's.
fn make_dir(path: &Path, mode: u32) -> Result<(), Failure> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(on(parent))?;
    }
    match fs::DirBuilder::new().mode(mode).create(path) {
        // Another unit may have made it since the check.
        Err(_) if path.is_dir() => Ok(()),
        made => made.map_err(on(path)),
    }
}

fn remove(path: &Path) -> Result<bool, Failure> {
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(path).map_err(on(path)).map(|()| true)
}

/// server-init creates a missing token; every joining node requires one.
fn ensure_token(path: &Path, role: &str) -> Result<bool, Failure> {
    if path.exists() {
        return Ok(false);
    }
    if role != "server-init" {
        return Err((
            3,
            format!(
                "token file {} is missing; copy it from the server-init node first",
                path.display()
            ),
        ));
    }
    make_dir(path.parent().unwrap_or(path), 0o700)?;
    let mut key = [0u8; 32];
    let random = Path::new("/dev/urandom");
    fs::File::open(random)
        .and_then(|mut file| file.read_exact(&mut key))
        .map_err(on(random))?;
    let text: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(format!("{text}\n").as_bytes()))
        .map_err(on(path))?;
    Ok(true)
}

/// The temporary file is created 0600 and is removed when it is not renamed into place.
fn write_atomic(path: &Path, text: &str) -> Result<(), Failure> {
    let dir = path.parent().unwrap_or(path);
    make_dir(dir, 0o755)?;
    let mut file = tempfile::Builder::new()
        .prefix(".mios-cluster.")
        .tempfile_in(dir)
        .map_err(on(dir))?;
    file.write_all(text.as_bytes()).map_err(on(path))?;
    file.persist(path).map_err(|error| on(path)(error.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    static VENDOR: std::sync::LazyLock<Table> = std::sync::LazyLock::new(|| {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let doc: Table = fs::read_to_string(path).unwrap().parse().unwrap();
        Table::from_iter([("k3s".into(), doc["k3s"].clone())])
    });

    /// `overlay` (the inside of an inline table) on the vendor [k3s], as a host file would set it.
    fn host(overlay: &str) -> Table {
        let mut doc = VENDOR.clone();
        let layer = format!("k3s = {{{overlay}}}").parse().unwrap();
        deep_merge_table(&mut doc, layer);
        doc
    }

    #[test]
    fn settings_become_a_drop_in_or_a_refusal() {
        assert_eq!(plan(&host("")).unwrap().1, None);
        for (overlay, text) in [
            (
                "node_ip = ' 100.64.0.5 , FD7A:115c:a1e0:0::5 ', cluster = {role = 'server', \
                 server_url = 'https://peer.example:8450', tls_san = [' k3s.é.net ']}",
                "# Generated by mios-k3s-cluster-config from [k3s.cluster]. Do not edit.\n\
                 server: \"https://peer.example:8450\"\n\
                 token-file: \"/etc/rancher/k3s/cluster-token\"\n\
                 flannel-iface: \"tailscale0\"\n\
                 node-ip: \"100.64.0.5,fd7a:115c:a1e0::5\"\n\
                 tls-san+:\n  - \"k3s.\\u00e9.net\"\n\
                 etcd-snapshot-retention: 14\n\
                 etcd-arg+:\n  - \"heartbeat-interval=500\"\n  - \"election-timeout=5000\"\n\
                 kube-controller-manager-arg+:\n  - \"leader-elect-lease-duration=60s\"\n  - \"leader-elect-renew-deadline=40s\"\n  - \"leader-elect-retry-period=10s\"\n\
                 kube-scheduler-arg+:\n  - \"leader-elect-lease-duration=60s\"\n  - \"leader-elect-renew-deadline=40s\"\n  - \"leader-elect-retry-period=10s\"\n\
                 kube-cloud-controller-manager-arg+:\n  - \"leader-elect-lease-duration=60s\"\n  - \"leader-elect-renew-deadline=40s\"\n  - \"leader-elect-retry-period=10s\"\n",
            ),
            // A machine past the full membership becomes an agent, without server keys.
            (
                "machines = ['a', 'b'], machine_name = 'b', \
                 cluster = {server_url = 'https://[fd7a::1]:8450', tls_san = ['x']}",
                "# Generated by mios-k3s-cluster-config from [k3s.cluster]. Do not edit.\n\
                 server: \"https://[fd7a::1]:8450\"\n\
                 token-file: \"/etc/rancher/k3s/cluster-token\"\n\
                 flannel-iface: \"tailscale0\"\n",
            ),
        ] {
            assert_eq!(plan(&host(overlay)).unwrap().1.unwrap(), text, "{overlay}");
        }

        let refused = |overlay: &str, reason: &str| {
            let text = plan(&host(overlay)).unwrap_err();
            assert!(text.contains(reason), "{overlay}: {text}");
        };
        for (overlay, reason) in [
            ("machines = ['a'], machine_name = 'a'", "voter requires"),
            ("machines = ['a', 'a']", "duplicate machine"),
            ("machines = ['a'], agents = ['a']", "no eligible server"),
            ("cluster = {servers = 4}", "odd positive integer"),
            ("cluster = {unlisted_storage = 'tape'}", "unlisted_storage"),
            ("cluster = {role = 'leader'}", "role must be one of"),
            (
                "cluster = {role = 'server', storage = {b = 'ssd'}}",
                "machine_name is not set",
            ),
            (
                "machines = ['a', 'b'], machine_name = 'b', cluster = {role = 'server'}",
                "this fleet of 2 machines runs 1 server(s): a",
            ),
            (
                "machines = ['a', 'b'], machine_name = 'b', cluster = {role = 'server', etcd_member_dir = 5}",
                "etcd_member_dir must be a string",
            ),
            (
                "cluster = {role = 'server-init', token_file = 'x'}",
                "absolute path",
            ),
            (
                "cluster = {role = 'server-init', flannel_iface = 'wsl-mirrored-node-ip'}",
                "agent guard",
            ),
            (
                "cluster = {role = 'server-init', etcd_snapshot_retention = -1}",
                "non-negative",
            ),
        ] {
            refused(overlay, reason);
        }
        // Unset, not https, no port, no host, a port out of range and a bad IPv6 literal.
        for url in [
            "",
            "http://h:8450",
            "https://h",
            "https://:8450",
            "https://h:99999",
            "https://[zz]:8450",
        ] {
            let overlay = format!("cluster = {{role = 'agent', server_url = '{url}'}}");
            refused(&overlay, "server_url must be");
        }
        for ip in [
            "host",
            "127.0.0.1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "ff02::1",
            "1.2.3.4,1.2.3.5",
            "1.2.3.4,::2,::3",
        ] {
            assert!(node_ip(Some(&ip.into())).is_err(), "{ip}");
        }
        // A fleet never runs an even number of servers.
        for servers in [3, 5] {
            for eligible in 1..=2 * servers {
                let count = quorum(eligible, servers);
                let top = eligible.min(servers);
                assert!(
                    count % 2 == 1 && count <= top && count + 2 > top,
                    "{count} of {eligible}, at most {servers}"
                );
            }
        }
        assert_eq!(quorum(0, 3), 0);
    }

    #[test]
    fn files_on_disk_follow_and_decide_the_role() {
        if let Ok(line) = std::env::var("MIOS_TEST_COMMAND") {
            let args: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();

        // A sitting voter keeps its server role: `made` exists under the root from its row on.
        let two = "machines = ['a', 'b']";
        let listed = "machines = ['a', 'b'], agents = ['b']";
        let beside = "machines = ['a', 'b', 'wsl'], agents = ['wsl']";
        let full = "b configured as a server, but this fleet of 2 machines runs 1 server(s): a";
        let slow = "b (usb-storage) refused as a server: storage class not in [\"nvme\", \"ssd\"]";
        for (made, fleet, role, class, want) in [
            ("", two, "server", "usb-storage", slow),
            ("", two, "server-init", "usb-storage", slow),
            ("", "machines = []", "server", "usb-storage", slow),
            ("", "machines = []", "server-init", "usb-storage", slow),
            ("", two, "server", "ssd", full),
            ("member", two, "server", "ssd", full),
            ("member/snap", two, "server", "ssd", "server"),
            ("", beside, "server", "ssd", "server"),
            ("", two, "server-init", "ssd", full),
            ("", listed, "server", "ssd", full),
            ("", two, "server", "usb-storage", slow),
            ("", two, "", "ssd", "agent"),
        ] {
            fs::create_dir_all(root.join(made)).unwrap();
            let doc = host(&format!(
                "{fleet}, machine_name = 'b', cluster = {{role = '{role}', \
                 etcd_member_dir = '{}/member', storage = {{b = '{class}'}}}}",
                root.display()
            ));
            let got = cluster_section(doc["k3s"].as_table().unwrap())
                .map(|section| section["role"].as_str().unwrap().to_owned())
                .unwrap_or_else(|refusal| refusal);
            assert_eq!(got, want, "{made:?} {fleet} {role} {class}");
        }

        // The token is private and only the first server mints it.
        let token = root.join("a/b/token");
        assert_eq!(ensure_token(&token, "agent").unwrap_err().0, 3);
        assert!(!root.join("a").exists());
        assert!(ensure_token(&token, "server-init").unwrap());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let modes = (mode(&token), mode(token.parent().unwrap()));
        assert_eq!(modes, (0o600, 0o700));
        let first = fs::read_to_string(&token).unwrap();
        assert_eq!(first.len(), 65);
        assert!(!ensure_token(&token, "server-init").unwrap());
        assert_eq!(fs::read_to_string(&token).unwrap(), first);
        write_atomic(&token, "x").unwrap();
        assert_eq!(mode(&token), 0o600);
        assert_eq!(fs::read_dir(token.parent().unwrap()).unwrap().count(), 1);

        // The drop-in and the agent marker follow each change of role.
        let dir = root.join("k3s");
        for (role, files) in [
            ("agent", (true, true)),
            ("server", (true, false)),
            ("agent", (true, true)),
            ("", (false, false)),
        ] {
            let (section, text) = plan(&host(&format!(
                "cluster = {{role = '{role}', server_url = 'https://h:8450', token_file = '{}'}}",
                token.display()
            )))
            .unwrap();
            apply(&dir, &section, text).unwrap();
            // The units' ConditionPathExists= lines spell the marker's name out.
            let marker = dir.join("mios-agent-role");
            assert_eq!(
                (dir.join(DROPIN).exists(), marker.exists()),
                files,
                "{role}"
            );
        }
        assert!(dir.is_dir());

        // The program reads the host's file over the vendor's, and its status tells systemd why.
        let (vendor, own) = (root.join("vendor.toml"), root.join("host.toml"));
        fs::write(&vendor, VENDOR.to_string()).unwrap();
        let keys = "server_url = 'https://h:8450'\ntoken_file";
        let known = format!("role = 'agent'\n{keys} = {token:?}");
        let unknown = format!("role = 'agent'\n{keys} = '/nonexistent/token'");
        let joined = format!("server: \"https://h:8450\"\ntoken-file: {token:?}\n");
        for (keys, flag, code, out, log, files) in [
            (
                "",
                "--check",
                0,
                "# standalone: no cluster drop-in\n",
                "",
                (false, false),
            ),
            (
                "role = 'agent'",
                "",
                2,
                "",
                "server_url must be",
                (false, false),
            ),
            (&unknown, "", 3, "", "is missing", (false, false)),
            (&known, "--check", 0, &joined, "", (false, false)),
            (&known, "", 0, "(role agent)\n", "", (true, true)),
            ("", "", 0, "standalone, removed", "", (false, false)),
        ] {
            fs::write(&own, format!("[k3s.cluster]\n{keys}\n")).unwrap();
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("port::mios_k3s_cluster_config::tests::files_on_disk_follow_and_decide_the_role")
                .env_clear()
                .env("MIOS_VENDOR_TOML", &vendor)
                .env("MIOS_VENDOR_TOML_D", "/nonexistent")
                .env("MIOS_HOST_TOML", &own)
                .env("MIOS_HOST_TOML_D", "/nonexistent")
                .env("MIOS_K3S_CONFIG_DIR", &dir)
                .env("MIOS_TEST_COMMAND", flag)
                .output()
                .unwrap();
            let text = |bytes| String::from_utf8(bytes).unwrap();
            let (said, why) = (text(done.stdout), text(done.stderr));
            assert_eq!(done.status.code(), Some(code), "{keys} {flag}: {why}");
            assert!(
                said.contains(out) && why.contains(log),
                "{keys} {flag}: {said} {why}"
            );
            let found = (dir.join(DROPIN).exists(), dir.join(AGENT_MARKER).exists());
            assert_eq!(found, files, "{keys} {flag}");
        }

        // A layer fails on syntax only, not on a bad colour.
        let layer = |name: &str, text: &str| {
            let path = root.join(name);
            fs::write(&path, text).unwrap();
            path
        };
        let low = layer("low", "[k3s.cluster]\nrole = \"agent\"\nservers = 3");
        let high = layer(
            "high",
            "[colors]\nbg = \"zzz\"\n[k3s.cluster]\nrole = \"\"\nservers = 5",
        );
        let doc = merge(&[low.clone(), high]).unwrap();
        assert_eq!(doc["k3s"]["cluster"]["role"].as_str(), Some("agent"));
        assert_eq!(doc["k3s"]["cluster"]["servers"].as_integer(), Some(5));
        let broken = layer("broken", "[k3s\nkey = \"hidden\"");
        let link = root.join("link");
        std::os::unix::fs::symlink("/nonexistent/layer", &link).unwrap();
        for (paths, end) in [
            (vec![low.clone(), broken], "broken: does not parse as TOML"),
            (vec![low, link], "link: not a regular file"),
            (vec![], "no vendor/host mios.toml layer could be read"),
        ] {
            let text = merge(&paths).unwrap_err();
            assert!(text.ends_with(end), "{end}: {text}");
        }
    }

    /// `overlay`, a whole mios.toml layer, on the vendor [k3s].
    fn host_file(overlay: &str) -> Table {
        let mut doc = VENDOR.clone();
        deep_merge_table(&mut doc, overlay.parse().unwrap());
        doc
    }

    #[test]
    fn from_test_mios_k3s_cluster_config() {
        let cluster = &VENDOR["k3s"]["cluster"];
        let list = |key: &str| strings(cluster.get(key)).unwrap();
        let (known, grade) = (list("storage_classes"), list("server_storage"));
        let slow: Vec<&str> = known.into_iter().filter(|c| !grade.contains(c)).collect();
        let full = cluster["servers"].as_integer().unwrap() as usize;
        assert!(!slow.is_empty() && full >= 3);
        assert_eq!(
            full % 2,
            1,
            "an even etcd membership adds no fault tolerance"
        );
        let storage = cluster["storage"].as_table().unwrap();
        assert!(storage.is_empty(), "the vendor tier names no machine");
        assert_ne!(
            string(cluster.as_table().unwrap(), "etcd_member_dir"),
            Ok("")
        );

        // `local` in a fleet, as [k3s] and [k3s.cluster] name it; `more` ends in the storage table.
        let fleet = |machines: &[&str], agents: &[&str], local: &str, role: &str, more: &str| {
            host_file(&format!(
                "[k3s]\nmachines = {machines:?}\nagents = {agents:?}\nmachine_name = {local:?}\n\
                 [k3s.cluster]\nrole = {role:?}\nserver_url = \"https://h:8450\"\netcd_member_dir = \"\"\n\
                 [k3s.cluster.storage]\n{more}"
            ))
        };
        let settled = |doc: &Table| {
            cluster_section(doc["k3s"].as_table().unwrap())
                .map(|section| section["role"].as_str().unwrap().to_owned())
        };

        // Every fleet shape: an odd number of voters, never two, chosen in roster order.
        let names: Vec<String> = (0..2 * full).map(|at| format!("m{at}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for size in 1..=names.len() {
            for down in 0..size {
                let machines = &names[..size];
                let (unfit, fit) = machines.split_at(down);
                let storage: String = unfit
                    .iter()
                    .map(|m| format!("{m} = {:?}\n", slow[0]))
                    .collect();
                for (agents, storage) in [(&[][..], &*storage), (unfit, "")] {
                    let is_voter = |local: &&&str| {
                        settled(&fleet(machines, agents, local, "", storage))
                            .is_err_and(|why| why.contains("voter requires"))
                    };
                    let voters: Vec<&str> = machines.iter().filter(is_voter).copied().collect();
                    assert!(voters.len() != 2 && voters.len() % 2 == 1, "{voters:?}");
                    let want = if fit.len() < 3 {
                        1
                    } else {
                        quorum(fit.len(), full)
                    };
                    assert_eq!(voters, fit[..want], "{size} machines, {down} unfit");
                }
            }
        }

        let trio = &names[..full];
        // The full fleet is one etcd cluster: the first machine starts it, the others join.
        for (at, local) in trio.iter().enumerate() {
            let role = SERVER_ROLES[usize::from(at > 0)];
            assert_eq!(
                settled(&fleet(trio, &[], local, role, "")).as_deref(),
                Ok(role)
            );
        }
        // One machine that may not be a server leaves one server, never two, whatever its disk is.
        for class in &slow {
            for (at, local) in trio.iter().enumerate() {
                let got = settled(&fleet(
                    trio,
                    &[],
                    local,
                    "server-init",
                    &format!("m0 = {class:?}"),
                ));
                assert_eq!(got.is_ok(), at == 1, "{local} {class}: {got:?}");
            }
        }
        let with_agent = [trio, &["wsl"]].concat();
        let first_slow = format!("m0 = {:?}", slow[0]);
        let b_slow = format!("b = {:?}", slow[0]);
        let both_slow = format!("a = {0:?}\n{b_slow}", slow[0]);
        let a_fast = format!("a = {:?}", grade[0]);
        let b_fast = format!("b = {:?}", grade[0]);
        let stranger = format!("stranger = {:?}", grade[0]);
        let one_server = format!("fleet of {full} machines runs 1 server");
        // (machines, agents, this machine, role, storage, settled role or refusal)
        type Case<'a> = (
            &'a [&'a str],
            &'a [&'a str],
            &'a str,
            &'a str,
            &'a str,
            Result<&'a str, &'a str>,
        );
        let cases: &[Case] = &[
            (&trio[..2], &[], "m1", "", "", Ok("agent")),
            (
                &trio[..2],
                &[],
                "m1",
                "server",
                "",
                Err("fleet of 2 machines runs 1 server"),
            ),
            (&["a", "b"], &[], "b", "", &b_slow, Ok("agent")),
            (
                &["a", "b"],
                &[],
                "a",
                "server-init",
                &a_fast,
                Ok("server-init"),
            ),
            (
                &[],
                &[],
                "",
                "server",
                &b_slow,
                Err("machine_name is not set"),
            ),
            (trio, &[], "m2", "", &first_slow, Ok("agent")),
            (trio, &[], "m2", "server", &first_slow, Err(&one_server)),
            (
                trio,
                &[],
                "m1",
                "server-init",
                &first_slow,
                Ok("server-init"),
            ),
            (trio, &[], "m1", "server-init", "", Err("voter requires")),
            (&with_agent, &["wsl"], "wsl", "", "", Ok("agent")),
            (
                &with_agent,
                &["wsl"],
                "wsl",
                "server",
                "",
                Err("configured as a server"),
            ),
            (&with_agent, &["wsl"], "m1", "server", "", Ok("server")),
            (&["a"], &["b"], "a", "", "", Err("unknown machine")),
            (
                &["a", "b"],
                &[],
                "a",
                "",
                &both_slow,
                Err("no eligible server"),
            ),
            (
                &["a", "b"],
                &[],
                "a",
                "server-init",
                &stranger,
                Err("outside [k3s].machines"),
            ),
            (
                &["a"],
                &[],
                "a",
                "server-init",
                "a = \"tape\"",
                Err("must map machine names"),
            ),
            (&[], &[], "b", "agent", &b_slow, Ok("agent")),
            (&[], &[], "b", "server", &b_fast, Ok("server")),
            (&[], &[], "", "server-init", "", Ok("server-init")),
        ];
        for (machines, agents, local, role, storage, want) in cases {
            let got = settled(&fleet(machines, agents, local, role, storage));
            match want {
                Ok(role) => assert_eq!(got.as_deref(), Ok(*role), "{local} {storage}"),
                Err(why) => assert!(got.as_ref().is_err_and(|e| e.contains(why)), "{got:?}"),
            }
        }
        for class in &slow {
            for (machines, role) in [
                (&[][..], "server"),
                (&[], "server-init"),
                (&["a", "b"], "server"),
            ] {
                let doc = fleet(machines, &[], "b", role, &format!("b = {class:?}"));
                let why = settled(&doc).unwrap_err();
                assert!(
                    why.starts_with(&format!("b ({class}) refused as a server")),
                    "{why}"
                );
            }
        }
        for key in [
            "servers",
            "storage_classes",
            "server_storage",
            "unlisted_storage",
        ] {
            let mut doc = VENDOR.clone();
            doc["k3s"]["cluster"].as_table_mut().unwrap().remove(key);
            assert!(settled(&doc).unwrap_err().contains(key), "{key}");
        }

        // Optional keys left out keep the k3s defaults.
        let mut bare = host_file("[k3s.cluster]\nrole = \"server-init\"");
        bare["k3s"]["cluster"]
            .as_table_mut()
            .unwrap()
            .retain(|key, _| {
                !["etcd_", "lease_", "tls_san"]
                    .iter()
                    .any(|optional| key.starts_with(optional))
            });
        let bare = plan(&bare).unwrap().1.unwrap();
        assert_eq!(bare.lines().count(), 4, "{bare}");

        let unset = "etcd_heartbeat_ms = 0\netcd_election_ms = 0\nlease_duration_s = 0\nlease_renew_s = 0\nlease_retry_s = 0";
        let joined = "server_url = \"https://h:8450\"";
        let timed = "etcd-arg+:\n  - \"heartbeat-interval=500\"\n  - \"election-timeout=5000\"\n";
        let elected = "  - \"leader-elect-lease-duration=60s\"\n  - \"leader-elect-renew-deadline=40s\"\n  - \"leader-elect-retry-period=10s\"\n";
        let elected = format!(
            "kube-controller-manager-arg+:\n{elected}kube-scheduler-arg+:\n{elected}kube-cloud-controller-manager-arg+:\n{elected}"
        );
        let head = "# Generated by mios-k3s-cluster-config from [k3s.cluster]. Do not edit.\n";
        let token =
            "token-file: \"/etc/rancher/k3s/cluster-token\"\nflannel-iface: \"tailscale0\"\n";
        let ip = "node-ip: \"100.64.0.5\"\n";
        let kept = "etcd-snapshot-retention: 14\n";
        // (role, [k3s.cluster] keys over the vendor's, node-ip set, the drop-in below its header)
        for (role, keys, addressed, want) in [
            ("server-init", "", false, format!("cluster-init: true\n{token}{kept}{timed}{elected}")),
            (
                "server-init",
                "tls_san = [\"k3s.example.net\"]\netcd_heartbeat_ms = 0\netcd_election_ms = 0",
                true,
                format!("cluster-init: true\n{token}{ip}tls-san+:\n  - \"k3s.example.net\"\n{kept}{elected}"),
            ),
            (
                "server",
                "server_url = \"https://h:8450\"\nlease_duration_s = 0\nlease_renew_s = 0\nlease_retry_s = 0",
                true,
                format!("server: \"https://h:8450\"\n{token}{ip}{kept}{timed}"),
            ),
            ("server-init", unset, false, format!("cluster-init: true\n{token}{kept}")),
            // Server flags would stop `k3s agent`.
            (
                "agent",
                "server_url = \"https://h:8450\"\ntls_san = [\"k3s.example.net\"]",
                true,
                format!("server: \"https://h:8450\"\n{token}{ip}"),
            ),
        ] {
            let address = if addressed { "100.64.0.5" } else { "" };
            let doc = host_file(&format!(
                "[k3s]\nnode_ip = {address:?}\n[k3s.cluster]\nrole = {role:?}\n{keys}"
            ));
            assert_eq!(plan(&doc).unwrap().1.unwrap(), format!("{head}{want}"), "{role} {keys}");
        }

        for (keys, reason) in [
            ("etcd_election_ms = 0", "etcd_election_ms must be set"),
            ("etcd_heartbeat_ms = 0", "etcd_election_ms must be set"),
            ("etcd_election_ms = 2499", "at least 5x"),
            ("etcd_heartbeat_ms = -1", "non-negative"),
            ("lease_renew_s = 60", "all set"),
            ("lease_retry_s = 40", "all set"),
            ("lease_retry_s = 0", "all set"),
            ("lease_duration_s = \"60\"", "non-negative"),
            ("flannel_iface = \"eth0 eth1\"", "an interface name"),
            ("servers = 0", "odd positive"),
            ("storage_classes = []", "storage_classes"),
            ("storage_classes = [\"tape\"]", "outside storage_classes"),
            ("server_storage = [\"tape\"]", "outside storage_classes"),
        ] {
            let why = refusal(&format!("[k3s.cluster]\nrole = \"server-init\"\n{keys}"));
            assert!(why.contains(reason), "{keys}: {why}");
        }
        let why = refusal("[k3s]\nmachines = [\"a\"]\nagents = \"a\"");
        assert!(why.contains("expected lists"), "{why}");
        for role in ["server-init", "server", "agent"] {
            for (keys, reason) in [
                ("token_file = \"relative\"", "absolute path"),
                (
                    "flannel_iface = \"wsl-mirrored-node-ip\"",
                    "native K3s agent guard",
                ),
            ] {
                let why = refusal(&format!("[k3s.cluster]\nrole = {role:?}\n{joined}\n{keys}"));
                assert!(why.contains(reason), "{role} {keys}: {why}");
            }
        }

        // One host through its life: what each role leaves in the config directory.
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("k3s");
        let (dropin, marker, token) = (
            dir.join(DROPIN),
            dir.join(AGENT_MARKER),
            dir.join("cluster-token"),
        );
        let doc = |role: &str, url: &str| {
            host_file(&format!(
                "[k3s.cluster]\nrole = {role:?}\nserver_url = {url:?}\ntoken_file = {token:?}"
            ))
        };
        let files = || (dropin.exists(), marker.exists(), token.exists());
        let url = "https://h:8450";
        let quiet = Ok(String::new());
        let standalone = settle(&host_file(""), &dir, true);
        assert_eq!(standalone, Ok("# standalone: no cluster drop-in\n".into()));
        assert!(!dir.exists(), "--check writes nothing");
        assert_eq!(settle(&host_file(""), &dir, false), quiet);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        for role in ["agent", "server"] {
            let (code, why) = settle(&doc(role, url), &dir, false).unwrap_err();
            assert!(code == 3 && why.contains("missing"), "{role}: {code} {why}");
            assert_eq!(settle(&doc(role, ""), &dir, false).unwrap_err().0, 2);
            assert_eq!(files(), (false, false, false), "{role}");
        }
        assert_eq!(settle(&doc("server-init", ""), &dir, false), quiet);
        assert_eq!(files(), (true, false, true));
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&dropin), mode(&token)), (0o600, 0o600));
        let secret = fs::read_to_string(&token).unwrap();
        let text = fs::read_to_string(&dropin).unwrap();
        assert!(text.contains("cluster-init: true") && !text.contains(secret.trim()));
        for (role, left) in [
            ("", (false, false, true)),
            ("agent", (true, true, true)),
            ("server", (true, false, true)),
        ] {
            assert_eq!(settle(&doc(role, url), &dir, false), quiet, "{role}");
            assert_eq!(files(), left, "{role}");
            assert_eq!(fs::read_to_string(&token).unwrap(), secret, "{role}");
        }
    }

    fn refusal(overlay: &str) -> String {
        plan(&host_file(overlay)).unwrap_err()
    }
}
