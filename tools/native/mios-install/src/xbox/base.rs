// AI-hint: What the Xbox image modules share: the named key error, checked tree paths, SSOT references, one-off passwords, hashes, atomic writes, vendored bundle members and the merged configuration.
// AI-related: usr/libexec/mios/win/xbox/render_spec.py, usr/lib/mios/mios_toml.py, tools/native/mios-resolver/src/layers.rs
use super::value::{Trace, Value};
use mios_resolver::{db_overlay, layers, ports};
use mios_runtime::support::{self, Outcome};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Display,
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    sync::{Mutex, PoisonError},
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

pub const ROOT: &str = "windows.xbox";
pub const SCHEMA: i64 = 1;
/// Account names Windows reserves for the built-in Administrator (RID 500): never the AutoLogon account.
pub const RID500_NAMES: &[&str] = &["administrator"];
pub const WORKER_CREDENTIAL_SOURCES: &[&str] = &["base-answer-file"];
/// References whose target is a credential: must resolve to a non-blank string.
pub const CREDENTIAL_REFS: &[&str] = &[
    "users.desktop.password_ref",
    "users.builtin_administrator.password_ref",
    "users.admin.password_ref",
];
/// A credential reference with this value gets a random password made for one render: images bake in no known password.
pub const ONE_OFF_REF: &str = "@one_off";
const ONE_OFF_LENGTH: usize = 24;
pub const HIVES: &[&str] = &["DEFAULT_USER", "SOFTWARE", "SYSTEM"];
pub const REG_TYPES: &[&str] = &["REG_DWORD", "REG_SZ"];
pub const DEBLOAT_HIVES: &[(&str, &str)] = &[
    ("software", "SOFTWARE"),
    ("system", "SYSTEM"),
    ("default_user", "DEFAULT_USER"),
];
pub const GPU_MODES: &[&str] = &["detect"];
/// Tracked only as its bundles (*.tar); the image overlay unpacks them.
pub const VENDORED_DIR: &str = "usr/share/mios/vendored";

/// A required SSOT key is missing, empty or malformed. The text names the key, never a value.
#[derive(Clone, Debug, PartialEq)]
pub struct SpecError {
    pub key: String,
    pub why: String,
}

impl SpecError {
    pub fn new(key: impl Into<String>, why: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            why: why.into(),
        }
    }
}

impl Display for SpecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.key, self.why)
    }
}

impl std::error::Error for SpecError {}

#[cfg(not(test))]
const SYSTEM: &str = "/";
#[cfg(test)]
const SYSTEM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

/// The tree the programs work on: MIOS_ROOT (a checkout), else the running system; the module tests' is this checkout.
pub fn tree() -> PathBuf {
    std::env::var_os("MIOS_ROOT")
        .filter(|root| !root.is_empty())
        .map_or_else(|| SYSTEM.into(), PathBuf::from)
}

pub fn full(path: &str) -> String {
    format!("{ROOT}.{path}")
}

/// Check each `(path, Python type name)` of `required` against the [windows.xbox] table.
pub fn typecheck(x: &Value, required: &[(&str, &str)]) -> Result<(), SpecError> {
    for (path, kind) in required {
        let why = match x.at(path) {
            None => "missing".into(),
            Some(value) if value.type_name() != *kind && *kind == "int" => {
                "must be an integer".into()
            }
            Some(value) if value.type_name() != *kind => format!("must be a {kind}"),
            Some(Value::Str(text)) if path.ends_with("_ref") && text.trim().is_empty() => {
                "empty reference".into()
            }
            Some(_) => continue,
        };
        return Err(SpecError::new(full(path), why));
    }
    Ok(())
}

/// Every `*_ref` string below `node` with its dotted path. The scan lists every key, which is not a use: `trace`,
/// when the tree has one, does not record it.
pub fn walk_refs(node: &Value, prefix: &str, trace: Option<&Trace>) -> Vec<(String, String)> {
    fn walk(node: &Value, prefix: &str, found: &mut Vec<(String, String)>) {
        for (key, value) in node.as_dict().into_iter().flat_map(|dict| dict.items()) {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            match value {
                Value::Str(target) if key.ends_with("_ref") => found.push((path, target.clone())),
                _ => walk(value, &path, found),
            }
        }
    }
    let mut found = Vec::new();
    trace.inspect(|trace| trace.pause(true));
    walk(node, prefix, &mut found);
    trace.inspect(|trace| trace.pause(false));
    found
}

