// AI-hint: Release-side programs: the image provisioning audit, the read-only release admission, and the single SSOT key reader.
// AI-related: usr/share/mios/mios.toml, Justfile, automation/98-drift-checks.sh, tools/testlib/normalize.sh
use super::support::{self, Check, Ctx};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const CHECKS: &[super::Named] = &[("audit-image-provisioning", provisioning)];
pub const TOOLS: &[super::Tool] = &[
    ("check-release-readiness.py", release_readiness),
    ("read-ssot-key.py", read_ssot_key),
];

/// `str()` of an SSOT value.
fn shown(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => s.clone(),
        other => support::repr(other),
    }
}

/// SemVer 2.0.0, plus the final newline the audit has always let through.
fn is_semver(value: &toml::Value) -> bool {
    let semver = Regex::new(
        r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?\n?$",
    );
    let text = value.as_str();
    semver.is_ok_and(|re| text.is_some_and(|t| re.is_match(t)))
}

/// Table, key, label, what the value must be, and the test for it.
type Item = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    fn(&toml::Value) -> bool,
);

const ITEMS: [Item; 3] = [
    (
        "meta",
        "mios_version",
        "SSOT Version",
        "a SemVer string",
        is_semver,
    ),
    (
        "branding",
        "living_wallpaper",
        "Living Wallpaper Enabled",
        "a TOML boolean",
        toml::Value::is_bool,
    ),
    (
        "build.bake",
        "runner_disk_budget_gb",
        "Bake Runner Disk Budget (GB)",
        "a positive integer",
        |v| v.as_integer().is_some_and(|n| n > 0),
    ),
];

fn provisioning(ctx: &Ctx) -> Check {
    let path = ctx.root.join(support::SSOT);
    if !path.exists() {
        return Check::cannot_run(format!("mios.toml SSOT not found at {}", path.display()));
    }
    let data = match support::toml_file(&path) {
        Ok(data) => data,
        Err(why) => return Check::cannot_run(why),
    };
    let mut check = Check::pass("Audit report PASS.");
    for (table, key, label, expected, valid) in ITEMS {
        let problem = match support::at(&data, &format!("{table}.{key}")) {
            None => "is absent".to_owned(),
            Some(value) if valid(value) => {
                check.notes.push(format!("[OK] {label}: {}", shown(value)));
                continue;
            }
            Some(value) => format!("must be {expected}, got {}", support::repr(value)),
        };
        check
            .findings
            .push(format!("[FAIL] {label}: [{table}].{key} {problem}"));
    }
    check
}

/// The scalar at `dotted`, or why there is none to print.
fn scalar(data: &toml::Value, dotted: &str) -> Result<String, String> {
    let kind = match support::at(data, dotted) {
        None => return Err(format!("SSOT key absent: {dotted}")),
        Some(toml::Value::Table(_)) => "dict",
        Some(toml::Value::Array(_)) => "list",
        Some(value) => return Ok(shown(value)),
    };
    Err(format!("SSOT key {dotted} is a {kind}, not a scalar"))
}

/// The value to print, or the exit status and why there is none.
fn read_key(root: &Path, args: &[String]) -> Result<String, (i32, String)> {
    let dotted = args
        .first()
        .ok_or((2, "usage: read-ssot-key.py <dotted.key>".to_owned()))?;
    let data = support::ssot(root).map_err(|why| (1, why))?;
    scalar(&data, dotted).map_err(|why| (9, why))
}

fn read_ssot_key(args: &[String]) -> i32 {
    let root = ["MIOS_DRIFT_ROOT", "MIOS_ROOT"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    match read_key(&root, args) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err((status, why)) => {
            eprintln!("{why}");
            status
        }
    }
}

const GIB: i128 = 1 << 30;
const UNREADABLE: &str = "unreadable build storage, SSOT or evidence";
const USAGE: &str =
    "usage: check-release-readiness.py [-h] [--backing-store BACKING_STORE] [--remote-build-mount REMOTE_BUILD_MOUNT] [--remote-build-fs-uuid REMOTE_BUILD_FS_UUID] evidence hosts [hosts ...]";

fn unreadable<E>(_: E) -> String {
    UNREADABLE.to_owned()
}

/// Stripped stdout of a successful command. Its stderr may hold an authenticated remote URL, so
/// it is never shown.
fn command(root: &Path, args: &[&str]) -> Result<String, String> {
    let refused = || {
        let name: Vec<_> = args.iter().take(2).copied().collect();
        format!("could not verify {}", name.join(" "))
    };
    let (program, rest) = args.split_first().ok_or_else(refused)?;
    let mut child = Command::new(program);
    child
        .args(rest)
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    let (status, bytes) =
        stdout_within(&mut child, Duration::from_secs(25)).map_err(|_| refused())?;
    if !status.success() {
        return Err(refused());
    }
    let text = String::from_utf8(bytes).map_err(unreadable)?;
    Ok(text.trim().to_owned())
}

/// How a command ended and what it printed; one still printing after `limit` is killed, an error.
pub(super) fn stdout_within(
    command: &mut Command,
    limit: Duration,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.read_to_end(&mut bytes).map(|_| bytes);
        // The receiver is gone once the command has timed out.
        let _ = sender.send(read);
    });
    let Ok(Ok(bytes)) = output.recv_timeout(limit) else {
        // Already failing; a child that is gone needs no kill.
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::ErrorKind::TimedOut.into());
    };
    Ok((child.wait()?, bytes))
}

/// Runs a command in the checkout; see `command`.
type Run<'a> = &'a dyn Fn(&[&str]) -> Result<String, String>;

/// What the disk checks ask of the machine they run on.
struct Host<'a> {
    kernel: &'a str,
    env: &'a dyn Fn(&str) -> Option<OsString>,
    run: Run<'a>,
}

