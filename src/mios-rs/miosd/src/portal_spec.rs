// AI-hint: miosd portal-spec: the root writer of the Portal status view's spec.json (mios.status.spec.v1: bootc deployments, work-tree dirt). Git runs as the throwaway account, never root. The ExecStopPost=- of mios-podman-ps.service.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, usr/share/mios/mios.toml, usr/lib/systemd/system/mios-podman-ps.service, src/mios-rs/mios-tests/src/portal/build_and_launch.rs
// AI-functions: run, write_spec, settings, bootc_block, git_dirty, private_index, count_dirty, span_s, merge

use regex::Regex;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SPEC_SCHEMA: &str = "mios.status.spec.v1";
pub const BOOTC_CACHE_TTL_S: u64 = 300;
const BOOT_ID_PATH: &str = "/proc/sys/kernel/random/boot_id";
const OSTREE_DEPLOY_PATH: &str = "/ostree/deploy";
/// The throwaway account git runs as: never root, never the repo owner.
const GIT_USER: &str = "nobody";
const SERVICE: &str = "mios-podman-ps.service";
static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub struct Settings {
    pub snapshot_dir: PathBuf,
    pub repo_root: PathBuf,
    /// Where the throwaway account keeps its own refreshed index; None uses the repository's.
    pub index_dir: Option<PathBuf>,
    pub probe_timeout_s: u64,
}

fn load(path: &Path) -> Option<toml::Table> {
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Deep merge: tables merge key by key, anything else is replaced.
pub fn merge(base: &mut toml::Table, over: toml::Table) {
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) => merge(b, o),
            (_, v) => {
                base.insert(key, v);
            }
        }
    }
}

fn tier(file: PathBuf, dir: PathBuf, into: &mut toml::Table) {
    if let Some(t) = load(&file) {
        merge(into, t);
    }
    let mut frags: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    frags.retain(|p| p.extension().is_some_and(|e| e == "toml"));
    frags.sort_by_key(|p| p.file_name().map(|n| n.to_owned()));
    for frag in frags {
        if let Some(t) = load(&frag) {
            merge(into, t);
        }
    }
}

/// Seconds of a plain systemd time span ("15s", "2min", "1h" or an integer).
pub fn span_s(value: &toml::Value) -> Option<u64> {
    if let Some(n) = value.as_integer() {
        return u64::try_from(n).ok();
    }
    let text = value.as_str()?.trim();
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, unit) = text.split_at(end);
    let n: u64 = digits.parse().ok().filter(|_| digits.len() <= 6)?;
    let mult = match unit.trim() {
        "" | "s" | "sec" => 1,
        "min" => 60,
        "h" => 3600,
        _ => return None,
    };
    Some(n * mult)
}

/// [portal.status] as the writer sees it: vendor then host tiers (the user tier is not read by a root
/// writer); the paths are pinned to vendor+host. None (fail closed) when a value is absent or out of range,
/// or 2 x probe_timeout_s does not fit the unit's TimeoutStopSec.
pub fn settings(root: &Path) -> Option<Settings> {
    let mut doc = toml::Table::new();
    tier(
        root.join("usr/share/mios/mios.toml"),
        root.join("usr/lib/mios/mios.d"),
        &mut doc,
    );
    tier(
        root.join("etc/mios/mios.toml"),
        root.join("etc/mios/mios.d"),
        &mut doc,
    );
    let status = doc.get("portal")?.get("status")?.as_table()?;
    let abs = |key: &str| {
        let p = status.get(key)?.as_str()?;
        Path::new(p).is_absolute().then(|| PathBuf::from(p))
    };
    let timeout = u64::try_from(status.get("probe_timeout_s")?.as_integer()?).ok()?;
    let budget = span_s(
        doc.get("units")?
            .get(SERVICE)?
            .get("Service")?
            .get("TimeoutStopSec")?,
    )?;
    let index_dir = match status.get("index_dir") {
        Some(_) => Some(abs("index_dir")?),
        None => None,
    };
    if !(1..=300).contains(&timeout) || 2 * timeout >= budget {
        return None;
    }
    Some(Settings {
        snapshot_dir: abs("snapshot_dir")?,
        repo_root: abs("repo_root")?,
        index_dir,
        probe_timeout_s: timeout,
    })
}