/// Resolve one `*_ref`; a missing or blank target names both keys.
pub fn resolve_ref(
    merged: &Value,
    ref_path: &str,
    target: &str,
    credential: bool,
) -> Result<Value, SpecError> {
    let from = full(ref_path);
    if target == ONE_OFF_REF {
        if !credential {
            let why = format!("{ONE_OFF_REF} is only for a password reference");
            return Err(SpecError::new(from, why));
        }
        return one_off_password()
            .map(Value::Str)
            .map_err(|e| SpecError::new(from, format!("no random password: {e}")));
    }
    let blank = |value: &Value| value.as_str().is_some_and(|text| text.trim().is_empty());
    let present = |key: &str| merged.at(key).filter(|value| **value != Value::Null);
    let (mut target, mut value) = (target, present(target));
    if credential
        && ["identity.admin_password", "identity.user_password"].contains(&target)
        && value.is_none_or(blank)
    {
        let fallback = "identity.default_password";
        if let Some(found) = present(fallback).filter(|v| v.as_str().is_some() && !blank(v)) {
            (target, value) = (fallback, Some(found));
        }
    }
    let Some(value) = value else {
        return Err(SpecError::new(
            from,
            format!("references missing key {target}"),
        ));
    };
    let why = if blank(value) {
        if credential {
            "empty credential"
        } else {
            "empty value"
        }
    } else if credential && value.as_str().is_none() {
        "credential must be a string"
    } else if credential && value.text().trim().eq_ignore_ascii_case("mios") {
        "credential equals vendor default 'mios'"
    } else {
        return Ok(value.clone());
    };
    Err(SpecError::new(
        target,
        format!("{why} (referenced by {from})"),
    ))
}

/// A random password Windows' complexity rule accepts: upper, lower, digit and symbol.
pub fn one_off_password() -> io::Result<String> {
    const CLASSES: [&str; 4] = [
        "ABCDEFGHJKLMNPQRSTUVWXYZ",
        "abcdefghijkmnopqrstuvwxyz",
        "23456789",
        "-_.:+=@#%",
    ];
    let alphabet = CLASSES.concat().into_bytes();
    // Bytes at or above this would favour the first characters.
    let fair = 256 - 256 % alphabet.len();
    let mut random = File::open("/dev/urandom")?;
    loop {
        let mut bytes = [0; ONE_OFF_LENGTH * 4];
        random.read_exact(&mut bytes)?;
        let password: String = bytes
            .iter()
            .map(|byte| usize::from(*byte))
            .filter(|byte| *byte < fair)
            .take(ONE_OFF_LENGTH)
            .map(|byte| char::from(alphabet[byte % alphabet.len()]))
            .collect();
        if password.len() == ONE_OFF_LENGTH
            && CLASSES.iter().all(|c| password.contains(|p| c.contains(p)))
        {
            return Ok(password);
        }
    }
}

/// A bounded tree or image path. Only a declared FHS source may start with `/`.
pub fn checked_relative(path: &str, what: &str, fhs: bool) -> Result<String, SpecError> {
    relative(path, what, fhs, false)
}

/// `checked_relative` as a Windows path; `system_drive` also accepts the C: image root in front.
pub fn rel(path: &str, what: &str, system_drive: bool) -> Result<String, SpecError> {
    Ok(relative(path, what, false, system_drive)?.replace('/', "\\"))
}

fn relative(path: &str, what: &str, fhs: bool, system_drive: bool) -> Result<String, SpecError> {
    let refuse = |why: &str| Err(SpecError::new(what, why));
    if path.is_empty() || path.chars().any(|c| c < ' ') {
        return refuse("must be a non-empty relative path without control characters");
    }
    let path = path.replace('\\', "/");
    let mut below = path.as_str();
    if path.starts_with("//") {
        return refuse("UNC/device paths are not tree/image paths");
    }
    if path.as_bytes()[0].is_ascii_alphabetic() && path[1..].starts_with(':') {
        if !system_drive
            || !path
                .get(..3)
                .is_some_and(|drive| drive.eq_ignore_ascii_case("c:/"))
        {
            return refuse("drive paths are not relative paths");
        }
        below = &path[3..];
    } else if let Some(rest) = path.strip_prefix('/') {
        if !fhs {
            return refuse("absolute paths are not relative paths");
        }
        below = rest;
    }
    // Windows drops trailing dots and spaces from a component, so ".. " is "..".
    if below
        .split('/')
        .any(|part| part.trim_end_matches([' ', '.']).is_empty() || part.contains(':'))
    {
        return refuse("path contains traversal, a drive/stream, or an empty component");
    }
    Ok(below.to_owned())
}

