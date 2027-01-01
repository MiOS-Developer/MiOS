// AI-hint: miosd stateful-backup: backs a pinned stateful service ([k3s.stateful.<name>]) up to another Blade and restores the newest verified snapshot on a surviving node; refuses a target on the Blade that holds the live data.
// AI-related: usr/share/mios/mios.toml [k3s.stateful] [k3s] [ssh.mesh.peers], usr/lib/systemd/system/mios-stateful-backup@.service, usr/lib/systemd/system/mios-stateful-backup-pgvector.timer
//! Backups of pinned stateful services (`miosd stateful-backup`, ADR-0031 decision 3).
//!
//! A service with `data = "pin"` lives on one node. Its `backup_source` is archived on the
//! schedule in `[k3s.stateful.<name>]` and delivered to another Blade, so a drain of the
//! pinned node can restore from the newest snapshot a surviving node holds.
//!
//! - `plan` resolves `backup_target = "other-blade"` to a concrete peer: the first machine
//!   of `[k3s].machines` other than `[k3s].machine_name` that has an `[ssh.mesh.peers]`
//!   table, or the service's `backup_peer`. A target on the holding Blade is an error that
//!   names the service. A node with no other Blade is valid and reported as unprotected.
//! - `backup` writes `<stamp>.tar`, then `<stamp>.tar.manifest.json` (size and SHA-256).
//!   The manifest is written last and sorts after its archive, so a snapshot whose
//!   manifest is present was delivered whole.
//! - `restore` runs on the node that received the snapshots and reads only its own store:
//!   it needs no network. A snapshot that fails verification is refused by name and the
//!   next older one is tried; with none left it fails and leaves the destination alone.
//! - `prune` keeps `backup_keep` verified snapshots and never removes the last good one.
//!
//! This module never copies a snapshot to the holding node and calls it a backup: the
//! only delivery read from the SSOT is `rsync-ssh` to the resolved peer.

