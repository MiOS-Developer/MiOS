// AI-hint: Moves idle files out of tmpfs onto disk under memory pressure, leaves links in their place, and restores them on request.
// AI-related: usr/libexec/mios/mem/mios-tmpfs-spill, usr/lib/systemd/system/mios-tmpfs-spill.service, usr/lib/systemd/system/mios-tmpfs-spill.timer
use crate::support::{at, config, float_repr, quiet_pipe, Json, Outcome};
use chrono::{SecondsFormat, Utc};
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::CString,
    fs,
    os::unix::{fs::symlink, fs::MetadataExt, process::CommandExt},
    path::{absolute, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-tmpfs-spill", main)];

const MIN_RAM_RATIO: f64 = 0.15;
const LEDGER: &str = ".spill_ledger.json";
/// How long an open-file snapshot is trusted before it is retaken.
const HELD_MAX_AGE: Duration = Duration::from_secs(1);
/// Secrets, sockets and locks, matched against the lower-case name and the lower-case path.
const NEVER_MOVED: &str = "*.key *.pem *.crt *.pub *.secret *token* *.jwt *credential* *password* \
    *id_rsa* *id_ed25519* ssh-* gpg-* keyring* .x11-unix* .ice-unix* *.sock *.pid *.lock *systemd* \
    .font-unix*";
const HELP: &str = "usage: mios-tmpfs-spill [options]

MiOS Automated tmpfs Spill-to-NVMe Manager

options:
  -h, --help            show this help message and exit
  --check               One-shot check memory pressure and spill if needed (default)
  --watch, --daemon     Continuous monitoring daemon
  --interval SECONDS    Watch loop interval (default: 5.0)
  --source-dir DIR      Source tmpfs directory (default: /tmp)
  --target-dir DIR      Target NVMe spill directory (default: /var/tmp/spill)
  --psi-threshold PCT   PSI memory pressure threshold (default: 60.0%)
  --min-file-size BYTES Minimum file size to spill (default: 1MB)
  --min-idle-seconds S  Override [memory.tmpfs_spill].min_idle_seconds
  --max-spill-bytes B   Maximum storage quota for spilled files (default: 10GB)
  --unspill             Restore spilled files back to original tmpfs locations
  --status              Display current pressure and spilled files status
  --mock-psi PCT        Simulate PSI pressure value for testing
  --mock-ram-ratio R    Simulate available RAM ratio (0.0..1.0) for testing
  --json                Output machine-readable JSON";

#[derive(Default)]
struct Options {
    help: bool,
    watch: bool,
    unspill: bool,
    status: bool,
    json: bool,
    interval: f64,
    source: PathBuf,
    target: PathBuf,
    threshold: f64,
    min_size: i64,
    min_idle: Option<f64>,
    quota: i64,
    mock_psi: Option<f64>,
    mock_ram: Option<f64>,
}

impl Options {
    fn parse(args: &[String]) -> Result<Options, String> {
        let mut o = Options {
            interval: 5.0,
            source: "/tmp".into(),
            target: "/var/tmp/spill".into(),
            threshold: 60.0,
            min_size: 1 << 20,
            quota: 10 << 30,
            ..Options::default()
        };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (arg.as_str(), None),
            };
            let flag = match name {
                "-h" | "--help" => Some(&mut o.help),
                "--check" => Some(&mut false),
                "--watch" | "--daemon" => Some(&mut o.watch),
                "--unspill" => Some(&mut o.unspill),
                "--status" => Some(&mut o.status),
                "--json" => Some(&mut o.json),
                _ => None,
            };
            if let (Some(flag), None) = (flag, inline) {
                *flag = true;
                if o.help {
                    break;
                }
                continue;
            }
            let mut value = || {
                inline
                    .or_else(|| {
                        args.next()
                            .map(String::as_str)
                            .filter(|v| !v.starts_with('-') || v.parse::<f64>().is_ok())
                    })
                    .ok_or(format!("argument {name}: expected one argument"))
            };
            match name {
                "--interval" => o.interval = number(name, value()?)?,
                "--source-dir" => o.source = value()?.into(),
                "--target-dir" => o.target = value()?.into(),
                "--psi-threshold" => o.threshold = number(name, value()?)?,
                "--min-file-size" => o.min_size = number(name, value()?)?,
                "--min-idle-seconds" => o.min_idle = Some(number(name, value()?)?),
                "--max-spill-bytes" => o.quota = number(name, value()?)?,
                "--mock-psi" => o.mock_psi = Some(number(name, value()?)?),
                "--mock-ram-ratio" => o.mock_ram = Some(number(name, value()?)?),
                _ => return Err(format!("unrecognized arguments: {arg}")),
            }
        }
        Ok(o)
    }
}

