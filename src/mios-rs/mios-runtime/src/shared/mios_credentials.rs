// AI-hint: Resolves every MiOS credential from the layered mios.toml, never inventing one, and reconciles each admin surface (Portal, forge, IDE, terminal, web UI, Linux login, SSH trust) to it.
// AI-related: usr/lib/mios/mios_credentials.py, usr/lib/mios/mios_toml.py, usr/libexec/mios/mios-credential, src/mios-rs/mios-runtime/src/port/mios_credential.rs
//! Errors and log lines name keys, files and surfaces, never a value; a secret reaches a tool on its stdin only.
use super::mios_sign_in as sign_in;
use crate::support::{self, at, Finished, Json};
use base64::Engine;
use mios_resolver::{emit, layers, merge, ports, runtime};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[];

pub const PERSISTENT_LOGON_COUNT: u64 = 9999999;
pub const SURFACES: [&str; 6] = ["portal", "forge", "code_server", "ttyd", "owui", "shadow"];
/// Public keys and code apps, not the password.
pub const KEY_SURFACES: [&str; 4] = ["ssh", "ssh_ca", "ssh_host_trust", "second_factor"];
/// The explicit request for a generated value, honoured for owui only.
pub const RANDOM_OPT_IN: &str = "__random__";
/// The tier of a login this machine generated.
pub const OWN_GENERATED: &str = "generated";
/// A login still on the published vendor default becomes a generated one.
pub const GENERATED_FOR_DEFAULT: [&str; 1] = ["code_server"];
pub const IDENTITY_PUBLIC_KEYS: [&str; 5] = ["username", "fullname", "hostname", "shell", "email"];
/// What every earlier installer set as the account password. An image never bakes it.
pub const RETIRED_PASSWORDS: [&str; 1] = ["mios"];

/// The login of a ttyd somebody starts by hand: never the shared operator credential.
const OWN_LOGIN: &str = "ttyd";
const CREDSTORE: &str = "/run/credstore";
const SESSION_KEY: &str = "/var/lib/mios/agent-pipe/portal-key";
const ROOT_REPO: &str = "/";
const TOKEN_PREFIX: &str = "mios-credential-apply-";
const STALE_SECRET: &str = "MIOS_IDENTITY_DEFAULT_PASSWORD";
const INBOX_PROOF: &str = "request.proof";
const SSH_KEYS_KEY: &str = "auth.existing_ssh_key";
const INBOX_MAX_BYTES: u64 = 65536;
const TIER_MAX_BYTES: u64 = 1 << 20;
const HOME_FILE_MAX_BYTES: u64 = 4 << 20;
const DIRECTORY: i32 = libc::O_RDONLY | libc::O_DIRECTORY;
/// O_NONBLOCK: a FIFO planted in a less-privileged home never blocks the open.
const FILE: i32 = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;

#[derive(Debug)]
pub enum CredentialError {
    /// A credential is missing, inconsistent or refused; the text names the key and the fix.
    Refused(String),
    Os(io::Error),
}
use CredentialError::{Os, Refused};
pub type Res<T> = Result<T, CredentialError>;

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Refused(text) => f.write_str(text),
            Os(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for CredentialError {}
impl From<io::Error> for CredentialError {
    fn from(error: io::Error) -> Self {
        Os(error)
    }
}

fn refuse<T>(text: impl Into<String>) -> Res<T> {
    Err(Refused(text.into()))
}

pub fn missing(key: &str, why: &str) -> CredentialError {
    let context = if why.is_empty() {
        String::new()
    } else {
        format!(" ({why})")
    };
    Refused(format!(
        "MiOS SSOT: required credential key '{key}' is missing or empty{context}. Set it in \
         mios.toml (vendor usr/share/mios/mios.toml, host /etc/mios/mios.toml or \
         /etc/mios/mios.d/*.toml, user ~/.config/mios/mios.toml); there is no built-in default."
    ))
}

/// What the tests point at a temporary tree: the root of fixed paths and tiers, the environment, tools and the caller.
#[cfg(not(test))]
mod host {
    use std::path::{Path, PathBuf};
    pub fn root() -> Option<PathBuf> {
        None
    }
    pub fn place(path: &str) -> PathBuf {
        Path::new(path).into()
    }
    pub fn var(name: &str) -> String {
        std::env::var(name).unwrap_or_default()
    }
    pub fn tool(name: &str) -> String {
        name.into()
    }
    pub fn caller() -> u32 {
        super::euid()
    }
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

// ---------------------------------------------------------------- reading the merged SSOT

/// The text of a scalar; "" for an absent key, a list or a table.
fn scalar(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Integer(number)) => number.to_string(),
        Some(Value::Float(number)) => support::float_repr(*number),
        Some(Value::Boolean(flag)) => flag.to_string(),
        Some(Value::Datetime(when)) => when.to_string(),
        _ => String::new(),
    }
}

fn text(data: &Value, dotted: &str) -> String {
    scalar(at(data, dotted))
}

fn trimmed(data: &Value, dotted: &str) -> String {
    text(data, dotted).trim().to_owned()
}

fn list<'a>(data: &'a Value, dotted: &str) -> &'a [Value] {
    at(data, dotted)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn strings(data: &Value, dotted: &str) -> Vec<String> {
    list(data, dotted)
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

fn on_by_default(value: Option<&Value>) -> bool {
    let text = scalar(value);
    text.is_empty()
        || matches!(
            text.trim().to_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        )
}

fn or(first: String, second: &str) -> String {
    if first.is_empty() {
        second.to_owned()
    } else {
        first
    }
}

fn is_control(c: char) -> bool {
    c < ' ' || c == '\x7f'
}

/// `[paths].key` with its `${MIOS_*}` references rendered as install.env carries them.
fn path_of(data: &Value, key: &str) -> Res<PathBuf> {
    let raw = trimmed(data, &format!("paths.{key}"));
    if raw.is_empty() {
        return Err(missing(&format!("paths.{key}"), ""));
    }
    if !raw.contains("${") {
        return Ok(raw.into());
    }
    let mut exports = emit::build_exports_map(data, mios_resolver::stack_offset_of(data));
    emit::resolve_cross_references(&mut exports);
    match runtime::expand_refs_with(&raw, |name| exports.get(name).cloned()) {
        Ok(path) if !path.contains("${") => Ok(path.into()),
        _ => refuse(format!(
            "MiOS SSOT: [paths].{key}: unresolved reference in '{raw}'"
        )),
    }
}

pub fn secrets_env_path(data: &Value) -> Res<PathBuf> {
    Ok(path_of(data, "etc_dir")?.join("secrets.env"))
}

/// Refuses when a settings file of any tier is there but cannot be used, naming the file and the line. An
/// absent one is fine. With `public`, one this account may not read is left out: it can hold only secrets.
/// The broken text itself is not told, since it can be a password.
pub fn refuse_broken_layers(root: Option<&Path>, public: bool) -> Result<(), String> {
    let (vendor, vendor_d, host, host_d, user, user_d) = layers::resolve_tier_dirs(root);
    for (file, dropins) in [(vendor, vendor_d), (host, host_d), (user, user_d)] {
        whole_layer(&file, public)?;
        let found = match fs::symlink_metadata(&dropins) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => fragments(&dropins),
        };
        match found {
            Err(e) if public && e.kind() == io::ErrorKind::PermissionDenied => {}
            Err(e) => return Err(format!("{}: unreadable ({e})", dropins.display())),
            Ok(names) => {
                for name in names {
                    whole_layer(&dropins.join(name), public)?;
                }
            }
        }
    }
    Ok(())
}

fn whole_layer(path: &Path, public: bool) -> Result<(), String> {
    let name = path.display();
    let raw = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(_) if !path.is_file() => return Err(format!("{name}: not a regular file")),
        _ => fs::read(path),
    };
    let raw = match raw {
        Err(e) if public && e.kind() == io::ErrorKind::PermissionDenied => return Ok(()),
        raw => raw.map_err(|e| format!("{name}: unreadable ({e})"))?,
    };
    let text = std::str::from_utf8(&raw).map_err(|e| {
        let line = raw[..e.valid_up_to()].split(|b| *b == b'\n').count();
        format!("{name}:{line}: not UTF-8 text")
    })?;
    let text = text.trim_start_matches('\u{feff}');
    text.parse::<toml::Table>().map(drop).map_err(|e| {
        let at = e.span().map_or(0, |span| span.start.min(text.len()));
        let line = text.as_bytes()[..at].split(|b| *b == b'\n').count();
        format!("{name}:{line}: does not parse as TOML")
    })
}

/// The merged SSOT, for callers that act on no operator-only value.
pub fn load() -> Res<Value> {
    // The resolver's own error can quote the broken line, so it is not passed on.
    match mios_resolver::resolve_merged(host::root().as_deref(), false) {
        Ok(data) if data.as_table().is_some_and(|t| !t.is_empty()) => Ok(data),
        _ => refuse(
            "MiOS SSOT: no mios.toml layer could be read, or one does not parse; \
             credentials cannot be resolved.",
        ),
    }
}

fn parse_layer(raw: &[u8], path: &Path) -> Res<Value> {
    let layer = std::str::from_utf8(raw)
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok());
    let Some(layer) = layer else {
        return refuse(format!("{}: does not parse as TOML", path.display()));
    };
    let mut layer = Value::Table(layer);
    merge::normalize_mons_layer(&mut layer);
    Ok(layer)
}

/// The `*.toml` names in a directory in order, hidden ones left out.
fn fragments(dir: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".toml") && !name.starts_with('.'))
        .collect();
    names.sort();
    Ok(names)
}

/// Every existing layer of each (file, drop-in directory), lowest first. One that exists but cannot be used is an error.
fn load_strict(tiers: &[(&Path, &Path)]) -> Res<Value> {
    let mut merged = Value::Table(Default::default());
    for (file, dropins) in tiers {
        let dropins = fragments(dropins)
            .unwrap_or_default()
            .into_iter()
            .map(|n| dropins.join(n));
        for path in std::iter::once(file.to_path_buf()).chain(dropins) {
            if fs::symlink_metadata(&path).is_err() {
                continue;
            }
            if !path.is_file() {
                return refuse(format!("{}: not a regular file", path.display()));
            }
            let raw = fs::read(&path)
                .map_err(|e| Refused(format!("{}: unreadable ({e})", path.display())))?;
            merge::deep_merge(&mut merged, parse_layer(&raw, &path)?);
        }
    }
    Ok(merged)
}

/// The vendor and host tiers, ports not derived: what root acts on that takes nothing from a person's tier.
pub fn base_view() -> Res<Value> {
    let (vendor, vendor_d, host, host_d, ..) = layers::resolve_tier_dirs(host::root().as_deref());
    let base = load_strict(&[(&vendor, &vendor_d), (&host, &host_d)])?;
    if base.as_table().is_none_or(|t| t.is_empty()) {
        return refuse("no vendor/host mios.toml layer could be read");
    }
    Ok(base)
}

fn vendor_host_view() -> Res<Value> {
    base_view().map_err(|e| Refused(format!("MiOS SSOT: vendor/host tiers unresolved: {e}")))
}

/// The credential values anyone can read in the image: the vendor tier's own password and surface key.
pub fn published_defaults(surface: &str) -> BTreeSet<String> {
    let (vendor, vendor_d, ..) = layers::resolve_tier_dirs(host::root().as_deref());
    let shipped = load_strict(&[(&vendor, &vendor_d)]).unwrap_or(Value::Boolean(false));
    std::iter::once("identity.default_password")
        .chain(password_key(surface))
        .map(|key| text(&shipped, key))
        .filter(|value| !value.is_empty())
        .collect()
}

pub struct Account {
    name: String,
    uid: u32,
    pub gid: u32,
    home: PathBuf,
    shell: String,
}

/// getent rather than getpwnam: a static binary has no NSS modules.
pub fn account(name: &str) -> Option<Account> {
    let done = run(&["getent", "passwd", "--", name], "", 30).ok()?;
    let row = String::from_utf8(done.stdout).ok()?;
    let fields: Vec<&str> = row.trim_end_matches('\n').split(':').collect();
    let [found, _, uid, gid, _, home, shell] = fields[..] else {
        return None;
    };
    (done.code == 0 && found == name).then_some(Account {
        name: name.into(),
        uid: uid.parse().ok()?,
        gid: gid.parse().ok()?,
        home: home.into(),
        shell: shell.into(),
    })
}

fn operator_account(base: &Value) -> Res<Account> {
    let name = trimmed(base, "identity.username");
    if name.is_empty() {
        return refuse("no [identity].username in the vendor/host tiers names the operator");
    }
    account(&name).ok_or_else(|| {
        Refused(format!(
            "operator account '{name}' (vendor/host [identity].username) is absent"
        ))
    })
}

/// The person's mios.toml that mios.html writes, its drop-ins, and the operator when root or a service reads it.
struct OperatorFiles {
    file: PathBuf,
    dropins: PathBuf,
    reason: String,
    system: bool,
    operator: Option<Account>,
}

fn uid_min() -> u32 {
    let defs = fs::read_to_string(host::place("/etc/login.defs")).unwrap_or_default();
    defs.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find_map(|row| (row.first() == Some(&"UID_MIN")).then(|| row.get(1)?.parse().ok())?)
        .unwrap_or(1000)
}

fn operator_files(base: &Value) -> Res<OperatorFiles> {
    let caller = host::caller();
    let system = caller == 0 || caller < uid_min();
    let explicit = !host::var("MIOS_USER_TOML").is_empty();
    if explicit || !system {
        let (.., file, dropins) = layers::resolve_tier_dirs(host::root().as_deref());
        let reason = if explicit {
            "explicit MIOS_USER_TOML"
        } else {
            "human caller's own tier"
        };
        return Ok(OperatorFiles {
            file,
            dropins,
            reason: reason.into(),
            system,
            operator: None,
        });
    }
    let operator = operator_account(base)?;
    if !operator.home.is_dir() {
        // A home hidden from this unit would look like a person who saved nothing.
        return refuse(format!(
            "operator '{}''s home is not visible to this process \
             (absent, or hidden by the unit's ProtectHome=)",
            operator.name
        ));
    }
    let config = operator.home.join(".config/mios");
    Ok(OperatorFiles {
        file: config.join("mios.toml"),
        dropins: config.join("mios.d"),
        reason: format!("operator tier of '{}'", operator.name),
        system,
        operator: Some(operator),
    })
}

/// The operator's own files as root reads them: no link followed, owned by the operator or root, bounded.
fn load_operator_strict(files: &OperatorFiles, operator: &Account) -> Res<Value> {
    let mut merged = Value::Table(Default::default());
    let home = open_at(None, &operator.home.to_string_lossy(), DIRECTORY, 0).map_err(|e| {
        Refused(format!(
            "{}: the operator's home is not readable ({e})",
            operator.home.display()
        ))
    })?;
    let owners = Some([operator.uid, 0]);
    let Some(config) = dir_chain(home, &operator.home, &[".config", "mios"], false)? else {
        return Ok(merged);
    };
    if let Some(raw) = read_at(&config, "mios.toml", &files.file, TIER_MAX_BYTES, owners)? {
        merge::deep_merge(&mut merged, parse_layer(&raw, &files.file)?);
    }
    let parent = files.dropins.parent().unwrap_or(Path::new("/"));
    if let Some(dir) = dir_chain(config, parent, &["mios.d"], false)? {
        for name in fragments(&proc_path(&dir))? {
            let path = files.dropins.join(&name);
            if let Some(raw) = read_at(&dir, &name, &path, TIER_MAX_BYTES, owners)? {
                merge::deep_merge(&mut merged, parse_layer(&raw, &path)?);
            }
        }
    }
    Ok(merged)
}

/// The dotted keys `pattern` names; `*` matches each sub-table `base` declares.
fn expand_toggle(base: &Value, pattern: &str) -> Vec<String> {
    let mut parts: Vec<&str> = pattern.split('.').collect();
    let leaf = parts.pop().unwrap_or_default();
    let mut nodes = vec![(String::new(), base)];
    for part in parts {
        nodes = nodes
            .into_iter()
            .flat_map(|(prefix, node)| {
                node.as_table()
                    .into_iter()
                    .flatten()
                    .filter(|(name, child)| child.is_table() && (part == "*" || part == *name))
                    .map(move |(name, child)| (format!("{prefix}{name}."), child))
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    nodes
        .iter()
        .map(|(prefix, _)| format!("{prefix}{leaf}"))
        .collect()
}

fn set(data: &mut Value, dotted: &str, value: Value) {
    let (table, key) = dotted.rsplit_once('.').unwrap_or(("", dotted));
    let mut node = data;
    for part in table.split('.').filter(|p| !p.is_empty()) {
        let Some(children) = node.as_table_mut() else {
            return;
        };
        node = children
            .entry(part)
            .or_insert_with(|| Value::Table(Default::default()));
    }
    if let Some(children) = node.as_table_mut() {
        children.insert(key.into(), value);
    }
}

fn leaves(node: &Value, prefix: &str, out: &mut BTreeMap<String, Value>) {
    for (key, value) in node.as_table().into_iter().flatten() {
        match value {
            Value::Table(_) => leaves(value, &format!("{prefix}{key}."), out),
            _ => {
                out.insert(format!("{prefix}{key}"), value.clone());
            }
        }
    }
}

pub struct Operator {
    pub data: Value,
    /// Which tier was read and what in it was ignored.
    pub reason: String,
    /// The dotted keys the operator's own tier supplied.
    pub taken: BTreeSet<String>,
}

/// The SSOT for code that acts on the operator's mios.html values. Root and services take from that tier only what
/// vendor/host `[security.operator_tier]` lists. A credential there that must be refused is an error, because the
/// vendor default must never stand in for it.
pub fn operator_load() -> Res<Operator> {
    operator_view().map_err(|e| Refused(format!("MiOS SSOT: operator tier unresolved: {e}")))
}

fn operator_view() -> Res<Operator> {
    let mut data = base_view()?;
    let files = operator_files(&data)?;
    let own = match &files.operator {
        Some(operator) => load_operator_strict(&files, operator)?,
        None => load_strict(&[(&files.file, &files.dropins)])?,
    };
    let policy = |key| at(&data, &format!("security.operator_tier.{key}"));
    if !policy("values").is_some_and(Value::is_array)
        || !policy("toggles").is_some_and(Value::is_array)
    {
        return refuse(
            "[security.operator_tier] values/toggles are missing from the vendor/host tiers",
        );
    }
    if policy("lines").is_some_and(|v| !v.is_array()) {
        return refuse("[security.operator_tier] lines must be a list of dotted keys");
    }
    let lines = strings(&data, "security.operator_tier.lines");
    let mut values = strings(&data, "security.operator_tier.values");
    values.extend(lines.iter().cloned());
    let mut taken = BTreeSet::new();
    if !files.system {
        taken.extend(values.into_iter().filter(|key| {
            at(&own, key)
                .and_then(Value::as_str)
                .is_some_and(|v| !v.is_empty())
        }));
        merge::deep_merge(&mut data, own);
        ports::derive_ports(&mut data);
        return Ok(Operator {
            data,
            reason: files.reason,
            taken,
        });
    }
    for key in values {
        let Some(value) = at(&own, &key) else {
            continue;
        };
        let why = match value {
            Value::String(text) if text.is_empty() => continue,
            Value::String(text)
                if !text.contains(|c| is_control(c) && !(c == '\n' && lines.contains(&key))) =>
            {
                set(&mut data, &key, value.clone());
                taken.insert(key);
                continue;
            }
            Value::String(_) => "control characters".into(),
            other => format!("a {}, not a string", other.type_str()),
        };
        return refuse(format!(
            "{}: the operator's {key} is refused ({why}) -- fix it in \
             mios.html; no surface falls back to the vendor/host default",
            files.file.display()
        ));
    }
    let mut reason = files.reason;
    let mut refused = Vec::new();
    for pattern in strings(&data, "security.operator_tier.toggles") {
        for key in expand_toggle(&data, &pattern) {
            match at(&own, &key) {
                Some(value @ Value::Boolean(_)) => {
                    set(&mut data, &key, value.clone());
                    taken.insert(key);
                }
                Some(_) => refused.push(key),
                None => {}
            }
        }
    }
    if !refused.is_empty() {
        reason += "; refused toggle(s) (not a boolean; the vendor/host value is kept): ";
        reason += &refused.join(", ");
    }
    let mut ignored = BTreeMap::new();
    leaves(&own, "", &mut ignored);
    ignored.retain(|key, _| !taken.contains(key) && !refused.contains(key));
    if !ignored.is_empty() {
        reason += &format!(
            "; {} other operator-tier key(s) ignored ([security.operator_tier] only)",
            ignored.len()
        );
    }
    ports::derive_ports(&mut data);
    Ok(Operator {
        data,
        reason,
        taken,
    })
}

// ---------------------------------------------------------------- the image and installer credentials

pub struct Login {
    pub user: String,
    pub password: String,
}
pub struct WindowsAccount {
    pub name: String,
    pub display_name: String,
    pub group: String,
    pub password: String,
}
pub struct Autologon {
    pub login: Login,
    pub count: u64,
    pub persistent: bool,
}
pub struct Credentials {
    pub username: String,
    pub fullname: String,
    pub default_password: String,
    pub accounts: Vec<WindowsAccount>,
    /// None when `[autounattend.service].enable` is false.
    pub service: Option<Login>,
    /// None when `[autounattend].autologon_enable` is false.
    pub autologon: Option<Autologon>,
}

/// Every image and installer credential, or an error naming the key that is missing.
pub fn resolve(data: &Value) -> Res<Credentials> {
    let require = |key: &str, value: String, why: &str| {
        if value.is_empty() {
            Err(missing(key, why))
        } else {
            Ok(value)
        }
    };
    let username = require("identity.username", trimmed(data, "identity.username"), "")?;
    let default_password = require(
        "identity.default_password",
        text(data, "identity.default_password"),
        "",
    )?;
    let fullname = or(text(data, "identity.fullname"), &username);
    let mut accounts = Vec::new();
    let declared = list(data, "autounattend.accounts").iter();
    for (index, entry) in declared.filter(|v| v.is_table()).enumerate() {
        let name = require(
            &format!("autounattend.accounts[{index}].name"),
            trimmed(entry, "name"),
            "",
        )?;
        accounts.push(WindowsAccount {
            display_name: or(text(entry, "display_name"), &name),
            group: or(text(entry, "group"), "Users"),
            password: or(text(entry, "password"), &default_password),
            name,
        });
    }
    if accounts.is_empty() {
        accounts.push(WindowsAccount {
            name: username.clone(),
            display_name: fullname.clone(),
            group: "Administrators".into(),
            password: default_password.clone(),
        });
    }
    let mut service = None;
    if on_by_default(at(data, "autounattend.service.enable")) {
        service = Some(Login {
            user: require(
                "autounattend.service.svc_user",
                trimmed(data, "autounattend.service.svc_user"),
                "[autounattend.service].enable = true",
            )?,
            password: or(
                text(data, "autounattend.service.svc_password"),
                &default_password,
            ),
        });
    }
    let persistent = on_by_default(at(data, "autounattend.autologon_persistent"));
    let mut autologon = None;
    if on_by_default(at(data, "autounattend.autologon_enable")) {
        let user = or(trimmed(data, "autounattend.autologon_user"), &username);
        let same = |name: &str| name.to_lowercase() == user.to_lowercase();
        // The service account is the renamed RID-500 Administrator, which setup disables at its end.
        if service.as_ref().is_some_and(|s| same(&s.user)) {
            return refuse(format!(
                "MiOS SSOT: autounattend.autologon_user '{user}' is the service account \
                 ([autounattend.service].svc_user, the RID-500 Administrator disabled at setup finalize); \
                 AutoLogon must sign in a desktop account ([identity].username or an [[autounattend.accounts]] entry)."
            ));
        }
        let Some(found) = accounts.iter().find(|a| same(&a.name)) else {
            return refuse(format!(
                "MiOS SSOT: autounattend.autologon_user '{user}' is neither an [[autounattend.accounts]] \
                 entry nor [identity].username, so it has no SSOT password."
            ));
        };
        let password = found.password.clone();
        autologon = Some(Autologon {
            login: Login { user, password },
            count: PERSISTENT_LOGON_COUNT,
            persistent,
        });
    }
    if !persistent {
        let raw = require(
            "autounattend.autologon_count",
            trimmed(data, "autounattend.autologon_count"),
            "autologon_persistent = false",
        )?;
        let digits = raw.bytes().all(|b| b.is_ascii_digit());
        let Some(count) = raw.parse().ok().filter(|n| digits && *n > 0) else {
            return refuse(format!(
                "MiOS SSOT: autounattend.autologon_count must be a positive integer (got '{raw}')."
            ));
        };
        if let Some(autologon) = &mut autologon {
            autologon.count = count;
        }
    }
    Ok(Credentials {
        username,
        fullname,
        default_password,
        accounts,
        service,
        autologon,
    })
}

/// The document the PowerShell pipeline overlays. It holds secrets: write it 0600.
pub fn windows_projection(data: &Value) -> Res<Json> {
    resolve(data)?;
    let row = |(key, value): (String, Value)| (key, Json::Str(scalar(Some(&value))));
    let mut scalars = BTreeMap::new();
    for section in ["identity", "autounattend", "field.sysrescue"] {
        if let Some(node) = at(data, section) {
            leaves(node, &format!("{section}."), &mut scalars);
        }
    }
    if let Some(hash) = at(data, "auth.password_hash").filter(|v| !scalar(Some(v)).is_empty()) {
        scalars.insert("auth.password_hash".into(), hash.clone());
    }
    scalars.retain(|_, value| !value.is_array());
    let accounts: Vec<Json> = list(data, "autounattend.accounts")
        .iter()
        .filter_map(Value::as_table)
        .map(|entry| {
            let fields = entry.clone().into_iter();
            let fields = fields.filter(|(_, v)| !v.is_array() && !v.is_table());
            Json::Dict(fields.map(row).collect())
        })
        .collect();
    Ok(Json::Dict(vec![
        (
            "schema".into(),
            Json::Str("mios-resolved-credentials/1".into()),
        ),
        (
            "scalars".into(),
            Json::Dict(scalars.into_iter().map(row).collect()),
        ),
        ("has_accounts".into(), Json::Bool(!accounts.is_empty())),
        ("accounts".into(), Json::List(accounts)),
    ]))
}

/// A public `[identity]` key, without validating the credentials (installers prompt for what is missing).
pub fn identity_field(data: &Value, key: &str) -> Res<String> {
    if !IDENTITY_PUBLIC_KEYS.contains(&key) {
        return refuse(format!(
            "identity.{key} is not a readable public identity key ({}).",
            IDENTITY_PUBLIC_KEYS.join(", ")
        ));
    }
    Ok(trimmed(data, &format!("identity.{key}")))
}

pub fn sysrescue_user(data: &Value) -> Res<String> {
    let username = resolve(data)?.username;
    Ok(or(trimmed(data, "field.sysrescue.username"), &username))
}

/// The hash the environment supplies, with the variable's name.
fn supplied_hash() -> Res<Option<(&'static str, String)>> {
    for name in ["MIOS_USER_PASSWORD_HASH", "MIOS_PASSWORD_HASH"] {
        let hash = host::var(name);
        if hash.is_empty() {
            continue;
        }
        if !hash.starts_with("$6$") {
            return refuse(format!(
                "{name} is set but is not a sha512-crypt ($6$) hash."
            ));
        }
        return Ok(Some((name, hash)));
    }
    Ok(None)
}

/// The /etc/shadow hash: the environment's, else `[auth].password_hash`, else one of `[identity].default_password`.
pub fn password_hash(data: &Value) -> Res<String> {
    if let Some((_, hash)) = supplied_hash()? {
        return Ok(hash);
    }
    let hash = text(data, "auth.password_hash");
    if hash.starts_with("$6$") {
        return Ok(hash);
    }
    if !hash.is_empty() {
        return refuse("MiOS SSOT: [auth].password_hash is not a sha512-crypt ($6$) hash.");
    }
    Ok(sha512_crypt(&resolve(data)?.default_password)?)
}

/// crypt(3) refuses a longer password, so no login could ever use its hash.
const PASSWORD_MAX_BYTES: usize = 511;

/// A fresh sha512-crypt hash.
pub fn sha512_crypt(secret: &str) -> io::Result<String> {
    if secret.len() > PASSWORD_MAX_BYTES {
        return Err(io::Error::other(format!(
            "a password of over {PASSWORD_MAX_BYTES} bytes opens no Linux login"
        )));
    }
    let salt: String = random::<16>()?
        .iter()
        .map(|b| crypt::ITOA64[usize::from(b & 63)] as char)
        .collect();
    Ok(crypt::sha512(secret, &salt, None))
}

/// The /etc/shadow hash an image bakes: the operator's own credential, never a default anyone can read.
pub fn bake_password_hash() -> Res<String> {
    let fix =
        "set your own password in mios.html ([identity].default_password in your operator tier)";
    let mut refused = published_defaults("shadow");
    refused.insert(text(&vendor_host_view()?, "identity.default_password"));
    refused.extend(RETIRED_PASSWORDS.map(String::from));
    refused.remove("");
    if let Some((name, hash)) = supplied_hash()? {
        let plain = hash.split('$').collect::<Vec<_>>();
        let [_, _, salt, sum] = plain[..] else {
            return refuse(UNVERIFIABLE_HASH);
        };
        let alphabet = |s: &str| s.bytes().all(|b| crypt::ITOA64.contains(&b));
        if !(1..=16).contains(&salt.len()) || sum.len() != 86 || !alphabet(salt) || !alphabet(sum) {
            return refuse(UNVERIFIABLE_HASH);
        }
        if refused.iter().any(|secret| crypt_accepts(secret, &hash)) {
            return refuse(format!(
                "{name} is the hash of a vendor/host or retired default password, \
                 which an image never bakes (D0); {fix}."
            ));
        }
        return Ok(hash);
    }
    let operator = operator_load()?;
    if !operator.taken.contains("identity.default_password") {
        return refuse(format!(
            "MiOS image bake: no operator credential -- {fix}. The vendor/host default is refused (D0)."
        ));
    }
    let password = text(&operator.data, "identity.default_password");
    if refused.contains(&password) {
        return refuse(format!(
            "MiOS image bake: the operator tier's password equals a vendor/host or \
             retired default, which an image never bakes (D0); {fix}."
        ));
    }
    Ok(sha512_crypt(&password)?)
}
const UNVERIFIABLE_HASH: &str = "the supplied image password hash is not a plain sha512-crypt hash \
    ($6$<salt>$<86 characters>, no rounds=); the image bake cannot verify it is not a refused default.";

/// Whether a stored /etc/shadow-style hash is the one of `secret`. A locked, empty or unknown one: false.
pub fn crypt_accepts(secret: &str, stored: &str) -> bool {
    if secret.len() > PASSWORD_MAX_BYTES {
        return false; // The Portal hands this whatever a stranger typed.
    }
    let computed = match stored.split('$').collect::<Vec<_>>()[..] {
        ["", "6", salt, _] => crypt::sha512(secret, salt, None),
        ["", "6", rounds, salt, _] => {
            let Some(rounds) = rounds.strip_prefix("rounds=").and_then(|n| n.parse().ok()) else {
                return false;
            };
            crypt::sha512(secret, salt, Some(rounds))
        }
        ["", "y", params, salt, _] => match crypt::yescrypt(secret, params, salt) {
            Some(hash) => hash,
            None => return false,
        },
        ["", "2a" | "2b" | "2y", ..] => return bcrypt::verify(secret, stored).unwrap_or(false),
        _ => return false,
    };
    same_bytes(computed.as_bytes(), stored.as_bytes())
}

fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

pub(super) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    // SAFETY: the pointer and length describe `bytes`; the kernel fills up to 256 bytes in one call.
    let got = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), N, 0) };
    if usize::try_from(got) == Ok(N) {
        Ok(bytes)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn hmac_hex(key: &[u8], message: &str) -> String {
    hmac(key, message.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn hmac(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let inner = Sha256::new_with_prefix(block.map(|b| b ^ 0x36)).chain_update(message);
    Sha256::new_with_prefix(block.map(|b| b ^ 0x5c))
        .chain_update(inner.finalize())
        .finalize()
        .into()
}

// ---------------------------------------------------------------- the login of each surface

pub struct SurfaceLogin {
    pub value: String,
    /// Where the value came from; safe to log.
    pub tier: String,
    /// The value masks a different one in the SSOT.
    pub shadowed: bool,
}

fn password_key(surface: &str) -> Option<&'static str> {
    match surface {
        "portal" => Some("portal.password"),
        "ttyd" => Some("ttyd.auth_pass"),
        _ => None,
    }
}

/// KEY=value pairs of an env file. A `secret` one must be a regular 0600 file of root or the caller; one the caller
/// may not read is absent for it.
fn env_file(path: &Path, secret: bool) -> Res<BTreeMap<String, String>> {
    use io::ErrorKind::{NotFound, PermissionDenied};
    let refused = |why: String| refuse(format!("refusing {}: {why}", path.display()));
    let mut rows = BTreeMap::new();
    let mut file = match open_at(None, &path.to_string_lossy(), FILE, 0) {
        Ok(file) => file,
        Err(e) if secret && !matches!(e.kind(), NotFound | PermissionDenied) => {
            return refused(format!("not a regular file ({e})"));
        }
        Err(_) => return Ok(rows),
    };
    let meta = file.metadata()?;
    if secret {
        if !meta.is_file() {
            return refused("not a regular file".into());
        }
        if meta.mode() & 0o7777 != 0o600 {
            return refused(format!("mode {:04o}, want 0600", meta.mode() & 0o7777));
        }
        if ![0, euid()].contains(&meta.uid()) {
            return refused(format!("owned by uid {}, want root", meta.uid()));
        }
    }
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)?;
    for line in String::from_utf8_lossy(&raw).lines().map(str::trim) {
        let Some((key, value)) = line.split_once('=').filter(|_| !line.starts_with('#')) else {
            continue;
        };
        let value = value.trim();
        let bare = ['"', '\'']
            .iter()
            .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
            .unwrap_or(value);
        rows.insert(key.trim().into(), bare.into());
    }
    Ok(rows)
}

/// The names install.env carries: an environment copy of one of those is no credential source.
fn leaked_names(data: &Value) -> Res<BTreeMap<String, String>> {
    let path = trimmed(data, "paths.install_env");
    if path.is_empty() {
        return Ok(BTreeMap::new());
    }
    env_file(Path::new(&path), false)
}

/// The password a surface takes: MIOS_OPERATOR_PASSWORD, then the surface's own variable, each from the environment or
/// secrets.env; then its own SSOT key; then `[identity].default_password`. ttyd takes only its own, and with none set
/// has an empty value of tier `OWN_GENERATED`.
pub fn surface_password(surface: &str, data: &Value) -> Res<SurfaceLogin> {
    if !SURFACES.contains(&surface) {
        return refuse(format!(
            "unknown credential surface '{surface}' ({})",
            SURFACES.join(", ")
        ));
    }
    let secrets = if text(data, "paths.etc_dir").is_empty() {
        BTreeMap::new()
    } else {
        env_file(&secrets_env_path(data)?, true)?
    };
    let leaked = leaked_names(data)?;
    let own = surface == OWN_LOGIN;
    let layered = password_key(surface)
        .into_iter()
        .chain((!own).then_some("identity.default_password"))
        .map(|key| (key, text(data, key)))
        .find(|(_, value)| !value.is_empty());
    let variable = match surface {
        "forge" => Some("MIOS_FORGE_ADMIN_PASSWORD"),
        "owui" => Some("MIOS_OWUI_ADMIN_PASSWORD"),
        "portal" => Some("MIOS_PORTAL_PASSWORD"),
        "ttyd" => Some("MIOS_TTYD_AUTH_PASS"),
        _ => None,
    };
    let given = (!own)
        .then_some("MIOS_OPERATOR_PASSWORD")
        .into_iter()
        .chain(variable)
        .find_map(|name| {
            let value = host::var(name);
            if !value.is_empty() && !leaked.contains_key(name) {
                return Some((value, format!("{name} (environment)")));
            }
            let value = secrets.get(name).filter(|v| !v.is_empty())?;
            Some((value.clone(), format!("{name} (secrets.env)")))
        });
    let login = match (given, layered) {
        (Some((value, tier)), layered) => SurfaceLogin {
            shadowed: layered.is_some_and(|(_, below)| below != value),
            value,
            tier,
        },
        (None, Some((key, value))) => SurfaceLogin {
            value,
            tier: format!("[{}", key.replace('.', "].")),
            shadowed: false,
        },
        (None, None) if own => generated(String::new()),
        (None, None) => {
            return Err(missing(
                "identity.default_password",
                &format!("credential surface '{surface}'"),
            ));
        }
    };
    if login.value == RANDOM_OPT_IN && surface != "owui" {
        return refuse(format!(
            "'{RANDOM_OPT_IN}' at {} is honoured only by owui, not \
             '{surface}': its login must be the operator credential",
            login.tier
        ));
    }
    Ok(login)
}

fn generated(value: String) -> SurfaceLogin {
    SurfaceLogin {
        value,
        tier: OWN_GENERATED.into(),
        shadowed: false,
    }
}

/// Whether the operator set the credential, rather than a vendor/host default.
fn operator_set(tier: &str, taken: &BTreeSet<String>) -> bool {
    tier.ends_with("(secrets.env)")
        || tier.ends_with("(environment)")
        || taken.contains(&tier.trim_start_matches('[').replace("].", "."))
}

/// The login name of a surface: its own key, else `[identity].username`.
pub fn surface_user(surface: &str, data: &Value) -> Res<String> {
    let own = match surface {
        "portal" => trimmed(data, "portal.user"),
        "forge" => trimmed(data, "services.forge.admin_user"),
        "ttyd" => trimmed(data, "ttyd.auth_user"),
        _ => String::new(),
    };
    let name = or(own, &trimmed(data, "identity.username"));
    if name.is_empty() {
        return Err(missing(
            "identity.username",
            &format!("credential surface '{surface}'"),
        ));
    }
    Ok(name)
}

/// The Portal's (password, user): the credential systemd imported for the unit, then MIOS_PORTAL_* unless install.env
/// carries it. Two empty strings, after a logged line, when none was applied: every login is then refused.
pub fn portal_login(data: &Value, log: &dyn Fn(&str)) -> (String, String) {
    let imported = host::var("CREDENTIALS_DIRECTORY");
    let leaked = leaked_names(data).unwrap_or_default();
    let find = |file: &str, name: &str| {
        let applied = if imported.is_empty() {
            String::new()
        } else {
            fs::read_to_string(Path::new(&imported).join(file)).unwrap_or_default()
        };
        if applied.is_empty() && !leaked.contains_key(name) {
            host::var(name)
        } else {
            applied
        }
    };
    let password = find("mios.portal.password", "MIOS_PORTAL_PASSWORD");
    let user = find("mios.portal.user", "MIOS_PORTAL_USER");
    if password.is_empty() || user.is_empty() {
        log(
            "portal: no applied credential (mios.portal.* credstore) -- every portal login \
             is refused; run mios-credential apply portal",
        );
        return Default::default();
    }
    (password, user)
}

/// This machine's own key for the Portal's sessions while its password is one anybody knows, else None.
pub fn session_key(password: &str) -> Option<[u8; 32]> {
    if !RETIRED_PASSWORDS.contains(&password) && !published_defaults("portal").contains(password) {
        return None;
    }
    let kept = || -> io::Result<[u8; 32]> {
        let mut options = File::options();
        options.read(true).write(true).create(true).truncate(false);
        let mut file = options.mode(0o600).open(host::place(SESSION_KEY))?;
        file.lock()?;
        let mut held = Vec::new();
        (&file).take(33).read_to_end(&mut held)?;
        if let Ok(key) = held.try_into() {
            return Ok(key);
        }
        // New, or the power went out while it was written.
        let key = random()?;
        file.rewind()?;
        file.set_len(0)?;
        file.write_all(&key)?;
        file.sync_all()?;
        Ok(key)
    };
    // With no place for it the sessions end with this process.
    kept().or_else(|_| random()).ok()
}

// ---------------------------------------------------------------- files, tools and dropped privileges

fn run(argv: &[&str], input: &str, seconds: u64) -> Res<Finished> {
    let tool = host::tool(argv[0]);
    let argv: Vec<&str> = std::iter::once(tool.as_str())
        .chain(argv[1..].iter().copied())
        .collect();
    let done = support::run(
        &argv,
        Some(input.as_bytes()),
        Some(Duration::from_secs(seconds)),
    )?;
    if done.timed_out {
        return Err(Os(io::ErrorKind::TimedOut.into()));
    }
    Ok(done)
}

fn output(done: &Finished) -> String {
    String::from_utf8_lossy(&done.stdout).into_owned()
}

fn c_path(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::ErrorKind::InvalidInput.into())
}