use clap::Subcommand;
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::io::{Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use toml::Value;

const MANIFEST_SUFFIX: &str = ".manifest.json";
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;

#[derive(Subcommand, Debug)]
pub enum StatefulBackupCommand {
    /// Show where each pinned service backs up to; --check fails on a same-Blade target
    Plan {
        #[arg(long)]
        check: bool,
    },
    /// Archive one service's backup_source and deliver it to the resolved peer Blade
    Backup { name: String },
    /// Restore the newest verified snapshot this node holds for one service
    Restore {
        name: String,
        /// Destination directory; defaults to the service's backup_source
        #[arg(long)]
        into: Option<PathBuf>,
    },
    /// Drop snapshots beyond backup_keep; never the last good one
    Prune { name: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    pub node: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Service {
    pub name: String,
    pub state_path: PathBuf,
    pub backup_source: PathBuf,
    pub keep: usize,
    pub target: String,
    pub backup_peer: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub machines: Vec<String>,
    pub machine_name: String,
    pub peers: Vec<Peer>,
    pub login: String,
    pub identity_file: String,
    pub store_dir: PathBuf,
    pub transport: String,
    pub services: Vec<Service>,
    /// What is wrong with the units that run the backups; empty when every service has its pair.
    pub wiring: Vec<String>,
}

/// Where one service's backups go.
#[derive(Debug, Clone, PartialEq)]
pub enum Placement {
    Peer(Peer),
    /// No other Blade exists or is reachable. Valid on a standalone node; nothing is written.
    Unprotected(String),
}

fn get<'a>(doc: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(doc, |value, key| value.get(key))
}

fn text(doc: &Value, path: &str) -> Result<String, String> {
    get(doc, path)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("[{path}] is missing or not a string"))
}

fn strings(doc: &Value, path: &str) -> Vec<String> {
    get(doc, path)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The projected environment name of one service's schedule, as [units.*] must reference it.
fn schedule_reference(name: &str) -> String {
    let key: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("${{MIOS_K3S_STATEFUL_{key}_BACKUP_SCHEDULE}}")
}

/// Every [k3s.stateful.<name>] needs its unit pair: an enabled timer whose OnCalendar
/// references the service's backup_schedule instead of restating it, and a service that
/// runs `backup` and `prune` for that name. Each problem names the service.
fn unit_wiring(doc: &Value, name: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let unit = |suffix: &str| {
        doc.get("units")
            .and_then(|units| units.get(format!("mios-stateful-backup-{name}.{suffix}")))
    };
    let timer = unit("timer");
    let reference = schedule_reference(name);
    let calendar = timer
        .and_then(|timer| timer.get("Timer"))
        .and_then(|section| section.get("OnCalendar"))
        .and_then(Value::as_str);
    match calendar {
        None => problems.push(format!(
            "{name}: [units.\"mios-stateful-backup-{name}.timer\"] has no OnCalendar, so nothing schedules its backup"
        )),
        Some(found) if found != reference => problems.push(format!(
            "{name}: its timer's OnCalendar is {found:?}; it must reference {reference} so the schedule is stated once, in [k3s.stateful.{name}]"
        )),
        Some(_) => {}
    }
    if timer
        .and_then(|timer| timer.get("enable"))
        .and_then(Value::as_bool)
        != Some(true)
    {
        problems.push(format!("{name}: its backup timer is not enabled"));
    }
    let commands: Vec<&str> = match unit("service")
        .and_then(|service| service.get("Service"))
        .and_then(|section| section.get("ExecStart"))
    {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(one)) => vec![one.as_str()],
        _ => Vec::new(),
    };
    for verb in ["backup", "prune"] {
        let wanted = format!("stateful-backup {verb} {name}");
        if !commands.iter().any(|command| command.ends_with(&wanted)) {
            problems.push(format!(
                "{name}: its backup service does not run `miosd {wanted}`"
            ));
        }
    }
    problems
}

impl Config {
    /// Every value comes from the resolved SSOT; a missing key is an error, never a default.
    pub fn from_ssot(doc: &Value) -> Result<Self, String> {
        let stateful = get(doc, "k3s.stateful")
            .and_then(Value::as_table)
            .ok_or("[k3s.stateful] is missing")?;
        let mut services = Vec::new();
        for (name, table) in stateful {
            if !table.is_table() {
                continue;
            }
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.contains('/')
                || name.contains('\\')
                || name.contains('\0')
            {
                return Err(format!(
                    "[k3s.stateful.{name:?}]: service name must be a single path component"
                ));
            }
            let field = |key: &str| {
                table
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("[k3s.stateful.{name}].{key} is missing"))
            };
            let keep = table
                .get("backup_keep")
                .and_then(Value::as_integer)
                .filter(|keep| *keep >= 1)
                .ok_or_else(|| format!("[k3s.stateful.{name}].backup_keep must be at least 1"))?;
            services.push(Service {
                name: name.clone(),
                state_path: field("state_path")?.into(),
                backup_source: field("backup_source")?.into(),
                keep: keep as usize,
                target: field("backup_target")?,
                backup_peer: field("backup_peer")?,
            });
        }
        let mut peers = Vec::new();
        if let Some(tables) = get(doc, "ssh.mesh.peers").and_then(Value::as_table) {
            for (node, table) in tables {
                let host = table
                    .get("names")
                    .and_then(Value::as_array)
                    .and_then(|names| names.first())
                    .and_then(Value::as_str);
                let port = table.get("port").and_then(Value::as_integer);
                if let (Some(host), Some(port)) = (host, port) {
                    peers.push(Peer {
                        node: node.clone(),
                        host: host.to_owned(),
                        port: u16::try_from(port)
                            .map_err(|_| format!("[ssh.mesh.peers.{node}].port is not a port"))?,
                    });
                }
            }
        }
        let login_source = text(doc, "ssh.mesh.login_source")?;
        Ok(Self {
            machines: strings(doc, "k3s.machines"),
            machine_name: text(doc, "k3s.machine_name")?,
            peers,
            login: text(doc, &login_source)?,
            identity_file: text(doc, "terminal.sessions.mesh_identity_file")?,
            store_dir: text(doc, "k3s.stateful.store_dir")?.into(),
            transport: text(doc, "k3s.stateful.transport")?,
            wiring: services
                .iter()
                .flat_map(|service| unit_wiring(doc, &service.name))
                .collect(),
            services,
        })
    }

    pub fn load() -> Result<Self, String> {
        let root = std::env::var_os("MIOS_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let doc = mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?;
        Self::from_ssot(&doc)
    }

    pub fn service(&self, name: &str) -> Result<&Service, String> {
        self.services
            .iter()
            .find(|service| service.name == name)
            .ok_or_else(|| format!("[k3s.stateful.{name}] is not declared"))
    }

    /// Resolve one service's target. An error always names the service.
    pub fn placement(&self, service: &Service) -> Result<Placement, String> {
        let name = &service.name;
        if service.target != "other-blade" {
            return Err(format!(
                "{name}: backup_target is {:?}; only \"other-blade\" keeps a backup off the Blade that holds the data",
                service.target
            ));
        }
        let holder = &self.machine_name;
        let same_blade = |peer: &Peer| peer.node == *holder || peer.host == *holder;
        if !service.backup_peer.is_empty() {
            if service.backup_peer == *holder {
                return Err(format!(
                    "{name}: backup_peer {:?} is the Blade that holds the live data",
                    service.backup_peer
                ));
            }
            let peer = self
                .peers
                .iter()
                .find(|peer| peer.node == service.backup_peer)
                .ok_or_else(|| {
                    format!(
                        "{name}: backup_peer {:?} has no [ssh.mesh.peers] table",
                        service.backup_peer
                    )
                })?;
            if same_blade(peer) {
                return Err(format!(
                    "{name}: backup_peer {:?} resolves to the Blade that holds the live data",
                    service.backup_peer
                ));
            }
            return Ok(Placement::Peer(peer.clone()));
        }
        if self.machines.is_empty() && holder.is_empty() {
            return Ok(Placement::Unprotected(
                "this is a standalone node: [k3s].machines is empty".into(),
            ));
        }
        if holder.is_empty() {
            return Err(format!(
                "{name}: [k3s].machines names a roster but [k3s].machine_name is empty, so the holding Blade cannot be told from its peers"
            ));
        }
        for machine in self.machines.iter().filter(|machine| *machine != holder) {
            if let Some(peer) = self.peers.iter().find(|peer| peer.node == *machine) {
                if same_blade(peer) {
                    return Err(format!(
                        "{name}: peer {machine:?} resolves to the Blade that holds the live data"
                    ));
                }
                return Ok(Placement::Peer(peer.clone()));
            }
        }
        Ok(Placement::Unprotected(format!(
            "no machine of [k3s].machines other than {holder:?} has an [ssh.mesh.peers] table"
        )))
    }

    /// This node's store of snapshots received for one service.
    pub fn store(&self, service: &Service) -> PathBuf {
        self.store_dir.join(&service.name)
    }

    /// The rsync argv that delivers a staged snapshot directory to the peer. Built here, run
    /// only by `backup`; `--delay-updates` stages transfers off to the side until the whole
    /// transfer succeeds so a failed run never publishes a partial archive or manifest and
    /// verified prior snapshots remain intact.
    #[cfg(test)]
    pub fn rsync_argv(&self, service: &Service, peer: &Peer, staged: &Path) -> Vec<String> {
        self.rsync_argv_with_identity(service, peer, staged, &self.identity_file)
    }

    fn rsync_argv_with_identity(
        &self,
        service: &Service,
        peer: &Peer,
        staged: &Path,
        identity_file: &str,
    ) -> Vec<String> {
        vec![
            "rsync".into(),
            "-rlt".into(),
            "--delay-updates".into(),
            "--mkpath".into(),
            "--rsh".into(),
            format!(
                "ssh -p {} -i {} -o BatchMode=yes -o StrictHostKeyChecking=yes -o IdentitiesOnly=yes -o ConnectTimeout=15",
                peer.port, identity_file
            ),
            format!("{}/", staged.display()),
            format!(
                "{}@{}:{}/",
                self.login,
                peer.host,
                self.store(service).display()
            ),
        ]
    }
}

#[derive(Debug, Clone)]
struct DeliveryAccount {
    login: String,
    uid: libc::uid_t,
    gid: libc::gid_t,
    home: PathBuf,
}

fn has_unsafe_shell_chars(value: &str) -> bool {
    value.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '\'' | '"' | '\\' | '$' | '`' | ';' | '|' | '&' | '<' | '>' | '(' | ')'
            )
    })
}

