// AI-hint: The nftables VPN kill switch: decides from the SSOT whether to arm, then renders, applies or removes the drop-by-default guard table.
// AI-related: usr/lib/systemd/system/mios-vpn-killswitch.service, usr/share/mios/mios.toml, usr/lib/mios/mios_toml.py
use crate::support::{at, run, Finished, Json};
use mios_resolver::{layers::resolve_tier_dirs, merge::deep_merge};
use std::{
    ffi::{CString, OsStr, OsString},
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("vpn_killswitch.py", main)];

const LOCAL_IPV4: &str = "10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 127.0.0.0/8, 169.254.0.0/16";
const LOCAL_IPV6: &str = "fe80::/10, ::1/128";
const KILLSWITCH: &str = "network.vpn.killswitch";
// systemd ExecCondition=: 0 runs the unit, 1-254 skips it, 255 fails it.
const ARM: i32 = 0;
const SKIP: i32 = 1;
const FAIL: i32 = 255;
/// Root never reads an unbounded file the operator writes.
const OPERATOR_MAX_BYTES: u64 = 1 << 20;

const USAGE: &str = "usage: vpn_killswitch.py [-h] [--interface INTERFACE] [--dns-server DNS_SERVER] [--dns-port DNS_PORT] [--fwmark FWMARK] [--peer PEER] [--render-only] [--flush] [--dry-run] [--condition]";
const HELP: &str = "
MiOS Declarative VPN Kill-Switch and Split-Tunnel Manager

  --interface INTERFACE    VPN interface name (default: [network.vpn].interface from the SSOT)
  --dns-server DNS_SERVER  Local DNS server address (default: 127.0.0.1)
  --dns-port DNS_PORT      Local DNS port (default: 53)
  --fwmark FWMARK          Firewall mark for split tunnel (default: 0x100)
  --peer PEER              VPN peer endpoint (IP:PORT) to whitelist for handshakes (repeatable)
  --render-only            Print rendered nftables rules without applying
  --flush                  Flush and remove the VPN killswitch ruleset
  --dry-run                Simulate execution without modifying firewall
  --condition              systemd ExecCondition=: exit 0 when [network.vpn].killswitch is true, 1 when it is
                           false or undeclared, 255 when the SSOT is unreadable or the value is not a boolean";

fn note(message: &str) {
    let _ = writeln!(std::io::stderr(), "mios-vpn-killswitch: {message}");
}

fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

// ---- the SSOT tiers, read strictly: a broken layer is an error naming the file, never its content

fn parse_layer(raw: Vec<u8>, path: &Path) -> Result<Value, String> {
    String::from_utf8(raw)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .map(Value::Table)
        .ok_or_else(|| format!("{}: does not parse as TOML", path.display()))
}

