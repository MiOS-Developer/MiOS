// AI-hint: Checks who the Xbox image signs in and what it runs: the desktop and admin accounts, the persistent AutoLogon, the SSH inputs, and its services and tasks.
// AI-related: usr/libexec/mios/win/xbox/render_spec.py, usr/lib/mios/mios_credentials.py, tools/native/mios-install/src/xbox/base.rs
use super::{
    base::{full, SpecError, ONE_OFF_REF, RID500_NAMES},
    value::{repr, Dict, Value},
};
use regex::Regex;
use std::{
    ffi::{CStr, CString, OsString},
    fs::File,
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

const PERSISTENT_LOGON_COUNT: i64 = 9_999_999;
/// The OpenSSH server is baked into the image, never fetched online.
const SSH_INSTALL_MODES: &[&str] = &["fod-offline"];
const SSH_KEY: &str = r"^(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)|sk-ssh-ed25519@openssh\.com) [A-Za-z0-9+/=]+( .*)?$";
/// WinRM's firewall exception is refused while a profile is Public.
const NETWORK_CATEGORIES: &[&str] = &["Private"];
const SERVICE_HOSTS: &[&str] = &["self", "MiosServiceTool"];
const TASK_RUN_AS: &[&str] = &["system", "desktop"];
const TASK_TRIGGERS: &[&str] = &["startup", "logon"];
/// "per-request": a one-shot CLI another program runs for each request.
const COMPONENT_INVOCATIONS: &[&str] = &["per-request"];
/// The most characters read of one operator key file.
const KEY_FILE_CHARS: usize = 65536;

fn refuse<T>(key: impl Into<String>, why: impl Into<String>) -> Result<T, SpecError> {
    Err(SpecError::new(key, why))
}

fn must_be_one_of<T>(path: &str, allowed: &[&str], note: &str) -> Result<T, SpecError> {
    let comma = if allowed.len() == 1 { "," } else { "" };
    let names: Vec<_> = allowed.iter().map(|name| repr(name)).collect();
    let why = format!("must be one of ({}{comma}){note}", names.join(", "));
    refuse(full(path), why)
}

fn among(value: &Value, allowed: &[&str]) -> bool {
    value.as_str().is_some_and(|text| allowed.contains(&text))
}

/// Python's str.strip(), which also takes the ASCII separators.
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

struct AutoLogon {
    enable: bool,
    user: String,
    password: String,
    count: i64,
    persistent: bool,
}

/// The AutoLogon that `mios_credentials.resolve` gives, after every check it makes. An error never holds a password.
fn resolve_autologon(data: &Value) -> Result<AutoLogon, String> {
    fn missing<T>(key: &str, why: &str) -> Result<T, String> {
        Err(format!(
            "MiOS SSOT: required credential key '{key}' is missing or empty{why}. Set it in \
             mios.toml (vendor usr/share/mios/mios.toml, host /etc/mios/mios.toml or \
             /etc/mios/mios.d/*.toml, user ~/.config/mios/mios.toml); there is no built-in default."
        ))
    }
    let text = |value: &Value| match value {
        Value::Null => String::new(),
        Value::Bool(value) => value.to_string(),
        other => other.to_string(),
    };
    let name = |value: &Value| strip(&text(value)).to_owned();
    // On unless the SSOT says otherwise.
    let enabled = |value: &Value| {
        let text = text(value);
        text.is_empty()
            || ["true", "1", "yes", "on"].contains(&strip(&text).to_lowercase().as_str())
    };
    let (ident, unattend) = (&data["identity"], &data["autounattend"]);
    let service = &unattend["service"];

    let username = name(&ident["username"]);
    if username.is_empty() {
        return missing("identity.username", "");
    }
    let default_password = text(&ident["default_password"]);
    if default_password.is_empty() {
        return missing("identity.default_password", "");
    }
    let password_of = |value: &Value| Some(text(value)).filter(|text| !text.is_empty());
    let mut accounts = Vec::new();
    let listed = unattend["accounts"].rows().iter();
    for (i, account) in listed.filter(|row| row.as_dict().is_some()).enumerate() {
        let name = name(&account["name"]);
        if name.is_empty() {
            return missing(&format!("autounattend.accounts[{i}].name"), "");
        }
        accounts.push((name, password_of(&account["password"])));
    }
    if accounts.is_empty() {
        accounts.push((username.clone(), None));
    }

    let mut service_user = String::new();
    if enabled(&service["enable"]) {
        service_user = name(&service["svc_user"]);
        if service_user.is_empty() {
            let why = " ([autounattend.service].enable = true)";
            return missing("autounattend.service.svc_user", why);
        }
    }

    let enable = enabled(&unattend["autologon_enable"]);
    let user = Some(name(&unattend["autologon_user"]))
        .filter(|user| !user.is_empty())
        .unwrap_or(username);
    // The service account is the renamed built-in Administrator, which setup disables when it finishes.
    if enable && !service_user.is_empty() && same_name(&user, &service_user) {
        return Err(format!(
            "MiOS SSOT: autounattend.autologon_user '{user}' is the service account \
             ([autounattend.service].svc_user, the RID-500 Administrator disabled at setup finalize); \
             AutoLogon must sign in a desktop account ([identity].username or an [[autounattend.accounts]] entry)."
        ));
    }
    let account = accounts.into_iter().find(|row| same_name(&row.0, &user));
    if enable && account.is_none() {
        return Err(format!(
            "MiOS SSOT: autounattend.autologon_user '{user}' is neither an [[autounattend.accounts]] \
             entry nor [identity].username, so it has no SSOT password."
        ));
    }
    let password = account.map(|row| row.1.unwrap_or(default_password));
    let persistent = enabled(&unattend["autologon_persistent"]);
    let mut count = PERSISTENT_LOGON_COUNT;
    if !persistent {
        let raw = name(&unattend["autologon_count"]);
        if raw.is_empty() {
            let why = " (autologon_persistent = false)";
            return missing("autounattend.autologon_count", why);
        }
        let digits = raw.bytes().all(|c| c.is_ascii_digit());
        count = match raw.parse() {
            Ok(count) if digits && count > 0 => count,
            _ => {
                return Err(format!(
                "MiOS SSOT: autounattend.autologon_count must be a positive integer (got '{raw}')."
            ))
            }
        };
    }
    Ok(AutoLogon {
        enable,
        user,
        password: password.unwrap_or_default(),
        count,
        persistent,
    })
}

/// Cross-check the accounts with the credential resolver every MiOS image pipeline uses: a separate desktop account
/// carries the AutoLogon, never the service account nor the built-in Administrator, and its password is the
/// resolver's. Returns the AutoLogon LogonCount. Errors name keys, never values of credentials.
pub fn check_accounts(merged: &Value, x: &Value, resolved: &Value) -> Result<i64, SpecError> {
    let users = &x["users"];
    let desktop = &users["desktop"];
    let password = &resolved["users.desktop.password_ref"];
    let one_off = desktop["password_ref"].text() == ONE_OFF_REF;
    let logon = if one_off {
        // No layer holds a password: the resolver still decides the AutoLogon account, and its password is this
        // build's one-off (an explicit one for that account would differ).
        let mut data = merged.clone();
        if let Some(data) = data.as_dict_mut() {
            if !data.contains("identity") {
                data.insert("identity", Dict::new());
            }
            if let Some(identity) = data.get_mut("identity").and_then(Value::as_dict_mut) {
                identity.insert("default_password", password);
            }
        }
        resolve_autologon(&data)
    } else {
        resolve_autologon(merged)
    }
    .or_else(|why| refuse("identity/autounattend", why))?;

    let resolved_name = |path: &str| {
        let name = resolved.get(path).map(Value::to_string);
        strip(&name.unwrap_or_default()).to_owned()
    };
    let service = resolved_name("users.service_account_ref");
    let not_reserved = |path: &str, name: &str, note: &str| {
        if same_name(name, &service) {
            let from = &users["service_account_ref"];
            let why = format!("resolves to the service account ({from}){note}");
            return refuse(full(path), why);
        }
        if RID500_NAMES.contains(&name.to_lowercase().as_str()) {
            let why =
                "resolves to the built-in Administrator (RID 500), which is disabled at finalize";
            return refuse(full(path), why);
        }
        Ok(())
    };
    let valid = |path: &str, name: &str| {
        if name.chars().count() > 20 || name.contains(|c| r#""/\[]:;|=,+*?<>@"#.contains(c)) {
            return refuse(full(path), "not a valid Windows local account name");
        }
        Ok(())
    };

    let path = "users.desktop.name_ref";
    let name = resolved_name(path);
    if name.is_empty() {
        return refuse(desktop["name_ref"].text(), "empty desktop account name");
    }
    not_reserved(
        path,
        &name,
        ": AutoLogon never signs in the service account",
    )?;
    valid(path, &name)?;
    let autologon = desktop["autologon"].truthy();
    if autologon {
        if !logon.enable {
            let why = format!("false, but {} = true", full("users.desktop.autologon"));
            return refuse("autounattend.autologon_enable", why);
        }
        if !same_name(&logon.user, &name) {
            let why = format!(
                "the credential resolver signs in {}, the spec desktop account is {}",
                repr(&logon.user),
                repr(&name)
            );
            return refuse("autounattend.autologon_user", why);
        }
        if logon.password != password.to_string() {
            let why = "differs from the credential resolver's AutoLogon password";
            return refuse(full("users.desktop.password_ref"), why);
        }
        if logon.persistent != desktop["autologon_persistent"].truthy() {
            let why = "disagrees with autounattend.autologon_persistent";
            return refuse(full("users.desktop.autologon_persistent"), why);
        }
    }
    if let Some(admin) = users.get("admin") {
        let path = "users.admin.name_ref";
        let admin_name = resolved_name(path);
        if admin_name.is_empty() {
            let from = admin["name_ref"].as_str().unwrap_or(path);
            return refuse(from, "empty admin account name");
        }
        not_reserved(path, &admin_name, "")?;
        if same_name(&admin_name, &name) {
            let why = "elevation admin cannot be the same account as the standard gaming user";
            return refuse(full(path), why);
        }
        valid(path, &admin_name)?;
    }
    Ok(if autologon { logon.count } else { 0 })
}

/// Home of the operator the build runs for: under sudo the invoking user's, else the caller's.
pub fn operator_home() -> PathBuf {
    // SAFETY: geteuid takes nothing and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        let user = std::env::var_os("SUDO_USER").filter(|user| !user.is_empty());
        if let Some(user) = user.and_then(|user| CString::new(user.into_vec()).ok()) {
            // SAFETY: `user` is a C string; the entry is null or valid until the next lookup, and is copied here.
            let home = unsafe {
                let entry = libc::getpwnam(user.as_ptr());
                (!entry.is_null()).then(|| CStr::from_ptr((*entry).pw_dir).to_owned())
            };
            if let Some(home) = home {
                return OsString::from_vec(home.into_bytes()).into();
            }
        }
    }
    std::env::home_dir().unwrap_or_else(|| "~".into())
}

