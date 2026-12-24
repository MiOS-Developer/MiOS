// AI-hint: Keeps a host's existing native K3s agent running when a server Quadlet shadows its unit, and refuses whatever it cannot prove.
// AI-related: usr/share/mios/mios.toml, usr/share/containers/systemd/mios-k3s.container, usr/lib/systemd/system/mios-k3s-cluster-config.service
//! The boot condition checks the declared role and the locally joined node before K3s starts.
//! Nothing here changes the cluster or writes a credential. Refusals name no configured value.
use crate::support::{at, config, run, Outcome};
use serde_json::{json, Value};
use std::{
    ffi::OsString,
    fs,
    io::{ErrorKind, Write},
    net::Ipv4Addr,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-k3s-agent-guard", main)];

const USAGE: &str = "usage: mios-k3s-agent-guard [-h] [--install | --start | --allow-role-projection | --render-projector-dropin]\n";
const UNIT: &str = "/etc/systemd/system/mios-k3s.service";
const CONFIG: &str = "/etc/rancher/k3s/config.yaml";
const GUARD: &str = "/usr/libexec/mios/mios-k3s-agent-guard";
const WSL_MIRRORED_IFACE: &str = "wsl-mirrored-node-ip";
const PROJECTOR_DROPIN: &str =
    "/etc/systemd/system/mios-k3s-cluster-config.service.d/99-mios-native-wsl-owner.conf";
const PROJECTOR_CONDITION: &str =
    "[Service]\nExecCondition=/usr/libexec/mios/mios-k3s-agent-guard --allow-role-projection\n";
const SYSTEMD: &str = "org.freedesktop.systemd1";
const SERVICE: &str = "\
# Local native agent selected from [k3s].agents by mios-k3s-agent-guard.
# Keep the current node data, token environment and unit-specific binary bindings.
[Unit]
Description=MiOS native K3s agent
Wants=network-online.target
After=network-online.target tailscaled.service
ConditionFileIsExecutable=/usr/bin/k3s
ConditionPathExists=/etc/rancher/node/password
ConditionPathIsDirectory=/var/lib/rancher/k3s/agent

[Service]
Type=notify
EnvironmentFile=/etc/mios/secrets/k3s.env
ExecCondition=/usr/libexec/mios/mios-k3s-agent-guard
ExecStartPre=-/sbin/modprobe br_netfilter
ExecStartPre=-/sbin/modprobe overlay
ExecStart=/usr/bin/k3s agent
KillMode=process
Delegate=yes
LimitNOFILE=1048576
LimitNPROC=infinity
LimitCORE=infinity
TasksMax=infinity
TimeoutStartSec=0
Restart=always
RestartSec=5s
RestartSteps=10
RestartMaxDelaySec=5min

[Install]
WantedBy=multi-user.target
";

/// `path`, absolute, below `root`: "/" on a host, a temporary directory in tests.
fn under(root: &Path, path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    root.join(path.strip_prefix("/").unwrap_or(path))
}

fn output(root: &Path, argv: &[&str], seconds: u64) -> Outcome<String> {
    let program = under(root, argv[0]);
    let mut command = vec![program.to_str().ok_or("unusable program path")?];
    command.extend(&argv[1..]);
    let failed = || {
        format!(
            "{} probe unavailable",
            argv[0].rsplit('/').next().unwrap_or_default()
        )
    };
    let done = run(&command, None, Some(Duration::from_secs(seconds))).map_err(|_| failed())?;
    if done.timed_out || done.code != 0 {
        return Err(failed().into());
    }
    Ok(String::from_utf8(done.stdout).map_err(|_| failed())?)
}

fn trusted(info: &fs::Metadata) -> bool {
    info.is_file() && info.uid() == 0 && info.mode() & 0o022 == 0 && info.size() > 0
}

/// The top-level scalars of the K3s base config. Lists and maps are skipped; YAML this reader
/// cannot place on one line (anchors, tags, multi-line strings) is refused, never guessed.
fn scalars(text: &str) -> Outcome<Vec<(String, String)>> {
    let bad = "unsupported syntax in the K3s config";
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Ok(Value::Object(map)) = serde_json::from_str(text) {
        let held = map
            .iter()
            .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())));
        return Ok(held.collect());
    }
    let key =
        regex::Regex::new(r#"^(?:"([^"\\]+)"|'([^']+)'|([A-Za-z0-9_][\w.+-]*))\s*:(?:\s+(.*))?$"#)?;
    let value = regex::Regex::new(
        r#"^(?:("(?:[^"\\]|\\.)*")|'((?:[^']|'')*)'|([|>\[{].*)|(-?[^\s"'|>\[\]{}&*!%@`,?#-].*?))?(?:(?:^|\s+)#.*)?\s*$"#,
    )?;
    let mut rows = Vec::new();
    let (mut nested, mut started, mut ended) = (false, false, false);
    let mut margin = None;
    for line in text.lines() {
        let body = line.trim_start_matches(' ');
        if body.trim().is_empty() || body.starts_with('#') {
            continue;
        }
        // One document: `---` may only open it, and nothing may follow `...`.
        let marker = line.split_once(" #").map_or(line, |cut| cut.0).trim_end();
        if ended || (marker == "---" && started) {
            return Err(bad.into());
        }
        ended = marker == "..." && started;
        started = true;
        if ended || marker == "---" {
            continue;
        }
        let margin = margin.get_or_insert_with(|| " ".repeat(line.len() - body.len()));
        let line = line.strip_prefix(margin.as_str()).ok_or(bad)?;
        if body.len() < line.len() || matches!(body, "-" | "]" | "}") || body.starts_with("- ") {
            if !nested {
                return Err(bad.into());
            }
            continue;
        }
        let found = key.captures(line).ok_or(bad)?;
        let name = found.iter().skip(1).take(3).flatten().next().ok_or(bad)?;
        let held = value
            .captures(found.get(4).map_or("", |rest| rest.as_str()))
            .ok_or(bad)?;
        let part = |n| held.get(n).map(|m| m.as_str());
        nested = part(3).is_some() || (1..=4).all(|n| part(n).is_none());
        // A later duplicate wins even when it holds no scalar.
        rows.retain(|row: &(String, String)| row.0 != name.as_str());
        let scalar = match (part(1), part(2), part(4)) {
            (Some(quoted), ..) => serde_json::from_str(quoted).map_err(|_| bad)?,
            (_, Some(quoted), _) => quoted.replace("''", "'"),
            (.., Some(plain)) if plain.contains(": ") || plain.ends_with(':') => {
                return Err(bad.into())
            }
            (.., Some(plain)) => plain.to_owned(),
            _ => continue,
        };
        rows.push((name.as_str().to_owned(), scalar));
    }
    Ok(rows)
}