/// The path with every link followed, also where the end of it, or a link's target, does not exist.
fn realpath(path: &Path) -> io::Result<PathBuf> {
    let parts = |path: &Path| -> Vec<_> {
        let parts = path.components().rev();
        parts.map(|part| part.as_os_str().to_owned()).collect()
    };
    let mut todo = parts(&std::path::absolute(path)?);
    let (mut out, mut links) = (PathBuf::from("/"), 0);
    while let Some(part) = todo.pop() {
        if part == ".." {
            out.pop();
            continue;
        }
        if part == "." {
            continue;
        }
        out.push(part);
        if links < 40 {
            if let Ok(target) = fs::read_link(&out) {
                links += 1;
                out.pop();
                todo.extend(parts(&target));
            }
        }
    }
    Ok(out)
}

/// Join only beneath `root`, including when an existing ancestor is a symlink.
pub fn checked_path(root: &Path, path: &str, what: &str, fhs: bool) -> Result<PathBuf, SpecError> {
    let below = checked_relative(path, what, fhs)?;
    let within = || -> io::Result<Option<PathBuf>> {
        let base = realpath(root)?;
        let target = base.join(below);
        Ok(realpath(&target)?.starts_with(&base).then_some(target))
    };
    within()
        .ok()
        .flatten()
        .ok_or_else(|| SpecError::new(what, "path resolves outside its tree/payload root"))
}

/// A file of the tree, read from its vendored bundle where the tree holds only that. Refusals are a SpecError.
pub fn checked_tree_file(root: &Path, path: &str, what: &str, fhs: bool) -> Outcome<PathBuf> {
    const WHY: &str = "source is not a file in the tree";
    let target = checked_path(root, path, what, fhs)?;
    if target.is_file() {
        return Ok(target);
    }
    let below = checked_relative(path, what, fhs)?;
    if !below.starts_with(&format!("{VENDORED_DIR}/")) {
        return Err(SpecError::new(what, WHY).into());
    }
    vendored_member(root, &below).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => SpecError::new(what, format!("{WHY} ({e})")).into(),
        _ => e.into(),
    })
}

/// PowerShell single-quoted literal.
pub fn psq(value: impl Display) -> String {
    format!("'{}'", value.to_string().replace('\'', "''"))
}

/// The exact bytes of one shell file of the rendered spec: its text in its encoding, or the tree source.
pub fn shell_file_bytes(entry: &Value, tree_root: &Path) -> Outcome<Vec<u8>> {
    let Some(text) = entry.get("text") else {
        let source = checked_tree_file(tree_root, entry["source"].text(), "shell source", false)?;
        return Ok(fs::read(source)?);
    };
    match entry["encoding"].text() {
        "utf-8" => Ok(text.to_string().into_bytes()),
        "utf-8-sig" => Ok(format!("\u{feff}{text}").into_bytes()),
        other => Err(format!("shell file: unknown encoding {other:?}").into()),
    }
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

/// Replace `path` with `text`, readable by its owner only (it may hold resolved credentials) and on disk on return.
pub fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut made = tempfile::Builder::new()
        .prefix(".xbox-spec.")
        .tempfile_in(dir)?;
    made.as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    made.write_all(text.as_bytes())?;
    made.as_file().sync_all()?;
    made.persist(path)?;
    File::open(dir)?.sync_all()
}

/// Copy the first regular file named `member` out of a bundle; false when the bundle has none.
fn copy_member(bundle: &Path, member: &str, out: &mut dyn Write) -> io::Result<bool> {
    let mut archive = tar::Archive::new(File::open(bundle)?);
    for entry in archive.entries_with_seek()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        if *entry.path_bytes() == *member.as_bytes()
            && (kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse())
        {
            let size = entry.size();
            if io::copy(&mut entry, out)? != size {
                let why = format!("{member} is cut short");
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, why));
            }
            return Ok(true);
        }
    }
    Ok(false)
}