fn done_or_errno(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn open_at(dir: Option<&File>, name: &str, flags: i32, mode: u32) -> io::Result<File> {
    let name = c_path(name)?;
    let dir = dir.map_or(libc::AT_FDCWD, AsRawFd::as_raw_fd);
    // SAFETY: `name` is NUL-terminated, and a returned descriptor is new and owned by nobody else.
    unsafe {
        let fd = libc::openat(dir, name.as_ptr(), flags | libc::O_CLOEXEC, mode);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(File::from_raw_fd(fd))
    }
}

/// A path to an open directory itself, whatever its name points at by now.
fn proc_path(dir: &File) -> PathBuf {
    format!("/proc/self/fd/{}", dir.as_raw_fd()).into()
}

/// The directory `parts` below `dir`, opened one by one and never through a link; None when one is absent, unless
/// `create` makes it (0700).
fn dir_chain(mut dir: File, path: &Path, parts: &[&str], create: bool) -> Res<Option<File>> {
    let mut path = path.to_path_buf();
    for part in parts {
        path.push(part);
        let mut next = open_at(Some(&dir), part, DIRECTORY | libc::O_NOFOLLOW, 0);
        if matches!(&next, Err(e) if e.kind() == io::ErrorKind::NotFound) {
            if !create {
                return Ok(None);
            }
            let name = c_path(part)?;
            // SAFETY: `name` is NUL-terminated and `dir` is an open directory.
            done_or_errno(unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) })?;
            next = open_at(Some(&dir), part, DIRECTORY | libc::O_NOFOLLOW, 0);
        }
        dir = next.map_err(|e| {
            Refused(format!(
                "refusing {}: a symlink or not a directory ({e})",
                path.display()
            ))
        })?;
    }
    Ok(Some(dir))
}

fn real_dir(path: &Path) -> Res<File> {
    open_at(
        None,
        &path.to_string_lossy(),
        DIRECTORY | libc::O_NOFOLLOW,
        0,
    )
    .map_err(|e| {
        Refused(format!(
            "refusing {}: not a real directory ({e})",
            path.display()
        ))
    })
}

/// The bytes of a regular, singly linked file of one of `owners`, at most `max`; None when absent.
fn read_at(
    dir: &File,
    name: &str,
    path: &Path,
    max: u64,
    owners: Option<[u32; 2]>,
) -> Res<Option<Vec<u8>>> {
    let refused = |why: String| refuse(format!("refusing {}: {why}", path.display()));
    let file = match open_at(Some(dir), name, FILE, 0) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return refused(format!("a symlink or unreadable ({e})")),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return refused("not a regular, singly linked file".into());
    }
    if owners.is_some_and(|uids| !uids.contains(&meta.uid())) {
        return refused(format!("owned by uid {}, not by the operator", meta.uid()));
    }
    let mut raw = Vec::new();
    file.take(max + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > max {
        return refused(format!("larger than {max} bytes"));
    }
    Ok(Some(raw))
}

fn read_text_at(dir: &File, name: &str, path: &Path) -> Res<String> {
    let raw = read_at(dir, name, path, HOME_FILE_MAX_BYTES, None)?;
    Ok(String::from_utf8_lossy(&raw.unwrap_or_default()).into_owned())
}

/// Replace `name` in an open directory, so that no path is resolved again.
fn write_at(dir: &File, name: &str, content: &str, mode: u32) -> io::Result<()> {
    let hidden = format!(".{name}.{}.tmp", std::process::id());
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
    let mut file = open_at(Some(dir), &hidden, flags, mode)?;
    let (from, to, fd) = (c_path(&hidden)?, c_path(name)?, dir.as_raw_fd());
    let written = file
        .write_all(content.as_bytes())
        .and_then(|()| file.sync_all())
        // SAFETY: both names are NUL-terminated and `dir` is an open directory.
        .and_then(|()| {
            done_or_errno(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
        });
    if written.is_err() {
        // SAFETY: as above.
        unsafe { libc::unlinkat(fd, from.as_ptr(), 0) };
    }
    written
}

/// Replace `path` as a whole with `content`.
pub(super) fn atomic(
    path: &Path,
    content: &str,
    mode: u32,
    owner: Option<(u32, u32)>,
) -> io::Result<()> {
    let mut file = tempfile::Builder::new()
        .prefix(".mios-cred.")
        .tempfile_in(path.parent().unwrap_or(Path::new("/")))?;
    let made = file.as_file();
    made.set_permissions(fs::Permissions::from_mode(mode))?;
    if let Some((uid, gid)) = owner {
        std::os::unix::fs::fchown(made, Some(uid), Some(gid))?;
    }
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub(super) fn make_dir(path: &Path, mode: u32) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::DirBuilder::new().mode(mode).create(path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `work` in a child that holds only `uid` and `gid` (a caller that is not root runs it as itself), so a write into a
/// less-privileged home can never reach a file its owner cannot. Its error comes back as `Refused`.
fn as_owner(uid: u32, gid: u32, work: impl FnOnce() -> Res<String>) -> Res<String> {
    let mut ends = [0; 2];
    // SAFETY: `ends` holds two descriptors, each of which becomes one File.
    let (mut from, mut to) = unsafe {
        done_or_errno(libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC))?;
        (File::from_raw_fd(ends[0]), File::from_raw_fd(ends[1]))
    };
    // SAFETY: the child only allocates (the C library keeps malloc usable after a fork), makes system calls and
    // leaves with _exit; it reads no environment and never returns or unwinds into the caller.
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if child == 0 {
        let told = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if euid() == 0 {
                // SAFETY: plain credential changes with no pointers but an empty group list.
                unsafe {
                    done_or_errno(libc::setgroups(0, std::ptr::null()))?;
                    done_or_errno(libc::setresgid(gid, gid, gid))?;
                    done_or_errno(libc::setresuid(uid, uid, uid))?;
                }
            }
            work()
        }));
        let told = match told {
            Ok(Ok(result)) => format!("+{result}"),
            Ok(Err(error)) => format!("-{error}"),
            Err(_) => "-child failed".into(),
        };
        let _ = to.write_all(told.as_bytes());
        // SAFETY: ends the child without running the parent's exit handlers.
        unsafe { libc::_exit(0) };
    }
    drop(to);
    let mut told = Vec::new();
    let read = from.read_to_end(&mut told);
    // SAFETY: `child` is this call's own child, and its status is not wanted.
    unsafe { libc::waitpid(child, std::ptr::null_mut(), 0) };
    read?;
    let told = String::from_utf8_lossy(&told);
    match told.strip_prefix('+') {
        Some(result) => Ok(result.into()),
        None => refuse(told.strip_prefix('-').unwrap_or("child failed")),
    }
}

// ---------------------------------------------------------------- the ledger

#[derive(Default, Serialize, Deserialize)]
struct Failure {
    fp: String,
    n: u32,
    next: f64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    #[serde(rename = "_failures")]
    failures: BTreeMap<String, Failure>,
    #[serde(rename = "_managed")]
    managed: BTreeMap<String, String>,
    #[serde(rename = "_operator_set")]
    operator_set: BTreeMap<String, bool>,
    #[serde(rename = "_restart_pending")]
    pending: BTreeMap<String, Vec<String>>,
    #[serde(flatten)]
    applied: BTreeMap<String, String>,
}

/// HMAC fingerprints of what each surface last received and of the value that last failed, so a changed credential is
/// noticed without storing it again, and the restarts still owed to its consumers. Root only.
struct Ledger {
    dir: PathBuf,
    key: Vec<u8>,
    state: State,
    readonly: bool,
}

impl Ledger {
    fn open(dir: PathBuf, readonly: bool) -> io::Result<Ledger> {
        if !readonly {
            make_dir(&dir, 0o700)?;
        }
        let path = dir.join("key");
        let mut key = match fs::read(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            read => read.unwrap_or_default(),
        };
        if key.len() < 32 {
            key = random::<32>()?.into();
            if !readonly {
                let mut options = File::options();
                options.write(true).create(true).truncate(true).mode(0o600);
                options
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(path)?
                    .write_all(&key)?;
            }
        }
        let state = fs::read(dir.join("state.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
        Ok(Ledger {
            dir,
            key,
            state,
            readonly,
        })
    }
    fn save(&self) -> io::Result<()> {
        if self.readonly {
            return Err(io::ErrorKind::ReadOnlyFilesystem.into());
        }
        let text = serde_json::to_string(&self.state)?;
        atomic(&self.dir.join("state.json"), &text, 0o600, None)
    }
    fn fingerprint(&self, surface: &str, user: &str, secret: &str) -> String {
        hmac_hex(&self.key, &format!("{surface}\0{user}\0{secret}"))
    }
    fn same(&self, surface: &str, fp: &str) -> bool {
        self.state
            .applied
            .get(surface)
            .is_some_and(|have| have == fp)
    }
    fn pending(&self, surface: &str) -> Vec<String> {
        self.state.pending.get(surface).cloned().unwrap_or_default()
    }
    fn queue_restart(&mut self, surface: &str, unit: &str) -> io::Result<()> {
        let pending = self.state.pending.entry(surface.into()).or_default();
        if pending.iter().any(|have| have == unit) {
            return Ok(());
        }
        pending.push(unit.into());
        self.save()
    }
    fn restart_done(&mut self, surface: &str, unit: &str) -> io::Result<()> {
        if let Some(pending) = self.state.pending.get_mut(surface) {
            pending.retain(|have| have != unit);
        }
        self.save()
    }
    fn managed(&self, surface: &str, fp: &str, rows: &str) -> String {
        self.fingerprint(&format!("{surface}:managed"), fp, rows)
    }
    fn record(&mut self, surface: &str, fp: &str, operator_set: bool) -> io::Result<()> {
        let state = &mut self.state;
        state.applied.insert(surface.into(), fp.into());
        state.operator_set.insert(surface.into(), operator_set);
        state.failures.remove(surface);
        self.save()
    }
    /// When the next attempt at this value is due after it failed; 0 for now.
    fn due(&self, surface: &str, fp: &str) -> f64 {
        let failure = self.state.failures.get(surface);
        failure.filter(|f| f.fp == fp).map_or(0.0, |f| f.next)
    }
    fn record_failure(&mut self, surface: &str, fp: &str, now: f64, wait: Wait) -> io::Result<()> {
        let failure = self.state.failures.entry(surface.into()).or_default();
        let n = if failure.fp == fp { failure.n + 1 } else { 1 };
        let seconds = wait.first * 2f64.powi(n.min(64) as i32 - 1);
        *failure = Failure {
            fp: fp.into(),
            n,
            next: now + seconds.min(wait.most),
        };
        self.save()
    }
    fn secret_path(&self, surface: &str) -> PathBuf {
        self.dir.join(format!("{surface}.generated"))
    }
    /// The login generated for a surface: made once, then kept, so a restart does not change it.
    fn own_secret(&self, surface: &str) -> io::Result<String> {
        let path = self.secret_path(surface);
        let have = match fs::read_to_string(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            read => read.unwrap_or_default().trim().to_owned(),
        };
        if !have.is_empty() || self.readonly {
            return Ok(have);
        }
        let made = base64::prelude::BASE64_URL_SAFE_NO_PAD.encode(random::<24>()?);
        atomic(&path, &made, 0o600, None)?;
        Ok(made)
    }
    /// The login a surface gets: a generated one where it still has a default anybody can read.
    fn login(&self, surface: &str, data: &Value) -> Res<SurfaceLogin> {
        let login = surface_password(surface, data)?;
        if GENERATED_FOR_DEFAULT.contains(&surface)
            && published_defaults(surface).contains(&login.value)
        {
            return Ok(generated(self.own_secret(surface)?));
        }
        Ok(login)
    }
}

/// `[security.credential_apply].retry_backoff_*`: the wait after a failure, doubling up to `most`.
#[derive(Clone, Copy)]
struct Wait {
    first: f64,
    most: f64,
}

// ---------------------------------------------------------------- applying one surface

/// The options of `mios-credential apply`.
#[derive(Clone, Copy, Default)]
pub struct Apply {
    /// Report drift and change nothing.
    pub check: bool,
    pub verify: bool,
    pub wait: bool,
    pub bootstrap: bool,
    /// Keep active sessions; the restarts they still need are recorded and reported.
    pub no_restart: bool,
}

struct Job<'a> {
    data: &'a Value,
    ledger: &'a mut Ledger,
    options: Apply,
    surface: &'a str,
    user: String,
    secret: String,
    fp: String,
    /// The surface already received this credential.
    applied: bool,
    operator_set: bool,
    /// ttyd's own login equals a credential another surface uses.
    collides: bool,
    /// The units that read the credential when they start.
    units: Vec<String>,
    restarted: Vec<String>,
    notes: Vec<String>,
    no_record: bool,
}

fn state(text: &str) -> Res<String> {
    Ok(text.into())
}

impl Job<'_> {
    /// Recorded before a file changes: a crash or a refused restart must stay due.
    fn stage_restarts(&mut self) -> io::Result<()> {
        for unit in &self.units {
            self.ledger.queue_restart(self.surface, unit)?;
        }
        Ok(())
    }

    fn systemctl(&self, unit: &str, args: &[&str]) -> Res<Finished> {
        // A [quadlets.scope].user unit runs in the operator's own manager.
        let operator = trimmed(self.data, "identity.username");
        let machine = format!("--machine={operator}@.host");
        let scoped = !operator.is_empty()
            && strings(self.data, "quadlets.scope.user")
                .iter()
                .any(|name| unit.strip_suffix(".service") == Some(name.trim()));
        let mut argv = vec!["systemctl"];
        if scoped {
            argv.extend(["--user", &machine]);
        }
        argv.extend(args);
        argv.push(unit);
        run(&argv, "", 60)
    }

    /// Queue what is due without waiting (its consumers start after this program) and forget only what was accepted.
    fn retry_restarts(&mut self) -> Res<()> {
        if self.options.check {
            return Ok(());
        }
        for unit in self.ledger.pending(self.surface) {
            let accepted = if self.options.no_restart {
                // Asked after the files are ready: a consumer that starts meanwhile stays due.
                let query = ["show", "--property=ActiveState", "--value"];
                self.systemctl(&unit, &query).is_ok_and(|done| {
                    done.code == 0 && matches!(output(&done).trim(), "inactive" | "failed")
                })
            } else {
                let code = self.systemctl(&unit, &["--no-block", "try-restart"])?.code;
                self.restarted.push(if code == 0 {
                    unit.clone()
                } else {
                    format!("{unit} (failed {code}; pending retry)")
                });
                code == 0
            };
            if accepted {
                self.ledger.restart_done(self.surface, &unit)?;
            }
        }
        Ok(())
    }

    fn apply(&mut self) -> Res<String> {
        match self.surface {
            "portal" => self.credstore(["mios.portal.password", "mios.portal.user"]),
            "ttyd" => self.ttyd(),
            "forge" => match self.forge() {
                // Reported as a failure of this value, so that it backs off.
                Err(Refused(why)) => Ok(format!("failed ({why})")),
                done => done,
            },
            "code_server" => self.code_server(),
            "owui" => self.owui(),
            _ => self.shadow(),
        }
    }

    /// Bring the two credstore files a unit's ImportCredential= reads to the secret and the user. They are compared
    /// as files, so a fresh /run is filled again.
    fn credstore(&mut self, names: [&str; 2]) -> Res<String> {
        let store = host::place(CREDSTORE);
        let want = [(names[0], &self.secret), (names[1], &self.user)];
        if want.iter().all(|(name, text)| {
            fs::read_to_string(store.join(name)).is_ok_and(|have| have == **text)
        }) {
            return state("unchanged");
        }
        if self.options.check {
            return state("drift");
        }
        let want = want.map(|(name, text)| (store.join(name), text.clone()));
        self.stage_restarts()?;
        make_dir(&store, 0o700)?;
        for (path, text) in want {
            atomic(&path, &text, 0o400, (euid() == 0).then_some((0, 0)))?;
        }
        state("changed")
    }

    fn ttyd(&mut self) -> Res<String> {
        let names = ["mios.ttyd.password", "mios.ttyd.user"];
        if !self.collides {
            return self.credstore(names);
        }
        self.no_record = true;
        if !self.options.check {
            let paths = names.map(|name| host::place(CREDSTORE).join(name));
            if paths.iter().any(|path| fs::symlink_metadata(path).is_ok()) {
                self.stage_restarts()?;
            }
            for path in paths {
                remove(&path)?;
            }
        }
        state(
            "failed (ttyd's own login equals a credential another surface uses -- refused and \
             withdrawn; set a distinct [ttyd].auth_pass in mios.html)",
        )
    }