fn validate_login(login: &str) -> Result<(), String> {
    if login.is_empty()
        || login.starts_with('-')
        || !login
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(format!("invalid mesh SSH login {login:?}"));
    }
    if login == "root" {
        return Err("mesh SSH login must not be \"root\"; refusing privileged transport".into());
    }
    Ok(())
}

fn validate_peer_host(host: &str) -> Result<(), String> {
    if host.is_empty()
        || host.starts_with('-')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
    {
        return Err(format!("invalid mesh SSH peer host {host:?}"));
    }
    Ok(())
}

fn resolve_login_account(login: &str) -> Result<DeliveryAccount, String> {
    validate_login(login)?;
    let c_login = CString::new(login).map_err(|_| format!("invalid mesh SSH login {login:?}"))?;
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut buf = vec![0u8; 4096];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: c_login is NUL-terminated; pwd, buf, and result are valid writable buffers.
    let rc = unsafe {
        libc::getpwnam_r(
            c_login.as_ptr(),
            pwd.as_mut_ptr(),
            buf.as_mut_ptr().cast::<libc::c_char>(),
            buf.len(),
            &mut result,
        )
    };
    if rc != 0 {
        return Err(format!(
            "failed to look up mesh SSH login {login:?}: {}",
            std::io::Error::from_raw_os_error(rc)
        ));
    }
    if result.is_null() {
        return Err(format!(
            "mesh SSH login {login:?} does not exist on this host"
        ));
    }
    // SAFETY: getpwnam_r succeeded with non-null result pointing to initialized pwd.
    let pwd = unsafe { pwd.assume_init() };
    if pwd.pw_uid == 0 {
        return Err(format!(
            "mesh SSH login {login:?} resolves to uid 0; refusing privileged transport"
        ));
    }
    if pwd.pw_dir.is_null() {
        return Err(format!("mesh SSH login {login:?} has no home directory"));
    }
    // SAFETY: pw_dir is a non-null NUL-terminated C string inside buf.
    let home_str = unsafe { CStr::from_ptr(pwd.pw_dir) }
        .to_str()
        .map_err(|_| format!("mesh SSH login {login:?} home directory is not valid UTF-8"))?;
    let home = PathBuf::from(home_str);
    if !home.is_absolute() {
        return Err(format!(
            "mesh SSH login {login:?} home directory {home_str:?} is not absolute"
        ));
    }
    Ok(DeliveryAccount {
        login: login.to_owned(),
        uid: pwd.pw_uid,
        gid: pwd.pw_gid,
        home,
    })
}

fn resolve_identity_file(identity_file: &str, home: &Path) -> Result<String, String> {
    if identity_file.is_empty() || has_unsafe_shell_chars(identity_file) {
        return Err(format!("invalid mesh SSH identity_file {identity_file:?}"));
    }
    let path = if let Some(rest) = identity_file.strip_prefix("~/") {
        home.join(rest)
    } else if identity_file.starts_with('~') {
        return Err(format!(
            "mesh SSH identity_file {identity_file:?} must use \"~/\" or an absolute path"
        ));
    } else {
        PathBuf::from(identity_file)
    };
    if !path.is_absolute() {
        return Err(format!(
            "mesh SSH identity_file {} is not absolute",
            path.display()
        ));
    }
    let text = path.to_str().ok_or_else(|| {
        format!(
            "mesh SSH identity_file {} is not valid UTF-8",
            path.display()
        )
    })?;
    if has_unsafe_shell_chars(text) {
        return Err(format!(
            "resolved mesh SSH identity_file {text:?} contains unsafe characters"
        ));
    }
    let meta = std::fs::metadata(&path).map_err(|e| {
        format!(
            "mesh SSH identity {} is missing or inaccessible ({e}); provision mesh trust first",
            path.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "mesh SSH identity {} is not a regular file",
            path.display()
        ));
    }
    Ok(text.to_owned())
}

fn verify_host_trust(home: &Path) -> Result<(), String> {
    let candidates = [
        PathBuf::from("/etc/ssh/ssh_known_hosts"),
        home.join(".ssh/known_hosts"),
    ];
    let present = candidates.iter().any(|path| {
        std::fs::metadata(path)
            .map(|meta| meta.is_file() && meta.len() > 0)
            .unwrap_or(false)
    });
    if !present {
        return Err(format!(
            "no non-empty SSH host trust file (/etc/ssh/ssh_known_hosts or {}) is present; refusing unverified delivery",
            home.join(".ssh/known_hosts").display()
        ));
    }
    Ok(())
}