fn release_revision(root: &Path, run: Run) -> Result<String, String> {
    if !root.join(".git").is_dir() {
        return Err("build from a full MiOS clone, not a linked worktree".into());
    }
    let canonical = Regex::new(
        r"(?i)^(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)mios-developer/mios(?:\.git)?/?$",
    )
    .map_err(|e| e.to_string())?;
    if !canonical.is_match(&run(&["git", "remote", "get-url", "origin"])?) {
        return Err("origin is not the canonical MiOS repository".into());
    }
    let head = run(&["git", "rev-parse", "--verify", "HEAD^{commit}"])?;
    let remote = run(&[
        "git",
        "ls-remote",
        "--exit-code",
        "origin",
        "refs/heads/main",
    ])?;
    let is_sha = head.len() == 40 && head.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !is_sha || remote != format!("{head}\trefs/heads/main") {
        return Err("checkout HEAD does not match the current upstream main".into());
    }
    let status = [
        "git",
        "status",
        "--porcelain=v1",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    if !run(&status)?.is_empty() {
        return Err(
            "worktree is dirty; preserve and review its changes, do not reset or clean it".into(),
        );
    }
    // Sparse checkout and assume-unchanged can hide missing or modified build inputs.
    let indexed = run(&["git", "ls-files", "-v", "-z"])?;
    if indexed
        .split('\0')
        .any(|entry| entry.starts_with(|c: char| c == 'S' || c.is_lowercase()))
    {
        return Err(
            "index contains skip-worktree or assume-unchanged paths; use an unmodified full clone"
                .into(),
        );
    }
    if root.join(".staged-portal").symlink_metadata().is_ok() {
        return Err(
            "existing .staged-portal blocks the build; inspect it before changing it".into(),
        );
    }
    Ok(head)
}

/// A string the builder may leave out or empty.
fn optional_text(value: &Value) -> Result<Option<&str>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.as_str()).filter(|s| !s.is_empty())),
        _ => Err(UNREADABLE.to_owned()),
    }
}

/// Under WSL the build disk is a file on a Windows volume, whose space only the caller can point to.
fn check_backing_volume(host: &Host, store: Option<&Path>) -> Result<(), String> {
    if !host.kernel.to_lowercase().contains("microsoft") {
        return Ok(());
    }
    let store =
        store.ok_or("WSL requires --backing-store on the Windows volume holding the build VHDX")?;
    let path = store.to_str().ok_or(UNREADABLE)?;
    let on_guest = || {
        let devices = (host.run)(&["stat", "-L", "-c", "%d", "--", path, "/"])?;
        let (volume, guest) = devices.split_once('\n').ok_or(UNREADABLE)?;
        Ok::<bool, String>(volume == guest)
    };
    if !store.is_absolute() || on_guest()? {
        return Err("WSL backing-store path must be on the mounted Windows host volume, not inside the guest".into());
    }
    Ok(())
}

/// Where the caller says the build may write, beyond what Podman reports.
#[derive(Default)]
struct Stores {
    /// Directory on the Windows volume that holds the build disk of WSL.
    backing: Option<PathBuf>,
    /// The mount an opted-in remote builder writes to, and the UUID of its filesystem.
    remote_mount: Option<PathBuf>,
    remote_uuid: Option<String>,
}

/// The five hyphenated groups of a UUID, which may come without hyphens, in braces or as a URN.
fn canonical_uuid(text: &str) -> Option<String> {
    let hex = text.replace("urn:", "").replace("uuid:", "");
    let hex = hex.trim_matches(['{', '}']).replace('-', "");
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let groups = [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ];
    Some(groups.join("-").to_lowercase())
}

/// An opted-in remote builder must never fall back to the guest's root disk.
fn check_remote_mount(
    run: Run,
    stores: &Stores,
    writable: &[(&str, PathBuf)],
) -> Result<(), String> {
    let (mount, uuid) = match (&stores.remote_mount, &stores.remote_uuid) {
        (None, None) => return Ok(()),
        (Some(mount), Some(uuid)) => (mount, uuid),
        _ => {
            return Err("remote build storage requires both mount path and filesystem UUID".into())
        }
    };
    // Compared as text: `/vault/` and `/vault` are one Path, and findmnt prints the second.
    let at = mount.to_str().ok_or(UNREADABLE)?.trim_end_matches('/');
    let canonical = mount.canonicalize().is_ok_and(|real| real == *mount);
    if !mount.is_absolute() || !mount.is_dir() || !canonical {
        return Err("remote build mount must be an existing canonical absolute directory".into());
    }
    let expected = canonical_uuid(uuid).ok_or("remote build filesystem UUID is invalid")?;
    let verify = |path: &Path, selector: &str| -> Result<(), String> {
        let shown = path.display();
        let asked = [
            "findmnt",
            "--json",
            selector,
            path.to_str().ok_or(UNREADABLE)?,
            "--output",
            "TARGET,FSTYPE,UUID,OPTIONS",
        ];
        let data = run(&asked)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .filter(Value::is_object)
            .ok_or_else(|| format!("remote build mount is not verifiable: {shown}"))?;
        let row = match data["filesystems"].as_array().map(Vec::as_slice) {
            Some([row]) if row.is_object() => row,
            _ => {
                return Err(format!(
                    "remote build mount is not unambiguously mounted: {shown}"
                ))
            }
        };
        let text = |key: &str| row[key].as_str().unwrap_or_default();
        if text("target").trim_end_matches('/') != at
            || !matches!(text("fstype"), "ext4" | "xfs")
            || text("uuid").to_lowercase() != expected
            || !text("options").split(',').any(|option| option == "rw")
        {
            return Err(format!(
                "remote build storage has wrong mount, filesystem UUID or access: {shown}"
            ));
        }
        Ok(())
    };
    // --mountpoint requires the named mount itself; --target alone could return the guest root
    // after a disconnected mount silently exposes the directory.
    verify(mount, "--mountpoint")?;
    for (label, path) in writable {
        if !path.is_absolute() || !path.is_dir() {
            return Err(format!("{label} is not an accessible absolute directory"));
        }
        let path = path.canonicalize().map_err(unreadable)?;
        if !path.starts_with(mount) {
            return Err(format!(
                "{label} is outside the configured remote build mount"
            ));
        }
        verify(&path, "--target")?;
    }
    Ok(())
}