/// The host of an https URL, without user, port or brackets.
fn https_host(url: &str) -> Option<&str> {
    let (scheme, rest) = url.split_once("://")?;
    let netloc = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let host = match netloc.strip_prefix('[') {
        Some(v6) => v6.split_once(']')?.0,
        None => netloc.split(':').next()?,
    };
    (scheme.eq_ignore_ascii_case("https") && !host.is_empty()).then_some(host)
}

/// The configured `node-ip` and join host, once this host is proven a declared native agent.
fn check_agent(root: &Path, ssot: &toml::Value) -> Outcome<(Option<String>, String)> {
    for path in [
        CONFIG,
        "/etc/mios/secrets/k3s.env",
        "/etc/rancher/node/password",
    ] {
        if !trusted(&fs::symlink_metadata(under(root, path))?) {
            return Err("native agent state is unavailable or unsafe".into());
        }
    }
    let rows = scalars(&fs::read_to_string(under(root, CONFIG))?)?;
    let field = |key: &str| {
        rows.iter()
            .find(|row| row.0 == key)
            .map(|row| row.1.as_str())
    };
    let (Some(node), Some(host)) = (
        field("node-name").filter(|name| !name.is_empty()),
        field("server").and_then(https_host),
    ) else {
        return Err("missing node name or join endpoint".into());
    };
    match fs::read_dir(under(root, CONFIG).with_file_name("config.yaml.d")) {
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        entries => {
            for entry in entries? {
                if entry?.file_name().as_encoded_bytes().ends_with(b".yaml") {
                    return Err(
                        "review additional K3s config before preserving the native role".into(),
                    );
                }
            }
        }
    }
    for key in ["k3s.agents", "k3s.machines"] {
        let names = at(ssot, key).and_then(toml::Value::as_array);
        if !names.is_some_and(|names| names.iter().any(|name| name.as_str() == Some(node))) {
            return Err("node is not a declared native agent".into());
        }
    }
    if at(ssot, "k3s.cluster.role").is_some_and(|role| role.as_str().map(str::trim) != Some("")) {
        return Err("a cluster role is already projected by another unit".into());
    }
    Ok((field("node-ip").map(str::to_owned), host.to_owned()))
}

fn mirrored_opt_in(ssot: &toml::Value) -> bool {
    at(ssot, "k3s.cluster.flannel_iface")
        .and_then(toml::Value::as_str)
        .is_some_and(|mode| mode.trim() == WSL_MIRRORED_IFACE)
}

fn mirrored_network(root: &Path) -> Outcome<()> {
    if output(root, &["/usr/bin/wslinfo", "--networking-mode"], 4)?.trim() != "mirrored" {
        return Err("WSL mirrored networking is not active".into());
    }
    Ok(())
}

fn validate_route(root: &Path, to: &str, node: &str, iface: &str, explicit: bool) -> Outcome<()> {
    let mut command = vec!["/usr/sbin/ip", "-j", "-4", "route", "get", to];
    if explicit {
        command.extend(["from", node]);
    }
    let routes: Vec<Value> = serde_json::from_str(&output(root, &command, 4)?)
        .map_err(|_| "could not parse the IPv4 join route")?;
    let [route] = routes.as_slice() else {
        return Err("could not parse the IPv4 join route".into());
    };
    let up = match route.get("flags") {
        None => true,
        Some(flags) => flags
            .as_array()
            .is_some_and(|flags| !flags.contains(&json!("linkdown"))),
    };
    if !up
        || !matches!(
            route.get("linkdown"),
            None | Some(Value::Null | Value::Bool(false))
        )
    {
        return Err("join route is marked linkdown or has invalid flags".into());
    }
    if route["dev"] != iface || route[if explicit { "from" } else { "prefsrc" }] != node {
        return Err("join route does not use the mirrored interface and node IPv4".into());
    }
    Ok(())
}

/// The one interface that carries the already configured K3s node IPv4.
fn mirrored_flannel_iface(root: &Path, node_ip: Option<&str>, join: &str) -> Outcome<String> {
    #[derive(serde::Deserialize)]
    struct Address {
        family: String,
        local: String,
        prefixlen: u32,
    }
    #[derive(serde::Deserialize)]
    struct Link {
        ifname: Option<String>,
        flags: Option<Vec<String>>,
        #[serde(default)]
        addr_info: Vec<Address>,
    }
    let literal = |text: &str| text.parse::<Ipv4Addr>().ok();
    let (Some(node), Some(join)) = (node_ip.and_then(literal), literal(join)) else {
        return Err("node-ip and the HTTPS join host must be literal IPv4 addresses".into());
    };
    let tailnet = |ip: Ipv4Addr| ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64;
    if !tailnet(node) || !tailnet(join) || node == join {
        return Err("node and join IPv4 must be distinct tailnet addresses".into());
    }
    mirrored_network(root)?;
    let (node, join) = (node.to_string(), join.to_string());
    let shown = output(root, &["/usr/sbin/ip", "-j", "-4", "address", "show"], 4)?;
    let links: Vec<Link> = serde_json::from_str(&shown)
        .map_err(|_| "could not read the mirrored IPv4 interface inventory")?;
    let matches: Vec<_> = links
        .iter()
        .flat_map(|link| link.addr_info.iter().map(move |address| (link, address)))
        .filter(|(_, address)| address.family == "inet" && address.local == node)
        .collect();
    let [(link, address)] = matches.as_slice() else {
        let count = matches.len();
        return Err(format!(
            "expected one interface carrying the configured node IPv4; found {count}"
        )
        .into());
    };
    if !link.flags.iter().flatten().any(|flag| flag == "UP") {
        return Err("the matching mirrored interface is not UP".into());
    }
    let named = |name: &&str| {
        (1..=15).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
    };
    let Some(iface) = link
        .ifname
        .as_deref()
        .filter(named)
        .filter(|_| address.prefixlen == 32)
    else {
        return Err("node IPv4 must be a /32 on a valid mirrored interface".into());
    };
    // Both the kernel's preferred source and an explicit source lookup must agree.
    validate_route(root, &join, &node, iface, false)?;
    validate_route(root, &join, &node, iface, true)?;
    Ok(iface.to_owned())
}