fn chown_path(path: &Path, uid: libc::uid_t, gid: libc::gid_t) -> Result<(), String> {
    let c_path = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| format!("{}: path contains NUL byte", path.display()))?;
    // SAFETY: c_path is a valid NUL-terminated path; lchown never follows symlinks.
    if unsafe { libc::lchown(c_path.as_ptr(), uid, gid) } != 0 {
        return Err(format!(
            "{}: lchown to {uid}:{gid} failed: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn ensure_real_dir(path: &Path) -> Result<std::fs::Metadata, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.file_type().is_dir() {
        return Err(format!("{}: not a real directory", path.display()));
    }
    Ok(meta)
}

fn is_traversable_by(path: &Path, account: &DeliveryAccount) -> Result<bool, String> {
    let meta = ensure_real_dir(path)?;
    let mode = meta.mode();
    let ok = (meta.uid() == account.uid && (mode & 0o100) != 0)
        || (meta.gid() == account.gid && (mode & 0o010) != 0)
        || (mode & 0o001) != 0;
    Ok(ok)
}

fn verify_ancestors_traversable(dir: &Path, account: &DeliveryAccount) -> Result<(), String> {
    for ancestor in dir.ancestors() {
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        if !is_traversable_by(ancestor, account)? {
            return Err(format!(
                "staging ancestor {} is not traversable by mesh login {:?} (uid {}, gid {}); declare receiver/store directory ownership before running backups",
                ancestor.display(),
                account.login,
                account.uid,
                account.gid
            ));
        }
    }
    Ok(())
}

fn verify_trusted_outgoing_parent(
    outgoing: &Path,
    account: &DeliveryAccount,
    euid: libc::uid_t,
) -> Result<(), String> {
    verify_ancestors_traversable(outgoing, account)?;
    if euid == 0 {
        let store_dir = outgoing
            .parent()
            .ok_or_else(|| format!("{} has no parent store directory", outgoing.display()))?;
        for dir in [store_dir, outgoing] {
            let meta = ensure_real_dir(dir)?;
            let mode = meta.mode();
            if meta.uid() != 0 {
                return Err(format!(
                    "{} must be a root-owned real directory (mode 0711) before staging",
                    dir.display()
                ));
            }
            if (mode & 0o022) != 0 {
                return Err(format!(
                    "{} must not be group- or world-writable (mode {:04o})",
                    dir.display(),
                    mode & 0o7777
                ));
            }
        }
    }
    Ok(())
}

fn cleanup_staged(staged: &Path) {
    let _ = std::fs::set_permissions(staged, std::fs::Permissions::from_mode(0o700));
    let _ = std::fs::remove_dir_all(staged);
}

/// Hand off minimum read-only access to the finalized unique staging directory
/// (`root:<account.gid>` 0550 dir, 0440 files) without ever chowning shared parents
/// or granting write access to the unprivileged transport account.
fn handoff_staged_readonly(staged: &Path, account: &DeliveryAccount) -> Result<(), String> {
    for entry in std::fs::read_dir(staged).map_err(|e| format!("{}: {e}", staged.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let meta =
            std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.file_type().is_file() {
            return Err(format!(
                "{}: refusing to hand off non-regular file",
                path.display()
            ));
        }
        chown_path(&path, 0, account.gid)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o440))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    chown_path(staged, 0, account.gid)?;
    std::fs::set_permissions(staged, std::fs::Permissions::from_mode(0o550))
        .map_err(|e| format!("{}: {e}", staged.display()))?;
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct Manifest {
    service: String,
    archive: String,
    size: u64,
    sha256: String,
}

fn open_regular_nofollow(path: &Path) -> Result<std::fs::File, String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    Ok(file)
}

fn digest_file(file: &mut std::fs::File, path: &Path) -> Result<(u64, String), String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size += read as u64;
    }
    let hex = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((size, hex))
}

fn digest(path: &Path) -> Result<(u64, String), String> {
    let mut file = open_regular_nofollow(path)?;
    digest_file(&mut file, path)
}