/// Display text without control and bidi characters, a home folder shown as ~; null when nothing is left.
fn clean(value: Option<&Value>, limit: usize) -> Value {
    static HOME: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"/(?:var/)?home/[^/\s]+").ok());
    let text: String = value
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|c| {
            !c.is_control()
                && !('\u{200b}'..='\u{200f}').contains(c)
                && !('\u{202a}'..='\u{202e}').contains(c)
                && !('\u{2066}'..='\u{2069}').contains(c)
        })
        .collect();
    let text = match &*HOME {
        Some(home) => home.replace_all(&text, "~").into_owned(),
        None => String::new(),
    };
    let text: String = text.trim().chars().take(limit).collect();
    if text.is_empty() {
        Value::Null
    } else {
        json!(text)
    }
}

/// The bootc block from `bootc status --format json` output (None output = bootc present but failed).
pub fn bootc_block(output: Option<&str>) -> Value {
    let mut out = json!({"state": "unavailable", "booted_image": null, "booted_digest": null,
                         "staged_image": null, "rollback_image": null});
    let host: Option<Value> = output.and_then(|t| serde_json::from_str(t).ok());
    let Some(status) = host
        .as_ref()
        .and_then(|h| h.get("status"))
        .filter(|s| s.is_object())
    else {
        return out;
    };
    let slot = |name: &str| {
        let image = status
            .get(name)
            .and_then(|e| e.get("image"))
            .filter(|i| i.is_object());
        (
            clean(
                image
                    .and_then(|i| i.get("image"))
                    .and_then(|i| i.get("image")),
                300,
            ),
            clean(image.and_then(|i| i.get("imageDigest")), 100),
        )
    };
    let (booted, digest) = slot("booted");
    out["state"] = json!(if status.get("booted").is_some_and(Value::is_object) {
        "booted"
    } else {
        "not-bootc"
    });
    out["booted_image"] = booted;
    out["booted_digest"] = digest;
    out["staged_image"] = slot("staged").0;
    out["rollback_image"] = slot("rollback").0;
    out
}

fn which(name: &str) -> Option<PathBuf> {
    ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// Run `cmd` with a wall-clock limit; stdout only, None on failure, nonzero exit or timeout.
fn capture(mut cmd: Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait().ok()? {
            Some(s) => break s,
            None if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let buf = reader.join().ok()?;
    status.success().then_some(buf)
}

/// Count of porcelain -z entries; a " M" entry the throwaway account cannot read is not counted.
pub fn count_dirty(root: &Path, porcelain: &[u8], readable: &dyn Fn(&Path) -> bool) -> u64 {
    let fields: Vec<&[u8]> = porcelain.split(|b| *b == 0).collect();
    let (mut count, mut i) = (0, 0);
    while i < fields.len() {
        let entry = fields[i];
        i += 1;
        if entry.len() < 4 {
            continue;
        }
        if matches!(entry[0], b'R' | b'C') {
            i += 1; // -z puts a rename or copy source after its target
        }
        if &entry[..2] == b" M" {
            let rel = String::from_utf8_lossy(&entry[3..]).into_owned();
            if !readable(&root.join(rel)) {
                continue;
            }
        }
        count += 1;
    }
    count
}

fn account(name: &str) -> Option<(u32, u32)> {
    let find = |file: &&str| {
        let passwd = std::fs::read_to_string(file).ok()?;
        passwd.lines().find_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            if f.len() > 3 && f[0] == name {
                Some((f[2].parse().ok()?, f[3].parse().ok()?))
            } else {
                None
            }
        })
    };
    // An image system keeps the accounts it ships in /usr/lib.
    ["/etc/passwd", "/usr/lib/passwd"].iter().find_map(find)
}

/// `program` with an environment that names no configuration, as the account `drop` without supplementary groups.
fn confined(program: &Path, drop: Option<(u32, u32)>) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .envs([
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/nonexistent"),
            ("LC_ALL", "C"),
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ])
        .current_dir("/");
    if let Some((uid, gid)) = drop {
        // SAFETY: setgroups/setgid/setuid between fork and exec, async-signal-safe libc calls only.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setgroups(0, std::ptr::null()) != 0
                    || libc::setgid(gid) != 0
                    || libc::setuid(uid) != 0
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    cmd
}

fn git(exe: &Path, root: &Path, index: Option<&Path>, drop: Option<(u32, u32)>) -> Command {
    let mut cmd = confined(exe, drop);
    cmd.envs(index.map(|index| ("GIT_INDEX_FILE", index)))
        .args(["-c", "core.fsmonitor=false", "-c"])
        .arg(format!("safe.directory={}", root.display()))
        .arg("-C")
        .arg(root);
    cmd
}

