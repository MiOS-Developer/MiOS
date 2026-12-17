// AI-hint: Durable tier-file writes for mios.toml layers -- a uniquely named temp file in the target directory, fsync, rename, directory fsync, mode preserved from the file it replaces (0644 for a new host tier, 0600 otherwise); the content each write replaces is kept as one of the newest [resolver].config_history_keep versions under [resolver].config_history_dir, and rollback restores one.
// AI-related: tools/native/mios-resolver/src/main.rs (rollback), tools/native/mios-controls/src/apply.rs, usr/share/mios/mios.toml ([resolver])
// AI-functions: write_tier, rollback, versions, lock_tier, History::from_merged
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Used when no tier declares [resolver].config_history_dir (a tier that does not parse is exactly when a
/// rollback is wanted, so these never depend on a successful resolve).
pub const DEFAULT_HISTORY_DIR: &str = "/var/lib/mios/config-history";
pub const DEFAULT_KEEP: usize = 10;

/// Where the replaced versions of tier files live and how many are kept per file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    /// The system store. Root-owned on a deployed host.
    pub dir: PathBuf,
    /// Used when `dir` cannot be written: an unprivileged account saving its own user tier.
    pub fallback: Option<PathBuf>,
    /// Versions kept per tier file; 0 keeps none.
    pub keep: usize,
}

/// One kept version of a tier file. Ids sort oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub id: String,
    pub path: PathBuf,
}

impl History {
    pub fn at(dir: impl Into<PathBuf>, keep: usize) -> Self {
        Self {
            dir: dir.into(),
            fallback: None,
            keep,
        }
    }

    /// [resolver].config_history_dir / config_history_keep from the merged SSOT, under `root` when one is
    /// given, with the caller's XDG state directory as the store an unprivileged writer falls back to.
    pub fn from_merged(merged: Option<&toml::Value>, root: Option<&Path>) -> Self {
        let resolver = merged.and_then(|m| m.get("resolver"));
        let configured = resolver
            .and_then(|r| r.get("config_history_dir"))
            .and_then(toml::Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_HISTORY_DIR);
        let keep = resolver
            .and_then(|r| r.get("config_history_keep"))
            .and_then(toml::Value::as_integer)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(DEFAULT_KEEP);
        let dir = match root.filter(|r| !r.as_os_str().is_empty()) {
            Some(r) => r.join(configured.trim_start_matches('/')),
            None => PathBuf::from(configured),
        };
        Self {
            dir,
            fallback: user_state_dir(),
            keep,
        }
    }

    fn candidates(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.dir).chain(self.fallback.iter())
    }

    /// Every base a version of `target` may live under, in search order: the system store, this login's own
    /// fallback, then the fallback of the account whose user tier `target` is (derived from the path, so a
    /// root rollback of /home/u/.config/mios/mios.toml sees what u saved unprivileged).
    fn read_bases(&self, target: &Path) -> Vec<PathBuf> {
        let mut bases: Vec<PathBuf> = self.candidates().cloned().collect();
        if let Some(owner_state) = owner_state_dir(target) {
            if !bases.contains(&owner_state) {
                bases.push(owner_state);
            }
        }
        bases
    }

    /// The per-file store to write into: the first candidate that can be created and written.
    fn store_for(&self, target: &Path) -> io::Result<PathBuf> {
        let key = key_of(target);
        let mut last = None;
        for base in self.candidates() {
            let store = base.join(&key);
            match create_private_dir(&store).and_then(|()| tempfile::NamedTempFile::new_in(&store))
            {
                Ok(_) => return Ok(store),
                Err(e) => last = Some(ctx(&store, e)),
            }
        }
        Err(last.unwrap_or_else(|| io::Error::other("no config history directory")))
    }
}

/// The per-user history store of the account owning a user tier at `<home>/.config/mios/<file>`.
fn owner_state_dir(target: &Path) -> Option<PathBuf> {
    let mios = target.parent()?;
    let config = mios.parent()?;
    if mios.file_name()? != "mios" || config.file_name()? != ".config" {
        return None;
    }
    Some(config.parent()?.join(".local/state/mios/config-history"))
}

fn user_state_dir() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/state"))
        })?;
    Some(state.join("mios/config-history"))
}