    fn code_server(&mut self) -> Res<String> {
        let home = path_of(self.data, "var_ide_dir")?;
        let meta = match fs::symlink_metadata(&home) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return state("skipped (no IDE home)");
            }
            meta => meta?,
        };
        if !meta.is_dir() {
            return refuse(format!(
                "refusing {}: a symlink or not a directory",
                home.display()
            ));
        }
        let managed = |line: &&str| {
            let key = line.split(':').next().unwrap_or_default().trim();
            ["auth", "password", "hashed-password"].contains(&key)
        };
        let path = home.join(".config/code-server/config.yaml");
        let open = |create| dir_chain(real_dir(&home)?, &home, &[".config", "code-server"], create);
        let expected = self.ledger.state.managed.get(self.surface);
        let found = as_owner(meta.uid(), meta.gid(), || {
            let config = match open(false)? {
                Some(dir) => read_text_at(&dir, "config.yaml", &path)?,
                None => String::new(),
            };
            let rows: Vec<&str> = config.lines().filter(managed).collect();
            let rows = self
                .ledger
                .managed(self.surface, &self.fp, &rows.join("\n"));
            state(if expected == Some(&rows) {
                "unchanged"
            } else {
                "drift"
            })
        })?;
        if found == "unchanged" || self.options.check {
            return Ok(found);
        }
        let salt = random::<16>()?;
        let hash = crypt::argon2id(self.secret.as_bytes(), &salt, 3, 65536, 4);
        let encode = |raw: &[u8]| base64::prelude::BASE64_STANDARD_NO_PAD.encode(raw);
        let rows = format!(
            "auth: password\nhashed-password: \"$argon2id$v=19$m=65536,t=3,p=4${}${}\"",
            encode(&salt),
            encode(&hash)
        );
        self.stage_restarts()?;
        let done = as_owner(meta.uid(), meta.gid(), || {
            let Some(dir) = open(true)? else {
                return state("drift");
            };
            let config = read_text_at(&dir, "config.yaml", &path)?;
            let mut lines: Vec<&str> = config.lines().filter(|line| !managed(line)).collect();
            lines.push(&rows);
            write_at(&dir, "config.yaml", &(lines.join("\n") + "\n"), 0o600)?;
            state("changed")
        })?;
        let rows = self.ledger.managed(self.surface, &self.fp, &rows);
        self.ledger.state.managed.insert(self.surface.into(), rows);
        self.ledger.save()?;
        Ok(done)
    }

    /// A changed credential runs the bootstrap again. With `verify` an applied one is checked, which re-creates the
    /// admin when the database was recreated: its first-signup seat would be open.
    fn owui(&mut self) -> Res<String> {
        if self.applied && (self.options.check || !self.options.verify) {
            return state("unchanged");
        }
        if self.options.check {
            return state("drift");
        }
        let tool = path_of(self.data, "libexec_dir")?.join("mios-owui-bootstrap-admin");
        if !fs::metadata(&tool).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0) {
            return state("skipped (mios-owui-bootstrap-admin absent)");
        }
        let tool = tool.to_string_lossy();
        let argv = [&*tool, "--verify"];
        let done = run(&argv[..1 + usize::from(self.applied)], "", 180)?;
        match done.code {
            0 if !self.applied => state("changed"),
            0 => {
                if String::from_utf8_lossy(&done.stderr).contains("admin user created") {
                    self.notes.push(
                        "owui: --verify re-created the admin (its database was recreated)".into(),
                    );
                }
                state("unchanged")
            }
            2 => state("failed (no SSOT credential for the Open WebUI admin)"),
            4 => state(
                "failed (no Open WebUI admin matches [identity].email; the admin was left as it is)",
            ),
            5 => {
                self.no_record = true;
                state("skipped (Open WebUI database not ready)")
            }
            code => Ok(format!("failed (mios-owui-bootstrap-admin exit {code})")),
        }
    }

    /// Only an operator-set credential reaches the Linux login, and only where it does not open it already.
    fn shadow(&mut self) -> Res<String> {
        if !self.operator_set {
            self.no_record = true;
            return state("skipped (no operator-set credential: the image's login is kept)");
        }
        if self.applied {
            return state("unchanged");
        }
        let shadow = fs::read(host::place("/etc/shadow")).unwrap_or_default();
        let shadow = String::from_utf8_lossy(&shadow);
        let accepts = |name: &str| {
            let row = shadow.lines().find_map(|line| {
                let mut fields = line.split(':');
                (fields.next() == Some(name)).then(|| fields.next())?
            });
            row.is_some_and(|stored| crypt_accepts(&self.secret, stored))
        };
        let mut need = shadow_targets(&self.user);
        need.retain(|name| !accepts(name));
        if need.is_empty() {
            return state("unchanged");
        }
        if self.options.check {
            return state("drift");
        }
        let hash = sha512_crypt(&self.secret)?;
        for name in need {
            let code = run(&["chpasswd", "-e"], &format!("{name}:{hash}\n"), 60)?.code;
            if code != 0 {
                return Ok(format!("failed (chpasswd exit {code})"));
            }
        }
        state("changed")
    }

    // ------------------------------------------------------------ the forge

    /// Create an absent account, or rotate one this program verified before, over the forge CLI's stdin. An account
    /// that neither takes the credential nor matches the private receipt is left alone.
    fn forge(&mut self) -> Res<String> {
        let Apply {
            check: _,
            verify,
            wait,
            bootstrap: asked,
            ..
        } = self.options;
        if !self.operator_set {
            self.no_record = true;
            return state(if asked {
                "failed (Forgejo bootstrap requires an operator-set credential)"
            } else {
                "skipped (no operator-set credential: the Forgejo admin keeps its own password)"
            });
        }
        let bootstrap = asked || !self.ledger.state.applied.contains_key("forge");
        if self.applied && !verify && !bootstrap {
            return state("unchanged");
        }
        let data = self.data;
        let base = forge_base(data)?;
        let (user, secret) = (self.user.clone(), self.secret.clone());
        let login = Some((user.as_str(), secret.as_str()));
        let patience = text(data, "services.forge.ready_timeout_s")
            .parse()
            .unwrap_or(0);
        let deadline = Instant::now() + Duration::from_secs(if wait { patience } else { 0 });
        let version = format!("{base}/api/v1/version");
        while http("GET", &version, None, None, 5).0 != 200 {
            if Instant::now() >= deadline {
                self.no_record = true;
                return state(if asked {
                    "failed (forge not reachable for bootstrap)"
                } else {
                    "skipped (forge not reachable)"
                });
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        let whoami = format!("{base}/api/v1/user");
        let (mut status, mut who) = http("GET", &whoami, login, None, 10);
        let mut changed = false;
        if status == 401 {
            match forge_account_id(data, &user)? {
                None if !bootstrap => {
                    return state(
                        "failed (Forgejo account missing; explicit bootstrap is required)",
                    );
                }
                None => forge_write_password(data, &user, &secret, true)?,
                Some(id) if self.forge_receipt(&base)? == Some(id) => {
                    forge_write_password(data, &user, &secret, false)?;
                }
                Some(_) => {
                    return state(
                        "failed (Forgejo credential rejected and account provenance is absent \
                         or changed; existing account preserved)",
                    );
                }
            }
            changed = true;
            (status, who) = http("GET", &whoami, login, None, 10);
        }
        let id = who["id"].as_i64().filter(|id| *id > 0);
        let Some(id) = id.filter(|_| {
            status == 200 && same_name(&who["login"], &user) && who["is_admin"] == true
        }) else {
            return Ok(format!(
                "failed (Forgejo configured admin verification failed; HTTP {status})"
            ));
        };
        self.forge_remember(&base, id)?;
        // Tokens an earlier version minted for itself.
        let tokens = format!("{base}/api/v1/users/{}/tokens", quoted(&user));
        let (_, held) = http("GET", &tokens, login, None, 10);
        let mut swept = 0;
        for token in held.as_array().into_iter().flatten() {
            if token["name"]
                .as_str()
                .is_some_and(|n| n.starts_with(TOKEN_PREFIX))
            {
                let url = format!("{tokens}/{}", token["id"]);
                swept += i32::from(matches!(http("DELETE", &url, login, None, 10).0, 200 | 204));
            }
        }
        if swept > 0 {
            self.notes
                .push(format!("forge: revoked {swept} {TOKEN_PREFIX}* token(s)"));
        }
        if bootstrap {
            changed |= self.forge_repo(&base)?;
        }
        state(if changed { "changed" } else { "unchanged" })
    }

    fn forge_receipt_proof(&self, base: &str, storage: &str, id: i64) -> String {
        let account = format!("{base}\0{}\0{storage}", self.user);
        self.ledger
            .fingerprint("forge-account", &account, &id.to_string())
    }

    fn forge_receipt_dir(&self) -> Res<File> {
        let dir = real_dir(&self.ledger.dir)?;
        let meta = dir.metadata()?;
        if meta.uid() != euid() || meta.mode() & 0o077 != 0 {
            return refuse("Forgejo account provenance directory is not private");
        }
        Ok(dir)
    }

    /// The account ID verified before under this address, name and database; None when there was none.
    fn forge_receipt(&self, base: &str) -> Res<Option<i64>> {
        let storage = forge_storage(self.data)?;
        let label = Path::new("Forgejo account provenance");
        let raw = read_at(
            &self.forge_receipt_dir()?,
            "forge-account.json",
            label,
            16384,
            None,
        )?;
        let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
            return Ok(None);
        };
        let held: serde_json::Value = serde_json::from_slice(&raw).unwrap_or_default();
        let id = held["id"].as_i64().filter(|id| *id > 0);
        let valid = id.filter(|id| {
            let proof = self.forge_receipt_proof(base, &storage, *id);
            held["base"] == base
                && held["user"] == *self.user
                && held["storage"] == *storage
                && held["proof"]
                    .as_str()
                    .is_some_and(|have| same_bytes(have.as_bytes(), proof.as_bytes()))
        });
        if valid.is_none() {
            return refuse("Forgejo account provenance does not match this configured account");
        }
        Ok(valid)
    }

    fn forge_remember(&self, base: &str, id: i64) -> Res<()> {
        let storage = forge_storage(self.data)?;
        let proof = self.forge_receipt_proof(base, &storage, id);
        let receipt = serde_json::json!({
            "base": base, "id": id, "proof": proof, "storage": storage, "user": self.user,
        });
        let dir = self.forge_receipt_dir()?;
        write_at(&dir, "forge-account.json", &format!("{receipt}\n"), 0o600)?;
        Ok(())
    }

    /// Whether the initial repository had to be created; an existing one must be this account's and writable.
    fn forge_repo(&mut self, base: &str) -> Res<bool> {
        let name = trimmed(self.data, "services.forge.initial_repo");
        let branch = trimmed(self.data, "services.forge.initial_branch");
        let private = at(self.data, "services.forge.initial_repo_private").and_then(Value::as_bool);
        let Some(private) = private
            .filter(|_| !name.is_empty() && !name.contains(['/', '\\']) && !branch.is_empty())
        else {
            return refuse("MiOS SSOT: Forgejo initial repository/branch/privacy is incomplete");
        };
        let login = Some((self.user.as_str(), self.secret.as_str()));
        let url = format!(
            "{base}/api/v1/repos/{}/{}",
            quoted(&self.user),
            quoted(&name)
        );
        let (mut status, mut repo) = http("GET", &url, login, None, 10);
        let mut created = false;
        if status == 404 {
            let body = serde_json::json!({
                "name": name, "description": "MiOS deployed root (reviewed source history).",
                "private": private, "auto_init": false, "default_branch": branch,
            });
            let all = format!("{base}/api/v1/user/repos");
            status = http("POST", &all, login, Some(&body), 10).0;
            if ![201, 409].contains(&status) {
                return refuse(format!(
                    "Forgejo initial repository creation failed (HTTP {status})"
                ));
            }
            created = status == 201;
            (status, repo) = http("GET", &url, login, None, 10);
        }
        if status != 200
            || !same_name(&repo["name"], &name)
            || !same_name(&repo["owner"]["login"], &self.user)
            || repo["permissions"]["push"] != true
            || repo["archived"] == true
        {
            return refuse(format!(
                "Forgejo initial repository verification failed (HTTP {status})"
            ));
        }
        self.notes.push(format!(
            "forge: initial repository {}",
            if created {
                "created and verified"
            } else {
                "verified; existing content preserved"
            }
        ));
        Ok(created)
    }
}

fn same_name(value: &serde_json::Value, name: &str) -> bool {
    value
        .as_str()
        .is_some_and(|have| have.to_lowercase() == name.to_lowercase())
}

/// Percent-encoded for one URL path segment.
pub(super) fn quoted(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// (status, JSON of a 2xx reply) over loopback, or status 0. No proxy, and no redirect is followed: the login would go
/// with it.
fn http(
    method: &str,
    url: &str,
    login: Option<(&str, &str)>,
    body: Option<&serde_json::Value>,
    seconds: u64,
) -> (u16, serde_json::Value) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(seconds)))
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .proxy(None)
        .build()
        .into();
    let mut request = ureq::http::Request::builder()
        .method(method)
        .uri(url)
        .header("Accept", "application/json");
    if let Some((user, secret)) = login {
        let basic = base64::prelude::BASE64_STANDARD.encode(format!("{user}:{secret}"));
        request = request.header("Authorization", format!("Basic {basic}"));
    }
    let reply = match body {
        None => request.body(()).map(|request| agent.run(request)),
        Some(body) => request
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .map(|request| agent.run(request)),
    };
    let Ok(Ok(mut reply)) = reply else {
        return (0, serde_json::Value::Null);
    };
    let status = reply.status().as_u16();
    let read = reply.body_mut().read_to_vec().unwrap_or_default();
    let json = (200..300)
        .contains(&status)
        .then(|| serde_json::from_slice(&read).ok());
    (status, json.flatten().unwrap_or_default())
}

/// The forge's address, refused unless it is loopback: the admin credential never leaves the host.
fn forge_base(data: &Value) -> Res<String> {
    let ip: Option<std::net::IpAddr> = trimmed(data, "network.loopback").parse().ok();
    let port: Option<u16> = trimmed(data, "ports.forge_http").parse().ok();
    match (ip.filter(|ip| ip.is_loopback()), port.filter(|p| *p > 0)) {
        (Some(ip), Some(port)) => Ok(format!("http://{}", std::net::SocketAddr::new(ip, port))),
        _ => refuse(
            "MiOS SSOT: [network].loopback must be a loopback address and \
             [ports].forge_http a port (forge surface)",
        ),
    }
}

/// `[units].forge` without its suffix, and the named absolute paths of `[services.forge]`.
fn forge_container<const N: usize>(data: &Value, keys: [&str; N]) -> Res<(String, [String; N])> {
    let unit = text(data, "units.forge");
    let name = unit.strip_suffix(".service").unwrap_or_default();
    let paths = keys.map(|key| text(data, &format!("services.forge.{key}")));
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"_.-".contains(&b);
    if !name.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !name.bytes().all(plain)
        || !paths.iter().all(|path| path.starts_with('/'))
    {
        return refuse("MiOS SSOT: Forgejo container/config identity is invalid");
    }
    Ok((name.into(), paths))
}

/// The forge's admin CLI in its container. A secret goes to its stdin, twice as it asks.
pub fn forge_cli(data: &Value, args: &[&str], secret: Option<&str>) -> Res<Finished> {
    let (container, [home, ini]) = forge_container(data, ["home", "app_ini"])?;
    let home = format!("HOME={home}");
    let mut argv = vec!["podman", "exec"];
    if secret.is_some() {
        argv.push("--interactive");
    }
    argv.extend(["-e", &home, "--", &container, "forgejo", "--config", &ini]);
    argv.extend(args);
    let input = secret.map_or(String::new(), |secret| format!("{secret}\n{secret}\n"));
    run(&argv, &input, 60)
}

fn forge_account_id(data: &Value, user: &str) -> Res<Option<i64>> {
    let done = forge_cli(data, &["admin", "user", "list"], None)?;
    if done.code != 0 {
        return refuse("Forgejo account inventory failed; no account was changed");
    }
    let table = output(&done);
    let rows: Vec<Vec<&str>> = table
        .lines()
        .map(|row| row.split_whitespace().collect())
        .collect();
    if !rows.iter().any(|row| row.starts_with(&["ID", "Username"])) {
        return refuse("Forgejo account inventory format was not recognized");
    }
    let mut found = None;
    for row in rows {
        if row.len() < 2 || row[1].to_lowercase() != user.to_lowercase() {
            continue;
        }
        let Some(id) = row[0].parse().ok().filter(|id| *id > 0) else {
            return refuse("Forgejo account identity was not recognized");
        };
        if found.replace(id).is_some() {
            return refuse("Forgejo account identity was ambiguous");
        }
    }
    Ok(found)
}

/// The database file's identity: a recreated database ends what was verified before.
fn forge_storage(data: &Value) -> Res<String> {
    let (container, [path]) = forge_container(data, ["database_path"])?;
    let argv = [
        "podman", "exec", "--", &container, "stat", "-Lc", "%d:%i", &path,
    ];
    let done = run(&argv, "", 30)?;
    let identity = output(&done).trim().to_owned();
    let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    match identity.split_once(':') {
        Some((device, inode))
            if done.code == 0 && number(device) && number(inode) && !inode.starts_with('0') =>
        {
            Ok(identity)
        }
        _ => refuse("Forgejo persistent database identity could not be verified"),
    }
}

fn forge_write_password(data: &Value, user: &str, secret: &str, create: bool) -> Res<()> {
    let action = if create { "create" } else { "change-password" };
    let probe = forge_cli(data, &["admin", "user", action, "--help"], None)?;
    if probe.code != 0 || !output(&probe).contains("--password-stdin") {
        return refuse(
            "Forgejo image lacks verified stdin-password support; no account was changed",
        );
    }
    let mut args = vec!["admin", "user", action, "--username", user];
    args.extend(["--password-stdin", "--must-change-password=false"]);
    let email = trimmed(data, "identity.email");
    if create {
        if email.is_empty() || email.contains(is_control) {
            return refuse("MiOS SSOT: [identity].email is required for Forgejo bootstrap");
        }
        args.extend(["--email", &email, "--admin"]);
    }
    let code = forge_cli(data, &args, Some(secret))?.code;
    if code != 0 {
        // The tool's own words may repeat the rejected input.
        return refuse(format!(
            "Forgejo {action} failed (exit {code}); check password policy and container logs"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- the WSL default account

/// The interactive account a protected /etc/wsl.conf names on WSL, which is the operator's too. A file anyone else may
/// write, a link, a system account or another host gives none.
fn wsl_default_account() -> Option<Account> {
    let release = fs::read_to_string(host::place("/proc/sys/kernel/osrelease")).ok()?;
    if !release.to_lowercase().contains("microsoft") {
        return None;
    }
    let file = open_at(None, host::place("/etc/wsl.conf").to_str()?, FILE, 0).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return None;
    }
    let mut raw = String::new();
    file.take(65537).read_to_string(&mut raw).ok()?;
    if raw.len() > 65536 {
        return None;
    }
    let name = wsl_default_user(&raw)?;
    let found = account(&name)?;
    let shell = found.shell.rsplit('/').next().unwrap_or_default();
    (found.uid >= 1000 && found.home.is_absolute() && !["", "false", "nologin"].contains(&shell))
        .then_some(found)
}

/// `[user] default` of an INI text; a malformed or repeated line, or a value over several lines, gives none.
fn wsl_default_user(ini: &str) -> Option<String> {
    let (mut section, mut found) = (None, None);
    let mut option: Option<(usize, bool)> = None;
    let mut seen = HashSet::new();
    for line in ini.lines() {
        let row = line.trim();
        if row.is_empty() || row.starts_with(['#', ';']) {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        match option {
            Some((depth, true)) if indent > depth => return None,
            Some((depth, false)) if indent > depth => continue,
            _ => {}
        }
        let key = if let Some(name) = row.strip_prefix('[') {
            section = Some(name.split_once(']')?.0);
            option = None;
            String::new()
        } else {
            let (key, value) = row.split_once(['=', ':'])?;
            let key = key.trim().to_lowercase();
            let wanted = (section?, key.as_str()) == ("user", "default");
            if wanted {
                found = Some(value.trim().to_owned());
            }
            option = Some((indent, wanted));
            key
        };
        if !seen.insert((section, key)) {
            return None;
        }
    }
    found.filter(|name| {
        !name.is_empty()
            && !name.contains(|c: char| c.is_whitespace() || c < ' ' || ":/\\".contains(c))
    })
}

fn shadow_targets(user: &str) -> Vec<String> {
    let mut names = vec![user.to_owned()];
    if account(user).is_some() {
        names.extend(wsl_default_account().map(|a| a.name).filter(|n| n != user));
    }
    names
}

// ---------------------------------------------------------------- SSH keys and trust

/// What ssh-keygen says about a public key, or None when it is not one.
fn key_listing(key: &str, label: &str) -> Res<Option<String>> {
    match run(&["ssh-keygen", "-l", "-f", "-"], &format!("{key}\n"), 30) {
        Err(Os(e)) if e.kind() == io::ErrorKind::NotFound => {
            refuse(format!("ssh-keygen is required to validate {label}"))
        }
        done => done.map(|done| (done.code == 0).then(|| output(&done))),
    }
}

fn plain_key(key: &str, label: &str) -> Res<()> {
    let kind = key.split_whitespace().next().unwrap_or_default();
    if kind.is_empty() || key.contains(is_control) || kind.ends_with("-cert-v01@openssh.com") {
        return refuse(format!(
            "{label} must be one plain SSH public key on one line"
        ));
    }
    if key_listing(key, label)?.is_none_or(|listing| listing.contains("-CERT)")) {
        return refuse(format!("{label} is not a plain SSH public key"));
    }
    Ok(())
}

/// `current` with the block between the two markers replaced by `rows` (dropped when there are none) and every other
/// line kept. None when the block has no end, so nothing is guessed.
fn with_block(current: &str, markers: [&str; 2], rows: &[String]) -> Option<String> {
    let (mut kept, mut inside) = (Vec::new(), false);
    for line in current.lines() {
        if line == markers[usize::from(inside)] {
            inside = !inside;
        } else if !inside {
            kept.push(line);
        }
    }
    if inside {
        return None;
    }
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }
    if !rows.is_empty() {
        if !kept.is_empty() {
            kept.push("");
        }
        kept.push(markers[0]);
        kept.extend(rows.iter().map(String::as_str));
        kept.push(markers[1]);
    }
    Some(kept.iter().map(|line| format!("{line}\n")).collect())
}

const KEYS_BLOCK: [&str; 2] = [
    "# >>> mios-credential ssh: managed from [auth].existing_ssh_key (mios.html); edits here are replaced",
    "# <<< mios-credential ssh",
];
const HOSTS_BLOCK: [&str; 2] = [
    "# >>> mios-credential ssh_host_trust: managed from [ssh.host_ca] and [ssh.mesh]; edits here are replaced",
    "# <<< mios-credential ssh_host_trust",
];

/// Authorize the operator tier's SSH keys, and no key another tier carries, for the operator's login and the WSL
/// default one.
fn apply_ssh_keys(data: &Value, taken: &BTreeSet<String>, check: bool) -> Res<String> {
    let mut keys = Vec::new();
    if taken.contains(SSH_KEYS_KEY) {
        keys.extend(
            text(data, SSH_KEYS_KEY)
                .split('\n')
                .map(|line| line.trim().to_owned())
                .filter(|line| !line.is_empty() && !line.starts_with('#')),
        );
    }
    for (index, key) in keys.iter().enumerate() {
        if key_listing(key, "[auth].existing_ssh_key")?.is_none() {
            return refuse(format!(
                "[auth].existing_ssh_key line {} is not an SSH public key \
                 (authorized_keys format); fix it in mios.html",
                index + 1
            ));
        }
    }
    let operator = operator_account(data).map_err(|e| Refused(format!("MiOS SSOT: {e}")))?;
    let alias = wsl_default_account()
        .filter(|a| a.name != operator.name && (&a.home, a.uid) != (&operator.home, operator.uid));
    let mut result = "unchanged";
    for login in std::iter::once(operator).chain(alias) {
        match authorize(&login, &keys, check)?.as_str() {
            "drift" => result = "drift",
            "changed" if result != "drift" => result = "changed",
            _ => {}
        }
    }
    state(result)
}

/// One login's authorized_keys. Root repairs the owner and mode of `.ssh` and the file through open descriptors only;
/// the keys are written with the login's own rights.
fn authorize(login: &Account, keys: &[String], check: bool) -> Res<String> {
    let (home, uid, gid) = (&login.home, login.uid, login.gid);
    let path = home.join(".ssh/authorized_keys");
    if keys.is_empty() && fs::symlink_metadata(home.join(".ssh")).is_err() {
        return state("unchanged");
    }
    let merged = |dir: &Option<File>| -> Res<(String, String)> {
        let current = match dir {
            Some(dir) => read_text_at(dir, "authorized_keys", &path)?,
            None => String::new(),
        };
        let updated = with_block(&current, KEYS_BLOCK, keys).ok_or_else(|| {
            Refused(
                "authorized_keys has a managed block with no end marker; \
                 fix it by hand, nothing was changed"
                    .into(),
            )
        })?;
        Ok((current, updated))
    };
    let top = real_dir(home)?;
    let meta = top.metadata()?;
    if meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return refuse(
            "refusing SSH projection: account home owner/mode needs administrator repair",
        );
    }
    let mut repairs = Vec::new();
    let dir = dir_chain(top, home, &[".ssh"], false)?;
    if let Some(dir) = &dir {
        let file = match open_at(Some(dir), "authorized_keys", FILE, 0) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            file => Some(file?),
        };
        for (held, mode) in [(Some(dir.try_clone()?), 0o700), (file, 0o600)] {
            let Some(held) = held else { continue };
            let meta = held.metadata()?;
            let sound = meta.is_dir() || meta.is_file() && meta.nlink() == 1;
            if !sound || ![0, uid].contains(&meta.uid()) {
                return refuse(
                    "refusing SSH keys: not a regular, singly linked file, or another account's",
                );
            }
            if (meta.uid(), meta.gid(), meta.mode() & 0o7777) != (uid, gid, mode) {
                repairs.push((held, mode));
            }
        }
    }
    let (current, updated) = merged(&dir)?;
    if check {
        return state(if repairs.is_empty() && updated == current {
            "unchanged"
        } else {
            "drift"
        });
    }
    for (held, mode) in &repairs {
        let meta = held.metadata()?;
        if (meta.uid(), meta.gid()) != (uid, gid) {
            std::os::unix::fs::fchown(held, Some(uid), Some(gid))?;
        }
        held.set_permissions(fs::Permissions::from_mode(*mode))?;
    }
    let done = as_owner(uid, gid, || {
        // Opened again: the login may have renamed things meanwhile, and only its own rights apply now.
        let dir = dir_chain(real_dir(home)?, home, &[".ssh"], !updated.is_empty())?;
        let (current, updated) = merged(&dir)?;
        match dir {
            Some(dir) if updated != current => {
                write_at(&dir, "authorized_keys", &updated, 0o600)?;
                state("changed")
            }
            _ => state("unchanged"),
        }
    })?;
    state(if repairs.is_empty() { &done } else { "changed" })
}

fn plain_file_path(path: String, label: &str) -> Res<PathBuf> {
    let name = path.rsplit('/').next().unwrap_or_default();
    if !path.starts_with('/') || ["", ".", ".."].contains(&name) || path.contains(is_control) {
        return refuse(format!("{label} must be an absolute file path"));
    }
    Ok(path.into())
}

/// The text of a regular file, None when absent; anything else in its place is refused.
fn regular_text(path: &Path, label: &str) -> Res<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(meta) if !meta.is_file() => refuse(format!(
            "{label} is not a regular file; nothing was changed"
        )),
        Ok(_) => {
            let mut raw = String::new();
            open_at(None, &path.to_string_lossy(), FILE, 0)?.read_to_string(&mut raw)?;
            Ok(Some(raw))
        }
    }
}

/// `path` holds exactly `want`, 0644; an empty `want` removes it.
fn publish(path: &Path, want: &str) -> io::Result<()> {
    if want.is_empty() {
        return remove(path);
    }
    atomic(path, want, 0o644, None)
}

/// The user CA sshd trusts. It is a system-wide anchor, so only the vendor and host tiers can name it.
fn apply_ssh_ca(data: &Value, check: bool) -> Res<String> {
    let mut want = String::new();
    if at(data, "ssh.ca.enabled") == Some(&Value::Boolean(true)) {
        want = trimmed(data, "ssh.ca.public_key");
        if !want.is_empty() {
            plain_key(&want, "[ssh.ca].public_key")?;
            want.push('\n');
        }
    }
    let label = "[ssh.ca].ca_file";
    let path = plain_file_path(text(data, "ssh.ca.ca_file"), label)?;
    let current = regular_text(&path, label)?;
    if current.as_deref() == Some(want.as_str()).filter(|w| !w.is_empty()) {
        return state("unchanged");
    }
    if check {
        return state("drift");
    }
    publish(&path, &want)?;
    state(if want.is_empty() {
        "changed (no CA trusted)"
    } else {
        "changed"
    })
}