/// Copies the index $1 into $2 when it is another one than at the last copy, so that the refreshed copy lasts until
/// a deployment replaces the source.
const SEED: &str = r#"set -e
stamp=$(stat -Lc '%i %s %.9Y' "$1")
if [ ! -e "$2/index" ] || [ "$(cat "$2/seed" 2>/dev/null)" != "$stamp" ]; then
cp "$1" "$2/index.new"; mv -f "$2/index.new" "$2/index"; printf %s "$stamp" >"$2/seed"
fi"#;

/// The account's own refreshed copy of the repository's index, or None (then the shared one is read). A tree that a
/// deployment left with other times is hashed once and not on every run. Root only makes the 0700 directory and hands
/// it over; everything in it is written, and read, as the account.
fn private_index(
    root: &Path,
    dir: &Path,
    exe: &Path,
    owner: (u32, u32),
    drop: Option<(u32, u32)>,
    timeout: Duration,
) -> Option<PathBuf> {
    use std::os::unix::fs::{fchown, DirBuilderExt, OpenOptionsExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {
            let mut open = std::fs::OpenOptions::new();
            open.read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
            fchown(open.open(dir).ok()?, Some(owner.0), Some(owner.1)).ok()?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let info = std::fs::symlink_metadata(dir).ok()?;
    if !info.is_dir() || (info.uid(), info.gid()) != owner || info.mode() & 0o7777 != 0o700 {
        return None;
    }
    let mut seed = confined(&which("sh")?, drop);
    seed.args(["-c", SEED, "sh"])
        .arg(root.join(".git/index"))
        .arg(dir);
    capture(seed, timeout)?;
    let index = dir.join("index");
    let mut refresh = git(exe, root, Some(&index), drop);
    refresh.args(["update-index", "-q", "--refresh"]);
    // It also fails when some file differs, after it has written the index.
    let _ = capture(refresh, timeout);
    Some(index)
}

/// Modified tracked files. As root git runs as the throwaway account with no supplementary groups (never
/// root, never the repo owner); an unprivileged caller runs it only over its own repo. No system, global or
/// home config is read, fsmonitor is off, only `root` is a safe.directory. None when it cannot be known.
pub fn git_dirty(root: &Path, index_dir: Option<&Path>, timeout: Duration) -> Option<u64> {
    let exe = which("git")?;
    let meta = std::fs::symlink_metadata(root.join(".git")).ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    let drop = if euid == 0 {
        let (uid, gid) = account(GIT_USER).filter(|(u, g)| *u != 0 && *g != 0)?;
        Some((uid, gid))
    } else if meta.uid() == euid {
        None
    } else {
        return None;
    };
    // SAFETY: getegid has no preconditions.
    let owner = drop.unwrap_or_else(|| (euid, unsafe { libc::getegid() }));
    let private = index_dir.and_then(|dir| private_index(root, dir, &exe, owner, drop, timeout));
    let mut cmd = git(&exe, root, private.as_deref(), drop);
    cmd.args(["status", "--porcelain", "-z", "-uno"]);
    let out = capture(cmd, timeout)?;
    let readable = |path: &Path| -> bool {
        let Ok(m) = std::fs::symlink_metadata(path) else {
            return true;
        };
        if m.file_type().is_symlink() {
            return true;
        }
        match drop {
            None => std::fs::File::open(path).is_ok() || m.is_dir(),
            Some((uid, gid)) => {
                let bit = if m.uid() == uid {
                    0o400
                } else if m.gid() == gid {
                    0o040
                } else {
                    0o004
                };
                m.mode() & bit != 0
            }
        }
    };
    Some(count_dirty(root, &out, &readable))
}

fn bootc(exe: Option<&Path>, timeout: Duration) -> Value {
    let Some(exe) = exe else {
        let mut out = bootc_block(None);
        out["state"] = json!("not-bootc");
        return out;
    };
    let mut cmd = Command::new(exe);
    cmd.args(["status", "--format", "json"]);
    let text = capture(cmd, timeout).map(|b| String::from_utf8_lossy(&b).into_owned());
    bootc_block(text.as_deref())
}

fn bootc_cache_path(snapshot_dir: &Path) -> Option<PathBuf> {
    snapshot_dir.parent().map(|p| p.join("bootc-cache.json"))
}

fn read_boot_id(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn ostree_mtime_ns(path: &Path) -> Option<i64> {
    let meta = std::fs::metadata(path).ok()?;
    meta.mtime()
        .checked_mul(1_000_000_000)?
        .checked_add(meta.mtime_nsec())
}

fn valid_cached_bootc(bootc: &Value) -> bool {
    let Some(obj) = bootc.as_object() else {
        return false;
    };
    if obj.len() != 5 {
        return false;
    }
    let Some(state) = obj.get("state").and_then(Value::as_str) else {
        return false;
    };
    if !matches!(state, "booted" | "not-bootc") {
        return false;
    }
    [
        "booted_image",
        "booted_digest",
        "staged_image",
        "rollback_image",
    ]
    .iter()
    .all(|k| obj.get(*k).is_some_and(|v| v.is_null() || v.is_string()))
}

fn read_bootc_cache(
    cache_path: &Path,
    now: u64,
    boot_id: Option<&str>,
    ostree_mtime_ns: Option<i64>,
) -> Option<Value> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true).custom_flags(libc::O_NOFOLLOW);
    let mut f = opts.open(cache_path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() > 65536 {
        return None;
    }
    let mut buf = String::new();
    f.read_to_string(&mut buf).ok()?;
    let doc: Value = serde_json::from_str(&buf).ok()?;
    let obj = doc.as_object()?;
    let cached_ts = obj.get("ts")?.as_u64()?;
    if now < cached_ts || now - cached_ts >= BOOTC_CACHE_TTL_S {
        return None;
    }
    let bid_ok = match (obj.get("boot_id")?, boot_id) {
        (Value::Null, None) => true,
        (Value::String(a), Some(b)) => a == b,
        _ => false,
    };
    if !bid_ok {
        return None;
    }
    let mtime_ok = match (obj.get("ostree_mtime_ns")?, ostree_mtime_ns) {
        (Value::Null, None) => true,
        (Value::Number(n), Some(m)) => n.as_i64() == Some(m),
        _ => false,
    };
    if !mtime_ok {
        return None;
    }
    let bootc = obj.get("bootc")?;
    valid_cached_bootc(bootc).then(|| bootc.clone())
}

fn write_bootc_cache(
    cache_path: &Path,
    ts: u64,
    boot_id: Option<&str>,
    ostree_mtime_ns: Option<i64>,
    bootc: &Value,
) {
    use std::io::Write;
    if !valid_cached_bootc(bootc) {
        return;
    }
    let Some(parent) = cache_path.parent() else {
        return;
    };
    let Ok(pmeta) = std::fs::symlink_metadata(parent) else {
        return;
    };
    if !pmeta.is_dir() {
        return;
    }
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if euid != 0 && pmeta.uid() != euid {
        return;
    }
    let payload = json!({
        "ts": ts,
        "boot_id": boot_id,
        "ostree_mtime_ns": ostree_mtime_ns,
        "bootc": bootc,
    });
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return;
    };
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".bootc-cache.json.{}.{}.tmp",
        std::process::id(),
        seq
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true).mode(0o600);
    let res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, cache_path)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn bootc_cached_with<F>(
    snapshot_dir: &Path,
    now: u64,
    timeout: Duration,
    boot_id_path: &Path,
    ostree_path: &Path,
    probe: &mut F,
) -> Value
where
    F: FnMut(Duration) -> Value,
{
    let cache_path = bootc_cache_path(snapshot_dir);
    let boot_id = read_boot_id(boot_id_path);
    let ostree_ns = ostree_mtime_ns(ostree_path);
    if let Some(ref cp) = cache_path {
        if let Some(cached) = read_bootc_cache(cp, now, boot_id.as_deref(), ostree_ns) {
            return cached;
        }
    }
    let res = probe(timeout);
    if let Some(ref cp) = cache_path {
        write_bootc_cache(cp, now, boot_id.as_deref(), ostree_ns, &res);
    }
    res
}