fn ctx(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// One directory name per tier file: its absolute path with the separators escaped.
fn key_of(target: &Path) -> String {
    let text = target.to_string_lossy();
    let mut key = String::with_capacity(text.len());
    for c in text.trim_start_matches('/').chars() {
        match c {
            '%' => key.push_str("%25"),
            '/' => key.push_str("%2F"),
            '\\' => key.push_str("%5C"),
            ':' => key.push_str("%3A"),
            c => key.push(c),
        }
    }
    key
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// The mode (and, when known, owner) a written file ends up with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Perm {
    mode: u32,
    owner: Option<(u32, u32)>,
}

impl Perm {
    const PRIVATE: Perm = Perm {
        mode: 0o600,
        owner: None,
    };
}

/// Default mode of a tier file that does not exist yet. The host tier /etc/mios/mios.toml is read by
/// unprivileged services and users (launchers, the shell-settings path unit, the doctor) and is installed
/// 0644, so it stays world-readable; every other tier (the user tier, anything unrecognised) may carry
/// secrets and is 0600.
fn default_mode(target: &Path) -> u32 {
    let host = target.file_name().is_some_and(|n| n == "mios.toml")
        && target
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "mios")
        && target
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|n| n == "etc");
    if host {
        0o644
    } else {
        0o600
    }
}

/// An existing tier keeps its mode and owner; a new one gets the per-tier default.
fn perm_for(target: &Path) -> Perm {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = fs::metadata(target) {
            return Perm {
                mode: meta.mode() & 0o7777,
                owner: Some((meta.uid(), meta.gid())),
            };
        }
    }
    Perm {
        mode: default_mode(target),
        owner: None,
    }
}

fn set_perm(file: &File, perm: Perm) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some((uid, gid)) = perm.owner {
            // Only root can hand a file to another owner; an owner rewriting its own file already matches.
            if let Err(e) = std::os::unix::fs::fchown(file, Some(uid), Some(gid)) {
                if e.kind() != io::ErrorKind::PermissionDenied {
                    return Err(e);
                }
            }
        }
        file.set_permissions(fs::Permissions::from_mode(perm.mode))?;
    }
    let _ = (file, perm);
    Ok(())
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir).and_then(|d| d.sync_all())?;
    let _ = dir;
    Ok(())
}

fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// A tier reached through a symlink is replaced where it lives; the link itself stays.
fn target_of(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Points a crash can be injected at; a real write passes none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    MidWrite,
    BeforePersist,
}

/// Replace `path` with `bytes` so that a reader, or a crash at any point, sees either the previous file or
/// the new one in full: a uniquely named temp file beside it, fsync, rename over it, fsync the directory.
/// The result is mode 0600 whatever the umask or the previous mode (use `write_tier` for a tier file).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with(path, bytes, Perm::PRIVATE, &mut |_| Ok(()))
}

fn write_atomic_with(
    path: &Path,
    bytes: &[u8],
    perm: Perm,
    fault: &mut dyn FnMut(Stage) -> io::Result<()>,
) -> io::Result<()> {
    let dir = parent_of(path);
    let mut tmp = tempfile::Builder::new()
        .prefix(".mios-tier-")
        .suffix(".tmp")
        .tempfile_in(dir)
        .map_err(|e| ctx(dir, e))?;
    let (head, tail) = bytes.split_at(bytes.len() / 2);
    tmp.write_all(head).map_err(|e| ctx(path, e))?;
    fault(Stage::MidWrite)?;
    tmp.write_all(tail).map_err(|e| ctx(path, e))?;
    set_perm(tmp.as_file(), perm).map_err(|e| ctx(path, e))?;
    tmp.as_file().sync_all().map_err(|e| ctx(path, e))?;
    fault(Stage::BeforePersist)?;
    tmp.persist(path).map_err(|e| ctx(path, e.error))?;
    sync_dir(dir).map_err(|e| ctx(dir, e))
}

fn versions_in(store: &Path) -> Vec<Version> {
    let mut found: Vec<Version> = fs::read_dir(store)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let id = path
                .file_name()?
                .to_str()?
                .strip_suffix(".toml")?
                .to_owned();
            (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                .then_some(Version { id, path })
        })
        .collect();
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

/// The kept versions of the tier file at `path`, oldest first.
/// Versions from every store (`History::read_bases` order) are merged and ordered by id, so the newest wins
/// wherever it was kept.
pub fn versions(path: &Path, history: &History) -> Vec<Version> {
    let key = key_of(&target_of(path));
    let mut all: Vec<Version> = history
        .read_bases(&target_of(path))
        .iter()
        .flat_map(|base| versions_in(&base.join(&key)))
        .collect();
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all
}