fn first_text(data: &Value, keys: &[&str], otherwise: &str) -> String {
    let found = keys.iter().map(|key| trimmed(data, key));
    found
        .chain([otherwise.to_owned()])
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn known_hosts_rows(data: &Value) -> Res<Vec<String>> {
    let bad = |pattern: &str| {
        pattern.is_empty() || pattern.contains(|c: char| c.is_whitespace() || is_control(c))
    };
    let mut rows = Vec::new();
    let authority = trimmed(data, "ssh.host_ca.public_key");
    if at(data, "ssh.host_ca.enabled") == Some(&Value::Boolean(true)) && !authority.is_empty() {
        plain_key(&authority, "[ssh.host_ca].public_key")?;
        let patterns = or(text(data, "ssh.host_ca.hostname_glob"), "*");
        let patterns = patterns.trim();
        if bad(patterns) {
            return refuse("[ssh.host_ca].hostname_glob must be a non-empty host pattern");
        }
        rows.push(format!("@cert-authority {patterns} {authority}"));
    }
    let hosts = match at(data, "ssh.mesh.hosts") {
        None => &[],
        Some(Value::Array(hosts)) => hosts.as_slice(),
        Some(_) => return refuse("[ssh.mesh].hosts must be an array of tables"),
    };
    for (index, host) in hosts.iter().enumerate() {
        let label = format!("[ssh.mesh].hosts[{index}]");
        if !host.is_table() {
            return refuse(format!("{label} must be a table"));
        }
        let mut patterns: Vec<String> = match host.get("patterns") {
            Some(Value::Array(rows)) => {
                rows.iter().map(|v| scalar(Some(v)).trim().into()).collect()
            }
            Some(Value::String(text)) => text.split(',').map(|p| p.trim().into()).collect(),
            _ => return refuse(format!("{label}.patterns must be a string or list")),
        };
        if patterns.is_empty() || patterns.iter().any(|p| bad(p)) {
            return refuse(format!("{label}.patterns contains an invalid pattern"));
        }
        let port = host.get("port").map(Value::as_integer);
        match port {
            None | Some(Some(22)) => {}
            Some(Some(port @ 1..=65535)) => {
                for pattern in patterns.iter_mut().filter(|p| !p.starts_with('[')) {
                    *pattern = format!("[{pattern}]:{port}");
                }
            }
            _ => return refuse(format!("{label}.port must be a valid TCP port")),
        }
        let key = trimmed(host, "public_key");
        plain_key(&key, &format!("{label}.public_key"))?;
        rows.push(format!("{} {key}", patterns.join(",")));
    }
    Ok(rows)
}

/// The mesh's host keys in the system known_hosts file, and the client drop-in that makes ssh insist on them.
fn apply_ssh_host_trust(data: &Value, check: bool) -> Res<String> {
    let labels = [
        "[ssh.mesh].known_hosts_file",
        "[ssh.mesh].ssh_config_dropin",
    ];
    let known_hosts = first_text(
        data,
        &[
            "ssh.mesh.known_hosts_file",
            "ssh.host_ca.known_hosts_file",
            "terminal.sessions.known_hosts_file",
        ],
        "/etc/ssh/ssh_known_hosts",
    );
    let known_hosts = plain_file_path(known_hosts, labels[0])?;
    let dropin = first_text(
        data,
        &[
            "ssh.mesh.ssh_config_dropin",
            "ssh.host_ca.ssh_config_dropin",
        ],
        "/etc/ssh/ssh_config.d/40-mios-mesh.conf",
    );
    let dropin = plain_file_path(dropin, labels[1])?;
    let rows = known_hosts_rows(data)?;
    let have = [
        regular_text(&known_hosts, labels[0])?.unwrap_or_default(),
        regular_text(&dropin, labels[1])?.unwrap_or_default(),
    ];
    let Some(hosts) = with_block(&have[0], HOSTS_BLOCK, &rows) else {
        return refuse(
            "unterminated mios-credential block in ssh_known_hosts; nothing was changed",
        );
    };
    let config = if rows.is_empty() {
        String::new()
    } else {
        format!(
            "# Generated by mios-credential apply ssh_host_trust: global mesh host-key trust.\n\
             Host *\n    GlobalKnownHostsFile {}\n    StrictHostKeyChecking yes\n",
            known_hosts.display()
        )
    };
    let want = [hosts, config];
    if have == want {
        return state("unchanged");
    }
    if check {
        return state("drift");
    }
    for ((path, have), want) in [&known_hosts, &dropin].into_iter().zip(&have).zip(&want) {
        if have != want {
            make_dir(path.parent().unwrap_or(Path::new("/")), 0o755)?;
            publish(path, want)?;
        }
    }
    state(if rows.is_empty() {
        "changed (no mesh host trust)"
    } else {
        "changed"
    })
}

/// One code app per person for all machines: the Portal, which alone reads them there, copies the secrets from the shared
/// login database into its store, and PAM's code files are written from that. No PAM stack is touched, and a machine
/// that cannot reach the database keeps the codes it has.
fn apply_second_factor(data: &Value, check: bool) -> Res<String> {
    let s = sign_in::settings(data)?;
    if s.mode == "off" || !s.methods.contains(&"totp") {
        return state(
            "unchanged (no code factor: [security.sign_in].mode is off or totp is not a method)",
        );
    }
    let mut told = "";
    if !check {
        let answer = sign_in::ask_portal(
            &host::place(sign_in::SOCKET),
            "/portal/sign-in/second-factor",
            &[("sync", "1")],
            Duration::from_secs(10),
        );
        if ["", "unavailable"].contains(&answer.as_str()) {
            told = "; the login database does not answer: this machine keeps the code apps it has";
        } else if answer != "local" && !answer.starts_with("synced ") {
            return refuse(format!("the Portal: {answer}"));
        }
    }
    let store = host::place(sign_in::STORE_DIR);
    let changed = sign_in::render_codes(&s, &host::place("/"), check, &store)? > 0;
    Ok(match (changed, check) {
        (true, true) => "drift".into(),
        (true, false) => format!("changed{told}"),
        (false, _) => format!("unchanged{told}"),
    })
}

// ---------------------------------------------------------------- the whole run

/// `[security.credential_apply].surfaces`: what `apply --all` reconciles.
pub fn enabled_surfaces(data: &Value) -> Res<Vec<String>> {
    let raw = list(data, "security.credential_apply.surfaces");
    if raw.is_empty() {
        return Err(missing("security.credential_apply.surfaces", ""));
    }
    let known = |name: &str| SURFACES.contains(&name) || KEY_SURFACES.contains(&name);
    let unknown: Vec<String> = raw
        .iter()
        .filter(|v| !v.as_str().is_some_and(known))
        .map(|v| scalar(Some(v)))
        .collect();
    if !unknown.is_empty() {
        return refuse(format!(
            "[security.credential_apply].surfaces names unknown surface(s): {}",
            unknown.join(", ")
        ));
    }
    Ok(strings(data, "security.credential_apply.surfaces"))
}

/// Reconcile each surface to its credential, logging its name and state only. Returns 1 on a failure or, with `check`,
/// on drift. A credential that failed is tried again only after `[security.credential_apply].retry_backoff_s`,
/// doubling. A surface that last received the operator's credential is never moved back to a vendor/host default: the
/// whole run is refused with nothing written.
pub fn apply(
    surfaces: &[String],
    operator: &Operator,
    options: Apply,
    log: &dyn Fn(&str),
) -> Res<i32> {
    let Operator { data, taken, .. } = operator;
    let enabled = enabled_surfaces(data)?;
    let seconds = |key: &str| {
        let key = format!("security.credential_apply.{key}");
        text(data, &key).parse().unwrap_or(0.0)
    };
    let wait = Wait {
        first: seconds("retry_backoff_s"),
        most: seconds("retry_backoff_max_s"),
    };
    let is_login = |name: &String| SURFACES.contains(&name.as_str()) && enabled.contains(name);
    let mut ledger = None;
    if surfaces.iter().any(is_login) {
        let dir = path_of(data, "var_credential_apply_dir")?;
        let held = Ledger::open(dir, options.check)?;
        let mut downgraded = Vec::new();
        for name in surfaces.iter().filter(|n| is_login(n) && *n != OWN_LOGIN) {
            // One that does not resolve is reported by its own pass below.
            let (Ok(login), Ok(user)) = (surface_password(name, data), surface_user(name, data))
            else {
                continue;
            };
            let fp = held.fingerprint(name, &user, &login.value);
            if held.state.operator_set.get(name) == Some(&true)
                && !operator_set(&login.tier, taken)
                && !held.same(name, &fp)
            {
                downgraded.push(name.as_str());
            }
        }
        if !downgraded.is_empty() {
            return refuse(format!(
                "refusing to move {} from the operator's credential back to \
                 the vendor/host default (the operator tier no longer sets one): set a credential \
                 in mios.html; nothing was changed",
                downgraded.join(", ")
            ));
        }
        ledger = Some(held);
    }
    let mut code = 0;
    for name in surfaces {
        if !enabled.contains(name) {
            log(&format!(
                "{name}: skipped (not in [security.credential_apply].surfaces)"
            ));
            continue;
        }
        let done = match (name.as_str(), &mut ledger) {
            ("ssh", _) => apply_ssh_keys(data, taken, options.check),
            ("ssh_ca", _) => apply_ssh_ca(data, options.check),
            ("ssh_host_trust", _) => apply_ssh_host_trust(data, options.check),
            ("second_factor", _) => apply_second_factor(data, options.check),
            (_, Some(ledger)) => match apply_login(name, operator, options, wait, ledger, log) {
                Ok(sound) => {
                    code |= i32::from(!sound);
                    continue;
                }
                Err(error) => Err(error),
            },
            (_, None) => continue,
        };
        let done = done.unwrap_or_else(|error| format!("failed ({error})"));
        code |= i32::from(done.starts_with("failed") || done == "drift");
        log(&format!("{name}: {done}"));
    }
    Ok(code)
}

/// One password surface. False when it failed, drifted or still owes a restart.
fn apply_login(
    surface: &str,
    operator: &Operator,
    options: Apply,
    wait: Wait,
    ledger: &mut Ledger,
    log: &dyn Fn(&str),
) -> Res<bool> {
    let Operator { data, taken, .. } = operator;
    let mut login = ledger.login(surface, data)?;
    let user = surface_user(surface, data)?;
    let mut collides = false;
    if surface == OWN_LOGIN {
        if login.value.is_empty() {
            login.value = ledger.own_secret(surface)?;
        }
        let mut shared = published_defaults("shadow");
        shared.insert(text(data, "identity.default_password"));
        if taken.contains("identity.default_password") {
            shared.insert(text(&vendor_host_view()?, "identity.default_password"));
        }
        for other in SURFACES.iter().filter(|other| **other != OWN_LOGIN) {
            shared.extend(surface_password(other, data).map(|login| login.value));
        }
        collides = !login.value.is_empty() && shared.contains(&login.value);
    }
    let targets = if surface == "shadow" {
        shadow_targets(&user).join(",")
    } else {
        user.clone()
    };
    let fp = ledger.fingerprint(surface, &targets, &login.value);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let due = ledger.due(surface, &fp);
    if due > now && !options.check {
        log(&format!(
            "{surface}: failed (this value failed before; retried after {} s)",
            (due - now) as u64
        ));
        return Ok(false);
    }
    let units: &[&str] = match surface {
        "portal" => &["units.agent_pipe"],
        "code_server" => &["units.code_server"],
        "ttyd" => &["units.ttyd_bash", "units.ttyd_powershell"],
        _ => &[],
    };
    let mut job = Job {
        data,
        options,
        surface,
        user,
        applied: ledger.same(surface, &fp),
        operator_set: operator_set(&login.tier, taken),
        collides,
        units: units
            .iter()
            .map(|key| trimmed(data, key))
            .filter(|unit| !unit.is_empty())
            .collect(),
        restarted: Vec::new(),
        notes: Vec::new(),
        no_record: false,
        secret: login.value,
        fp,
        ledger,
    };
    let done = if job.secret.is_empty() {
        "drift".into() // A check before the first run generated it.
    } else if options.check && surface == "forge" {
        let settled = job.applied || !job.operator_set;
        if settled { "unchanged" } else { "drift" }.into()
    } else {
        job.apply()?
    };
    let settled = done == "changed" || done == "unchanged";
    if settled || collides {
        job.retry_restarts()?;
    }
    let failed = done.starts_with("failed");
    let mut sound = !failed && done != "drift";
    if !job.ledger.pending(surface).is_empty() {
        let why = match (options.check, options.no_restart) {
            (true, _) => "consumer activation pending (--check; no change)",
            (false, false) => {
                "files prepared; consumer activation pending (restart enqueue will be retried)"
            }
            (false, true) => {
                "files prepared; consumer activation pending (--no-restart; active sessions kept)"
            }
        };
        job.notes.push(format!("{surface}: {why}"));
        if options.check || !options.no_restart {
            job.no_record = true;
            sound = false;
        }
    }
    if !options.check && !job.no_record {
        let written = if settled {
            job.ledger.record(surface, &job.fp, job.operator_set)
        } else if failed {
            job.ledger.record_failure(surface, &job.fp, now, wait)
        } else {
            Ok(())
        };
        if let Err(error) = written {
            // For example a unit whose sandbox keeps the ledger read-only.
            job.notes.push(format!(
                "{surface}: the ledger was not written ({error}); \
                 the next run applies this surface again"
            ));
            sound = false;
        }
    }
    let mut line = format!("{surface}: {done}");
    if login.shadowed {
        line += &format!("; shadowed: {} masks the operator tier", login.tier);
    }
    if !job.restarted.is_empty() {
        line += &format!("; restart queued: {}", job.restarted.join(" "));
    }
    log(&line);
    job.notes.iter().for_each(|note| log(note));
    Ok(sound)
}

/// What `mios-credential show` prints: the login name and where its secret comes from. Only a generated secret is ever
/// shown, and only with `reveal`.
pub fn login_report(surface: &str, data: &Value, reveal: bool) -> Res<Vec<String>> {
    if !GENERATED_FOR_DEFAULT.contains(&surface) {
        return refuse(format!(
            "show reports {}, not '{surface}'",
            GENERATED_FOR_DEFAULT.join(", ")
        ));
    }
    let ledger = Ledger::open(path_of(data, "var_credential_apply_dir")?, true)?;
    let login = ledger.login(surface, data)?;
    let mut lines = vec![format!("user: {}", surface_user(surface, data)?)];
    if login.tier != OWN_GENERATED {
        lines.push(format!(
            "source: the operator credential ({}), your mios.html login",
            login.tier
        ));
    } else if login.value.is_empty() {
        lines.push(format!(
            "source: a generated login, not made yet (`mios-credential apply {surface}` makes it)"
        ));
    } else {
        lines.push(format!(
            "source: a generated login, kept 0600 root in {}",
            ledger.secret_path(surface).display()
        ));
        lines.push(if reveal {
            format!("password: {}", login.value)
        } else {
            "password: not shown (add --reveal)".into()
        });
    }
    Ok(lines)
}

// ---------------------------------------------------------------- copies earlier versions left behind

enum Origin {
    Clean,
    /// Userinfo of another host or user, such as an operator's own token.
    Foreign,
    /// An '@' that is not clearly the end of userinfo.
    Unplaced,
    Stripped(String),
}

/// Judge a remote URL. Only the forge admin's own userinfo at one of `hosts` is stripped, matched from its last
/// `@host:port/` first, because a raw password may hold '/', '@' or ':'.
fn strip_userinfo(url: &str, user: &str, hosts: &[String]) -> Origin {
    let Some((scheme @ ("http" | "https"), rest)) = url.split_once("://") else {
        return Origin::Clean;
    };
    if !rest.contains('@') {
        return Origin::Clean;
    }
    if !user.is_empty() && rest.starts_with(&format!("{user}:")) {
        if let Some(cut) = hosts
            .iter()
            .find_map(|host| rest.rfind(&format!("@{host}/")))
        {
            return Origin::Stripped(format!("{scheme}://{}", &rest[cut + 1..]));
        }
    }
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let Some((info, host)) = authority.rsplit_once('@') else {
        return Origin::Unplaced;
    };
    // Brackets belong around an IPv6 host; any other one is part of a raw password.
    if authority.contains('[') != authority.contains(']')
        || authority.contains('[') && !host.starts_with('[')
    {
        return Origin::Unplaced;
    }
    let port = host
        .rsplit(']')
        .next()
        .and_then(|tail| tail.split_once(':'));
    if port.is_some_and(|(_, port)| !port.is_empty() && port.parse::<u16>().is_err()) {
        return Origin::Unplaced;
    }
    let host = host.to_lowercase().replace(['[', ']'], "");
    if user.is_empty() || !hosts.contains(&host) || info.split(':').next() != Some(user) {
        return Origin::Foreign;
    }
    let clean = &rest[info.len() + 1..];
    if clean
        .split('/')
        .next()
        .is_some_and(|start| start.contains('@'))
    {
        return Origin::Unplaced;
    }
    Origin::Stripped(format!("{scheme}://{clean}"))
}

/// Remove the credential copies older code left: a stale line in secrets.env and the forge login in the deployed
/// root's origin URL. Log lines name what was removed, never a value.
pub fn scrub_leftovers(data: &Value, log: &dyn Fn(&str), check: bool) -> Res<()> {
    let verb = if check { "would remove" } else { "removed" };
    let path = secrets_env_path(data)?;
    if let Ok(mut file) = open_at(None, &path.to_string_lossy(), FILE, 0) {
        let meta = file.metadata()?;
        let mut raw = Vec::new();
        if meta.is_file() && meta.uid() == 0 && meta.mode() & 0o7777 == 0o600 {
            file.read_to_end(&mut raw)?;
        }
        let held = String::from_utf8_lossy(&raw);
        let stale = format!("{STALE_SECRET}=");
        let keep: String = held
            .split_inclusive('\n')
            .filter(|line| !line.trim_start().starts_with(&stale))
            .collect();
        if keep.len() != held.len() {
            let written = if check {
                Ok(())
            } else {
                atomic(&path, &keep, 0o600, Some((0, 0)))
            };
            let path = path.display();
            log(&match written {
                Ok(()) => format!("scrub: {verb} the stale {STALE_SECRET} from {path}"),
                Err(error) => format!(
                    "scrub: could not remove the stale {STALE_SECRET} from {path} \
                     ({error}); retried on the next run"
                ),
            });
        }
    }
    let root = host::place(ROOT_REPO);
    let shown = root.to_string_lossy();
    if !root.join(".git").is_dir() {
        return Ok(());
    }
    let origin = ["git", "-C", &shown, "remote", "get-url", "origin"];
    let Ok(done) = run(&origin, "", 60) else {
        return Ok(());
    };
    let port = trimmed(data, "ports.forge_http");
    let hosts: Vec<String> = [trimmed(data, "network.loopback"), "localhost".into()]
        .into_iter()
        .filter(|host| !host.is_empty() && !port.is_empty())
        .map(|host| format!("{host}:{port}"))
        .collect();
    let url = if done.code == 0 {
        output(&done)
    } else {
        String::new()
    };
    match strip_userinfo(url.trim(), &trimmed(data, "identity.username"), &hosts) {
        Origin::Clean => {}
        Origin::Unplaced => log(&format!(
            "scrub: the origin URL of {shown} carries an '@' this scrub cannot place -- it may \
             still hold a password: check it with `git -C / remote get-url origin`"
        )),
        Origin::Foreign => log(&format!(
            "scrub: the origin URL of {shown} carries userinfo for a host or user that is not \
             this Forgejo's admin -- left as it is (not ours to remove)"
        )),
        Origin::Stripped(clean) => {
            let set = ["git", "-C", &shown, "remote", "set-url", "origin", &clean];
            let done = check || run(&set, "", 60).is_ok_and(|done| done.code == 0);
            log(&if done {
                format!("scrub: {verb} userinfo from the origin URL of {shown}")
            } else {
                format!(
                    "scrub: could not remove userinfo from the origin URL of {shown}; \
                     retried on the next run"
                )
            });
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the Portal's inbox

/// A value as a request writes it: JSON text, which TOML reads back.
fn rendered(value: &Value) -> String {
    match value {
        Value::Array(rows) => {
            let rows: Vec<String> = rows.iter().map(rendered).collect();
            format!("[{}]", rows.join(", "))
        }
        Value::String(text) => Json::Str(text.clone()).dumps(false, false),
        other => scalar(Some(other)),
    }
}

/// The rows of a request and their MAC under the credential the Portal accepts, which proves the login without the
/// credential being written.
fn signed(updates: &BTreeMap<String, Value>, credential: &str) -> (String, String) {
    let rows: Vec<String> = updates
        .iter()
        .map(|(key, value)| format!("{key} = {}", rendered(value)))
        .collect();
    let rows = rows.join("\n");
    let mac = hmac_hex(credential.as_bytes(), &rows);
    (rows, mac)
}

/// Queue a Portal save of `[security.operator_tier]` keys for root, renamed into place under a name nobody can guess.
/// `proof` is the credential the Portal session logged in with. Returns the name.
pub fn inbox_submit(data: &Value, updates: &BTreeMap<String, Value>, proof: &str) -> Res<String> {
    if proof.is_empty() {
        return refuse(
            "a credential save needs a Portal login (no proof of the current credential)",
        );
    }
    let inbox = path_of(data, "run_credential_inbox_dir")?;
    let (rows, mac) = signed(updates, proof);
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let unique: String = random::<16>()?.iter().map(|b| format!("{b:02x}")).collect();
    let name = format!("{}-{unique}.toml", since.unwrap_or_default().as_nanos());
    // O_PATH: the Portal's account may create files in the inbox but not list it.
    let flags = libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW;
    let request = format!("{rows}\n{INBOX_PROOF} = \"{mac}\"\n");
    open_at(None, &inbox.to_string_lossy(), flags, 0)
        .and_then(|dir| write_at(&dir, &name, request.trim_start(), 0o600))
        .map_err(|e| Refused(format!("the credential inbox is not writable ({e})")))?;
    Ok(name)
}

/// Whether the request's MAC covers every row it carries under the credential the Portal accepts now: a process that
/// can write the inbox cannot change a login it does not hold.
fn inbox_proved(request: &Value) -> bool {
    let want = host::place(CREDSTORE).join("mios.portal.password");
    let want = fs::read_to_string(want).unwrap_or_default();
    let mut rows = BTreeMap::new();
    leaves(request, "", &mut rows);
    let Some(Value::String(proof)) = rows.remove(INBOX_PROOF) else {
        return false;
    };
    !want.is_empty() && same_bytes(proof.as_bytes(), signed(&rows, &want).1.as_bytes())
}

fn mtime_ns(meta: &fs::Metadata) -> i64 {
    meta.mtime() * 1_000_000_000 + meta.mtime_nsec()
}

/// `text` with each dotted key set. The result must read back as `text` plus the updates and nothing else.
fn upsert(text: &str, updates: &BTreeMap<String, Value>) -> Res<String> {
    let parsed = (
        text.parse::<toml_edit::DocumentMut>(),
        text.parse::<toml::Table>(),
    );
    let (Ok(mut document), Ok(want)) = parsed else {
        return refuse("the operator tier does not parse; the Portal save was not merged");
    };
    let mut want = Value::Table(want);
    for (dotted, value) in updates {
        let (tables, key) = dotted.rsplit_once('.').unwrap_or(("", dotted));
        let mut node = Some(document.as_table_mut());
        for part in tables.split('.').filter(|part| !part.is_empty()) {
            node = node.and_then(|table| {
                let entry = table.entry(part).or_insert_with(|| {
                    let mut made = toml_edit::Table::new();
                    made.set_implicit(true); // Its header is written only when it holds a key.
                    toml_edit::Item::Table(made)
                });
                entry.as_table_mut() // An inline table is refused below.
            });
        }
        let new = rendered(value).parse::<toml_edit::Value>();
        if let (Some(table), Ok(new)) = (node, new) {
            table.insert(key, toml_edit::value(new));
        }
        set(&mut want, dotted, value.clone());
    }
    let out = document.to_string();
    // A plain value where a table belongs takes no key, so the save must not count as merged.
    let held = updates.iter().all(|(key, v)| at(&want, key) == Some(v));
    if !held || out.parse::<toml::Table>().map(Value::Table).ok() != Some(want) {
        return refuse(
            "the operator tier's layout cannot be edited safely; the Portal save was not merged",
        );
    }
    Ok(out)
}

/// Write `updates` into the operator's own mios.toml, run with the operator's rights. Returns the new mtime.
fn merge_save(files: &OperatorFiles, updates: &BTreeMap<String, Value>) -> Res<String> {
    let config = files.file.parent().unwrap_or(Path::new("/"));
    let home = config.ancestors().nth(2).unwrap_or(Path::new("/"));
    let parts = config
        .strip_prefix(home)
        .unwrap_or(config)
        .to_string_lossy();
    let parts: Vec<&str> = parts.split('/').collect();
    let name = files.file.file_name().unwrap_or_default().to_string_lossy();
    let Some(dir) = dir_chain(real_dir(home)?, home, &parts, true)? else {
        return refuse(format!("{}: absent", config.display()));
    };
    // A drop-in wins over this file. A save it would hide is refused, not acknowledged.
    let mut dropins = Value::Table(Default::default());
    let held = if files.dropins.parent() == Some(config) {
        let below = files
            .dropins
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        dir_chain(dir.try_clone()?, config, &[&below], false)?
    } else if files.dropins.exists() {
        Some(real_dir(&files.dropins)?)
    } else {
        None
    };
    if let Some(held) = held {
        for name in fragments(&proc_path(&held))? {
            let path = files.dropins.join(&name);
            if let Some(raw) = read_at(&held, &name, &path, TIER_MAX_BYTES, None)? {
                merge::deep_merge(&mut dropins, parse_layer(&raw, &path)?);
            }
        }
    }
    let hidden: Vec<&str> = updates
        .iter()
        .filter(|(key, value)| at(&dropins, key).is_some_and(|over| over != *value))
        .map(|(key, _)| key.as_str())
        .collect();
    if !hidden.is_empty() {
        return refuse(format!(
            "the Portal save is shadowed by the operator's mios.d for {}; nothing merged",
            hidden.join(", ")
        ));
    }
    let raw = read_at(&dir, &name, &files.file, TIER_MAX_BYTES, None)?.unwrap_or_default();
    let current = String::from_utf8(raw)
        .map_err(|_| Refused("the operator tier does not parse; nothing merged".into()))?;
    write_at(&dir, &name, &upsert(&current, updates)?, 0o600)?;
    let written = open_at(Some(&dir), &name, FILE, 0)?.metadata()?;
    Ok(mtime_ns(&written).to_string())
}

/// Merge each queued Portal save into the operator's tier, oldest first and with the operator's rights. A request must
/// prove the Portal's current credential and gives only `[security.operator_tier]` keys. It is removed once merged or
/// refused; one that could not be written stays queued with every later one, so saves land in order. Returns the count.
pub fn ingest_inbox(data: &Value, log: &dyn Fn(&str), check: bool) -> Res<usize> {
    let inbox = path_of(data, "run_credential_inbox_dir")?;
    let entries = match fs::read_dir(&inbox) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            log(&format!(
                "inbox: {} cannot be listed ({e}); no Portal save merged this run",
                inbox.display()
            ));
            return Ok(0);
        }
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".toml"))
        .collect();
    names.sort();
    if names.is_empty() {
        return Ok(0);
    }
    if check {
        log(&format!(
            "inbox: {} queued Portal save(s) not merged (--check)",
            names.len()
        ));
        return Ok(0);
    }
    let files = operator_files(data)
        .map_err(|e| Refused(format!("MiOS SSOT: operator tier unresolved: {e}")))?;
    let (uid, gid) = match &files.operator {
        Some(operator) => (operator.uid, operator.gid),
        None => {
            let anchor = files.file.ancestors().nth(2).unwrap_or(Path::new("/"));
            let anchor = if anchor.is_dir() {
                anchor
            } else {
                anchor.parent().unwrap_or(anchor)
            };
            let meta = fs::metadata(anchor)?;
            (meta.uid(), meta.gid())
        }
    };
    // A save queued before a hand edit loses to it. The mark holds the mtime our own merge left, which is none.
    let mark = path_of(data, "var_credential_apply_dir")?.join("inbox.mtime");
    let edited = fs::symlink_metadata(&files.file).map_or(0, |meta| mtime_ns(&meta));
    let ours = fs::read_to_string(&mark).is_ok_and(|text| text.trim() == edited.to_string());
    let edited = if ours { 0 } else { edited };
    let mut merged = 0;
    for name in names {
        let path = inbox.join(&name);
        let updates = match inbox_request(data, &path, edited) {
            Ok(updates) => updates,
            Err(why) => {
                log(&format!("inbox: {name}: {why}"));
                drop_entry(&path, &name, log);
                continue;
            }
        };
        let left = match as_owner(uid, gid, || merge_save(&files, &updates)) {
            Ok(left) => left,
            Err(error) => {
                log(&format!(
                    "inbox: {name}: not merged ({error}); \
                     it and every later request stay queued for the next run"
                ));
                break;
            }
        };
        if let Err(error) = atomic(&mark, &left, 0o600, None) {
            log(&format!(
                "inbox: the merge's mtime mark was not written ({error}); a later save may be \
                 taken for one older than a hand edit"
            ));
        }
        drop_entry(&path, &name, log);
        merged += 1;
        let keys: Vec<&str> = updates.keys().map(String::as_str).collect();
        log(&format!(
            "inbox: {name}: merged {} into the operator tier",
            keys.join(", ")
        ));
    }
    Ok(merged)
}

/// What one queued request may change, or why it is dropped.
fn inbox_request(
    data: &Value,
    path: &Path,
    edited: i64,
) -> Result<BTreeMap<String, Value>, String> {
    let entry = || -> Option<(Vec<u8>, i64)> {
        let file = open_at(None, path.to_str()?, FILE, 0).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.nlink() != 1 {
            return None;
        }
        let mut raw = Vec::new();
        file.take(INBOX_MAX_BYTES + 1).read_to_end(&mut raw).ok()?;
        (raw.len() as u64 <= INBOX_MAX_BYTES).then_some((raw, mtime_ns(&meta)))
    };
    let (raw, queued) = entry().ok_or(format!(
        "refused (a symlink, or not a regular file of at most {INBOX_MAX_BYTES} bytes)"
    ))?;
    let request: toml::Table = std::str::from_utf8(&raw)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or("refused (does not parse as TOML)")?;
    let request = Value::Table(request);
    if !inbox_proved(&request) {
        return Err("refused (no proof of the Portal's current credential)".into());
    }
    if queued < edited {
        return Err(
            "dropped (queued before the operator tier was last edited by hand; \
             that newer edit wins)"
                .into(),
        );
    }
    let mut updates = BTreeMap::new();
    let toggles = strings(data, "security.operator_tier.toggles");
    let toggles = toggles.iter().flat_map(|p| expand_toggle(data, p));
    let values = strings(data, "security.operator_tier.values").into_iter();
    for (key, toggle) in values.map(|k| (k, false)).chain(toggles.map(|k| (k, true))) {
        match at(&request, &key) {
            Some(value @ Value::Boolean(_)) if toggle => updates.insert(key, value.clone()),
            Some(value @ Value::String(text))
                if !toggle && !text.is_empty() && !text.contains(is_control) =>
            {
                updates.insert(key, value.clone())
            }
            _ => None,
        };
    }
    if updates.is_empty() {
        return Err("nothing an operator-tier save may carry".into());
    }
    Ok(updates)
}

/// Remove the entry itself; a link's target is never touched.
fn drop_entry(path: &Path, name: &str, log: &dyn Fn(&str)) {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()) {
        if fs::remove_dir(path).is_err() {
            log(&format!(
                "inbox: {name}: a non-empty directory -- left for root to remove"
            ));
        }
    } else {
        let _ = fs::remove_file(path);
    }
}

/// The lock one `apply` holds, until the file is dropped, across the inbox and every surface. A second caller waits.
pub fn apply_lock(data: &Value) -> Res<File> {
    let dir = path_of(data, "var_credential_apply_dir")?;
    make_dir(&dir, 0o700)?;
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW;
    let file = open_at(None, &dir.join("lock").to_string_lossy(), flags, 0o600)?;
    file.lock()?;
    Ok(file)
}