/// The paths a pattern matches, sorted, as Python's glob.glob() finds them: `*`, `?` and `[...]` within one part, and
/// a hidden name only for a part that starts with a dot.
fn glob(pattern: &Path) -> Vec<PathBuf> {
    if pattern.as_os_str().as_bytes().ends_with(b"/") {
        return Vec::new(); // only directories, which hold no key
    }
    let mut found = vec![PathBuf::new()];
    for part in pattern {
        let text = part.to_string_lossy();
        if !text.contains(['*', '?', '[']) {
            found.iter_mut().for_each(|path| path.push(part));
            found.retain(|path| path.symlink_metadata().is_ok());
            continue;
        }
        let Ok(wanted) = Regex::new(&name_regex(&text)) else {
            return Vec::new();
        };
        let names = |dir: PathBuf| {
            let here = Path::new(".");
            let listed = if dir.as_os_str().is_empty() {
                here
            } else {
                &dir
            }
            .read_dir();
            let names = listed
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.file_name());
            let names: Vec<_> = names
                .filter(|name| {
                    let name = name.to_string_lossy();
                    wanted.is_match(&name) && (text.starts_with('.') || !name.starts_with('.'))
                })
                .collect();
            names.into_iter().map(move |name| dir.join(name))
        };
        found = found.into_iter().flat_map(names).collect();
    }
    found.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    found
}