fn snapshot(store: &Path, previous: &[u8]) -> io::Result<String> {
    let existing = versions_in(store);
    if let Some(newest) = existing.last() {
        if fs::read(&newest.path).is_ok_and(|kept| kept == previous) {
            return Ok(newest.id.clone());
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    // Strictly after every kept version, whatever the clock did.
    let floor = existing
        .last()
        .and_then(|v| v.id.parse::<u128>().ok())
        .map_or(0, |n| n + 1);
    let id = format!("{:020}", now.max(floor));
    write_atomic(&store.join(format!("{id}.toml")), previous)?;
    Ok(id)
}

fn prune(store: &Path, keep: usize) -> io::Result<()> {
    let existing = versions_in(store);
    let excess = existing.len().saturating_sub(keep);
    for version in &existing[..excess] {
        fs::remove_file(&version.path).map_err(|e| ctx(&version.path, e))?;
    }
    if excess > 0 {
        sync_dir(store).map_err(|e| ctx(store, e))?;
    }
    Ok(())
}

/// The file keeps the mode and owner it has; a new one gets the per-tier default (0644 host tier, else 0600).
/// Write a tier file durably (`write_atomic`) and keep the content it replaces as the newest of
/// `history.keep` versions. Returns the id of that version, or None when there was nothing to keep.
/// The previous content is stored before the tier is touched, so a failed write loses neither.
pub fn write_tier(path: &Path, bytes: &[u8], history: &History) -> io::Result<Option<String>> {
    write_tier_with(path, bytes, history, &mut |_| Ok(()))
}

fn write_tier_with(
    path: &Path,
    bytes: &[u8],
    history: &History,
    fault: &mut dyn FnMut(Stage) -> io::Result<()>,
) -> io::Result<Option<String>> {
    let target = target_of(path);
    let previous = match fs::read(&target) {
        Ok(found) => Some(found),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(ctx(&target, e)),
    };
    let kept = match previous {
        Some(previous) if history.keep > 0 && previous != bytes => {
            let store = history.store_for(&target)?;
            Some((snapshot(&store, &previous)?, store))
        }
        _ => None,
    };
    write_atomic_with(&target, bytes, perm_for(&target), fault)?;
    match kept {
        Some((id, store)) => {
            prune(&store, history.keep)?;
            Ok(Some(id))
        }
        None => Ok(None),
    }
}

/// Restore a kept version of the tier file at `path`: the one named, else the newest. The content it
/// replaces becomes a version itself, so a rollback can be rolled back. Returns the restored id.
pub fn rollback(path: &Path, history: &History, version: Option<&str>) -> io::Result<String> {
    let kept = versions(path, history);
    let chosen = match version {
        Some(id) => kept.iter().find(|v| v.id == id).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} has no kept version {id}", path.display()),
            )
        })?,
        None => kept.last().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} has no kept versions", path.display()),
            )
        })?,
    };
    let bytes = fs::read(&chosen.path).map_err(|e| ctx(&chosen.path, e))?;
    write_tier(path, &bytes, history)?;
    Ok(chosen.id.clone())
}

