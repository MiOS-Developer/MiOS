// AI-hint: `mios-ssh-ca mesh-identity` provisions this node's mesh SSH trust (root, at boot, idempotent): every SSH Guacamole session's private key in secrets.env when unset ([guacamole.sessions.*].private_key_key; ssh-keygen [ssh.mesh].key_type, base64, root 0600), the login's mesh SSH identity ([terminal.sessions].mesh_identity_file, made by `mesh-login` running as that login), both public keys authorized for the login's sshd in its own marked authorized_keys block, and -- on a WSL guest seen through its Windows host -- the guest's own host keys trusted under its name in [terminal.sessions].known_hosts_file, the web terminal hop's HostKeyAlias. No key material is ever printed.
// AI-related: tools/native/mios-ssh-ca/src/main.rs, usr/share/mios/mios.toml [ssh.mesh] [terminal.sessions] [guacamole.sessions] [tailscale.status], tools/native/mios-service-core/src/tailnet.rs, src/mios-rs/miosd/src/sessions.rs, tools/native/mios-gen/src/guacamole.rs, usr/lib/systemd/system/mios-ssh-mesh-identity.service
// AI-functions: Plan::from_doc, managed, secret_value, with_secret, guest_host_key_lines, Account::lookup, root_step, login_step

use mios_service_core::remote_avail::{b64_decode, b64_encode};
use mios_service_core::tailnet::{self, Source};
use mios_ssh_ca::{run_bounded, valid_label};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use toml::Value;

/// The marked block this tool owns in authorized_keys and known_hosts; nothing outside it is
/// ever changed (mios-credential keeps its own block beside it).
pub const BEGIN: &str =
    "# >>> mios-ssh-ca mesh-identity: managed from [ssh.mesh]; edits here are replaced";
pub const END: &str = "# <<< mios-ssh-ca mesh-identity";
/// ssh-keygen key types [ssh.mesh].key_type may name.
const KEY_TYPES: [&str; 3] = ["ed25519", "ecdsa", "rsa"];
/// authorized_keys options of every key this tool authorizes: a session with a terminal (the
/// remote login, the Guacamole terminal), and no forwarding of any kind.
const OPTIONS: &str = "restrict,pty";
/// One ssh-keygen or getent call's bound.
const TOOL_TIMEOUT: Duration = Duration::from_secs(30);

/// What `mesh-identity` provisions here, from the vendor and host tiers.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// The login whose sshd takes the keys ([ssh.mesh].login_source).
    pub login: String,
    /// [terminal.sessions].mesh_identity_file, "~/" = the login's home.
    pub identity_file: String,
    pub key_type: String,
    pub secrets_env: PathBuf,
    /// The secrets.env keys of the SSH Guacamole sessions' private keys.
    pub secret_keys: Vec<String>,
    pub known_hosts: PathBuf,
    /// Where this host's sshd host keys are ([ssh.host_ca].host_key_file's directory).
    pub host_keys_dir: PathBuf,
    /// A WSL guest seen through its Windows host: the name its host keys are trusted under.
    pub guest_alias: Option<String>,
    /// [ssh.mesh.peers.<node>].login_key: the other mesh nodes' login identities
    /// ("<type> <base64>"), each authorized for this login beside its own, so the nodes reach
    /// each other's sshd with their mesh identities.
    pub peer_keys: Vec<String>,
    /// [ssh.mesh.peers.<node>].host_key under its names (and port): known_hosts lines, so a
    /// peer's sshd is checked (StrictHostKeyChecking=yes) without a first-use prompt.
    pub peer_hosts: Vec<String>,
}

fn at<'a>(doc: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(doc, |v, k| v.get(k))
}

fn text(doc: &Value, path: &str) -> Result<String, String> {
    at(doc, path)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("{path} must be a string"))
}

fn absolute(doc: &Value, path: &str) -> Result<String, String> {
    let value = text(doc, path)?;
    if !value.starts_with('/') || value.contains("..") || value.chars().any(char::is_control) {
        return Err(format!("{path} must be an absolute path"));
    }
    Ok(value)
}

/// `abs` (an absolute SSOT path) below `root`.
fn under(root: &Path, abs: &str) -> PathBuf {
    root.join(abs.trim_start_matches('/'))
}

