// AI-hint: miosd portal-spec: the root writer of the Portal status view's spec.json (mios.status.spec.v1: bootc deployments, work-tree dirt). Git runs as the throwaway account, never root. The ExecStopPost=- of mios-podman-ps.service.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, usr/share/mios/mios.toml, usr/lib/systemd/system/mios-podman-ps.service, tests/test-task-3790-port-portal-spec-snapshot.py
// AI-functions: run, write_spec, settings, bootc_block, git_dirty, count_dirty, span_s, merge

use serde_json::{json, Map, Value};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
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
    let end = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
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
    tier(root.join("etc/mios/mios.toml"), root.join("etc/mios/mios.d"), &mut doc);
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
    if !(1..=300).contains(&timeout) || 2 * timeout >= budget {
        return None;
    }
    Some(Settings {
        snapshot_dir: abs("snapshot_dir")?,
        repo_root: abs("repo_root")?,
        probe_timeout_s: timeout,
    })
}

fn clean(value: Option<&Value>, limit: usize) -> Value {
    let text: String = value
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control() && !('\u{200b}'..='\u{200f}').contains(c)
            && !('\u{202a}'..='\u{202e}').contains(c) && !('\u{2066}'..='\u{2069}').contains(c))
        .take(limit)
        .collect();
    let text = text.trim();
    if text.is_empty() { Value::Null } else { json!(text) }
}

/// The bootc block from `bootc status --format json` output (None output = bootc present but failed).
pub fn bootc_block(output: Option<&str>) -> Value {
    let mut out = json!({"state": "unavailable", "booted_image": null, "booted_digest": null,
                         "staged_image": null, "rollback_image": null});
    let host: Option<Value> = output.and_then(|t| serde_json::from_str(t).ok());
    let Some(status) = host.as_ref().and_then(|h| h.get("status")).filter(|s| s.is_object()) else {
        return out;
    };
    let slot = |name: &str| {
        let image = status.get(name).and_then(|e| e.get("image")).filter(|i| i.is_object());
        (
            clean(image.and_then(|i| i.get("image")).and_then(|i| i.get("image")), 300),
            clean(image.and_then(|i| i.get("imageDigest")), 100),
        )
    };
    let (booted, digest) = slot("booted");
    out["state"] = json!(if status.get("booted").is_some_and(Value::is_object) { "booted" } else { "not-bootc" });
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
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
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
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        if f.len() > 3 && f[0] == name {
            Some((f[2].parse().ok()?, f[3].parse().ok()?))
        } else {
            None
        }
    })
}

/// Modified tracked files. As root git runs as the throwaway account with no supplementary groups (never
/// root, never the repo owner); an unprivileged caller runs it only over its own repo. No system, global or
/// home config is read, fsmonitor is off, only `root` is a safe.directory. None when it cannot be known.
pub fn git_dirty(root: &Path, timeout: Duration) -> Option<u64> {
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
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .envs([("PATH", "/usr/bin:/bin"), ("HOME", "/nonexistent"), ("LC_ALL", "C"),
               ("GIT_OPTIONAL_LOCKS", "0"), ("GIT_TERMINAL_PROMPT", "0"),
               ("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", "/dev/null")])
        .args(["-c", "core.fsmonitor=false", "-c"])
        .arg(format!("safe.directory={}", root.display()))
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "-z", "-uno"])
        .current_dir("/");
    if let Some((uid, gid)) = drop {
        // SAFETY: setgroups/setgid/setuid between fork and exec, async-signal-safe libc calls only.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setgroups(0, std::ptr::null()) != 0 || libc::setgid(gid) != 0 || libc::setuid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let out = capture(cmd, timeout)?;
    let readable = |path: &Path| -> bool {
        let Ok(m) = std::fs::symlink_metadata(path) else { return true };
        if m.file_type().is_symlink() {
            return true;
        }
        match drop {
            None => std::fs::File::open(path).is_ok() || m.is_dir(),
            Some((uid, gid)) => {
                let bit = if m.uid() == uid { 0o400 } else if m.gid() == gid { 0o040 } else { 0o004 };
                m.mode() & bit != 0
            }
        }
    };
    Some(count_dirty(root, &out, &readable))
}