/// Publish each `[security.operator_tier]` toggle as root resolves it (0644, booleans only) for the Portal, whose own
/// account never reads the operator tier.
pub fn publish_operator_toggles(data: &Value, log: &dyn Fn(&str)) {
    let view: BTreeMap<String, Json> = strings(data, "security.operator_tier.toggles")
        .iter()
        .flat_map(|pattern| expand_toggle(data, pattern))
        .filter_map(|key| {
            let flag = at(data, &key)?.as_bool()?;
            Some((key, Json::Bool(flag)))
        })
        .collect();
    let content = Json::Dict(view.into_iter().collect()).dumps(false, true) + "\n";
    let write = || -> Res<()> {
        let path = path_of(data, "run_operator_toggles")?;
        if fs::read_to_string(&path).is_ok_and(|have| have == content) {
            return Ok(());
        }
        make_dir(path.parent().unwrap_or(Path::new("/")), 0o755)?;
        Ok(atomic(&path, &content, 0o644, None)?)
    };
    if let Err(error) = write() {
        log(&format!(
            "toggles: the Portal's view of the operator toggles was not published ({error})"
        ));
    }
}

/// The password hashes of the systems MiOS signs into. No crate for them is in this crate's dependencies, and a static
/// binary cannot load the system's libcrypt.
mod crypt {
    use super::hmac;
    use sha2::{Digest, Sha256, Sha512};

    pub const ITOA64: &[u8; 64] =
        b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    /// crypt(3)'s base 64: groups of three bytes, low bits first.
    fn encode64(bytes: &[u8], out: &mut String) {
        for group in bytes.chunks(3) {
            let word = group
                .iter()
                .rev()
                .fold(0, |word, b| word << 8 | u32::from(*b));
            for index in 0..=group.len() {
                out.push(ITOA64[(word >> (6 * index) & 63) as usize] as char);
            }
        }
    }

    fn decode64(text: &str) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        for group in text.as_bytes().chunks(4) {
            let mut word = 0;
            for (index, c) in group.iter().enumerate() {
                word |= (ITOA64.iter().position(|have| have == c)? as u32) << (6 * index);
            }
            out.extend(&word.to_le_bytes()[..group.len() * 6 / 8]);
        }
        Some(out)
    }

    /// `$6$`: glibc's sha512-crypt.
    pub fn sha512(secret: &str, salt: &str, rounds: Option<u64>) -> String {
        let (key, salt) = (secret.as_bytes(), &salt[..salt.floor_char_boundary(16)]);
        let repeat = |digest: &[u8], length: usize| -> Vec<u8> {
            digest.iter().copied().cycle().take(length).collect()
        };
        let alternate = Sha512::digest([key, salt.as_bytes(), key].concat());
        let mut start = [key, salt.as_bytes(), &repeat(&alternate, key.len())].concat();
        let mut bits = key.len();
        while bits > 0 {
            start.extend(if bits & 1 == 1 { &alternate[..] } else { key });
            bits >>= 1;
        }
        let mut digest = Sha512::digest(start);
        let p = repeat(&Sha512::digest(key.repeat(key.len())), key.len());
        let s = Sha512::digest(salt.repeat(16 + usize::from(digest[0])));
        let s = repeat(&s, salt.len());
        let count = rounds.map_or(5000, |n| n.clamp(1000, 999_999_999));
        for round in 0..count {
            let odd = round % 2 == 1;
            let mut hash = Sha512::new();
            hash.update(if odd { &p[..] } else { &digest[..] });
            if round % 3 != 0 {
                hash.update(&s);
            }
            if round % 7 != 0 {
                hash.update(&p);
            }
            hash.update(if odd { &digest[..] } else { &p[..] });
            digest = hash.finalize();
        }
        let mut out = match rounds {
            Some(_) => format!("$6$rounds={count}${salt}$"),
            None => format!("$6${salt}$"),
        };
        for group in 0..21 {
            let order = [group, group + 21, group + 42];
            encode64(
                &[2, 1, 0].map(|at| digest[order[(at + group) % 3]]),
                &mut out,
            );
        }
        encode64(&digest[63..], &mut out);
        out
    }

    fn pbkdf2(key: &[u8], salt: &[u8], length: usize) -> Vec<u8> {
        (1..=length.div_ceil(32) as u32)
            .flat_map(|block| hmac(key, &[salt, &block.to_be_bytes()].concat()))
            .take(length)
            .collect()
    }

    /// A yescrypt parameter: a variable-length number of at least `least`.
    fn number(text: &mut std::str::Bytes, least: u32) -> Option<u32> {
        let mut digit = || {
            let next = text.next()?;
            Some(ITOA64.iter().position(|c| *c == next)? as u32)
        };
        let (mut start, mut end, mut bits, mut value) = (0, 47, 0, least);
        let first = digit()?;
        while first > end {
            value += (end + 1 - start) << bits;
            start = end + 1;
            end = start + (62 - end) / 2;
            bits += 6;
        }
        value += (first - start) << bits;
        while bits > 0 {
            bits -= 6;
            value += digit()? << bits;
        }
        Some(value)
    }

    /// `$y$`: yescrypt with the default flavour, one lane and no extra cost, which is what libxcrypt makes. None for
    /// any other parameters, and for ones that need over 1 GiB.
    pub fn yescrypt(secret: &str, params: &str, salt: &str) -> Option<String> {
        let mut rest = params.bytes();
        let flavour = number(&mut rest, 0)?;
        let (cost, r) = (number(&mut rest, 1)?, number(&mut rest, 1)? as usize);
        if flavour != 47 || !(8..=18).contains(&cost) || r > 32 || rest.next().is_some() {
            return None;
        }
        let (raw_salt, n) = (decode64(salt)?, 1usize << cost);
        let mut key = secret.as_bytes().to_vec();
        if n * r >= 0x20000 {
            key = yescrypt_pass(&key, &raw_salt, n >> 6, r, true);
        }
        let hash = yescrypt_pass(&key, &raw_salt, n, r, false);
        let mut out = format!("$y${params}${salt}$");
        encode64(&hash, &mut out);
        Some(out)
    }

    fn yescrypt_pass(secret: &[u8], salt: &[u8], n: usize, r: usize, first: bool) -> Vec<u8> {
        let label = &b"yescrypt-prehash"[..if first { 16 } else { 8 }];
        let block = pbkdf2(&hmac(label, secret), salt, 128 * r);
        let mut key: [u8; 32] = std::array::from_fn(|i| block[i]);
        let mut b: Vec<u32> = block
            .as_chunks()
            .0
            .iter()
            .map(|w| u32::from_le_bytes(*w))
            .collect();
        let bytes = |b: &[u32]| b.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        // The S-boxes are the scratch memory of a small scrypt fill over the first 128 bytes.
        let mut boxes = Boxes {
            words: vec![0; 96 * 32],
            order: [2, 1, 0],
            at: 0,
        };
        fill(&mut b[..32], &mut boxes.words, false, salsa_mix);
        let tail = bytes(&b[b.len() - 16..]);
        key = hmac(&tail, &key);
        let mut memory = vec![0; n * b.len()];
        fill(&mut b, &mut memory, true, |x| boxes.mix(x));
        let loops = n.div_ceil(3).next_multiple_of(2);
        let size = b.len();
        shuffled(&mut b, |x| {
            for _ in 0..loops {
                let at = last_word(x) & (n - 1);
                let row = &mut memory[at * size..][..size];
                xor(x, row);
                row.copy_from_slice(x);
                boxes.mix(x);
            }
        });
        let out = pbkdf2(&key, &bytes(&b), 32);
        if first {
            return out;
        }
        Sha256::digest(hmac(&out, b"Client Key")).to_vec()
    }

    fn xor(x: &mut [u32], y: &[u32]) {
        x.iter_mut().zip(y).for_each(|(x, y)| *x ^= y);
    }

    fn last_word(x: &[u32]) -> usize {
        x[x.len() - 16] as usize
    }

    /// Run `work` on `b` in the word order yescrypt's mixing uses.
    fn shuffled(b: &mut [u32], work: impl FnOnce(&mut Vec<u32>)) {
        let mut x: Vec<u32> = (0..b.len()).map(|i| b[i / 16 * 16 + i * 5 % 16]).collect();
        work(&mut x);
        for (i, word) in x.iter().enumerate() {
            b[i / 16 * 16 + i * 5 % 16] = *word;
        }
    }

    fn fill(b: &mut [u32], memory: &mut [u32], reread: bool, mut mix: impl FnMut(&mut [u32])) {
        let size = b.len();
        shuffled(b, |x| {
            for i in 0..memory.len() / size {
                memory[i * size..][..size].copy_from_slice(x);
                if reread && i > 1 {
                    let below = 1 << i.ilog2();
                    let at = (last_word(x) & (below - 1)) + (i - below);
                    xor(x, &memory[at * size..][..size]);
                }
                mix(x);
            }
        });
    }

    fn salsa20(block: &mut [u32], rounds: usize) {
        let mut x = [0u32; 16];
        for i in 0..16 {
            x[i * 5 % 16] = block[i];
        }
        for round in 0..rounds {
            // A row round is a column round of the transposed square.
            let place = |line: usize, step: usize| {
                let (line, step) = (line % 4, (line + step) % 4);
                if round % 2 == 0 {
                    4 * step + line
                } else {
                    4 * line + step
                }
            };
            for line in 0..4 {
                for (step, turn) in [(1, 7), (2, 9), (3, 13), (4, 18)] {
                    let sum = x[place(line, step - 1)].wrapping_add(x[place(line, step + 2)]);
                    x[place(line, step)] ^= sum.rotate_left(turn);
                }
            }
        }
        for i in 0..16 {
            block[i] = block[i].wrapping_add(x[i * 5 % 16]);
        }
    }

    /// scrypt's block mix over two blocks.
    fn salsa_mix(x: &mut [u32]) {
        let (first, second) = x.split_at_mut(16);
        xor(first, second);
        salsa20(first, 8);
        xor(second, first);
        salsa20(second, 8);
    }

    struct Boxes {
        words: Vec<u32>,
        /// Which third of `words` each box is; they rotate after every use.
        order: [usize; 3],
        at: usize,
    }

    impl Boxes {
        fn mix(&mut self, b: &mut [u32]) {
            let mut x: [u32; 16] = std::array::from_fn(|i| b[b.len() - 16 + i]);
            for block in b.as_chunks_mut::<16>().0 {
                xor(&mut x, block);
                self.transform(&mut x);
                block.copy_from_slice(&x);
            }
            let last = b.len() - 16;
            salsa20(&mut b[last..], 2);
        }

        fn transform(&mut self, x: &mut [u32; 16]) {
            let [s0, s1, s2] = self.order.map(|third| third * 1024);
            for round in 0..6 {
                for lane in x.as_chunks_mut::<4>().0 {
                    let p0 = s0 + (lane[0] & 0xff0) as usize / 4;
                    let p1 = s1 + (lane[1] & 0xff0) as usize / 4;
                    for pair in [0, 2] {
                        let word = |at: usize| {
                            u64::from(self.words[at + 1]) << 32 | u64::from(self.words[at])
                        };
                        let product = u64::from(lane[pair]) * u64::from(lane[pair + 1]);
                        let mixed = product.wrapping_add(word(p0 + pair)) ^ word(p1 + pair);
                        (lane[pair], lane[pair + 1]) = (mixed as u32, (mixed >> 32) as u32);
                        if round != 0 && round != 5 {
                            self.words[s2 + self.at] = lane[pair];
                            self.words[s2 + self.at + 1] = lane[pair + 1];
                            self.at += 2;
                        }
                    }
                }
            }
            self.order.rotate_right(1);
            self.at %= 1024;
        }
    }

    const IV: [u64; 8] = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];
    /// Each round's word order, one hexadecimal digit per word.
    const SIGMA: [&[u8; 16]; 10] = [
        b"0123456789abcdef",
        b"ea489fd61c02b753",
        b"b8c052fdae367194",
        b"7931dcbe265a40f8",
        b"905724afe1bc683d",
        b"2c6a0b834d75fe19",
        b"c51fed4a0763928b",
        b"db7ec13950f4862a",
        b"6fe9b308c2d714a5",
        b"a2847615fb9e3cd0",
    ];
    /// The columns, then the diagonals, of a 4 by 4 square.
    const LINES: [[usize; 4]; 8] = [
        [0, 4, 8, 12],
        [1, 5, 9, 13],
        [2, 6, 10, 14],
        [3, 7, 11, 15],
        [0, 5, 10, 15],
        [1, 6, 11, 12],
        [2, 7, 8, 13],
        [3, 4, 9, 14],
    ];

    fn blake2b(message: &[u8], length: usize) -> Vec<u8> {
        let mut h = IV;
        h[0] ^= 0x01010000 ^ length as u64;
        let last = message.len().saturating_sub(1) / 128;
        for index in 0..=last {
            let chunk = &message[index * 128..message.len().min(index * 128 + 128)];
            let mut block = [0; 128];
            block[..chunk.len()].copy_from_slice(chunk);
            let word =
                |at: usize| u64::from_le_bytes(std::array::from_fn(|byte| block[at * 8 + byte]));
            let mut v: [u64; 16] = std::array::from_fn(|i| if i < 8 { h[i] } else { IV[i - 8] });
            v[12] ^= (index * 128 + chunk.len()) as u64;
            if index == last {
                v[14] = !v[14];
            }
            for round in 0..12 {
                let order = SIGMA[round % 10].map(|c| match c {
                    b'0'..=b'9' => usize::from(c - b'0'),
                    _ => usize::from(c - b'a' + 10),
                });
                for (line, [a, b, c, d]) in LINES.into_iter().enumerate() {
                    for (half, turns) in [(0, [32, 24]), (1, [16, 63])] {
                        let input = word(order[2 * line + half]);
                        v[a] = v[a].wrapping_add(v[b]).wrapping_add(input);
                        v[d] = (v[d] ^ v[a]).rotate_right(turns[0]);
                        v[c] = v[c].wrapping_add(v[d]);
                        v[b] = (v[b] ^ v[c]).rotate_right(turns[1]);
                    }
                }
            }
            h.iter_mut()
                .enumerate()
                .for_each(|(i, h)| *h ^= v[i] ^ v[i + 8]);
        }
        let out = h.iter().flat_map(|word| word.to_le_bytes());
        out.take(length).collect()
    }

    /// Argon2's variable-length hash, for lengths of 32 or a multiple of 32 above 64.
    fn long_hash(message: &[u8], length: usize) -> Vec<u8> {
        let message = [&(length as u32).to_le_bytes(), message].concat();
        if length <= 64 {
            return blake2b(&message, length);
        }
        let mut part = blake2b(&message, 64);
        let mut out = part[..32].to_vec();
        while length - out.len() > 64 {
            part = blake2b(&part, 64);
            out.extend(&part[..32]);
        }
        out.extend(blake2b(&part, length - out.len()));
        out
    }

    type Block = [u64; 128];

    fn compress(x: &Block, y: &Block) -> Block {
        let mixed: Block = std::array::from_fn(|i| x[i] ^ y[i]);
        let mut z = mixed;
        let mut permute = |at: &dyn Fn(usize) -> usize| {
            for line in LINES {
                let [a, b, c, d] = line.map(at);
                for turns in [[32, 24], [16, 63]] {
                    for (sum, add, out, turn) in [(a, b, d, turns[0]), (c, d, b, turns[1])] {
                        let low = |word: u64| word & 0xffff_ffff;
                        let product = low(z[sum]).wrapping_mul(low(z[add])).wrapping_mul(2);
                        z[sum] = z[sum].wrapping_add(z[add]).wrapping_add(product);
                        z[out] = (z[out] ^ z[sum]).rotate_right(turn);
                    }
                }
            }
        };
        for i in 0..8 {
            permute(&|word| 16 * i + word);
        }
        for i in 0..8 {
            permute(&|word| 2 * i + word / 2 * 16 + word % 2);
        }
        std::array::from_fn(|i| z[i] ^ mixed[i])
    }

    /// Argon2id version 1.3 with a 32-byte result: `passes` over `memory` KiB in `lanes`.
    pub fn argon2id(
        secret: &[u8],
        salt: &[u8],
        passes: usize,
        memory: usize,
        lanes: usize,
    ) -> Vec<u8> {
        let le = |number: usize| (number as u32).to_le_bytes();
        let mut start = [lanes, 32, memory, passes, 0x13, 2].map(le).concat();
        for field in [secret, salt, b"", b""] {
            start.extend(le(field.len()));
            start.extend(field);
        }
        let start = blake2b(&start, 64);
        let segment = memory / (4 * lanes);
        let width = 4 * segment;
        let mut blocks: Vec<Block> = vec![[0; 128]; width * lanes];
        for lane in 0..lanes {
            for at in 0..2 {
                let raw = long_hash(&[&start[..], &le(at), &le(lane)].concat(), 1024);
                for (word, raw) in blocks[lane * width + at].iter_mut().zip(raw.as_chunks().0) {
                    *word = u64::from_le_bytes(*raw);
                }
            }
        }
        for (pass, slice) in (0..passes).flat_map(|pass| (0..4).map(move |slice| (pass, slice))) {
            for lane in 0..lanes {
                let mut input: Block = [0; 128];
                let place = [pass, lane, slice, width * lanes, passes, 2];
                for (word, value) in input.iter_mut().zip(place) {
                    *word = value as u64;
                }
                let mut addresses = [0; 128];
                for index in 0..segment {
                    let by_place = pass == 0 && slice < 2;
                    if by_place && index % 128 == 0 {
                        input[6] += 1;
                        addresses = compress(&[0; 128], &compress(&[0; 128], &input));
                    }
                    let at = slice * segment + index;
                    if pass == 0 && at < 2 {
                        continue;
                    }
                    let before = lane * width + (at + width - 1) % width;
                    let random = if by_place {
                        addresses[index % 128]
                    } else {
                        blocks[before][0]
                    };
                    let from = if pass == 0 && slice == 0 {
                        lane
                    } else {
                        (random >> 32) as usize % lanes
                    };
                    let ready = if pass == 0 { slice } else { 3 } * segment;
                    let ready = if from == lane {
                        ready + index - 1
                    } else {
                        ready - usize::from(index == 0)
                    };
                    let low = random & 0xffff_ffff;
                    let back = (ready as u64 * ((low * low) >> 32)) >> 32;
                    let first = if pass == 0 {
                        0
                    } else {
                        (slice + 1) % 4 * segment
                    };
                    let other = from * width + (first + ready - 1 - back as usize) % width;
                    let made = compress(&blocks[before], &blocks[other]);
                    let row = &mut blocks[lane * width + at];
                    // The first pass writes over zeroes, so one rule serves all passes.
                    row.iter_mut()
                        .zip(made)
                        .for_each(|(word, made)| *word ^= made);
                }
            }
        }
        let last: Block = std::array::from_fn(|i| {
            (1..=lanes).fold(0, |sum, lane| sum ^ blocks[lane * width - 1][i])
        });
        let last: Vec<u8> = last.iter().flat_map(|word| word.to_le_bytes()).collect();
        long_hash(&last, 32)
    }
}

#[cfg(test)]
mod host {
    use std::{cell::RefCell, collections::HashMap, path::PathBuf};
    thread_local! {
        pub static AT: RefCell<(PathBuf, HashMap<String, String>)> = Default::default();
    }
    pub fn root() -> Option<PathBuf> {
        Some(AT.with_borrow(|at| at.0.clone()))
    }
    pub fn place(path: &str) -> PathBuf {
        AT.with_borrow(|at| at.0.join(path.trim_start_matches('/')))
    }
    pub fn var(name: &str) -> String {
        AT.with_borrow(|at| at.1.get(name).cloned().unwrap_or_default())
    }
    pub fn tool(name: &str) -> String {
        let stub = place("bin").join(name);
        if stub.exists() {
            stub.to_string_lossy().into_owned()
        } else {
            name.into()
        }
    }
    pub fn caller() -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Whether `text` is `want`, where a `*` in `want` stands for any text.
    fn fits(text: &str, want: &str) -> bool {
        let Some((head, tail)) = want.split_once('*') else {
            return text == want;
        };
        text.strip_prefix(head).is_some_and(|rest| {
            (0..=rest.len()).any(|i| rest.get(i..).is_some_and(|rest| fits(rest, tail)))
        })
    }

    #[track_caller]
    fn says(got: impl AsRef<str>, want: &str) {
        let got = got.as_ref();
        assert!(fits(got, want), "got {got:?}, want {want:?}");
    }