fn env_key_ok(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

impl Plan {
    /// `wsl` = this host is a WSL guest; `hostname` its OS hostname.
    pub fn from_doc(doc: &Value, root: &Path, wsl: bool, hostname: &str) -> Result<Self, String> {
        let key_type = text(doc, "ssh.mesh.key_type")?;
        if !KEY_TYPES.contains(&key_type.as_str()) {
            return Err(format!(
                "[ssh.mesh].key_type {key_type:?} is not one of {}",
                KEY_TYPES.join(", ")
            ));
        }
        let login = text(doc, &text(doc, "ssh.mesh.login_source")?)?;
        if !valid_label(&login) {
            return Err("[ssh.mesh].login_source must name a plain login name".into());
        }
        let identity_file = text(doc, "terminal.sessions.mesh_identity_file")?;
        let rest = identity_file
            .strip_prefix("~/")
            .or_else(|| identity_file.strip_prefix('/'))
            .unwrap_or(&identity_file);
        if !(identity_file.starts_with("~/") || identity_file.starts_with('/'))
            || rest.is_empty()
            || rest.split('/').any(|part| part.is_empty() || part == "..")
            || identity_file.chars().any(char::is_control)
        {
            return Err(
                "[terminal.sessions].mesh_identity_file must be ~/<path> or an absolute path"
                    .into(),
            );
        }
        let mut secret_keys = Vec::new();
        if let Some(sessions) = at(doc, "guacamole.sessions").and_then(Value::as_table) {
            for (name, spec) in sessions {
                if spec.get("protocol").and_then(Value::as_str) != Some("ssh") {
                    continue;
                }
                let Some(key) = spec
                    .get("private_key_key")
                    .and_then(Value::as_str)
                    .filter(|k| !k.is_empty())
                else {
                    continue;
                };
                if !env_key_ok(key) {
                    return Err(format!(
                        "[guacamole.sessions.{name}].private_key_key must be a secrets.env key name"
                    ));
                }
                if !secret_keys.iter().any(|k| k == key) {
                    secret_keys.push(key.to_owned());
                }
            }
        }
        // One table per node, so each node's share lands in a host-tier file of its own and the
        // files merge (an array would be replaced by the last file).
        let (mut peer_keys, mut peer_hosts) = (Vec::new(), Vec::new());
        if let Some(peers) = at(doc, "ssh.mesh.peers") {
            let peers = peers
                .as_table()
                .ok_or("[ssh.mesh.peers] must be a table of [ssh.mesh.peers.<node>] tables")?;
            for (node, peer) in peers {
                let bad = |what: &str| format!("[ssh.mesh.peers.{node}].{what}");
                let key = |field: &str| -> Result<Option<String>, String> {
                    match peer.get(field) {
                        None => Ok(None),
                        Some(v) => v
                            .as_str()
                            .and_then(peer_key)
                            .map(Some)
                            .ok_or_else(|| bad(&format!("{field} must be one SSH public key"))),
                    }
                };
                if let Some(login) = key("login_key")? {
                    if !peer_keys.contains(&login) {
                        peer_keys.push(login);
                    }
                }
                if let Some(host) = key("host_key")? {
                    let mut names = vec![node.clone()];
                    if let Some(list) = peer.get("names") {
                        for name in list
                            .as_array()
                            .ok_or_else(|| bad("names must be an array of host names"))?
                        {
                            names.push(name.as_str().unwrap_or_default().to_owned());
                        }
                    }
                    if names.iter().any(|name| {
                        name.is_empty()
                            || name.starts_with('-')
                            || !name.chars().all(|ch| {
                                ch.is_ascii_alphanumeric() || matches!(ch, '.' | ':' | '-' | '_')
                            })
                    }) {
                        return Err(bad("names must be plain host names or addresses"));
                    }
                    let port = match peer.get("port") {
                        None => 22,
                        Some(v) => v
                            .as_integer()
                            .and_then(|p| u16::try_from(p).ok())
                            .filter(|p| *p > 0)
                            .ok_or_else(|| bad("port must be a TCP port"))?,
                    };
                    names.dedup();
                    let names: Vec<String> = names
                        .into_iter()
                        .map(|n| {
                            if port == 22 {
                                n
                            } else {
                                format!("[{n}]:{port}")
                            }
                        })
                        .collect();
                    peer_hosts.push(format!("{} {host}", names.join(",")));
                }
            }
        }
        let host_key_file = absolute(doc, "ssh.host_ca.host_key_file")?;
        let source = tailnet::Settings::from_doc(doc, wsl)?.source;
        Ok(Self {
            login,
            identity_file,
            key_type,
            secrets_env: under(root, &absolute(doc, "paths.etc_dir")?).join("secrets.env"),
            secret_keys,
            known_hosts: under(root, &absolute(doc, "terminal.sessions.known_hosts_file")?),
            host_keys_dir: under(root, &host_key_file)
                .parent()
                .map(Path::to_path_buf)
                .ok_or("[ssh.host_ca].host_key_file has no directory")?,
            guest_alias: (source == Source::WindowsHost)
                .then(|| tailnet::guest_alias(hostname))
                .filter(|alias| !alias.is_empty()),
            peer_keys,
            peer_hosts,
        })
    }

    /// The identity file for a login whose home is `home`.
    pub fn identity_in(&self, home: &Path) -> PathBuf {
        match self.identity_file.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(&self.identity_file),
        }
    }
}

