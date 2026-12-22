// AI-hint: Writes the first AdGuardHome.yaml from mios.toml plus the live Tailscale IPv4 and MagicDNS suffix, and never touches an existing one.
// AI-related: usr/libexec/mios/mios-adguard-firstboot, /etc/mios/adguard/AdGuardHome.yaml, usr/lib/systemd/system/mios-adguard-firstboot.service
use crate::support::{at, quiet_pipe, run, Json, Outcome};
use std::{
    ffi::CString,
    io::{BufReader, Read, Write},
    os::unix::fs::{fchown, PermissionsExt},
    path::Path,
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-adguard-firstboot", main)];

const CONF_DIR: &str = "/etc/mios/adguard";
/// Lowest first. A person's own layer must not decide the DNS of the whole tailnet.
const LAYERS: [&str; 2] = ["/usr/share/mios/mios.toml", "/etc/mios/mios.toml"];
const SVC_USER: &str = "mios-adguard";

type Owner = Option<(u32, u32)>;

fn log(text: &str) {
    println!("[mios-adguard-firstboot] {text}");
}

fn main(_: &[String]) -> i32 {
    quiet_pipe();
    match generate(Path::new(CONF_DIR)) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("[mios-adguard-firstboot] error: {error}");
            1
        }
    }
}

fn generate(dir: &Path) -> Outcome<()> {
    let path = dir.join("AdGuardHome.yaml");
    if path.exists() {
        log(&format!(
            "{} already exists -- leaving it untouched",
            path.display()
        ));
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let owner = account(SVC_USER)?;
    let text = render(&load(&LAYERS), dir, owner, tailnet_ip, magicdns_suffix)?;
    save(
        &path,
        if owner.is_some() { 0o640 } else { 0o644 },
        owner,
        &text,
    )?;
    if owner.is_none() {
        log(&format!(
            "warn: user {SVC_USER} not found -- leaving config root-owned"
        ));
    }
    log(&format!("wrote {}", path.display()));
    Ok(())
}

/// A layer that is missing or does not parse counts as empty: DNS must still come up.
fn load(layers: &[&str]) -> Value {
    let mut merged = Value::Table(toml::Table::new());
    for path in layers {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        if let Ok(layer) = text.parse::<toml::Table>() {
            mios_resolver::merge::deep_merge(&mut merged, Value::Table(layer));
        }
    }
    mios_resolver::ports::derive_ports(&mut merged);
    merged
}

fn account(name: &str) -> Outcome<Owner> {
    let name = CString::new(name)?;
    // SAFETY: name is NUL-terminated, and the entry is read before any other passwd call; no other thread runs.
    let entry = unsafe { libc::getpwnam(name.as_ptr()).as_ref() };
    Ok(entry.map(|entry| (entry.pw_uid, entry.pw_gid)))
}

/// Mode and owner are set before the file takes its name, so a secret is never readable under it.
fn save(path: &Path, mode: u32, owner: Owner, text: &str) -> Outcome<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new("/")))?;
    file.write_all(text.as_bytes())?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(mode))?;
    if let Some((uid, gid)) = owner {
        fchown(file.as_file(), Some(uid), Some(gid))?;
    }
    file.persist(path)?;
    Ok(())
}

fn tailscale(args: &[&str]) -> String {
    ["tailscale", "/usr/bin/tailscale", "/usr/sbin/tailscale"]
        .iter()
        .find_map(|binary| {
            let argv = [&[*binary], args].concat();
            let done = run(&argv, None, Some(Duration::from_secs(10))).ok()?;
            (done.code == 0).then(|| String::from_utf8_lossy(&done.stdout).trim().to_owned())
        })
        .unwrap_or_default()
}

/// tailscaled may still be coming up at boot; empty when 15 tries bring no address.
fn tailnet_ip() -> String {
    for attempt in 0..15 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(2));
        }
        if let Some(ip) = tailscale(&["ip", "-4"]).lines().next() {
            return ip.trim().to_owned();
        }
    }
    String::new()
}

fn magicdns_suffix() -> String {
    Json::parse(&tailscale(&["status", "--json"]))
        .ok()
        .and_then(|status| Some(status.get("MagicDNSSuffix")?.as_str()?.to_owned()))
        .unwrap_or_default()
}

fn plain(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), Into::into)
}

/// `false` and 0 count as unset, so that they never become a user name or a password hash.
fn text(config: &Value, key: &str, default: &str) -> String {
    at(config, key)
        .filter(|value| !matches!(value, Value::Boolean(false) | Value::Integer(0)))
        .map_or_else(|| default.into(), plain)
}

fn number(config: &Value, key: &str, default: i64) -> Outcome<i64> {
    match at(config, key) {
        None => Ok(default),
        Some(Value::Float(value)) if value.is_finite() => Ok(*value as i64),
        Some(Value::Boolean(value)) => Ok((*value).into()),
        Some(value) => plain(value)
            .trim()
            .parse()
            .map_err(|_| format!("{key} is not a whole number").into()),
    }
}