/// The exclusive lock every writer of the tier file at `path` holds across its read-check-write; released
/// when the returned file is dropped.
pub fn lock_tier(path: &Path) -> io::Result<File> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mios.toml");
    let lock_path = parent_of(path).join(format!(".{name}.lock"));
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(&lock_path).map_err(|e| ctx(&lock_path, e))?;
    lock.lock().map_err(|e| ctx(&lock_path, e))?;
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect()
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, History) {
        let dir = tempfile::tempdir().unwrap();
        let tier = dir.path().join("etc/mios/mios.toml");
        fs::create_dir_all(tier.parent().unwrap()).unwrap();
        let history = History::at(dir.path().join("var/lib/mios/config-history"), 3);
        (dir, tier, history)
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_keeps_the_mode_of_an_existing_tier() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, tier, history) = fixture();
        for keep_mode in [0o644, 0o640, 0o600] {
            fs::write(&tier, format!("a = {keep_mode}\n")).unwrap();
            fs::set_permissions(&tier, fs::Permissions::from_mode(keep_mode)).unwrap();
            let id = write_tier(&tier, b"a = 2\n", &history).unwrap().unwrap();
            assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 2\n");
            assert_eq!(mode(&tier), keep_mode, "the write must not change the mode");
            let kept = versions(&tier, &history);
            assert_eq!(kept.last().unwrap().id, id);
            assert_eq!(mode(&kept[0].path), 0o600, "a kept version is private");
        }
        let kept = versions(&tier, &history);
        assert_eq!(mode(kept[0].path.parent().unwrap()), 0o700);
        assert!(leftovers(tier.parent().unwrap()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_new_tier_mode_depends_on_the_tier() {
        let dir = tempfile::tempdir().unwrap();
        let history = History::at(dir.path().join("h"), 2);
        let host = dir.path().join("etc/mios/mios.toml");
        let user = dir.path().join("home/u/.config/mios/mios.toml");
        let other = dir.path().join("etc/mios/secrets.toml");
        for p in [&host, &user, &other] {
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            write_tier(p, b"a = 1\n", &history).unwrap();
        }
        assert_eq!(
            mode(&host),
            0o644,
            "the host tier is read by unprivileged consumers"
        );
        assert_eq!(mode(&user), 0o600);
        assert_eq!(
            mode(&other),
            0o600,
            "an unrecognised tier is treated as secret-bearing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_keeps_the_owner_of_an_existing_tier() {
        use std::os::unix::fs::MetadataExt;
        let (_dir, tier, history) = fixture();
        fs::write(&tier, "a = 1\n").unwrap();
        let before = fs::metadata(&tier).unwrap();
        write_tier(&tier, b"a = 2\n", &history).unwrap();
        let after = fs::metadata(&tier).unwrap();
        assert_eq!((before.uid(), before.gid()), (after.uid(), after.gid()));
    }

    #[test]
    fn atomic_write_rollback_finds_versions_kept_in_a_users_fallback_store() {
        let dir = tempfile::tempdir().unwrap();
        let tier = dir.path().join("home/u/.config/mios/mios.toml");
        fs::create_dir_all(tier.parent().unwrap()).unwrap();
        let blocked = dir.path().join("blocked");
        fs::write(&blocked, "a file").unwrap();
        // The unprivileged account cannot use the system store, so its version lands in its state dir.
        let user = History {
            dir: blocked.join("config-history"),
            fallback: Some(dir.path().join("home/u/.local/state/mios/config-history")),
            keep: 3,
        };
        fs::write(&tier, "a = 1\n").unwrap();
        write_tier(&tier, b"a = [broken\n", &user).unwrap();
        // Root has the system store and a different home, so its own fallback is elsewhere.
        let root = History {
            dir: dir.path().join("var/lib/mios/config-history"),
            fallback: Some(dir.path().join("root/.local/state/mios/config-history")),
            keep: 3,
        };
        assert_eq!(
            versions(&tier, &root).len(),
            1,
            "root sees the user's fallback version"
        );
        rollback(&tier, &root, None).unwrap();
        assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 1\n");
        // Merged across stores, newest first wins: the rollback itself was kept in the system store.
        let all = versions(&tier, &root);
        assert_eq!(all.len(), 2);
        assert!(all[1].path.starts_with(dir.path().join("var/lib/mios")));
        // Negative: a tier outside any .config/mios location has no derived store to search.
        let stray = dir.path().join("elsewhere/mios.toml");
        fs::create_dir_all(stray.parent().unwrap()).unwrap();
        assert!(rollback(&stray, &root, None).is_err());
    }

    #[test]
    fn atomic_write_creates_a_missing_tier_without_a_version() {
        let (_dir, tier, history) = fixture();
        assert_eq!(write_tier(&tier, b"a = 1\n", &history).unwrap(), None);
        assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 1\n");
        assert!(versions(&tier, &history).is_empty());
        // Rewriting the same content is not a new version either.
        assert_eq!(write_tier(&tier, b"a = 1\n", &history).unwrap(), None);
        assert!(versions(&tier, &history).is_empty());
    }

    #[test]
    fn atomic_write_history_keeps_the_newest_n_versions() {
        let (_dir, tier, history) = fixture();
        for n in 0..7 {
            write_tier(&tier, format!("a = {n}\n").as_bytes(), &history).unwrap();
        }
        let kept: Vec<String> = versions(&tier, &history)
            .iter()
            .map(|v| fs::read_to_string(&v.path).unwrap())
            .collect();
        assert_eq!(kept, ["a = 3\n", "a = 4\n", "a = 5\n"]);
        assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 6\n");
        // Two tier files never share a store.
        let other = tier.with_file_name("other.toml");
        fs::write(&other, "b = 1\n").unwrap();
        write_tier(&other, b"b = 2\n", &history).unwrap();
        assert_eq!(versions(&other, &history).len(), 1);
        assert_eq!(versions(&tier, &history).len(), 3);
        // keep = 0 keeps nothing.
        let none = History::at(history.dir.join("none"), 0);
        assert_eq!(write_tier(&tier, b"a = 7\n", &none).unwrap(), None);
        assert!(versions(&tier, &none).is_empty());
    }

    #[test]
    fn atomic_write_rollback_restores_a_kept_version() {
        let (_dir, tier, history) = fixture();
        let history = History {
            keep: 10,
            ..history
        };
        write_tier(&tier, b"a = 1\n", &history).unwrap();
        let first = write_tier(&tier, b"a = 2\n", &history).unwrap().unwrap();
        write_tier(&tier, b"a = 3\n", &history).unwrap();
        // The newest kept version is the content the last write replaced.
        rollback(&tier, &history, None).unwrap();
        assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 2\n");
        // The rollback is itself versioned, so it can be undone.
        rollback(&tier, &history, None).unwrap();
        assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 3\n");
        // A named version.
        assert_eq!(rollback(&tier, &history, Some(&first)).unwrap(), first);
        assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 1\n");
        let missing = rollback(&tier, &history, Some("0")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            fs::read_to_string(&tier).unwrap(),
            "a = 1\n",
            "untouched on error"
        );
        let unknown = rollback(&tier.with_file_name("never.toml"), &history, None).unwrap_err();
        assert!(unknown.to_string().contains("no kept versions"));
    }

    /// Crash injection: the writer dies half way through the new content, and again just before the
    /// rename. An in-place write leaves the first half of the new file where the tier was.
    #[test]
    fn atomic_write_crash_injection_never_leaves_a_partial_file() {
        let (_dir, tier, history) = fixture();
        let old = "old = \"the previous tier, in full\"\n";
        let new = "new = \"content the crashed writer never finished\"\n";
        fs::write(&tier, old).unwrap();
        for stage in [Stage::MidWrite, Stage::BeforePersist] {
            let crashed = write_tier_with(&tier, new.as_bytes(), &history, &mut |at| {
                if at == stage {
                    Err(io::Error::other("injected crash"))
                } else {
                    Ok(())
                }
            });
            assert!(crashed.is_err(), "{stage:?}: the injected crash surfaces");
            let found = fs::read_to_string(&tier).unwrap();
            assert_eq!(
                found, old,
                "{stage:?}: partial or truncated tier file after a crashed write"
            );
            assert!(
                leftovers(tier.parent().unwrap()).is_empty(),
                "{stage:?}: the temp file is removed"
            );
        }
        // The content the crashed write would have replaced was kept first, once.
        let kept = versions(&tier, &history);
        assert_eq!(kept.len(), 1);
        assert_eq!(fs::read_to_string(&kept[0].path).unwrap(), old);
    }

    #[test]
    fn atomic_write_history_falls_back_when_the_system_store_is_refused() {
        let (dir, tier, _) = fixture();
        let blocked = dir.path().join("blocked");
        fs::write(&blocked, "a file, not a directory").unwrap();
        let history = History {
            dir: blocked.join("config-history"),
            fallback: Some(dir.path().join("state/mios/config-history")),
            keep: 2,
        };
        fs::write(&tier, "a = 1\n").unwrap();
        write_tier(&tier, b"a = 2\n", &history).unwrap().unwrap();
        let kept = versions(&tier, &history);
        assert_eq!(kept.len(), 1);
        assert!(kept[0]
            .path
            .starts_with(dir.path().join("state/mios/config-history")));
        // No store at all is an error before the tier is touched.
        let nowhere = History::at(blocked.join("config-history"), 2);
        assert!(write_tier(&tier, b"a = 3\n", &nowhere).is_err());
        assert_eq!(fs::read_to_string(&tier).unwrap(), "a = 2\n");
    }

    #[test]
    fn atomic_write_history_reads_the_resolver_table() {
        let merged: toml::Value =
            "[resolver]\nconfig_history_dir = \"/var/lib/mios/h\"\nconfig_history_keep = 4\n"
                .parse()
                .unwrap();
        let rooted = History::from_merged(Some(&merged), Some(Path::new("/r")));
        assert_eq!(rooted.dir, Path::new("/r/var/lib/mios/h"));
        assert_eq!(rooted.keep, 4);
        let defaults = History::from_merged(None, None);
        assert_eq!(defaults.dir, Path::new(DEFAULT_HISTORY_DIR));
        assert_eq!(defaults.keep, DEFAULT_KEEP);
        assert_eq!(
            key_of(Path::new("/etc/mios/mios.toml")),
            "etc%2Fmios%2Fmios.toml"
        );
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_replaces_a_symlinked_tier_where_it_lives() {
        let (dir, tier, history) = fixture();
        let real = dir.path().join("real.toml");
        fs::write(&real, "a = 1\n").unwrap();
        std::os::unix::fs::symlink(&real, &tier).unwrap();
        write_tier(&tier, b"a = 2\n", &history).unwrap();
        assert!(fs::symlink_metadata(&tier).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&real).unwrap(), "a = 2\n");
        rollback(&tier, &history, None).unwrap();
        assert_eq!(fs::read_to_string(&real).unwrap(), "a = 1\n");
    }
}