fn effective_iface(
    root: &Path,
    ssot: &toml::Value,
    node_ip: Option<&str>,
    join: &str,
    env: impl Fn(&str) -> Option<OsString>,
) -> Outcome<String> {
    if !mirrored_opt_in(ssot) {
        return Err("--start requires the native mirrored WSL opt-in".into());
    }
    let set = |key| env(key).is_some_and(|value| !value.is_empty());
    if env("K3S_CONFIG_FILE").is_some_and(|path| path != CONFIG)
        || ["K3S_URL", "K3S_NODE_IP", "K3S_NODE_NAME"]
            .into_iter()
            .any(set)
    {
        return Err(
            "environment overrides prevent verifying the effective K3s configuration".into(),
        );
    }
    mirrored_flannel_iface(root, node_ip, join)
}

fn root_owned_regular(path: &Path) -> Outcome<()> {
    if !trusted(&fs::symlink_metadata(path)?) || fs::canonicalize(path)? != path {
        return Err("untrusted native unit or guard file".into());
    }
    Ok(())
}

/// Whether this process runs the installed guard.
fn is_installed_guard(root: &Path) -> Outcome<bool> {
    let (guard, own) = (
        fs::metadata(under(root, GUARD))?,
        fs::metadata("/proc/self/exe")?,
    );
    Ok((guard.dev(), guard.ino()) == (own.dev(), own.ino()))
}

fn bus_value(root: &Path, args: &[&str], signature: &str) -> Outcome<Value> {
    let mut command = vec![
        "/usr/bin/busctl",
        "--address=unix:path=/run/dbus/system_bus_socket",
        "--json=short",
    ];
    command.extend(args);
    let mut reply: Value = serde_json::from_str(&output(root, &command, 4)?)?;
    if reply["type"] != signature {
        return Err("unexpected systemd property type".into());
    }
    Ok(reply["data"].take())
}

fn verify_projection_owner(root: &Path, ssot: &toml::Value) -> Outcome<()> {
    for path in [UNIT, PROJECTOR_DROPIN] {
        root_owned_regular(&under(root, path))?;
    }
    // The guard is installed as a link to the multi-call binary: the link and its target must both be root's.
    let guard = under(root, GUARD);
    if fs::symlink_metadata(&guard)?.uid() != 0 {
        return Err("untrusted native unit or guard file".into());
    }
    root_owned_regular(&fs::canonicalize(&guard)?)?;
    if !is_installed_guard(root)?
        || fs::read_to_string(under(root, PROJECTOR_DROPIN))? != PROJECTOR_CONDITION
    {
        return Err("the loaded guard or its authorized projector condition does not match".into());
    }
    check_agent(root, ssot)?;
    mirrored_network(root)?;

    // GetUnit only reads the already loaded unit.
    let manager = format!("{SYSTEMD}.Manager");
    let name = UNIT.rsplit('/').next().unwrap_or_default();
    let call = [
        "call",
        SYSTEMD,
        "/org/freedesktop/systemd1",
        &manager,
        "GetUnit",
        "s",
        name,
    ];
    let found = bus_value(root, &call, "o")?;
    let object = match found.as_array().map(Vec::as_slice) {
        Some([Value::String(object)]) => object.as_str(),
        _ => "",
    };
    let id = object
        .strip_prefix("/org/freedesktop/systemd1/unit/")
        .unwrap_or_default();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err("unexpected native systemd unit identity".into());
    }
    let property = |interface: &str, name: &str, signature: &str| {
        let interface = format!("{SYSTEMD}.{interface}");
        bus_value(
            root,
            &["get-property", SYSTEMD, object, &interface, name],
            signature,
        )
    };
    if property("Unit", "FragmentPath", "s")? != UNIT
        || property("Unit", "NeedDaemonReload", "b")? != false
    {
        return Err("the active unit definition is not the current local native unit".into());
    }
    let dropins: Vec<PathBuf> = serde_json::from_value(property("Unit", "DropInPaths", "as")?)?;
    if dropins.len() > 32 {
        return Err("unverified native unit drop-in list".into());
    }
    for path in dropins {
        if !path.starts_with("/etc/systemd/system") && !path.starts_with("/usr/lib/systemd/system")
        {
            return Err("native unit has a nonpersistent drop-in".into());
        }
        root_owned_regular(&under(root, path))?;
    }
    // Each record starts with the program, its argv and whether systemd ignores its failure.
    for (name, expected) in [
        ("ExecCondition", json!([[GUARD, [GUARD], false]])),
        ("ExecStart", json!([[GUARD, [GUARD, "--start"], false]])),
        (
            "ExecStartPre",
            json!([
                ["/sbin/modprobe", ["/sbin/modprobe", "br_netfilter"], true],
                ["/sbin/modprobe", ["/sbin/modprobe", "overlay"], true]
            ]),
        ),
        ("ExecStartPost", json!([])),
    ] {
        let mut commands = property("Service", name, "a(sasbttttuii)")?;
        for record in commands.as_array_mut().into_iter().flatten() {
            if let Some(fields) = record.as_array_mut() {
                fields.truncate(3);
            }
        }
        if commands != expected {
            return Err("the effective native guard commands do not match".into());
        }
    }
    Ok(())
}