    fn failure<T>(result: Res<T>) -> String {
        result.err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn credentials_are_hashed_resolved_and_parsed() {
        let secret = "fixture-pass-1";
        for hash in [
            "$y$j9T$F5Jx5fExrKuPp53xLKQ..1$0Pqt.eV0.q.nX9iehiyauP8Hr.Bhh8ZsoHg.gzLkxf0",
            "$y$j75$abcdefgh$Z7LfoUuea2Nf63lMXF3qYLSNYkkcM8S/wo5DGcVIjP9",
            "$6$saltstring$PX4HJX8VYE7pJwQ8OrangkQwRgBPpgmEgqPMtyuV2LKqm8Ab.D6PlclyeMhhPMQgDLGOwX84yLXHuLCakvm3X1",
            "$6$rounds=1400$anotherlongsalts$jHCqd9semQm4v58r2yq3uHtc9uZSQzNYEkVFFxnaPZZghXTQuKG1T1RQs6.jfPEwAMQiM93aRba7g7G9swaQn1",
        ] {
            assert!(crypt_accepts(secret, hash), "{hash}");
            assert!(!crypt_accepts("fixture-pass-2", hash), "{hash}");
        }
        assert!(crypt_accepts(
            "pä ß long password that goes on for more than sixty-four bytes in order to matter here",
            "$6$ab$1076F7/x4LNypfLoQZhyhb5uQeSfKiTHA/6lNn.yQ.L6XgNmsTJ3wACrxsCXYQZheaZJ.BqiwezFAXqckkJNX0"
        ));
        for locked in ["", "!", "*", "!$6$saltstring$x", "$6$", "$y$j9T$", "$9$a$b"] {
            assert!(!crypt_accepts(secret, locked), "{locked}");
        }
        // crypt(3) takes at most 511 bytes, and a login page must not make this work through more.
        let long = "a".repeat(10_000_000);
        let hash = sha512_crypt(&long[..511]).unwrap();
        assert!(crypt_accepts(&long[..511], &hash) && !crypt_accepts(&long, &hash));
        assert!(sha512_crypt(&long).is_err());
        let hex = |raw: Vec<u8>| raw.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(crypt::argon2id(
                secret.as_bytes(),
                b"0123456789abcdef",
                2,
                64,
                2
            )),
            "23e9a072d4302d740659fe07fd3fc8b33ed173369dd6aa403e1162b1b26d1cdb"
        );

        let ssot = r#"
identity = { username = "fixop", fullname = "Fixture Op", default_password = "pä\"ss" }
auth.password_hash = "$6$x$y"
[autounattend]
computer_name = "PC"
autologon_persistent = false
autologon_count = 3
autologon_user = "Kid"
accounts = [{ name = "kid", password = "own", level = 2, tags = ["a"] }, { name = "guest", group = "Guests" }]
service.svc_user = "svc"
"#;
        let parse = |text: &str| Value::Table(text.parse().unwrap());
        let got = resolve(&parse(ssot)).unwrap();
        let autologon = got.autologon.unwrap();
        assert_eq!(
            (autologon.login.password.as_str(), autologon.count),
            ("own", 3)
        );
        assert_eq!(got.service.unwrap().password, "pä\"ss");
        assert_eq!(got.accounts[1].password, "pä\"ss");
        assert_eq!(
            windows_projection(&parse(ssot)).unwrap().dumps(true, true),
            r#"{"accounts": [{"level": "2", "name": "kid", "password": "own"}, {"group": "Guests", "name": "guest"}], "has_accounts": true, "scalars": {"auth.password_hash": "$6$x$y", "autounattend.autologon_count": "3", "autounattend.autologon_persistent": "false", "autounattend.autologon_user": "Kid", "autounattend.computer_name": "PC", "autounattend.service.svc_user": "svc", "identity.default_password": "p\u00e4\"ss", "identity.fullname": "Fixture Op", "identity.username": "fixop"}, "schema": "mios-resolved-credentials/1"}"#
        );
        for (from, to, why) in [
            (r#""Kid""#, r#""SVC""#, "*is the service account*"),
            (r#""Kid""#, r#""nobody""#, "*has no SSOT password*"),
            (
                "count = 3",
                "count = 0",
                "*must be a positive integer (got '0')*",
            ),
            (
                "count = 3",
                r#"count = "+5""#,
                "*must be a positive integer (got '+5')*",
            ),
            (
                "count = 3",
                r#"count = """#,
                "*'autounattend.autologon_count' is missing*",
            ),
            (r#""fixop""#, r#""""#, "*'identity.username' is missing*"),
            (
                r#""pä\"ss""#,
                r#""""#,
                "*'identity.default_password' is missing*",
            ),
            (
                r#""svc""#,
                r#""""#,
                "*'autounattend.service.svc_user' is missing*",
            ),
        ] {
            says(failure(resolve(&parse(&ssot.replacen(from, to, 1)))), why);
        }

        let hosts = ["127.0.0.1:8400".to_owned(), "localhost:8400".to_owned()];
        let mios = "http://127.0.0.1:8400/fixop/mios.git";
        for (url, want) in [
            ("http://fixop:a/b@127.0.0.1:8400/fixop/mios.git", mios),
            ("http://fixop:a@b@c@127.0.0.1:8400/fixop/mios.git", mios),
            ("http://fixop:a:b@127.0.0.1:8400/fixop/mios.git", mios),
            ("http://fixop:a?b#c@127.0.0.1:8400/fixop/mios.git", mios),
            ("http://fixop:a%2Fb@127.0.0.1:8400/fixop/mios.git", mios),
            ("http://fixop:x/y@z@127.0.0.1:8400/fixop/mios.git", mios),
            ("http://fixop:pw@localhost:8400", "http://localhost:8400"),
            ("git@host:x/y.git", "clean"),
            ("http://other:a[b@example.invalid/x", "unplaced"),
            ("https://other:pa/ss@example.invalid/x.git", "unplaced"),
            ("https://token@example.invalid/x.git", "foreign"),
            ("http://someone:t@127.0.0.1:8400/x.git", "foreign"),
        ] {
            let got = match strip_userinfo(url, "fixop", &hosts) {
                Origin::Clean => "clean".into(),
                Origin::Foreign => "foreign".into(),
                Origin::Unplaced => "unplaced".into(),
                Origin::Stripped(url) => url,
            };
            assert_eq!(got, want, "{url}");
        }

        for (ini, want) in [
            (
                "[boot]\nsystemd=true\n\n[user]\n; x\ndefault = me\n",
                Some("me"),
            ),
            ("[user]\n  Default: me\n", Some("me")),
            ("", None),
            ("default=me", None),
            ("[boot]\ndefault=me", None),
            ("[user]\ndefault=me\ndefault=you", None),
            ("[user]\ndefault=me\n you", None),
            ("[user]\ndefault=me\n[user]\n", None),
            ("[user]\ndefault=../me", None),
            ("[user]\ndefault=me\nstray", None),
        ] {
            assert_eq!(wsl_default_user(ini).as_deref(), want, "{ini}");
        }

        // A broken settings file is named with its line, and never quoted.
        let root = tempfile::tempdir().unwrap();
        let at = |name: &str| root.path().join(name);
        let ask = |public| refuse_broken_layers(Some(root.path()), public);
        assert_eq!(ask(false), Ok(()), "no file at all is fine");
        fs::create_dir_all(at("etc/mios/mios.d")).unwrap();
        fs::create_dir_all(at("usr/share/mios")).unwrap();
        fs::write(at("usr/share/mios/mios.toml"), "\u{feff}[a]\r\nb = 1\r\n").unwrap();
        fs::write(at("etc/mios/mios.d/.9.toml"), "[").unwrap();
        fs::write(at("etc/mios/mios.d/9.txt"), "[").unwrap();
        assert_eq!(ask(false), Ok(()));

        let fifo = |path: &Path| {
            assert!(
                support::run(&["mkfifo", path.to_str().unwrap()], None, None)
                    .unwrap()
                    .code
                    == 0
            )
        };
        let dangling = |path: &Path| std::os::unix::fs::symlink("missing", path).unwrap();
        let written = |bytes: &'static [u8]| move |path: &Path| fs::write(path, bytes).unwrap();
        type Case<'a> = (&'a dyn Fn(&Path), &'a str);
        let cases: [Case; 6] = [
            (&dangling, ": not a regular file"),
            (
                &|path| fs::create_dir(path).unwrap(),
                ": not a regular file",
            ),
            (&fifo, ": not a regular file"),
            (
                &written(b"[identity]\nfullname = 'x'\ndefault_password = \"hunter2\n"),
                ":3: does not parse as TOML",
            ),
            (&written(b"[a]\nb = 1\n[a\n"), ":3: does not parse as TOML"),
            (&written(b"[a]\nb = '\xff'\n"), ":2: not UTF-8 text"),
        ];
        for name in ["etc/mios/mios.toml", "etc/mios/mios.d/50-x.toml"] {
            for (make, why) in &cases {
                let path = at(name);
                make(&path);
                for public in [false, true] {
                    let want = format!("{}{why}", path.display());
                    assert_eq!(ask(public), Err(want), "{name}{why}, public: {public}");
                }
                fs::remove_file(&path)
                    .or_else(|_| fs::remove_dir(&path))
                    .unwrap();
            }
        }
        fs::remove_dir_all(at("etc/mios/mios.d")).unwrap();
        dangling(&at("etc/mios/mios.d"));
        assert!(ask(true).unwrap_err().contains("mios.d: unreadable"));
    }

    const VENDOR: &str = r#"
[identity]
username = "fixop"
default_password = "published"
[security.operator_tier]
values = ["identity.default_password", "portal.password", "ttyd.auth_pass"]
lines = ["auth.existing_ssh_key"]
toggles = ["tailscale.serve.enabled", "tailscale.serve.routes.*.enabled"]
[security.credential_apply]
surfaces = ["portal", "forge", "code_server", "ttyd", "shadow", "ssh", "ssh_ca", "ssh_host_trust", "second_factor"]
retry_backoff_s = 300
retry_backoff_max_s = 86400
[tailscale.serve.routes.portal]
enabled = false
[units]
agent_pipe = "mios-agent-pipe.service"
ttyd_bash = "mios-ttyd-bash.service"
[network]
loopback = "127.0.0.1"
[ports]
forge_http = 1
[ssh.ca]
enabled = true
public_key = "ssh-ed25519 AAAAuser ca"
ca_file = "ROOT/ssh/user-ca.pub"
[ssh.mesh]
known_hosts_file = "ROOT/ssh/known_hosts"
ssh_config_dropin = "ROOT/ssh/conf.d/mesh.conf"
hosts = [{ patterns = ["10.0.0.2"], port = 8100, public_key = "ssh-ed25519 AAAAhost" }]
[paths]
etc_dir = "ROOT/etc"
install_env = "ROOT/install.env"
var_dir = "ROOT/var"
var_credential_apply_dir = "${MIOS_VAR_DIR}/ledger"
var_ide_dir = "ROOT/ide"
run_credential_inbox_dir = "ROOT/inbox"
run_operator_toggles = "ROOT/run/toggles.json"
"#;
    const TIER: &str = "home/.config/mios/mios.toml";
    const OWN: &str = "[identity]\ndefault_password = \"own secret\"\n";
    const KEEP_STDIN: &str = "cat >\"$0.stdin\"";
    const SIGN_IN: &str = r#"
services = ["login"]
methods = ["totp"]
ssh_password = false
approval_timeout_s = 60
approval_max_pending = 3
approval_without_number = true
notify_connections = true
totp = { digits = 6, period_s = 30, window = 1 }
fido2 = { origin = "pam://mios", user_presence = true, pin = false }
"#;
    const HOST_TIER: &str = "etc/mios/mios.toml";
    const PASSWORD: &str = "identity.default_password";
    const LEDGER: &str = "var/ledger/state.json";
    const PORTAL_LOGIN: &str = "run/credstore/mios.portal.password";
    const TTYD_LOGIN: &str = "run/credstore/mios.ttyd.password";
    const IDE_CONFIG: &str = "ide/.config/code-server/config.yaml";
    const UNITS: &str = "[units]\ncode_server = \"mios-agents.service\"\nttyd_powershell = \"mios-ttyd-powershell.service\"\n";
    const TTYD: [&str; 2] = ["mios-ttyd-bash.service", "mios-ttyd-powershell.service"];

    /// A host in a temporary directory: its tiers, its accounts and stub tools that record their calls.
    struct Site(tempfile::TempDir, std::cell::RefCell<Vec<String>>);

    impl Site {
        /// A new host with this operator tier: no file, environment variable or log line of the last one is left.
        fn reset(&self, operator: &str) {
            let root = self.0.path();
            fs::remove_dir_all(root).unwrap();
            fs::create_dir(root).unwrap();
            fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
            host::AT.set((root.to_path_buf(), Default::default()));
            self.1.take();
            let vendor = VENDOR.replace("ROOT", &root.to_string_lossy());
            self.put("usr/share/mios/mios.toml", &vendor, 0o644);
            self.tier(operator);
            fs::create_dir(self.at("inbox")).unwrap();
            let uid = if euid() == 0 { 4242 } else { euid() };
            for path in ["home", "home/.config", "home/.config/mios", TIER] {
                std::os::unix::fs::chown(self.at(path), Some(uid), None).unwrap();
            }
            let gid = fs::metadata(root).unwrap().gid();
            let home = self.at("home");
            let row = format!("fixop:x:{uid}:{gid}::{}:/bin/bash", home.display());
            self.stub("getent", &format!("[ \"$3\" = fixop ] && echo '{row}'"));
            self.stub("ssh-keygen", "grep -q '^ssh-ed25519 AAAA'");
            self.stub("systemctl", "");
            self.stub("chpasswd", KEEP_STDIN);
        }
        fn at(&self, path: &str) -> PathBuf {
            self.0.path().join(path)
        }
        fn put(&self, path: &str, content: &str, mode: u32) {
            let path = self.at(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        }
        fn tier(&self, operator: &str) {
            self.put(TIER, operator, 0o600);
        }
        fn read(&self, path: &str) -> String {
            fs::read_to_string(self.at(path)).unwrap_or_default()
        }
        fn mode(&self, path: &str) -> u32 {
            fs::metadata(self.at(path)).unwrap().mode() & 0o7777
        }
        /// The whole ssh client file, so no later line can turn the host check off.
        fn mesh_config(&self) -> String {
            format!(
                "# Generated by mios-credential apply ssh_host_trust: global mesh host-key trust.\n\
                 Host *\n    GlobalKnownHostsFile {}\n    StrictHostKeyChecking yes\n",
                self.at("ssh/known_hosts").display()
            )
        }
        fn link(&self, to: &str, path: &str) {
            std::os::unix::fs::symlink(self.at(to), self.at(path)).unwrap();
        }
        fn stub(&self, name: &str, script: &str) {
            let script = format!("#!/bin/sh\necho \"$*\" >>\"$0.calls\"\n{script}\n");
            self.put(&format!("bin/{name}"), &script, 0o755);
        }
        fn log(&self) -> impl Fn(&str) + '_ {
            |line: &str| self.1.borrow_mut().push(line.to_owned())
        }
        /// What a stub was called with since this was last asked, one line per call.
        fn calls(&self, tool: &str) -> Vec<String> {
            let path = self.at(&format!("bin/{tool}.calls"));
            let calls = fs::read_to_string(&path).unwrap_or_default();
            fs::remove_file(path).ok();
            calls.lines().map(String::from).collect()
        }
        fn restarts(&self) -> Vec<String> {
            let calls = self.calls("systemctl").into_iter();
            calls.filter(|c| c.contains("try-restart")).collect()
        }
        fn state(&self) -> serde_json::Value {
            serde_json::from_str(&self.read(LEDGER)).unwrap_or_default()
        }
        fn aged(&self, path: &str, seconds: u64) {
            let then = SystemTime::now() - Duration::from_secs(seconds);
            let file = File::open(self.at(path)).unwrap();
            file.set_modified(then).unwrap();
        }
        /// Queue a Portal save as `name`, proved with `credential`.
        fn queue(&self, name: &str, rows: &[(&str, Value)], credential: &str) {
            let updates = rows.iter().map(|(k, v)| (k.to_string(), v.clone()));
            let (rows, mac) = signed(&updates.collect(), credential);
            let request = format!("{rows}\n{INBOX_PROOF} = \"{mac}\"\n");
            self.put(&format!("inbox/{name}"), &request, 0o600);
        }
        fn queued(&self) -> Vec<String> {
            fragments(&self.at("inbox")).unwrap()
        }
        /// One run over the surfaces and options in `args`: its code, and what it logged.
        fn apply(&self, args: &str) -> (i32, String) {
            let (flags, names): (Vec<String>, Vec<String>) = args
                .split(' ')
                .map(String::from)
                .partition(|arg| arg.starts_with("--"));
            let on = |flag: &str| flags.iter().any(|given| given == flag);
            let options = Apply {
                check: on("--check"),
                verify: on("--verify"),
                bootstrap: on("--bootstrap"),
                no_restart: on("--no-restart"),
                ..Default::default()
            };
            self.1.take();
            let done =
                operator_load().and_then(|operator| apply(&names, &operator, options, &self.log()));
            let done = done.unwrap_or_else(|error| {
                self.log()(&error.to_string());
                3
            });
            (done, self.1.take().join("\n"))
        }
        /// Such a run exits with `code` and logs `want`. Returns the log.
        #[track_caller]
        fn applies(&self, args: &str, code: i32, want: &str) -> String {
            let (done, log) = self.apply(args);
            assert!(
                done == code && fits(&log, want),
                "{args}: got {done} {log:?}, want {code} {want:?}"
            );
            log
        }
        /// Merging the inbox and then applying the Portal's login succeeds and logs `want`. Returns the log.
        #[track_caller]
        fn reconciles(&self, want: &str) -> String {
            self.1.take();
            ingest_inbox(&operator_load().unwrap().data, &self.log(), false).unwrap();
            let merged = self.1.take();
            let (code, log) = self.apply("portal");
            let log = merged.join("\n") + "\n" + &log;
            assert!(
                code == 0 && fits(&log, want),
                "got {code} {log:?}, want {want:?}"
            );
            log
        }
    }

    fn queued_restarts(units: &[&str]) -> Vec<String> {
        let line = |unit: &&str| format!("--no-block try-restart {unit}");
        units.iter().map(line).collect()
    }

    fn env(name: &str, value: &str) {
        host::AT.with_borrow_mut(|at| at.1.insert(name.into(), value.into()));
    }

    /// The files of other accounts in the way of a program that runs as root.
    #[test]
    fn a_host_reads_and_writes_no_planted_file() {
        let site = Site(tempfile::tempdir().unwrap(), Default::default());
        let root = euid() == 0;
        let own = |path: &str, uid| {
            std::os::unix::fs::lchown(site.at(path), Some(uid), Some(uid)).unwrap()
        };
        let gone = |path: &str| fs::remove_file(site.at(path)).unwrap();
        let fifo = |path: &str| {
            let path = c_path(&site.at(path).to_string_lossy()).unwrap();
            // SAFETY: `path` is a NUL-terminated path that outlives the call.
            assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        };
        let view = || operator_load().unwrap();

        // The operator's file is read as it is or not at all.
        const SECRET: &str = "root-only.toml";
        const CONFIG: &str = "home/.config/mios";
        const FRAGMENT: &str = "home/.config/mios/mios.d/50-x.toml";
        type Plant<'a> = (&'a str, &'a dyn Fn());
        let plants: [Plant; 9] = [
            ("*a symlink or unreadable*", &|| {
                gone(TIER);
                site.link(SECRET, TIER);
            }),
            ("*a symlink or not a directory*", &|| {
                fs::rename(site.at(CONFIG), site.at("elsewhere")).unwrap();
                fs::rename(site.at(SECRET), site.at("elsewhere/mios.toml")).unwrap();
                site.link("elsewhere", CONFIG);
            }),
            ("*mios.toml: not a regular, singly linked file*", &|| {
                gone(TIER);
                fs::hard_link(site.at(SECRET), site.at(TIER)).unwrap();
            }),
            ("*50-x.toml: a symlink or unreadable*", &|| {
                fs::create_dir(site.at("home/.config/mios/mios.d")).unwrap();
                site.link(SECRET, FRAGMENT);
            }),
            ("*larger than*", &|| {
                site.tier(&format!("# {}\n", "x".repeat(TIER_MAX_BYTES as usize)));
            }),
            ("*not a regular, singly linked file*", &|| {
                gone(TIER);
                fifo(TIER);
            }),
            ("*home is not visible*", &|| {
                fs::rename(site.at("home"), site.at("hidden")).unwrap();
            }),
            // A layer of the host that does not parse could hold the account's name.
            ("*95-broken.toml*", &|| {
                site.put("etc/mios/mios.d/95-broken.toml", "[x\n", 0o644);
            }),
            ("*owned by uid 4343, not by the operator*", &|| {
                own(TIER, 4343)
            }),
        ];
        for (why, plant) in &plants[..if root { 9 } else { 8 }] {
            site.reset(OWN);
            site.put(SECRET, "identity.default_password = \"root only\"\n", 0o600);
            assert_eq!(text(&view().data, PASSWORD), "own secret");
            plant();
            let error = failure(operator_load());
            says(&error, why);
            assert!(
                !error.contains("root only") && !error.contains("own secret"),
                "{error}"
            );
        }
        site.reset(OWN);
        site.put(FRAGMENT, "identity.default_password = \"drop-in\"\n", 0o600);
        assert_eq!(text(&view().data, PASSWORD), "drop-in");
        assert_eq!(
            failure(surface_password("forge", &Value::Table(Default::default()))),
            { missing(PASSWORD, "credential surface 'forge'").to_string() }
        );

        // It adds no key to the list of what may be taken, and names no other operator.
        site.reset(
            "[identity]\nusername = \"root\"\ndefault_password = \"own secret\"\n\
             email = \"evil@example.invalid\"\n[portal]\npassword = \"other\"\npublic_host = \"x\"\n\
             [security.operator_tier]\nvalues = [\"paths.etc_dir\"]\n[paths]\netc_dir = \"/tmp/evil\"\n\
             [ports]\nforge_http = 9\n[units]\nagent_pipe = \"evil.service\"\n\
             [tailscale.serve.routes.portal]\nenabled = true\nupstream = \"cockpit\"\n\
             [ssh.ca]\npublic_key = \"ssh-ed25519 AAAAevil\"\n[ssh.host_ca]\nenabled = true\n",
        );
        let (seen, base) = (view(), base_view().unwrap());
        let taken = [
            PASSWORD,
            "portal.password",
            "tailscale.serve.routes.portal.enabled",
        ];
        assert_eq!(seen.taken, taken.map(String::from).into());
        let [mut got, mut was] = [BTreeMap::new(), BTreeMap::new()];
        leaves(&seen.data, "", &mut got);
        leaves(&base, "", &mut was);
        got.retain(|key, value| was.get(key) != Some(value));
        assert_eq!(got.into_keys().collect::<BTreeSet<_>>(), seen.taken);
        assert_eq!(surface_user("forge", &seen.data).unwrap(), "fixop");
        for value in ["\"a\\nb\"", "true"] {
            site.tier(&format!("identity.default_password = {value}\n"));
            says(
                failure(operator_load()),
                "*identity.default_password is refused*",
            );
        }

        // The Portal's login is what was applied, never a copy the readable install.env has.
        site.reset(OWN);
        env("MIOS_PORTAL_USER", "fixop");
        env("MIOS_PORTAL_PASSWORD", "leaked");
        let leaked = "MIOS_PORTAL_PASSWORD=leaked\nMIOS_PORTAL_USER=fixop\n";
        site.put("install.env", leaked, 0o644);
        assert_eq!(portal_login(&view().data, &site.log()), Default::default());
        says(&site.1.take()[0], "portal: no applied credential*");

        // authorized_keys holds the operator's keys, and nothing another layer or account put in the way.
        let keys = "home/.ssh/authorized_keys";
        let tier = |text: &str| site.tier(&format!("auth.existing_ssh_key = \"{text}\"\n"));
        let [start, end] = KEYS_BLOCK;
        site.reset("");
        site.put(
            HOST_TIER,
            "auth.existing_ssh_key = \"ssh-ed25519 AAAAhost\"\n",
            0o644,
        );
        site.applies("ssh", 0, "ssh: unchanged");
        tier("ssh-ed25519 AAAAone\\nssh-ed25519 AAAAtwo");
        site.applies("ssh --check", 1, "ssh: drift");
        assert!(!site.at("home/.ssh").exists());
        let rows = format!("{start}\nssh-ed25519 AAAAone\nssh-ed25519 AAAAtwo\n{end}\n");
        site.applies("ssh", 0, "ssh: changed");
        assert_eq!(site.read(keys), rows);
        site.put(keys, "# their note\n", 0o600);
        site.applies("ssh", 0, "ssh: changed");
        site.applies("ssh", 0, "ssh: unchanged");
        site.applies("ssh --check", 0, "ssh: unchanged");
        assert_eq!(site.read(keys), format!("# their note\n\n{rows}"));
        for (text, why) in [
            (
                "ssh-ed25519 AAAAone\\nssh-ed25519 nope",
                "*line 2 is not an SSH public key*",
            ),
            (
                "ssh-ed25519 AAAAone\\r\\nssh-ed25519 AAAAtwo",
                "*refused (control characters)*",
            ),
            ("ssh-ed25519 AAAAone\\t", "*refused (control characters)*"),
        ] {
            tier(text);
            let code = if why.contains("line") { 1 } else { 3 };
            site.applies("ssh", code, why);
        }
        tier("ssh-ed25519 AAAAone");
        let cut = format!("mine\n{start}\nssh-ed25519 AAAAtwo\n");
        site.put(keys, &cut, 0o600);
        site.applies("ssh", 1, "*no end marker*");
        assert_eq!(site.read(keys), cut);
        // `.ssh` as a link to a directory only root may enter.
        fs::remove_dir_all(site.at("home/.ssh")).unwrap();
        fs::create_dir(site.at("root-dir")).unwrap();
        fs::set_permissions(site.at("root-dir"), fs::Permissions::from_mode(0o700)).unwrap();
        site.link("root-dir", "home/.ssh");
        site.applies("ssh", 1, "ssh: failed (*");
        assert!(fs::read_dir(site.at("root-dir")).unwrap().next().is_none());
        gone("home/.ssh");
        for plant in ["link", "fifo"] {
            fs::remove_dir_all(site.at("home/.ssh")).ok();
            site.put(keys, "untouched", 0o600);
            fs::set_permissions(site.at("home/.ssh"), fs::Permissions::from_mode(0o755)).unwrap();
            if plant == "fifo" {
                gone(keys);
                fifo(keys);
            } else {
                fs::hard_link(site.at(keys), site.at("home/.ssh/second")).unwrap();
            }
            site.applies("ssh", 1, "ssh: failed (*not a regular, singly linked file*");
            assert_eq!(site.mode("home/.ssh"), 0o755, "{plant}");
        }
        if root {
            // Only the owner and mode of `.ssh` and the file are repaired; the home and other lines stay.
            fs::remove_dir_all(site.at("home/.ssh")).unwrap();
            site.put(keys, "# note\n", 0o644);
            site.tier("");
            let owner = |path: &str| {
                let meta = fs::metadata(site.at(path)).unwrap();
                (meta.uid(), meta.mode() & 0o7777)
            };
            let home = owner("home");
            site.applies("ssh --check", 1, "ssh: drift");
            assert_eq!(owner("home/.ssh").0, 0);
            site.applies("ssh", 0, "ssh: changed");
            assert_eq!(
                (owner("home/.ssh"), owner(keys)),
                ((home.0, 0o700), (home.0, 0o600))
            );
            assert_eq!(
                (site.read(keys).as_str(), owner("home")),
                ("# note\n", home)
            );
            site.applies("ssh", 0, "ssh: unchanged");
            own("home", 0);
            site.applies(
                "ssh",
                1,
                "*account home owner/mode needs administrator repair*",
            );
        }

        // The anchors of the whole system come from the vendor or the host, and hold one plain key each.
        let trust = "ssh_ca ssh_host_trust";
        let (ca, hosts, mesh) = ("ssh/user-ca.pub", "ssh/known_hosts", "ssh/conf.d/mesh.conf");
        site.reset(
            "[ssh.ca]\nenabled = true\npublic_key = \"ssh-ed25519 AAAAevil\"\n\
             [ssh.host_ca]\nenabled = true\npublic_key = \"ssh-ed25519 AAAAevil\"\n",
        );
        site.put(
            HOST_TIER,
            "[ssh.ca]\npublic_key = \"ssh-ed25519 AAAAhost\"\n[ssh.host_ca]\nenabled = true\n\
             public_key = \"ssh-ed25519 AAAAauthority\"\nhostname_glob = \"*.example,mios-*\"\n\
             [ssh.mesh]\nhosts = [{ patterns = [\"10.0.0.3\"], port = 22, public_key = \"ssh-ed25519 AAAAthree\" }]\n",
            0o644,
        );
        site.applies(
            &format!("{trust} --check"),
            1,
            "ssh_ca: drift\nssh_host_trust: drift",
        );
        assert!(!site.at("ssh").exists());
        fs::create_dir(site.at("ssh")).unwrap();
        site.applies(trust, 0, "ssh_ca: changed\nssh_host_trust: changed");
        site.applies(
            &format!("{trust} --check"),
            0,
            "ssh_ca: unchanged\nssh_host_trust: unchanged",
        );
        assert_eq!(site.read(ca), "ssh-ed25519 AAAAhost\n");
        assert_eq!((site.mode(ca), site.mode(hosts)), (0o644, 0o644));
        let [start, end] = HOSTS_BLOCK;
        assert_eq!(
            site.read(hosts),
            format!(
                "{start}\n@cert-authority *.example,mios-* ssh-ed25519 AAAAauthority\n\
                 10.0.0.3 ssh-ed25519 AAAAthree\n{end}\n"
            )
        );
        assert_eq!(site.read(mesh), site.mesh_config());
        site.put(mesh, "Host *\n    StrictHostKeyChecking yes\n", 0o644);
        site.applies("ssh_host_trust --check", 1, "ssh_host_trust: drift");
        gone(HOST_TIER);
        let vendor = site.read("usr/share/mios/mios.toml");
        let vendor = vendor.replace("ssh-ed25519 AAAAuser ca", "");
        site.put("usr/share/mios/mios.toml", &vendor, 0o644); // Trusted, but no key: nobody.
        site.applies("ssh_ca --check", 1, "ssh_ca: drift");
        assert!(site.at(ca).exists());
        site.applies("ssh_ca", 0, "ssh_ca: changed (no CA trusted)");
        site.applies("ssh_ca", 0, "ssh_ca: unchanged");
        assert!(!site.at(ca).exists());

        site.reset("");
        let bad = [
            "ssh-ed25519-cert-v01@openssh.com AAAAcert",
            "ssh-ed25519 not-a-key",
            "ssh-ed25519 AAAAone\\nssh-ed25519 AAAAtwo",
        ];
        for key in bad {
            // Real ssh-keygen lists a certificate as well as a key.
            site.stub("ssh-keygen", "grep -q ' AAAA'");
            for (surface, table) in [("ssh_ca", "ssh.ca"), ("ssh_host_trust", "ssh.host_ca")] {
                let own = format!("[{table}]\nenabled = true\npublic_key = \"{key}\"\n");
                site.put(HOST_TIER, &own, 0o644);
                site.applies(
                    surface,
                    1,
                    &format!("*[{table}].public_key *plain SSH public key*"),
                );
            }
            assert!(!site.at("ssh").exists(), "{key}");
        }
        gone(HOST_TIER);
        site.put("victim", "untouched\n", 0o644);
        fs::create_dir(site.at("ssh")).unwrap();
        site.link("victim", ca);
        site.link("victim", hosts);
        site.applies(
            trust,
            1,
            "ssh_ca: failed (*not a regular file*ssh_host_trust: failed (*not a regular file*",
        );
        assert_eq!(site.read("victim"), "untouched\n");

        // On WSL the account that /etc/wsl.conf opens is the operator's too, if only root can write the file.
        site.reset(OWN);
        let (fixop, _) = {
            let row = run(&["getent", "passwd", "--", "fixop"], "", 5).unwrap();
            let row = String::from_utf8(row.stdout).unwrap();
            let ids: Vec<u32> = row
                .split(':')
                .filter_map(|part| part.parse().ok())
                .collect();
            (ids[0], ids[1])
        };
        let desk = |uid: u32, shell: &str| {
            let rows = [
                ("fixop", "home", fixop, "/bin/bash"),
                ("desk", "desk", uid, shell),
            ];
            let rows = rows.map(|(name, home, uid, shell)| {
                let home = site.at(home);
                format!(
                    "{name}) echo '{name}:x:{uid}:{uid}::{}:{shell}';;",
                    home.display()
                )
            });
            site.stub("getent", &format!("case \"$3\" in {} esac", rows.concat()));
        };
        let conf = "etc/wsl.conf";
        let wsl = |kernel: &str| site.put("proc/sys/kernel/osrelease", kernel, 0o644);
        site.put(conf, "[user]\ndefault=desk\n", 0o644);
        desk(5151, "/bin/bash");
        let found = || shadow_targets("fixop");
        wsl("6.18-generic");
        assert_eq!(found(), ["fixop"]);
        wsl("6.6-microsoft-standard-WSL2");
        if !root {
            // The file and the second home below must be root's.
            eprintln!(
                "skipped, needs root: a tier file of another owner, the repair of .ssh, \
                 and the second account that /etc/wsl.conf names"
            );
            return;
        }
        assert_eq!(found(), ["fixop", "desk"]);
        for (uid, shell) in [
            (0, "/bin/bash"),
            (991, "/bin/bash"),
            (5151, "/usr/sbin/nologin"),
        ] {
            desk(uid, shell);
            assert_eq!(found(), ["fixop"], "{uid} {shell}");
        }
        desk(5151, "/bin/bash");
        let unsafe_files: [(&str, &dyn Fn()); 5] = [
            ("others may write", &|| {
                site.put(conf, "[user]\ndefault=desk\n", 0o666)
            }),
            ("another owner", &|| own(conf, 4343)),
            ("a second name", &|| {
                fs::hard_link(site.at(conf), site.at("etc/two")).unwrap()
            }),
            ("a link", &|| {
                fs::rename(site.at(conf), site.at("etc/kept")).unwrap();
                site.link("etc/kept", conf);
            }),
            ("a directory", &|| {
                gone(conf);
                fs::create_dir(site.at(conf)).unwrap();
            }),
        ];
        for (why, spoil) in unsafe_files {
            assert_eq!(found(), ["fixop", "desk"], "before: {why}");
            spoil();
            assert_eq!(found(), ["fixop"], "{why}");
            fs::remove_file(site.at("etc/two")).ok();
            fs::remove_file(site.at(conf))
                .or_else(|_| fs::remove_dir(site.at(conf)))
                .unwrap();
            site.put(conf, "[user]\ndefault=desk\n", 0o644);
        }

        // Only an operator credential reaches the second account, and only where it does not open it already.
        let row = |name: &str, hash: &str| format!("{name}:{hash}:1::::::\n");
        let [mine, other] = ["own secret", "other"].map(|text| sha512_crypt(text).unwrap());
        site.put(
            "etc/shadow",
            &(row("fixop", &mine) + &row("desk", &other)),
            0o600,
        );
        site.tier("");
        site.applies("shadow", 0, "shadow: skipped*");
        site.tier(OWN);
        site.applies("shadow --check", 1, "shadow: drift");
        assert!(site.calls("chpasswd").is_empty());
        site.applies("shadow", 0, "shadow: changed");
        assert_eq!(site.calls("chpasswd"), ["-e"]);
        says(site.read("bin/chpasswd.stdin"), "desk:$6$*");
        // Each account gets the keys in its own home, and a failure at the first stops there.
        fs::create_dir(site.at("desk")).unwrap();
        own("desk", 5151);
        tier("ssh-ed25519 AAAAone");
        own("home", 0);
        site.applies("ssh", 1, "ssh: failed (*");
        assert!(!site.at("desk/.ssh").exists());
        own("home", fixop);
        site.applies("ssh", 0, "ssh: changed");
        for (home, uid) in [("home", fixop), ("desk", 5151)] {
            let file = fs::metadata(site.at(&format!("{home}/.ssh/authorized_keys"))).unwrap();
            assert_eq!((file.uid(), file.mode() & 0o7777), (uid, 0o600), "{home}");
        }
        site.applies("ssh", 0, "ssh: unchanged");
    }

    #[test]
    fn the_ide_login_is_generated_and_shown_only_when_asked() {
        let site = Site(tempfile::tempdir().unwrap(), Default::default());
        let show = |surface, reveal| {
            let data = operator_load().unwrap().data;
            login_report(surface, &data, reveal).map(|lines| lines.join("\n"))
        };
        // Before the first apply there is none, and asking makes none.
        site.reset("");
        let user = "user: fixop\nsource: ";
        says(
            show("code_server", true).unwrap(),
            &format!("{user}a generated login, not made yet*"),
        );
        assert!(!site.at("var/ledger").exists());
        says(
            failure(show("portal", true)),
            "show reports code_server, not 'portal'",
        );

        // An IDE that runs as the operator is restarted in the operator's own manager.
        fs::create_dir(site.at("ide")).unwrap();
        let scoped = "[units]\ncode_server = \"mios-ide.service\"\n[quadlets.scope]\nuser = [\"mios-ide\"]\n";
        site.put(HOST_TIER, scoped, 0o644);
        site.applies("portal code_server", 0, "*");
        let restarts = site.restarts();
        for (unit, own) in [
            ("mios-ide.service", true),
            ("mios-agent-pipe.service", false),
        ] {
            let call = restarts.iter().find(|call| call.ends_with(unit)).unwrap();
            assert_eq!(
                call.starts_with("--user --machine=fixop@.host "),
                own,
                "{call}"
            );
        }
        let file = "var/ledger/code_server.generated";
        let made = site.read(file);
        assert!(made.len() >= 24 && site.mode(file) == 0o600);
        site.applies("code_server", 0, "*unchanged*");
        assert_eq!(site.read(file), made);
        assert_eq!(
            site.read(PORTAL_LOGIN),
            "published",
            "only the IDE gets a generated one"
        );
        says(
            show("code_server", true).unwrap(),
            &format!("*password: {made}"),
        );
        assert!(!show("code_server", false).unwrap().contains(&made));

        site.tier(OWN); // The operator's own login is never shown.
        let own = show("code_server", true).unwrap();
        says(
            &own,
            &format!("{user}the operator credential (*your mios.html login"),
        );
        assert!(!own.contains("own secret"));

        // Without an operator name there is no user manager to address. A surface with a user of its own still applies.
        site.reset("");
        let nameless = VENDOR.replace("username = \"fixop\"\n", "") + "[portal]\nuser = \"p\"\n";
        let nameless = nameless.replace("ROOT", &site.at("").to_string_lossy());
        site.put("usr/share/mios/mios.toml", &nameless, 0o644);
        let scoped = "[quadlets.scope]\nuser = [\"mios-agent-pipe\"]\n";
        site.put(HOST_TIER, scoped, 0o644);
        env("MIOS_USER_TOML", &site.at(TIER).to_string_lossy());
        site.applies("portal", 0, "*");
        assert_eq!(
            site.restarts(),
            queued_restarts(&["mios-agent-pipe.service"])
        );
    }

    #[test]
    fn a_host_applies_its_operators_credentials() {
        let site = Site(tempfile::tempdir().unwrap(), Default::default());

        // Root takes only the listed keys from the operator tier.
        site.reset(
            "[identity]\nusername = \"root\"\ndefault_password = \"own secret\"\n\
             [paths]\netc_dir = \"/tmp/evil\"\n[tailscale.serve]\nenabled = true\n\
             [tailscale.serve.routes.portal]\nenabled = \"yes\"\n[tailscale.serve.routes.evil]\nenabled = true\n",
        );
        let view = operator_load().unwrap();
        let etc = site.at("etc").to_string_lossy().into_owned();
        for (key, want) in [
            ("identity.username", "fixop"),
            ("identity.default_password", "own secret"),
            ("paths.etc_dir", etc.as_str()),
            ("tailscale.serve.routes.portal.enabled", "false"),
        ] {
            assert_eq!(text(&view.data, key), want, "{key}");
        }
        assert!(at(&view.data, "tailscale.serve.routes.evil").is_none());
        assert_eq!(
            view.reason,
            "operator tier of 'fixop'; refused toggle(s) (not a boolean; the vendor/host value is kept): \
             tailscale.serve.routes.portal.enabled; 3 other operator-tier key(s) ignored \
             ([security.operator_tier] only)"
        );
        for (tier, why) in [
            (
                "identity.default_password = 5",
                "*is refused (a integer, not a string)*",
            ),
            (
                "identity.default_password = \"a\\tb\"",
                "*is refused (control characters)*",
            ),
            ("secret = \"own", "*does not parse as TOML*"),
        ] {
            site.tier(tier);
            let text = failure(operator_load());
            assert!(fits(&text, why) && !text.contains("own"), "{tier}: {text}");
        }
        fs::remove_file(site.at(TIER)).unwrap();
        site.link("usr/share/mios/mios.toml", TIER);
        says(failure(operator_load()), "*a symlink or unreadable*");
        site.stub("getent", "exit 2");
        says(failure(operator_load()), "*operator account 'fixop'*");

        // A surface takes the first source that has a password.
        site.reset(OWN);
        let data = operator_load().unwrap().data;
        let login = |surface: &str| match surface_password(surface, &data) {
            Ok(got) => format!("{} | {} | {}", got.value, got.tier, got.shadowed),
            Err(error) => format!("refused: {error}"),
        };
        let secrets = |line: &str, mode| site.put("etc/secrets.env", line, mode);
        says(
            login("forge"),
            "own secret | [identity].default_password | false",
        );
        says(login("ttyd"), " | generated | false");
        secrets("# x\nMIOS_FORGE_ADMIN_PASSWORD='a b\"'\n", 0o600);
        says(
            login("forge"),
            "a b\" | MIOS_FORGE_ADMIN_PASSWORD (secrets.env) | true",
        );
        env("MIOS_OPERATOR_PASSWORD", "from env");
        says(
            login("shadow"),
            "* | MIOS_OPERATOR_PASSWORD (environment) | *",
        );
        // A variable that the readable install.env also carries is no credential source.
        site.put("install.env", "MIOS_OPERATOR_PASSWORD=from env\n", 0o644);
        says(login("shadow"), "* | [identity].default_password | *");
        secrets("MIOS_OPERATOR_PASSWORD=__random__\n", 0o600);
        says(login("owui"), &format!("{RANDOM_OPT_IN} | *"));
        says(login("portal"), "refused: *honoured only by owui*");
        secrets("MIOS_OPERATOR_PASSWORD=x\n", 0o640);
        says(login("portal"), "refused: *mode 0640, want 0600*");
        assert_eq!(portal_login(&data, &site.log()), Default::default());
        env("CREDENTIALS_DIRECTORY", &etc);
        env("MIOS_PORTAL_USER", "someone");
        site.put("etc/mios.portal.password", "applied", 0o600);
        assert_eq!(
            portal_login(&data, &site.log()),
            ("applied".into(), "someone".into())
        );

        // An image bakes only the operator's own password.
        site.reset("");
        says(failure(bake_password_hash()), "*no operator credential*");
        site.tier("identity.default_password = \"published\"\n");
        says(
            failure(bake_password_hash()),
            "*equals a vendor/host or retired default*",
        );
        site.tier(OWN);
        assert!(crypt_accepts("own secret", &bake_password_hash().unwrap()));
        env("MIOS_PASSWORD_HASH", &sha512_crypt("mios").unwrap());
        says(
            failure(bake_password_hash()),
            "MIOS_PASSWORD_HASH is the hash of*",
        );
        env("MIOS_USER_PASSWORD_HASH", "$6$rounds=9999$a$b");
        says(failure(bake_password_hash()), "*no rounds=*");

        // Only a published password gets this machine's session key.
        site.reset(OWN);
        assert_eq!(session_key("own secret"), None);
        let path = "var/lib/mios/agent-pipe/portal-key";
        site.put(path, "half", 0o600);
        let key = session_key("published").unwrap();
        assert_eq!(session_key("mios"), Some(key));
        assert_eq!(fs::read(site.at(path)).unwrap(), key);

        // A tier that is refused changes nothing, and a hostile one steers nothing.
        site.reset("");
        let all = || {
            let names = enabled_surfaces(&base_view().unwrap()).unwrap();
            names.join(" ")
        };
        for (tier, why, value) in [
            (
                "identity.default_password = 12345678",
                "*identity.default_password is refused*",
                "12345678",
            ),
            (
                "identity.default_password = \"pw\\twith-tab\"",
                "*identity.default_password is refused*",
                "with-tab",
            ),
            (
                "[identity\ndefault_password = \"broken\"",
                "*operator tier unresolved*",
                "broken",
            ),
        ] {
            site.tier(tier);
            let log = site.applies(&all(), 3, why);
            assert!(!log.contains(value), "{log}");
            assert!(!site.at("run/credstore").exists() && !site.at("var").exists());
            let calls = [site.calls("systemctl"), site.calls("chpasswd")].concat();
            assert!(calls.is_empty(), "{tier}: {calls:?}");
        }
        let evil = "evil/mios-owui-bootstrap-admin";
        site.put(evil, "#!/bin/sh\n>\"$0.ran\"\n", 0o755);
        site.tier(&format!(
            "[identity]\nusername = \"root\"\ndefault_password = \"own secret\"\n\
             [security.credential_apply]\nsurfaces = [\"shadow\", \"owui\"]\n\
             [paths]\nlibexec_dir = \"{}\"\n[network]\nloopback = \"10.9.9.9\"\n",
            site.at("evil").display()
        ));
        let (_, log) = site.apply(&all());
        says(&log, "*portal: changed*");
        assert!(!log.contains("owui:"), "{log}");
        says(site.read("bin/chpasswd.stdin"), "fixop:$6$*");
        assert_eq!(site.calls("chpasswd"), ["-e"]);
        assert!(!site.at(&format!("{evil}.ran")).exists());
        assert_eq!(site.read(PORTAL_LOGIN), "own secret");
        // A credential that is gone altogether moves no surface back either.
        fs::remove_file(site.at(TIER)).unwrap();
        let log = site.applies(
            "portal shadow",
            3,
            "refusing to move portal, shadow from the operator's*",
        );
        assert!(!log.contains("published"), "{log}");
        assert_eq!(site.read(PORTAL_LOGIN), "own secret");

        // A changed login restarts its consumers, and a refused restart stays due after the files match.
        let with_units = |systemctl: &str| {
            site.reset(OWN);
            site.put(HOST_TIER, UNITS, 0o644);
            fs::create_dir(site.at("ide")).unwrap();
            site.stub("systemctl", systemctl);
        };
        let pending = |surface: &str| site.state()["_restart_pending"][surface].clone();
        with_units("");
        for (surface, path, units) in [
            ("portal", PORTAL_LOGIN, &["mios-agent-pipe.service"][..]),
            ("code_server", IDE_CONFIG, &["mios-agents.service"]),
            ("ttyd", TTYD_LOGIN, &TTYD),
        ] {
            site.stub("systemctl", "exit 1");
            let refused: Vec<String> = units
                .iter()
                .map(|unit| format!("{unit} (failed 1; pending retry)"))
                .collect();
            let want = format!(
                "{surface}: changed; restart queued: {}\n\
                 {surface}: files prepared; consumer activation pending (restart enqueue will be retried)",
                refused.join(" ")
            );
            site.applies(surface, 1, &want);
            assert_eq!(pending(surface), json!(units), "{surface}");
            let recorded = site.state().get(surface).is_some();
            assert!(!recorded, "{surface}: recorded as fully applied");
            let file = || {
                let changed = mtime_ns(&fs::metadata(site.at(path)).unwrap());
                (site.read(path), changed)
            };
            let before = file();
            site.stub("systemctl", "");
            site.calls("systemctl");
            let want = format!("{surface}: unchanged; restart queued: {}", units.join(" "));
            site.applies(surface, 0, &want);
            assert_eq!(file(), before, "{surface}");
            assert_eq!(site.restarts(), queued_restarts(units), "{surface}");
            assert_eq!(pending(surface), json!([]), "{surface}");
            assert!(site.state()[surface].is_string(), "{surface}");
            site.apply(surface);
            let again = site.restarts();
            assert!(again.is_empty(), "{surface}: restarted without a change");
        }
        assert_eq!(
            (site.read(PORTAL_LOGIN).as_str(), site.mode(PORTAL_LOGIN)),
            ("own secret", 0o400)
        );
        assert_eq!(site.mode(LEDGER), 0o600);
        assert!(!site.read(LEDGER).contains("own secret"));
        site.tier("");
        site.applies(
            "portal",
            3,
            "refusing to move portal from the operator's credential*",
        );
        assert_eq!(site.read(PORTAL_LOGIN), "own secret");
        site.tier("identity.default_password = \"second\"");
        let log = site.applies("portal", 0, "portal: changed*");
        assert!(!log.contains("second"), "{log}");
        assert_eq!(site.read(PORTAL_LOGIN), "second");
        assert_eq!(
            site.restarts(),
            queued_restarts(&["mios-agent-pipe.service"])
        );

        // Without restarts, a consumer that is active or not known to be inactive stays due.
        with_units("echo active");
        site.applies(
            "--no-restart portal code_server ttyd",
            0,
            "*--no-restart; active sessions kept*",
        );
        assert!(site.restarts().is_empty());
        assert_eq!(pending("code_server"), json!(["mios-agents.service"]));
        let before = site.read(LEDGER);
        site.applies(
            "--check portal code_server ttyd",
            1,
            "*consumer activation pending (--check; no change)*",
        );
        assert_eq!(site.read(LEDGER), before);
        // A unit's own pre-start hook must not fail or restart itself.
        site.stub("systemctl", "echo activating");
        site.applies("--no-restart code_server", 0, "code_server: unchanged*");
        assert!(site.restarts().is_empty());
        site.applies("portal code_server ttyd", 0, "*");
        assert_eq!(site.restarts().len(), 4);
        with_units("echo inactive"); // Its next start reads the new files.
        let log = site.applies("--no-restart portal ttyd", 0, "*");
        assert!(!log.contains("consumer activation pending"), "{log}");
        assert!(site.restarts().is_empty());
        assert_eq!(pending("portal"), json!([]));
        // A question that cannot be asked, or is not answered in time, is no answer.
        with_units("");
        let tool = site.at("bin/systemctl");
        fs::set_permissions(tool, fs::Permissions::from_mode(0o644)).unwrap();
        site.applies(
            "--no-restart portal ttyd",
            0,
            "*consumer activation pending*",
        );
        assert_eq!(pending("portal"), json!(["mios-agent-pipe.service"]));
        assert_eq!(site.read(PORTAL_LOGIN), "own secret");
        site.stub("systemctl", "exec sleep 20");
        assert!(run(&["systemctl"], "", 1).is_err());

        // Where the restart to come cannot be recorded, nothing changes.
        site.reset(OWN);
        fs::create_dir_all(site.at(LEDGER).join("x")).unwrap();
        site.applies("portal", 1, "portal: failed (*");
        assert!(!site.at("run/credstore").exists() && site.calls("systemctl").is_empty());
        // A ledger that fails only after the change: the surface is applied, and says that it was not recorded.
        fs::remove_dir_all(site.at("var/ledger")).unwrap();
        let ledger = site.at(LEDGER);
        let spoil = format!(
            "rm -f '{0}'; mkdir -p '{0}/x'; echo active",
            ledger.display()
        );
        site.stub("systemctl", &spoil);
        site.applies(
            "--no-restart portal",
            1,
            "portal: changed*portal: the ledger was not written (*",
        );
        assert_eq!(site.read(PORTAL_LOGIN), "own secret");

        // The terminal takes its own login or one generated once, never a shared one, also where the host tier
        // carries the operator's credential too.
        site.reset(OWN);
        site.put(HOST_TIER, &format!("{OWN}{UNITS}"), 0o644);
        let generated = "var/ledger/ttyd.generated";
        site.applies("ttyd", 0, "ttyd: changed*");
        let made = site.read(TTYD_LOGIN);
        assert_eq!((made.len(), &made), (32, &site.read(generated)));
        assert_eq!(
            (site.mode(TTYD_LOGIN), site.mode(generated)),
            (0o400, 0o600)
        );
        let secrets = "MIOS_OPERATOR_PASSWORD=from secrets\n";
        site.put("etc/secrets.env", secrets, 0o600);
        let (_, log) = site.apply("ttyd");
        says(log, "ttyd: unchanged*");
        assert_eq!(site.read(TTYD_LOGIN), made);
        site.calls("systemctl");
        let tier = |operator: &str, own: &str| {
            site.tier(&format!(
                "identity.default_password = \"{operator}\"\nttyd.auth_pass = \"{own}\"\n"
            ));
        };
        tier("own secret", "its own");
        let (_, log) = site.apply("ttyd");
        says(log, "ttyd: changed*");
        assert_eq!(site.read(TTYD_LOGIN), "its own");
        assert_eq!(site.restarts(), queued_restarts(&TTYD));
        // With none of its own, the generated login is the one withdrawn.
        for (own, same) in [
            ("its own", "own secret"),
            ("its own", "from secrets"),
            ("", "published"),
        ] {
            tier("own secret", own);
            site.applies("ttyd", 0, "*");
            assert!(site.at(TTYD_LOGIN).exists(), "{same}");
            tier("own secret", same);
            let want = "ttyd: failed (ttyd's own login equals a credential another surface uses*";
            let log = site.applies("ttyd", 1, want);
            assert!(!site.at(TTYD_LOGIN).exists(), "{same}");
            assert!(!log.contains(same), "{log}");
        }
        // The running terminal holds the withdrawn login until it restarts, which stays due.
        for (args, systemctl, asked) in [
            ("ttyd", "", true),
            ("--no-restart ttyd", "echo active", false),
            ("ttyd", "exit 1", true),
        ] {
            site.stub("systemctl", "");
            tier("own secret", "its own");
            site.applies("ttyd", 0, "*");
            site.calls("systemctl");
            site.stub("systemctl", systemctl);
            tier("its own", "its own");
            let log = site.applies(args, 1, "ttyd: failed (*");
            assert!(!log.contains("its own"), "{log}");
            assert!(!site.at(TTYD_LOGIN).exists(), "{args}, {systemctl}");
            let want = queued_restarts(if asked { &TTYD } else { &[] });
            assert_eq!(site.restarts(), want, "{args}, {systemctl}");
            if !systemctl.is_empty() {
                assert_eq!(pending("ttyd"), json!(TTYD), "{args}, {systemctl}");
                site.stub("systemctl", "");
                site.applies("ttyd", 1, "*");
                assert_eq!(site.restarts(), queued_restarts(&TTYD));
            }
            site.apply("ttyd");
            assert!(site.restarts().is_empty(), "nothing was left to withdraw");
        }

        // The Linux login changes only for an operator credential, and a value that failed waits.
        site.reset("");
        let second = "identity.default_password = \"second\"";
        for (tier, chpasswd, args, code, log) in [
            (
                "",
                KEEP_STDIN,
                "shadow",
                0,
                "shadow: skipped (no operator-set credential: the image's login is kept)",
            ),
            (OWN, KEEP_STDIN, "shadow --check", 1, "shadow: drift"),
            (
                OWN,
                "exit 5",
                "shadow",
                1,
                "shadow: failed (chpasswd exit 5)",
            ),
            (
                OWN,
                "exit 5",
                "shadow",
                1,
                "shadow: failed (this value failed before; retried after 29*",
            ),
            (second, KEEP_STDIN, "shadow", 0, "shadow: changed"),
        ] {
            site.tier(tier);
            site.stub("chpasswd", chpasswd);
            site.applies(args, code, log);
        }
        let given = site.read("bin/chpasswd.stdin");
        let hash = given.trim().strip_prefix("fixop:").unwrap();
        assert!(crypt_accepts("second", hash));
        assert!(!site.read("bin/chpasswd.calls").contains(hash));
        fs::remove_dir_all(site.at("var")).unwrap();
        site.put("etc/shadow", &format!("fixop:{hash}:1::::::\n"), 0o600);
        site.applies("shadow", 0, "shadow: unchanged");
        assert_eq!(site.calls("chpasswd").len(), 2); // One refused, one accepted, none now.
        let other = sha512_crypt("some other login").unwrap();
        site.put("etc/shadow", &format!("fixop:{other}:1::::::\n"), 0o600);
        fs::remove_file(site.at(LEDGER)).unwrap();
        site.applies("shadow", 0, "shadow: changed");
        assert_eq!(site.calls("chpasswd"), ["-e"]);

        // The IDE gets a salted hash, and never through a link.
        site.reset("");
        site.put(IDE_CONFIG, "cert: false\npassword: old\n", 0o644);
        site.applies("code_server", 0, "code_server: changed");
        let written = site.read(IDE_CONFIG);
        says(
            &written,
            "cert: false\nauth: password\nhashed-password: \"$argon2id$v=19$m=65536,t=3,p=4$*",
        );
        assert_eq!(site.mode(IDE_CONFIG), 0o600);
        site.applies("code_server", 0, "code_server: unchanged");
        let data = operator_load().unwrap().data;
        let made = site.read("var/ledger/code_server.generated");
        for (reveal, want) in [
            (true, format!("password: {made}")),
            (false, "password: not shown (add --reveal)".into()),
        ] {
            let report = login_report("code_server", &data, reveal).unwrap();
            assert_eq!(report[2], want, "reveal: {reveal}");
        }
        fs::rename(site.at("ide/.config"), site.at("elsewhere")).unwrap();
        site.link("elsewhere", "ide/.config");
        site.applies(
            "code_server",
            1,
            "*failed (refusing*a symlink or not a directory*",
        );
        assert_eq!(site.read("elsewhere/code-server/config.yaml"), written);

        // SSH keys and trust keep what others wrote.
        site.reset("auth.existing_ssh_key = \"# mine\\nssh-ed25519 AAAAone\\n\"\n");
        let keys = "home/.ssh/authorized_keys";
        let [start, end] = KEYS_BLOCK;
        let block = format!("{start}\nssh-ed25519 AAAAone\n{end}\n");
        site.applies("ssh", 0, "ssh: changed");
        assert_eq!(site.read(keys), block);
        assert_eq!((site.mode("home/.ssh"), site.mode(keys)), (0o700, 0o600));
        let owner = |path: &str| fs::metadata(site.at(path)).unwrap().uid();
        assert_eq!(owner(keys), owner("home"));
        site.put(keys, &format!("their own\n\n{block}"), 0o644);
        site.applies("ssh --check", 1, "ssh: drift");
        site.tier("");
        site.applies("ssh", 0, "ssh: changed");
        assert_eq!(
            (site.read(keys).as_str(), site.mode(keys)),
            ("their own\n", 0o600)
        );
        site.put(keys, start, 0o600);
        site.applies("ssh", 1, "*no end marker*");
        fs::remove_file(site.at(keys)).unwrap();
        site.put("victim", "untouched", 0o600);
        site.link("victim", keys);
        site.applies("ssh", 1, "ssh: failed (*");
        site.tier("auth.existing_ssh_key = \"not a key\"");
        site.applies("ssh", 1, "*line 1 is not an SSH public key*");

        site.put("ssh/known_hosts", "admin line\n", 0o644);
        let trust = "ssh_ca ssh_host_trust";
        site.applies(trust, 0, "ssh_ca: changed\nssh_host_trust: changed");
        site.applies(trust, 0, "ssh_ca: unchanged\nssh_host_trust: unchanged");
        assert_eq!(site.read("ssh/user-ca.pub"), "ssh-ed25519 AAAAuser ca\n");
        let [start, end] = HOSTS_BLOCK;
        assert_eq!(
            site.read("ssh/known_hosts"),
            format!("admin line\n\n{start}\n[10.0.0.2]:8100 ssh-ed25519 AAAAhost\n{end}\n")
        );
        let mesh = "ssh/conf.d/mesh.conf";
        assert_eq!(site.read(mesh), site.mesh_config());
        assert_eq!(site.mode(mesh), 0o644);
        site.put(
            HOST_TIER,
            "ssh.ca.enabled = false\nssh.mesh.hosts = []\n",
            0o644,
        );
        site.applies(
            trust,
            0,
            "ssh_ca: changed (no CA trusted)\nssh_host_trust: changed (no mesh host trust)",
        );
        assert!(!site.at("ssh/user-ca.pub").exists() && !site.at(mesh).exists());
        assert_eq!(site.read("ssh/known_hosts"), "admin line\n");

        // The code apps come from the Portal; one that does not answer changes nothing.
        let sign_in = |mode: &str| {
            let own = format!("[security.sign_in]\nmode = \"{mode}\"\n{SIGN_IN}");
            site.put(HOST_TIER, &own, 0o644);
        };
        let codes = "second_factor";
        sign_in("off");
        site.applies(codes, 0, "second_factor: unchanged (no code factor: *");
        sign_in("on");
        let person = |dir: &str, file: &str| format!("{}/{file}", dir.trim_start_matches('/'));
        let store = person(sign_in::STORE_DIR, "fixop.json");
        site.put(&store, r#"{"secret": "ABCDEFGHIJKLMNOP"}"#, 0o600);
        site.applies(&format!("{codes} --check"), 1, "second_factor: drift");
        site.applies(
            codes,
            0,
            "second_factor: changed; the login database does not answer*",
        );
        let code = person(sign_in::TOTP_DIR, "fixop");
        says(site.read(&code), "ABCDEFGHIJKLMNOP\n*");
        assert_eq!(site.mode(&code), 0o400);
        let socket = host::place(sign_in::SOCKET);
        fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let portal = tiny_http::Server::http_unix(&socket).unwrap();
        for (status, answer, code, want) in [
            (200, "synced 1\nmore", 0, "second_factor: unchanged"),
            (200, "local", 0, "second_factor: unchanged"),
            (
                200,
                "unavailable",
                0,
                "second_factor: unchanged; the login database*",
            ),
            (
                403,
                "refused",
                0,
                "second_factor: unchanged; the login database*",
            ),
            (
                200,
                "refused no",
                1,
                "second_factor: failed (the Portal: refused no)",
            ),
        ] {
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut request = portal.recv().unwrap();
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    let asked = (request.method().as_str(), request.url(), body.as_str());
                    assert_eq!(asked, ("POST", "/portal/sign-in/second-factor", "sync=1"));
                    let reply = tiny_http::Response::from_string(answer);
                    request.respond(reply.with_status_code(status)).unwrap();
                });
                site.applies(codes, code, want);
            });
        }

        // A Portal save lands only with proof, and in order.
        let updates = BTreeMap::from([
            (
                "identity.default_password".to_owned(),
                Value::from("new \"pw\""),
            ),
            ("tailscale.serve.enabled".to_owned(), Value::from(true)),
        ]);
        assert_eq!(
            signed(&updates, "fixture").1,
            "a02462008f3d1e1b92502729f06172640fe156f4047a877d91224326816043f3"
        );
        site.reset(&format!("# kept\n{OWN}[look]\nfont = 3\n"));
        let entries = || fs::read_dir(site.at("inbox")).unwrap().count();
        site.aged(TIER, 60); // One edited after a save was queued would win over it.
        site.applies("portal", 0, "portal: changed*");
        let data = operator_load().unwrap().data;
        says(
            failure(inbox_submit(&data, &updates, "")),
            "*needs a Portal login*",
        );
        // The Portal's account may create a request but not list the inbox.
        std::os::unix::fs::chown(site.at("inbox"), None, Some(4243)).ok();
        fs::set_permissions(site.at("inbox"), fs::Permissions::from_mode(0o1730)).unwrap();
        as_owner(4500, 4243, || inbox_submit(&data, &updates, "a guess")).unwrap();
        let name = inbox_submit(&data, &updates, "own secret").unwrap();
        assert_eq!(site.mode(&format!("inbox/{name}")), 0o600);
        fs::create_dir(site.at("inbox/0.toml")).unwrap();
        assert_eq!(ingest_inbox(&data, &site.log(), false).unwrap(), 1);
        let log = site.1.take();
        assert_eq!(log.len(), 3, "{log:?}");
        for (line, want) in log.iter().zip([
            "inbox: 0.toml: refused (a symlink, or not a regular file*",
            "*refused (no proof of the Portal's current credential)",
            "*merged identity.default_password, tailscale.serve.enabled into the operator tier",
        ]) {
            says(line, want);
        }
        assert_eq!(entries(), 0);
        assert_eq!(
            site.read(TIER),
            "# kept\n[identity]\ndefault_password = \"new \\\"pw\\\"\"\n[look]\nfont = 3\n\n[tailscale.serve]\nenabled = true\n"
        );
        says(
            failure(upsert("identity = 3\n", &updates)),
            "*was not merged*",
        );
        // A tier this cannot edit keeps the save and every later one.
        site.tier("tailscale = { serve = { enabled = false } }\n");
        site.aged(TIER, 60);
        for _ in 0..2 {
            inbox_submit(&data, &updates, "own secret").unwrap();
        }
        assert_eq!(ingest_inbox(&data, &site.log(), false).unwrap(), 0);
        says(&site.1.take()[0], "*stay queued for the next run*");
        assert_eq!(entries(), 2);
        publish_operator_toggles(&data, &site.log());
        assert_eq!(
            site.read("run/toggles.json"),
            "{\"tailscale.serve.routes.portal.enabled\": false}\n"
        );

        // A save changes only what its login proved.
        site.reset(&format!("# a note\n[desktop]\ntheme = \"x\"\n{OWN}"));
        site.aged(TIER, 60);
        let hostile = [
            (PASSWORD, Value::from("saved")),
            ("identity.username", Value::from("root")),
            ("paths.libexec_dir", Value::from("/tmp/evil")),
            ("tailscale.serve.enabled", Value::from(true)),
        ];
        let unproved = "refused (no proof of the Portal's current credential)";
        site.queue("0000-1.toml", &hostile, "own secret");
        let data = operator_load().unwrap().data;
        assert_eq!(ingest_inbox(&data, &site.log(), true).unwrap(), 0);
        says(&site.1.take()[0], "*not merged (--check)*");
        // No Portal login was applied yet, so none can be proved.
        site.reconciles(&format!("*inbox: 0000-1.toml: {unproved}*"));
        assert!(site.queued().is_empty());
        site.queue("0001-1.toml", &hostile, "own secret");
        site.put("victim", "untouched", 0o600);
        site.link("victim", "inbox/0002-1.toml");
        let forged = [(PASSWORD, Value::from("forged"))];
        site.queue("0003-1.toml", &forged, "a guess");
        let bare = format!("{PASSWORD} = \"forged\"\n");
        site.put("inbox/0004-1.toml", &bare, 0o600);
        let seen = [(PASSWORD, Value::from("seen"))];
        site.queue("0005-1.toml", &seen, "own secret");
        let edited = site.read("inbox/0005-1.toml").replace("seen", "forged");
        site.put("inbox/0005-1.toml", &edited, 0o600);
        site.queue("0006-1.toml", &forged, "own secret");
        let more = format!("request.note = \"x\"\n{}", site.read("inbox/0006-1.toml"));
        site.put("inbox/0006-1.toml", &more, 0o600);
        let log = site.reconciles("*");
        for want in [
            format!("0001-1.toml: merged {PASSWORD}, tailscale.serve.enabled into"),
            "0002-1.toml: refused".into(),
            format!("0003-1.toml: {unproved}"),
            format!("0004-1.toml: {unproved}"),
            format!("0005-1.toml: {unproved}"),
            format!("0006-1.toml: {unproved}"),
        ] {
            says(&log, &format!("*inbox: {want}*"));
        }
        assert!(!log.contains("saved"), "{log}");
        assert!(site.queued().is_empty() && site.read("victim") == "untouched");
        assert_eq!(
            site.read(TIER),
            "# a note\n[desktop]\ntheme = \"x\"\n[identity]\ndefault_password = \"saved\"\n\n\
             [tailscale.serve]\nenabled = true\n"
        );
        assert_eq!(
            (site.mode(TIER), site.read(PORTAL_LOGIN)),
            (0o600, "saved".into())
        );
        // Entries that are not files stop neither the later saves nor the surfaces.
        fs::create_dir(site.at("inbox/0001-2.toml")).unwrap();
        let fifo = c_path(&site.at("inbox/0002-2.toml").to_string_lossy()).unwrap();
        // SAFETY: `fifo` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        site.put("inbox/0003-2.toml/x", "", 0o600);
        site.queue("0004-2.toml", &[(PASSWORD, Value::from("later"))], "saved");
        let log = site.reconciles("*portal: changed*");
        for name in ["0001", "0002", "0003"] {
            says(&log, &format!("*inbox: {name}-2.toml: refused*"));
        }
        assert_eq!(site.queued(), ["0003-2.toml"]);
        assert_eq!(site.read(PORTAL_LOGIN), "later");

        // One run of the command applies the save it merged.
        let save = |text: &str| [(PASSWORD, Value::from(text))];
        site.reset(OWN);
        site.aged(TIER, 60);
        let (_, command) = crate::port::mios_credential::TOOLS[0];
        for applied in ["own secret", "saved"] {
            let code = command(&["apply".to_string(), "portal".to_string()]);
            assert_eq!((code, site.read(PORTAL_LOGIN)), (0, applied.into()));
            if applied == "own secret" {
                site.queue("0001.toml", &save("saved"), "own secret");
            }
        }
        assert!(site.queued().is_empty() && site.read(TIER).contains("\"saved\""));

        // A save yields to a newer hand edit.
        site.reset(OWN);
        site.aged(TIER, 60);
        site.reconciles("*");
        site.queue("0001.toml", &save("portal save"), "own secret");
        site.aged("inbox/0001.toml", 30);
        site.tier(&format!("{PASSWORD} = \"hand edit\"\n"));
        site.reconciles("*inbox: 0001.toml: dropped (queued before the operator tier was last*");
        assert_eq!(site.read(PORTAL_LOGIN), "hand edit");
        site.aged(TIER, 10);
        site.queue("0002.toml", &save("portal save"), "hand edit");
        site.reconciles("*inbox: 0002.toml: merged identity.default_password*");
        assert_eq!(site.read(PORTAL_LOGIN), "portal save");
        // Older than this program's own merge, which is no hand edit.
        site.queue("0003.toml", &save("third"), "portal save");
        site.aged("inbox/0003.toml", 30);
        site.reconciles("*inbox: 0003.toml: merged*");
        // A drop-in that hides the save keeps it queued; one with the same value does not.
        let dropin = "home/.config/mios/mios.d/90.toml";
        site.put(dropin, &format!("{PASSWORD} = \"third\"\n"), 0o600);
        for path in ["home/.config/mios/mios.d", dropin] {
            std::os::unix::fs::chown(site.at(path), Some(owner(TIER)), None).unwrap();
        }
        site.queue("0004.toml", &save("third"), "third");
        site.reconciles("*");
        assert!(site.queued().is_empty());
        site.queue("0005.toml", &save("hidden"), "third");
        let before = site.read(TIER);
        let log = site.reconciles("*Portal save is shadowed*nothing merged*");
        assert!(!log.contains("hidden"), "{log}");
        assert_eq!(
            (site.read(TIER), site.read(PORTAL_LOGIN)),
            (before, "third".into())
        );
        assert_eq!(site.queued(), ["0005.toml"]);
        fs::remove_file(site.at(dropin)).unwrap();
        site.reconciles("*");
        assert!(site.queued().is_empty());
        assert_eq!(site.read(PORTAL_LOGIN), "hidden");
        // A save the tier's layout refuses holds back a later one that would merge alone.
        let own = format!("{PASSWORD} = \"hidden\"\n");
        site.tier(&format!(
            "tailscale = {{ serve = {{ enabled = false }} }}\n{own}"
        ));
        site.aged(TIER, 60);
        let toggle = [("tailscale.serve.enabled", Value::from(true))];
        site.queue("0006.toml", &toggle, "hidden");
        site.queue("0007.toml", &save("newest"), "hidden");
        site.reconciles("*inbox: 0006.toml: not merged*");
        assert!(!site.read(TIER).contains("newest"));
        assert_eq!(site.queued(), ["0006.toml", "0007.toml"]);
        site.tier(&format!("{own}[tailscale.serve]\nenabled = false\n"));
        site.aged(TIER, 60);
        site.reconciles("*inbox: 0006.toml: merged*inbox: 0007.toml: merged*");
        assert!(site.queued().is_empty() && site.read(TIER).contains("enabled = true"));
        assert_eq!(site.read(PORTAL_LOGIN), "newest");

        // Old copies of the credential are removed.
        site.reset(OWN);
        let data = operator_load().unwrap().data;
        let scrub = |check| {
            scrub_leftovers(&data, &site.log(), check).unwrap();
            site.1.take().join("\n")
        };
        let held = "HA_PASSWORD=keep\nMIOS_IDENTITY_DEFAULT_PASSWORD=rotated\n";
        let (secrets, url) = ("etc/secrets.env", "bin/git.url");
        fs::create_dir(site.at(".git")).unwrap();
        site.stub(
            "git",
            "case $4 in get-url) cat \"$0.url\";; set-url) echo \"$6\" >\"$0.url\";; esac",
        );
        site.put(url, "http://fixop:old@127.0.0.1:1/fixop/mios.git\n", 0o644);
        site.put(secrets, held, 0o600);
        says(scrub(true), "*would remove userinfo from the origin URL*");
        assert_eq!(site.read(secrets), held);
        assert!(site.read(url).contains(":old@"));
        let log = scrub(false);
        says(&log, "*scrub: removed userinfo from the origin URL*");
        assert!(!log.contains("old"), "{log}");
        let clean = "http://127.0.0.1:1/fixop/mios.git\n";
        assert_eq!(site.read(url), clean);
        assert!(!site.calls("git").concat().contains("old"));
        // Somebody's own token on another host is not ours.
        let token = "https://their-token@example.invalid/x/mios.git\n";
        site.put(url, token, 0o644);
        let log = scrub(false);
        says(&log, "*left as it is*");
        assert!(!log.contains("their-token"), "{log}");
        assert_eq!(site.read(url), token);
        site.put(url, clean, 0o644);
        // Only root's own private regular file is edited.
        if euid() == 0 {
            assert_eq!(
                (site.read(secrets).as_str(), site.mode(secrets)),
                ("HA_PASSWORD=keep\n", 0o600)
            );
            site.put(secrets, held, 0o644);
            assert_eq!(scrub(false), "");
            site.put(secrets, held, 0o600);
            std::os::unix::fs::chown(site.at(secrets), Some(4242), None).unwrap();
            assert_eq!(scrub(false), "");
            std::os::unix::fs::chown(site.at(secrets), Some(0), None).unwrap();
            fs::rename(site.at(secrets), site.at("etc/kept")).unwrap();
            site.link("etc/kept", secrets);
            assert_eq!(scrub(false), "");
            assert_eq!(site.read("etc/kept"), held);
            fs::rename(site.at("etc/kept"), site.at(secrets)).unwrap();
            // A sandbox that keeps the directory read-only: reported, and the run goes on.
            fs::set_permissions(site.at("etc"), fs::Permissions::from_mode(0o555)).unwrap();
            let log = as_owner(0, 0, || {
                let (header, none) = ([0x2008_0522_u32, 0], [0_u32; 6]);
                // SAFETY: capset reads both arrays, whose layouts are the version 3 header and data; the child gives
                // up its right to pass file modes.
                let dropped = unsafe { libc::syscall(libc::SYS_capset, &header, &none) };
                done_or_errno(dropped as i32)?;
                state(&scrub(false))
            });
            let log = log.unwrap();
            says(
                &log,
                "scrub: could not remove the stale MIOS_IDENTITY_DEFAULT_PASSWORD*",
            );
            assert!(!log.contains("rotated"), "{log}");
            assert_eq!(site.read(secrets), held);
            says(scrub(false), "scrub: removed the stale*");
        } else {
            assert_eq!(site.read(secrets), held, "another account's file");
        }

        // The forge login stays on this host: a redirect is not followed.
        site.reset(OWN);
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", server.server_addr());
        let codes = [301_u16, 302, 303, 307, 308];
        let worker = std::thread::spawn(move || {
            for code in codes.iter().flat_map(|code| [code; 2]) {
                let request = server.recv().unwrap();
                assert_eq!(request.url(), "/x", "the redirect was followed");
                let to = tiny_http::Header::from_bytes("Location", "/landed").unwrap();
                request
                    .respond(tiny_http::Response::empty(*code).with_header(to))
                    .unwrap();
            }
            server
                .recv_timeout(Duration::from_millis(200))
                .unwrap()
                .is_none()
        });
        let body = json!({"password": "p"});
        for code in codes {
            assert_eq!(http("GET", &url, Some(("u", "p")), None, 5).0, code);
            assert_eq!(http("POST", &url, Some(("u", "p")), Some(&body), 5).0, code);
        }
        assert!(worker.join().unwrap(), "the redirect was followed");
        site.applies("forge", 0, "forge: skipped (forge not reachable)");
        site.put(HOST_TIER, "network.loopback = \"10.0.0.9\"\n", 0o644);
        site.applies("forge", 1, "*must be a loopback address*");
    }