fn list(config: &Value, key: &str) -> Vec<String> {
    at(config, key)
        .and_then(Value::as_array)
        .map(|rows| rows.iter().map(plain).collect())
        .unwrap_or_default()
}

fn yaml_list(rows: &[String]) -> String {
    if rows.is_empty() {
        return "    []".into();
    }
    let rows: Vec<_> = rows.iter().map(|row| format!("    - {row}")).collect();
    rows.join("\n")
}

/// 20 letters and digits; bytes from 248 up are dropped so that every character is equally likely.
fn password() -> std::io::Result<String> {
    const SET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    BufReader::with_capacity(64, std::fs::File::open("/dev/urandom")?)
        .bytes()
        .filter(|byte| !matches!(byte, Ok(248..)))
        .take(20)
        .map(|byte| Ok(SET[byte? as usize % SET.len()] as char))
        .collect()
}

/// The hash of a new admin password, whose plaintext goes only to a 0600 file for the operator.
fn new_admin(dir: &Path, owner: Owner, user: &str) -> Outcome<String> {
    let password = password()?;
    let hash = bcrypt::hash(&password, 10)?;
    let path = dir.join("initial-admin-password");
    let note = format!(
        "AdGuard Home initial admin login (change it in the UI)\nuser: {user}\npassword: {password}\n"
    );
    save(&path, 0o600, owner, &note)?;
    log(&format!(
        "generated admin password -> {} (0600)",
        path.display()
    ));
    Ok(hash)
}

fn users(config: &Value, dir: &Path, owner: Owner) -> String {
    let mut user = text(config, "adguard.admin_user", "");
    if user.is_empty() {
        user = "admin".into();
    }
    let pinned = text(config, "adguard.admin_password_bcrypt", "");
    let hash = match pinned.trim() {
        "" => new_admin(dir, owner, &user),
        hash => Ok(hash.to_owned()),
    };
    match hash {
        Ok(hash) => format!("users:\n  - name: {user}\n    password: {hash}"),
        Err(error) => {
            log(&format!(
                "warn: no admin password could be saved ({error}) -- UI left OPEN; set [adguard].admin_password_bcrypt"
            ));
            "users: []".into()
        }
    }
}