/// A systemd ExecCondition: 0 continues, 1 skips for the native owner, 255 fails because ownership is unproven.
fn allow_role_projection(root: &Path, ssot: Outcome<toml::Value>) -> (i32, String) {
    let proven = ssot.and_then(|ssot| {
        let opted = mirrored_opt_in(&ssot);
        if opted {
            verify_projection_owner(root, &ssot)?;
        }
        Ok(opted)
    });
    match proven {
        Ok(false) => (0, String::new()),
        Ok(true) => (
            1,
            "Native mirrored WSL agent owns K3s configuration; skipping role projection\n".into(),
        ),
        Err(error) => (
            255,
            format!("Native K3s projection ownership could not be verified ({error})\n"),
        ),
    }
}

fn render_service(mirrored: bool) -> String {
    if mirrored {
        SERVICE.replace(
            "ExecStart=/usr/bin/k3s agent\n",
            &format!("ExecStart={GUARD} --start\n"),
        )
    } else {
        SERVICE.to_owned()
    }
}

fn install(root: &Path, ssot: &toml::Value) -> Outcome<()> {
    let name = UNIT.rsplit('/').next().unwrap_or_default();
    let show = [
        "/usr/bin/systemctl",
        "show",
        name,
        "-p",
        "MainPID",
        "--value",
    ];
    let pid: u32 = output(root, &show, 15)?.trim().parse()?;
    if pid <= 1
        || fs::read_to_string(under(root, format!("/proc/{pid}/comm")))?.trim() != "k3s-agent"
    {
        return Err("only an active native agent can be preserved".into());
    }
    let guard = fs::metadata(under(root, GUARD))?;
    if !is_installed_guard(root)? || guard.uid() != 0 || guard.mode() & 0o022 != 0 {
        return Err("install the root-owned guard first".into());
    }
    let service = render_service(mirrored_opt_in(ssot));
    let unit = under(root, UNIT);
    if !unit.is_symlink() && fs::read(&unit).is_ok_and(|text| text == service.as_bytes()) {
        return Ok(());
    }
    let mut out = tempfile::NamedTempFile::new_in(unit.parent().ok_or("no unit directory")?)?;
    out.write_all(service.as_bytes())?;
    out.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    out.as_file().sync_all()?;
    // A hard link never replaces an existing local policy, including a mask.
    Ok(fs::hard_link(out.path(), unit)?)
}

fn agent_command(root: &Path, iface: &str) -> Command {
    let mut command = Command::new(under(root, "/usr/bin/k3s"));
    command
        .arg0("k3s")
        .args(["agent", "--flannel-iface", iface]);
    command
}

/// Runs the checks and the chosen action; the error is the whole line to print.
fn operate(root: &Path, ssot: Outcome<toml::Value>, action: &str) -> Result<(), String> {
    let failed = |error| format!("Native K3s agent precondition failed ({error})\n");
    let ssot = ssot.map_err(failed)?;
    let (node_ip, join) = check_agent(root, &ssot).map_err(failed)?;
    if action == "--start" {
        let env = |key: &str| std::env::var_os(key);
        let iface = effective_iface(root, &ssot, node_ip.as_deref(), &join, env)
            .map_err(|error| format!("Native K3s agent cannot use mirrored Flannel: {error}\n"))?;
        return Err(failed(agent_command(root, &iface).exec().into()));
    }
    if action == "--install" {
        install(root, &ssot).map_err(failed)?;
    }
    Ok(())
}

/// The exit status and what to print; None for arguments it does not know.
fn respond(
    root: &Path,
    ssot: impl Fn() -> Outcome<toml::Value>,
    args: &[&str],
) -> Option<(i32, String)> {
    Some(match args {
        ["-h" | "--help"] => (0, USAGE.to_owned()),
        ["--allow-role-projection"] => allow_role_projection(root, ssot()),
        ["--render-projector-dropin"] => (0, PROJECTOR_CONDITION.to_owned()),
        [] | ["--install" | "--start"] => {
            match operate(root, ssot(), args.first().unwrap_or(&"")) {
                Ok(()) => (0, String::new()),
                Err(line) => (1, line),
            }
        }
        _ => return None,
    })
}