fn is_valid_stamp(stamp: &str) -> bool {
    let bytes = stamp.as_bytes();
    bytes.len() == 16
        && bytes[8] == b'T'
        && bytes[15] == b'Z'
        && bytes[..8].iter().all(u8::is_ascii_digit)
        && bytes[9..15].iter().all(u8::is_ascii_digit)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let partial = path.with_extension(format!("partial.{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|e| format!("{}: {e}", partial.display()))?;
    let write_res = file.write_all(bytes).and_then(|()| file.sync_all());
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("{}: {e}", partial.display()));
    }
    if let Err(e) = std::fs::rename(&partial, path) {
        let _ = std::fs::remove_file(&partial);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}

/// Archive `source` into `directory` as `<stamp>.tar` plus its manifest; returns the archive.
pub fn snapshot(
    service: &Service,
    source: &Path,
    directory: &Path,
    stamp: &str,
) -> Result<PathBuf, String> {
    if !is_valid_stamp(stamp) {
        return Err(format!(
            "{}: stamp {stamp:?} is not a valid UTC snapshot stamp",
            service.name
        ));
    }
    if !source.is_dir() {
        return Err(format!(
            "{}: backup_source {} is not a directory",
            service.name,
            source.display()
        ));
    }
    std::fs::create_dir_all(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let name = format!("{stamp}.tar");
    let archive = directory.join(&name);
    let partial = directory.join(format!("{name}.partial.{}", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)
        .map_err(|e| format!("{}: {e}", partial.display()))?;
    let mut builder = tar::Builder::new(file);
    builder.follow_symlinks(false);
    builder
        .append_dir_all(".", source)
        .and_then(|()| builder.into_inner())
        .and_then(|file| file.sync_all())
        .map_err(|e| format!("{}: archiving {}: {e}", service.name, source.display()))?;
    std::fs::rename(&partial, &archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let (size, sha256) = digest(&archive)?;
    let manifest = Manifest {
        service: service.name.clone(),
        archive: name.clone(),
        size,
        sha256,
    };
    write_atomic(
        &directory.join(format!("{name}{MANIFEST_SUFFIX}")),
        &serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?,
    )?;
    Ok(archive)
}

/// Archives in `store` that have a manifest, newest first (stamps sort by time).
fn snapshots(store: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    match std::fs::symlink_metadata(store) {
        Ok(meta) if meta.file_type().is_dir() => {}
        Ok(_) => {
            return Err(format!(
                "{}: store is not a real directory",
                store.display()
            ))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(format!("{}: {error}", store.display())),
    }
    let entries = match std::fs::read_dir(store) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => return Err(format!("{}: {error}", store.display())),
    };
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if let Some(archive) = name.strip_suffix(MANIFEST_SUFFIX) {
            if let Some(stamp) = archive.strip_suffix(".tar") {
                if is_valid_stamp(stamp) {
                    found.push(store.join(archive));
                }
            }
        }
    }
    found.sort();
    found.reverse();
    Ok(found)
}

/// Open and verify a snapshot in one step, returning the verified archive descriptor rewound
/// to offset 0 so callers can unpack the exact descriptor that was verified (no reopen race).
fn verify_open(service: &Service, archive: &Path) -> Result<std::fs::File, String> {
    let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some(stamp) = name.strip_suffix(".tar") else {
        return Err("archive name is not a valid snapshot".into());
    };
    if !is_valid_stamp(stamp) || name.contains('/') {
        return Err("archive stamp is not a valid UTC snapshot stamp".into());
    }
    let manifest_path = archive.with_file_name(format!("{name}{MANIFEST_SUFFIX}"));
    let manifest_file =
        open_regular_nofollow(&manifest_path).map_err(|e| format!("manifest unreadable: {e}"))?;
    let mut raw = Vec::new();
    manifest_file
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("manifest unreadable: {e}"))?;
    if raw.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(format!("manifest exceeds {MAX_MANIFEST_BYTES} byte limit"));
    }
    let manifest: Manifest =
        serde_json::from_slice(&raw).map_err(|e| format!("manifest is not valid: {e}"))?;
    if manifest.service != service.name || manifest.archive != name {
        return Err("manifest belongs to another snapshot".into());
    }
    let mut archive_file =
        open_regular_nofollow(archive).map_err(|e| format!("archive unreadable: {e}"))?;
    let (size, sha256) =
        digest_file(&mut archive_file, archive).map_err(|e| format!("archive unreadable: {e}"))?;
    if size != manifest.size {
        return Err(format!(
            "archive is {size} bytes, manifest records {}",
            manifest.size
        ));
    }
    if sha256 != manifest.sha256 {
        return Err("archive digest differs from the manifest".into());
    }
    archive_file
        .seek(SeekFrom::Start(0))
        .map_err(|e| format!("archive seek failed: {e}"))?;
    Ok(archive_file)
}

/// A snapshot is good only if its manifest parses, names this service and archive, and the
/// archive on disk has the recorded size and digest.
pub fn verify(service: &Service, archive: &Path) -> Result<(), String> {
    verify_open(service, archive).map(|_| ())
}

/// What a restore did: the snapshot used, and each newer snapshot it refused and why.
#[derive(Debug)]
pub struct Restored {
    pub archive: PathBuf,
    pub refused: Vec<(PathBuf, String)>,
}

/// Restore the newest verified snapshot in `store` into `into`, which must be absent or
/// empty. The archive is unpacked beside the destination and renamed into place, so a
/// failure leaves the destination as it was.
pub fn restore(service: &Service, store: &Path, into: &Path) -> Result<Restored, String> {
    let name = &service.name;
    match std::fs::symlink_metadata(into) {
        Ok(meta) if meta.file_type().is_dir() => {
            if std::fs::read_dir(into)
                .map_err(|e| format!("{}: {e}", into.display()))?
                .next()
                .is_some()
            {
                return Err(format!(
                    "{name}: {} is not empty; a restore never overwrites existing state",
                    into.display()
                ));
            }
        }
        Ok(_) => {
            return Err(format!(
                "{name}: {} exists and is not a real directory; refusing to overwrite",
                into.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("{}: {error}", into.display())),
    }
    let mut refused = Vec::new();
    let mut chosen = None;
    for archive in snapshots(store)? {
        match verify_open(service, &archive) {
            Ok(file) => {
                chosen = Some((archive, file));
                break;
            }
            Err(reason) => refused.push((archive, reason)),
        }
    }
    let Some((archive, file)) = chosen else {
        let detail: Vec<String> = refused
            .iter()
            .map(|(path, reason)| format!("{}: {reason}", path.display()))
            .collect();
        return Err(format!(
            "{name}: no verified snapshot in {} ({})",
            store.display(),
            if detail.is_empty() {
                "it holds none".into()
            } else {
                detail.join("; ")
            }
        ));
    };
    let parent = into
        .parent()
        .ok_or_else(|| format!("{name}: {} has no parent directory", into.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    let staging = parent.join(format!(
        ".{}.restore-{}",
        into.file_name().and_then(|n| n.to_str()).unwrap_or(name),
        std::process::id()
    ));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(|e| format!("{}: {e}", staging.display()))?;
    let unpack = || -> Result<(), String> {
        let mut reader = tar::Archive::new(file);
        reader.set_preserve_permissions(true);
        reader.set_preserve_mtime(true);
        // SAFETY: geteuid has no preconditions and cannot fail.
        #[cfg(unix)]
        reader.set_preserve_ownerships(unsafe { libc::geteuid() } == 0);
        reader
            .unpack(&staging)
            .map_err(|e| format!("{name}: unpacking {}: {e}", archive.display()))?;
        match std::fs::symlink_metadata(into) {
            Ok(meta) if meta.file_type().is_dir() => {
                std::fs::remove_dir(into).map_err(|e| format!("{}: {e}", into.display()))?;
            }
            Ok(_) => {
                return Err(format!(
                    "{name}: {} is not a real directory; refusing to overwrite",
                    into.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", into.display())),
        }
        std::fs::rename(&staging, into).map_err(|e| format!("{}: {e}", into.display()))
    };
    if let Err(error) = unpack() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(error);
    }
    Ok(Restored { archive, refused })
}

/// Remove verified snapshots beyond `keep`, and unverifiable ones older than the newest
/// good one. With no good snapshot nothing is removed. Unowned/orphan files without a
/// manifest are never deleted. Returns the removed archives.
pub fn prune(service: &Service, store: &Path) -> Result<Vec<PathBuf>, String> {
    let mut good = 0usize;
    let mut doomed = Vec::new();
    for archive in snapshots(store)? {
        if verify(service, &archive).is_ok() {
            good += 1;
            if good > service.keep.max(1) {
                doomed.push(archive);
            }
        } else if good > 0 {
            doomed.push(archive);
        }
    }
    for archive in &doomed {
        let name = archive.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let manifest = archive.with_file_name(format!("{name}{MANIFEST_SUFFIX}"));
        // The manifest goes first: a snapshot without one is never offered for restore.
        std::fs::remove_file(&manifest).map_err(|e| format!("{}: {e}", manifest.display()))?;
        match std::fs::remove_file(archive) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("{}: {error}", archive.display())),
        }
    }
    Ok(doomed)
}

fn unprotected(service: &Service, reason: &str) -> String {
    format!(
        "{}: UNPROTECTED, no backup is written: {reason}",
        service.name
    )
}

pub fn run(command: &StatefulBackupCommand) -> Result<(), String> {
    let config = Config::load()?;
    match command {
        StatefulBackupCommand::Plan { check } => {
            let mut errors = Vec::new();
            for service in &config.services {
                match config.placement(service) {
                    Ok(Placement::Peer(peer)) => println!(
                        "{}: {} -> {} ({}:{}) {}",
                        service.name,
                        service.backup_source.display(),
                        peer.node,
                        peer.host,
                        peer.port,
                        config.store(service).display()
                    ),
                    Ok(Placement::Unprotected(reason)) => {
                        println!("{}", unprotected(service, &reason))
                    }
                    Err(error) => errors.push(error),
                }
            }
            errors.extend(config.wiring.iter().cloned());
            for error in &errors {
                eprintln!("[miosd] stateful-backup: {error}");
            }
            if *check && !errors.is_empty() {
                return Err(format!(
                    "{} problem(s) with the off-Blade backup of stateful services",
                    errors.len()
                ));
            }
            Ok(())
        }
        StatefulBackupCommand::Backup { name } => {
            let service = config.service(name)?;
            let peer = match config.placement(service)? {
                Placement::Peer(peer) => peer,
                Placement::Unprotected(reason) => {
                    println!("{}", unprotected(service, &reason));
                    return Ok(());
                }
            };
            if config.transport != "rsync-ssh" {
                return Err(format!(
                    "{name}: [k3s.stateful].transport {:?} is not supported; only \"rsync-ssh\" reaches another Blade",
                    config.transport
                ));
            }
            if !service.backup_source.is_dir() {
                println!(
                    "{name}: {} is absent, so this node does not hold the service; nothing to back up",
                    service.backup_source.display()
                );
                return Ok(());
            }
            validate_peer_host(&peer.host).map_err(|e| format!("{name}: {e}"))?;
            let account =
                resolve_login_account(&config.login).map_err(|e| format!("{name}: {e}"))?;
            // SAFETY: geteuid has no preconditions and cannot fail.
            let euid = unsafe { libc::geteuid() };
            if euid != 0 && euid != account.uid {
                return Err(format!(
                    "{name}: running as uid {euid}, cannot deliver as mesh login {:?} (uid {})",
                    account.login, account.uid
                ));
            }
            let identity_file = resolve_identity_file(&config.identity_file, &account.home)
                .map_err(|e| format!("{name}: {e}"))?;
            verify_host_trust(&account.home).map_err(|e| format!("{name}: {e}"))?;
            let outgoing = config.store_dir.join(".outgoing");
            verify_trusted_outgoing_parent(&outgoing, &account, euid)
                .map_err(|e| format!("{name}: {e}"))?;
            let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
            let staged =
                outgoing.join(format!("{}-{}-{}", service.name, std::process::id(), stamp));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&staged)
                .map_err(|e| {
                    format!("{name}: creating private staging {}: {e}", staged.display())
                })?;
            let archive = match snapshot(service, &service.backup_source, &staged, &stamp) {
                Ok(archive) => archive,
                Err(error) => {
                    cleanup_staged(&staged);
                    return Err(error);
                }
            };
            if euid == 0 {
                if let Err(error) = handoff_staged_readonly(&staged, &account) {
                    cleanup_staged(&staged);
                    return Err(format!("{name}: {error}"));
                }
            }
            let argv = config.rsync_argv_with_identity(service, &peer, &staged, &identity_file);
            let mut cmd = std::process::Command::new(&argv[0]);
            cmd.args(&argv[1..])
                .env("HOME", &account.home)
                .env("USER", &account.login)
                .env("LOGNAME", &account.login);
            if euid == 0 {
                // CommandExt::uid clears supplementary groups before dropping uid.
                cmd.gid(account.gid).uid(account.uid);
                // SAFETY: only inspect the group count after the drop. No allocation or locks.
                unsafe {
                    cmd.pre_exec(|| match libc::getgroups(0, std::ptr::null_mut()) {
                        0 => Ok(()),
                        -1 => Err(std::io::Error::last_os_error()),
                        _ => Err(std::io::Error::from_raw_os_error(libc::EPERM)),
                    });
                }
            }
            let status = cmd
                .status()
                .map_err(|e| format!("{name}: {}: {e}", argv[0]));
            // The staged copy is removed either way: it is on the holding Blade.
            cleanup_staged(&staged);
            if !status?.success() {
                return Err(format!(
                    "{name}: delivery to {} ({}:{}) failed (receiver store {} unavailable or SSH trust rejected); no backup was written",
                    peer.node,
                    peer.host,
                    peer.port,
                    config.store(service).display()
                ));
            }
            println!(
                "{name}: {} delivered to {}",
                archive
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default(),
                peer.node
            );
            Ok(())
        }
        StatefulBackupCommand::Restore { name, into } => {
            let service = config.service(name)?;
            let into = into
                .clone()
                .unwrap_or_else(|| service.backup_source.clone());
            let restored = restore(service, &config.store(service), &into)?;
            for (archive, reason) in &restored.refused {
                eprintln!(
                    "[miosd] stateful-backup: {name}: REFUSED {}: {reason}",
                    archive.display()
                );
            }
            println!(
                "{name}: restored {} into {}",
                restored.archive.display(),
                into.display()
            );
            if service.backup_source != service.state_path {
                println!(
                    "{name}: this placed the newest verified dump in {}. It did not load it into {}: load it with the existing database restore tooling.",
                    into.display(),
                    service.state_path.display()
                );
            }
            Ok(())
        }
        StatefulBackupCommand::Prune { name } => {
            let service = config.service(name)?;
            for archive in prune(service, &config.store(service))? {
                println!("{name}: removed {}", archive.display());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(name: &str) -> Service {
        Service {
            name: name.into(),
            state_path: "/state".into(),
            backup_source: "/state".into(),
            keep: 2,
            target: "other-blade".into(),
            backup_peer: String::new(),
        }
    }

    fn fleet(machine_name: &str, machines: &[&str], peers: &[(&str, &str)]) -> Config {
        Config {
            machines: machines.iter().map(|m| (*m).into()).collect(),
            machine_name: machine_name.into(),
            peers: peers
                .iter()
                .map(|(node, host)| Peer {
                    node: (*node).into(),
                    host: (*host).into(),
                    port: 22,
                })
                .collect(),
            login: "mios".into(),
            identity_file: "/id".into(),
            store_dir: "/store".into(),
            transport: "rsync-ssh".into(),
            services: vec![service("forge")],
            wiring: Vec::new(),
        }
    }

    fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        fn walk(root: &Path, at: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
            let mut entries: Vec<_> = std::fs::read_dir(at)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            entries.sort();
            for path in entries {
                if path.is_dir() {
                    out.push((path.strip_prefix(root).unwrap().into(), Vec::new()));
                    walk(root, &path, out);
                } else {
                    out.push((
                        path.strip_prefix(root).unwrap().into(),
                        std::fs::read(&path).unwrap(),
                    ));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out
    }

    fn state(root: &Path, marker: &str) -> PathBuf {
        let source = root.join(format!("state-{marker}"));
        std::fs::create_dir_all(source.join("repos/a.git")).unwrap();
        std::fs::write(source.join("repos/a.git/HEAD"), marker).unwrap();
        std::fs::write(source.join("blob.bin"), [0u8, 255, 10, 13, 0]).unwrap();
        std::fs::create_dir_all(source.join("empty")).unwrap();
        source
    }

    #[test]
    fn target_resolves_to_another_blade_and_a_same_blade_target_names_the_service() {
        let forge = service("forge");
        let fleet_of_two = fleet("a", &["a", "b"], &[("b", "b.mesh")]);
        assert_eq!(
            fleet_of_two.placement(&forge).unwrap(),
            Placement::Peer(Peer {
                node: "b".into(),
                host: "b.mesh".into(),
                port: 22
            })
        );
        // A standalone node and a roster with no reachable peer are valid, and unprotected.
        for config in [fleet("", &[], &[]), fleet("a", &["a", "b"], &[])] {
            assert!(matches!(
                config.placement(&forge).unwrap(),
                Placement::Unprotected(_)
            ));
        }
        // Same Blade, four ways: each is an error that names the service.
        let pinned_to_self = Service {
            backup_peer: "a".into(),
            ..forge.clone()
        };
        let local_target = Service {
            target: "same-blade".into(),
            ..forge.clone()
        };
        for (config, service) in [
            (fleet_of_two.clone(), pinned_to_self),
            (fleet_of_two.clone(), local_target),
            (fleet("a", &["a", "b"], &[("b", "a")]), forge.clone()),
            (fleet("", &["a", "b"], &[("b", "b.mesh")]), forge.clone()),
        ] {
            let error = config.placement(&service).unwrap_err();
            assert!(error.starts_with("forge: "), "{error}");
        }
    }

    #[test]
    fn a_backup_restores_byte_identical_and_a_damaged_newest_falls_back_or_fails() {
        let root = tempfile::tempdir().unwrap();
        let forge = service("forge");
        let peer_store = root.path().join("peer/forge");
        let old = state(root.path(), "old");
        let new = state(root.path(), "new");
        snapshot(&forge, &old, &peer_store, "20260101T000000Z").unwrap();
        let newest = snapshot(&forge, &new, &peer_store, "20260102T000000Z").unwrap();

        let into = root.path().join("restored");
        let restored = restore(&forge, &peer_store, &into).unwrap();
        assert_eq!(restored.archive, newest);
        assert!(restored.refused.is_empty());
        assert_eq!(tree(&into), tree(&new));

        // Existing state is never overwritten.
        assert!(restore(&forge, &peer_store, &into)
            .unwrap_err()
            .contains("not empty"));

        // A truncated newest snapshot is refused by name and the previous one is used.
        let bytes = std::fs::read(&newest).unwrap();
        std::fs::write(&newest, &bytes[..bytes.len() / 2]).unwrap();
        let fallback = root.path().join("fallback");
        let restored = restore(&forge, &peer_store, &fallback).unwrap();
        assert_eq!(restored.refused.len(), 1);
        assert_eq!(restored.refused[0].0, newest);
        assert_eq!(tree(&fallback), tree(&old));

        // Same size, different bytes: the digest catches it.
        let mut flipped = bytes.clone();
        flipped[bytes.len() / 2] ^= 0xff;
        std::fs::write(&newest, &flipped).unwrap();
        assert!(verify(&forge, &newest).unwrap_err().contains("digest"));

        // With every snapshot damaged the restore fails and leaves no destination behind.
        let older = peer_store.join("20260101T000000Z.tar");
        std::fs::write(&older, b"not a tar").unwrap();
        let nowhere = root.path().join("nowhere");
        let error = restore(&forge, &peer_store, &nowhere).unwrap_err();
        assert!(error.starts_with("forge: no verified snapshot"), "{error}");
        assert!(!nowhere.exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 5);
    }

    #[test]
    fn retention_keeps_the_newest_verified_and_never_the_only_good_one() {
        let root = tempfile::tempdir().unwrap();
        let forge = service("forge");
        let store = root.path().join("peer/forge");
        let source = state(root.path(), "x");
        let stamps = ["20260101T000000Z", "20260102T000000Z", "20260103T000000Z"];
        let archives: Vec<PathBuf> = stamps
            .iter()
            .map(|stamp| snapshot(&forge, &source, &store, stamp).unwrap())
            .collect();

        // keep = 2: only the oldest goes.
        assert_eq!(prune(&forge, &store).unwrap(), vec![archives[0].clone()]);
        assert!(!archives[0].exists());

        // The newest is damaged; one good snapshot is left and must survive any keep.
        std::fs::write(&archives[2], b"damaged").unwrap();
        let keep_one = Service {
            keep: 1,
            ..forge.clone()
        };
        assert!(prune(&keep_one, &store).unwrap().is_empty());
        assert!(verify(&forge, &archives[1]).is_ok());

        // With no good snapshot at all, nothing is removed.
        std::fs::write(&archives[1], b"damaged").unwrap();
        assert!(prune(&keep_one, &store).unwrap().is_empty());
        assert_eq!(snapshots(&store).unwrap().len(), 2);
    }

    #[test]
    fn the_shipped_ssot_wires_every_service_and_delivery_names_only_the_peer() {
        let doc: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let config = Config::from_ssot(&doc).unwrap();
        assert!(!config.services.is_empty());
        assert_eq!(config.wiring, Vec::<String>::new());
        assert!(config.store_dir.is_absolute());
        for service in &config.services {
            // The vendor default is one node: valid, and reported as unprotected.
            assert!(matches!(
                config.placement(service).unwrap(),
                Placement::Unprotected(_)
            ));
        }
        let service = &config.services[0];
        let peer = Peer {
            node: "b".into(),
            host: "b.mesh".into(),
            port: 2222,
        };
        let argv = config.rsync_argv(service, &peer, Path::new("/staged"));
        assert_eq!(argv[0], "rsync");
        assert!(argv[5].starts_with("ssh -p 2222 -i "));
        assert_eq!(argv[6], "/staged/");
        assert_eq!(
            argv[7],
            format!(
                "{}@b.mesh:{}/",
                config.login,
                config.store(service).display()
            )
        );
    }

    #[test]
    fn a_service_without_its_unit_pair_or_with_a_restated_schedule_is_named() {
        let wired = r#"
            [units."mios-stateful-backup-wiki.timer"]
            enable = true
            [units."mios-stateful-backup-wiki.timer".Timer]
            OnCalendar = '${MIOS_K3S_STATEFUL_WIKI_BACKUP_SCHEDULE}'
            [units."mios-stateful-backup-wiki.service".Service]
            ExecStart = ['/usr/bin/miosd stateful-backup backup wiki', '/usr/bin/miosd stateful-backup prune wiki']
        "#;
        let parse = |text: &str| toml::from_str::<Value>(text).unwrap();
        assert_eq!(unit_wiring(&parse(wired), "wiki"), Vec::<String>::new());

        // The schedule typed into the unit: one problem, naming the service.
        let restated = wired.replace(
            "${MIOS_K3S_STATEFUL_WIKI_BACKUP_SCHEDULE}",
            "*-*-* 03:00:00",
        );
        let problems = unit_wiring(&parse(&restated), "wiki");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].starts_with("wiki: ") && problems[0].contains("OnCalendar"));

        // No prune, a disabled timer, and no units at all: each named.
        let no_prune = wired.replace(", '/usr/bin/miosd stateful-backup prune wiki'", "");
        let problems = unit_wiring(&parse(&no_prune), "wiki");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("prune wiki"));
        let disabled = wired.replace("enable = true", "enable = false");
        assert_eq!(unit_wiring(&parse(&disabled), "wiki").len(), 1);
        let none = unit_wiring(&parse(""), "wiki");
        assert_eq!(none.len(), 4, "{none:?}");
        assert!(none.iter().all(|problem| problem.starts_with("wiki: ")));
        // A hyphenated name maps to the projected variable the same way the SSOT does.
        assert_eq!(
            schedule_reference("wiki-db"),
            "${MIOS_K3S_STATEFUL_WIKI_DB_BACKUP_SCHEDULE}"
        );
    }
}