/// $XDG_CACHE_HOME (else ~/.cache)/mios/vendored, or a per-uid temp dir when that is unwritable or inside the tree:
/// unpacked members never land in a checkout below "/".
fn vendored_cache(root: &Path) -> io::Result<PathBuf> {
    let tree = realpath(root)?;
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(home()?.join(".cache")))
        .map(|dir| dir.join("mios/vendored"));
    // SAFETY: getuid takes nothing and cannot fail.
    let own = format!("mios-vendored-{}", unsafe { libc::getuid() });
    for dir in cache.into_iter().chain([std::env::temp_dir().join(own)]) {
        if tree != Path::new("/") && realpath(&dir)?.starts_with(&tree) {
            continue;
        }
        let made = dir.is_dir()
            || dir
                .parent()
                .is_some_and(|up| fs::create_dir_all(up).is_ok())
                // Another process may make it first.
                && (fs::DirBuilder::new().mode(0o700).create(&dir).is_ok() || dir.is_dir());
        if made && tempfile::tempfile_in(&dir).is_ok() {
            return Ok(dir);
        }
    }
    Err(io::Error::other(format!(
        "no writable cache dir outside {} for vendored members",
        root.display()
    )))
}

/// The bundle's sha256, computed once per process while the file stays the same: that reads all of it.
fn bundle_sha(bundle: &Path) -> io::Result<String> {
    type Key = (PathBuf, u64, i64, i64, u64);
    static KNOWN: Mutex<BTreeMap<Key, String>> = Mutex::new(BTreeMap::new());
    let st = fs::metadata(bundle)?;
    let path = fs::canonicalize(bundle)?;
    let key = (path, st.len(), st.mtime(), st.mtime_nsec(), st.ino());
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(sha) = known.get(&key) {
        return Ok(sha.clone());
    }
    let sha = sha256_file(bundle)?;
    known.insert(key, sha.clone());
    Ok(sha)
}

/// The path of vendored file `rel` (tree-relative) under `root`.
///
/// A loose file is returned as is. Otherwise the member is read from the vendored/*.tar bundle that holds it into a
/// cache keyed by that bundle's sha256, so a rebuilt bundle never serves a stale member. NotFound names the member
/// when `rel` leaves the tree, is not under the vendored dir, or no bundle holds it as a file.
pub fn vendored_member(root: &Path, rel: &str) -> io::Result<PathBuf> {
    let missing = |why: String| Err(io::Error::new(io::ErrorKind::NotFound, why));
    let mut below = PathBuf::new();
    for part in Path::new(rel.replace('\\', "/").trim_start_matches('/')).components() {
        match part {
            Component::Normal(name) => below.push(name),
            Component::ParentDir if !below.pop() => {
                return missing(format!("{rel}: leaves the tree"));
            }
            _ => {}
        }
    }
    let loose = root.join(&below);
    if loose.is_file() {
        return Ok(loose);
    }
    let Some(member) = below
        .strip_prefix(VENDORED_DIR)
        .ok()
        .and_then(Path::to_str)
        .filter(|member| !member.is_empty())
    else {
        return missing(format!(
            "{}: not a file in the tree and not a member under {VENDORED_DIR}/",
            below.display()
        ));
    };
    let dir = root.join(VENDORED_DIR);
    let mut bundles: Vec<PathBuf> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !entry.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "tar"))
        .collect();
    bundles.sort();
    for bundle in bundles {
        let mut hash = Sha256::new();
        let named = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", bundle.display()));
        if !copy_member(&bundle, member, &mut hash).map_err(named)? {
            continue;
        }
        let want = format!("{:x}", hash.finalize());
        let dest = vendored_cache(root)?
            .join(&bundle_sha(&bundle)?[..32])
            .join(member);
        // The cache sits in a user-writable directory: a cut or edited copy, even of the same size, must not be served.
        if dest.is_file() && sha256_file(&dest)? == want {
            return Ok(dest);
        }
        let up = dest.parent().unwrap_or(&dir);
        fs::create_dir_all(up)?;
        let mut made = tempfile::Builder::new()
            .prefix(".member.")
            .tempfile_in(up)?;
        copy_member(&bundle, member, &mut made)?;
        if sha256_file(made.path())? != want {
            return Err(io::Error::other(format!(
                "vendored member {member}: extracted copy does not match {}",
                bundle.display()
            )));
        }
        made.as_file()
            .set_permissions(Permissions::from_mode(0o644))?;
        made.persist(&dest)?;
        return Ok(dest);
    }
    missing(format!(
        "vendored member {member} is in no bundle under {}",
        dir.display()
    ))
}