fn number<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, String> {
    let value = value.trim();
    value
        .parse()
        .map_err(|_| format!("argument {name}: invalid value: '{value}'"))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Entry {
    orig_path: String,
    dest_path: String,
    size: i64,
    spilled_at: String,
    mtime: f64,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Ledger {
    version: i64,
    spilled_files: BTreeMap<String, Entry>,
    total_spilled_bytes: i64,
}

impl Default for Ledger {
    fn default() -> Self {
        Ledger {
            version: 1,
            spilled_files: BTreeMap::new(),
            total_spilled_bytes: 0,
        }
    }
}

impl Ledger {
    fn load(target: &Path) -> Ledger {
        fs::read_to_string(target.join(LEDGER))
            .ok()
            .and_then(|text| {
                serde_json::from_str(&text)
                    .or_else(|_| serde_json::from_str(&mend(&text)))
                    .ok()
            })
            .unwrap_or_default()
    }

    fn save(&mut self, target: &Path) -> Outcome<()> {
        self.total_spilled_bytes = self.spilled_files.values().map(|e| e.size).sum();
        fs::create_dir_all(target)?;
        let draft = target.join(format!("{LEDGER}.tmp"));
        fs::write(&draft, serde_json::to_vec_pretty(self)?)?;
        Ok(fs::rename(draft, target.join(LEDGER))?)
    }

    /// Over quota, drop the oldest copies whose original path no longer links to them.
    /// A copy still linked is never deleted, whatever the quota.
    fn evict(&mut self, quota: i64) -> i64 {
        let mut total: i64 = self.spilled_files.values().map(|e| e.size).sum();
        let mut oldest: Vec<_> = self
            .spilled_files
            .iter()
            .map(|(name, entry)| (entry.spilled_at.clone(), name.clone()))
            .collect();
        oldest.sort();
        let mut evicted = 0;
        for (_, name) in oldest {
            let entry = &self.spilled_files[&name];
            if total <= quota {
                break;
            }
            if fs::read_link(&entry.orig_path).is_ok_and(|to| to == Path::new(&entry.dest_path)) {
                continue;
            }
            let _ = fs::remove_file(&entry.dest_path);
            total -= entry.size;
            evicted += 1;
            self.spilled_files.remove(&name);
        }
        evicted
    }
}

/// The Python version wrote each byte of a name that is not UTF-8 as a lone surrogate, which no Rust
/// string can hold. One such name must not cost the records of every other file.
fn mend(ledger: &str) -> String {
    let escapes =
        Regex::new(r"(\\\\|\\ud[89ab]..\\ud[c-f]..)|\\ud[89a-f]..").expect("static pattern");
    let whole = |found: &Captures| found.get(1).map_or("\\ufffd", |m| m.as_str()).to_owned();
    escapes.replace_all(ledger, whole).into_owned()
}

/// A `--mock-*` value, else the environment's.
fn mocked(flag: Option<f64>, variable: &str) -> Option<f64> {
    flag.or_else(|| std::env::var(variable).ok()?.trim().parse().ok())
}

/// The `some` avg10 stall percentage; 0 where the kernel has no PSI.
fn pressure(o: &Options) -> f64 {
    mocked(o.mock_psi, "MIOS_MOCK_PSI")
        .or_else(|| {
            let text = fs::read_to_string("/proc/pressure/memory").ok()?;
            let some = text.lines().find(|line| line.starts_with("some "))?;
            some.split_whitespace()
                .find_map(|item| item.strip_prefix("avg10=")?.parse().ok())
        })
        .unwrap_or(0.0)
}

/// Available over total RAM; 1 when it cannot be read.
fn available_ram(o: &Options) -> f64 {
    mocked(o.mock_ram, "MIOS_MOCK_RAM_RATIO")
        .or_else(|| {
            let text = fs::read_to_string("/proc/meminfo").ok()?;
            let field = |name| -> Option<f64> {
                let line = text.lines().find_map(|line| line.strip_prefix(name))?;
                line.split_whitespace().next()?.parse().ok()
            };
            let total = field("MemTotal:").filter(|total| *total > 0.0)?;
            Some(field("MemAvailable:").unwrap_or(0.0) / total)
        })
        .unwrap_or(1.0)
}

fn round4(value: f64) -> f64 {
    format!("{value:.4}").parse().unwrap_or(value)
}

/// Shell pattern match in which `*` also crosses `/`.
fn matches(pattern: &str, text: &str) -> bool {
    let (Ok(pattern), Ok(text)) = (CString::new(pattern), CString::new(text)) else {
        return false;
    };
    // SAFETY: both arguments are NUL-terminated strings that outlive the call.
    unsafe { libc::fnmatch(pattern.as_ptr(), text.as_ptr(), libc::FNM_NOESCAPE) == 0 }
}

fn sensitive(name: &str, path: &str) -> bool {
    let (name, path) = (name.to_lowercase(), path.to_lowercase());
    NEVER_MOVED
        .split_whitespace()
        .any(|pattern| matches(pattern, &name) || matches(pattern, &path))
}

/// `[memory.tmpfs_spill]`: idle seconds, and name patterns of directories in-flight producers write to.
fn spill_policy(merged: &toml::Value) -> Outcome<(f64, Vec<String>)> {
    let table = at(merged, "memory.tmpfs_spill").ok_or("[memory.tmpfs_spill] is missing")?;
    let idle = table
        .get("min_idle_seconds")
        .and_then(|v| v.as_float().or(v.as_integer().map(|n| n as f64)))
        .ok_or("[memory.tmpfs_spill].min_idle_seconds is not a number")?;
    let trees = table
        .get("active_tree_exclusions")
        .and_then(|v| v.as_array())
        .and_then(|rows| rows.iter().map(|v| v.as_str().map(str::to_owned)).collect())
        .ok_or("[memory.tmpfs_spill].active_tree_exclusions is not a list of strings")?;
    Ok((idle, trees))
}

/// Every path some process holds open, as far as this user may see.
fn open_files() -> HashSet<PathBuf> {
    let entries = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten();
    entries(Path::new("/proc"))
        .filter(|p| p.file_name().as_encoded_bytes()[0].is_ascii_digit())
        .flat_map(|process| entries(&process.path().join("fd")))
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .filter(|path| path.is_absolute())
        .collect()
}

/// A path that cannot be resolved counts as held: it is changing under us.
fn is_held(path: &Path, held: &HashSet<PathBuf>) -> bool {
    fs::canonicalize(path).map_or(true, |real| held.contains(&real))
}

struct Candidate {
    path: String,
    size: i64,
    accessed: (i64, i64),
}

/// Idle, unheld regular files of at least `min_size`, least recently accessed first, then largest.
fn scan(
    source: &Path,
    min_size: i64,
    min_idle: f64,
    held: &HashSet<PathBuf>,
    active_trees: &[String],
) -> Vec<Candidate> {
    let now = seconds(SystemTime::now());
    let mut found = Vec::new();
    let mut dirs = vec![source.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            // The ledger is JSON text, so a path that is not UTF-8 could never be restored: leave it.
            let path = entry.path();
            let (name, Some(text)) = (entry.file_name(), path.to_str()) else {
                continue;
            };
            let Ok(meta) = entry.metadata() else { continue };
            let name = name.to_string_lossy();
            if !(meta.is_dir() || meta.is_file()) || sensitive(&name, text) {
                continue;
            }
            if meta.is_dir() {
                if !active_trees.iter().any(|tree| matches(tree, &name)) {
                    dirs.push(path);
                }
                continue;
            }
            let touched = [meta.accessed(), meta.modified()]
                .into_iter()
                .flatten()
                .map(seconds)
                .fold(0.0, f64::max);
            let busy = min_idle > 0.0 && now - touched < min_idle;
            if meta.len() as i64 >= min_size && !busy && !is_held(&path, held) {
                found.push(Candidate {
                    path: text.to_owned(),
                    size: meta.len() as i64,
                    accessed: (meta.atime(), meta.atime_nsec()),
                });
            }
        }
    }
    found.sort_by_key(|c| (c.accessed, -c.size));
    found
}

fn seconds(time: SystemTime) -> f64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// mv(1) carries owner, mode, times, ACLs and labels across filesystems and drops set-ID bits when
/// it cannot keep the owner. It gets its own process group so Ctrl-C cannot stop it half way.
fn move_file(from: &Path, to: &Path) -> Outcome<()> {
    let done = Command::new("mv")
        .args(["-f", "-T", "--"])
        .args([from, to])
        .stdin(Stdio::null())
        .process_group(0)
        .output()?;
    if done.status.success() {
        return Ok(());
    }
    if from.symlink_metadata().is_ok() {
        let _ = fs::remove_file(to);
    }
    Err(String::from_utf8_lossy(&done.stderr).trim().into())
}

/// Move `source` into `target`, link it back and record it. Returns the new path and its size.
fn spill_file(source: &str, target: &Path, ledger: &mut Ledger) -> Outcome<(String, i64)> {
    let path = Path::new(source);
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err("not a regular file".into());
    }
    let base = path.file_name().unwrap_or_default().to_string_lossy();
    let stamp = format!("spill_{}_{}", Utc::now().timestamp(), std::process::id());
    let mut name = format!("{stamp}_{base}");
    let mut copy = 0;
    // Files of one name from different directories may be moved within the same second.
    while target.join(&name).symlink_metadata().is_ok() {
        copy += 1;
        name = format!("{stamp}.{copy}_{base}");
    }
    let dest = target.join(&name);
    let dest_path = dest.to_str().ok_or("target is not UTF-8")?.to_owned();
    move_file(path, &dest)?;
    if let Err(error) = symlink(&dest, path) {
        if path.symlink_metadata().is_err() {
            move_file(&dest, path)?;
        }
        return Err(error.into());
    }
    let size = meta.len() as i64;
    ledger.spilled_files.insert(
        name,
        Entry {
            orig_path: source.to_owned(),
            dest_path: dest_path.clone(),
            size,
            spilled_at: timestamp(),
            mtime: meta.modified().map_or(0.0, seconds),
        },
    );
    Ok((dest_path, size))
}