fn bootc_cached(snapshot_dir: &Path, now: u64, timeout: Duration) -> Value {
    bootc_cached_with(
        snapshot_dir,
        now,
        timeout,
        Path::new(BOOT_ID_PATH),
        Path::new(OSTREE_DEPLOY_PATH),
        &mut |timeout| bootc(which("bootc").as_deref(), timeout),
    )
}

/// Write <snapshot_dir>/spec.json atomically (tmp in the same directory, fsync, rename), mode 0640.
pub fn write_spec(s: &Settings, now: Option<u64>) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let timeout = Duration::from_secs(s.probe_timeout_s);
    let ts = now.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    });
    let mut doc = Map::new();
    doc.insert("schema".into(), json!(SPEC_SCHEMA));
    doc.insert("ts".into(), json!(ts));
    doc.insert("bootc".into(), bootc_cached(&s.snapshot_dir, ts, timeout));
    doc.insert(
        "git_dirty".into(),
        git_dirty(&s.repo_root, s.index_dir.as_deref(), timeout).map_or(Value::Null, |n| json!(n)),
    );
    let path = s.snapshot_dir.join("spec.json");
    let tmp = s
        .snapshot_dir
        .join(format!(".spec.json.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode_0640()
            .open(&tmp)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o640))?;
        f.write_all(serde_json::to_string(&Value::Object(doc))?.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| path)
}