/// The layer files that exist, lowest precedence first: vendor and host, then the person's own. A variable set to an
/// empty string counts as unset, except MIOS_HOST_TOML, where it means no host file.
fn tiers() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let named = |name: &str| set(name).map(PathBuf::from);
    let root = named("MIOS_TOML_ROOT");
    let under = |path: &str| root.as_deref().unwrap_or(Path::new("/")).join(path);
    let vendor = named("MIOS_VENDOR_TOML")
        .or_else(|| named("MIOS_TOML"))
        .unwrap_or_else(|| {
            let vendor = under("usr/share/mios/mios.toml");
            if root.is_some() || vendor.exists() {
                return vendor;
            }
            tree().join("usr/share/mios/mios.toml")
        });
    let host = std::env::var_os("MIOS_HOST_TOML")
        .map_or_else(|| under("etc/mios/mios.toml"), PathBuf::from);
    let user = named("MIOS_USER_TOML").unwrap_or_else(|| {
        let config = named("XDG_CONFIG_HOME").or_else(|| Some(home()?.join(".config")));
        config
            .unwrap_or_else(|| "/.config".into())
            .join("mios/mios.toml")
    });
    let tier = |file: PathBuf, dir: PathBuf| {
        let mut files = layers::fragments(&dir);
        if file.is_file() {
            files.insert(0, file);
        }
        files
    };
    let beside = |file: &Path| file.with_file_name("mios.d");
    let vendor_d = named("MIOS_VENDOR_TOML_D").unwrap_or_else(|| under("usr/lib/mios/mios.d"));
    let host_d = named("MIOS_HOST_TOML_D").unwrap_or_else(|| beside(&host));
    let user_d = named("MIOS_USER_TOML_D").unwrap_or_else(|| beside(&user));
    let mut below = tier(vendor, vendor_d);
    below.extend(tier(host, host_d));
    (below, tier(user, user_d))
}

/// $HOME, else the account's home; an empty $HOME is "/".
fn home() -> Option<PathBuf> {
    match std::env::var_os("HOME") {
        Some(home) if home.is_empty() => Some("/".into()),
        Some(home) => Some(home.into()),
        None => std::env::home_dir(),
    }
}

pub fn layer_paths() -> Vec<PathBuf> {
    let (mut below, own) = tiers();
    below.extend(own);
    below
}

/// Put each setting only root decides ([settings_page].fixed) back as the vendor and host layers have it.
fn keep_fixed(data: &mut toml::Value, trusted: &toml::Value) {
    let fixed = support::at(trusted, "settings_page.fixed").and_then(toml::Value::as_array);
    let fixed = fixed.into_iter().flatten().filter_map(toml::Value::as_str);
    for dotted in ["settings_page"].into_iter().chain(fixed) {
        let want = support::at(trusted, dotted);
        let mut parents: Vec<&str> = dotted.split('.').collect();
        let leaf = parents.pop().unwrap_or_default();
        let mut node = data.as_table_mut();
        for part in parents {
            node = node.and_then(|table| {
                if want.is_some() && !table.get(part).is_some_and(toml::Value::is_table) {
                    table.insert(part.into(), toml::Table::new().into());
                }
                table.get_mut(part)?.as_table_mut()
            });
        }
        match (node, want) {
            (Some(table), Some(want)) => drop(table.insert(leaf.into(), want.clone())),
            (Some(table), None) => drop(table.remove(leaf)),
            _ => {}
        }
    }
}

/// Merge `files`. One this account may not read (a host file of secrets) is left out and named on stderr.
fn merge<P: AsRef<Path>>(files: &[P]) -> Outcome<toml::Value> {
    let (merged, refused) = layers::merge_readable_layer_files(files)?;
    for path in refused {
        eprintln!(
            "mios.toml: skipped {} (not readable by this account)",
            path.display()
        );
    }
    Ok(merged)
}