fn check_headroom(root: &Path, stores: &Stores, host: &Host) -> Result<(), String> {
    let ssot = support::ssot(root).map_err(unreadable)?;
    let floor = match support::at(&ssot, "preflight.build.min_disk_free_gb") {
        None => return Err(UNREADABLE.into()),
        Some(value) => value
            .as_integer()
            .filter(|n| *n >= 1)
            .ok_or("invalid SSOT build disk floor")?,
    };
    check_backing_volume(host, stores.backing.as_deref())?;
    let env = |name| (host.env)(name).filter(|v| !v.is_empty());
    if env("CONTAINER_HOST").is_some() || env("CONTAINER_CONNECTION").is_some() {
        return Err("select the local Podman builder, not a remote connection".into());
    }
    let store = (host.run)(&["podman", "info", "--format", "{{json .Store}}"])?;
    let store: Value = serde_json::from_str(&store).map_err(unreadable)?;
    let graph = store["graphRoot"]
        .as_str()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("Podman did not report an absolute local graph root")?;
    // "storage" means a temporary directory under graphRoot, not its own disk.
    let temp = match optional_text(&store["imageCopyTmpDir"])? {
        Some("storage") => graph.clone(),
        Some(dir) => dir.into(),
        None => env("TMPDIR").map_or_else(|| "/var/tmp".into(), PathBuf::from),
    };
    let mut disks = vec![
        ("checkout", root.to_owned()),
        ("Podman graph root", graph.clone()),
        ("Podman temporary files", temp),
    ];
    let mut writable = vec![("Podman graph root", graph)];
    // Store.imageStore reports image counts. Writable image-store paths are in graphOptions;
    // additionalImageStores are read-only and not build destinations.
    let options = &store["graphOptions"];
    if !(options.is_object() || options.is_null()) {
        return Err(UNREADABLE.into());
    }
    for (label, option) in [
        ("Podman imagestore", "imagestore"),
        ("Podman overlay.imagestore", "overlay.imagestore"),
    ] {
        if let Some(dir) = optional_text(&options[option])? {
            disks.push((label, dir.into()));
            writable.push((label, dir.into()));
        }
    }
    check_remote_mount(host.run, stores, &writable)?;
    let backing = stores.backing.clone();
    disks.extend(backing.map(|p| ("backing host volume", p)));
    for (label, disk) in disks {
        check_free(host.run, label, &disk, floor)?;
    }
    Ok(())
}

fn check_free(run: Run, label: &str, disk: &Path, floor: i64) -> Result<(), String> {
    if !disk.is_absolute() || !disk.is_dir() {
        return Err(format!("{label} is not an accessible absolute directory"));
    }
    let disk = disk.to_str().ok_or(UNREADABLE)?;
    // Blocks free to an unprivileged user, and the size of one.
    let usage = run(&["stat", "-f", "-c", "%a %S", "--", disk])?;
    let (blocks, size) = usage.split_once(' ').ok_or(UNREADABLE)?;
    let blocks: i128 = blocks.parse().map_err(unreadable)?;
    let free = blocks * size.parse::<i128>().map_err(unreadable)?;
    let gib = free as f64 / GIB as f64;
    if free < i128::from(floor) * GIB {
        return Err(format!(
            "{label}: {gib:.1} GiB free, below the {floor} GiB working floor"
        ));
    }
    println!("[release-prep] {label}: {gib:.1} GiB free (floor {floor} GiB)");
    Ok(())
}

/// Hours, minutes, seconds and microseconds of `HH[:MM[:SS]][.ffffff]`, with or without the colons; ranges are the caller's.
fn clock(text: &str) -> Option<[i64; 4]> {
    let re =
        Regex::new(r"^([0-9]{2})(?:(:?)([0-9]{2})(?:(:?)([0-9]{2}))?)?(?:[.,]([0-9]+))?$").ok()?;
    let caps = re.captures(text)?;
    let part = |i| caps.get(i).map_or("", |m| m.as_str());
    if caps.get(4).is_some() && part(2) != part(4) {
        return None;
    }
    let number = |i| part(i).parse().unwrap_or(0);
    let micros = format!("{:0<6.6}", part(6)).parse().ok()?;
    Some([number(1), number(3), number(5), micros])
}

/// Microseconds since the epoch of an ISO 8601 calendar date and time that names its zone.
pub(super) fn instant(text: &str) -> Option<i64> {
    let re = Regex::new(
        r"^([0-9]{4})(-?)([0-9]{2})(-?)([0-9]{2})(?s:.)([0-9:.,]+) ?(?:Z|([+-])([0-9:.,]+))$",
    )
    .ok()?;
    let caps = re.captures(text)?;
    let number = |i: usize| caps[i].parse::<i64>().ok();
    let (year, month, day) = (number(1)?, number(3)?, number(5)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let february = if leap { 29 } else { 28 };
    let months = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let index = usize::try_from(month - 1).ok()?;
    if caps[2] != caps[4] || year < 1 || !(1..=*months.get(index)?).contains(&day) {
        return None;
    }
    let time = clock(&caps[6])?;
    if time[0] > 23 || time[1] > 59 || time[2] > 59 {
        return None;
    }
    let micros = |[h, m, s, us]: [i64; 4]| (h * 3600 + m * 60 + s) * 1_000_000 + us;
    let offset = match caps.get(8) {
        Some(zone) => micros(clock(zone.as_str())?),
        None => 0,
    };
    const DAY: i64 = 86_400_000_000;
    if offset >= DAY {
        return None;
    }
    let offset = if caps.get(7).is_some_and(|s| s.as_str() == "-") {
        -offset
    } else {
        offset
    };
    let past = year - 1;
    let days =
        past * 365 + past / 4 - past / 100 + past / 400 + months[..index].iter().sum::<i64>() + day;
    // 719163 is the ordinal of 1970-01-01, counting 0001-01-01 as 1.
    Some((days - 719_163) * DAY + micros(time) - offset)
}

/// Microseconds since the epoch.
pub(super) fn now_micros() -> Result<i64, String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.map_err(|e| e.to_string())?.as_micros();
    i64::try_from(now).map_err(|e| e.to_string())
}

