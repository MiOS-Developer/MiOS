// AI-hint: `miosd ide` (also `mios ide`) -- the ONE IDE ([ide]): `allowed` is the mios-ide user Quadlet's ExecCondition ([ide].enabled, the operator's own account, the capability markers its [blade.requires] entry names), `prepare` its ExecStartPre run as the operator (the persistent IDE home, a one-time copy-only import of the code-server data mios-agents served, the SSOT code-server settings and keybindings merged in, the applied login, the [workspace].repos checkouts), `status` what this host serves (the remote_avail "ide" row plus the login state, JSON) and `credentials` the root-only login report (`--show` prints a generated login, never by default).
// AI-related: usr/share/mios/mios.toml, usr/share/mios/ide/Containerfile, usr/share/containers/systemd/users/mios-ide.container, usr/lib/mios/mios_credentials.py, usr/libexec/mios/mios-credential, tools/native/mios-service-core/src/remote_avail.rs, src/mios-rs/miosd/src/main.rs
// AI-functions: Action, Ide::load, Ide::from_doc, denied, prepare, merge_settings, import_agents_data, web_dir_problem, status, run

use serde_json::{json, Value as Json};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use toml::Value;

// The capability markers role-apply writes (shared with the availability report).
use mios_service_core::remote_avail::MARKERS;

/// Written into the IDE's user-data dir once the mios-agents import ran: the import never repeats.
const IMPORT_MARK: &str = ".mios-ide-imported";
/// The Quadlet name [blade.requires] gates the IDE under.
const QUADLET: &str = "mios-ide";
/// The IDE's [remote.apps] id in the availability report.
const APP: &str = "ide";

#[derive(clap::Subcommand, Debug)]
pub enum Action {
    /// The mios-ide ExecCondition: exit 0 when this account serves the IDE here, 1 (skip) otherwise
    Allowed {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// The mios-ide ExecStartPre, as the operator: home, mios-agents import, SSOT settings, socket directory, [workspace] checkouts
    Prepare {
        #[arg(long, default_value = "/")]
        root: String,
        /// Leave missing [workspace].repos checkouts uncloned
        #[arg(long)]
        no_clone: bool,
    },
    /// What this host serves for the IDE (JSON: allowed, login, the remote_avail "ide" row)
    Status {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// How to sign in to the IDE: with the MiOS account (it has no login of its own)
    Credentials {
        #[arg(long, hide = true)]
        show: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    pub name: String,
    pub url: String,
    pub label: String,
}

/// [ide] resolved against the layered SSOT, every ${MIOS_*} reference expanded.
#[derive(Debug, Clone)]
pub struct Ide {
    pub enabled: bool,
    pub unit: String,
    pub image: String,
    pub home: PathBuf,
    pub workspaces: PathBuf,
    pub workspace_file: String,
    /// The host directory [ide].system_root is mounted over, inside `workspaces`.
    pub system_mount: PathBuf,
    pub repos: Vec<Repo>,
    pub migrate_from: Option<PathBuf>,
    pub settings: Vec<String>,
    pub keybindings: Vec<String>,
    pub capabilities: Vec<String>,
    pub operator: String,
    /// Where code-server's only listener is ([ide].web_dir).
    pub web_dir: PathBuf,
    pub clone_timeout: Duration,
}

fn at<'a>(doc: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted.split('.').try_fold(doc, |v, k| v.get(k))
}

fn export_name(dotted: &str) -> String {
    format!(
        "MIOS_{}",
        dotted.to_ascii_uppercase().replace(['.', '-'], "_")
    )
}

/// A string key, taken from the resolver's cross-resolved export when it has one.
fn text(doc: &Value, exports: &BTreeMap<String, String>, dotted: &str) -> Result<String, String> {
    let raw = at(doc, dotted)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("[{}] is missing or not a string", dotted))?;
    let value = match exports.get(&export_name(dotted)) {
        Some(v) if !v.is_empty() => v.clone(),
        _ => mios_resolver::expand::expand(raw, exports).text,
    };
    if value.contains("${") || value.trim().is_empty() {
        return Err(format!("[{dotted}] = {raw:?} does not resolve"));
    }
    Ok(value)
}

fn strings(doc: &Value, dotted: &str) -> Result<Vec<String>, String> {
    match at(doc, dotted) {
        None => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| format!("[{dotted}] entries must be strings"))
            })
            .collect(),
        Some(_) => Err(format!("[{dotted}] must be an array of strings")),
    }
}

/// A [workspace].repos name is one path component of the workspace root.
fn repo_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 100
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