/// Whether the database's settings count: MIOS_DB_AUTHORITATIVE, else [ai].db_authoritative, else yes.
fn db_authoritative(merged: &toml::Value) -> bool {
    match std::env::var_os("MIOS_DB_AUTHORITATIVE") {
        Some(set) => ["true", "1", "yes"]
            .iter()
            .any(|yes| set.eq_ignore_ascii_case(yes)),
        None => support::at(merged, "ai.db_authoritative")
            .is_none_or(|set| Value::from(set.clone()).truthy()),
    }
}

/// Lay the database's settings over `merged`. The resolver reads them with a Python module of the tree.
fn overlay_database(merged: &mut toml::Value) {
    let before = std::env::var_os("PYTHONPATH");
    let mut path = tree().join("usr/lib/mios").into_os_string();
    if let Some(before) = &before {
        path.push(":");
        path.push(before);
    }
    std::env::set_var("PYTHONPATH", path);
    db_overlay::maybe_apply_db_overlay(merged, true);
    match before {
        Some(before) => std::env::set_var("PYTHONPATH", before),
        None => std::env::remove_var("PYTHONPATH"),
    }
}

/// The merged SSOT with its ports derived: from exactly these layers, lowest precedence first, or from the system's.
pub fn load_merged(paths: Option<&[PathBuf]>) -> Outcome<Value> {
    let mut merged = match paths {
        Some(paths) => {
            let files: Vec<_> = paths.iter().filter(|path| path.is_file()).collect();
            merge(&files)?
        }
        None => {
            let (below, own) = tiers();
            let mut merged = merge(&[&below[..], &own[..]].concat())?;
            let database = db_authoritative(&merged);
            if database {
                overlay_database(&mut merged);
            }
            if !own.is_empty() || database {
                keep_fixed(&mut merged, &layers::merge_readable_layer_files(&below)?.0);
            }
            merged
        }
    };
    ports::derive_ports(&mut merged);
    Ok(merged.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn parse(text: &str) -> Value {
        text.parse::<toml::Value>().unwrap().into()
    }
    fn bundle(path: &Path, members: &[(&str, &str)]) {
        let mut tar = tar::Builder::new(File::create(path).unwrap());
        for (name, text) in members {
            let mut header = tar::Header::new_gnu();
            header.set_size(text.len() as u64);
            tar.append_data(&mut header, name, text.as_bytes()).unwrap();
        }
        tar.finish().unwrap();
    }

    #[test]
    fn paths_that_leave_the_root_are_refused() {
        assert_eq!(
            checked_relative("Windows\\Fonts", "f", false).unwrap(),
            "Windows/Fonts"
        );
        assert_eq!(checked_relative("/usr/a", "f", true).unwrap(), "usr/a");
        let drive = rel("C:\\Program Files\\MiOS", "d", true);
        assert_eq!(drive.unwrap(), "Program Files\\MiOS");
        let why = |path: &str| checked_relative(path, "f", false).unwrap_err().why;
        for path in [
            "a/../b", "a/.. /b", "a//b", "a/./b", "a/b:s", "a/", "..", r"..\..\a",
        ] {
            assert!(why(path).starts_with("path contains traversal"), "{path}");
        }
        for path in ["C:\\a", "C:a", "d:/a", "C:é"] {
            assert!(why(path).starts_with("drive paths"), "{path}");
            assert_eq!(rel(path, "f", true).is_ok(), path == "C:\\a", "{path}");
        }
        for path in [r"\\h\s\a", r"C:\..\a", r"D:\a"] {
            assert!(rel(path, "f", true).is_err(), "{path}");
            assert!(checked_path(Path::new("/"), path, "f", false).is_err());
        }
        assert!(why("//h/s").starts_with("UNC") && why("\\\\?\\C:\\a").starts_with("UNC"));
        assert!(why("/a").starts_with("absolute"));
        assert!(why("").starts_with("must be") && why("a\0b").starts_with("must be"));
    }

    #[test]
    fn a_link_out_of_the_tree_is_refused_even_when_its_target_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        fs::create_dir_all(root.join("files")).unwrap();
        fs::write(root.join("files/a"), "x").unwrap();
        symlink("files", root.join("alias")).unwrap();
        symlink("../gone", root.join("out")).unwrap();
        symlink("loop", root.join("loop")).unwrap();
        let file = root.join("files/a").canonicalize().unwrap();
        for (path, fhs) in [("files/a", false), ("/files/a", true), ("alias/a", false)] {
            let found = checked_tree_file(&root, path, "k", fhs).unwrap();
            assert_eq!(found.canonicalize().unwrap(), file, "{path}");
        }
        assert!(checked_path(&root, "new/a", "k", false).is_ok());
        assert!(checked_path(&root, "loop/a", "k", false).is_ok());
        assert_eq!(
            checked_path(&root, "out/a", "k", false)
                .unwrap_err()
                .to_string(),
            "k: path resolves outside its tree/payload root"
        );
        for path in ["files/b", VENDORED_DIR] {
            let refused = checked_tree_file(&root, path, "k", false).unwrap_err();
            assert_eq!(refused.to_string(), "k: source is not a file in the tree");
        }
        let refused = checked_tree_file(&root, "files/b", "k", false).unwrap_err();
        assert!(refused.downcast_ref::<SpecError>().is_some());
    }

    #[test]
    fn a_vendored_member_is_served_from_a_checked_cache() {
        let dir = tempfile::tempdir().unwrap();
        let (root, cache) = (dir.path().join("tree"), dir.path().join("cache"));
        let vendored = root.join(VENDORED_DIR);
        fs::create_dir_all(&vendored).unwrap();
        std::env::set_var("XDG_CACHE_HOME", &cache);
        let tar = vendored.join("bin.tar");
        bundle(&tar, &[("k/a.txt", "one\n"), ("k/a.txt", "second\n")]);
        let member = format!("/{VENDORED_DIR}/k/a.txt");
        let read = || fs::read_to_string(vendored_member(&root, &member).unwrap()).unwrap();
        let got = vendored_member(&root, &member).unwrap();
        let sha = sha256_file(&tar).unwrap();
        assert_eq!(
            got,
            cache.join("mios/vendored").join(&sha[..32]).join("k/a.txt")
        );
        assert_eq!(fs::metadata(&got).unwrap().mode() & 0o777, 0o644);
        let kept = fs::metadata(cache.join("mios/vendored")).unwrap();
        assert_eq!(kept.mode() & 0o777, 0o700);
        assert_eq!(read(), "one\n");
        fs::write(&got, "bad\n").unwrap();
        assert_eq!(read(), "one\n");
        fs::remove_file(&tar).unwrap();
        bundle(&tar, &[("k/a.txt", "two\n")]);
        assert_eq!(read(), "two\n");
        let error = |rel: &str| {
            let error = checked_tree_file(&root, rel, "k", false).unwrap_err();
            error.to_string().replace(vendored.to_str().unwrap(), "DIR")
        };
        assert_eq!(
            error(&format!("{VENDORED_DIR}/k/b.txt")),
            "k: source is not a file in the tree (vendored member k/b.txt is in no bundle under DIR)"
        );
        for rel in [
            "../x",
            "usr/share/mios/vendored/../../../../../x",
            "etc/hosts",
        ] {
            let error = vendored_member(&root, rel).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound, "{rel}");
        }
        let whole = fs::read(&tar).unwrap();
        fs::write(&tar, &whole[..514]).unwrap();
        let cut = vendored_member(&root, &member).unwrap_err();
        assert_eq!(cut.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn references_name_keys_and_never_values() {
        let merged = parse(
            "[identity]\nadmin_password=''\ndefault_password='Fallback1'\nuser='mios'\npin=5\nblank=' '",
        );
        let get = |target: &str, credential| resolve_ref(&merged, "a.b_ref", target, credential);
        let why = |target: &str, credential| get(target, credential).unwrap_err().to_string();
        assert_eq!(
            get("identity.admin_password", true).unwrap().text(),
            "Fallback1"
        );
        assert_eq!(get("identity.pin", false).unwrap(), Value::Int(5));
        assert_eq!(
            why("identity.admin_password", false),
            "identity.admin_password: empty value (referenced by windows.xbox.a.b_ref)"
        );
        assert_eq!(
            why("identity.gone", true),
            "windows.xbox.a.b_ref: references missing key identity.gone"
        );
        assert_eq!(
            why("identity.user", true),
            "identity.user: credential equals vendor default 'mios' (referenced by windows.xbox.a.b_ref)"
        );
        assert_eq!(
            why("identity.pin", true),
            "identity.pin: credential must be a string (referenced by windows.xbox.a.b_ref)"
        );
        assert_eq!(
            why(ONE_OFF_REF, false),
            "windows.xbox.a.b_ref: @one_off is only for a password reference"
        );
        let password = get(ONE_OFF_REF, true).unwrap();
        assert_eq!(password.text().len(), 24);
        assert_ne!(password, get(ONE_OFF_REF, true).unwrap());
    }

    #[test]
    fn required_keys_and_references_of_a_table() {
        let x = parse("n=true\nt_ref=' '\n[a]\nb_ref='x.y'\nc_ref=1\n[a.d_ref]\ne_ref='z'");
        let why = |path, kind| typecheck(&x, &[(path, kind)]).unwrap_err().to_string();
        assert_eq!(why("n", "int"), "windows.xbox.n: must be an integer");
        assert_eq!(why("a", "list"), "windows.xbox.a: must be a list");
        assert_eq!(why("a.z", "str"), "windows.xbox.a.z: missing");
        assert_eq!(why("t_ref", "str"), "windows.xbox.t_ref: empty reference");
        assert!(typecheck(&x, &[("n", "bool"), ("a.b_ref", "str")]).is_ok());
        let trace = std::sync::Arc::new(Trace::default());
        let refs = walk_refs(&x.traced("", &trace), "", Some(&trace));
        let refs: Vec<_> = refs.iter().map(|r| (&r.0[..], &r.1[..])).collect();
        assert_eq!(
            refs,
            [("t_ref", " "), ("a.b_ref", "x.y"), ("a.d_ref.e_ref", "z")]
        );
        assert!(trace.read().is_empty());
    }

    #[test]
    fn an_atomic_write_is_private_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spec.json");
        fs::write(&path, "old").unwrap();
        write_atomic(&path, "new\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        fs::create_dir(dir.path().join("taken")).unwrap();
        assert!(write_atomic(&dir.path().join("taken"), "x").is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn layers_merge_and_only_root_sets_the_fixed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let (low, high) = (dir.path().join("low"), dir.path().join("high"));
        let shipped = "[settings_page]\nfixed=['a.b','c.d']\n[a]\nb=1\n[ports.categories.x]\nbase=10\nstride=2\nmembers=['p','q']";
        let own = "[a]\nb=2\ne=''\n[c]\nd=3\nf=4\n[ports.categories.x]\nbase=20\n[settings_page]\nfixed=[]";
        fs::write(&low, shipped).unwrap();
        fs::write(&high, own).unwrap();
        let merged = load_merged(Some(&[low.clone(), dir.path().join("gone"), high])).unwrap();
        assert_eq!(merged.at("ports.q"), Some(&Value::Int(22)));
        assert_eq!(merged.at("a.b"), Some(&Value::Int(2)));
        let trusted = shipped.parse().unwrap();
        let mut data = own.parse().unwrap();
        keep_fixed(&mut data, &trusted);
        let data = Value::from(data);
        assert_eq!(data["a"].repr(), "{'b': 1, 'e': ''}");
        assert_eq!(data["c"].repr(), "{'f': 4}");
        assert_eq!(data["settings_page"].repr(), "{'fixed': ['a.b', 'c.d']}");
        for (text, on) in [
            ("db_authoritative=true", true),
            ("db_authoritative=0", false),
            ("", true),
        ] {
            let text = format!("[ai]\n{text}");
            assert_eq!(db_authoritative(&text.parse().unwrap()), on, "{text}");
        }
        fs::write(&low, "a = [").unwrap();
        assert!(load_merged(Some(&[low])).is_err());
    }

    #[test]
    fn shell_text_and_literals() {
        let entry = crate::dict! {"text" => "é", "encoding" => "utf-8-sig"};
        let bytes = shell_file_bytes(&entry, Path::new("/")).unwrap();
        assert_eq!(bytes, b"\xef\xbb\xbf\xc3\xa9");
        assert_eq!(psq("it's"), "'it''s'");
        assert_eq!(psq(Value::Bool(true)), "'True'");
    }
}