fn timestamp() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)
}

/// Put every spilled file back where it came from. Whatever stays behind stays in the ledger.
fn unspill(target: &Path) -> Outcome<(i64, i64)> {
    let mut ledger = Ledger::load(target);
    let (mut count, mut bytes) = (0, 0);
    ledger.spilled_files.retain(|_, entry| {
        let (dest, orig) = (Path::new(&entry.dest_path), Path::new(&entry.orig_path));
        if !dest.exists() || entry.orig_path.is_empty() {
            return false;
        }
        let link = fs::read_link(orig).ok();
        if link.is_none() && orig.exists() || link.is_some() && fs::remove_file(orig).is_err() {
            return true;
        }
        // Restored files count as just used, or the next pass would move them straight out again.
        let _ = fs::File::open(dest)
            .and_then(|f| f.set_times(fs::FileTimes::new().set_accessed(SystemTime::now())));
        if move_file(dest, orig).is_err() {
            if let Some(link) = link {
                let _ = symlink(link, orig);
            }
            return true;
        }
        count += 1;
        bytes += entry.size;
        false
    });
    ledger.save(target)?;
    Ok((count, bytes))
}

struct Pass {
    timestamp: String,
    psi: f64,
    ram: f64,
    under_pressure: bool,
    scanned: usize,
    evicted: i64,
    /// Source, target and size of each file moved.
    moved: Vec<(String, String, i64)>,
}