fn render(
    config: &Value,
    dir: &Path,
    owner: Owner,
    find_ip: fn() -> String,
    find_suffix: fn() -> String,
) -> Outcome<String> {
    for section in ["adguard", "ports"] {
        let odd = at(config, section).filter(|value| !value.is_table());
        if odd.is_some_and(|value| value.as_str() != Some("")) {
            return Err(format!("[{section}] is not a table").into());
        }
    }
    let dns_port = number(config, "ports.adguard_dns", 53)?;
    let ui_port = number(config, "ports.adguard_ui", 3053)?;
    let cache_min = number(config, "adguard.cache_min_ttl", 60)?;
    let cache_max = number(config, "adguard.cache_max_ttl", 86400)?;
    let resolver = text(config, "adguard.magicdns_resolver", "100.100.100.100");

    let ip = find_ip();
    let mut suffix = text(config, "adguard.magicdns_suffix", "");
    if suffix.is_empty() {
        suffix = find_suffix();
    }
    let suffix = suffix.trim().trim_matches('.');

    let mut hosts = vec!["127.0.0.1".to_owned()];
    if ip.is_empty() || hosts.contains(&ip) {
        log("no tailnet IP yet -- binding DNS on 127.0.0.1 only (delete the config + re-run once Tailscale is up for tailnet bind)");
    } else {
        log(&format!("binding DNS on 127.0.0.1 + tailnet {ip}"));
        hosts.push(ip);
    }
    let mut upstreams = list(config, "adguard.upstreams");
    if !suffix.is_empty() {
        upstreams.push(format!("[/{suffix}/]{resolver}"));
        log(&format!("split-DNS: *.{suffix} -> {resolver}"));
    }
    let upstreams: Vec<_> = upstreams.iter().map(|row| format!("\"{row}\"")).collect();
    let filters: Vec<_> = (1..)
        .zip(list(config, "adguard.blocklists"))
        .map(|(id, url)| {
            format!("  - enabled: true\n    url: {url}\n    name: blocklist-{id}\n    id: {id}")
        })
        .collect();
    let filters = if filters.is_empty() {
        "  []".into()
    } else {
        filters.join("\n")
    };
    let users = users(config, dir, owner);
    let hosts = yaml_list(&hosts);
    let upstreams = yaml_list(&upstreams);
    let bootstrap = yaml_list(&list(config, "adguard.bootstrap"));

    Ok(format!(
        r#"# AdGuardHome.yaml -- GENERATED by mios-adguard-firstboot from mios.toml
http:
  address: 0.0.0.0:{ui_port}
  session_ttl: 720h
{users}
auth_attempts: 5
block_auth_min: 15
http_proxy: ""
language: ""
theme: auto
dns:
  bind_hosts:
{hosts}
  port: {dns_port}
  upstream_dns:
{upstreams}
  upstream_mode: load_balance
  bootstrap_dns:
{bootstrap}
  cache_size: 4194304
  cache_ttl_min: {cache_min}
  cache_ttl_max: {cache_max}
  ratelimit: 0
  refuse_any: true
  enable_dnssec: true
  upstream_timeout: 10s
tls:
  enabled: false
querylog:
  enabled: true
  interval: 168h
  size_memory: 1000
statistics:
  enabled: true
  interval: 168h
filtering:
  filtering_enabled: true
  protection_enabled: true
  blocking_mode: default
  blocked_response_ttl: 10
  parental_enabled: false
  safe_search:
    enabled: false
filters:
{filters}
whitelist_filters: []
user_rules: []
log:
  verbose: false
schema_version: 28
"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip() -> String {
        "100.64.0.7".into()
    }

    #[test]
    fn host_layer_wins_and_live_values_are_added() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            path.display().to_string()
        };
        let vendor = file(
            "vendor.toml",
            "[adguard]\nupstreams = [\"https://a/q\"]\nblocklists = [\"https://b/l\"]\nadmin_password_bcrypt = \"$2b$10$x\"\n[ports]\nadguard_ui = 1\n[ports.categories.edge]\nbase = 8050\nmembers = [\"adguard_ui\"]\n",
        );
        let host = file(
            "host.toml",
            "[adguard]\ncache_min_ttl = 5\nadmin_password_bcrypt = \"\"\n",
        );
        let broken = file("broken.toml", "[adguard\n");
        let config = load(&[&vendor, &host, &broken, "/nonexistent"]);
        let yaml = render(&config, dir.path(), None, ip, || " .t.ts.net. ".into()).unwrap();
        // Captured from the Python program with the same layers and Tailscale answers.
        for part in [
            "  address: 0.0.0.0:8050\n  session_ttl: 720h\nusers:\n  - name: admin\n    password: $2b$10$x\nauth_attempts: 5\n",
            "dns:\n  bind_hosts:\n    - 127.0.0.1\n    - 100.64.0.7\n  port: 53\n  upstream_dns:\n    - \"https://a/q\"\n    - \"[/t.ts.net/]100.100.100.100\"\n  upstream_mode: load_balance\n  bootstrap_dns:\n    []\n  cache_size: 4194304\n  cache_ttl_min: 5\n  cache_ttl_max: 86400\n",
            "filters:\n  - enabled: true\n    url: https://b/l\n    name: blocklist-1\n    id: 1\nwhitelist_filters: []\n",
        ] {
            assert!(yaml.contains(part), "missing {part} in {yaml}");
        }
        assert!(!dir.path().join("initial-admin-password").exists());
    }

    #[test]
    fn a_generated_password_matches_its_hash_and_stays_private() {
        let dir = tempfile::tempdir().unwrap();
        let unset = "[adguard]\nadmin_password_bcrypt = false\n"
            .parse()
            .unwrap();
        let block = users(&Value::Table(unset), dir.path(), None);
        let path = dir.path().join("initial-admin-password");
        let note = std::fs::read_to_string(&path).unwrap();
        let password = note
            .trim_end()
            .rsplit_once("\nuser: admin\npassword: ")
            .unwrap()
            .1;
        assert_eq!(password.len(), 20);
        assert!(!block.contains(password));
        assert!(bcrypt::verify(password, block.rsplit_once(' ').unwrap().1).unwrap());
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        // Nowhere to save it: the UI is left without a login, as documented in the warning.
        let gone = dir.path().join("gone");
        assert_eq!(users(&load(&[]), &gone, None), "users: []");
    }

    #[test]
    fn a_bad_port_is_refused_and_an_existing_config_is_kept() {
        let config = "[ports]\nadguard_dns = \"dns\"\n".parse().unwrap();
        let config = Value::Table(config);
        let dir = tempfile::tempdir().unwrap();
        assert!(render(&config, dir.path(), None, ip, ip).is_err());
        let flat = Value::Table("adguard = 3\n".parse().unwrap());
        assert!(render(&flat, dir.path(), None, ip, ip).is_err());
        let ttl = "[adguard]\ncache_min_ttl = 60.9\n".parse().unwrap();
        let ttl = number(&Value::Table(ttl), "adguard.cache_min_ttl", 1);
        assert_eq!(ttl.unwrap(), 60);
        let path = dir.path().join("AdGuardHome.yaml");
        std::fs::write(&path, "mine").unwrap();
        generate(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    }
}