/// One public key line as "<type> <base64>" (a trailing comment dropped), or None.
pub fn peer_key(line: &str) -> Option<String> {
    let mut fields = line.split_whitespace();
    let (kind, body) = (fields.next()?, fields.next()?);
    let typed = kind.starts_with("ssh-") || kind.starts_with("ecdsa-");
    let base64 = body.len() >= 16
        && body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
    (typed && base64 && !line.chars().any(char::is_control)).then(|| format!("{kind} {body}"))
}

/// `current` with this tool's block holding `lines` (in place, else appended; no lines = no
/// block). An opened block that never closes is refused rather than guessed at.
pub fn managed(current: &str, lines: &[String]) -> Result<String, String> {
    let all: Vec<&str> = current.lines().collect();
    let begin = all.iter().position(|l| *l == BEGIN);
    let end = all.iter().position(|l| *l == END);
    let (head, tail): (&[&str], &[&str]) = match (begin, end) {
        (Some(b), Some(e)) if e > b => (&all[..b], &all[e + 1..]),
        (None, None) => (&all[..], &[]),
        _ => return Err("its mesh-identity block is not closed; repair it by hand".into()),
    };
    let mut out: Vec<String> = head.iter().map(|l| (*l).to_owned()).collect();
    if !lines.is_empty() {
        out.push(BEGIN.to_owned());
        out.extend(lines.iter().cloned());
        out.push(END.to_owned());
    }
    out.extend(tail.iter().map(|l| (*l).to_owned()));
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(text)
}

/// The non-empty value of `key` in a secrets.env text.
pub fn secret_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().rev().find_map(|line| {
        let (k, v) = line.trim().split_once('=')?;
        let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
        (k.trim() == key && !v.is_empty()).then_some(v)
    })
}

/// secrets.env with `key` set to `value`: its empty line replaced, else the line appended.
pub fn with_secret(text: &str, key: &str, value: &str) -> String {
    let mut done = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|line| match line.trim().split_once('=') {
            Some((k, _)) if !done && k.trim() == key => {
                done = true;
                format!("{key}={value}")
            }
            _ => line.to_owned(),
        })
        .collect();
    if !done {
        out.push(format!("{key}={value}"));
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// known_hosts lines trusting this host's sshd host keys (`<dir>/ssh_host_*_key.pub`) under
/// `alias`, sorted so a rerun writes the same bytes.
pub fn guest_host_key_lines(dir: &Path, alias: &str) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !(name.starts_with("ssh_host_") && name.ends_with("_key.pub")) {
            continue;
        }
        let body = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut fields = body.split_whitespace();
        if let (Some(kind), Some(key)) = (fields.next(), fields.next()) {
            lines.push(format!("{alias} {kind} {key}"));
        }
    }
    lines.sort();
    if lines.is_empty() {
        return Err(format!(
            "{} holds no sshd host key (ssh_host_*_key.pub) to trust",
            dir.display()
        ));
    }
    Ok(lines)
}

/// The login `mesh-login` runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

impl Account {
    /// The login's passwd entry, through NSS (`getent passwd`).
    pub fn lookup(name: &str) -> Result<Self, String> {
        let out = run_bounded(Command::new("getent").args(["passwd", name]), TOOL_TIMEOUT)
            .map_err(|e| format!("the login {name} is not known here ({e})"))?;
        let line = String::from_utf8_lossy(&out);
        let f: Vec<&str> = line.trim().split(':').collect();
        let parse = |i: usize| f.get(i).and_then(|v| v.parse::<u32>().ok());
        match (f.first(), parse(2), parse(3), f.get(5)) {
            (Some(n), Some(uid), Some(gid), Some(home)) if *n == name && home.starts_with('/') => {
                Ok(Self {
                    name: name.to_owned(),
                    uid,
                    gid,
                    home: PathBuf::from(home),
                })
            }
            _ => Err(format!("the passwd entry of {name} is malformed")),
        }
    }
}

