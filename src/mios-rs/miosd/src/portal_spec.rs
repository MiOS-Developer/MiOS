// AI-hint: miosd portal-spec: the root writer of the Portal status view's spec.json (mios.status.spec.v1: bootc deployments, work-tree dirt). Git runs as the throwaway account, never root. The ExecStopPost=- of mios-podman-ps.service.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, usr/share/mios/mios.toml, usr/lib/systemd/system/mios-podman-ps.service
// AI-functions: run, write_spec, settings, bootc_block, git_dirty, private_index, count_dirty, span_s, merge

use serde_json::{json, Map, Value};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SPEC_SCHEMA: &str = "mios.status.spec.v1";
/// The throwaway account git runs as: never root, never the repo owner.
const GIT_USER: &str = "nobody";
const SERVICE: &str = "mios-podman-ps.service";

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

/// Display text: control and bidi characters stripped, home paths folded to ~.
fn clean(value: Option<&Value>, limit: usize) -> Value {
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
    let home = regex::Regex::new(r"/(?:var/)?home/[^/\s]+");
    let text = home.map_or_else(|_| text.clone(), |home| home.replace_all(&text, "~").into());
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
    doc.insert("bootc".into(), bootc(timeout));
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
        let place = std::env::temp_dir().join(format!("mios-portal-spec-{}", std::process::id()));
        let (repo, dir) = (place.join("repo"), place.join("index"));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let done = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(repo.join("f"), "a").unwrap();
        std::fs::write(repo.join("g"), "a").unwrap();
        git(&["add", "f", "g"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "x",
        ]);
        // Another time and the same text, as a deployment leaves it, and one real change.
        std::fs::File::open(repo.join("f"))
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        std::fs::write(repo.join("g"), "b!").unwrap();
        let shared = std::fs::read(repo.join(".git/index")).unwrap();
        let limit = Duration::from_secs(20);
        let dirty = || git_dirty(&repo, Some(&dir), limit);

        assert_eq!(dirty(), Some(1));
        let own = || std::fs::read(dir.join("index")).unwrap();
        let first = own();
        assert_ne!(first, shared, "the time of f is not refreshed");
        assert_eq!(std::fs::read(repo.join(".git/index")).unwrap(), shared);
        assert_eq!(
            std::fs::symlink_metadata(&dir).unwrap().mode() & 0o7777,
            0o700
        );
        let seeded = std::fs::metadata(dir.join("seed")).unwrap().mtime_nsec();
        assert_eq!((dirty(), own()), (Some(1), first));
        assert_eq!(
            std::fs::metadata(dir.join("seed")).unwrap().mtime_nsec(),
            seeded
        );

        git(&["add", "g"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "y",
        ]);
        assert_eq!(dirty(), Some(0));

        // A directory that others may enter is not used.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let before = own();
        std::fs::write(repo.join("f"), "c!").unwrap();
        git(&["add", "f"]);
        assert_eq!((dirty(), own()), (Some(1), before));
        std::fs::remove_dir_all(&place).unwrap();
    }
}