/// The second of `micros` as `instant` reads it back: `YYYY-MM-DDTHH:MM:SSZ`.
pub(super) fn utc(micros: i64) -> String {
    let seconds = micros.div_euclid(1_000_000);
    let (days, time) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Years that begin in March put the leap day last; 719468 days separate 0000-03-01 from 1970.
    let days = days + 719_468;
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let march = (5 * day + 2) / 153;
    let month = if march < 10 { march + 3 } else { march - 9 };
    let year = era * 400 + year + i64::from(month < 3);
    format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}Z",
        day - (153 * march + 2) / 5 + 1,
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

fn timestamp(value: &Value) -> Result<i64, String> {
    value
        .as_str()
        .and_then(instant)
        .ok_or_else(|| "evidence timestamps must be ISO 8601 with a time zone".into())
}

/// `not s.strip()`: Python also strips the four ASCII separators.
fn blank(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}

fn has_text(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !blank(s))
}

fn check_evidence(
    data: &Value,
    commit: &str,
    hosts: &BTreeSet<&str>,
    now: i64,
) -> Result<(), String> {
    if data["source_commit"] != commit
        || data["required_work_committed"] != true
        || !has_text(&data["reviewed_by"])
    {
        return Err(
            "evidence must identify this main commit, reviewer and completed required source work"
                .into(),
        );
    }
    let approved = timestamp(&data["reviewed_at"])?;
    let expires = timestamp(&data["expires_at"])?;
    if !(approved <= now && now < expires) {
        return Err("evidence review is future-dated or expired".into());
    }
    let live = &data["live"];
    let covered = live
        .as_object()
        .is_some_and(|rows| rows.keys().map(String::as_str).collect::<BTreeSet<_>>() == *hosts);
    if !covered {
        return Err("evidence must cover exactly the required live hosts".into());
    }
    for host in hosts {
        let row = &live[*host];
        if row["status"] != "verified"
            || row["running_revision"] != commit
            || !has_text(&row["evidence_ref"])
        {
            return Err(format!(
                "{host}: no reviewed live verification for this revision"
            ));
        }
        if timestamp(&row["checked_at"])? > approved {
            return Err(format!(
                "{host}: the recorded verification happened after review"
            ));
        }
    }
    Ok(())
}

/// The commit release inputs were checked for, or why release is refused.
fn admit(evidence: &str, hosts: &[String], stores: &Stores) -> Result<String, String> {
    let required: BTreeSet<&str> = hosts.iter().map(String::as_str).collect();
    if required.len() != hosts.len() || hosts.iter().any(|h| blank(h)) {
        return Err("required host names must be nonempty and unique".into());
    }
    let root = Path::new(".").canonicalize().map_err(unreadable)?;
    let run = |args: &[&str]| command(&root, args);
    let commit = release_revision(&root, &run)?;
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").map_err(unreadable)?;
    let host = Host {
        kernel: &kernel,
        env: &|name| std::env::var_os(name),
        run: &run,
    };
    check_headroom(&root, stores, &host)?;
    let data = support::text(Path::new(evidence)).map_err(unreadable)?;
    let data = serde_json::from_str(&data).map_err(unreadable)?;
    let now = now_micros().map_err(unreadable)?;
    check_evidence(&data, &commit, &required, now)?;
    Ok(commit)
}

/// The option that `flag` names in full or, unlike any other, begins.
fn option(flag: &str) -> Option<&'static str> {
    const OPTIONS: [&str; 3] = [
        "--backing-store",
        "--remote-build-mount",
        "--remote-build-fs-uuid",
    ];
    let mut named = OPTIONS
        .into_iter()
        .filter(|o| flag.len() > 2 && o.starts_with(flag));
    named.next().filter(|_| named.next().is_none())
}