/// The uid this process runs as (the owner of /proc/self).
fn euid() -> Option<u32> {
    fs::metadata("/proc/self").ok().map(|m| m.uid())
}

/// A regular file's text, or "" when it is absent; a link or other node is refused.
fn read_plain(path: &Path) -> Result<String, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
        Ok(m) if !m.file_type().is_file() => {
            Err(format!("{} is not a regular file", path.display()))
        }
        Ok(_) => fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display())),
    }
}

/// Replace `path` with `body` (mode `mode`) through a same-directory rename.
fn write_atomic(path: &Path, body: &str, mode: u32) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no directory", path.display()))?;
    let mut tmp =
        tempfile::NamedTempFile::new_in(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    tmp.write_all(body.as_bytes())
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(mode))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    tmp.persist(path)
        .map(|_| ())
        .map_err(|e| format!("{}: {}", path.display(), e.error))
}

/// The public key line of a private key file (no passphrase: a protected key is refused).
fn public_line(key: &Path) -> Result<String, String> {
    let out = run_bounded(
        Command::new("ssh-keygen")
            .args(["-y", "-P", ""])
            .arg("-f")
            .arg(key),
        TOOL_TIMEOUT,
    )?;
    let line = String::from_utf8_lossy(&out).trim().to_owned();
    let mut fields = line.split_whitespace();
    match (fields.next(), fields.next()) {
        (Some(kind), Some(body)) => Ok(format!("{kind} {body}")),
        _ => Err("ssh-keygen printed no public key".into()),
    }
}

/// A fresh private key of `key_type` in a private directory: (its text, its public line).
fn fresh_key(key_type: &str, comment: &str) -> Result<(String, String), String> {
    let dir = tempfile::Builder::new()
        .prefix(".mios-mesh-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))
        .map_err(|e| e.to_string())?;
    let key = dir.path().join("key");
    run_bounded(
        Command::new("ssh-keygen")
            .args(["-q", "-t", key_type, "-N", "", "-C", comment, "-f"])
            .arg(&key),
        TOOL_TIMEOUT,
    )?;
    let text = fs::read_to_string(&key).map_err(|e| e.to_string())?;
    Ok((text, public_line(&key)?))
}

/// The public line of a base64 private key held in secrets.env.
fn secret_public(value: &str) -> Result<String, String> {
    let pem = b64_decode(value).ok_or("it is not base64")?;
    let dir = tempfile::Builder::new()
        .prefix(".mios-mesh-")
        .tempdir()
        .map_err(|e| e.to_string())?;
    let key = dir.path().join("key");
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&key)
        .map_err(|e| e.to_string())?;
    f.write_all(&pem).map_err(|e| e.to_string())?;
    drop(f);
    public_line(&key).map_err(|_| "ssh-keygen reads no passphrase-free private key in it".into())
}