fn bootc(timeout: Duration) -> Value {
    let Some(exe) = which("bootc") else {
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
    ["booted_image", "booted_digest", "staged_image", "rollback_image"]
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
    let tmp = parent.join(format!(".bootc-cache.json.{}.{}.tmp", std::process::id(), seq));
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
        &mut bootc,
    )
}

/// Write <snapshot_dir>/spec.json atomically (tmp in the same directory, fsync, rename), mode 0640.
pub fn write_spec(s: &Settings, now: Option<u64>) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let timeout = Duration::from_secs(s.probe_timeout_s);
    let ts = now.unwrap_or_else(|| SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()));
    let mut doc = Map::new();
    doc.insert("schema".into(), json!(SPEC_SCHEMA));
    doc.insert("ts".into(), json!(ts));
    doc.insert("bootc".into(), bootc_cached(&s.snapshot_dir, ts, timeout));
    doc.insert("git_dirty".into(), git_dirty(&s.repo_root, timeout).map_or(Value::Null, |n| json!(n)));
    let path = s.snapshot_dir.join("spec.json");
    let tmp = s.snapshot_dir.join(format!(".spec.json.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode_0640().open(&tmp)?;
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
    use std::cell::Cell;

    fn booted_sample() -> Value {
        bootc_block(Some(
            r#"{"status":{"booted":{"image":{"image":{"image":"ghcr.io/example/mios:latest"},"imageDigest":"sha256:abc"}},"staged":null,"rollback":null}}"#,
        ))
    }

    fn set_mtime_secs(path: &Path, secs: u64) {
        let f = std::fs::File::open(path).unwrap();
        let t = UNIX_EPOCH + Duration::from_secs(secs);
        f.set_modified(t).unwrap();
    }

    #[test]
    fn bootc_cache_hit_within_ttl_and_mode_0600() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap");
        let ostree = tmp.path().join("ostree_deploy");
        let boot_id = tmp.path().join("boot_id");
        std::fs::create_dir(&snap).unwrap();
        std::fs::create_dir(&ostree).unwrap();
        set_mtime_secs(&ostree, 1_700_000_000);
        std::fs::write(&boot_id, "boot-1
").unwrap();

        let calls = Cell::new(0usize);
        let mut probe = |_: Duration| {
            calls.set(calls.get() + 1);
            booted_sample()
        };

        let r1 = bootc_cached_with(&snap, 1000, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 1);
        assert_eq!(r1["state"], "booted");
        let cache = tmp.path().join("bootc-cache.json");
        assert!(cache.is_file());
        assert_eq!(std::fs::metadata(&cache).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&snap).unwrap().count(), 0);

        let r2 = bootc_cached_with(&snap, 1299, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 1);
        assert_eq!(r2, r1);
    }

    #[test]
    fn bootc_cache_expires_at_ttl_and_on_clock_skew() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap");
        let ostree = tmp.path().join("missing_ostree");
        let boot_id = tmp.path().join("boot_id");
        std::fs::create_dir(&snap).unwrap();
        std::fs::write(&boot_id, "boot-1
").unwrap();

        let calls = Cell::new(0usize);
        let mut probe = |_: Duration| {
            calls.set(calls.get() + 1);
            booted_sample()
        };

        bootc_cached_with(&snap, 1000, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 1);

        bootc_cached_with(&snap, 1300, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 2);

        bootc_cached_with(&snap, 1299, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn bootc_cache_invalidates_on_boot_id_and_ostree_mtime_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap");
        let ostree = tmp.path().join("ostree_deploy");
        let boot_id = tmp.path().join("boot_id");
        std::fs::create_dir(&snap).unwrap();
        std::fs::create_dir(&ostree).unwrap();
        set_mtime_secs(&ostree, 1_700_000_000);
        std::fs::write(&boot_id, "boot-a
").unwrap();

        let calls = Cell::new(0usize);
        let mut probe = |_: Duration| {
            calls.set(calls.get() + 1);
            booted_sample()
        };

        bootc_cached_with(&snap, 1000, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 1);

        std::fs::write(&boot_id, "boot-b
").unwrap();
        bootc_cached_with(&snap, 1010, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 2);

        set_mtime_secs(&ostree, 1_700_000_050);
        bootc_cached_with(&snap, 1020, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn bootc_cache_never_caches_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap");
        let ostree = tmp.path().join("ostree_deploy");
        let boot_id = tmp.path().join("boot_id");
        std::fs::create_dir(&snap).unwrap();
        std::fs::create_dir(&ostree).unwrap();
        set_mtime_secs(&ostree, 1_700_000_000);
        std::fs::write(&boot_id, "boot-1
").unwrap();

        let mut fail_probe = |_: Duration| bootc_block(None);
        let r = bootc_cached_with(&snap, 1000, Duration::from_secs(5), &boot_id, &ostree, &mut fail_probe);
        assert_eq!(r["state"], "unavailable");
        let cache = tmp.path().join("bootc-cache.json");
        assert!(!cache.exists());

        let ostree_ns = ostree_mtime_ns(&ostree);
        std::fs::write(
            &cache,
            serde_json::to_vec(&json!({
                "ts": 1000,
                "boot_id": "boot-1",
                "ostree_mtime_ns": ostree_ns,
                "bootc": bootc_block(None),
            }))
            .unwrap(),
        )
        .unwrap();
        let calls = Cell::new(0usize);
        let mut ok_probe = |_: Duration| {
            calls.set(calls.get() + 1);
            booted_sample()
        };
        let r2 = bootc_cached_with(&snap, 1010, Duration::from_secs(5), &boot_id, &ostree, &mut ok_probe);
        assert_eq!(calls.get(), 1);
        assert_eq!(r2["state"], "booted");
    }

    #[test]
    fn bootc_cache_symlink_and_corrupt_fail_open() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap");
        let ostree = tmp.path().join("missing");
        let boot_id = tmp.path().join("boot_id");
        std::fs::create_dir(&snap).unwrap();
        std::fs::write(&boot_id, "boot-1
").unwrap();

        let cache = tmp.path().join("bootc-cache.json");
        std::fs::write(&cache, b"{corrupt").unwrap();
        let calls = Cell::new(0usize);
        let mut probe = |_: Duration| {
            calls.set(calls.get() + 1);
            booted_sample()
        };
        let r1 = bootc_cached_with(&snap, 1000, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 1);
        assert_eq!(r1["state"], "booted");

        let target = tmp.path().join("secret.txt");
        std::fs::write(&target, b"keep").unwrap();
        std::fs::remove_file(&cache).unwrap();
        std::os::unix::fs::symlink(&target, &cache).unwrap();

        let r2 = bootc_cached_with(&snap, 1010, Duration::from_secs(5), &boot_id, &ostree, &mut probe);
        assert_eq!(calls.get(), 2);
        assert_eq!(r2["state"], "booted");
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert!(!std::fs::symlink_metadata(&cache).unwrap().file_type().is_symlink());
    }

    #[test]
    fn write_spec_keeps_snapshot_dir_only_spec_json_and_fails_open_on_ro_parent() {
        let tmp = tempfile::tempdir().unwrap();
        let snap = tmp.path().join("snap");
        let repo = tmp.path().join("nonrepo");
        std::fs::create_dir(&snap).unwrap();
        std::fs::create_dir(&repo).unwrap();
        let s = Settings {
            snapshot_dir: snap.clone(),
            repo_root: repo.clone(),
            probe_timeout_s: 5,
        };
        let spec = write_spec(&s, Some(1000)).unwrap();
        assert_eq!(spec, snap.join("spec.json"));
        let names: Vec<String> = std::fs::read_dir(&snap)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["spec.json".to_string()]);
        let cache = tmp.path().join("bootc-cache.json");
        assert!(cache.is_file());
        assert_eq!(std::fs::metadata(&cache).unwrap().permissions().mode() & 0o777, 0o600);

        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            let ro = tmp.path().join("ro");
            let ro_snap = ro.join("snap");
            std::fs::create_dir_all(&ro_snap).unwrap();
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
            let s_ro = Settings {
                snapshot_dir: ro_snap.clone(),
                repo_root: repo,
                probe_timeout_s: 5,
            };
            let res = write_spec(&s_ro, Some(1000));
            std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(res.is_ok());
            assert!(ro_snap.join("spec.json").is_file());
            assert!(!ro.join("bootc-cache.json").exists());
        }
    }
}