impl Pass {
    fn bytes(&self) -> i64 {
        self.moved.iter().map(|row| row.2).sum()
    }

    fn json(&self, threshold: f64) -> Json {
        let details = self.moved.iter().map(|(source, target, size)| {
            dict([
                ("source", Json::Str(source.clone())),
                ("target", Json::Str(target.clone())),
                ("size", Json::Int(*size)),
            ])
        });
        dict([
            ("timestamp", Json::Str(self.timestamp.clone())),
            ("memory_psi_some_avg10", Json::Float(self.psi)),
            ("available_ram_ratio", Json::Float(self.ram)),
            ("pressure_threshold_psi", Json::Float(threshold)),
            ("is_under_pressure", Json::Bool(self.under_pressure)),
            ("spill_action_taken", Json::Bool(!self.moved.is_empty())),
            ("files_scanned", Json::Int(self.scanned as i64)),
            ("files_spilled", Json::Int(self.moved.len() as i64)),
            ("bytes_spilled", Json::Int(self.bytes())),
            ("evicted_files", Json::Int(self.evicted)),
            ("spilled_details", Json::List(details.collect())),
        ])
    }
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

/// One look at memory pressure, moving files when it is high. Without a readable policy nothing moves.
fn evaluate(o: &Options, policy: impl Fn() -> Outcome<(f64, Vec<String>)>) -> Outcome<Pass> {
    let (psi, ram) = (pressure(o), available_ram(o));
    let mut pass = Pass {
        timestamp: timestamp(),
        psi,
        ram: round4(ram),
        under_pressure: psi >= o.threshold || ram <= MIN_RAM_RATIO,
        scanned: 0,
        evicted: 0,
        moved: Vec::new(),
    };
    if !pass.under_pressure {
        return Ok(pass);
    }
    let mut ledger = Ledger::load(&o.target);
    let (idle, active_trees) = policy()?;
    let idle = o.min_idle.unwrap_or(idle);
    let (mut held, mut held_at) = (open_files(), Instant::now());
    let found = scan(&o.source, o.min_size, idle, &held, &active_trees);
    pass.scanned = found.len();
    let mut used = ledger.total_spilled_bytes;
    for file in found {
        if used + file.size > o.quota {
            continue;
        }
        if held_at.elapsed() > HELD_MAX_AGE {
            (held, held_at) = (open_files(), Instant::now());
        }
        if is_held(Path::new(&file.path), &held) {
            continue;
        }
        fs::create_dir_all(&o.target)?;
        if let Ok((dest, size)) = spill_file(&file.path, &o.target, &mut ledger) {
            used += size;
            pass.moved.push((file.path, dest, size));
        }
    }
    if !pass.moved.is_empty() {
        ledger.save(&o.target)?;
        pass.evicted = ledger.evict(o.quota);
        if pass.evicted > 0 {
            ledger.save(&o.target)?;
        }
    }
    Ok(pass)
}

fn watch(o: &Options) -> Outcome<()> {
    let interval = Duration::try_from_secs_f64(o.interval)?;
    let wait = libc::timespec {
        tv_sec: interval.as_secs().try_into()?,
        tv_nsec: interval.subsec_nanos().into(),
    };
    // SAFETY: a zeroed sigset_t is valid storage for sigemptyset, and no other thread runs.
    // Blocked, an interrupt waits for the pass to finish and is then taken by sigtimedwait.
    let interrupt = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    };
    println!(
        "[mios-tmpfs-spill] Monitoring memory pressure on {} -> {} (interval: {}s, threshold: {}%)...",
        o.source.display(),
        o.target.display(),
        float_repr(o.interval),
        float_repr(o.threshold)
    );
    loop {
        let pass = evaluate(o, || spill_policy(&config()?))?;
        if !pass.moved.is_empty() {
            println!(
                "[{}] Spilled {} files ({} bytes) to NVMe (PSI={}%)",
                pass.timestamp,
                pass.moved.len(),
                pass.bytes(),
                float_repr(pass.psi)
            );
        }
        // SAFETY: both pointers are to live values and the signal details are not asked for.
        if unsafe { libc::sigtimedwait(&interrupt, std::ptr::null_mut(), &wait) } == libc::SIGINT {
            println!("\n[mios-tmpfs-spill] Daemon stopped.");
            return Ok(());
        }
    }
}

