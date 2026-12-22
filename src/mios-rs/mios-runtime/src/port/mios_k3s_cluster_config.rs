// AI-hint: Projects [k3s.cluster] into the k3s config drop-in, the agent-role marker and, on the first server, the shared cluster token.
// AI-related: usr/share/mios/mios.toml, usr/lib/systemd/system/k3s.service, usr/lib/systemd/system/k3s-agent.service, usr/lib/systemd/system/mios-k3s-cluster-config.service, usr/libexec/mios/mios-k3s-agent-guard
// AI-doc: usr/share/doc/mios/adr/0031-k3s-fleet-conversion-and-tailnet-service-names.md
use crate::support::{Json, quiet_pipe, standard_flags};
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
const SERVER_ROLES: [&str; 2] = ["server-init", "server"];

type Failure = (i32, String);

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags(NAME, DOC, args) {
        return code;
    }
    match project(args.iter().any(|arg| arg == "--check")) {
        Ok(()) => 0,
        Err((code, text)) => {
            eprintln!("{NAME}: {text}");
            code
        }
    }
}

fn project(check: bool) -> Result<(), Failure> {
    let doc = base_view().map_err(|text| (1, text))?;
    let (section, text) = plan(&doc).map_err(|text| (2, text))?;
    if check {
        print!(
            "{}",
            text.as_deref()
                .unwrap_or("# standalone: no cluster drop-in\n")
        );
        return Ok(());
    }
    let dir = std::env::var_os("MIOS_K3S_CONFIG_DIR")
        .map_or_else(|| PathBuf::from("/etc/rancher/k3s"), PathBuf::from);
    apply(&dir, &section, text)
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
fn merge(paths: &[PathBuf]) -> Result<Table, String> {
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
fn plan(doc: &Table) -> Result<(Table, Option<String>), String> {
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
fn quorum(eligible: usize, servers: usize) -> usize {
    let count = eligible.min(servers);
    count.saturating_sub(1 - count % 2)
}

/// Whether this host already holds embedded-etcd member data: a sitting voter keeps its server role
/// when the roster shrinks the server count, because turning one of two live voters into an agent
/// loses quorum instead of avoiding it.
fn etcd_member(section: &Table) -> bool {
    let path = section.get("etcd_member_dir").and_then(Value::as_str);
    path.map(str::trim)
        .filter(|path| !path.is_empty())
        .and_then(|path| fs::read_dir(path).ok())
        .is_some_and(|mut entries| entries.next().is_some())
}

/// The section as this host must run it: its place in the roster and its disk class decide
/// whether it may hold etcd.
fn cluster_section(k3s: &Table) -> Result<Table, String> {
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
            if role == "server" && !agents.contains(&local) && etcd_member(&section) {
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
    let kept = section
        .get("etcd_snapshot_retention")
        .map_or(Some(0), Value::as_integer)
        .filter(|count| *count >= 0)
        .ok_or("[k3s.cluster].etcd_snapshot_retention must be a non-negative integer")?;
    if kept > 0 {
        out += &format!("etcd-snapshot-retention: {kept}\n");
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

    /// `overlay` on the vendor [k3s], as a host file would set it.
    fn host(overlay: &str) -> Table {
        let mut doc = VENDOR.clone();
        deep_merge_table(&mut doc, overlay.parse().unwrap());
        doc
    }

    fn refusal(overlay: &str) -> String {
        plan(&host(overlay)).unwrap_err()
    }

    #[test]
    fn drop_ins_match_the_python() {
        assert_eq!(plan(&host("")).unwrap().1, None);
        let server = host(
            "[k3s]\nnode_ip = \" 100.64.0.5 , FD7A:115c:a1e0:0::5 \"\n[k3s.cluster]\nrole = \"server\"\nserver_url = \"https://peer.example:8450\"\ntls_san = [\" k3s.é.net \"]\n",
        );
        assert_eq!(
            plan(&server).unwrap().1.unwrap(),
            "# Generated by mios-k3s-cluster-config from [k3s.cluster]. Do not edit.\n\
             server: \"https://peer.example:8450\"\n\
             token-file: \"/etc/rancher/k3s/cluster-token\"\n\
             flannel-iface: \"tailscale0\"\n\
             node-ip: \"100.64.0.5,fd7a:115c:a1e0::5\"\n\
             tls-san+:\n  - \"k3s.\\u00e9.net\"\n\
             etcd-snapshot-retention: 14\n"
        );
        // A machine past the full membership becomes an agent, without server keys.
        let agent = host(
            "[k3s]\nmachines = [\"a\", \"b\"]\nmachine_name = \"b\"\n[k3s.cluster]\nserver_url = \"https://[fd7a::1]:8450\"\ntls_san = [\"x\"]\n",
        );
        assert_eq!(
            plan(&agent).unwrap().1.unwrap(),
            "# Generated by mios-k3s-cluster-config from [k3s.cluster]. Do not edit.\n\
             server: \"https://[fd7a::1]:8450\"\n\
             token-file: \"/etc/rancher/k3s/cluster-token\"\n\
             flannel-iface: \"tailscale0\"\n"
        );
    }

    #[test]
    fn a_fleet_never_runs_an_even_number_of_servers() {
        for servers in [3, 5] {
            for eligible in 1..=2 * servers {
                let count = quorum(eligible, servers);
                let top = eligible.min(servers);
                assert!(count % 2 == 1 && count <= top && count + 2 > top);
            }
        }
        assert_eq!(quorum(0, 3), 0);
    }

    #[test]
    fn a_sitting_voter_keeps_its_server_role() {
        let dir = tempfile::tempdir().unwrap();
        let member = dir.path().join("member");
        let asked = |fleet: &str, role: &str, storage: &str| {
            let text = format!(
                "[k3s]\n{fleet}\nmachine_name = \"b\"\n[k3s.cluster]\nrole = \"{role}\"\n\
                 etcd_member_dir = \"{}\"\n[k3s.cluster.storage]\n{storage}",
                member.display()
            );
            cluster_section(host(&text)["k3s"].as_table().unwrap())
        };
        let two = "machines = [\"a\", \"b\"]";
        let full = "this fleet of 2 machines runs 1 server(s)";
        assert!(asked(two, "server", "").unwrap_err().contains(full));
        fs::create_dir(&member).unwrap();
        assert!(
            asked(two, "server", "").unwrap_err().contains(full),
            "an empty directory"
        );
        fs::create_dir(member.join("snap")).unwrap();
        assert_eq!(
            asked(two, "server", "").unwrap()["role"].as_str(),
            Some("server")
        );
        // Never a second first server, an agent or a slow disk.
        assert!(asked(two, "server-init", "").is_err());
        let agent = "machines = [\"a\", \"b\"]\nagents = [\"b\"]";
        assert!(asked(agent, "server", "").is_err());
        let slow = asked(two, "server", "b = \"usb-storage\"").unwrap_err();
        assert!(slow.contains("refused as a server"), "{slow}");
        assert_eq!(asked(two, "", "").unwrap()["role"].as_str(), Some("agent"));
    }

    #[test]
    fn refused_settings() {
        for role in SERVER_ROLES {
            for roster in ["", "machines = [\"a\", \"b\"]\n"] {
                let text = refusal(&format!(
                    "[k3s]\n{roster}machine_name = \"b\"\n[k3s.cluster]\nrole = \"{role}\"\n[k3s.cluster.storage]\nb = \"usb-storage\"\n"
                ));
                assert!(
                    text.starts_with("b (usb-storage) refused as a server"),
                    "{text}"
                );
            }
        }
        for (overlay, reason) in [
            (
                "[k3s.cluster]\nrole = \"server\"\n[k3s.cluster.storage]\nb = \"ssd\"",
                "machine_name is not set",
            ),
            (
                "[k3s]\nmachines = [\"a\", \"b\"]\nmachine_name = \"b\"\n[k3s.cluster]\nrole = \"server\"",
                "this fleet of 2 machines runs 1 server(s): a",
            ),
            (
                "[k3s]\nmachines = [\"a\"]\nmachine_name = \"a\"",
                "voter requires",
            ),
            ("[k3s]\nmachines = [\"a\", \"a\"]", "duplicate machine"),
            (
                "[k3s]\nmachines = [\"a\"]\nagents = [\"a\"]",
                "no eligible server",
            ),
            ("[k3s.cluster]\nservers = 4", "odd positive integer"),
            (
                "[k3s.cluster]\nunlisted_storage = \"tape\"",
                "unlisted_storage",
            ),
            ("[k3s.cluster]\nrole = \"leader\"", "role must be one of"),
            ("[k3s.cluster]\nrole = \"agent\"", "server_url must be"),
            (
                "[k3s.cluster]\nrole = \"agent\"\nserver_url = \"http://h:8450\"",
                "server_url must be",
            ),
            (
                "[k3s.cluster]\nrole = \"agent\"\nserver_url = \"https://h\"",
                "server_url must be",
            ),
            (
                "[k3s.cluster]\nrole = \"agent\"\nserver_url = \"https://:8450\"",
                "server_url must be",
            ),
            (
                "[k3s.cluster]\nrole = \"agent\"\nserver_url = \"https://h:99999\"",
                "server_url must be",
            ),
            (
                "[k3s.cluster]\nrole = \"agent\"\nserver_url = \"https://[zz]:8450\"",
                "server_url must be",
            ),
            (
                "[k3s.cluster]\nrole = \"server-init\"\ntoken_file = \"x\"",
                "absolute path",
            ),
            (
                "[k3s.cluster]\nrole = \"server-init\"\nflannel_iface = \"wsl-mirrored-node-ip\"",
                "agent guard",
            ),
            (
                "[k3s.cluster]\nrole = \"server-init\"\netcd_snapshot_retention = -1",
                "non-negative",
            ),
        ] {
            let text = refusal(overlay);
            assert!(text.contains(reason), "{overlay}: {text}");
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
    }

    #[test]
    fn the_marker_follows_the_role() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("k3s");
        let token = root.path().join("token");
        fs::write(&token, "x").unwrap();
        let run = |role: &str| {
            let (section, text) = plan(&host(&format!(
                "[k3s.cluster]\nrole = \"{role}\"\nserver_url = \"https://h:8450\"\ntoken_file = \"{}\"",
                token.display()
            )))
            .unwrap();
            apply(&dir, &section, text).unwrap();
            (dir.join(DROPIN).exists(), dir.join(AGENT_MARKER).exists())
        };
        for (role, files) in [
            ("agent", (true, true)),
            ("server", (true, false)),
            ("agent", (true, true)),
            ("", (false, false)),
        ] {
            assert_eq!(run(role), files, "{role}");
        }
        assert!(dir.is_dir());
    }

    #[test]
    fn a_layer_fails_on_syntax_only() {
        let root = tempfile::tempdir().unwrap();
        let layer = |name: &str, text: &str| {
            let path = root.path().join(name);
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
        let broken = merge(&[low.clone(), layer("broken", "[k3s\nkey = \"hidden\"")]).unwrap_err();
        assert!(
            broken.ends_with("broken: does not parse as TOML"),
            "{broken}"
        );
        let link = root.path().join("link");
        std::os::unix::fs::symlink("/nonexistent/layer", &link).unwrap();
        assert!(
            merge(&[low, link])
                .unwrap_err()
                .contains("not a regular file")
        );
        assert!(merge(&[]).is_err());
    }

    #[test]
    fn the_token_is_private_and_only_the_first_server_mints_it() {
        let root = tempfile::tempdir().unwrap();
        let token = root.path().join("a/b/token");
        assert_eq!(ensure_token(&token, "agent").unwrap_err().0, 3);
        assert!(!root.path().join("a").exists());
        assert!(ensure_token(&token, "server-init").unwrap());
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            (mode(&token), mode(token.parent().unwrap())),
            (0o600, 0o700)
        );
        let first = fs::read_to_string(&token).unwrap();
        assert_eq!(first.len(), 65);
        assert!(!ensure_token(&token, "server-init").unwrap());
        assert_eq!(fs::read_to_string(&token).unwrap(), first);

        write_atomic(&token, "x").unwrap();
        assert_eq!(mode(&token), 0o600);
        assert_eq!(fs::read_dir(token.parent().unwrap()).unwrap().count(), 1);
    }
}