/// The visible `*.toml` names in `dir`, in basename order.
fn fragment_names(dir: &Path) -> std::io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name();
        if name.as_bytes().ends_with(b".toml") && !name.as_bytes().starts_with(b".") {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

/// Each (file, drop-in directory) tier over the one before. An absent path is skipped; the
/// resolver's own discovery also skips a dangling link or a directory, which here is an error.
fn load_strict(tiers: &[(&Path, &Path)]) -> Result<Value, String> {
    let mut merged = Value::Table(toml::Table::new());
    for (file, dir) in tiers {
        let drop_ins = fragment_names(dir).unwrap_or_default();
        let paths = std::iter::once(file.to_path_buf()).chain(drop_ins.iter().map(|n| dir.join(n)));
        for path in paths.filter(|path| path.symlink_metadata().is_ok()) {
            if !path.is_file() {
                return Err(format!("{}: not a regular file", path.display()));
            }
            let raw = std::fs::read(&path)
                .map_err(|error| format!("{}: unreadable ({error})", path.display()))?;
            deep_merge(&mut merged, parse_layer(raw, &path)?);
        }
    }
    Ok(merged)
}

/// The vendor and host tiers: what an administrator declared.
fn base_view() -> Result<Value, String> {
    let (vendor, vendor_d, host, host_d, ..) = resolve_tier_dirs(None);
    let base = load_strict(&[(&vendor, &vendor_d), (&host, &host_d)])?;
    match base.as_table().is_some_and(|table| !table.is_empty()) {
        true => Ok(base),
        false => Err("no vendor/host mios.toml layer could be read".into()),
    }
}

/// Open `name` in `dir` without following a link; None when absent.
fn open_below(dir: &File, name: &OsStr, flags: i32) -> std::io::Result<Option<File>> {
    let name = CString::new(name.as_bytes())?;
    let flags = flags | libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated string, both outliving the call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if fd >= 0 {
        // SAFETY: openat just returned this descriptor and nothing else owns it.
        return Ok(Some(unsafe { File::from_raw_fd(fd) }));
    }
    let error = std::io::Error::last_os_error();
    match error.kind() {
        std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(error),
    }
}

fn subdir(dir: &File, name: &str, path: &Path) -> Result<Option<File>, String> {
    open_below(dir, OsStr::new(name), libc::O_DIRECTORY).map_err(|error| {
        let path = path.display();
        format!("{path}: a symlink or not a directory ({error})")
    })
}

/// A regular, singly linked, size-capped file owned by the operator or root; O_NONBLOCK keeps a
/// FIFO from hanging the unit.
fn read_owned(dir: &File, name: &OsStr, path: &Path, uid: u32) -> Result<Option<Vec<u8>>, String> {
    let shown = path.display();
    let unreadable = |error| format!("{shown}: a symlink or unreadable ({error})");
    let Some(file) = open_below(dir, name, libc::O_NONBLOCK).map_err(unreadable)? else {
        return Ok(None);
    };
    let meta = file.metadata().map_err(unreadable)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(format!("{shown}: not a regular, singly linked file"));
    }
    if meta.uid() != uid && meta.uid() != 0 {
        let owner = meta.uid();
        return Err(format!(
            "{shown}: owned by uid {owner}, not by the operator"
        ));
    }
    let mut raw = Vec::new();
    file.take(OPERATOR_MAX_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(unreadable)?;
    if raw.len() as u64 > OPERATOR_MAX_BYTES {
        return Err(format!("{shown}: larger than {OPERATOR_MAX_BYTES} bytes"));
    }
    Ok(Some(raw))
}

/// The operator's tier as root reads it: no link below the home is ever followed.
fn load_operator_strict(home: &Path, uid: u32) -> Result<Value, String> {
    let mut merged = Value::Table(toml::Table::new());
    let home_dir = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(home)
        .map_err(|error| {
            let home = home.display();
            format!("{home}: the operator's home is not readable ({error})")
        })?;
    let config = home.join(".config");
    let mios = config.join("mios");
    let Some(config_dir) = subdir(&home_dir, ".config", &config)? else {
        return Ok(merged);
    };
    let Some(mios_dir) = subdir(&config_dir, "mios", &mios)? else {
        return Ok(merged);
    };
    let file = mios.join("mios.toml");
    if let Some(raw) = read_owned(&mios_dir, OsStr::new("mios.toml"), &file, uid)? {
        deep_merge(&mut merged, parse_layer(raw, &file)?);
    }
    let drop_ins = mios.join("mios.d");
    if let Some(dir) = subdir(&mios_dir, "mios.d", &drop_ins)? {
        // Listed through the held descriptor, so a swapped directory changes nothing.
        let held = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let names = fragment_names(&held)
            .map_err(|error| format!("{}: unreadable ({error})", drop_ins.display()))?;
        for name in names {
            let path = drop_ins.join(&name);
            if let Some(raw) = read_owned(&dir, &name, &path, uid)? {
                deep_merge(&mut merged, parse_layer(raw, &path)?);
            }
        }
    }
    Ok(merged)
}

/// (home, uid) of the account vendor/host [identity].username names. getent asks the host's NSS,
/// which a static binary cannot load.
fn operator_account(base: &Value) -> Result<(PathBuf, u32), String> {
    let name = at(base, "identity.username").and_then(Value::as_str);
    let name = name.unwrap_or_default().trim();
    if name.is_empty() {
        return Err("no [identity].username in the vendor/host tiers names the operator".into());
    }
    let found = run(&["getent", "passwd", "--", name], None, None)
        .map_err(|error| format!("getent: {error}"))?;
    let entry = String::from_utf8_lossy(&found.stdout);
    let fields: Vec<_> = entry
        .lines()
        .next()
        .unwrap_or_default()
        .split(':')
        .collect();
    let account = match fields[..] {
        // getent takes a number for a uid, hence the name check.
        [found, _, uid, _, _, home, ..] if found == name => uid.parse().ok().map(|uid| (home, uid)),
        _ => None,
    };
    let (home, uid) = account.ok_or_else(|| {
        format!("operator account '{name}' (vendor/host [identity].username) is absent")
    })?;
    // A home hidden by ProtectHome= must not read as "the operator saved nothing".
    if !Path::new(home).is_dir() {
        return Err(format!(
            "operator {name}'s home is not visible to this process (absent, or hidden by the unit's ProtectHome=)"
        ));
    }
    Ok((home.into(), uid))
}

/// login.defs UID_MIN, the first human uid, else the shadow-utils default.
fn uid_min() -> u32 {
    let defs = std::fs::read("/etc/login.defs").unwrap_or_default();
    String::from_utf8_lossy(&defs)
        .lines()
        .filter_map(|line| line.trim().strip_prefix("UID_MIN"))
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .find_map(|rest| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or(1000)
}

/// The operator's tier and whether this is a system caller. A person, or an explicit
/// MIOS_USER_TOML, names the file; root and service uids read the operator account's own.
fn operator_tier(base: &Value) -> Result<(Value, bool), String> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    let system = euid == 0 || euid < uid_min();
    let tier = if system && std::env::var_os("MIOS_USER_TOML").is_none() {
        let (home, uid) = operator_account(base)?;
        load_operator_strict(&home, uid)?
    } else {
        let (.., user, user_d) = resolve_tier_dirs(None);
        load_strict(&[(&user, &user_d)])?
    };
    Ok((tier, system))
}

fn set(data: &mut Value, dotted: &str, value: Value) -> Result<(), String> {
    let refuse = || format!("{dotted}: a parent is not a table in the vendor/host tiers");
    let mut table = data.as_table_mut().ok_or_else(refuse)?;
    let (parents, leaf) = dotted.rsplit_once('.').unwrap_or(("", dotted));
    for part in parents.split('.').filter(|part| !part.is_empty()) {
        table = table
            .entry(part)
            .or_insert_with(|| Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(refuse)?;
    }
    table.insert(leaf.into(), value);
    Ok(())
}

/// The keys a toggle pattern names where `base` declares the parent tables; `*` is any table.
fn expand_toggle(base: &Value, pattern: &str) -> Vec<String> {
    let (parents, leaf) = pattern.rsplit_once('.').unwrap_or(("", pattern));
    let mut found = vec![(String::new(), base)];
    for part in parents.split('.').filter(|part| !part.is_empty()) {
        let mut next = Vec::new();
        for (prefix, node) in found {
            for (key, child) in node.as_table().into_iter().flatten() {
                if child.is_table() && (part == "*" || part == key) {
                    next.push((format!("{prefix}{key}."), child));
                }
            }
        }
        found = next;
    }
    found.into_iter().map(|(prefix, _)| prefix + leaf).collect()
}

/// `base` with the operator's tier over it, and whether its kill-switch value was refused. A
/// person's tier merges in full; a system caller takes only what [security.operator_tier] allows.
fn operator_view(base: &Value, tier: Value, system: bool) -> Result<(Value, bool), String> {
    let policy = |key: &str| -> Result<Vec<&str>, String> {
        at(base, &format!("security.operator_tier.{key}"))
            .and_then(Value::as_array)
            .and_then(|rows| rows.iter().map(Value::as_str).collect())
            .ok_or_else(|| {
                format!("[security.operator_tier] {key} must be a list of dotted keys in the vendor/host tiers")
            })
    };
    let (values, toggles) = (policy("values")?, policy("toggles")?);
    let lines = match at(base, "security.operator_tier.lines") {
        Some(_) => policy("lines")?,
        None => Vec::new(),
    };
    let mut view = base.clone();
    if !system {
        deep_merge(&mut view, tier);
        return Ok((view, false));
    }
    for dotted in values.iter().chain(&lines) {
        let Some(value) = at(&tier, dotted).filter(|value| value.as_str() != Some("")) else {
            continue;
        };
        let multiline = lines.contains(dotted);
        let clean = value.as_str().is_some_and(|text| {
            !text
                .chars()
                .any(|c| c.is_ascii_control() && !(multiline && c == '\n'))
        });
        if !clean {
            return Err(format!(
                "the operator's {dotted} is refused (control characters, or not a string) -- fix it in mios.html; no surface falls back to the vendor/host default"
            ));
        }
        set(&mut view, dotted, value.clone())?;
    }
    let mut refused = false;
    for dotted in toggles
        .iter()
        .flat_map(|toggle| expand_toggle(&view, toggle))
        .collect::<Vec<_>>()
    {
        match at(&tier, &dotted) {
            Some(value) if value.is_bool() => set(&mut view, &dotted, value.clone())?,
            Some(_) => refused |= dotted == KILLSWITCH,
            None => {}
        }
    }
    Ok((view, refused))
}

// ---- the decision

fn vpn_table(data: &Value) -> Result<Option<&Value>, String> {
    for name in ["network", "network.vpn"] {
        match at(data, name) {
            None => return Ok(None),
            Some(value) if !value.is_table() => return Err(format!("[{name}] is not a table")),
            Some(_) => {}
        }
    }
    Ok(at(data, "network.vpn"))
}

fn killswitch(data: &Value, tier: &str) -> Result<Option<bool>, String> {
    match vpn_table(data)?.and_then(|vpn| vpn.get("killswitch")) {
        None => Ok(None),
        Some(Value::Boolean(value)) => Ok(Some(*value)),
        Some(other) => Err(format!(
            "{tier} [network.vpn].killswitch is a {}, not a boolean",
            other.type_str()
        )),
    }
}

/// A Linux interface name: at most IFNAMSIZ - 1 characters, none of them nftables syntax.
fn valid_interface(name: &str) -> bool {
    (1..=15).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

fn interface(base: &Value) -> Result<&str, String> {
    vpn_table(base)?
        .and_then(|vpn| vpn.get("interface")?.as_str())
        .filter(|name| valid_interface(name))
        .ok_or_else(|| {
            "[network.vpn].interface is missing or not a valid interface name".to_owned()
        })
}

/// Tighten-only: a vendor/host true is final and the operator's tier is then read for the journal
/// only, so an operator can neither turn the guard off nor fail it open with a broken file.
fn condition(
    base: Result<Value, String>,
    operator: impl Fn(&Value) -> Result<(Value, bool), String>,
) -> Result<i32, String> {
    let unresolved = |error| format!("SSOT unresolved: {error}");
    let base = base.map_err(unresolved)?;
    let host = killswitch(&base, "the vendor/host")?;
    if host == Some(true) {
        let interface = interface(&base)?;
        let theirs = operator(&base).and_then(|(view, refused)| {
            Ok(!refused && killswitch(&view, "the operator")? == Some(true))
        });
        match theirs {
            Ok(true) => {}
            Ok(false) => note("the operator tier's network.vpn.killswitch is ignored: the vendor/host true stands"),
            Err(error) => note(&format!("the operator tier is unresolved ({error}); the vendor/host true stands")),
        }
        note(&format!(
            "the vendor/host [network.vpn].killswitch is true; arming for {interface}"
        ));
        return Ok(ARM);
    }
    let (view, refused) = operator(&base).map_err(unresolved)?;
    if refused {
        return Err("the operator tier's network.vpn.killswitch is not a boolean".into());
    }
    match (host, killswitch(&view, "the operator")?) {
        (_, Some(true)) => {
            let interface = interface(&base)?;
            note(&format!(
                "the operator tier enables [network.vpn].killswitch; arming for {interface}"
            ));
            return Ok(ARM);
        }
        (None, None) => note("[network.vpn] is not declared; not arming"),
        _ => note("[network.vpn].killswitch is false; not arming"),
    }
    Ok(SKIP)
}

// ---- the ruleset

fn render(
    interface: &str,
    dns_server: &str,
    dns_port: i64,
    mark: &str,
    peers: &[String],
) -> String {
    let peers: String = peers
        .iter()
        .filter_map(|peer| peer.rsplit_once(':'))
        .map(|(ip, port)| format!("        # Allow WireGuard VPN peer handshake endpoint\n        ip daddr {ip} udp dport {port} accept\n"))
        .collect();
    format!(
        r#"# MiOS Declarative VPN Kill-Switch & Split-Tunnel Policy
# Generated dynamically by vpn_killswitch.py
table inet mios_vpn_guard {{
    # Set of local and cluster mesh IPv4 networks allowed to bypass VPN
    set local_ipv4 {{
        type ipv4_addr
        flags interval
        elements = {{ {LOCAL_IPV4} }}
    }}

    set local_ipv6 {{
        type ipv6_addr
        flags interval
        elements = {{ {LOCAL_IPV6} }}
    }}

    chain prerouting {{
        type filter hook prerouting priority mangle; policy accept;
    }}

    chain output_mangle {{
        type route hook output priority mangle; policy accept;
        # Mark local network and cluster mesh traffic for direct routing (fwmark {mark})
        ip daddr @local_ipv4 meta mark set {mark} accept
        ip6 daddr @local_ipv6 meta mark set {mark} accept
    }}

    chain output_filter {{
        type filter hook output priority filter; policy drop;

        # 1. Allow loopback traffic
        oifname "lo" accept

        # 2. Allow established and related connections
        ct state established,related accept

        # 3. Allow traffic routed through the active VPN interface
        oifname "{interface}" accept

        # 4. Allow local mesh / private LAN bypass marked with fwmark
        meta mark {mark} accept
        ip daddr @local_ipv4 accept
        ip6 daddr @local_ipv6 accept

        # 5. Allow local DNS resolution strictly to AdGuard / local resolver
        ip daddr {dns_server} udp dport {dns_port} accept
        ip daddr {dns_server} tcp dport {dns_port} accept
{peers}    }}
}}
"#
    )
}

fn nft(args: &[&str], input: Option<&str>) -> Result<Finished, String> {
    let argv = [&["nft"], args].concat();
    match run(&argv, input.map(str::as_bytes), None) {
        Ok(done) if done.code == 0 => Ok(done),
        Ok(done) => Err(format!(
            "{} exited with status {}",
            argv.join(" "),
            done.code
        )),
        Err(error) => Err(format!("nft: {error}")),
    }
}

fn report(rows: &[(&str, Json)]) {
    let rows = rows
        .iter()
        .map(|(key, value)| (key.to_string(), value.clone()));
    say(&Json::Dict(rows.collect()).pretty(2, false, true));
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn flush(dry_run: bool) {
    let (status, message) = match dry_run {
        true => ("dry_run", None),
        false => match nft(&["delete", "table", "inet", "mios_vpn_guard"], None) {
            Ok(_) => ("success", None),
            Err(message) => ("error", Some(message)),
        },
    };
    let mut rows = vec![("status", text(status)), ("action", text("flush"))];
    rows.extend(message.map(|message| ("message", text(message))));
    rows.push(("flushed", Json::Bool(status == "success")));
    report(&rows);
}

fn apply(rules: String) -> i32 {
    match nft(&["-f", "-"], Some(&rules)) {
        Ok(done) => {
            report(&[
                ("status", text("success")),
                ("table", text("inet mios_vpn_guard")),
                ("applied", Json::Bool(true)),
                ("stdout", text(String::from_utf8_lossy(&done.stdout).trim())),
            ]);
            0
        }
        Err(message) => {
            report(&[
                ("status", text("error")),
                ("message", text(message)),
                ("applied", Json::Bool(false)),
                ("rules", text(rules)),
            ]);
            1
        }
    }
}

struct Options {
    interface: Option<String>,
    dns_server: String,
    dns_port: i64,
    fwmark: String,
    peers: Vec<String>,
    flags: Vec<String>,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut options = Options {
        interface: None,
        dns_server: "127.0.0.1".into(),
        dns_port: 53,
        fwmark: "0x100".into(),
        peers: Vec::new(),
        flags: Vec::new(),
    };
    let mut unknown = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        match name {
            // Help answers at once; an unknown argument is reported only after the rest is read.
            "-h" | "--help" if inline.is_none() => {
                options.flags.push("--help".into());
                return Ok(options);
            }
            "--render-only" | "--flush" | "--dry-run" | "--condition" if inline.is_none() => {
                options.flags.push(name.into());
            }
            "--interface" | "--dns-server" | "--dns-port" | "--fwmark" | "--peer" => {
                let value = inline
                    .or_else(|| args.next().filter(|next| !next.starts_with('-')).cloned())
                    .ok_or_else(|| format!("argument {name}: expected one argument"))?;
                match name {
                    "--interface" => options.interface = Some(value),
                    "--dns-server" => options.dns_server = value,
                    "--fwmark" => options.fwmark = value,
                    "--peer" => options.peers.push(value),
                    _ => {
                        options.dns_port = value.trim().parse().map_err(|_| {
                            format!("argument --dns-port: invalid int value: '{value}'")
                        })?;
                    }
                }
            }
            _ => unknown.push(arg.as_str()),
        }
    }
    match unknown.is_empty() {
        true => Ok(options),
        false => Err(format!("unrecognized arguments: {}", unknown.join(" "))),
    }
}

fn main(args: &[String]) -> i32 {
    let options = match parse_args(args) {
        Ok(options) => options,
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "{USAGE}\nvpn_killswitch.py: error: {error}"
            );
            return 2;
        }
    };
    let on = |flag: &str| options.flags.iter().any(|given| given == flag);
    if on("--help") {
        say(&format!("{USAGE}\n{HELP}"));
        return 0;
    }
    // An empty override means "not set"; the resolver would read it as a tier with no file.
    for name in [
        "VENDOR_TOML",
        "TOML",
        "USER_TOML",
        "VENDOR_TOML_D",
        "HOST_TOML_D",
        "USER_TOML_D",
    ] {
        let name = format!("MIOS_{name}");
        if std::env::var_os(&name).is_some_and(|value| value.is_empty()) {
            std::env::remove_var(&name);
        }
    }
    if on("--condition") {
        let operator = |base: &Value| {
            let (tier, system) = operator_tier(base)?;
            operator_view(base, tier, system)
        };
        return condition(base_view(), operator).unwrap_or_else(|error| {
            note(&error);
            FAIL
        });
    }
    let dry_run = on("--dry-run") || on("--render-only");
    if on("--flush") {
        flush(dry_run);
        return 0;
    }
    let tunnel = match options.interface {
        Some(name) if valid_interface(&name) => Ok(name),
        Some(_) => Err("--interface is not a valid interface name".to_owned()),
        None => base_view().and_then(|base| interface(&base).map(str::to_owned)),
    };
    let tunnel = match tunnel {
        Ok(tunnel) => tunnel,
        Err(message) => {
            report(&[
                ("status", text("error")),
                ("message", text(message)),
                ("applied", Json::Bool(false)),
            ]);
            return 1;
        }
    };
    let rules = render(
        &tunnel,
        &options.dns_server,
        options.dns_port,
        &options.fwmark,
        &options.peers,
    );
    if on("--render-only") {
        say(&rules);
    } else if dry_run {
        report(&[
            ("status", text("dry_run")),
            ("rules", text(rules)),
            ("applied", Json::Bool(false)),
        ]);
    } else {
        return apply(rules);
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    const VENDOR: &str = r#"
[identity]
username = "op"
[security.operator_tier]
values = ["identity.default_password"]
lines = ["auth.existing_ssh_key"]
toggles = ["tailscale.services.*.enabled", "network.vpn.killswitch"]
[network]
allow_ssh = true
"#;

    #[test]
    fn the_guard_only_tightens_over_a_strictly_read_operator_tier() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path();
        let uid = fs::metadata(home).unwrap().uid();
        let load = || load_operator_strict(home, uid);
        assert_eq!(load(), Ok(Value::Table(toml::Table::new())));

        let drop_ins = home.join(".config/mios/mios.d");
        fs::create_dir_all(&drop_ins).unwrap();
        let file = home.join(".config/mios/mios.toml");
        let (vendor, hosted, none) = (home.join("v.toml"), home.join("h.toml"), home.join("none"));
        // The decision root makes over vendor, host and operator text.
        let decide = |vpn: &str, host: &str, operator: &str| {
            fs::write(&vendor, format!("{VENDOR}{vpn}")).unwrap();
            fs::write(&hosted, host).unwrap();
            fs::write(&file, operator).unwrap();
            condition(load_strict(&[(&vendor, &none), (&hosted, &none)]), |base| {
                operator_view(base, load()?, true)
            })
        };
        let vpn = "[network.vpn]\nkillswitch = false\ninterface = \"wgtest0\"\n";
        let vpn_text = "[network.vpn]\nkillswitch = \"true\"\ninterface = \"wgtest0\"\n";
        let vpn_rule = "[network.vpn]\nkillswitch = true\ninterface = \"wg0; drop\"\n";
        let on = "[network.vpn]\nkillswitch = true\n";
        let off = "[network.vpn]\nkillswitch = false\n";
        let text = "[network.vpn]\nkillswitch = \"true\"\n";
        let broken = "[network.vpn\nkillswitch = false\n";
        for (vpn, host, operator, expected) in [
            (vpn, "", "", Ok(SKIP)),
            (vpn, "", on, Ok(ARM)),
            (vpn, on, "", Ok(ARM)),
            (vpn, on, off, Ok(ARM)),
            (vpn, on, broken, Ok(ARM)),
            (vpn, on, text, Ok(ARM)),
            (vpn, off, off, Ok(SKIP)),
            (vpn, off, on, Ok(ARM)),
            ("", "", "", Ok(SKIP)),
            // The operator cannot create a table the vendor/host tiers do not declare.
            ("", "", on, Ok(SKIP)),
            (vpn_text, "", "", Err(())),
            (vpn, "", text, Err(())),
            (vpn, text, "", Err(())),
            (vpn, broken, "", Err(())),
            (vpn, "", broken, Err(())),
            (vpn, "", "[identity]\ndefault_password = 5\n", Err(())),
            (vpn_rule, "", "", Err(())),
        ] {
            let got = decide(vpn, host, operator);
            assert_eq!(got.map_err(|_| ()), expected, "{vpn}|{host}|{operator}");
        }
        // A broken layer is named without its content.
        let error = decide(vpn, "password = hunter2\n", "").unwrap_err();
        assert!(
            error.starts_with("SSOT unresolved: ")
                && error.ends_with("h.toml: does not parse as TOML")
                && !error.contains("hunter2"),
            "{error}"
        );

        // Drop-ins count in name order, also without the file itself.
        fs::remove_file(&file).unwrap();
        let first = drop_ins.join("10-a.toml");
        fs::write(&first, "a = 1").unwrap();
        fs::write(drop_ins.join("20-b.toml"), "a = 2").unwrap();
        fs::write(drop_ins.join(".30-c.toml"), "a = 3").unwrap();
        assert_eq!(load().unwrap()["a"].as_integer(), Some(2));
        let oversized = " ".repeat(OPERATOR_MAX_BYTES as usize + 1);
        for refusal in ["a symlink or unreadable", "singly linked", "larger than"] {
            match refusal {
                "singly linked" => fs::hard_link(&first, &file),
                "larger than" => fs::write(&file, &oversized),
                _ => symlink(&first, &file),
            }
            .unwrap();
            let error = load().unwrap_err();
            assert!(error.contains(refusal), "{refusal}: {error}");
            fs::remove_file(&file).unwrap();
        }
    }

    #[test]
    fn arguments_and_interface_names_shape_a_ruleset_that_drops_by_default() {
        for (name, valid) in [
            ("wg-0.a_b", true),
            ("", false),
            ("wg0; drop", false),
            ("wg0\n", false),
            ("a\"b", false),
            ("sixteen-chars-xx", false),
        ] {
            assert_eq!(valid_interface(name), valid, "{name:?}");
        }

        // Help wins over unknown arguments, but not over a bad value before it.
        for (line, expected) in [
            ("--bogus -h --dns-port x", Ok("--help")),
            (
                "--bogus --flush pos",
                Err("unrecognized arguments: --bogus pos"),
            ),
            (
                "--dns-port x --help",
                Err("argument --dns-port: invalid int value: 'x'"),
            ),
            (
                "--interface --flush",
                Err("argument --interface: expected one argument"),
            ),
        ] {
            let args: Vec<String> = line.split(' ').map(str::to_owned).collect();
            let flags = parse_args(&args).map(|options| options.flags);
            let expected = expected
                .map(|flag| vec![flag.to_owned()])
                .map_err(str::to_owned);
            assert_eq!(flags, expected, "{line}");
        }

        let peers = [
            "invalid_peer_no_port",
            "10.0.0.1:abc",
            "192.168.1.100:51820",
        ]
        .map(str::to_owned);
        let rules = render("wg0", "127.0.0.1", 53, "0x100", &peers);
        assert!(
            rules.contains("192.168.1.100 udp dport 51820 accept"),
            "a good peer among bad ones: {rules}"
        );
        assert!(
            !rules.contains("invalid_peer_no_port"),
            "a peer without a port: {rules}"
        );
        let set = rules.split_once("set local_ipv4 {").unwrap().1;
        let set = set.split_once("elements = { ").unwrap().1;
        let set = set.split_once(" }").unwrap().0;
        let local = "10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 127.0.0.0/8, 169.254.0.0/16";
        assert_eq!(set, local, "the elements of local_ipv4");

        let peers = ["198.51.100.1:51820".to_owned(), "no-port".to_owned()];
        let rules = render("wgtest0", "127.0.0.9", 5353, "0x7", &peers);
        let output = rules.split_once("chain output_filter {").unwrap().1;
        let lines: Vec<_> = output
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#') && *line != "}")
            .collect();
        assert_eq!(
            lines,
            [
                "type filter hook output priority filter; policy drop;",
                "oifname \"lo\" accept",
                "ct state established,related accept",
                "oifname \"wgtest0\" accept",
                "meta mark 0x7 accept",
                "ip daddr @local_ipv4 accept",
                "ip6 daddr @local_ipv6 accept",
                "ip daddr 127.0.0.9 udp dport 5353 accept",
                "ip daddr 127.0.0.9 tcp dport 5353 accept",
                "ip daddr 198.51.100.1 udp dport 51820 accept",
            ]
        );
    }
}
