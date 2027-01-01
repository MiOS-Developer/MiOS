// AI-hint: The data side of usr/libexec/mios/mios-rdp: checks [remote.rdp] and [remote.gnome], picks the addresses the native server may listen on and checks a running listener, writes bridge.json and native.json, and lists a Windows host's sessions.
// AI-related: usr/libexec/mios/mios-rdp, src/mios-rdp-server/crates/mios-rdp-server/src/config.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming/rdp_server.rs, usr/share/mios/mios.toml [remote.rdp] [remote.gnome] [windows.remote]
use crate::support::{float_repr, repr, run_command, Json};
use regex::Regex;
use std::{
    collections::BTreeSet,
    ffi::CString,
    fmt::{self, Display},
    fs,
    io::{Read, Write},
    net::IpAddr,
    os::unix::fs::PermissionsExt,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-rdp-data", main)];

/// What went wrong: a kind, or for `windows-sessions` the whole sentence. Never a value of the settings.
struct Fail(String);
type Res<T> = Result<T, Fail>;
fn fail<T>(why: impl Display) -> Res<T> {
    Err(Fail(why.to_string()))
}
impl From<std::io::Error> for Fail {
    fn from(why: std::io::Error) -> Fail {
        Fail(format!("{:?}", why.kind()))
    }
}

/// A value as the shell and the .rdp files have always had it: `True`, `None`, `[1, 'a']`.
struct Shown<'a>(&'a Json);
impl Display for Shown<'_> {
    fn fmt(&self, to: &mut fmt::Formatter) -> fmt::Result {
        match self.0 {
            Json::Str(text) => to.write_str(text),
            value => to.write_str(&quoted(value)),
        }
    }
}
pub(crate) fn quoted(value: &Json) -> String {
    let list = |items: Vec<String>| items.join(", ");
    match value {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::Int(number) => number.to_string(),
        Json::Float(number) => float_repr(*number),
        Json::Str(text) => text_repr(text),
        Json::List(items) => format!("[{}]", list(items.iter().map(quoted).collect())),
        Json::Dict(items) => {
            let item =
                |(key, value): &(String, Json)| format!("{}: {}", text_repr(key), quoted(value));
            format!("{{{}}}", list(items.iter().map(item).collect()))
        }
    }
}
fn text_repr(text: &str) -> String {
    repr(text).unwrap_or_else(|_| format!("{text:?}"))
}
pub(crate) fn shown(value: &Json) -> String {
    Shown(value).to_string()
}
fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}
fn is_set(value: Option<&Json>) -> bool {
    match value {
        None | Some(Json::Null) => false,
        Some(Json::Bool(on)) => *on,
        Some(Json::Int(number)) => *number != 0,
        Some(Json::Float(number)) => *number != 0.0,
        Some(Json::Str(text)) => !text.is_empty(),
        Some(Json::List(items)) => !items.is_empty(),
        Some(Json::Dict(items)) => !items.is_empty(),
    }
}
fn number(value: Option<&Json>) -> Res<f64> {
    match value {
        None => Ok(0.0),
        Some(Json::Bool(on)) => Ok(f64::from(*on)),
        Some(Json::Int(number)) => Ok(*number as f64),
        Some(Json::Float(number)) => Ok(*number),
        Some(Json::Str(text)) => text.trim().parse().or(fail("ValueError")),
        _ => fail("TypeError"),
    }
}
/// The entries of a table.
type Table = Vec<(String, Json)>;
fn put(table: &mut Table, key: &str, value: Json) {
    match table.iter_mut().find(|entry| entry.0 == key) {
        Some(entry) => entry.1 = value,
        None => table.push((key.into(), value)),
    }
}
fn get<'a>(table: &'a Table, key: &str) -> Option<&'a Json> {
    table
        .iter()
        .find(|entry| entry.0 == key)
        .map(|entry| &entry.1)
}
fn need<'a>(table: &'a Table, key: &str) -> Res<&'a Json> {
    get(table, key).ok_or_else(|| Fail("KeyError".into()))
}
fn parse(from: &str) -> Res<Json> {
    Json::parse(from).or(fail("JSONDecodeError"))
}
fn table(value: Json) -> Res<Table> {
    match value {
        Json::Dict(table) => Ok(table),
        _ => fail("TypeError"),
    }
}
/// A table, or none where there is no text or no JSON in it.
fn table_or_empty(from: &str) -> Res<Table> {
    parse(from.trim()).map_or(Ok(Table::new()), table)
}
fn input() -> Res<String> {
    let mut bytes = Vec::new();
    std::io::stdin().read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
fn env(name: &str) -> String {
    std::env::var_os(name)
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn need_env(name: &str) -> Res<String> {
    std::env::var_os(name)
        .map(|v| v.to_string_lossy().into_owned())
        .ok_or_else(|| Fail("KeyError".into()))
}
fn matches(pattern: &str, value: &str) -> bool {
    Regex::new(&format!("^(?:{pattern})$")).is_ok_and(|pattern| pattern.is_match(value))
        && !value.ends_with('\n')
}

/// `KEY\0value\0...` and a last mark, which tells the shell that all of it came.
fn fields(list: &[(String, String)], mark: &str) -> Res<String> {
    let mut out = String::new();
    for (key, value) in list {
        if value.contains('\0') {
            return fail("ValueError");
        }
        out.push_str(&format!("{key}\0{value}\0"));
    }
    Ok(format!("{out}{mark}\0"))
}

const RDP: &str = r#"{"enabled": true, "operator_uid": 1000, "allowed_users": [], "allowed_group": "",
"stale_ports": ["3389/tcp", "3390/tcp", "5900-5999/tcp"],
"allow_tailscale": true, "tailscale_interface": "tailscale0",
"tailscale_cidrs": ["100.64.0.0/10", "fd7a:115c:a1e0::/48"],
"allow_lan": false, "lan_cidrs": [], "allow_loopback": false, "allow_wsl_host": true, "security_layer": "tls",
"tls_protocols": "TLSv1.2, TLSv1.3", "cert_dir": "/var/lib/mios-rdp",
"cert_days": 397, "cert_tailnet": true, "cert_renew_days": 30, "keyboard_layout": "us", "output": "",
"target_hz": 90, "refresh_pacing": "adaptive", "min_hz": 30,
"capture_dmabuf": true, "render_cursor": "auto", "stats_seconds": 60,
"max_bpp": 32, "gfx": false, "dynamic_resize": true,
"mode": "own", "virtual_output": "HEADLESS-MIOS-RDP", "virtual_attach": "below-center",
"virtual_workspace": "remote", "virtual_initial_mode": "1280x720",
"keep_virtual_output": false, "linger_seconds": 20, "virtual_scale": "auto",
"scale_dpi_hint": true, "scale_reference_dpi": 120, "min_logical_short_px": 400,
"small_screen_px": 1300, "small_screen_scale": 2.0, "max_scale": 3.0, "size_align": 0,
"output_scale": true, "wayvnc_binary": "auto", "wayvnc_restarts": 5,
"server": "native", "native_binary": "auto"}"#;

/// `[remote.rdp]` on stdin: RDP_JSON, every setting completed, and RDP_<KEY> for each.
fn config() -> Res<String> {
    let mut own = table_or_empty(&input()?)?;
    let defaults = table(parse(RDP)?)?;
    // The refresh ceiling of the remote display; the older max_fps counts where no layer sets target_hz.
    if let (None, Some(old)) = (get(&own, "target_hz"), get(&own, "max_fps").cloned()) {
        put(&mut own, "target_hz", old);
    }
    let asked = get(&own, "target_hz").cloned().unwrap_or(Json::Int(90));
    let rate = match &asked {
        Json::Int(rate) => *rate,
        Json::Str(text) => text.trim().parse().unwrap_or(0),
        Json::Null | Json::List(_) | Json::Dict(_) => 0,
        other => number(Some(other))? as i64,
    };
    if !(1..=240).contains(&rate) {
        eprintln!(
            "invalid [remote.rdp].target_hz {}; using 90",
            quoted(&asked)
        );
    }
    put(
        &mut own,
        "target_hz",
        Json::Int(if (1..=240).contains(&rate) { rate } else { 90 }),
    );
    let server = get(&own, "server").cloned().unwrap_or(text("native"));
    if !matches!(server.as_str(), Some("xrdp" | "native")) {
        eprintln!(
            "invalid [remote.rdp].server {}; using native",
            quoted(&server)
        );
        put(&mut own, "server", text("native"));
    }
    let value =
        |(key, default): &(String, Json)| (key.clone(), get(&own, key).unwrap_or(default).clone());
    let mut whole: Table = defaults.iter().map(value).collect();
    // The native server's own tables; it has their defaults, which are the shipped settings.
    let mut list = vec![];
    for (key, value) in &whole {
        let value = match value {
            Json::Dict(_) => continue,
            Json::Bool(on) => on.to_string(),
            Json::List(items) => items.iter().map(shown).collect::<Vec<_>>().join(" "),
            value => shown(value),
        };
        list.push((format!("RDP_{}", key.to_uppercase()), value));
    }
    for name in ["native", "redirect", "naming"] {
        let sub = get(&own, name).filter(|sub| matches!(sub, Json::Dict(_)));
        put(&mut whole, name, sub.cloned().unwrap_or(Json::Dict(vec![])));
    }
    list.insert(0, ("RDP_JSON".into(), Json::Dict(whole).dumps(false, true)));
    fields(&list, "MIOS_RDP_CONFIG_COMPLETE")
}

/// Setting, default and what it may look like.
const GNOME: &[(&str, &str, &str)] = &[
    ("enabled", "true", ""),
    (
        "state_dir",
        "/var/lib/gnome-remote-desktop/mios-tls",
        "/[A-Za-z0-9._/-]+",
    ),
    ("cert_days", "397", "[0-9]{1,5}"),
    (
        "credentials_file",
        "/etc/mios/secrets.env",
        "/[A-Za-z0-9._/-]+",
    ),
    ("username_key", "MIOS_RDP_GNOME_USER", "[A-Z][A-Z0-9_]*"),
    ("password_key", "MIOS_RDP_GNOME_PASSWORD", "[A-Z][A-Z0-9_]*"),
    ("generate_credentials", "true", "true|false"),
    ("grd_user", "gnome-remote-desktop", "[a-z_][a-z0-9_-]*"),
    (
        "grd_service",
        "gnome-remote-desktop.service",
        r"[A-Za-z0-9@._-]+\.service",
    ),
    (
        "display_manager",
        "mios-gdm-remote.service",
        r"[A-Za-z0-9@._-]+\.service",
    ),
    ("console_gdm", "gdm.service", r"[A-Za-z0-9@._-]+\.service"),
    ("port_key", "rdp_gnome", "[a-z][a-z0-9_]*"),
    ("wsl_port_key", "", "([a-z][a-z0-9_]*)?"),
];

/// `[remote.gnome]` on stdin and GNOME's transport in MIOS_GNOME_TRANSPORT: GNOME_<KEY> for each setting.
fn gnome_config() -> Res<String> {
    let mut own = table_or_empty(&input()?).unwrap_or_default();
    let transport = table_or_empty(&env("MIOS_GNOME_TRANSPORT")).unwrap_or_default();
    if let Some(unit) = get(&transport, "unit") {
        put(&mut own, "grd_service", unit.clone());
    }
    let mut list = vec![];
    for (key, default, shape) in GNOME {
        let mut value = match get(&own, key) {
            None => default.to_string(),
            Some(Json::Bool(on)) => on.to_string(),
            Some(value) => shown(value),
        };
        if !shape.is_empty() && !matches(shape, &value) {
            let usual = match *default {
                "true" => "True".into(),
                "397" => "397".into(),
                text => text_repr(text),
            };
            eprintln!(
                "invalid [remote.gnome].{key} {}; using {usual}",
                text_repr(&value)
            );
            value = default.to_string();
        }
        list.push((format!("GNOME_{}", key.to_uppercase()), value));
    }
    // KEY=value lines for the GNOME shells of a WSL guest: only what a unit's EnvironmentFile takes as it stands.
    let mut lines = vec![];
    if let Some(Json::Dict(pairs)) = get(&own, "wsl_session_env") {
        for (key, value) in pairs {
            let value = shown(value);
            if matches("[A-Z_][A-Z0-9_]*", key) && matches("[A-Za-z0-9._:/-]*", &value) {
                lines.push(format!("{key}={value}"));
            } else {
                eprintln!(
                    "invalid [remote.gnome].wsl_session_env entry {}; dropped",
                    text_repr(key)
                );
            }
        }
    }
    list.push(("GNOME_WSL_SESSION_ENV".into(), lines.join("\n")));
    fields(&list, "MIOS_GNOME_CONFIG_COMPLETE")
}

/// RDP_JSON on stdin for the desktop without a screen at OWN, whose output is OUT.
fn own_desktop() -> Res<String> {
    let mut all = table(parse(&input()?)?)?;
    let (own, out) = (need_env("OWN")?, need_env("OUT")?);
    for (key, value) in [
        ("own_desktop", Json::Bool(true)),
        ("virtual_output", text(out)),
        ("virtual_attach", text("0x0")),
        ("virtual_workspace", text("")),
        ("keep_virtual_output", Json::Bool(true)),
        ("hints_dir", text(own.clone())),
    ] {
        put(&mut all, key, value);
    }
    let sub = |name: &str| match get(&all, name) {
        Some(Json::Dict(sub)) => sub.clone(),
        _ => vec![],
    };
    let (mut native, mut redirect) = (sub("native"), sub("redirect"));
    put(
        &mut native,
        "audio_server",
        text(format!("unix:{own}/pulse/native")),
    );
    put(&mut native, "camera_pipewire_runtime", text(own));
    put(&mut redirect, "touch", Json::Bool(false));
    put(&mut redirect, "pen", Json::Bool(false));
    put(&mut all, "native", Json::Dict(native));
    put(&mut all, "redirect", Json::Dict(redirect));
    Ok(Json::Dict(all).dumps(false, true) + "\n")
}

/// RDP_JSON on stdin with what both servers' settings have: the main screen, and a mode the bridge knows.
fn served() -> Res<Table> {
    let mut all = table(parse(&input()?)?)?;
    let screens = parse(&env("MONS_JSON")).ok();
    let mut first = vec![];
    if let Some(Json::Dict(screens)) = screens {
        let main = |screen: &Json| screen.get("primary") == Some(&Json::Bool(true));
        first.extend(
            screens
                .into_iter()
                .filter(|screen| main(&screen.1))
                .map(|screen| screen.0),
        );
    }
    first.sort_unstable();
    put(
        &mut all,
        "primary_output",
        text(first.first().cloned().unwrap_or_default()),
    );
    // The bridge sizes an output of its own, or shares one.
    let mirror = get(&all, "mode").and_then(Json::as_str) == Some("mirror");
    put(
        &mut all,
        "mode",
        text(if mirror { "mirror" } else { "virtual" }),
    );
    Ok(all)
}
/// Writes `dir/name` in one step.
fn write(dir: &str, name: &str, all: Table, private: bool) -> Res<String> {
    let (file, new) = (format!("{dir}/{name}"), format!("{dir}/{name}.tmp"));
    let mut to = fs::File::create(&new)?;
    to.write_all(Json::Dict(all).pretty(1, false, true).as_bytes())?;
    to.sync_all()?;
    if private {
        fs::set_permissions(&new, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&new, file)?;
    Ok(String::new())
}

/// bridge.json for mios-rdp-rfb-bridge, with wayvnc's command.
fn bridge_config() -> Res<String> {
    let mut all = served()?;
    let dir = need_env("VNC_DIR")?;
    let asked = get(&all, "wayvnc_binary")
        .filter(|asked| is_set(Some(asked)))
        .map_or("auto".into(), shown);
    // MiOS's own build where it is installed, else the distribution's. Before 0.10 wayvnc ends on a scaled
    // output; the bridge then keeps scale 1.
    let built = "/usr/libexec/mios/wayvnc/wayvnc";
    let wayvnc = match asked.as_str() {
        // SAFETY: the path is a C string.
        "auto"
            if unsafe { libc::access(c"/usr/libexec/mios/wayvnc/wayvnc".as_ptr(), libc::X_OK) }
                == 0 =>
        {
            built.into()
        }
        "auto" => "/usr/bin/wayvnc".into(),
        _ => asked,
    };
    // -f: the capture rate is the remote display's. -g: frames stay in graphics memory, where a copy through
    // the processor holds up the compositor for every frame.
    let (rate, keys) = (
        shown(need(&all, "target_hz")?),
        shown(need(&all, "keyboard_layout")?),
    );
    let (config, control) = (need_env("WAYVNC_CFG")?, format!("{dir}/control.sock"));
    let mut call = vec![
        wayvnc,
        "-C".into(),
        config,
        "-u".into(),
        "-S".into(),
        control,
        "-f".into(),
        rate,
        "-k".into(),
        keys,
        "-L".into(),
        "info".into(),
    ];
    if get(&all, "capture_dmabuf").is_none_or(|on| *on == Json::Bool(true)) {
        call.push("-g".into());
    }
    if get(&all, "output_scale").is_some_and(|on| !is_set(Some(on))) {
        call.push("--render-cursor".into());
    }
    for (key, name) in [
        ("runtime_dir", "RT"),
        ("vnc_sock", "VNC_SOCK"),
        ("listen", "FRONT_SOCK"),
    ] {
        put(&mut all, key, text(need_env(name)?));
    }
    put(
        &mut all,
        "wayvnc_argv",
        Json::List(call.into_iter().map(text).collect()),
    );
    write(&dir, "bridge.json", all, false)
}

/// native.json for mios-rdp-server. Without a checked address to listen on there is none.
fn native_config() -> Res<String> {
    let mut all = served()?;
    let (dir, port) = (need_env("VNC_DIR")?, need_env("PORT")?);
    let devices = parse(&env("DF_JSON"))
        .ok()
        .filter(|devices| matches!(devices, Json::Dict(_)));
    put(
        &mut all,
        "device_forwarding",
        devices.unwrap_or(Json::Dict(vec![])),
    );
    let (here, lan) = (
        is_set(get(&all, "allow_loopback")),
        is_set(get(&all, "allow_lan")),
    );
    let bound = table(parse(&need_env("BIND_JSON")?)?)?;
    let (mut device, mut addresses) = (text(""), Json::List(vec![]));
    if !here && !lan {
        device = need(&bound, "device")?.clone();
        addresses = get(&bound, "addresses").cloned().unwrap_or(Json::Null);
        if !is_set(Some(&device)) || !is_set(Some(&addresses)) {
            return fail("no verified RDP bind identity");
        }
    }
    let authority = Json::Bool(is_set(Some(&device)));
    let service = ["/usr/libexec/mios/mios-rdp-rfb-bridge", "--display-service"].map(text);
    for (key, value) in [
        (
            "listen",
            text(format!(
                "{}:{port}",
                if here { "127.0.0.1" } else { "[::]" }
            )),
        ),
        ("bind_device", device),
        ("bind_addresses", addresses),
        ("bind_authority", authority),
        ("runtime_dir", text(need_env("RT")?)),
        ("stats_path", text(format!("{dir}/stats.json"))),
        ("tls_source", text("priv")),
        ("auth", text("priv")),
        ("priv_socket", text("/run/mios-rdp-priv.sock")),
        ("display_service", Json::List(service.into())),
        ("display_config", text(format!("{dir}/native.json"))),
        ("server_binary", text(need_env("BIN")?)),
    ] {
        put(&mut all, key, value);
    }
    write(&dir, "native.json", all, true)
}

/// A range of addresses, as its first one and the length of its prefix.
struct Net(IpAddr, u32);
fn bits(address: IpAddr) -> u128 {
    match address {
        IpAddr::V4(four) => u128::from(u32::from(four)),
        IpAddr::V6(six) => u128::from(six),
    }
}
impl Net {
    fn new(from: &str) -> Res<Net> {
        let (address, prefix) = from
            .split_once('/')
            .map_or((from, None), |(a, p)| (a, Some(p)));
        let first = ip(address)?;
        let whole = if first.is_ipv4() { 32 } else { 128 };
        let prefix = prefix.map_or(Ok(whole), |p| p.parse().or(fail("ValueError")))?;
        let net = Net(first, prefix);
        // An address inside a range is no range.
        if prefix > whole || bits(first) != net.start(bits(first)) {
            return fail("ValueError");
        }
        Ok(net)
    }
    fn start(&self, address: u128) -> u128 {
        let rest = if self.0.is_ipv4() { 32 } else { 128 } - self.1;
        address.checked_shr(rest).map_or(0, |kept| kept << rest)
    }
    fn holds(&self, address: IpAddr) -> bool {
        self.0.is_ipv4() == address.is_ipv4() && self.start(bits(address)) == bits(self.0)
    }
}
fn ip(from: &str) -> Res<IpAddr> {
    from.parse().or(fail("ValueError"))
}
fn nets(own: &Table, key: &str) -> Res<Vec<Net>> {
    let Json::List(items) = need(own, key)? else {
        return fail("TypeError");
    };
    items
        .iter()
        .map(|item| Net::new(item.as_str().unwrap_or_default()))
        .collect()
}

/// An address of this machine: its interface and itself.
type Local = (String, IpAddr);
/// The addresses that programs elsewhere can reach, from `ip -j address show`.
fn locals(rows: &Json) -> Res<Vec<Local>> {
    let Json::List(rows) = rows else {
        return fail("TypeError");
    };
    let mut found = vec![];
    for row in rows {
        let name = row
            .get("ifname")
            .ok_or_else(|| Fail("KeyError".into()))?
            .as_str()
            .unwrap_or_default();
        if !matches("[A-Za-z0-9_.:-]+", name) {
            return fail("ValueError");
        }
        let Some(Json::List(addresses)) = row.get("addr_info") else {
            continue;
        };
        for address in addresses {
            let tentative = matches!(address.get("flags"), Some(Json::List(flags)) if flags.contains(&text("tentative")));
            if address.get("scope").and_then(Json::as_str) != Some("global") || tentative {
                continue;
            }
            let Some(address) = address.get("local") else {
                return fail("KeyError");
            };
            let address = ip(address.as_str().unwrap_or_default())?;
            if !address.is_unspecified() && !address.is_multicast() && !address.is_loopback() {
                found.push((name.to_string(), address));
            }
        }
    }
    Ok(found)
}
/// The one interface and the addresses the server may listen on. `host` are the addresses the Windows host has in
/// the tailnet, `route` is the way to it.
fn resolve(
    own: &Table,
    local: &[Local],
    mode: &str,
    host: &[IpAddr],
    route: Option<&Json>,
) -> Res<(Option<String>, Vec<IpAddr>)> {
    let (tail, lan) = (nets(own, "tailscale_cidrs")?, nets(own, "lan_cidrs")?);
    let within = |nets: &[Net], address: IpAddr| nets.iter().any(|net| net.holds(address));
    let mut picked: Vec<Local> = vec![];
    let mut device = None;
    if is_set(Some(need(own, "allow_tailscale")?)) && mode != "nat" {
        let mut in_tailnet = local
            .iter()
            .filter(|own| within(&tail, own.1))
            .cloned()
            .collect::<Vec<_>>();
        if mode == "mirrored" {
            in_tailnet.retain(|own| host.contains(&own.1));
        } else {
            let name = need(own, "tailscale_interface")?;
            in_tailnet.retain(|own| name.as_str() == Some(&own.0));
        }
        // No such address yet, or two interfaces with the host's own: nothing may be guessed.
        if in_tailnet.is_empty() || in_tailnet.iter().any(|own| own.0 != in_tailnet[0].0) {
            return fail("ValueError");
        }
        device = Some(in_tailnet[0].0.clone());
        picked = in_tailnet;
    }
    if mode == "nat" && is_set(Some(need(own, "allow_wsl_host")?)) {
        let Some(route) = route.filter(|route| is_set(Some(route))) else {
            return fail("ValueError");
        };
        let part = |key: &str| {
            route
                .get(key)
                .and_then(Json::as_str)
                .ok_or_else(|| Fail("KeyError".into()))
        };
        let own = (part("dev")?.to_string(), ip(part("prefsrc")?)?);
        if !local.contains(&own) || !own.1.is_ipv4() {
            return fail("ValueError");
        }
        device = Some(own.0.clone());
        picked.push(own);
    }
    if is_set(Some(need(own, "allow_lan")?)) {
        picked.extend(local.iter().filter(|own| within(&lan, own.1)).cloned());
        // More than one interface: the person opened the LAN.
        device = None;
    }
    let addresses: BTreeSet<_> = picked
        .iter()
        .map(|own| (own.1.is_ipv6(), bits(own.1), own.1))
        .collect();
    if addresses.is_empty() {
        return fail("ValueError");
    }
    Ok((
        device,
        addresses.into_iter().map(|address| address.2).collect(),
    ))
}
/// A command's output; `None` when it ran and failed.
fn told(program: &str, args: &[&str]) -> Res<Option<String>> {
    let mut command = Command::new(program);
    command.args(args);
    let done = run_command(command, None, Some(Duration::from_secs(5)))?;
    std::io::stderr().write_all(&done.stderr)?;
    if done.timed_out {
        return fail("TimeoutExpired");
    }
    Ok((done.code == 0).then(|| String::from_utf8_lossy(&done.stdout).trim().to_string()))
}
fn must(program: &str, args: &[&str]) -> Res<Json> {
    parse(&told(program, args)?.ok_or_else(|| Fail("CalledProcessError".into()))?)
}
/// `bind MODE WINDOWS_CLI GATEWAY`, RDP_JSON on stdin.
fn bind(args: &[String]) -> Res<String> {
    let own = table(parse(&input()?)?)?;
    let [mode, windows, gateway] = args else {
        return fail("ValueError");
    };
    let local = locals(&must("ip", &["-j", "address", "show"])?)?;
    let (mut host, mut route) = (vec![], None);
    if mode == "mirrored" {
        // The host must have an address. One kind that fails to answer adds none.
        for kind in ["-4", "-6"] {
            for line in told(windows, &["ip", kind])?.unwrap_or_default().lines() {
                host.push(ip(line)?);
            }
        }
    }
    if mode == "nat" {
        let Json::List(mut routes) = must("ip", &["-j", "route", "get", gateway])? else {
            return fail("TypeError");
        };
        if routes.len() != 1 {
            return fail("ValueError");
        }
        route = routes.pop();
    }
    let (device, addresses) = resolve(&own, &local, mode, &host, route.as_ref())?;
    let all = vec![
        ("device".to_string(), device.map_or(Json::Null, text)),
        (
            "addresses".into(),
            Json::List(
                addresses
                    .iter()
                    .map(|address| text(address.to_string()))
                    .collect(),
            ),
        ),
    ];
    Ok(Json::Dict(all).dumps(false, true) + "\n")
}

/// `listener NOTE MODE PORT PID`: what the server that wrote NOTE is taken for, by its socket in SOCKETS and the
/// addresses it should have now in FRESH. What was asked for is no proof of it.
fn listener(args: &[String]) -> Res<String> {
    let [file, wanted, port, pid] = args else {
        return fail("ValueError");
    };
    let note = table(parse(&fs::read_to_string(file)?)?)?;
    let fresh = Some(env("FRESH"))
        .filter(|fresh| !fresh.is_empty())
        .map(|fresh| table(parse(&fresh)?))
        .transpose()?;
    let port = port.parse::<u16>().ok().filter(|port| *port != 0);
    let (Some(port), "restricted" | "loopback" | "lan") = (port, wanted.as_str()) else {
        return fail("ValueError");
    };
    let sockets = need_env("SOCKETS")?;
    let bad = || fail::<String>("ValueError");
    let Json::Int(own) = *need(&note, "pid")? else {
        return bad();
    };
    if own <= 0 || (!pid.is_empty() && pid.parse() != Ok(own)) {
        return bad();
    }
    if *need(&note, "state")? != text("listening") || *need(&note, "mode")? != text(wanted.as_str())
    {
        return bad();
    }
    let (process, mut ends) = (format!("pid={own},"), vec![]);
    for line in sockets
        .lines()
        .filter(|line| line.contains("mios-rdp-server") && line.contains(&process))
    {
        let line: Vec<&str> = line.split_whitespace().collect();
        if line.len() < 5 {
            return bad();
        }
        ends.push(line[3]);
    }
    if ends.is_empty() {
        return bad();
    }
    let all_at = |places: &[String]| {
        ends.iter()
            .all(|end| places.iter().any(|place| place == end))
    };
    let listens = |at: String| need(&note, "listen").map(|own| *own == text(at));
    if wanted == "restricted" {
        let device = need(&note, "device")?.as_str().unwrap_or_default();
        let (false, Json::Bool(true), Some(fresh)) =
            (device.is_empty(), need(&note, "authority")?, fresh)
        else {
            return bad();
        };
        let set = |from: &Table| match need(from, "addresses")? {
            Json::List(items) => Ok(items.iter().map(shown).collect::<BTreeSet<_>>()),
            _ => fail("TypeError"),
        };
        let (had, now) = (set(&note)?, set(&fresh)?);
        if *need(&fresh, "device")? != text(device) || had.is_empty() || had != now {
            return bad();
        }
        let name = CString::new(device).or(fail("ValueError"))?;
        // SAFETY: the name is a C string.
        let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
        if index == 0 {
            return fail("OSError");
        }
        if *need(&note, "ifindex")? != Json::Int(index.into()) || !listens(format!("[::]:{port}"))?
        {
            return bad();
        }
        if !all_at(&[
            format!("*%{device}:{port}"),
            format!("[::]%{device}:{port}"),
        ]) {
            return bad();
        }
        return Ok("native-authoritative\n".into());
    }
    let no_device =
        matches!(need(&note, "device")?, Json::Null) || *need(&note, "device")? == text("");
    let open =
        *need(&note, "authority")? == Json::Bool(false) && !is_set(Some(need(&note, "addresses")?));
    if !no_device || !open || *need(&note, "ifindex")? != Json::Null {
        return bad();
    }
    let (at, places, name) = match wanted.as_str() {
        "loopback" => (
            format!("127.0.0.1:{port}"),
            [format!("127.0.0.1:{port}")].to_vec(),
            "native-loopback (explicit)",
        ),
        _ => (
            format!("[::]:{port}"),
            vec![format!("*:{port}"), format!("[::]:{port}")],
            "native-LAN (explicit wildcard, source CIDR policy)",
        ),
    };
    if !listens(at)? || !all_at(&places) {
        return bad();
    }
    Ok(format!("{name}\n"))
}

/// `windows-setting accounts|console_probe`: one of [windows.remote], which is on stdin.
fn windows_setting(args: &[String]) -> Res<String> {
    let input = input()?;
    let remote = table(parse(if input.is_empty() { "{}" } else { &input })?)?;
    if args.first().map(String::as_str) == Some("console_probe") {
        return Ok(format!(
            "{}\n",
            get(&remote, "console_probe").map(shown).unwrap_or_default()
        ));
    }
    let usual = Json::List(["username", "admin_username"].map(text).into());
    let Json::List(accounts) = get(&remote, "accounts").unwrap_or(&usual) else {
        return fail("TypeError");
    };
    let name = |key: &&str| {
        key.contains(|c| c != '_') && key.chars().all(|c| c == '_' || c.is_alphanumeric())
    };
    let names: Vec<&str> = accounts
        .iter()
        .filter_map(Json::as_str)
        .filter(name)
        .collect();
    Ok(names.join(" ") + "\n")
}
/// A part of an rdp:// address.
fn escaped(value: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-~:".contains(&byte);
    value
        .bytes()
        .map(|byte| {
            if plain(byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}
const NO_RAIL: &str = "capability_unsupported: RAIL provider/Portal consumer is not active (no whole-desktop fallback)";
/// The ways into a Windows host's desktop, or the .rdp file of one: Windows runs one interactive session, so each
/// says whom it would disconnect.
fn windows_sessions() -> Res<String> {
    let remote = match env("REMOTE") {
        none if none.is_empty() => vec![],
        remote => parse(&remote).map_or(Ok(vec![]), table)?,
    };
    let say = |why: String| fail::<String>(format!("windows-sessions: {why}"));
    let setting = |key: &str, usual: &str| get(&remote, key).map_or(usual.to_string(), shown);
    let form = setting("account_form", ".\\{user}");
    if !form.contains("{user}") || form.contains('@') {
        return say(
            "[windows.remote].account_form must name the local {user} (never a Microsoft account)"
                .into(),
        );
    }
    let warning = setting(
        "other_user_warning",
        "this disconnects the active console session of {console_user}",
    );
    let host = env("HOST");
    if !matches("[A-Za-z0-9.-]{1,253}", &host) {
        return say("no valid Windows host name (--host or [identity].hostname)".into());
    }
    let (rdp, stream) = (env("WIN_RDP_PORT"), env("SUN_PORT"));
    if ![&rdp, &stream].iter().all(|port| matches("[0-9]+", port)) {
        return say("[ports].windows_rdp and [ports].sunshine must be numbers".into());
    }
    let name = |name: &str| matches("[A-Za-z0-9._-]{1,20}", name);
    let mut accounts: Vec<String> = vec![];
    for account in env("ACCOUNTS").split('\n').filter(|account| name(account)) {
        if !accounts.iter().any(|own| own.eq_ignore_ascii_case(account)) {
            accounts.push(account.into());
        }
    }
    // The session's name "console" is the same in every language; the user is the first column, and ">" marks the caller.
    let row = Regex::new(r"^[ >]?(\S+)\s+console\s+\d+\s").or(fail("regex"))?;
    let listing = env("QUSER");
    let users = listing
        .lines()
        .filter_map(|line| Some(row.captures(line)?[1].to_string()));
    let console = users.into_iter().find(|user| name(user));
    let asked = env("PROBED") == "1";
    let short = host.split('.').next().unwrap_or_default().to_uppercase();
    let account = |user: &str| form.replace("{user}", user).replace("{host}", &short);
    let uri = |user: &str| {
        let (at, who) = (
            escaped(&format!("s:{host}:{rdp}")),
            escaped(&format!("s:{}", account(user))),
        );
        text(format!("rdp://full%20address={at}&username={who}"))
    };
    let option = |parts: Vec<(&str, Json)>| {
        parts
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect::<Table>()
    };
    let no = || Json::Bool(false);
    let mut options = vec![option(vec![
        ("id", text("stream")),
        ("label", text("Stream the live desktop (Moonlight)")),
        ("transport", text("moonlight")),
        ("address", text(format!("{host}:{stream}"))),
        ("default", Json::Bool(true)),
        ("disconnects", Json::Null),
    ])];
    if let Some(user) = &console {
        options.push(option(vec![
            ("id", text("rdp-console")),
            (
                "label",
                text(format!("RDP as {user} (reconnects the console session)")),
            ),
            ("transport", text("rdp")),
            ("user", text(account(user))),
            ("uri", uri(user)),
            ("reconnects", Json::Bool(true)),
            ("default", no()),
            ("disconnects", Json::Null),
        ]));
    }
    for user in accounts.iter().filter(|user| {
        !console
            .as_ref()
            .is_some_and(|own| own.eq_ignore_ascii_case(user))
    }) {
        let mut one = option(vec![
            ("id", text(format!("rdp-{}", user.to_lowercase()))),
            ("label", text(format!("RDP as {user}"))),
            ("transport", text("rdp")),
            ("user", text(account(user))),
            ("uri", uri(user)),
            ("default", no()),
            ("explicit", Json::Bool(true)),
            ("disconnects", console.clone().map_or(Json::Null, text)),
        ]);
        let who = console
            .as_deref()
            .or((!asked).then_some("the signed-in user (the console could not be queried)"));
        if let Some(who) = who {
            one.push((
                "warning".into(),
                text(warning.replace("{console_user}", who)),
            ));
        }
        options.push(one);
    }
    let mut apps: Vec<(String, Table)> = vec![];
    if let Some(Json::List(listed)) = get(&remote, "remote_apps") {
        for app in listed {
            let part = |key: &str| {
                let part = app.get(key).and_then(Json::as_str)?;
                let plain = !part.trim().is_empty()
                    && !part.contains(|c: char| u32::from(c) < 32 || c == '\x7f');
                plain.then(|| text(part.trim()))
            };
            let id = app.get("id").map(shown).unwrap_or_default();
            if let (true, Some(program), Some(name)) = (
                matches("[A-Za-z0-9._-]{1,64}", &id),
                part("program"),
                part("name"),
            ) {
                let app = option(vec![
                    ("id", text(id.as_str())),
                    ("program", program),
                    ("name", name),
                ]);
                match apps.iter_mut().find(|known| known.0 == id) {
                    Some(known) => known.1 = app,
                    None => apps.push((id, app)),
                }
            }
        }
    }
    // Only a real `true` counts.
    let ready = ["rail_provider_ready", "rail_portal_consumer_ready"]
        .map(|key| get(&remote, key) == Some(&Json::Bool(true)));
    let active = ready == [true, true];
    let (window, chosen, wanted) = (env("RAIL_WINDOW"), env("RDP_ID"), env("RAIL_APP"));
    if !window.is_empty() {
        return say("capability_unsupported: provider cannot attach an existing Windows window via RAIL (no whole-desktop fallback)".into());
    }
    let app = apps.iter().find(|app| app.0 == wanted).map(|app| &app.1);
    if !chosen.is_empty() {
        let of = |option: &&Table| {
            get(option, "id") == Some(&text(chosen.as_str()))
                && get(option, "transport") == Some(&text("rdp"))
        };
        let Some(option) = options.iter().find(of) else {
            return say(format!("no RDP option {}", text_repr(&chosen)));
        };
        let mut lines = vec![
            format!("full address:s:{host}:{rdp}"),
            format!("username:s:{}", shown(need(option, "user")?)),
            "authentication level:i:2".into(),
            "prompt for credentials:i:1".into(),
            "enablecredsspsupport:i:1".into(),
            "negotiate security layer:i:1".into(),
            "dynamic resolution:i:1".into(),
        ];
        if !wanted.is_empty() {
            if !active {
                return say(NO_RAIL.into());
            }
            let Some(app) = app else {
                return say(format!(
                    "capability_unsupported: RemoteApp {} is not advertised in [windows.remote].remote_apps (no whole-desktop fallback)",
                    text_repr(&wanted)
                ));
            };
            lines.extend([
                "remoteapplicationmode:i:1".into(),
                format!(
                    "remoteapplicationprogram:s:{}",
                    shown(need(app, "program")?)
                ),
                format!("remoteapplicationname:s:{}", shown(need(app, "name")?)),
                "disable wallpaper:i:1".into(),
                "disableremoteappcapscheck:i:0".into(),
            ]);
        }
        return Ok(lines.join("\n") + "\n");
    }
    if !wanted.is_empty() {
        if !active {
            return say(NO_RAIL.into());
        }
        if app.is_none() {
            return say(format!(
                "capability_unsupported: RemoteApp {} is not advertised in [windows.remote].remote_apps",
                text_repr(&wanted)
            ));
        }
    }
    let supported = active && !apps.is_empty();
    let reason = if supported {
        ""
    } else {
        "capability_unsupported: RAIL provider or Portal/Dock consumer not active"
    };
    let rail = option(vec![
        ("supported", Json::Bool(supported)),
        ("provider_ready", Json::Bool(ready[0])),
        ("portal_consumer_ready", Json::Bool(ready[1])),
        ("attach_existing_window", no()),
        (
            "advertised_apps",
            Json::List(apps.into_iter().map(|app| Json::Dict(app.1)).collect()),
        ),
        ("reason", text(reason)),
    ]);
    let all = option(vec![
        ("host", text(host.as_str())),
        ("console_user", console.map_or(Json::Null, text)),
        ("probed", Json::Bool(asked)),
        ("rail", Json::Dict(rail)),
        (
            "options",
            Json::List(options.into_iter().map(Json::Dict).collect()),
        ),
    ]);
    Ok(Json::Dict(all).pretty(1, false, true) + "\n")
}

/// Whether a client uses the native server now, by its stats.json.
fn attached(args: &[String]) -> Res<String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let stats = args
        .first()
        .and_then(|file| fs::read_to_string(file).ok())
        .unwrap_or_default();
    let stats = table_or_empty(&stats)?;
    let fresh = now - number(get(&stats, "time"))? < 10.0;
    let sends = get(&stats, "fps").filter(|rate| is_set(Some(rate)));
    let used = fresh && (is_set(get(&stats, "attached")) || number(sends)? > 0.0);
    Ok(if used { "yes\n" } else { "no\n" }.into())
}
/// The lines of `mios-rdp status` from stats.json.
fn stats(args: &[String]) -> Res<String> {
    let file = args.first().and_then(|file| fs::read_to_string(file).ok());
    let Some(Ok(stats)) = file.map(|file| parse(&file)) else {
        return Ok(String::new());
    };
    let stats = table(stats)?;
    let keys = [
        "server",
        "attached",
        "output",
        "fps",
        "output_hz",
        "codec",
        "bitrate_kbps",
        "frames_in_flight",
    ];
    let known: Vec<_> = keys
        .iter()
        .filter_map(|key| Some(format!("{key}={}", Shown(get(&stats, key)?))))
        .collect();
    let agreed = get(&stats, "negotiated").filter(|agreed| is_set(Some(agreed)));
    let agreed = agreed
        .map(|agreed| format!("negotiated: {}\n", agreed.dumps(false, true)))
        .unwrap_or_default();
    Ok(format!("stats: {}\n{agreed}", known.join(", ")))
}

fn main(args: &[String]) -> i32 {
    let (what, args) = args
        .split_first()
        .map_or(("", args), |(what, args)| (what.as_str(), args));
    let done = match what {
        "config" => config(),
        "gnome-config" => gnome_config(),
        "own-desktop" => own_desktop(),
        "bridge-config" => bridge_config(),
        "native-config" => native_config(),
        "bind" => bind(args),
        "listener" => listener(args),
        "windows-setting" => windows_setting(args),
        "windows-sessions" => windows_sessions(),
        "attached" => attached(args),
        "stats" => stats(args),
        _ => {
            eprintln!(
                "usage: mios-rdp-data config|gnome-config|own-desktop|bridge-config|native-config|bind|listener|windows-setting|windows-sessions|attached|stats [ARG...] (used by mios-rdp)"
            );
            return 2;
        }
    };
    let told = done.and_then(|out| Ok(std::io::stdout().write_all(out.as_bytes())?));
    let Err(Fail(why)) = told else { return 0 };
    match what {
        "bind" | "listener" => eprintln!("RDP local bind unavailable: {why}"),
        "windows-sessions" => eprintln!("{why}"),
        _ => eprintln!("mios-rdp-data {what}: {why}"),
    }
    1
}