trait Mode0640 {
    fn mode_0640(&mut self) -> &mut Self;
}
impl Mode0640 for std::fs::OpenOptions {
    fn mode_0640(&mut self) -> &mut Self {
        std::os::unix::fs::OpenOptionsExt::mode(self, 0o640)
    }
}

/// `miosd portal-spec [--root R]`: exit 0 and a {"written": path} line, 1 on bad config or a failed write.
pub fn run(root: &Path) -> i32 {
    let Some(s) = settings(root) else {
        eprintln!("portal-status: [portal.status] is missing or invalid");
        return 1;
    };
    match write_spec(&s, None) {
        Ok(path) => {
            println!("{}", json!({"written": path}));
            0
        }
        Err(e) => {
            eprintln!("portal-status: cannot write the spec snapshot: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    const LIMIT: Duration = Duration::from_secs(20);
    /// Someone who is neither root nor the throwaway account.
    const OTHER: u32 = 12345;

    fn is_root() -> bool {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() == 0 }
    }

    /// A repository with one commit whose clean filter notes the account of every run and whose fsmonitor hook notes
    /// that it ran. The throwaway account can reach it.
    struct Repo {
        place: tempfile::TempDir,
        root: PathBuf,
    }

    impl Repo {
        fn new(files: &[&str]) -> Repo {
            let place = tempfile::tempdir().unwrap();
            let root = place.path().join("repo");
            let repo = Repo { place, root };
            mode(repo.place.path(), 0o755);
            for (name, bits) in [("repo", 0o755), ("marks", 0o777)] {
                std::fs::create_dir(repo.at(name)).unwrap();
                mode(&repo.at(name), bits);
            }
            repo.git(&["init", "-q"]);
            for file in files {
                std::fs::write(repo.root.join(file), "1").unwrap();
            }
            for (name, setting, script) in [
                (
                    "clean",
                    "filter.x.clean",
                    "echo $(id -u; id -g; id -G) >>MARKS/reads\ncat\n",
                ),
                ("monitor", "core.fsmonitor", "touch MARKS/monitor\n"),
            ] {
                let path = repo.root.join(".git").join(name);
                let marks = repo.at("marks");
                let script = script.replace("MARKS", marks.to_str().unwrap());
                std::fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
                mode(&path, 0o755);
                repo.git(&["config", setting, path.to_str().unwrap()]);
            }
            std::fs::create_dir_all(repo.root.join(".git/info")).unwrap();
            std::fs::write(repo.root.join(".git/info/attributes"), "* filter=x\n").unwrap();
            repo.commit();
            repo
        }

        fn at(&self, name: &str) -> PathBuf {
            self.place.path().join(name)
        }

        fn write(&self, file: &str, text: &str) {
            std::fs::write(self.root.join(file), text).unwrap();
        }

        fn git(&self, args: &[&str]) {
            let done = git(&which("git").unwrap(), &self.root, None, None)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(["-c", "maintenance.auto=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}: {done:?}");
        }

        fn commit(&self) {
            self.git(&["add", "."]);
            self.git(&["commit", "-qm", "x"]);
            readable(&self.root);
            self.reads();
        }

        /// Another time and the same text, as a deployment leaves a file.
        fn stale(&self, file: &str) {
            let file = std::fs::File::open(self.root.join(file)).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(1))
                .unwrap();
        }

        /// The accounts ("uid gid groups") that have read a file through the filter since the last call.
        fn reads(&self) -> Vec<String> {
            let path = self.at("marks/reads");
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let _ = std::fs::remove_file(path);
            text.lines().map(str::to_owned).collect()
        }

        fn dirty(&self, index: Option<&Path>) -> Option<u64> {
            git_dirty(&self.root, index, LIMIT)
        }

        /// What `git status` itself says when it runs as `account`.
        fn status_as(&self, account: (u32, u32)) -> Vec<u8> {
            let mut cmd = git(&which("git").unwrap(), &self.root, None, Some(account));
            cmd.args(["status", "--porcelain", "-z", "-uno"]);
            capture(cmd, LIMIT).unwrap()
        }
    }

    fn mode(path: &Path, bits: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    }

    /// Everything under `path`, whatever the umask of the test.
    fn each(path: &Path, act: &dyn Fn(&Path)) {
        act(path);
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            each(&entry.path(), act);
        }
    }

    fn readable(path: &Path) {
        each(path, &|path| {
            let run = path.is_dir() || path.metadata().unwrap().mode() & 0o111 != 0;
            mode(path, if run { 0o755 } else { 0o644 });
        });
    }

    /// The wanted blocks are what the Python writer printed for these answers.
    #[test]
    fn the_images_show_as_plain_text() {
        let image =
            |name: Value| json!({"image": {"image": {"image": name}, "imageDigest": "sha256:abc"}});
        let status = json!({"status": {
            "booted": image(json!("  /var/home/ada/oci\u{200b}:x /home/bob  ")),
            "staged": image(json!(7)),
            "rollback": image(json!(format!(" {}", "a".repeat(400)))),
        }});
        assert_eq!(
            bootc_block(Some(&status.to_string())),
            json!({"state": "booted", "booted_image": "~/oci:x ~", "booted_digest": "sha256:abc",
                   "staged_image": null, "rollback_image": "a".repeat(300)})
        );
        for (answer, state) in [
            (Some(r#"{"status": {}}"#), "not-bootc"),
            (Some("{}"), "unavailable"),
            (Some("no"), "unavailable"),
            (None, "unavailable"),
        ] {
            assert_eq!(bootc_block(answer)["state"], state, "{answer:?}");
        }
    }

    #[test]
    fn the_private_index_is_refreshed_once_and_copied_again_when_the_source_changes() {
        let files = ["f0", "f1", "f2", "f3", "f4"];
        let repo = Repo::new(&files);
        files.iter().for_each(|file| repo.stale(file));
        let shared = std::fs::read(repo.root.join(".git/index")).unwrap();
        // (git_dirty, how many files were read)
        let probe = |index: Option<&Path>| (repo.dirty(index), repo.reads().len());

        for run in ["first", "second"] {
            assert_eq!(probe(None), (Some(0), 5), "the shared index, {run} run");
        }
        let open = repo.at("open");
        std::fs::create_dir(&open).unwrap();
        mode(&open, 0o755);
        assert_eq!(probe(Some(&open)), (Some(0), 5), "a directory others enter");
        assert_eq!(
            std::fs::read_dir(&open).unwrap().count(),
            0,
            "it stays empty"
        );

        let dir = repo.at("index");
        let own = || std::fs::read(dir.join("index")).unwrap();
        let seeded = || std::fs::metadata(dir.join("seed")).unwrap().mtime_nsec();
        assert_eq!(probe(Some(&dir)), (Some(0), 5), "a new private index");
        let first = (own(), seeded());
        assert!(first.0 != shared, "the times are not refreshed");
        let bits = std::fs::symlink_metadata(&dir).unwrap().mode() & 0o7777;
        assert_eq!(bits, 0o700, "the private directory");
        assert_eq!(probe(Some(&dir)), (Some(0), 0), "a refreshed private index");
        assert!(
            (own(), seeded()) == first,
            "a refreshed index was copied again"
        );
        assert_eq!(
            std::fs::read(repo.root.join(".git/index")).unwrap(),
            shared,
            "the shared index is never written"
        );

        repo.write("f1", "changed");
        assert_eq!(repo.dirty(Some(&dir)), Some(1), "a changed file");
        repo.commit();
        assert_eq!(repo.dirty(Some(&dir)), Some(0), "after its commit");

        // One that was private and no longer is.
        mode(&dir, 0o755);
        let before = own();
        repo.write("f2", "changed");
        repo.git(&["add", "f2"]);
        readable(&repo.root);
        assert_eq!(repo.dirty(Some(&dir)), Some(1), "a directory opened later");
        assert!(own() == before, "a directory opened later was used");
    }

    #[test]
    fn git_runs_as_the_throwaway_account_and_skips_what_that_cannot_read() {
        // Without root: the same count, from a status that says which files differ.
        let status = b" M private\0 M open\0R  new\0old\0";
        let count = |reads: &dyn Fn(&Path) -> bool| count_dirty(Path::new("/r"), status, reads);
        assert_eq!(count(&|_| true), 3, "all readable");
        let private = Path::new("/r/private");
        assert_eq!(count(&|path| path != private), 2, "one unreadable");

        let nobody = account(GIT_USER);
        let (true, Some(nobody)) = (is_root(), nobody) else {
            eprintln!("SKIP: only root can run git as {GIT_USER}, which this host must have");
            return;
        };
        let chown = |path: &Path, group| {
            std::os::unix::fs::lchown(path, Some(OTHER), Some(group)).unwrap();
        };
        let ran_as = |(uid, gid): (u32, u32)| vec![format!("{uid} {gid} {gid}")];
        for whose in ["the tree", "the configuration"] {
            let repo = Repo::new(&["a", "b"]);
            repo.stale("a");
            repo.write("b", "22");
            let wrong = if whose == "the tree" {
                each(&repo.root, &|path| chown(path, 0));
                (OTHER, 0)
            } else {
                for name in ["config", "info/attributes", "clean"] {
                    chown(&repo.root.join(".git").join(name), OTHER);
                }
                (0, 0)
            };
            assert_eq!(repo.dirty(None), Some(1), "{whose} is another's");
            assert_eq!(repo.reads(), ran_as(nobody), "{whose} is another's");
            assert!(!repo.at("marks/monitor").exists(), "{whose} is another's");
            // The filter does tell a wrong account.
            repo.status_as(wrong);
            assert_eq!(repo.reads(), ran_as(wrong), "{whose} is another's");
        }

        let repo = Repo::new(&["private", "open"]);
        mode(&repo.root.join("private"), 0o600);
        repo.stale("private");
        assert_eq!(repo.dirty(None), Some(0), "only an unreadable file differs");
        repo.write("open", "2");
        assert_eq!(repo.dirty(None), Some(1), "a readable one beside it");
        let raw = count_dirty(&repo.root, &repo.status_as(nobody), &|_| true);
        assert_eq!(raw, 2, "git itself reports both");
    }

    #[test]
    fn the_spec_is_written_whole_or_not_at_all() {
        let repo = Repo::new(&["a"]);
        repo.write("a", "22");
        let snap = repo.at("status");
        std::fs::create_dir(&snap).unwrap();
        std::fs::create_dir_all(repo.at("usr/share/mios")).unwrap();
        let spec = snap.join("spec.json");
        // (exit code of the verb, the snapshot, the files in its directory)
        let write = |dir: &Path, root: &str, timeout: u64| {
            let _ = std::fs::remove_file(&spec);
            let text = format!(
                "[portal.status]\nsnapshot_dir = {dir:?}\nrepo_root = {:?}\nindex_dir = {:?}\n\
                 probe_timeout_s = {timeout}\n\
                 [units.\"mios-podman-ps.service\".Service]\nTimeoutStopSec = \"60s\"\n",
                repo.at(root),
                repo.at("index"),
            );
            std::fs::write(repo.at("usr/share/mios/mios.toml"), text).unwrap();
            let code = run(repo.place.path());
            let text = std::fs::read_to_string(&spec).ok();
            let text = text.map(|text| serde_json::from_str::<Value>(&text).unwrap());
            (code, text, std::fs::read_dir(&snap).unwrap().count())
        };
        let state = |state: &str| {
            json!({"state": state, "booted_image": null, "booted_digest": null,
                   "staged_image": null, "rollback_image": null})
        };
        for (root, dirty) in [("repo", json!(1)), ("none", Value::Null)] {
            let (code, text, files) = write(&snap, root, 20);
            let text = text.unwrap();
            let ts = text["ts"].as_u64().unwrap();
            let age = UNIX_EPOCH.elapsed().unwrap().as_secs() - ts;
            assert!(age < 100, "{root}: {ts}");
            let bootc = bootc(which("bootc").as_deref(), LIMIT);
            assert_eq!(
                text,
                json!({"schema": "mios.status.spec.v1", "ts": ts, "bootc": &bootc, "git_dirty": dirty}),
                "{root}"
            );
            assert_eq!((code, files), (0, 1), "{root}");
            assert_eq!(spec.metadata().unwrap().mode() & 0o7777, 0o640, "{root}");
            let kept = repo.at("bootc-cache.json").exists();
            assert_eq!(kept, valid_cached_bootc(&bootc), "{root}");
        }
        for (what, dir, timeout) in [
            ("two probes outlast the unit", &snap, 40),
            ("no such directory", &snap.join("missing/status"), 20),
        ] {
            assert_eq!(write(dir, "repo", timeout), (1, None, 0), "{what}");
        }
        let usage = crate::Cli::try_parse_from(["miosd", "portal-spec", "--unknown"]);
        let usage = usage.err().map(|error| error.exit_code());
        assert_eq!(usage, Some(2), "an unknown argument");

        let host = json!({"apiVersion": "org.containers.bootc/v1", "kind": "BootcHost", "status": {
            "booted": {"image": {"image": {"image": "ghcr.io/example/mios:latest", "transport": "registry"},
                                 "imageDigest": format!("sha256:{}", "a".repeat(64))}},
            "staged": null,
            "rollback": {"image": {"image": {"image": "ghcr.io/example/mios:prev"}}}}});
        let booted = json!({"state": "booted", "booted_image": "ghcr.io/example/mios:latest",
            "booted_digest": format!("sha256:{}", "a".repeat(64)), "staged_image": null,
            "rollback_image": "ghcr.io/example/mios:prev"});
        let exe = repo.at("bootc");
        assert_eq!(bootc(None, LIMIT), state("not-bootc"), "no bootc");
        for (says, want) in [
            (format!("cat <<'EOF'\n{host}\nEOF"), booted),
            (
                r#"echo '{"status": {"booted": null}}'"#.into(),
                state("not-bootc"),
            ),
            ("exit 1".into(), state("unavailable")),
        ] {
            // A child writes it, so that no other test's child still has it open for writing.
            let script =
                format!("#!/bin/sh\n[ \"$*\" = 'status --format json' ] || exit 1\n{says}\n");
            let write = Command::new("sh")
                .args([
                    "-c",
                    "printf %s \"$1\" >\"$2\" && chmod 755 \"$2\"",
                    "sh",
                    &script,
                ])
                .arg(&exe)
                .status();
            assert!(write.unwrap().success());
            assert_eq!(bootc(Some(&exe), LIMIT), want, "{says}");
        }
    }

    /// The bootc answer kept beside the snapshot directory: used within its time, asked again after a reboot, a new
    /// deployment or a clock that went back.
    #[test]
    fn the_bootc_answer_is_kept_until_something_changed() {
        let place = tempfile::tempdir().unwrap();
        let at = |name: &str| place.path().join(name);
        let (snap, boot, ostree) = (at("snap"), at("boot_id"), at("ostree"));
        let cache = at("bootc-cache.json");
        std::fs::create_dir(&snap).unwrap();
        std::fs::create_dir(&ostree).unwrap();
        let deployed = |secs| {
            let dir = std::fs::File::open(&ostree).unwrap();
            dir.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        };
        let booted = bootc_block(Some(
            r#"{"status":{"booted":{"image":{"image":{"image":"ghcr.io/example/mios:latest"},"imageDigest":"sha256:abc"}},"staged":null,"rollback":null}}"#,
        ));
        // (the answer, whether bootc was asked)
        let ask = |now, says: &Value| {
            let mut asked = false;
            let answer = bootc_cached_with(&snap, now, LIMIT, &boot, &ostree, &mut |_| {
                asked = true;
                says.clone()
            });
            (answer, asked)
        };
        let end = 1000 + BOOTC_CACHE_TTL_S;
        for (what, id, dir, now, asked) in [
            ("the first time", "a", 1, 1000, true),
            ("within its time", "a", 1, end - 1, false),
            ("its time is over", "a", 1, end, true),
            ("the clock went back", "a", 1, end - 1, true),
            ("after a reboot", "b", 1, end - 1, true),
            ("a new deployment", "b", 2, end - 1, true),
            ("nothing changed", "b", 2, end - 1, false),
        ] {
            std::fs::write(&boot, format!("{id}\n")).unwrap();
            deployed(dir);
            assert_eq!(ask(now, &booted), (booted.clone(), asked), "{what}");
        }
        assert_eq!(cache.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&snap).unwrap().count(), 0);

        // An answer that was not one is never kept, nor believed from the file.
        let none = bootc_block(None);
        std::fs::remove_file(&cache).unwrap();
        assert_eq!(ask(1000, &none), (none.clone(), true));
        assert!(!cache.exists());
        let kept = json!({"ts": 1000, "boot_id": "b", "ostree_mtime_ns": ostree_mtime_ns(&ostree), "bootc": none});
        for text in [kept.to_string(), "{corrupt".into()] {
            std::fs::write(&cache, &text).unwrap();
            assert_eq!(ask(1000, &booted), (booted.clone(), true), "{text}");
        }

        // A link is not followed; the file replaces it.
        let other = at("other");
        std::fs::write(&other, "keep").unwrap();
        std::fs::remove_file(&cache).unwrap();
        std::os::unix::fs::symlink(&other, &cache).unwrap();
        assert_eq!(ask(1000, &booted), (booted.clone(), true));
        assert_eq!(std::fs::read(&other).unwrap(), b"keep");
        assert!(!std::fs::symlink_metadata(&cache).unwrap().is_symlink());

        // A place this account may not write to only costs the cache.
        if !is_root() {
            let closed = at("closed");
            std::fs::create_dir_all(closed.join("snap")).unwrap();
            mode(&closed, 0o555);
            let mut says = |_| booted.clone();
            let got = bootc_cached_with(&closed.join("snap"), 1, LIMIT, &boot, &ostree, &mut says);
            assert_eq!(got, booted);
            assert!(!closed.join("bootc-cache.json").exists());
            mode(&closed, 0o755);
        }
    }
}