/// The regular expression for one part of a pattern; a `[` that nothing closes is itself.
fn name_regex(part: &str) -> String {
    let mut out = String::from("(?s)^");
    let mut rest = part.chars();
    while let Some(c) = rest.next() {
        let set = rest.as_str();
        let first = usize::from(set.starts_with('!'));
        // A `]` that comes first belongs to the set.
        let from = first + usize::from(set[first..].starts_with(']'));
        match (c, set[from..].find(']')) {
            ('*', _) => out.push_str(".*"),
            ('?', _) => out.push('.'),
            ('[', Some(end)) => {
                let members = regex::escape(&set[first..from + end]).replace(r"\-", "-");
                out.push_str(if first == 1 { "[^" } else { "[" });
                out.push_str(&members);
                out.push(']');
                rest = set[from + end + 1..].chars();
            }
            _ => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    out + "$"
}

/// The start of a key file, or None when it cannot be read or that part is not UTF-8.
fn read_key_file(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    let file = File::open(path).ok()?;
    file.take(4 * KEY_FILE_CHARS as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let whole = std::str::from_utf8(&bytes).map_or_else(|e| e.valid_up_to(), str::len);
    let text = std::str::from_utf8(&bytes[..whole]).ok()?;
    // Python counts a "\r\n" as one character: cutting elsewhere could shorten a key.
    let text = text.replace("\r\n", "\n");
    let head: String = text.chars().take(KEY_FILE_CHARS).collect();
    (whole == bytes.len() || head.chars().count() == KEY_FILE_CHARS).then_some(head)
}

/// What the image carries for its SSH setup: the port, the [ssh.windows] settings and the operator's public keys, from
/// an SSOT value and from files in `home` (`operator_home()`). A line that is not a public key is refused, and so is
/// having no key at all.
pub fn ssh_inputs(
    merged: &Value,
    x: &Value,
    resolved: &Value,
    home: &Path,
) -> Result<Value, SpecError> {
    let s = &x["ssh"];
    if !among(&s["install"], SSH_INSTALL_MODES) {
        let note = " (the OpenSSH server is baked offline)";
        return must_be_one_of("ssh.install", SSH_INSTALL_MODES, note);
    }
    let port = &resolved["ssh.port_ref"];
    if !port.as_int().is_some_and(|port| 0 < port && port < 65536) {
        return refuse(full("ssh.port_ref"), "must resolve to a TCP port");
    }
    let Some(settings) = resolved["ssh.settings_ref"].as_dict() else {
        let why = "must resolve to a table ([ssh.windows])";
        return refuse(full("ssh.settings_ref"), why);
    };
    for key in [
        "root",
        "config_relative",
        "listen_address",
        "remote_addresses",
    ] {
        let empty = match settings.get(key) {
            None | Some(Value::Null) => true,
            Some(Value::Str(text)) => text.is_empty(),
            Some(Value::List(rows)) => rows.is_empty(),
            Some(_) => false,
        };
        if empty {
            let why = format!("missing (read by {})", full("ssh.settings_ref"));
            return refuse(format!("{}.{key}", s["settings_ref"]), why);
        }
    }
    let source = s["authorized_keys_key"].text();
    let mut texts = match merged.at(source) {
        None => {
            let why = format!("references missing key {source}");
            return refuse(full("ssh.authorized_keys_key"), why);
        }
        // Each row is one line: a line break inside one is refused below.
        Some(Value::List(rows)) => rows.iter().map(Value::to_string).collect(),
        Some(value) if value.truthy() => lines(&value.to_string()),
        Some(_) => Vec::new(),
    };
    for pattern in s["authorized_keys_files"].rows() {
        let pattern = pattern.to_string();
        let pattern = match pattern.strip_prefix("~/") {
            Some(below) => home.join(below),
            None => pattern.into(),
        };
        for file in glob(&pattern) {
            texts.extend(lines(&read_key_file(&file).unwrap_or_default()));
        }
    }
    let public_key = Regex::new(SSH_KEY)
        .or_else(|e| refuse(full("ssh.authorized_keys_files"), e.to_string()))?;
    let mut keys: Vec<&str> = Vec::new();
    for line in texts.iter().map(|line| strip(line)) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.contains("PRIVATE KEY") || !public_key.is_match(line) {
            let why = "an operator key source holds a line that is not an SSH public key";
            return refuse(full("ssh.authorized_keys_files"), why);
        }
        if !keys.contains(&line) {
            keys.push(line);
        }
    }
    if keys.is_empty() {
        let why = format!(
            "no operator SSH public key ({source} is empty and {} matches nothing): sshd would accept nobody",
            full("ssh.authorized_keys_files")
        );
        return refuse(full("ssh.authorized_keys_key"), why);
    }
    Ok(crate::dict! {
        "port" => port,
        "windows" => settings.items().cloned().collect::<Value>(),
        "authorized_keys" => keys,
        "settings_path" => &s["settings_path"],
        "authorized_keys_path" => &s["authorized_keys_path"],
    })
}

/// Python's str.splitlines(), except that "\r\n" and a final line end also give an empty line.
fn lines(text: &str) -> Vec<String> {
    let ends =
        |c: char| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
    text.split(ends).map(str::to_owned).collect()
}

/// Who runs what: nothing privileged as the standard desktop user, services and tasks name a shipped component and a
/// supported host, account and trigger, and every added capability has its offline package.
pub fn check_provision(x: &Value) -> Result<(), SpecError> {
    const NOT_SHIPPED: &str = "must name a components.ship entry";
    let provision = &x["provision"];
    if provision["first_logon_commands"].truthy() {
        let why = "must be false: FirstLogonCommands run as the (standard) desktop user and need administrator consent under UAC";
        return refuse(full("provision.first_logon_commands"), why);
    }
    if !among(&provision["network_category"], NETWORK_CATEGORIES) {
        return must_be_one_of("provision.network_category", NETWORK_CATEGORIES, "");
    }
    if !matches!(
        provision["serial_port"].text().as_bytes(),
        [b'C', b'O', b'M', b'1'..=b'9']
    ) {
        let why = "must name a guest serial port COM1..COM9";
        return refuse(full("provision.serial_port"), why);
    }
    let ship = x["components"]["ship"].rows();
    let shipped = |name: &Value| {
        let name = name.as_str()?;
        ship.iter().rev().find(|c| c["name"].as_str() == Some(name))
    };
    for (i, component) in ship.iter().enumerate() {
        let invocation = component.get("invocation");
        if invocation.is_some_and(|how| !among(how, COMPONENT_INVOCATIONS)) {
            let path = format!("components.ship[{i}].invocation");
            return must_be_one_of(&path, COMPONENT_INVOCATIONS, "");
        }
    }
    let entries = |kind: &str| x[kind].as_dict().into_iter().flat_map(Dict::items);
    for kind in ["services", "tasks"] {
        for (name, entry) in entries(kind) {
            let component = shipped(&entry["component"]);
            if let Some(c) = component.filter(|c| c["invocation"].text() == "per-request") {
                let why = format!(
                    "{} is a per-request CLI (components.ship invocation): it has no daemon mode to run as a service or task",
                    c["name"]
                );
                return refuse(full(&format!("{kind}.{name}.component")), why);
            }
        }
    }
    for (name, service) in entries("services") {
        let at = |field: &str| format!("services.{name}.{field}");
        if shipped(&service["component"]).is_none() {
            return refuse(full(&at("component")), NOT_SHIPPED);
        }
        let host = &service["host"];
        if !among(host, SERVICE_HOSTS) {
            return must_be_one_of(&at("host"), SERVICE_HOSTS, "");
        }
        if host.text() == "MiosServiceTool"
            && (!service["host_name"].truthy() || shipped(host).is_none())
        {
            let why =
                "a MiosServiceTool-hosted service needs host_name and the shipped MiosServiceTool";
            return refuse(full(&at("host_name")), why);
        }
        let args = &service["args_from"];
        if args.truthy() && !shipped(args).is_some_and(|c| c["kind"].text() == "config") {
            let why = "must name a components.ship config";
            return refuse(full(&at("args_from")), why);
        }
    }
    for (name, task) in entries("tasks") {
        let at = |field: &str| format!("tasks.{name}.{field}");
        if shipped(&task["component"]).is_none() {
            return refuse(full(&at("component")), NOT_SHIPPED);
        }
        for (field, allowed) in [("run_as", TASK_RUN_AS), ("trigger", TASK_TRIGGERS)] {
            if !among(&task[field], allowed) {
                return must_be_one_of(&at(field), allowed, "");
            }
        }
    }
    if shipped(&x["wallpaper"]["setup_component"]).is_none() {
        return refuse(full("wallpaper.setup_component"), NOT_SHIPPED);
    }
    let features = &x["features"];
    for capability in features["capabilities_add"].rows() {
        let entry = &features["capability_fod"][capability.text()];
        if !entry["package"].truthy() || !entry["proof"].truthy() {
            let why = "every added capability is baked offline from its FOD package (package + proof file)";
            let path = format!("features.capability_fod.{capability}");
            return refuse(full(&path), why);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict;

    fn inputs() -> (Value, Value, Value) {
        let merged = dict! {
            "identity" => dict! {"username" => "user", "default_password" => "Sekret-1"},
            "autounattend" => dict! {
                "autologon_persistent" => true,
                "service" => dict! {"enable" => true, "svc_user" => "svc"},
            },
            "auth" => dict! {"existing_ssh_key" => ""},
        };
        let x = dict! {
            "users" => dict! {
                "service_account_ref" => "autounattend.service.svc_user",
                "desktop" => dict! {
                    "name_ref" => "identity.username", "password_ref" => "identity.default_password",
                    "autologon" => true, "autologon_persistent" => true,
                },
                "admin" => dict! {"name_ref" => "identity.admin_username"},
            },
            "ssh" => dict! {
                "install" => "fod-offline", "settings_ref" => "ssh.windows",
                "authorized_keys_key" => "auth.existing_ssh_key", "authorized_keys_files" => vec!["~/.ssh/*.pub"],
                "settings_path" => "C:\\s", "authorized_keys_path" => "C:\\k",
            },
        };
        let resolved = dict! {
            "users.desktop.name_ref" => "user", "users.desktop.password_ref" => "Sekret-1",
            "users.service_account_ref" => "svc", "users.admin.name_ref" => "admin",
            "ssh.port_ref" => 22,
            "ssh.settings_ref" => dict! {
                "root" => "C:\\", "config_relative" => "etc\\ssh", "listen_address" => "0.0.0.0",
                "remote_addresses" => vec!["LocalSubnet"],
            },
        };
        (merged, x, resolved)
    }

    fn set(tree: &mut Value, path: &[&str], value: impl Into<Value>) {
        let (leaf, above) = path.split_last().unwrap();
        let node = above.iter().fold(tree, |node, key| {
            node.as_dict_mut().unwrap().get_mut(key).unwrap()
        });
        node.as_dict_mut().unwrap().insert(*leaf, value);
    }

    #[test]
    fn accounts_agree_with_the_resolver_or_are_refused_without_the_password() {
        let (merged, x, resolved) = inputs();
        assert_eq!(check_accounts(&merged, &x, &resolved), Ok(9_999_999));

        let (mut m, mut one_off, mut r) = inputs();
        set(&mut m, &["identity", "default_password"], "");
        set(
            &mut one_off,
            &["users", "desktop", "password_ref"],
            "@one_off",
        );
        set(&mut r, &["users.desktop.password_ref"], "random");
        assert_eq!(check_accounts(&m, &one_off, &r), Ok(9_999_999));

        let refusal = |path: &[&str], value: &str| {
            let (mut m, _, mut r) = inputs();
            let tree = if path.len() == 1 { &mut r } else { &mut m };
            set(tree, path, value);
            check_accounts(&m, &x, &r).unwrap_err().to_string()
        };
        assert_eq!(
            refusal(&["users.desktop.name_ref"], " SVC "),
            "windows.xbox.users.desktop.name_ref: resolves to the service account (autounattend.service.svc_user): AutoLogon never signs in the service account"
        );
        assert_eq!(
            refusal(&["users.admin.name_ref"], "Administrator"),
            "windows.xbox.users.admin.name_ref: resolves to the built-in Administrator (RID 500), which is disabled at finalize"
        );
        assert_eq!(
            refusal(&["identity", "default_password"], "Other-2"),
            "windows.xbox.users.desktop.password_ref: differs from the credential resolver's AutoLogon password"
        );
        assert_eq!(
            refusal(&["autounattend", "autologon_user"], "bob"),
            "identity/autounattend: MiOS SSOT: autounattend.autologon_user 'bob' is neither an [[autounattend.accounts]] entry nor [identity].username, so it has no SSOT password."
        );
        assert_eq!(
            refusal(&["autounattend", "autologon_persistent"], "no"),
            "identity/autounattend: MiOS SSOT: required credential key 'autounattend.autologon_count' is missing or empty (autologon_persistent = false). Set it in mios.toml (vendor usr/share/mios/mios.toml, host /etc/mios/mios.toml or /etc/mios/mios.d/*.toml, user ~/.config/mios/mios.toml); there is no built-in default."
        );
    }

    #[test]
    fn operator_keys_come_from_the_home_and_only_public_ones_pass() {
        let (merged, x, resolved) = inputs();
        let home = tempfile::tempdir().unwrap();
        let ssh = home.path().join(".ssh");
        std::fs::create_dir(&ssh).unwrap();
        let ask = || ssh_inputs(&merged, &x, &resolved, home.path());
        assert_eq!(
            ask().unwrap_err().to_string(),
            "windows.xbox.ssh.authorized_keys_key: no operator SSH public key (auth.existing_ssh_key is empty and windows.xbox.ssh.authorized_keys_files matches nothing): sshd would accept nobody"
        );
        let mut private = merged.clone();
        let begin = "-----BEGIN OPENSSH PRIVATE KEY-----";
        set(&mut private, &["auth", "existing_ssh_key"], begin);
        let refused = ssh_inputs(&private, &x, &resolved, home.path()).unwrap_err();
        assert!(refused.to_string().ends_with("not an SSH public key"));
        let write = |name: &str, bytes: &[u8]| std::fs::write(ssh.join(name), bytes).unwrap();
        write(
            "b.pub",
            b"# note\r\nssh-ed25519 AAb me@b\r\nssh-ed25519 AAa\r\n",
        );
        write("a.pub", b"ssh-ed25519 AAa\n");
        write("not-utf8.pub", b"\xff junk\n");
        write(".hidden.pub", b"junk\n");
        let made = ask().unwrap();
        assert_eq!(
            made["authorized_keys"].repr(),
            "['ssh-ed25519 AAa', 'ssh-ed25519 AAb me@b']"
        );
        assert_eq!(made["windows"], resolved["ssh.settings_ref"]);
        write("c.pub", b"-----BEGIN OPENSSH PRIVATE KEY-----\n");
        assert_eq!(
            ask().unwrap_err().to_string(),
            "windows.xbox.ssh.authorized_keys_files: an operator key source holds a line that is not an SSH public key"
        );
    }

    #[test]
    fn key_files_are_found_and_cut_as_python_does() {
        let home = tempfile::tempdir().unwrap();
        for name in ["a", "b", "é", "^", ".x", "a[1]"] {
            std::fs::write(home.path().join(name), "").unwrap();
        }
        let names = |pattern: &str| -> Vec<String> {
            let found = glob(&home.path().join(pattern)).into_iter();
            found
                .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(names("?"), ["^", "a", "b", "é"]);
        assert_eq!(names("[!a-b]"), ["^", "é"]);
        assert_eq!(names("[^a]"), ["^", "a"]);
        assert_eq!(names(".*"), [".x"]);
        assert_eq!(names("a[[]*"), ["a[1]"]);
        assert_eq!(names("a["), Vec::<String>::new());
        assert_eq!(names("*/"), Vec::<String>::new());

        let long = home.path().join("long");
        std::fs::write(&long, "é\r\n".repeat(KEY_FILE_CHARS)).unwrap();
        let expected = "é\n".repeat(KEY_FILE_CHARS / 2);
        assert_eq!(read_key_file(&long), Some(expected));
    }

    #[test]
    fn provisioning_refuses_what_is_not_shipped_or_not_supported() {
        let x = dict! {
            "provision" => dict! {
                "first_logon_commands" => false, "network_category" => "Private", "serial_port" => "COM1",
            },
            "components" => dict! {"ship" => vec![
                dict! {"name" => "miosd"},
                dict! {"name" => "relay", "invocation" => "per-request"},
            ]},
            "services" => dict! {"MiOS" => dict! {"component" => "miosd", "host" => "self"}},
            "tasks" => dict! {
                "T" => dict! {"component" => "miosd", "run_as" => "system", "trigger" => "startup"},
            },
            "wallpaper" => dict! {"setup_component" => "miosd"},
            "features" => dict! {
                "capabilities_add" => vec!["OpenSSH.Server"],
                "capability_fod" => dict! {"OpenSSH.Server" => dict! {"package" => "p", "proof" => "f"}},
            },
        };
        assert_eq!(check_provision(&x), Ok(()));
        let refusal = |path: &[&str], value: &str| {
            let mut x = x.clone();
            set(&mut x, path, value);
            check_provision(&x).unwrap_err().to_string()
        };
        assert_eq!(
            refusal(&["tasks", "T", "component"], "relay"),
            "windows.xbox.tasks.T.component: relay is a per-request CLI (components.ship invocation): it has no daemon mode to run as a service or task"
        );
        let mut odd = x.clone();
        let ship = vec![dict! {"name" => "miosd", "invocation" => "daemon"}];
        set(&mut odd, &["components", "ship"], ship);
        let why = check_provision(&odd).unwrap_err().to_string();
        assert!(why.starts_with("windows.xbox.components.ship[0].invocation: "));
        assert_eq!(
            refusal(&["services", "MiOS", "host"], "nssm"),
            "windows.xbox.services.MiOS.host: must be one of ('self', 'MiosServiceTool')"
        );
        assert_eq!(
            refusal(&["provision", "network_category"], "Public"),
            "windows.xbox.provision.network_category: must be one of ('Private',)"
        );
        assert_eq!(
            refusal(&["features", "capability_fod", "OpenSSH.Server", "proof"], ""),
            "windows.xbox.features.capability_fod.OpenSSH.Server: every added capability is baked offline from its FOD package (package + proof file)"
        );
    }
}