    /// The forge's admin CLI: its accounts are the files the web side below reads.
    const FORGE_CLI: &str = r#"f="${0%/bin/*}/forge"
case "$*" in
*--help) [ -e "$f/no-stdin" ] || echo --password-stdin ;;
*" stat "*) cat "$f/storage" ;;
*" user list") [ -e "$f/no-list" ] && exit 125
    echo "ID Username Email IsActive IsAdmin"; [ ! -s "$f/id" ] || echo "$(cat "$f/id") fixop a@b.invalid true true" ;;
*--password-stdin*) read -r a; read -r b; echo >>"$f/attempts"
    case "$*" in *" create "*) [ ! -s "$f/id" ] || exit 1 ;; esac
    if [ -e "$f/refuse" ] || [ "$a" != "$b" ]; then echo "rejected password: $a" >&2; exit 1; fi
    printf %s "$a" >"$f/password"; [ -s "$f/id" ] || printf 1001 >"$f/id" ;;
*) exit 9 ;;
esac"#;

    /// One answer of the forge's web side.
    fn forge_answers(site: &Path, request: tiny_http::Request) {
        let at = |name: &str| site.join("forge").join(name);
        let read = |name: &str| fs::read_to_string(at(name)).unwrap_or_default();
        let asked = format!("{} {}", request.method(), request.url());
        fs::write(at("requests"), format!("{}{asked}\n", read("requests"))).unwrap();
        let login = format!("fixop:{}", read("password"));
        let login = format!("Basic {}", base64::prelude::BASE64_STANDARD.encode(login));
        let sent = request
            .headers()
            .iter()
            .find(|h| h.field.equiv("Authorization"));
        let known = !read("id").is_empty() && sent.is_some_and(|h| h.value.as_str() == login);
        let id: i64 = read("id").parse().unwrap_or(0);
        let owner = read("repo");
        let (status, body) = match asked.as_str() {
            "GET /api/v1/version" => (200, json!({})),
            _ if !known => (401, json!({})),
            "GET /api/v1/user" => (200, json!({"id": id, "login": "fixop", "is_admin": true})),
            "GET /api/v1/users/fixop/tokens" => {
                (200, serde_json::from_str(&read("tokens")).unwrap())
            }
            "DELETE /api/v1/users/fixop/tokens/7" => {
                fs::write(at("tokens"), r#"[{"id": 8, "name": "laptop"}]"#).unwrap();
                (204, json!({}))
            }
            "GET /api/v1/repos/fixop/mios" if !owner.is_empty() => (
                200,
                json!({"name": "mios", "owner": {"login": owner}, "permissions": {"push": true}}),
            ),
            "POST /api/v1/user/repos" if !at("no-repo").exists() => {
                fs::write(at("repo"), "fixop").unwrap();
                (201, json!({}))
            }
            "POST /api/v1/user/repos" => (500, json!({})),
            _ => (404, json!({})),
        };
        let reply = tiny_http::Response::from_string(body.to_string());
        request.respond(reply.with_status_code(status)).unwrap();
    }

    #[test]
    fn the_forge_follows_its_operator_and_adopts_no_other_account() {
        let site = Site(tempfile::tempdir().unwrap(), Default::default());
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        // A host whose forge holds these files: "id" is the account, "password" its password, "repo" who owns it.
        let fresh = |operator: &str, held: &[(&str, &str)]| {
            site.reset(operator);
            site.stub("podman", FORGE_CLI);
            let own = format!(
                "identity.email = \"a@b.invalid\"\nports.forge_http = {port}\nunits.forge = \"mios-forge.service\"\n\
                 [services.forge]\nready_timeout_s = 5\ninitial_repo = \"mios\"\ninitial_branch = \"main\"\n\
                 initial_repo_private = true\ndatabase_path = \"/data/f.db\"\nhome = \"/data\"\napp_ini = \"/data/app.ini\"\n"
            );
            site.put(HOST_TIER, &own, 0o644);
            let tokens =
                r#"[{"id": 7, "name": "mios-credential-apply-111"}, {"id": 8, "name": "laptop"}]"#;
            for (name, content) in [("storage", "1:1001"), ("tokens", tokens)]
                .iter()
                .chain(held)
            {
                site.put(&format!("forge/{name}"), content, 0o644);
            }
        };
        let forge = |name: &str| site.read(&format!("forge/{name}"));
        let attempts = || forge("attempts").len();
        let tier = |password: &str| site.tier(&format!("{PASSWORD} = \"{password}\"\n"));
        let checks = || {
            // Without an operator's credential the admin keeps its own password.
            fresh("", &[("id", "1001"), ("password", "theirs")]);
            site.applies("forge", 0, "forge: skipped (no operator-set credential: *");
            site.applies(
                "--bootstrap forge",
                1,
                "forge: failed (*requires an operator-set*",
            );
            assert_eq!(forge("requests") + &forge("attempts"), "");

            // An absent account is made with the first credential, over stdin alone.
            fresh(OWN, &[]);
            let log = site.applies("forge", 0, "forge: changed*");
            says(&log, "*revoked 1 mios-credential-apply-* token(s)*");
            says(&log, "*initial repository created and verified*");
            assert_eq!(forge("password"), "own secret");
            assert!(!forge("tokens").contains("111") && forge("tokens").contains("laptop"));
            let told = site.calls("podman").join("\n");
            assert!(told.contains(" create ") && !told.contains("generate-access-token"));
            assert!(![&told, &log, &forge("requests")]
                .iter()
                .any(|t| t.contains("own secret")));
            site.applies("forge", 0, "forge: unchanged");
            assert_eq!(site.calls("podman"), [""; 0]);
            // Somebody changed it in the forge: --verify puts it back.
            site.put("forge/password", "elsewhere", 0o644);
            site.applies("--verify forge", 0, "forge: changed*");
            assert_eq!((forge("password").as_str(), attempts()), ("own secret", 2));
            tier("second");
            site.applies("--check forge", 1, "forge: drift");
            assert_eq!(attempts(), 2);

            // A value the forge refuses waits; another one does not.
            site.put("forge/refuse", "", 0o644);
            let log = site.applies("forge", 1, "forge: failed (Forgejo change-password failed*");
            assert!(!log.contains("second"), "{log}");
            site.applies("forge", 1, "*retried after*");
            assert_eq!(attempts(), 3);
            fs::remove_file(site.at("forge/refuse")).unwrap();
            tier("third");
            site.applies("forge", 0, "forge: changed*");

            // Another account, database or receipt than the one verified before is not touched.
            let receipt = "var/ledger/forge-account.json";
            let forged = {
                let mut held: serde_json::Value =
                    serde_json::from_str(&site.read(receipt)).unwrap();
                held["proof"] = "forged".into();
                held.to_string()
            };
            for (path, other) in [
                ("forge/id", "2002"),
                ("forge/storage", "1:2002"),
                (receipt, &forged),
            ] {
                let held = site.read(path);
                site.put(path, other, 0o600);
                tier(&format!("next {path}"));
                site.applies("forge", 1, "*provenance*");
                assert_eq!(forge("password"), "third", "{path}");
                site.put(path, &held, 0o600);
            }
            tier("");
            site.applies(
                "shadow forge",
                3,
                "refusing to move forge from the operator's*",
            );
            fs::remove_file(site.at(TIER)).unwrap();
            site.applies(
                "shadow forge",
                3,
                "refusing to move forge from the operator's*",
            );
            assert_eq!(forge("password"), "third");
            site.calls("podman");
            tier(RANDOM_OPT_IN);
            site.applies("forge", 1, "forge: failed (*honoured only by owui*");
            assert_eq!(site.calls("podman"), [""; 0]);
            tier("fourth");
            site.applies("forge", 0, "forge: changed*");
            assert_eq!(forge("password"), "fourth");

            // What stops the bootstrap leaves the forge as it was, and is not recorded as applied.
            let theirs = [("id", "1001"), ("password", "theirs")];
            let ours = |owner| [("id", "1001"), ("password", "own secret"), ("repo", owner)];
            for (held, why) in [
                (&theirs[..], "*existing account preserved*"),
                (
                    &[("no-stdin", "")],
                    "*lacks verified stdin-password support*",
                ),
                (&[("no-list", "")], "*account inventory failed*"),
                (&ours("somebody"), "*repository verification failed*"),
            ] {
                fresh(OWN, held);
                site.applies("--bootstrap forge", 1, why);
                assert!(
                    attempts() == 0 && !forge("requests").contains("POST"),
                    "{why}"
                );
                assert_eq!(forge("id").is_empty(), held.len() == 1, "{why}");
                assert!(site.state().get("forge").is_none(), "{why}");
            }
            fresh(OWN, &[("no-repo", "")]);
            site.applies(
                "--bootstrap forge",
                1,
                "*repository creation failed (HTTP 500)*",
            );
            assert!(site.state().get("forge").is_none());
            fresh(OWN, &ours("fixop"));
            site.applies(
                "--bootstrap forge",
                0,
                "forge: *existing content preserved*",
            );
            assert!(attempts() == 0 && !forge("requests").contains("POST"));
        };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for request in server.incoming_requests() {
                    forge_answers(site.0.path(), request);
                }
            });
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(checks));
            server.unblock();
            done.unwrap_or_else(|why| std::panic::resume_unwind(why));
        });
    }

    #[test]
    fn a_run_checks_what_it_applied_and_waits_its_turn() {
        let site = Site(tempfile::tempdir().unwrap(), Default::default());
        let names = |dir: &str| -> Vec<_> {
            let held = fs::read_dir(site.at(dir))
                .unwrap()
                .map(|entry| entry.unwrap().path());
            let mut held: Vec<_> = held
                .map(|path| {
                    (
                        fs::read(&path).unwrap_or_default(),
                        path.metadata().unwrap().modified().unwrap(),
                        path,
                    )
                })
                .collect();
            held.sort();
            held
        };

        // The IDE's file is judged as a whole: another login way, another hash or a second password is drift.
        site.reset(OWN);
        site.put(
            IDE_CONFIG,
            "bind-addr: 127.0.0.1:8080\nauth: none\npassword: plain\ncert: false\n",
            0o644,
        );
        site.applies("--check code_server", 1, "code_server: drift");
        assert!(!site.at("var").exists() && site.read(IDE_CONFIG).contains("plain"));
        site.applies("code_server", 0, "code_server: changed");
        let config = site.read(IDE_CONFIG);
        says(&config, "bind-addr: 127.0.0.1:8080\ncert: false\nauth: password\nhashed-password: \"$argon2id$*\"\n");
        let phc: Vec<_> = config.split('"').nth(1).unwrap().split('$').collect();
        let raw = |text: &str| {
            base64::prelude::BASE64_STANDARD_NO_PAD
                .decode(text)
                .unwrap()
        };
        let (salt, sum) = (raw(phc[4]), raw(phc[5]));
        assert_eq!((phc[3], salt.len()), ("m=65536,t=3,p=4", 16));
        assert_eq!(crypt::argon2id(b"own secret", &salt, 3, 65536, 4), sum);
        let line = config.lines().last().unwrap();
        for bad in [
            config.replace("auth: password", "auth: none"),
            config.replace(line, "hashed-password: \"another\""),
            format!("{config}password: extra\n"),
        ] {
            site.put(IDE_CONFIG, &bad, 0o600);
            site.applies("--check code_server", 1, "code_server: drift");
            assert_eq!(site.read(IDE_CONFIG), bad, "--check repaired it");
        }
        let bad = config.replace("auth: password", "auth: none") + "password: extra\n";
        site.put(
            IDE_CONFIG,
            &bad.replace(line, "hashed-password: \"another\""),
            0o600,
        );
        site.applies("code_server", 0, "code_server: changed");
        let mended = site.read(IDE_CONFIG);
        assert!(!mended.contains(phc[4]), "a repair takes a new salt");
        let rest = config.replace(line, "");
        says(
            &mended,
            &format!("{rest}hashed-password: \"$argon2id$*\"\n").replace("\n\n", "\n"),
        );
        // A link or a pipe in its place is refused, is not opened, and stops no later surface.
        site.put("victim", "untouched", 0o600);
        fs::remove_file(site.at(IDE_CONFIG)).unwrap();
        site.link("victim", IDE_CONFIG);
        tier_and(
            &site,
            "linked",
            "code_server portal",
            "code_server: failed (refusing*portal: changed*",
        );
        assert!(site.at(IDE_CONFIG).is_symlink() && site.read("victim") == "untouched");
        fs::remove_file(site.at(IDE_CONFIG)).unwrap();
        let pipe = c_path(&site.at(IDE_CONFIG).to_string_lossy()).unwrap();
        // SAFETY: `pipe` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        tier_and(
            &site,
            "piped",
            "code_server portal",
            "code_server: failed (refusing*portal: changed*",
        );
        let kind = fs::symlink_metadata(site.at(IDE_CONFIG))
            .unwrap()
            .file_type();
        assert!(std::os::unix::fs::FileTypeExt::is_fifo(&kind));

        // The web UI's admin counts as applied only once it was reconciled; --verify asks again.
        site.reset(OWN);
        let own = format!(
            "paths.libexec_dir = \"{}\"\nsecurity.credential_apply.retry_backoff_s = 0\nsecurity.credential_apply.surfaces = [\"owui\", \"shadow\"]\n",
            site.at("bin").display()
        );
        site.put(HOST_TIER, &own, 0o644);
        let tool = "mios-owui-bootstrap-admin";
        let recreated = "echo 'admin user created (role=admin)' >&2";
        for (script, args, code, want, asked) in [
            (
                "exit 4",
                "owui",
                1,
                "owui: failed (no Open WebUI admin matches*",
                &[""][..],
            ),
            ("", "owui", 0, "owui: changed", &[""]),
            ("", "owui", 0, "owui: unchanged", &[]),
            ("", "--verify owui", 0, "owui: unchanged", &["--verify"]),
            (
                recreated,
                "--verify owui",
                0,
                "*owui: --verify re-created the admin*",
                &["--verify"],
            ),
        ] {
            site.stub(tool, script);
            site.applies(args, code, want);
            assert_eq!(site.calls(tool), asked, "{script} {args}");
        }

        // --check leaves the ledger as it found it, also a key that is too short.
        site.applies("shadow", 0, "shadow: changed");
        site.put("var/ledger/key", "short", 0o600);
        let before = names("var/ledger");
        site.apply("--check shadow");
        assert_eq!(names("var/ledger"), before);

        // The command removes the stale copy and reads the inbox first; with --check it leaves both.
        let (_, command) = crate::port::mios_credential::TOOLS[0];
        let apply = |args: &str| command(&args.split(' ').map(String::from).collect::<Vec<_>>());
        site.reset(OWN);
        site.put(
            "etc/secrets.env",
            "MIOS_IDENTITY_DEFAULT_PASSWORD=rotated\n",
            0o600,
        );
        site.queue("0001.toml", &[(PASSWORD, Value::from("forged"))], "a guess");
        assert_eq!(apply("apply --check shadow"), 1);
        assert!(site.read("etc/secrets.env").contains("rotated") && !site.queued().is_empty());
        assert_eq!(apply("apply shadow"), 0);
        assert!(site.queued().is_empty() && !site.read(TIER).contains("forged"));
        assert_eq!(
            site.read("etc/secrets.env").contains("rotated"),
            euid() != 0
        );

        // A second run waits for the first one's lock.
        site.tier(&format!("{PASSWORD} = \"while locked\"\n"));
        site.calls("chpasswd");
        let held = File::open(site.at("var/ledger/lock")).unwrap();
        held.lock().unwrap();
        let waiter = format!(":{} 0 EOF", held.metadata().unwrap().ino());
        let (calls, ended) = (
            site.at("bin/chpasswd.calls"),
            std::sync::atomic::AtomicBool::new(false),
        );
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(60);
                let waits = || {
                    let locks = fs::read_to_string("/proc/locks").unwrap();
                    let mut lines = locks.lines();
                    lines.any(|line| line.contains("-> FLOCK") && line.ends_with(&waiter))
                };
                while !waits() {
                    if ended.load(std::sync::atomic::Ordering::Relaxed) || Instant::now() > deadline
                    {
                        held.unlock().unwrap();
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                let untouched = !calls.exists();
                held.unlock().unwrap();
                untouched
            });
            let code = apply("apply shadow");
            ended.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(first.join().unwrap(), "a run did not wait for the lock");
            assert_eq!(code, 0);
        });
        assert_eq!(site.calls("chpasswd"), ["-e"]);
        // Where no lock can be had, nothing changes.
        site.reset(OWN);
        site.link("absent/var", "var");
        assert_eq!(apply("apply code_server shadow"), 3);
        assert!(!site.at("ide/.config").exists() && !site.at("absent").exists());
        assert!(site.calls("chpasswd").is_empty());
    }

    /// A new credential, one failed run over `args` with this log.
    #[track_caller]
    fn tier_and(site: &Site, password: &str, args: &str, want: &str) {
        site.tier(&format!("{PASSWORD} = \"{password}\"\n"));
        site.applies(args, 1, want);
    }

    #[test]
    fn a_password_comes_from_no_other_source_and_a_default_is_never_baked() {
        let site = Site(tempfile::tempdir().unwrap(), Default::default());
        site.reset(&format!(
            "{OWN}[portal]\npassword = \"portal key\"\n[ttyd]\nauth_pass = \"ttyd key\"\n"
        ));
        let data = operator_load().unwrap().data;
        let login = |surface: &str| {
            surface_password(surface, &data)
                .map_or_else(|why| format!("refused: {why}"), |got| got.value)
        };
        let secrets = |content: &str| site.put("etc/secrets.env", content, 0o600);
        for (surface, want) in [
            ("portal", "portal key"),
            ("ttyd", "ttyd key"),
            ("code_server", "own secret"),
        ] {
            assert_eq!(login(surface), want);
        }
        secrets("MIOS_OPERATOR_PASSWORD=first\nMIOS_FORGE_ADMIN_PASSWORD=second\n");
        assert_eq!(login("forge"), "first");
        secrets(&format!("MIOS_OPERATOR_PASSWORD={RANDOM_OPT_IN}\n"));
        says(login("forge"), "refused: *honoured only by owui*");
        // Neither the rotated copy nor the readable install.env is a source.
        secrets("MIOS_IDENTITY_DEFAULT_PASSWORD=rotated\n");
        let bridge = "MIOS_IDENTITY_DEFAULT_PASSWORD=stale\nMIOS_FORGE_ADMIN_PASSWORD=leaked\n";
        site.put("install.env", bridge, 0o644);
        env("MIOS_FORGE_ADMIN_PASSWORD", "leaked");
        assert_eq!(login("forge"), "own secret");
        for (written, want) in [
            ("\"ending'\"", "ending'"),
            ("'ending\"'", "ending\""),
            ("bare'", "bare'"),
            ("bare\"", "bare\""),
            ("\" spaces \"", " spaces "),
        ] {
            secrets(&format!("MIOS_OPERATOR_PASSWORD={written}\n"));
            assert_eq!(login("forge"), want, "{written}");
        }
        fs::rename(site.at("etc/secrets.env"), site.at("etc/real.env")).unwrap();
        site.link("etc/real.env", "etc/secrets.env");
        says(login("forge"), "refused: *");

        // An image takes no password of the host tier, no default and no hash that it cannot judge.
        site.reset("");
        site.put(
            HOST_TIER,
            "identity.default_password = \"of the host\"\n",
            0o644,
        );
        let refuses = |want: &str| {
            let why = failure(bake_password_hash());
            says(&why, want);
            for plain in ["published", "of the host", "own secret"] {
                assert!(!why.contains(plain), "{why}");
            }
        };
        refuses("*no operator credential*mios.html*");
        // The whole text: the retired password "mios" is part of "mios.html".
        let never = "a vendor/host or retired default";
        let fix = "which an image never bakes (D0); set your own password in mios.html \
                   ([identity].default_password in your operator tier).";
        for default in ["published", "of the host", "mios"] {
            site.tier(&format!("{PASSWORD} = \"{default}\"\n"));
            refuses(&format!(
                "MiOS image bake: the operator tier's password equals {never}, {fix}"
            ));
            env("MIOS_PASSWORD_HASH", &sha512_crypt(default).unwrap());
            refuses(&format!(
                "MIOS_PASSWORD_HASH is the hash of {never} password, {fix}"
            ));
            env("MIOS_PASSWORD_HASH", "");
        }
        site.tier(OWN);
        env("MIOS_PASSWORD_HASH", "not-a-hash");
        refuses("*not a sha512-crypt*");
        env("MIOS_PASSWORD_HASH", "$6$rounds=9999$a$b");
        refuses(UNVERIFIABLE_HASH);
        env("MIOS_PASSWORD_HASH", "");
        let supplied = sha512_crypt("own secret").unwrap();
        env("MIOS_USER_PASSWORD_HASH", &supplied);
        assert_eq!(bake_password_hash().unwrap(), supplied);
    }
}