fn main(args: &[String]) -> i32 {
    // A parse error can quote the file, and a tier may hold secrets.
    let ssot = || config().map_err(|_| "the MiOS configuration could not be read".into());
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let Some((code, text)) = respond(Path::new("/"), ssot, &args) else {
        let _ = std::io::stderr().write_all(USAGE.as_bytes());
        return 2;
    };
    // systemd acts on the status, so a closed log must not change it.
    let _ = std::io::stdout().write_all(text.as_bytes());
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const NODE: &str = "100.90.1.7";
    const JOIN: &str = "100.91.1.8";
    const BASE: &str = "server: https://100.91.1.8:6443\nnode-name: wsl-agent\nnode-ip: \"100.90.1.7\"\nnode-label:\n  - a=b\n";

    fn put(root: &Path, path: &str, text: &str, mode: u32) {
        let file = under(root, path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, text).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn ssot(agents: &str, role: &str) -> toml::Value {
        format!("[k3s]\nagents=[{agents}]\nmachines=[\"a\",\"wsl-agent\"]\n[k3s.cluster]\n{role}\nflannel_iface=\"wsl-mirrored-node-ip\"\n")
            .parse()
            .unwrap()
    }

    #[test]
    fn config_text_is_read_and_units_are_rendered_exactly() {
        let accepted: [(&str, &[(&str, &str)]); 4] = [
            (
                "---\n# c\n'server': 'https://u:p@100.91.1.8:1/x'  # c\nnode-name: a\nv: -5\nnode-name: wsl-agent # hi\nx: |\n  node-name: zz\ny: [\n  \"b\"\n]\nz:\n- node-name: b\n",
                &[("server", "https://u:p@100.91.1.8:1/x"), ("v", "-5"), ("node-name", "wsl-agent")],
            ),
            ("\u{feff}# c\n---\na: b\n...\n# end\n", &[("a", "b")]),
            ("\n--- # c\n  a: b\n  n:\n    - c\n", &[("a", "b")]),
            ("{\"a\": \"b\", \"n\": [1]}", &[("a", "b")]),
        ];
        for (text, want) in accepted {
            let rows = scalars(text).unwrap();
            let rows: Vec<_> = rows.iter().map(|(key, value)| (&**key, &**value)).collect();
            assert_eq!(rows, want, "{text}");
        }
        for text in [
            "a: b\n---\nc: d",
            "---\n---\na: b",
            "  a: b\nc: d",
            "a: b\n...\nc: d",
            "}{",
            "a: b: c",
            "a: &x 1",
            "a: b\n  c",
            "a: \"b",
            "- a",
        ] {
            assert!(scalars(text).is_err(), "{text}");
        }
        assert_eq!(https_host("https://u:p@100.91.1.8:1/x"), Some(JOIN));
        assert_eq!(https_host("http://100.91.1.8"), None);

        assert_eq!(render_service(false), SERVICE);
        let mirrored = render_service(true);
        assert!(mirrored.contains(&format!("\nExecStart={GUARD} --start\n")));
        assert!(!mirrored.contains("ExecStart=/usr/bin/k3s agent"));
    }

    #[test]
    fn a_native_agent_is_kept_only_while_everything_about_it_is_proven() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // A declared, joined and opted-in agent whose unit is not installed yet.
        for (path, text, mode) in [
            (CONFIG, BASE, 0o600),
            ("/etc/mios/secrets/k3s.env", "K3S_TOKEN=x\n", 0o600),
            ("/etc/rancher/node/password", "p\n", 0o600),
            ("/proc/4242/comm", "k3s-agent\n", 0o644),
            ("/usr/bin/systemctl", "#!/bin/sh\necho 4242\n", 0o755),
            (PROJECTOR_DROPIN, PROJECTOR_CONDITION, 0o644),
        ] {
            put(root, path, text, mode);
        }
        let (unit, guard) = (under(root, UNIT), under(root, GUARD));
        fs::create_dir_all(guard.parent().unwrap()).unwrap();
        symlink(std::env::current_exe().unwrap(), &guard).unwrap();

        let nic = format!(
            r#"{{"ifname":"eth2","flags":["UP"],"addr_info":[{{"family":"inet","local":"{NODE}","prefixlen":32}}]}}"#
        );
        let preferred = format!(r#"[{{"dev":"eth2","prefsrc":"{NODE}","flags":[]}}]"#);
        let forced = format!(r#"[{{"dev":"eth2","from":"{NODE}"}}]"#);
        let find = |join: &str| {
            mirrored_flannel_iface(root, Some(NODE), join).map_err(|error| error.to_string())
        };
        // Each row replaces one answer: network mode, links, preferred route or forced route.
        // The good row comes last, so the later cases run on a working network.
        for (slot, answer, want) in [
            (0, "nat".to_owned(), Err("not active")),
            (1, "[]".to_owned(), Err("found 0")),
            (1, format!("[{nic},{nic}]"), Err("found 2")),
            (1, format!("[{}]", nic.replace(":32", ":24")), Err("a /32")),
            (
                1,
                format!("[{}]", nic.replace(r#""UP""#, "")),
                Err("not UP"),
            ),
            (
                2,
                preferred.replace("[]", r#"["linkdown"]"#),
                Err("linkdown"),
            ),
            (3, forced.replace("eth2", "eth0"), Err("does not use")),
            (2, "[]".to_owned(), Err("could not parse")),
            (1, format!("[{{}},{nic}]"), Ok("eth2")),
        ] {
            let mut answers = [
                "mirrored".to_owned(),
                format!("[{nic}]"),
                preferred.clone(),
                forced.clone(),
            ];
            answers[slot] = answer;
            let [mode, links, preferred, forced] = answers;
            put(
                root,
                "/usr/bin/wslinfo",
                &format!("#!/bin/sh\necho {mode}\n"),
                0o755,
            );
            let ip = format!("#!/bin/sh\ncase \"$*\" in *address*) echo '{links}';; *from*) echo '{forced}';; *) echo '{preferred}';; esac\n");
            put(root, "/usr/sbin/ip", &ip, 0o755);
            match want {
                Ok(iface) => assert_eq!(find(JOIN).unwrap(), iface),
                Err(reason) => {
                    let error = find(JOIN).unwrap_err();
                    assert!(error.contains(reason), "{reason}: {error}");
                }
            }
        }
        for join in ["", "join.example.test", "10.0.1.2", NODE] {
            assert!(find(join).is_err(), "{join}");
        }

        let status = |ssot: &toml::Value| allow_role_projection(root, Ok(ssot.clone())).0;
        let other = "[k3s.cluster]\nflannel_iface=\"tailscale0\"\n"
            .parse()
            .unwrap();
        assert_eq!(
            allow_role_projection(Path::new("/nonexistent"), Ok(other)),
            (0, String::new())
        );
        let declared = ssot("\"wsl-agent\"", "");
        if fs::metadata(root).unwrap().uid() != 0 {
            assert!(check_agent(root, &declared).is_err());
            assert!(install(root, &declared).is_err());
            put(root, UNIT, SERVICE, 0o644);
            assert_eq!(status(&declared), 255);
            return;
        }

        let agent = |ssot: &toml::Value| check_agent(root, ssot).map_err(|error| error.to_string());
        let proven: Result<_, String> = Ok((Some(NODE.to_owned()), JOIN.to_owned()));
        for (agents, role, want) in [
            ("\"wsl-agent\"", "", proven.clone()),
            ("\"wsl-agent\"", "role=\"\"", proven),
            (
                "",
                "",
                Err("node is not a declared native agent".to_owned()),
            ),
            (
                "\"wsl-agent\"",
                "role=\"agent\"",
                Err("a cluster role is already projected by another unit".to_owned()),
            ),
        ] {
            assert_eq!(agent(&ssot(agents, role)), want, "[{agents}] {role}");
        }
        assert_eq!(status(&declared), 255, "no installed unit");
        put(root, "/etc/rancher/k3s/config.yaml.d/a.yaml", "", 0o644);
        assert_eq!(
            agent(&declared).unwrap_err(),
            "review additional K3s config before preserving the native role"
        );
        fs::remove_dir_all(under(root, "/etc/rancher/k3s/config.yaml.d")).unwrap();
        put(root, CONFIG, BASE, 0o620);
        assert_eq!(
            operate(root, Ok(declared.clone()), "").unwrap_err(),
            "Native K3s agent precondition failed (native agent state is unavailable or unsafe)\n"
        );
        put(root, CONFIG, BASE, 0o600);

        for _ in 0..2 {
            install(root, &declared).unwrap();
            assert_eq!(fs::read_to_string(&unit).unwrap(), render_service(true));
            let info = fs::metadata(&unit).unwrap();
            assert_eq!((info.mode() & 0o7777, info.nlink()), (0o644, 1));
        }

        let bus = format!(
            "#!/bin/sh\nfor last; do :; done\ncat {}/bus/$last\n",
            root.display()
        );
        put(root, "/usr/bin/busctl", &bus, 0o755);
        let command =
            |argv: Value, ignored: bool| json!([argv[0], argv, ignored, 0, 0, 0, 0, 0, 0, 0]);
        let modprobe = |module: &str| command(json!(["/sbin/modprobe", module]), true);
        let exec = "a(sasbttttuii)";
        // Property, its type, the proven value and a wrong one.
        let properties = [
            (
                "mios-k3s.service",
                "o",
                json!(["/org/freedesktop/systemd1/unit/a_2eb"]),
                json!(["/org/freedesktop/systemd1/unit/a-b"]),
            ),
            (
                "FragmentPath",
                "s",
                json!(UNIT),
                json!("/run/systemd/system/mios-k3s.service"),
            ),
            ("NeedDaemonReload", "b", json!(false), json!(true)),
            (
                "DropInPaths",
                "as",
                json!([]),
                json!(["/run/systemd/system/mios-k3s.service.d/a.conf"]),
            ),
            (
                "ExecCondition",
                exec,
                json!([command(json!([GUARD]), false)]),
                json!([command(json!([GUARD]), true)]),
            ),
            (
                "ExecStart",
                exec,
                json!([command(json!([GUARD, "--start"]), false)]),
                json!([command(json!(["/usr/bin/k3s", "agent"]), false)]),
            ),
            (
                "ExecStartPre",
                exec,
                json!([modprobe("br_netfilter"), modprobe("overlay")]),
                json!([modprobe("br_netfilter")]),
            ),
            (
                "ExecStartPost",
                exec,
                json!([]),
                json!([modprobe("overlay")]),
            ),
        ];
        let answer = |name: &str, kind: &str, data: &Value| {
            let reply = json!({"type": kind, "data": data}).to_string();
            put(root, &format!("/bus/{name}"), &reply, 0o644);
        };
        for (name, kind, good, _) in &properties {
            answer(name, kind, good);
        }
        assert_eq!(status(&declared), 1);
        for (name, kind, good, wrong) in &properties {
            answer(name, kind, wrong);
            assert_eq!(status(&declared), 255, "{name}");
            answer(name, "x", good);
            assert_eq!(status(&declared), 255, "{name} type");
            answer(name, kind, good);
        }
        for (path, text, mode, want) in [
            (UNIT, SERVICE, 0o664, 255),
            (UNIT, SERVICE, 0o644, 1),
            (PROJECTOR_DROPIN, "[Service]\n", 0o644, 255),
        ] {
            put(root, path, text, mode);
            assert_eq!(status(&declared), want, "{path} {mode:o}");
        }

        // A masked unit is a local policy and stays.
        fs::remove_file(&unit).unwrap();
        symlink("/dev/null", &unit).unwrap();
        assert!(install(root, &declared).is_err());
        assert!(unit.is_symlink());
        fs::remove_file(&unit).unwrap();
        put(root, "/proc/4242/comm", "k3s-server\n", 0o644);
        assert!(install(root, &declared).is_err());
        put(root, "/proc/4242/comm", "k3s-agent\n", 0o644);
        // Another program at the guard's path is not this process.
        fs::remove_file(&guard).unwrap();
        put(root, GUARD, "#!/bin/sh\n", 0o755);
        assert!(install(root, &declared).is_err());
        assert!(!unit.exists());
    }

    fn answers(root: &Path, mode: &str, links: &str, preferred: &str, forced: &str) {
        put(
            root,
            "/usr/bin/wslinfo",
            &format!("#!/bin/sh\necho {mode}\n"),
            0o755,
        );
        let ip = format!("#!/bin/sh\ncase \"$*\" in *address*) echo '{links}';; *from*) echo '{forced}';; *) echo '{preferred}';; esac\n");
        put(root, "/usr/sbin/ip", &ip, 0o755);
    }

    fn nic(name: &str, prefix: u8, flags: &str) -> String {
        format!(
            r#"{{"ifname":"{name}","flags":[{flags}],"addr_info":[{{"family":"inet","local":"{NODE}","prefixlen":{prefix}}}]}}"#
        )
    }

    #[test]
    fn the_interface_follows_the_configured_address_or_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let good = nic("eth2", 32, r#""UP""#);
        let (preferred, forced) = (
            format!(r#"[{{"dev":"eth2","prefsrc":"{NODE}","flags":[]}}]"#),
            format!(r#"[{{"dev":"eth2","from":"{NODE}"}}]"#),
        );
        let find = |join: &str| {
            mirrored_flannel_iface(root, Some(NODE), join).map_err(|error| error.to_string())
        };
        answers(
            root,
            "mirrored",
            &format!("[{{}},{good}]"),
            &preferred,
            &forced,
        );
        assert_eq!(find(JOIN).unwrap(), "eth2");
        // A renumbered interface is found by its address.
        let eth1 = |text: &str| text.replace("eth2", "eth1");
        let neighbour = nic("eth0", 32, r#""UP""#).replace(NODE, "100.90.1.70");
        let links = format!("[{neighbour},{}]", eth1(&good));
        answers(root, "mirrored", &links, &eth1(&preferred), &eth1(&forced));
        assert_eq!(find(JOIN).unwrap(), "eth1");
        for join in ["", "join.example.test", "10.0.1.2", NODE] {
            assert!(find(join).is_err(), "{join}");
        }
        for (mode, links, preferred, forced, reason) in [
            (
                "nat",
                format!("[{good}]"),
                &preferred,
                &forced,
                "not active",
            ),
            ("mirrored", "[]".into(), &preferred, &forced, "found 0"),
            (
                "mirrored",
                format!("[{neighbour}]"),
                &preferred,
                &forced,
                "found 0",
            ),
            (
                "mirrored",
                format!("[{good}]"),
                &preferred.replace("eth2", "eth0"),
                &forced,
                "does not use",
            ),
            (
                "mirrored",
                format!("[{good}]"),
                &preferred.replace(NODE, "100.90.1.70"),
                &forced,
                "does not use",
            ),
            (
                "mirrored",
                format!("[{good}]"),
                &preferred,
                &forced.replace(NODE, "100.90.1.70"),
                "does not use",
            ),
            (
                "mirrored",
                format!("[{good}]"),
                &preferred,
                &forced.replace("}]", r#","linkdown":true}]"#),
                "linkdown",
            ),
            (
                "mirrored",
                format!("[{good},{}]", eth1(&good)),
                &preferred,
                &forced,
                "found 2",
            ),
            (
                "mirrored",
                format!("[{}]", nic("eth2", 24, r#""UP""#)),
                &preferred,
                &forced,
                "a /32",
            ),
            (
                "mirrored",
                format!("[{}]", nic("eth2", 32, "")),
                &preferred,
                &forced,
                "not UP",
            ),
            (
                "mirrored",
                format!("[{good}]"),
                &preferred.replace("[]", r#"["linkdown"]"#),
                &forced,
                "linkdown",
            ),
            (
                "mirrored",
                format!("[{good}]"),
                &preferred,
                &forced.replace("eth2", "eth0"),
                "does not use",
            ),
            (
                "mirrored",
                format!("[{good}]"),
                &"[]".into(),
                &forced,
                "could not parse",
            ),
        ] {
            answers(root, mode, &links, preferred, forced);
            let error = find(JOIN).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
    }

    #[test]
    fn only_an_opted_in_unit_starts_through_the_guard() {
        assert_eq!(render_service(false), SERVICE);
        let mirrored = render_service(true);
        assert!(mirrored.contains(&format!("\nExecStart={GUARD} --start\n")));
        assert!(mirrored.contains(&format!("\nExecCondition={GUARD}\n")));
        assert_eq!(
            mirrored.replace(&format!("{GUARD} --start"), "/usr/bin/k3s agent"),
            SERVICE
        );
        assert!(SERVICE.contains("\nExecStart=/usr/bin/k3s agent\n"));
        for iface in ["tailscale0", "eth1", ""] {
            let other = opted(iface);
            assert!(!mirrored_opt_in(&other), "{iface}");
            assert_eq!(
                allow_role_projection(Path::new("/nonexistent"), Ok(other)),
                (0, String::new())
            );
        }
    }

    fn opted(iface: &str) -> toml::Value {
        format!("[k3s.cluster]\nflannel_iface=\"{iface}\"\n")
            .parse()
            .unwrap()
    }

    #[test]
    fn the_guarded_start_adds_only_the_interface_and_trusts_no_override() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        answers(
            root,
            "mirrored",
            &format!("[{}]", nic("eth2", 32, r#""UP""#)),
            &format!(r#"[{{"dev":"eth2","prefsrc":"{NODE}"}}]"#),
            &format!(r#"[{{"dev":"eth2","from":"{NODE}"}}]"#),
        );
        let iface = |mode: &str, set: Option<(&str, &str)>| {
            effective_iface(root, &opted(mode), Some(NODE), JOIN, |key| {
                let (name, value) = set?;
                (name == key).then(|| value.into())
            })
            .map_err(|error| error.to_string())
        };
        for set in [
            None,
            Some(("K3S_CONFIG_FILE", CONFIG)),
            Some(("K3S_URL", "")),
        ] {
            assert_eq!(iface(WSL_MIRRORED_IFACE, set).unwrap(), "eth2", "{set:?}");
        }
        assert!(iface("tailscale0", None).unwrap_err().contains("opt-in"));
        for set in [
            ("K3S_CONFIG_FILE", "/other.yaml"),
            ("K3S_URL", "https://other"),
            ("K3S_NODE_IP", "100.64.0.1"),
            ("K3S_NODE_NAME", "other-node"),
        ] {
            let error = iface(WSL_MIRRORED_IFACE, Some(set)).unwrap_err();
            assert!(error.contains("environment overrides"), "{set:?}: {error}");
        }
        let command = agent_command(root, "eth2");
        assert_eq!(
            command.get_program(),
            under(root, "/usr/bin/k3s").as_os_str()
        );
        assert!(command.get_args().eq(["agent", "--flannel-iface", "eth2"]));
        // A real start would replace this process with a program that fails.
        put(root, "/usr/bin/k3s", "#!/bin/sh\nexit 1\n", 0o755);
        let line = operate(root, Ok(opted(WSL_MIRRORED_IFACE)), "--start").unwrap_err();
        assert!(line.contains("precondition failed"), "{line}");
    }

    #[test]
    fn only_a_root_owned_nonempty_file_at_its_own_path_is_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let ok = |path: &str| root_owned_regular(&under(&root, path)).is_ok();
        put(&root, "/a/file", "x", 0o644);
        std::os::unix::fs::symlink(root.join("a/file"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("b")).unwrap();
        assert!(!ok("/link") && !ok("/b/file") && !ok("/a"));
        if fs::metadata(&root).unwrap().uid() != 0 {
            assert!(!ok("/a/file"));
            return;
        }
        assert!(ok("/a/file"));
        for mode in [0o664, 0o646] {
            put(&root, "/a/file", "x", mode);
            assert!(!ok("/a/file"), "{mode:o}");
        }
        put(&root, "/a/file", "", 0o644);
        assert!(!ok("/a/file"));
        put(&root, "/a/file", "x", 0o644);
        std::os::unix::fs::chown(root.join("a/file"), Some(1000), None).unwrap();
        assert!(!ok("/a/file"));
    }

    /// A host whose native agent is declared, joined, installed and opted in to mirrored WSL.
    fn native_host(root: &Path) -> toml::Value {
        put(root, CONFIG, BASE, 0o600);
        put(root, "/etc/mios/secrets/k3s.env", "K3S_TOKEN=x\n", 0o600);
        put(root, "/etc/rancher/node/password", "p\n", 0o600);
        put(root, "/proc/4242/comm", "k3s-agent\n", 0o644);
        put(root, "/usr/bin/systemctl", "#!/bin/sh\necho 4242\n", 0o755);
        put(root, PROJECTOR_DROPIN, PROJECTOR_CONDITION, 0o644);
        answers(root, "mirrored", "[]", "[]", "[]");
        let guard = under(root, GUARD);
        fs::create_dir_all(guard.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), guard).unwrap();
        "[k3s]\nagents=[\"wsl-agent\"]\nmachines=[\"wsl-agent\"]\n[k3s.cluster]\nflannel_iface=\"wsl-mirrored-node-ip\"\n"
            .parse()
            .unwrap()
    }

    #[test]
    fn projection_is_skipped_only_for_the_loaded_native_unit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ssot = native_host(root);
        put(root, UNIT, SERVICE, 0o644);
        let bus = format!(
            "#!/bin/sh\nfor last; do :; done\ncat {}/bus/$last\n",
            root.display()
        );
        put(root, "/usr/bin/busctl", &bus, 0o755);
        let command =
            |argv: Value, ignored: bool| json!([argv[0], argv, ignored, 0, 0, 0, 0, 0, 0, 0]);
        let modprobe = |module| command(json!(["/sbin/modprobe", module]), true);
        let exec = "a(sasbttttuii)";
        let good = [
            (
                "mios-k3s.service",
                "o",
                json!(["/org/freedesktop/systemd1/unit/a_2eb"]),
            ),
            ("FragmentPath", "s", json!(UNIT)),
            ("NeedDaemonReload", "b", json!(false)),
            ("DropInPaths", "as", json!([])),
            (
                "ExecCondition",
                exec,
                json!([command(json!([GUARD]), false)]),
            ),
            (
                "ExecStart",
                exec,
                json!([command(json!([GUARD, "--start"]), false)]),
            ),
            (
                "ExecStartPre",
                exec,
                json!([modprobe("br_netfilter"), modprobe("overlay")]),
            ),
            ("ExecStartPost", exec, json!([])),
        ];
        let answer = |name: &str, kind: &str, data: &Value| {
            let reply = json!({"type": kind, "data": data}).to_string();
            put(root, &format!("/bus/{name}"), &reply, 0o644);
        };
        for (name, kind, data) in &good {
            answer(name, kind, data);
        }
        let status = || allow_role_projection(root, Ok(ssot.clone())).0;
        if fs::metadata(root).unwrap().uid() != 0 {
            assert_eq!(status(), 255);
            return;
        }
        assert_eq!(status(), 1);
        for ((name, kind, data), wrong) in good.iter().zip([
            json!(["/org/freedesktop/systemd1/unit/a-b"]),
            json!("/run/systemd/system/mios-k3s.service"),
            json!(true),
            json!(["/run/systemd/system/mios-k3s.service.d/a.conf"]),
            json!([command(json!([GUARD]), true)]),
            json!([command(json!(["/usr/bin/k3s", "agent"]), false)]),
            json!([modprobe("br_netfilter")]),
            json!([modprobe("overlay")]),
        ]) {
            answer(name, kind, &wrong);
            assert_eq!(status(), 255, "{name}");
            answer(name, "x", data);
            assert_eq!(status(), 255, "{name} type");
            answer(name, kind, data);
        }
        let cluster_config =
            || command(json!(["/usr/libexec/mios/mios-k3s-cluster-config"]), false);
        for (at, wrong) in [
            (0, json!("not an object path array")),
            (0, json!(["not/a/loaded/unit"])),
            (
                5,
                json!([
                    command(json!([GUARD, "--start"]), false),
                    command(json!(["/bin/false"]), false)
                ]),
            ),
            (6, json!([cluster_config()])),
            (7, json!([cluster_config()])),
        ] {
            let (name, kind, data) = &good[at];
            answer(name, kind, &wrong);
            assert_eq!(status(), 255, "{name}: {wrong}");
            answer(name, kind, data);
        }
        assert_eq!(status(), 1);
        // A persistent drop-in is accepted only while it is itself trusted.
        let extra = "/etc/systemd/system/mios-k3s.service.d/99-native-flannel.conf";
        answer("DropInPaths", "as", &json!([extra]));
        for (mode, expected) in [(0o644, 1), (0o664, 255)] {
            put(root, extra, "[Service]\n", mode);
            assert_eq!(status(), expected, "{mode:o}");
        }
        answer("DropInPaths", "as", &json!([]));
        for path in [UNIT, PROJECTOR_DROPIN] {
            let file = under(root, path);
            for (mode, expected) in [(0o664, 255), (0o644, 1)] {
                fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
                assert_eq!(status(), expected, "{path} {mode:o}");
            }
        }
        answers(root, "nat", "[]", "[]", "[]");
        assert_eq!(status(), 255);
        answers(root, "mirrored", "[]", "[]", "[]");
        let mut projected = ssot.clone();
        projected["k3s"]["cluster"]
            .as_table_mut()
            .unwrap()
            .insert("role".into(), "server".into());
        assert_eq!(allow_role_projection(root, Ok(projected)).0, 255);
        assert_eq!(status(), 1);
        put(
            root,
            PROJECTOR_DROPIN,
            &format!("{PROJECTOR_CONDITION}\n"),
            0o644,
        );
        assert_eq!(status(), 255);
        put(root, PROJECTOR_DROPIN, PROJECTOR_CONDITION, 0o644);
        assert_eq!(status(), 1);
        // Another program at the guard's path is not this process.
        fs::remove_file(under(root, GUARD)).unwrap();
        put(root, GUARD, "#!/bin/sh\n", 0o755);
        assert_eq!(status(), 255);
    }

    #[test]
    fn from_test_mios_k3s_cluster_config() {
        let ssot = || Err("not read".into());
        assert_eq!(
            respond(Path::new("/nonexistent"), ssot, &["--render-projector-dropin"]),
            Some((
                0,
                "[Service]\nExecCondition=/usr/libexec/mios/mios-k3s-agent-guard --allow-role-projection\n".into()
            ))
        );
    }
}