fn repo_url_ok(url: &str) -> bool {
    url.starts_with("https://") && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl Ide {
    pub fn load(root: &Path) -> Result<Self, String> {
        let doc = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
        Self::from_doc(&doc)
    }

    pub fn from_doc(doc: &Value) -> Result<Self, String> {
        let mut exports =
            mios_resolver::emit::build_exports_map(doc, mios_resolver::stack_offset_of(doc));
        mios_resolver::emit::resolve_cross_references(&mut exports);
        let enabled = at(doc, "ide.enabled")
            .and_then(Value::as_bool)
            .ok_or("[ide].enabled must be a boolean")?;
        let primary = text(doc, &exports, "workspace.primary")?;
        if !repo_name_ok(&primary) {
            return Err(format!(
                "[workspace].primary {primary:?} is not one path component"
            ));
        }
        let root = text(doc, &exports, "workspace.root")?;
        let workspace_file = text(doc, &exports, "workspace.code_workspace")?;
        if !repo_name_ok(&workspace_file)
            || workspace_file.starts_with('.')
            || !workspace_file.ends_with(".code-workspace")
        {
            return Err(
                "[workspace].code_workspace must be a plain .code-workspace filename".into(),
            );
        }
        let system_root = text(doc, &exports, "ide.system_root")?;
        let system_name = Path::new(&system_root)
            .strip_prefix(&root)
            .ok()
            .and_then(|p| p.to_str())
            .filter(|n| repo_name_ok(n))
            .ok_or_else(|| {
                format!("[ide].system_root {system_root:?} is not a folder of [workspace].root")
            })?
            .to_owned();
        let mut repos = Vec::new();
        if let Some(list) = at(doc, "workspace.repos").and_then(Value::as_array) {
            for entry in list {
                let name = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let raw_url = entry.get("url").and_then(Value::as_str).unwrap_or_default();
                let url = mios_resolver::expand::expand(raw_url, &exports).text;
                if !repo_name_ok(name) || url.contains("${") || !repo_url_ok(&url) {
                    return Err(format!(
                        "[workspace].repos entry {name:?} needs a plain name and an https:// url"
                    ));
                }
                if repos.iter().any(|r: &Repo| r.name == name) {
                    return Err(format!("[workspace].repos names {name:?} twice"));
                }
                let label = entry
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                    .unwrap_or(name);
                repos.push(Repo {
                    name: name.to_owned(),
                    url,
                    label: label.to_owned(),
                });
            }
        }
        let migrate_from = match at(doc, "ide.migrate_from") {
            None => None,
            Some(_) => Some(PathBuf::from(text(doc, &exports, "ide.migrate_from")?)),
        };
        let clone_timeout = at(doc, "ide.clone_timeout_s")
            .and_then(Value::as_integer)
            .and_then(|s| u64::try_from(s).ok())
            .filter(|s| *s > 0)
            .ok_or("[ide].clone_timeout_s must be a positive integer")?;
        let home = PathBuf::from(text(doc, &exports, "paths.var_ide_dir")?);
        let workspaces = PathBuf::from(text(doc, &exports, "ide.workspaces_dir")?);
        if repos.iter().any(|r: &Repo| r.name == system_name) {
            return Err(format!(
                "[ide].system_root {system_root:?} is a [workspace].repos checkout"
            ));
        }
        for (what, p) in [
            ("[paths].var_ide_dir", &home),
            ("[ide].workspaces_dir", &workspaces),
        ] {
            if !p.is_absolute() {
                return Err(format!("{what} {} is not absolute", p.display()));
            }
        }
        Ok(Self {
            enabled,
            unit: text(doc, &exports, "ide.unit")?,
            image: text(doc, &exports, "ide.image")?,
            home,
            system_mount: workspaces.join(system_name),
            workspaces,
            workspace_file,
            repos,
            migrate_from,
            settings: strings(doc, "ide.settings")?,
            keybindings: strings(doc, "ide.keybindings")?,
            capabilities: strings(doc, &format!("blade.requires.{QUADLET}"))?,
            operator: text(doc, &exports, "identity.username")?,
            web_dir: PathBuf::from(text(doc, &exports, "ide.web_dir")?),
            clone_timeout: Duration::from_secs(clone_timeout),
        })
    }

    /// code-server's user-data dir (settings, globalStorage, the extensions under it).
    pub fn data_dir(&self) -> PathBuf {
        self.home.join(".local/share/code-server")
    }
}

/// Why `caller` does not serve the IDE on the host at `root`, or None when it does.
pub fn denied(ide: &Ide, root: &Path, caller: &str) -> Option<String> {
    if !ide.enabled {
        return Some("[ide].enabled = false".into());
    }
    if caller != ide.operator {
        return Some(format!(
            "the IDE is the operator's ([identity].username {}), not {caller}'s",
            ide.operator
        ));
    }
    ide.capabilities
        .iter()
        .find(|cap| !root.join(MARKERS).join(cap.as_str()).is_file())
        .map(|cap| {
            format!(
                "this host's role does not grant {cap} ([blade.requires].{QUADLET}): no /{MARKERS}/{cap}"
            )
        })
}

/// This process's account name (None when NSS has none for it).
fn caller_name() -> Option<String> {
    // SAFETY: geteuid has no failure mode.
    let uid = unsafe { libc::geteuid() };
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        // SAFETY: `pw` is zeroed and `result` null before each reentrant call; `buf` outlives `pw`.
        unsafe {
            let mut pw: libc::passwd = std::mem::zeroed();
            let mut result = std::ptr::null_mut();
            let rc = libc::getpwuid_r(
                uid,
                &mut pw,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            );
            if rc == libc::EINTR {
                continue;
            }
            if rc == libc::ERANGE && buf.len() < 1024 * 1024 {
                let next = buf.len() * 2;
                buf.resize(next, 0);
                continue;
            }
            if rc != 0 || result.is_null() || pw.pw_name.is_null() {
                return None;
            }
            return Some(
                std::ffi::CStr::from_ptr(pw.pw_name)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
}

/// Add every top-level key of `source` that `target` lacks; the operator's own values stay.
/// Ok(None) = nothing to add; Err = the target is not a JSON object (left as it is).
pub fn merge_settings(source: &Json, target: Option<&str>) -> Result<Option<String>, String> {
    let src = source
        .as_object()
        .ok_or("the SSOT code-server settings are not a JSON object")?;
    let Some(text) = target else {
        return serde_json::to_string_pretty(source)
            .map(|t| Some(t + "\n"))
            .map_err(|e| e.to_string());
    };
    let mut have: Json = serde_json::from_str(text)
        .map_err(|e| format!("the IDE settings.json does not parse ({e}); left as it is"))?;
    let obj = have
        .as_object_mut()
        .ok_or("the IDE settings.json is not a JSON object; left as it is")?;
    let mut added = false;
    for (k, v) in src {
        if !obj.contains_key(k) {
            obj.insert(k.clone(), v.clone());
            added = true;
        }
    }
    // The generated IDE commands must reach the editor even with terminal focus.
    // Preserve a user's explicit negative entry and all existing unrelated values.
    let capture = "terminal.integrated.commandsToSkipShell";
    if let (Some(required), Some(existing)) = (
        src.get(capture).and_then(Json::as_array),
        obj.get_mut(capture).and_then(Json::as_array_mut),
    ) {
        for item in required
            .iter()
            .filter_map(Json::as_str)
            .filter(|v| !v.starts_with('-'))
        {
            if !existing
                .iter()
                .any(|v| v.as_str() == Some(item) || v.as_str() == Some(&format!("-{item}")))
            {
                existing.push(Json::String(item.to_owned()));
                added = true;
            }
        }
    }
    if !added {
        return Ok(None);
    }
    serde_json::to_string_pretty(&have)
        .map(|t| Some(t + "\n"))
        .map_err(|e| e.to_string())
}

/// Add every SSOT keybinding whose key (case-insensitive) is absent; the operator's own rows stay.
pub fn merge_keybindings(source: &str, target: Option<&str>) -> Result<Option<String>, String> {
    let src: Json = serde_json::from_str(source).map_err(|e| format!("SSOT keybindings: {e}"))?;
    let src = src
        .as_array()
        .ok_or("the SSOT code-server keybindings are not a JSON array")?;
    let Some(text) = target else {
        return serde_json::to_string_pretty(&Json::Array(src.clone()))
            .map(|t| Some(t + "\n"))
            .map_err(|e| e.to_string());
    };
    let mut have: Json = serde_json::from_str(text)
        .map_err(|e| format!("the IDE keybindings.json does not parse ({e}); left as it is"))?;
    let rows = have
        .as_array_mut()
        .ok_or("the IDE keybindings.json is not a JSON array; left as it is")?;
    let mut seen: std::collections::BTreeSet<String> = rows
        .iter()
        .filter_map(|row| row.get("key").and_then(Json::as_str).map(str::to_lowercase))
        .collect();
    let mut added = false;
    for row in src {
        let Some(key) = row.get("key").and_then(Json::as_str) else {
            continue;
        };
        if seen.insert(key.to_lowercase()) {
            rows.push(row.clone());
            added = true;
        }
    }
    if !added {
        return Ok(None);
    }
    serde_json::to_string_pretty(&have)
        .map(|t| Some(t + "\n"))
        .map_err(|e| e.to_string())
}

/// Install the versioned, source-owned workspace extension in code-server's
/// actual data directory, not the operator's unrelated home or skel.
fn seed_workspace_extension(root: &Path, data: &Path) -> Result<usize, String> {
    let source = root.join("usr/share/mios/extensions/mios-workspace");
    if !source.is_dir() {
        return Ok(0);
    }
    let manifest: Json = serde_json::from_str(
        &fs::read_to_string(source.join("package.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    if manifest["publisher"] != "mios" || manifest["name"] != "mios-workspace" {
        return Err("unexpected MiOS workspace extension identity".into());
    }
    let version = manifest["version"]
        .as_str()
        .filter(|v| {
            !v.is_empty()
                && v.split('.').count() == 3
                && v.split('.')
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        })
        .ok_or("invalid MiOS workspace extension version")?;
    let target = data
        .join("extensions")
        .join(format!("mios.mios-workspace-{version}"));
    if fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("workspace extension target is a symlink".into());
    }
    copy_missing(&source, &target).map_err(|e| e.to_string())
}

/// Copy every file under `src` that `dst` lacks (directories made as needed); links are skipped.
fn copy_missing(src: &Path, dst: &Path) -> io::Result<usize> {
    let meta = match fs::symlink_metadata(src) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() {
        return Ok(0);
    }
    if meta.is_file() {
        if fs::symlink_metadata(dst).is_ok() {
            return Ok(0);
        }
        fs::copy(src, dst)?;
        return Ok(1);
    }
    if !meta.is_dir() {
        return Ok(0);
    }
    fs::create_dir_all(dst)?;
    let mut copied = 0;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        copied += copy_missing(&entry.path(), &dst.join(entry.file_name()))?;
    }
    Ok(copied)
}

/// One-time, copy-only import of the code-server state mios-agents served (its home's
/// .local/share/code-server: User/ settings, keybindings, snippets, globalStorage, and the
/// extensions). The source is never changed; a file the IDE already has is never replaced.
/// Ok(None) = imported before (the mark is present).
pub fn import_agents_data(from: &Path, data: &Path) -> io::Result<Option<usize>> {
    let mark = data.join(IMPORT_MARK);
    if fs::symlink_metadata(&mark).is_ok() {
        return Ok(None);
    }
    let src = from.join(".local/share/code-server");
    let mut copied = 0;
    for part in ["User", "extensions"] {
        copied += copy_missing(&src.join(part), &data.join(part))?;
    }
    fs::create_dir_all(data)?;
    fs::write(&mark, "")?;
    Ok(Some(copied))
}

/// Why code-server's only listener may not go into `dir`, or None. code-server asks for no login, so
/// the directory is the lock: this account's, closed to others, and setgid to the Portal's group.
pub fn web_dir_problem(dir: &Path, me: u32) -> Option<String> {
    let found = match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() && meta.uid() == me && meta.mode() & 0o7777 == 0o2750 => {
            return None
        }
        Ok(meta) => format!(
            "has mode {:o} and owner {}",
            meta.mode() & 0o7777,
            meta.uid()
        ),
        Err(e) => e.to_string(),
    };
    Some(format!(
        "[ide].web_dir {} must be uid {me}'s with mode 2750 ({found}); usr/lib/tmpfiles.d declares it: \
         run systemd-tmpfiles --create",
        dir.display()
    ))
}

/// Run `cmd` for at most `limit`; a run past it is killed and reported as failed.
fn run_bounded(cmd: &mut Command, limit: Duration) -> Result<(), String> {
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(status.to_string()),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer within {} s", limit.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// The operator's checkout of every [workspace].repos entry; the deployed root is mounted
/// read-only beside them at [ide].system_root. A failed clone only warns: the IDE starts,
/// and the folder shows as missing until the next start clones it.
fn sync_checkouts(ide: &Ide, log: &mut dyn FnMut(String)) {
    for repo in &ide.repos {
        let dir = ide.workspaces.join(&repo.name);
        if dir.join(".git").exists() {
            continue;
        }
        if fs::read_dir(&dir).is_ok_and(|mut d| d.next().is_some()) {
            log(format!(
                "{}: present but not a git checkout; left as it is",
                dir.display()
            ));
            continue;
        }
        let existed = dir.exists();
        let mut cmd = Command::new("git");
        cmd.args(["clone", "--quiet", "--", repo.url.as_str()])
            .arg(&dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(std::process::Stdio::null());
        match run_bounded(&mut cmd, ide.clone_timeout) {
            Ok(()) => log(format!("cloned {} into {}", repo.name, dir.display())),
            Err(e) => {
                // A clone killed at the limit leaves a half checkout that would pass for done.
                if !existed {
                    let _ = fs::remove_dir_all(&dir);
                }
                log(format!(
                    "WARN: clone of {} failed ({e}); the IDE starts without it",
                    repo.name
                ))
            }
        }
    }
}

fn first_present(root: &Path, rels: &[String]) -> Option<PathBuf> {
    rels.iter()
        .map(|r| root.join(r.trim_start_matches('/')))
        .find(|p| p.is_file())
}

/// Publish the workspace beside the checkouts, not inside a checkout or at
/// the deployed root. An existing operator file is never replaced. A symlink
/// or non-file is not a workspace and is refused rather than followed.
fn seed_workspace(ide: &Ide) -> Result<bool, String> {
    let target = ide.workspaces.join(&ide.workspace_file);
    let existing = || match fs::symlink_metadata(&target) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => Ok(true),
        Ok(_) => Err(format!(
            "{}: expected a regular workspace file",
            target.display()
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {e}", target.display())),
    };
    if existing()? {
        return Ok(false);
    }
    let want = crate::workspace::render_code_workspace_rows(
        ide.repos
            .iter()
            .map(|repo| (repo.label.as_str(), repo.name.as_str())),
    );
    // Atomic publication without replacing a concurrently created workspace.
    let tmp = ide.workspaces.join(format!(
        ".{}.{}.{}",
        ide.workspace_file,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let result = (|| {
        file.write_all(want.as_bytes()).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        match fs::hard_link(&tmp, &target) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if existing()? {
                    Ok(false)
                } else {
                    Err("workspace disappeared concurrently".into())
                }
            }
            Err(e) => Err(format!("{}: {e}", target.display())),
        }
    })();
    drop(file);
    let _ = fs::remove_file(&tmp);
    result
}

/// The ExecStartPre, run as the operator under its user manager. Err fails the start (the unit
/// retries): the home or the directory of its socket missing or not the caller's.
pub fn prepare(
    ide: &Ide,
    root: &Path,
    clone: bool,
    log: &mut dyn FnMut(String),
) -> Result<(), String> {
    let meta = fs::symlink_metadata(&ide.home).map_err(|e| {
        format!(
            "{}: {e} (usr/lib/tmpfiles.d declares it; run systemd-tmpfiles --create)",
            ide.home.display()
        )
    })?;
    // SAFETY: geteuid has no failure mode.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != me {
        return Err(format!(
            "{} must be a directory owned by uid {me} (tmpfiles.d declares its owner)",
            ide.home.display()
        ));
    }
    let data = ide.data_dir();
    for dir in [
        ide.home.join(".config/code-server"),
        data.join("User"),
        data.join("extensions"),
        ide.system_mount.clone(),
    ] {
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    if let Some(from) = &ide.migrate_from {
        match import_agents_data(from, &data) {
            Ok(Some(n)) => log(format!(
                "imported {n} code-server file(s) from {}",
                from.display()
            )),
            Ok(None) => {}
            // Unreadable here: retried at the next start, never marked done.
            Err(e) => log(format!(
                "WARN: import from {} skipped ({e})",
                from.display()
            )),
        }
    }
    if let Some(src) = first_present(root, &ide.settings) {
        let target = data.join("User/settings.json");
        let source: Json = fs::read_to_string(&src)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
            .map_err(|e| format!("{}: {e}", src.display()))?;
        let have = fs::read_to_string(&target).ok();
        match merge_settings(&source, have.as_deref()) {
            Ok(Some(text)) => {
                fs::write(&target, text).map_err(|e| format!("{}: {e}", target.display()))?;
                log(format!(
                    "merged the SSOT settings ({}) into the IDE",
                    src.display()
                ));
            }
            Ok(None) => {}
            Err(e) => log(format!("WARN: {e}")),
        }
    }
    if let Some(src) = first_present(root, &ide.keybindings) {
        let target = data.join("User/keybindings.json");
        let source = fs::read_to_string(&src).map_err(|e| format!("{}: {e}", src.display()))?;
        let have = fs::read_to_string(&target).ok();
        match merge_keybindings(&source, have.as_deref()) {
            Ok(Some(text)) => {
                fs::write(&target, text).map_err(|e| format!("{}: {e}", target.display()))?;
                log(format!(
                    "merged the SSOT keybindings ({}) into the IDE",
                    src.display()
                ));
            }
            Ok(None) => {}
            Err(e) => log(format!("WARN: {e}")),
        }
    }
    match seed_workspace_extension(root, &data) {
        Ok(n) if n > 0 => log(format!("seeded the MiOS workspace extension ({n} file(s))")),
        Ok(_) => {}
        Err(e) => log(format!("WARN: workspace extension seed skipped ({e})")),
    }
    if let Some(why) = web_dir_problem(&ide.web_dir, me) {
        return Err(why);
    }
    if clone {
        sync_checkouts(ide, log);
    }
    if seed_workspace(ide)? {
        log(format!(
            "seeded multi-root workspace {}",
            ide.workspaces.join(&ide.workspace_file).display()
        ));
    }
    Ok(())
}

/// What this host serves for the IDE, OpenAI object shape.
pub fn status(ide: &Ide, root: &Path, doc: &Value, caller: &str) -> Json {
    use mios_service_core::remote_avail::{report, HostFacts, Live};
    let host = HostFacts::probe(&root.join("sys"), &root.join("proc"));
    let live = Live::probe(doc, root, &root.join("proc"));
    // The [remote.apps] row the selector and the Portal read for this host.
    let row = report(doc, Some(root), &host, &live, None)
        .ok()
        .and_then(|r| r.app(APP).cloned())
        .and_then(|a| serde_json::to_value(a).ok())
        .unwrap_or(Json::Null);
    let denied = denied(ide, root, caller);
    json!({
        "object": "mios.ide.status",
        "enabled": ide.enabled,
        "allowed": denied.is_none(),
        "reason": denied,
        "unit": ide.unit,
        "image": ide.image,
        "login": "mios",
        "availability": row,
    })
}

pub fn run(action: &Action) -> i32 {
    let load = |root: &str| Ide::load(Path::new(root));
    match action {
        Action::Allowed { root } => match load(root) {
            Ok(ide) => {
                let caller = caller_name().unwrap_or_default();
                match denied(&ide, Path::new(root), &caller) {
                    None => 0,
                    Some(why) => {
                        eprintln!("[miosd] ide: not served here: {why}");
                        1
                    }
                }
            }
            Err(e) => {
                eprintln!("[miosd] ide: {e}");
                1
            }
        },
        Action::Prepare { root, no_clone } => {
            let mut log = |m: String| eprintln!("[miosd] ide: {m}");
            match load(root).and_then(|ide| prepare(&ide, Path::new(root), !no_clone, &mut log)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("[miosd] ide: {e}");
                    1
                }
            }
        }
        Action::Status { root } => {
            let path = Path::new(root);
            let doc = match mios_resolver::resolve_merged(Some(path), false) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("[miosd] ide: {e}");
                    return 1;
                }
            };
            match Ide::from_doc(&doc) {
                Ok(ide) => {
                    let caller = caller_name().unwrap_or_default();
                    println!("{}", status(&ide, path, &doc, &caller));
                    0
                }
                Err(e) => {
                    eprintln!("[miosd] ide: {e}");
                    1
                }
            }
        }
        Action::Credentials { .. } => {
            println!(
                "The IDE has no login of its own: sign in with your MiOS account, as on the Portal (administrators only)."
            );
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSOT: &str = r#"
[paths]
var_dir = "/var/lib/mios"
var_ide_dir = "${MIOS_PATHS_VAR_DIR}/ide"
var_agents_dir = "${MIOS_PATHS_VAR_DIR}/agents"
[identity]
username = "op"
[workspace]
root = "/workspaces"
primary = "MiOS"
code_workspace = "mios.code-workspace"
repos = [
  { name = "MiOS", url = "https://example.invalid/MiOS.git" },
  { name = "mios-bootstrap", url = "https://example.invalid/mios-bootstrap.git" },
]
[blade.requires]
mios-ide = ["service-plane"]
[ide]
enabled = true
unit = "mios-ide.service"
image = "localhost/mios-ide:latest"
workspaces_dir = "${MIOS_PATHS_VAR_IDE_DIR}/workspaces"
system_root = "${MIOS_WORKSPACE_ROOT}/system"
migrate_from = "${MIOS_PATHS_VAR_AGENTS_DIR}"
web_dir = "/run/mios-ide-web"
settings = [".dotfiles/code-server/settings.json", "etc/skel/.local/share/code-server/User/settings.json"]
keybindings = ["etc/skel/.local/share/code-server/User/keybindings.json"]
clone_timeout_s = 5
"#;

    fn doc() -> Value {
        toml::from_str(SSOT).unwrap()
    }

    fn rooted(home: &Path) -> Ide {
        let mut ide = Ide::from_doc(&doc()).unwrap();
        ide.home = home.join("ide");
        ide.workspaces = ide.home.join("workspaces");
        ide.system_mount = ide.workspaces.join("system");
        ide.migrate_from = Some(home.join("agents"));
        ide
    }

    #[test]
    fn the_ssot_resolves_with_every_reference_expanded() {
        let ide = Ide::from_doc(&doc()).unwrap();
        assert_eq!(ide.home, PathBuf::from("/var/lib/mios/ide"));
        assert_eq!(
            ide.workspaces,
            PathBuf::from("/var/lib/mios/ide/workspaces")
        );
        assert_eq!(
            ide.migrate_from,
            Some(PathBuf::from("/var/lib/mios/agents"))
        );
        assert_eq!(ide.capabilities, ["service-plane"]);
        assert_eq!(ide.operator, "op");
        assert_eq!(ide.repos.len(), 2);
        assert_eq!(ide.clone_timeout, Duration::from_secs(5));
        let mut bad = doc();
        bad["workspace"]["repos"][1]["name"] = Value::String("../escape".into());
        assert!(Ide::from_doc(&bad).unwrap_err().contains("plain name"));
        let mut bad = doc();
        bad["ide"]["workspaces_dir"] = Value::String("relative".into());
        assert!(Ide::from_doc(&bad).unwrap_err().contains("not absolute"));
        assert_eq!(ide.system_mount, ide.workspaces.join("system"));
        for taken in ["/elsewhere/system", "/workspaces/MiOS", "/workspaces"] {
            let mut bad = doc();
            bad["ide"]["system_root"] = Value::String(taken.into());
            let err = Ide::from_doc(&bad).unwrap_err();
            assert!(err.contains("[ide].system_root"), "{taken}: {err}");
        }
    }

    #[test]
    fn the_vendor_ssot_declares_the_ide() {
        let vendor: Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let ide = Ide::from_doc(&vendor).unwrap();
        assert!(ide.enabled);
        assert_eq!(ide.unit, "mios-ide.service");
        assert!(
            !ide.capabilities.is_empty(),
            "[blade.requires].mios-ide gates it"
        );
        let primary = vendor["workspace"]["primary"].as_str().unwrap();
        assert!(ide.repos.iter().any(|r| r.name == primary));
        let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        assert!(
            first_present(&tree, &ide.settings).is_some(),
            "no SSOT code-server settings source ships"
        );
    }

    #[test]
    fn only_the_operator_on_a_granting_role_serves_it() {
        let d = tempfile::tempdir().unwrap();
        let ide = rooted(d.path());
        let why = denied(&ide, d.path(), "op").unwrap();
        assert!(why.contains("does not grant service-plane"), "{why}");
        fs::create_dir_all(d.path().join(MARKERS)).unwrap();
        fs::write(d.path().join(MARKERS).join("service-plane"), "").unwrap();
        assert_eq!(denied(&ide, d.path(), "op"), None);
        assert!(denied(&ide, d.path(), "mios-ai")
            .unwrap()
            .contains("operator"));
        let mut off = ide.clone();
        off.enabled = false;
        assert_eq!(
            denied(&off, d.path(), "op").as_deref(),
            Some("[ide].enabled = false")
        );
    }

    #[test]
    fn settings_merge_adds_only_missing_keys() {
        let src = json!({"a": 1, "b": {"x": 2}});
        let fresh = merge_settings(&src, None).unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Json>(&fresh).unwrap(), src);
        let merged = merge_settings(&src, Some(r#"{"a": 9}"#)).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<Json>(&merged).unwrap(),
            json!({"a": 9, "b": {"x": 2}})
        );
        assert_eq!(
            merge_settings(&src, Some(r#"{"a": 9, "b": 0}"#)).unwrap(),
            None
        );
        assert!(merge_settings(&src, Some("// jsonc\n{}")).is_err());
        assert!(merge_settings(&src, Some("[1]")).is_err());
        let keys = r#"[{"key":"ctrl+alt+h","command":"mios.home"}]"#;
        let merged = merge_keybindings(keys, Some(r#"[{"key":"ctrl+b t","command":"x"}]"#))
            .unwrap()
            .unwrap();
        assert!(merged.contains("ctrl+alt+h"));
        assert!(merged.contains("ctrl+b t"));
        assert!(merge_keybindings(keys, Some(&merged)).unwrap().is_none());
        assert!(merge_keybindings(keys, Some("{}")).is_err());
    }

    #[test]
    fn the_agents_import_is_copy_only_and_runs_once() {
        let d = tempfile::tempdir().unwrap();
        let from = d.path().join("agents");
        let user = from.join(".local/share/code-server/User");
        fs::create_dir_all(user.join("snippets")).unwrap();
        fs::write(user.join("settings.json"), "{\"old\": 1}").unwrap();
        fs::write(user.join("snippets/rust.json"), "{}").unwrap();
        let ext = from.join(".local/share/code-server/extensions/x.y-1.0.0");
        fs::create_dir_all(&ext).unwrap();
        fs::write(ext.join("package.json"), "{}").unwrap();
        std::os::unix::fs::symlink("/etc/shadow", user.join("leak")).unwrap();
        let data = d.path().join("ide/.local/share/code-server");
        fs::create_dir_all(data.join("User")).unwrap();
        fs::write(data.join("User/settings.json"), "{\"mine\": 1}").unwrap();
        assert_eq!(import_agents_data(&from, &data).unwrap(), Some(2));
        assert_eq!(
            fs::read_to_string(data.join("User/settings.json")).unwrap(),
            "{\"mine\": 1}"
        );
        assert!(data.join("User/snippets/rust.json").is_file());
        assert!(data.join("extensions/x.y-1.0.0/package.json").is_file());
        assert!(
            fs::symlink_metadata(data.join("User/leak")).is_err(),
            "a link is never copied"
        );
        assert!(
            user.join("settings.json").is_file(),
            "the source is never moved"
        );
        fs::remove_file(data.join("User/snippets/rust.json")).unwrap();
        assert_eq!(
            import_agents_data(&from, &data).unwrap(),
            None,
            "imports once"
        );
        assert!(!data.join("User/snippets/rust.json").exists());
    }

    #[test]
    fn keybinding_merge_keeps_operator_remaps_and_adds_missing_shortcuts() {
        let source = r#"[{"key":"ctrl+alt+t","command":"mios.terminal"},{"key":"ctrl+alt+p","command":"workbench.action.showCommands"}]"#;
        let old = r#"[{"key":"CTRL+ALT+T","command":"mine"}]"#;
        let merged = merge_keybindings(source, Some(old)).unwrap().unwrap();
        let rows: Json = serde_json::from_str(&merged).unwrap();
        assert_eq!(rows[0]["command"], "mine");
        assert_eq!(rows[1]["command"], "workbench.action.showCommands");
        assert!(merge_keybindings(source, Some(&merged)).unwrap().is_none());
        assert!(merge_keybindings(source, Some("not JSON")).is_err());
        let caps =
            json!({"terminal.integrated.commandsToSkipShell":["mios.terminal","runCommands"]});
        let old = r#"{"terminal.integrated.commandsToSkipShell":["-mios.terminal","mine"]}"#;
        let merged: Json =
            serde_json::from_str(&merge_settings(&caps, Some(old)).unwrap().unwrap()).unwrap();
        assert_eq!(
            merged["terminal.integrated.commandsToSkipShell"],
            json!(["-mios.terminal", "mine", "runCommands"])
        );
    }

    #[test]
    fn prepare_needs_the_closed_socket_directory_and_seeds_the_ssot_settings() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("root");
        fs::create_dir_all(root.join(".dotfiles/code-server")).unwrap();
        fs::write(
            root.join(".dotfiles/code-server/settings.json"),
            "{\"editor.fontSize\": 15}",
        )
        .unwrap();
        fs::create_dir_all(root.join("etc/skel/.local/share/code-server/User")).unwrap();
        fs::write(
            root.join("etc/skel/.local/share/code-server/User/keybindings.json"),
            r#"[{"key":"ctrl+b t","command":"workbench.action.terminal.toggleTerminal"}]"#,
        )
        .unwrap();
        let extension = root.join("usr/share/mios/extensions/mios-workspace");
        fs::create_dir_all(&extension).unwrap();
        fs::write(
            extension.join("package.json"),
            r#"{"publisher":"mios","name":"mios-workspace","version":"1.0.1"}"#,
        )
        .unwrap();
        fs::write(
            extension.join("extension.js"),
            "exports.activate = () => {}",
        )
        .unwrap();
        let mut ide = rooted(d.path());
        ide.web_dir = d.path().join("web");
        ide.repos.clear();
        let mut logs = Vec::new();
        let err = prepare(&ide, &root, false, &mut |m| logs.push(m)).unwrap_err();
        assert!(err.contains("tmpfiles"), "{err}");
        fs::create_dir_all(&ide.home).unwrap();
        let err = prepare(&ide, &root, false, &mut |m| logs.push(m)).unwrap_err();
        assert!(err.contains("web_dir"), "{err}");
        let user = ide.data_dir().join("User");
        assert_eq!(
            serde_json::from_str::<Json>(&fs::read_to_string(user.join("settings.json")).unwrap())
                .unwrap(),
            json!({"editor.fontSize": 15})
        );
        assert!(fs::read_to_string(user.join("keybindings.json"))
            .unwrap()
            .contains("ctrl+b t"));
        let installed = ide.data_dir().join("extensions/mios.mios-workspace-1.0.1");
        assert!(installed.join("extension.js").is_file());
        fs::write(installed.join("extension.js"), "existing user copy").unwrap();
        assert_eq!(seed_workspace_extension(&root, &ide.data_dir()).unwrap(), 0);
        assert_eq!(
            fs::read_to_string(installed.join("extension.js")).unwrap(),
            "existing user copy"
        );
        assert!(ide.system_mount.is_dir(), "the deployed root's mountpoint");
        fs::create_dir_all(&ide.web_dir).unwrap();
        let mode = |m| fs::set_permissions(&ide.web_dir, fs::Permissions::from_mode(m)).unwrap();
        for open in [0o2755, 0o750, 0o2770] {
            mode(open);
            assert!(
                prepare(&ide, &root, false, &mut |m| logs.push(m)).is_err(),
                "mode {open:o} is refused"
            );
        }
        mode(0o2750);
        prepare(&ide, &root, false, &mut |m| logs.push(m)).unwrap();
    }

    #[test]
    fn workspace_seed_uses_repo_folders_beside_checkouts_and_preserves_operator_file() {
        let d = tempfile::tempdir().unwrap();
        let ide = rooted(d.path());
        fs::create_dir_all(&ide.workspaces).unwrap();
        let target = ide.workspaces.join(&ide.workspace_file);
        assert!(seed_workspace(&ide).unwrap());
        let document: Json = serde_json::from_str(&fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(
            document["folders"],
            json!([
                {"path":"MiOS","name":"MiOS"},
                {"path":"mios-bootstrap","name":"mios-bootstrap"}
            ])
        );
        fs::write(&target, "operator workspace").unwrap();
        assert!(!seed_workspace(&ide).unwrap());
        assert_eq!(fs::read_to_string(&target).unwrap(), "operator workspace");
        fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &target).unwrap();
        assert!(seed_workspace(&ide).is_err());
    }

    #[test]
    fn a_failed_clone_only_warns() {
        let d = tempfile::tempdir().unwrap();
        let mut ide = rooted(d.path());
        ide.repos = vec![Repo {
            name: "nowhere".into(),
            label: "Nowhere".into(),
            url: format!("https://127.0.0.1:1/{}.git", "nowhere"),
        }];
        fs::create_dir_all(&ide.workspaces).unwrap();
        let mut logs = Vec::new();
        sync_checkouts(&ide, &mut |m| logs.push(m));
        assert!(
            logs.iter()
                .any(|l| l.contains("WARN: clone of nowhere failed")),
            "{logs:?}"
        );
        assert!(!ide.workspaces.join("nowhere/.git").exists());
    }
}