/// Checks the release inputs of the clone in the current directory without cleaning, building,
/// deploying or creating evidence.
fn release_readiness(args: &[String]) -> i32 {
    let usage = |why: &str| {
        eprintln!("{USAGE}\ncheck-release-readiness.py: error: {why}");
        2
    };
    let dir = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let mut stores = Stores {
        backing: dir("MIOS_RELEASE_BACKING_STORE"),
        remote_mount: dir("MIOS_RELEASE_REMOTE_BUILD_MOUNT"),
        remote_uuid: std::env::var_os("MIOS_RELEASE_REMOTE_BUILD_FS_UUID")
            .map(|v| v.to_string_lossy().into_owned()),
    };
    let mut positional: Vec<String> = Vec::new();
    let (mut only_positional, mut hosts_closed) = (false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if only_positional || !arg.starts_with('-') || arg == "-" {
            if hosts_closed {
                return usage(&format!("unrecognized arguments: {arg}"));
            }
            positional.push(arg.clone());
            continue;
        }
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value)),
            None => (arg.as_str(), None),
        };
        if arg == "--" {
            only_positional = true;
        } else if arg == "-h" || arg == "--help" {
            println!("{USAGE}\n\nCheck release inputs without cleaning, building, deploying or creating evidence.");
            return 0;
        } else if let Some(option) = option(flag) {
            hosts_closed = positional.len() > 1;
            let next = || {
                args.next()
                    .map(String::as_str)
                    .filter(|v| !v.starts_with('-'))
            };
            let Some(value) = inline.or_else(next) else {
                return usage(&format!("argument {option}: expected one argument"));
            };
            match option {
                "--backing-store" => stores.backing = Some(value.into()),
                "--remote-build-mount" => stores.remote_mount = Some(value.into()),
                _ => stores.remote_uuid = Some(value.to_owned()),
            }
        } else {
            return usage(&format!("unrecognized arguments: {arg}"));
        }
    }
    let Some((evidence, hosts)) = positional.split_first().filter(|(_, h)| !h.is_empty()) else {
        return usage("the following arguments are required: evidence, hosts");
    };
    match admit(evidence, hosts, &stores) {
        Ok(commit) => {
            println!("[release-prep] {commit}: inputs checked against operator-reviewed evidence; no build started");
            0
        }
        Err(why) => {
            eprintln!("[release-prep] refused: {why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    /// Case, outcome, outcome wanted.
    type Row = (String, Result<String, String>, Result<String, String>);

    fn row(case: &str, got: Result<String, String>, want: Result<&str, &str>) -> Row {
        let want = want.map(str::to_owned).map_err(str::to_owned);
        (case.to_owned(), got, want)
    }

    fn assert_rows(rows: Vec<Row>) {
        let wrong = rows.into_iter().filter(|(_, got, want)| got != want);
        let failed: Vec<_> = wrong
            .map(|(case, got, want)| format!("{case}: got {got:?}, want {want:?}"))
            .collect();
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    fn write(root: &Path, file: &str, body: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// The audit's notes, or its findings.
    fn audit(root: &Path) -> Result<String, String> {
        let check = provisioning(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        });
        match check.cannot_run {
            Some(why) => Err(format!("cannot run: {}", why.contains(support::SSOT))),
            None if check.findings.is_empty() => Ok(check.notes.join("\n")),
            None => Err(check.findings.join("\n")),
        }
    }

    #[test]
    fn ssot_reads_and_release_evidence_are_judged_as_written() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let mut rows = Vec::new();

        // The audit: case, text replaced in a good SSOT, replacement, outcome.
        const SSOT: &str = "[meta]\nmios_version = \"1.2.3-rc.1+b\"\n[branding]\nliving_wallpaper = true\n[build.bake]\nrunner_disk_budget_gb = 40\n";
        const VERSION: &str = "\"1.2.3-rc.1+b\"";
        for (case, from, to, want) in [
            ("audit: a good SSOT", "", "", Ok("[OK] SSOT Version: 1.2.3-rc.1+b\n[OK] Living Wallpaper Enabled: True\n[OK] Bake Runner Disk Budget (GB): 40")),
            ("audit: a version in words", VERSION, "\"not-a-version\"", Err("[FAIL] SSOT Version: [meta].mios_version must be a SemVer string, got 'not-a-version'")),
            ("audit: a leading zero", VERSION, "\"1.02.3\"", Err("[FAIL] SSOT Version: [meta].mios_version must be a SemVer string, got '1.02.3'")),
            ("audit: a wallpaper in words", "true", "\"yes\"", Err("[FAIL] Living Wallpaper Enabled: [branding].living_wallpaper must be a TOML boolean, got 'yes'")),
            ("audit: no wallpaper", "living_wallpaper = true", "", Err("[FAIL] Living Wallpaper Enabled: [branding].living_wallpaper is absent")),
            ("audit: a budget of nothing", "40", "0", Err("[FAIL] Bake Runner Disk Budget (GB): [build.bake].runner_disk_budget_gb must be a positive integer, got 0")),
            ("audit: a budget that is a boolean", "40", "true", Err("[FAIL] Bake Runner Disk Budget (GB): [build.bake].runner_disk_budget_gb must be a positive integer, got True")),
            (
                "audit: every item is named",
                SSOT,
                "",
                Err("[FAIL] SSOT Version: [meta].mios_version is absent\n[FAIL] Living Wallpaper Enabled: [branding].living_wallpaper is absent\n[FAIL] Bake Runner Disk Budget (GB): [build.bake].runner_disk_budget_gb is absent"),
            ),
            ("audit: an SSOT that does not parse", "[meta]", "[meta", Err("cannot run: true")),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            assert!(SSOT.contains(from), "{case}");
            write(tmp.path(), support::SSOT, &SSOT.replacen(from, to, 1));
            rows.push(row(case, audit(tmp.path()), want));
        }
        let gone = audit(Path::new("/no/such"));
        rows.push(row("audit: no SSOT", gone, Err("cannot run: true")));
        let real = audit(&shipped).map(|notes| notes.lines().count().to_string());
        rows.push(row("audit: the shipped SSOT", real, Ok("3")));

        // The key reader: case, operand, outcome with the exit status of a refusal.
        let tmp = tempfile::tempdir().unwrap();
        let keys = "[a]\nb = \"x y\"\nc = true\nd = [1]\n";
        write(tmp.path(), support::SSOT, keys);
        let read = |root: &Path, key: Option<&str>| {
            let args: Vec<String> = key.into_iter().map(str::to_owned).collect();
            read_key(root, &args).map_err(|(status, why)| format!("{status}: {why}"))
        };
        for (case, key, want) in [
            ("key: text", Some("a.b"), Ok("x y")),
            ("key: a boolean", Some("a.c"), Ok("True")),
            (
                "key: below a scalar",
                Some("a.b.c"),
                Err("9: SSOT key absent: a.b.c"),
            ),
            ("key: absent", Some("a.z"), Err("9: SSOT key absent: a.z")),
            (
                "key: in an absent table",
                Some("z.b"),
                Err("9: SSOT key absent: z.b"),
            ),
            (
                "key: a list",
                Some("a.d"),
                Err("9: SSOT key a.d is a list, not a scalar"),
            ),
            (
                "key: a table",
                Some("a"),
                Err("9: SSOT key a is a dict, not a scalar"),
            ),
            (
                "key: none given",
                None,
                Err("2: usage: read-ssot-key.py <dotted.key>"),
            ),
        ] {
            rows.push(row(case, read(tmp.path(), key), want));
        }
        rows.push(row(
            "key: no SSOT",
            read(Path::new("/no/such"), Some("a.b")),
            Err("1: /no/such/usr/share/mios/mios.toml: No such file or directory (os error 2)"),
        ));
        let label = read(&shipped, Some("field.repo_partition.label"));
        let label = label.map(|l| (!l.is_empty()).to_string());
        rows.push(row("key: a shipped partition label", label, Ok("true")));

        // Timestamps: text, microseconds since the epoch.
        let at = 1_797_789_300_000_000;
        for (text, micros) in [
            ("2026-12-20T17:55:00Z", Some(at)),
            ("20261220 1755Z", Some(at)),
            ("2026-12-20 17:55:00 +0000", Some(at)),
            ("2026-12-20T17:55:00,25+00:00", Some(at + 250_000)),
            (
                "2026-12-20T17:55:00.1234567-08",
                Some(1_797_818_100_123_456),
            ),
            ("2024-02-29T00:00Z", Some(1_709_164_800_000_000)),
            ("0001-01-01T00:00Z", Some(-62_135_596_800_000_000)),
            ("2026-12-20T17:55:00", None),
            ("2026-12-20", None),
            ("2026-1220T17:55Z", None),
            ("2026-12-20T17:5500Z", None),
            ("2026-12-20T24:00Z", None),
            ("2026-12-20T17:55:00+24:00", None),
            ("2100-02-29T00:00Z", None),
            ("2026-00-10T00:00Z", None),
            ("0000-01-01T00:00Z", None),
        ] {
            let shown = |m: Option<i64>| Ok(format!("{m:?}"));
            rows.push((
                format!("time {text:?}"),
                shown(instant(text)),
                shown(micros),
            ));
        }

        // Evidence: case, what is replaced in good evidence, replacement, refusal.
        const INPUT: &str =
            "evidence must identify this main commit, reviewer and completed required source work";
        const STALE: &str = "evidence review is future-dated or expired";
        const ZONE: &str = "evidence timestamps must be ISO 8601 with a time zone";
        const HOSTS: &str = "evidence must cover exactly the required live hosts";
        const ONE: &str = "one: no reviewed live verification for this revision";
        const TWO: &str = "two: no reviewed live verification for this revision";
        const LATE: &str = "one: the recorded verification happened after review";
        let (commit, other) = ("a".repeat(40), "b".repeat(40));
        let live = json!({"status": "verified", "running_revision": commit,
            "checked_at": "2026-12-20T17:45:00Z", "evidence_ref": "fixture"});
        let good = json!({"source_commit": commit, "required_work_committed": true,
            "reviewed_by": "reviewer", "reviewed_at": "2026-12-20T17:55:00Z",
            "expires_at": "2026-12-20T18:30:00Z", "live": {"one": live, "two": live}});
        let hosts = BTreeSet::from(["one", "two"]);
        let now = instant("2026-12-20T18:00:00Z").unwrap();
        for (case, pointer, value, want) in [
            ("evidence: good", "", good.clone(), Ok("fresh")),
            ("evidence: not an object", "", json!([]), Err(INPUT)),
            (
                "evidence: another commit",
                "/source_commit",
                json!(other),
                Err(INPUT),
            ),
            (
                "evidence: work outstanding",
                "/required_work_committed",
                json!(false),
                Err(INPUT),
            ),
            (
                "evidence: work done in a number",
                "/required_work_committed",
                json!(1),
                Err(INPUT),
            ),
            (
                "evidence: expired",
                "/expires_at",
                json!("2026-12-20T17:59:00Z"),
                Err(STALE),
            ),
            (
                "evidence: expires now",
                "/expires_at",
                json!("2026-12-20T18:00:00Z"),
                Err(STALE),
            ),
            (
                "evidence: reviewed in the future",
                "/reviewed_at",
                json!("2026-12-20T18:01:00Z"),
                Err(STALE),
            ),
            (
                "evidence: a review time in a number",
                "/reviewed_at",
                json!(5),
                Err(ZONE),
            ),
            (
                "evidence: a host missing",
                "/live",
                json!({"one": live}),
                Err(HOSTS),
            ),
            (
                "evidence: a host too many",
                "/live",
                json!({"one": live, "two": live, "three": live}),
                Err(HOSTS),
            ),
            (
                "evidence: a host on another commit",
                "/live/one/running_revision",
                json!(other),
                Err(ONE),
            ),
            (
                "evidence: a host that failed",
                "/live/one/status",
                json!("failed"),
                Err(ONE),
            ),
            (
                "evidence: no reference",
                "/live/one/evidence_ref",
                json!(""),
                Err(ONE),
            ),
            (
                "evidence: a blank reference",
                "/live/two/evidence_ref",
                json!(" \u{1c}"),
                Err(TWO),
            ),
            (
                "evidence: checked after review",
                "/live/one/checked_at",
                json!("2026-12-20T17:56:00Z"),
                Err(LATE),
            ),
            (
                "evidence: checked in the future",
                "/live/one/checked_at",
                json!("2026-12-20T18:01:00Z"),
                Err(LATE),
            ),
        ] {
            let mut data = good.clone();
            *data.pointer_mut(pointer).unwrap() = value;
            let got = check_evidence(&data, &commit, &hosts, now);
            rows.push(row(case, got.map(|()| "fresh".to_owned()), want));
        }
        for (case, hosts) in [
            ("hosts: one named twice", ["one", "one"]),
            ("hosts: a blank name", ["one", " "]),
        ] {
            let got = admit(
                "evidence.json",
                &hosts.map(str::to_owned),
                &Stores::default(),
            );
            let want = "required host names must be nonempty and unique";
            rows.push(row(case, got, Err(want)));
        }
        assert_rows(rows);
    }

    #[test]
    fn a_stale_clone_or_a_full_disk_is_refused() {
        let mut rows = Vec::new();
        let asked = RefCell::new(Vec::<String>::new());
        /// The outcome, and how many commands it took.
        fn counted<T>(got: Result<T, String>, asked: &RefCell<Vec<String>>) -> Result<T, String> {
            got.map_err(|why| format!("{why} ({} asked)", asked.borrow().len()))
        }

        // The clone: case, git subcommand, its reply in place of the good one, outcome.
        const DIRTY: &str =
            "worktree is dirty; preserve and review its changes, do not reset or clean it (4 asked)";
        const HIDDEN: &str = "index contains skip-worktree or assume-unchanged paths; use an unmodified full clone (5 asked)";
        const STAGED: &str =
            "existing .staged-portal blocks the build; inspect it before changing it (5 asked)";
        const LINKED: &str = "build from a full MiOS clone, not a linked worktree (0 asked)";
        const BEHIND: &str = "checkout HEAD does not match the current upstream main (3 asked)";
        const FOREIGN: &str = "origin is not the canonical MiOS repository (1 asked)";
        let commit = "a".repeat(40);
        let elsewhere = format!("{}\trefs/heads/main", "b".repeat(40));
        for (case, verb, reply, want) in [
            ("clone: up to date", "", "", Ok(&*commit)),
            (
                "clone: another origin",
                "remote",
                "https://example.invalid/mios.git",
                Err(FOREIGN),
            ),
            ("clone: behind main", "ls-remote", &*elsewhere, Err(BEHIND)),
            ("clone: no commit", "rev-parse", "HEAD", Err(BEHIND)),
            (
                "clone: an untracked file",
                "status",
                "?? pending-feature",
                Err(DIRTY),
            ),
            (
                "clone: skip-worktree",
                "ls-files",
                "S Containerfile\0",
                Err(HIDDEN),
            ),
            (
                "clone: assume-unchanged",
                "ls-files",
                "h Containerfile\0",
                Err(HIDDEN),
            ),
            ("clone: a staged portal", ".staged-portal", "", Err(STAGED)),
            ("clone: a linked worktree", ".git", "", Err(LINKED)),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            if verb == ".git" {
                write(tmp.path(), verb, "gitdir: elsewhere");
            } else {
                std::fs::create_dir(tmp.path().join(".git")).unwrap();
            }
            if verb == ".staged-portal" {
                std::fs::create_dir(tmp.path().join(verb)).unwrap();
            }
            asked.borrow_mut().clear();
            let git = |args: &[&str]| {
                asked.borrow_mut().push(args.join(" "));
                Ok(match args[1] {
                    asked if asked == verb => reply.to_owned(),
                    "remote" => {
                        concat!("https://github.com/", "MiOS-Developer/MiOS.git").to_owned()
                    }
                    "rev-parse" => commit.clone(),
                    "ls-remote" => format!("{commit}\trefs/heads/main"),
                    "status" => String::new(),
                    "ls-files" => "H Containerfile\0".to_owned(),
                    other => return Err(format!("unexpected {other}")),
                })
            };
            let got = counted(release_revision(tmp.path(), &git), &asked);
            if got.is_ok() {
                let status = asked.borrow()[3].clone();
                rows.push(row(
                    "clone: untracked files are asked for",
                    Ok(status),
                    Ok("git status --porcelain=v1 --untracked-files=all --ignore-submodules=none"),
                ));
            }
            rows.push(row(case, got, want));
        }

        // The disks: case, the one a GiB short, kernel, environment, floor, outcome.
        const REMOTE: &str = "select the local Podman builder, not a remote connection (0 asked)";
        const NO_STORE: &str =
            "WSL requires --backing-store on the Windows volume holding the build VHDX (0 asked)";
        const FEDORA: &str = "6.6.fc";
        const WSL: &str = "6.6-Microsoft-standard-WSL2";
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for dir in ["graph", "tmp", "images", "host"] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        for (case, short, kernel, set, floor, want) in [
            ("disks: every one is measured", "none", FEDORA, "", "20", Ok(". graph tmp images host")),
            ("disks: the checkout is short", ".", FEDORA, "", "20", Err("checkout: 19.0 GiB free, below the 20 GiB working floor (2 asked)")),
            ("disks: the graph root is short", "graph", FEDORA, "", "20", Err("Podman graph root: 19.0 GiB free, below the 20 GiB working floor (3 asked)")),
            ("disks: the temporary files are short", "tmp", FEDORA, "", "20", Err("Podman temporary files: 19.0 GiB free, below the 20 GiB working floor (4 asked)")),
            ("disks: the image store is short", "images", FEDORA, "", "20", Err("Podman imagestore: 19.0 GiB free, below the 20 GiB working floor (5 asked)")),
            ("disks: the host volume is short", "host", FEDORA, "", "20", Err("backing host volume: 19.0 GiB free, below the 20 GiB working floor (6 asked)")),
            ("disks: a remote builder", "none", FEDORA, "CONTAINER_HOST", "20", Err(REMOTE)),
            ("disks: a remote connection", "none", FEDORA, "CONTAINER_CONNECTION", "20", Err(REMOTE)),
            ("disks: a floor of nothing", "none", FEDORA, "", "0", Err("invalid SSOT build disk floor (0 asked)")),
            ("disks: WSL without a host volume", "host", WSL, "", "20", Err(NO_STORE)),
        ] {
            write(root, support::SSOT, &format!("[preflight.build]\nmin_disk_free_gb = {floor}\n"));
            asked.borrow_mut().clear();
            let run = |args: &[&str]| {
                let disk = Path::new(args[args.len() - 1]).strip_prefix(root);
                let disk = disk.map_or("podman".into(), |d| d.to_string_lossy().into_owned());
                let disk = if disk.is_empty() { ".".to_owned() } else { disk };
                asked.borrow_mut().push(disk.clone());
                Ok(if args[0] == "podman" {
                    json!({"graphRoot": root.join("graph"), "imageCopyTmpDir": root.join("tmp"),
                        "imageStore": {"number": 5}, "graphOptions": {"imagestore": root.join("images")}})
                    .to_string()
                } else {
                    format!("{} {GIB}", if disk == short { 19 } else { 20 })
                })
            };
            let host = Host {
                kernel,
                env: &|name| (name == set).then(|| "x".into()),
                run: &run,
            };
            let backing = root.join("host");
            let stores = Stores {
                backing: (kernel != WSL).then_some(backing),
                ..Stores::default()
            };
            let got = counted(check_headroom(root, &stores, &host), &asked);
            let got = got.map(|()| asked.borrow()[1..].join(" "));
            rows.push(row(case, got, want));
        }

        // The remote mount: case, whether each flag is given, how findmnt describes the mount and
        // then a store, the graph root, outcome.
        const UUID: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        const OTHER: &str = "11111111-1111-1111-1111-111111111111";
        const BOTH: &str = "remote build storage requires both mount path and filesystem UUID";
        const WRONG: &str = "remote build storage has wrong mount, filesystem UUID or access: ";
        let vault = root.canonicalize().unwrap().join("vault");
        for dir in ["graph", "images"] {
            std::fs::create_dir_all(vault.join(dir)).unwrap();
        }
        let here = vault.to_str().unwrap().to_owned();
        let up = vault.parent().unwrap().to_str().unwrap().to_owned();
        let nested = format!("{here}/graph");
        let good = [&*here, "ext4", UUID, "rw,relatime"];
        let with = |i: usize, value| {
            let mut row = good;
            row[i] = value;
            row
        };
        let upper = UUID.to_uppercase();
        for (case, mount, uuid, first, later, graph, want) in [
            (
                "remote: every store is on the mount",
                Some(&*here),
                Some(UUID),
                good,
                good,
                "graph",
                Ok("--mountpoint=vault --target=graph --target=images"),
            ),
            (
                "remote: xfs and a UUID in capitals",
                Some(&*here),
                Some(&*upper),
                with(1, "xfs"),
                with(2, &upper),
                "graph",
                Ok("--mountpoint=vault --target=graph --target=images"),
            ),
            (
                "remote: not asked for",
                None,
                None,
                good,
                good,
                "graph",
                Ok(""),
            ),
            (
                "remote: no UUID",
                Some(&*here),
                None,
                good,
                good,
                "graph",
                Err(BOTH.to_owned()),
            ),
            (
                "remote: no mount",
                None,
                Some(UUID),
                good,
                good,
                "graph",
                Err(BOTH.to_owned()),
            ),
            (
                "remote: a UUID in words",
                Some(&*here),
                Some("vault"),
                good,
                good,
                "graph",
                Err("remote build filesystem UUID is invalid".to_owned()),
            ),
            (
                "remote: no such directory",
                Some("/no/such/vault"),
                Some(UUID),
                good,
                good,
                "graph",
                Err(
                    "remote build mount must be an existing canonical absolute directory"
                        .to_owned(),
                ),
            ),
            (
                "remote: not mounted",
                Some(&*here),
                Some(UUID),
                with(0, &up),
                good,
                "graph",
                Err(format!("{WRONG}{here}")),
            ),
            (
                "remote: another filesystem",
                Some(&*here),
                Some(UUID),
                with(2, OTHER),
                good,
                "graph",
                Err(format!("{WRONG}{here}")),
            ),
            (
                "remote: a network share",
                Some(&*here),
                Some(UUID),
                with(1, "cifs"),
                good,
                "graph",
                Err(format!("{WRONG}{here}")),
            ),
            (
                "remote: read-only",
                Some(&*here),
                Some(UUID),
                with(3, "ro,relatime"),
                good,
                "graph",
                Err(format!("{WRONG}{here}")),
            ),
            (
                "remote: another mount below it",
                Some(&*here),
                Some(UUID),
                good,
                with(0, &nested),
                "graph",
                Err(format!("{WRONG}{nested}")),
            ),
            (
                "remote: the graph root is outside",
                Some(&*here),
                Some(UUID),
                good,
                good,
                "..",
                Err("Podman graph root is outside the configured remote build mount".to_owned()),
            ),
            (
                "remote: findmnt fails",
                Some(&*here),
                Some(UUID),
                with(0, "!"),
                good,
                "graph",
                Err(format!("remote build mount is not verifiable: {here}")),
            ),
            (
                "remote: two mounts",
                Some(&*here),
                Some(UUID),
                with(0, "2"),
                good,
                "graph",
                Err(format!(
                    "remote build mount is not unambiguously mounted: {here}"
                )),
            ),
        ] {
            asked.borrow_mut().clear();
            let run = |args: &[&str]| {
                let name = Path::new(args[3]).file_name().unwrap().to_string_lossy();
                asked.borrow_mut().push(format!("{}={name}", args[2]));
                let [target, fstype, uuid, options] = if args[2] == "--mountpoint" {
                    first
                } else {
                    later
                };
                let row =
                    json!({"target": target, "fstype": fstype, "uuid": uuid, "options": options});
                match target {
                    "!" => Err("could not verify findmnt".to_owned()),
                    "2" => Ok(json!({"filesystems": [row, row]}).to_string()),
                    _ => Ok(json!({"filesystems": [row]}).to_string()),
                }
            };
            let stores = Stores {
                backing: None,
                remote_mount: mount.map(PathBuf::from),
                remote_uuid: uuid.map(str::to_owned),
            };
            let writable = [
                ("Podman graph root", vault.join(graph)),
                ("Podman imagestore", vault.join("images")),
            ];
            let got = check_remote_mount(&run, &stores, &writable);
            let got = got.map(|()| asked.borrow().join(" "));
            rows.push((case.to_owned(), got, want.map(str::to_owned)));
        }
        for (flag, want) in [
            ("--b", Some("--backing-store")),
            ("--remote-build-m", Some("--remote-build-mount")),
            ("--remote-build", None),
            ("--", None),
        ] {
            let shown = |o: Option<&str>| Ok(format!("{o:?}"));
            rows.push((format!("option {flag}"), shown(option(flag)), shown(want)));
        }

        // The commands themselves, against this machine.
        let real = |args: &[&str]| command(root, args);
        const INSIDE: &str = "WSL backing-store path must be on the mounted Windows host volume, not inside the guest";
        for (case, kernel, store, want) in [
            ("backing store: not WSL", FEDORA, None, Ok("fine")),
            (
                "backing store: another volume",
                WSL,
                Some("/proc"),
                Ok("fine"),
            ),
            ("backing store: relative", WSL, Some("proc"), Err(INSIDE)),
            (
                "backing store: the guest's own disk",
                WSL,
                Some("/"),
                Err(INSIDE),
            ),
        ] {
            let host = Host {
                kernel,
                env: &|_| None,
                run: &real,
            };
            let got = check_backing_volume(&host, store.map(Path::new));
            rows.push(row(case, got.map(|()| "fine".to_owned()), want));
        }
        const NO_DISK: &str = "disk is not an accessible absolute directory";
        for (case, disk, floor, want) in [
            ("free space: enough", "/", 0, Ok("fine")),
            (
                "free space: too little",
                "/",
                i64::MAX,
                Err("below the 9223372036854775807 GiB working floor"),
            ),
            ("free space: a relative path", "tmp", 0, Err(NO_DISK)),
            (
                "free space: no such directory",
                "/no/such/directory",
                0,
                Err(NO_DISK),
            ),
        ] {
            let got = check_free(&real, "disk", Path::new(disk), floor);
            // How much is free is this machine's business.
            let got = got.map_err(|why| match why.split_once(" GiB free, ") {
                Some((_, rest)) => rest.to_owned(),
                None => why,
            });
            rows.push(row(case, got.map(|()| "fine".to_owned()), want));
        }
        let failing = real(&["ls", "missing", "x"]);
        rows.push(row(
            "command: named without its output",
            failing,
            Err("could not verify ls missing"),
        ));
        assert_rows(rows);
    }
}