fn status(o: &Options) {
    let (psi, ram) = (pressure(o), round4(available_ram(o)));
    let ledger = Ledger::load(&o.target);
    let (count, bytes) = (ledger.spilled_files.len(), ledger.total_spilled_bytes);
    if o.json {
        let report = dict([
            ("psi_some_avg10", Json::Float(psi)),
            ("ram_available_ratio", Json::Float(ram)),
            ("psi_threshold", Json::Float(o.threshold)),
            ("spilled_files_count", Json::Int(count as i64)),
            ("total_spilled_bytes", Json::Int(bytes)),
        ]);
        return println!("{}", report.pretty(2, false, true));
    }
    println!(
        "[mios-tmpfs-spill] Status:\n  PSI some avg10:    {psi:.1}% (threshold: {}%)\n  RAM Available:     {:.1}%\n  Spilled to NVMe:   {count} files ({bytes} bytes)",
        float_repr(o.threshold),
        ram * 100.0
    );
}

fn act(o: &Options) -> Outcome<()> {
    if o.unspill {
        let (count, bytes) = unspill(&o.target)?;
        if o.json {
            println!("{{\"unspill_count\": {count}, \"unspill_bytes\": {bytes}}}");
        } else {
            println!("[mios-tmpfs-spill] Restored {count} files ({bytes} bytes) to tmpfs.");
        }
    } else if o.status {
        status(o);
    } else if o.watch {
        watch(o)?;
    } else {
        let pass = evaluate(o, || spill_policy(&config()?))?;
        let psi = float_repr(pass.psi);
        if o.json {
            println!("{}", pass.json(o.threshold).pretty(2, false, true));
        } else if pass.moved.is_empty() {
            println!("[mios-tmpfs-spill] Memory pressure normal (PSI={psi}%, RAM={:.1}%). No action required.", pass.ram * 100.0);
        } else {
            println!("[mios-tmpfs-spill] Memory pressure detected (PSI={psi}%). Spilled {} files ({} bytes).", pass.moved.len(), pass.bytes());
        }
    }
    Ok(())
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let mut o = match Options::parse(args) {
        Ok(o) if o.help => {
            println!("{HELP}");
            return 0;
        }
        Ok(o) => o,
        Err(error) => {
            eprintln!("usage: mios-tmpfs-spill [options]\nmios-tmpfs-spill: error: {error}");
            return 2;
        }
    };
    // Links and ledger entries must not depend on the working directory.
    let done = absolute(&o.source)
        .and_then(|source| Ok((source, absolute(&o.target)?)))
        .map_err(Into::into)
        .and_then(|dirs| {
            (o.source, o.target) = dirs;
            act(&o)
        });
    if let Err(error) = done {
        eprintln!("mios-tmpfs-spill: {error}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn setup() -> (tempfile::TempDir, Options) {
        let dir = tempfile::tempdir().unwrap();
        let args = ["--mock-psi=75", "--mock-ram-ratio", "0.5"].map(String::from);
        let mut o = Options::parse(&args).unwrap();
        (o.source, o.target) = (dir.path().join("src"), dir.path().join("out"));
        o.min_size = 1000;
        fs::create_dir(&o.source).unwrap();
        (dir, o)
    }

    /// A 4096-byte file last touched `age` seconds ago.
    fn file(o: &Options, name: &str, age: u64) -> PathBuf {
        let path = o.source.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &name.repeat(4096)[..4096]).unwrap();
        let then = SystemTime::now() - Duration::from_secs(age);
        let times = fs::FileTimes::new().set_accessed(then).set_modified(then);
        let handle = fs::File::options().write(true).open(&path).unwrap();
        handle.set_times(times).unwrap();
        path
    }

    fn policy() -> Outcome<(f64, Vec<String>)> {
        Ok((900.0, vec!["BUILDROOT".into(), "*-build-*".into()]))
    }

    #[test]
    fn idle_files_are_linked_out_and_restored() {
        let (_dir, o) = setup();
        let paths = ["b/x.bin", "a/x.bin", "c/x.bin"].map(|name| file(&o, name, 5000));
        fs::set_permissions(&paths[0], fs::Permissions::from_mode(0o640)).unwrap();
        let pass = evaluate(&o, policy).unwrap();
        assert_eq!(
            (pass.scanned, pass.moved.len(), pass.bytes()),
            (3, 3, 12288)
        );
        for (path, text) in paths.iter().zip(["b/x", "a/x", "c/x"]) {
            assert!(path.is_symlink());
            assert!(fs::read_to_string(path).unwrap().starts_with(text));
        }
        assert_eq!(paths[0].metadata().unwrap().mode() & 0o7777, 0o640);
        assert_eq!(Ledger::load(&o.target).total_spilled_bytes, 12288);

        fs::remove_file(&paths[1]).unwrap();
        fs::write(&paths[1], "newer").unwrap();
        assert_eq!(unspill(&o.target).unwrap(), (2, 8192));
        assert!(paths[0].symlink_metadata().unwrap().is_file());
        assert_eq!(evaluate(&o, policy).unwrap().scanned, 0);
        assert_eq!(fs::read_to_string(&paths[1]).unwrap(), "newer");
        assert_eq!(Ledger::load(&o.target).spilled_files.len(), 1);
    }

    #[test]
    fn files_in_use_or_secret_stay() {
        let (_dir, o) = setup();
        let names = [
            "fresh.o",
            "open.o",
            "BUILDROOT/a.so",
            "x-build-1/b.o",
            "agent.KEY",
            "my-token-dir/c.bin",
        ];
        let paths = names.map(|name| file(&o, name, if name == "fresh.o" { 60 } else { 5000 }));
        let _open = fs::File::open(&paths[1]).unwrap();
        assert_eq!(evaluate(&o, policy).unwrap().scanned, 0);
        assert!(!o.target.exists());
        assert!(paths.iter().all(|path| !path.is_symlink()));
    }

    #[test]
    fn no_policy_or_no_pressure_moves_nothing() {
        let (_dir, mut o) = setup();
        let path = file(&o, "a.bin", 5000);
        assert!(evaluate(&o, || Err("unreadable".into())).is_err());
        o.mock_psi = Some(12.0);
        assert!(!evaluate(&o, policy).unwrap().under_pressure);
        assert!(!path.is_symlink());
    }

    #[test]
    fn quota_stops_spilling_and_only_orphans_are_evicted() {
        let (_dir, mut o) = setup();
        let paths = ["1", "2", "3", "4"].map(|name| file(&o, name, 5000));
        o.quota = 13000;
        assert_eq!(evaluate(&o, policy).unwrap().moved.len(), 3);
        let mut ledger = Ledger::load(&o.target);
        assert_eq!(ledger.evict(9000), 0);
        let gone = paths.iter().find(|path| path.is_symlink()).unwrap();
        fs::remove_file(gone).unwrap();
        assert_eq!(ledger.evict(9000), 1);
        assert_eq!(ledger.spilled_files.len(), 2);
        assert_eq!(fs::read_dir(&o.target).unwrap().count(), 3); // two copies and the ledger
        let mut live = paths.iter().filter(|path| *path != gone);
        assert!(live.all(|path| fs::read(path).is_ok()));
    }

    #[test]
    fn a_failed_restore_keeps_the_link_and_the_record() {
        let (_dir, o) = setup();
        let path = file(&o, "a.bin", 5000);
        evaluate(&o, policy).unwrap();
        let mut ledger = Ledger::load(&o.target);
        let entry = ledger.spilled_files.values_mut().next().unwrap();
        entry.orig_path = o.source.join("missing/a.bin").to_str().unwrap().into();
        ledger.save(&o.target).unwrap();
        assert_eq!(unspill(&o.target).unwrap(), (0, 0));
        assert_eq!(Ledger::load(&o.target).spilled_files.len(), 1);
        assert_eq!(fs::read(&path).unwrap().len(), 4096);
    }

    #[test]
    fn an_unreadable_name_does_not_cost_the_other_records() {
        let (_dir, o) = setup();
        fs::create_dir(&o.target).unwrap();
        let entry = |name: &str| format!(r#""{name}": {{"orig_path": "/{name}", "size": 7}}"#);
        let rows = [r"bad\udcff", r"ok\ud83d\udc80", r"c\\ud800"]
            .map(entry)
            .join(",");
        let text = format!(r#"{{"spilled_files": {{{rows}}}, "total_spilled_bytes": 21}}"#);
        fs::write(o.target.join(LEDGER), text).unwrap();
        let ledger = Ledger::load(&o.target);
        assert_eq!(ledger.total_spilled_bytes, 21);
        let names: Vec<_> = ledger.spilled_files.keys().map(String::as_str).collect();
        assert_eq!(names, ["bad\u{fffd}", r"c\ud800", "ok\u{1f480}"]);
    }

    #[test]
    fn bad_arguments_are_refused() {
        for args in [
            &["--target-dir", "--json"][..],
            &["--interval", "x"],
            &["--json=1"],
            &["stray"],
        ] {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            assert!(Options::parse(&args).is_err(), "{args:?}");
        }
        // Python: round(0.03125, 4), round(0.12345, 4)
        assert_eq!((round4(0.03125), round4(0.12345)), (0.0312, 0.1235));
    }

    #[test]
    fn from_test_tmpfs_spill() {
        // Files as (name, seconds idle), extra options, settings, and what leaves, in order.
        let shipped = r#"min_idle_seconds = 900
            active_tree_exclusions = ["operator-*"]"#;
        let open = "min_idle_seconds = 30\nactive_tree_exclusions = []";
        type Row<'a> = (&'a [(&'a str, u64)], &'a str, &'a str, &'a [&'a str]);
        let rows: [Row; 8] = [
            // The least recently used goes first.
            (
                &[("new.o", 10), ("old.o", 500)],
                "--min-idle-seconds 0",
                shipped,
                &["old.o", "new.o"],
            ),
            (&[("small.o", 5000)], "--min-file-size 4097", shipped, &[]),
            // Pressure must pass the threshold.
            (&[("a.o", 5000)], "--psi-threshold 80", shipped, &[]),
            (&[("a.o", 5000)], "--psi-threshold 60", shipped, &["a.o"]),
            // The settings decide what is in use.
            (&[("operator-tree/a.bin", 60)], "", shipped, &[]),
            (&[("operator-tree/a.bin", 5000)], "", shipped, &[]),
            (
                &[("operator-tree/a.bin", 60)],
                "",
                open,
                &["operator-tree/a.bin"],
            ),
            (
                &[
                    ("plain.bin", 5000),
                    ("id_rsa", 5000),
                    ("id_ed25519", 5000),
                    ("ca.crt", 5000),
                    ("tls.pem", 5000),
                    ("token.jwt", 5000),
                    ("db_password.txt", 5000),
                    ("app.secret", 5000),
                    ("ssh-agent.1234", 5000),
                    ("gpg-agent.socket", 5000),
                    ("daemon.sock", 5000),
                    ("systemd.lock", 5000),
                ],
                "",
                shipped,
                &["plain.bin"],
            ),
        ];
        for (files, options, settings, expected) in rows {
            let (_dir, base) = setup();
            let args = format!("--mock-psi 75 --mock-ram-ratio 0.5 --min-file-size 1000 {options}");
            let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
            let o = Options {
                source: base.source.clone(),
                target: base.target.clone(),
                ..Options::parse(&args).unwrap()
            };
            for (name, age) in files {
                file(&o, name, *age);
            }
            let settings = format!("[memory.tmpfs_spill]\n{settings}").parse().unwrap();
            let settings = toml::Value::Table(settings);
            let pass = evaluate(&o, || spill_policy(&settings)).unwrap();
            let left = Ledger::load(&o.target);
            let link = |name: &str| fs::read_link(o.source.join(name)).ok();
            let moved: Vec<_> = pass
                .moved
                .iter()
                .map(|row| {
                    Path::new(&row.0)
                        .strip_prefix(&o.source)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
            assert_eq!(moved, expected, "{files:?} {options}");
            assert_eq!(left.spilled_files.len(), expected.len());
            for (name, _) in files {
                assert_eq!(link(name).is_some(), expected.contains(name), "{name}");
            }
        }
        let missing = toml::Value::Table("[mios]\nname = 'x'".parse().unwrap());
        let error = spill_policy(&missing).unwrap_err().to_string();
        assert!(error.contains("memory.tmpfs_spill"), "{error}");
    }
}