/// The login's half as a separate process: this binary's `mesh-login`, dropped to the login
/// when run as root, so nothing in the login's home is ever written by root (a link the login
/// planted can never redirect a root write). Its report lines, or its last error line.
pub fn spawn_login(
    exe: &Path,
    account: &Account,
    identity: &Path,
    key_type: &str,
    comment: &str,
    extra: &[String],
) -> Result<Vec<String>, String> {
    let mut login = Command::new(exe);
    login
        .arg("mesh-login")
        .arg("--identity")
        .arg(identity)
        .args(["--key-type", key_type, "--comment", comment])
        .stdin(std::process::Stdio::null());
    for line in extra {
        login.args(["--authorize", line]);
    }
    if euid() == Some(0) {
        if account.uid == 0 {
            return Err("[ssh.mesh].login_source must not name root".into());
        }
        login
            .gid(account.gid)
            .uid(account.uid)
            .env("HOME", &account.home)
            .current_dir("/");
    }
    let out = login
        .output()
        .map_err(|e| format!("{}: {e}", exe.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "the login {}'s half (mesh-login) failed: {}",
            account.name,
            stderr
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("no reason given")
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect())
}

/// The login's half of `root_step`: given its identity directory, the hostname and the extra
/// public keys to authorize, it returns report lines.
pub type LoginStep<'a> = dyn Fn(&Path, &str, &[String]) -> Result<Vec<String>, String> + 'a;

/// Root's half: the Guacamole keys in secrets.env, then the login's half (`run_login`: its
/// identity and authorized_keys, given the extra public keys to authorize), then the WSL
/// guest's host-key trust. Report lines name files and keys, never a value.
pub fn root_step(
    plan: &Plan,
    account: &Account,
    hostname: &str,
    run_login: &LoginStep<'_>,
) -> Result<Vec<String>, String> {
    let mut report = Vec::new();
    let mut authorize = plan.peer_keys.clone();
    if !plan.secret_keys.is_empty() {
        let current = read_plain(&plan.secrets_env)?;
        if let Ok(m) = fs::symlink_metadata(&plan.secrets_env) {
            let me = euid().ok_or("cannot tell this process's uid")?;
            if m.mode() & 0o077 != 0 || m.uid() != me {
                return Err(format!(
                    "{} must be 0600 and owned by uid {me} (it is {:04o}, uid {})",
                    plan.secrets_env.display(),
                    m.mode() & 0o7777,
                    m.uid()
                ));
            }
        }
        let mut next = current.clone();
        for key in &plan.secret_keys {
            let existing = secret_value(&next, key).map(str::to_owned);
            match existing {
                Some(value) => match secret_public(&value) {
                    Ok(line) => authorize.push(line),
                    Err(why) => report.push(format!(
                        "{key} is set but its public key cannot be derived ({why}): authorize it by hand"
                    )),
                },
                None => {
                    let (pem, line) =
                        fresh_key(&plan.key_type, &format!("mios-guacamole@{hostname}"))?;
                    next = with_secret(&next, key, &b64_encode(pem.as_bytes()));
                    authorize.push(line);
                    report.push(format!(
                        "set {key} in {} (a new {} key)",
                        plan.secrets_env.display(),
                        plan.key_type
                    ));
                }
            }
        }
        if next != current {
            write_atomic(&plan.secrets_env, &next, 0o600)?;
        }
    }
    let identity = plan.identity_in(&account.home);
    report.extend(run_login(
        &identity,
        &format!("mios-mesh@{hostname}"),
        &authorize,
    )?);
    let mut lines = plan.peer_hosts.clone();
    if let Some(alias) = &plan.guest_alias {
        lines.splice(0..0, guest_host_key_lines(&plan.host_keys_dir, alias)?);
    }
    // The block also empties when the last peer leaves [ssh.mesh.peers].
    let current = read_plain(&plan.known_hosts)?;
    let next =
        managed(&current, &lines).map_err(|e| format!("{}: {e}", plan.known_hosts.display()))?;
    if next != current {
        write_atomic(&plan.known_hosts, &next, 0o644)?;
        if let Some(alias) = &plan.guest_alias {
            report.push(format!(
                "trusted this guest's sshd host keys as {alias} in {}",
                plan.known_hosts.display()
            ));
        }
        if !plan.peer_hosts.is_empty() {
            report.push(format!(
                "trusted {} mesh peer host key(s) in {}",
                plan.peer_hosts.len(),
                plan.known_hosts.display()
            ));
        }
    }
    Ok(report)
}

/// The login's half, run as the login: its mesh identity (made when absent, 0600) and the marked
/// authorized_keys block holding it and `extra` (the Guacamole keys). Report lines only.
pub fn login_step(
    identity: &Path,
    key_type: &str,
    comment: &str,
    extra: &[String],
) -> Result<Vec<String>, String> {
    if !KEY_TYPES.contains(&key_type) {
        return Err(format!(
            "key type {key_type:?} is not one of {}",
            KEY_TYPES.join(", ")
        ));
    }
    let dir = identity
        .parent()
        .ok_or_else(|| format!("{} has no directory", identity.display()))?;
    let mut report = Vec::new();
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_dir() => {}
        Ok(_) => return Err(format!("{} is not a directory", dir.display())),
        Err(_) => fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?,
    }
    if crate::generate_typed_key(identity, key_type, comment, TOOL_TIMEOUT, true)? {
        report.push(format!(
            "created the mesh SSH identity {}",
            identity.display()
        ));
    }
    let mut lines = vec![format!("{OPTIONS} {}", public_line(identity)?)];
    for line in extra {
        let mut fields = line.split_whitespace();
        match (fields.next(), fields.next(), fields.next()) {
            (Some(kind), Some(body), None)
                if kind.starts_with("ssh-") || kind.starts_with("ecdsa-") =>
            {
                lines.push(format!("{OPTIONS} {kind} {body}"));
            }
            _ => return Err("an --authorize line is not one public key".into()),
        }
    }
    let keys = dir.join("authorized_keys");
    let current = read_plain(&keys)?;
    let next = managed(&current, &lines).map_err(|e| format!("{}: {e}", keys.display()))?;
    if next != current {
        write_atomic(&keys, &next, 0o600)?;
        report.push(format!(
            "authorized {} key(s) in {}",
            lines.len(),
            keys.display()
        ));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSOT: &str = r#"
[identity]
username = "fixture-user"
[paths]
etc_dir = "/etc/mios"
[ssh.mesh]
key_type = "ed25519"
login_source = "identity.username"
[ssh.host_ca]
host_key_file = "/etc/ssh/ssh_host_ed25519_key.pub"
[terminal.sessions]
known_hosts_file = "/etc/ssh/ssh_known_hosts"
mesh_identity_file = "~/.ssh/mios_mesh_ed25519"
[guacamole.sessions.tmux-os]
protocol = "ssh"
private_key_key = "MIOS_GUACAMOLE_SSH_KEY"
[guacamole.sessions.gnome]
protocol = "rdp"
password_key = "MIOS_GUACAMOLE_RDP_PASSWORD"
[tailscale.status]
timeout_ms = 1000
wsl_source = "windows-host"
windows_cli = "/mnt/c/fixture/tailscale.exe"
"#;

    fn doc(text: &str) -> Value {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn the_plan_reads_the_login_the_identity_and_the_ssh_sessions_keys() {
        let root = Path::new("/fixture-root");
        let plan = Plan::from_doc(&doc(SSOT), root, true, "Dev_Guest").unwrap();
        assert_eq!(plan.login, "fixture-user");
        assert_eq!(plan.secret_keys, ["MIOS_GUACAMOLE_SSH_KEY"]);
        assert_eq!(plan.secrets_env, root.join("etc/mios/secrets.env"));
        assert_eq!(plan.known_hosts, root.join("etc/ssh/ssh_known_hosts"));
        assert_eq!(plan.host_keys_dir, root.join("etc/ssh"));
        assert_eq!(plan.guest_alias.as_deref(), Some("dev-guest"));
        assert_eq!(
            plan.identity_in(Path::new("/home/fixture-user")),
            Path::new("/home/fixture-user/.ssh/mios_mesh_ed25519")
        );
        let absolute = SSOT.replace("\"~/.ssh/mios_mesh_ed25519\"", "\"/srv/fixture/mesh_key\"");
        assert_eq!(
            Plan::from_doc(&doc(&absolute), root, true, "b")
                .unwrap()
                .identity_in(Path::new("/home/fixture-user")),
            Path::new("/srv/fixture/mesh_key")
        );
        // A Blade, or a guest on its own tailscaled, trusts no alias.
        assert_eq!(
            Plan::from_doc(&doc(SSOT), root, false, "b")
                .unwrap()
                .guest_alias,
            None
        );
        let guest = SSOT.replace("\"windows-host\"", "\"guest\"");
        assert_eq!(
            Plan::from_doc(&doc(&guest), root, true, "b")
                .unwrap()
                .guest_alias,
            None
        );
        for (from, to, want) in [
            ("key_type = \"ed25519\"", "key_type = \"dsa\"", "key_type"),
            (
                "\"~/.ssh/mios_mesh_ed25519\"",
                "\"~/../x\"",
                "mesh_identity_file",
            ),
            (
                "\"~/.ssh/mios_mesh_ed25519\"",
                "\".ssh/x\"",
                "mesh_identity_file",
            ),
            (
                "username = \"fixture-user\"",
                "username = \"Bad User\"",
                "login_source",
            ),
            (
                "\"MIOS_GUACAMOLE_SSH_KEY\"",
                "\"bad key\"",
                "private_key_key",
            ),
        ] {
            let err = Plan::from_doc(&doc(&SSOT.replace(from, to)), root, true, "b").unwrap_err();
            assert!(err.contains(want), "{to}: {err}");
        }
    }

    /// Each node's share is its own [ssh.mesh.peers.<node>] table: its login identity is
    /// authorized here, its host key trusted under its names (bracketed with a non-22 port);
    /// anything that is not one public key, or a name that could be an option, is refused.
    #[test]
    fn mesh_peers_become_authorized_identities_and_trusted_host_keys() {
        let text = format!(
            "{SSOT}\n[ssh.mesh.peers.blade-a]\nlogin_key = \"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureLogin mios-mesh@blade-a\"\nhost_key = \"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureHostA\"\nnames = [\"100.64.0.10\"]\nport = 8100\n[ssh.mesh.peers.dev-guest]\nhost_key = \"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureHostG\"\n"
        );
        let plan = Plan::from_doc(&doc(&text), Path::new("/"), false, "here").unwrap();
        assert_eq!(
            plan.peer_keys,
            vec!["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureLogin".to_owned()]
        );
        assert_eq!(
            plan.peer_hosts,
            vec![
                "[blade-a]:8100,[100.64.0.10]:8100 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureHostA"
                    .to_owned(),
                "dev-guest ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureHostG".to_owned(),
            ]
        );
        for bad in [
            "[ssh.mesh.peers.x]\nlogin_key = \"not a key\"",
            "[ssh.mesh.peers.x]\nhost_key = \"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureHostA\"\nnames = [\"-oProxyCommand=x\"]",
            "[ssh.mesh.peers.x]\nhost_key = \"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAfixtureHostA\"\nport = 0",
        ] {
            let text = format!("{SSOT}\n{bad}\n");
            assert!(Plan::from_doc(&doc(&text), Path::new("/"), false, "here").is_err(), "{bad}");
        }
        assert_eq!(
            peer_key("ssh-rsa AAAAB3NzaC1yc2EAAAADAQAB comment"),
            Some("ssh-rsa AAAAB3NzaC1yc2EAAAADAQAB".into())
        );
        assert_eq!(peer_key("ssh-rsa"), None);
        assert_eq!(peer_key("command=x ssh-rsa AAAAB3NzaC1yc2EAAAADAQAB"), None);
    }

    #[test]
    fn the_managed_block_is_replaced_in_place_and_nothing_else_changes() {
        let lines = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(
            managed("", &lines).unwrap(),
            format!("{BEGIN}\na\nb\n{END}\n")
        );
        let theirs =
            "# >>> mios-credential ssh: x\nssh-ed25519 KEEP\n# <<< mios-credential ssh\nmine\n";
        let once = managed(theirs, &lines).unwrap();
        assert!(once.starts_with(theirs), "{once}");
        let again = managed(&once, &["c".to_owned()]).unwrap();
        assert_eq!(again, format!("{theirs}{BEGIN}\nc\n{END}\n"));
        assert_eq!(managed(&again, &[]).unwrap(), theirs);
        let middle = format!("x\n{BEGIN}\nold\n{END}\ny\n");
        assert_eq!(
            managed(&middle, &lines).unwrap(),
            format!("x\n{BEGIN}\na\nb\n{END}\ny\n")
        );
        assert!(managed(&format!("{BEGIN}\nopen\n"), &lines).is_err());
    }

    #[test]
    fn secrets_env_lines_are_found_set_and_kept() {
        let text = "# fixture\nMIOS_A=1\nMIOS_GUACAMOLE_SSH_KEY=\nMIOS_B='two'\n";
        assert_eq!(secret_value(text, "MIOS_GUACAMOLE_SSH_KEY"), None);
        assert_eq!(secret_value(text, "MIOS_B"), Some("two"));
        let set = with_secret(text, "MIOS_GUACAMOLE_SSH_KEY", "ZmFrZQ==");
        assert_eq!(
            set,
            "# fixture\nMIOS_A=1\nMIOS_GUACAMOLE_SSH_KEY=ZmFrZQ==\nMIOS_B='two'\n"
        );
        assert_eq!(
            secret_value(&set, "MIOS_GUACAMOLE_SSH_KEY"),
            Some("ZmFrZQ==")
        );
        assert_eq!(with_secret("", "MIOS_X", "v"), "MIOS_X=v\n");
    }

    #[test]
    fn a_guests_host_keys_are_trusted_under_its_alias() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            d.path().join("ssh_host_ed25519_key.pub"),
            "ssh-ed25519 AAAAfixtureA root@x\n",
        )
        .unwrap();
        fs::write(
            d.path().join("ssh_host_rsa_key.pub"),
            "ssh-rsa AAAAfixtureB\n",
        )
        .unwrap();
        fs::write(d.path().join("ssh_host_rsa_key"), "private, never read\n").unwrap();
        assert_eq!(
            guest_host_key_lines(d.path(), "dev-guest").unwrap(),
            [
                "dev-guest ssh-ed25519 AAAAfixtureA",
                "dev-guest ssh-rsa AAAAfixtureB"
            ]
        );
        let empty = tempfile::tempdir().unwrap();
        assert!(guest_host_key_lines(empty.path(), "dev-guest").is_err());
    }

    /// The whole provisioning against a fixture root, run as this test's own user with real
    /// ssh-keygen: keys are made once, authorized once, and never printed.
    #[test]
    fn provisioning_makes_and_authorizes_the_keys_once_and_prints_none() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        let home = root.join("home/fixture-user");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(root.join("etc/mios")).unwrap();
        fs::create_dir_all(root.join("etc/ssh")).unwrap();
        fs::write(
            root.join("etc/ssh/ssh_host_ed25519_key.pub"),
            "ssh-ed25519 AAAAfixtureHost\n",
        )
        .unwrap();
        let secrets = root.join("etc/mios/secrets.env");
        fs::write(&secrets, "# stub\nMIOS_OTHER=stub-value\n").unwrap();
        fs::set_permissions(&secrets, fs::Permissions::from_mode(0o600)).unwrap();
        let plan = Plan::from_doc(&doc(SSOT), root, true, "dev-guest").unwrap();
        let me = fs::metadata(root).unwrap();
        let account = Account {
            name: "fixture-user".into(),
            uid: me.uid(),
            gid: me.gid(),
            home: home.clone(),
        };
        // The login's half in-process: this test already runs as the fixture's login.
        let login = |identity: &Path, comment: &str, extra: &[String]| {
            login_step(identity, "ed25519", comment, extra)
        };
        let report = root_step(&plan, &account, "dev-guest", &login).unwrap();
        let text = report.join("\n");
        let env = fs::read_to_string(&secrets).unwrap();
        assert!(
            env.starts_with("# stub\nMIOS_OTHER=stub-value\n"),
            "other secrets are kept"
        );
        let value = secret_value(&env, "MIOS_GUACAMOLE_SSH_KEY")
            .unwrap()
            .to_owned();
        let pem = String::from_utf8(b64_decode(&value).unwrap()).unwrap();
        assert!(pem.contains("PRIVATE KEY"));
        assert_eq!(fs::metadata(&secrets).unwrap().mode() & 0o777, 0o600);
        let identity = home.join(".ssh/mios_mesh_ed25519");
        assert_eq!(fs::metadata(&identity).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(home.join(".ssh")).unwrap().mode() & 0o777,
            0o700
        );
        let keys = fs::read_to_string(home.join(".ssh/authorized_keys")).unwrap();
        let managed_lines: Vec<&str> = keys
            .lines()
            .filter(|l| l.starts_with("restrict,pty "))
            .collect();
        assert_eq!(managed_lines.len(), 2, "{keys}");
        assert_eq!(
            managed_lines[1],
            format!("restrict,pty {}", secret_public(&value).unwrap())
        );
        let known = fs::read_to_string(root.join("etc/ssh/ssh_known_hosts")).unwrap();
        assert!(known.contains("dev-guest ssh-ed25519 AAAAfixtureHost"));
        // Nothing secret reaches the report.
        for secret in [value.as_str(), "PRIVATE KEY", "stub-value"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        assert!(text.contains("set MIOS_GUACAMOLE_SSH_KEY in"));
        // A rerun changes nothing and reports nothing new.
        let before = (
            fs::read(&secrets).unwrap(),
            fs::read(&identity).unwrap(),
            keys.clone(),
            known.clone(),
        );
        let again = root_step(&plan, &account, "dev-guest", &login).unwrap();
        assert!(again.is_empty(), "{again:?}");
        assert_eq!(
            before,
            (
                fs::read(&secrets).unwrap(),
                fs::read(&identity).unwrap(),
                fs::read_to_string(home.join(".ssh/authorized_keys")).unwrap(),
                fs::read_to_string(root.join("etc/ssh/ssh_known_hosts")).unwrap()
            )
        );
        // A secrets.env others may read is refused, untouched.
        fs::set_permissions(&secrets, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(root_step(&plan, &account, "dev-guest", &login)
            .unwrap_err()
            .contains("must be 0600"));
        assert_eq!(fs::metadata(&secrets).unwrap().mode() & 0o777, 0o644);
    }
}
