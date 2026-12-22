// AI-hint: Release-side programs: the image provisioning audit, the read-only release admission, and the single SSOT key reader.
// AI-related: usr/share/mios/mios.toml, Justfile, automation/98-drift-checks.sh, tools/testlib/normalize.sh
use super::support::{self, Check, Ctx};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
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

fn read_ssot_key(args: &[String]) -> i32 {
    let Some(dotted) = args.first() else {
        eprintln!("usage: read-ssot-key.py <dotted.key>");
        return 2;
    };
    let root = ["MIOS_DRIFT_ROOT", "MIOS_ROOT"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("."), PathBuf::from);
    let data = match support::ssot(&root) {
        Ok(data) => data,
        Err(why) => {
            eprintln!("{why}");
            return 1;
        }
    };
    match scalar(&data, dotted) {
        Ok(value) => {
            println!("{value}");
            0
        }
        Err(why) => {
            eprintln!("{why}");
            9
        }
    }
}

const GIB: i128 = 1 << 30;
const UNREADABLE: &str = "unreadable build storage, SSOT or evidence";
const USAGE: &str =
    "usage: check-release-readiness.py [-h] [--backing-store BACKING_STORE] evidence hosts [hosts ...]";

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
    let mut child = Command::new(program)
        .args(rest)
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| refused())?;
    let mut pipe = child.stdout.take().ok_or_else(refused)?;
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = pipe.read_to_end(&mut bytes).map(|_| bytes);
        // The receiver is gone once the command has timed out.
        let _ = sender.send(read);
    });
    let Ok(Ok(bytes)) = output.recv_timeout(Duration::from_secs(25)) else {
        // Already refusing; a child that is gone needs no kill.
        let _ = child.kill();
        let _ = child.wait();
        return Err(refused());
    };
    if !child.wait().is_ok_and(|status| status.success()) {
        return Err(refused());
    }
    let text = String::from_utf8(bytes).map_err(unreadable)?;
    Ok(text.trim().to_owned())
}

fn release_revision(root: &Path) -> Result<String, String> {
    if !root.join(".git").is_dir() {
        return Err("build from a full MiOS clone, not a linked worktree".into());
    }
    let canonical = Regex::new(
        r"(?i)^(?:https://github\.com/|git@github\.com:|ssh://git@github\.com/)mios-developer/mios(?:\.git)?/?$",
    )
    .map_err(|e| e.to_string())?;
    if !canonical.is_match(&command(root, &["git", "remote", "get-url", "origin"])?) {
        return Err("origin is not the canonical MiOS repository".into());
    }
    let head = command(root, &["git", "rev-parse", "--verify", "HEAD^{commit}"])?;
    let remote = command(
        root,
        &[
            "git",
            "ls-remote",
            "--exit-code",
            "origin",
            "refs/heads/main",
        ],
    )?;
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
    if !command(root, &status)?.is_empty() {
        return Err(
            "worktree is dirty; preserve and review its changes, do not reset or clean it".into(),
        );
    }
    // Sparse checkout and assume-unchanged can hide missing or modified build inputs.
    let indexed = command(root, &["git", "ls-files", "-v", "-z"])?;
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
fn check_backing_volume(root: &Path, kernel: &str, store: Option<&Path>) -> Result<(), String> {
    if !kernel.to_lowercase().contains("microsoft") {
        return Ok(());
    }
    let store =
        store.ok_or("WSL requires --backing-store on the Windows volume holding the build VHDX")?;
    let path = store.to_str().ok_or(UNREADABLE)?;
    let on_guest = || {
        let devices = command(root, &["stat", "-L", "-c", "%d", "--", path, "/"])?;
        let (volume, guest) = devices.split_once('\n').ok_or(UNREADABLE)?;
        Ok::<bool, String>(volume == guest)
    };
    if !store.is_absolute() || on_guest()? {
        return Err("WSL backing-store path must be on the mounted Windows host volume, not inside the guest".into());
    }
    Ok(())
}

fn check_headroom(root: &Path, backing_store: Option<&Path>) -> Result<(), String> {
    let ssot = support::ssot(root).map_err(unreadable)?;
    let floor = match support::at(&ssot, "preflight.build.min_disk_free_gb") {
        None => return Err(UNREADABLE.into()),
        Some(value) => value
            .as_integer()
            .filter(|n| *n >= 1)
            .ok_or("invalid SSOT build disk floor")?,
    };
    let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").map_err(unreadable)?;
    check_backing_volume(root, &kernel, backing_store)?;
    let env = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    if env("CONTAINER_HOST").is_some() || env("CONTAINER_CONNECTION").is_some() {
        return Err("select the local Podman builder, not a remote connection".into());
    }
    let store = command(root, &["podman", "info", "--format", "{{json .Store}}"])?;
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
        ("Podman graph root", graph),
        ("Podman temporary files", temp),
    ];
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
        }
    }
    disks.extend(backing_store.map(|p| ("backing host volume", p.to_owned())));
    for (label, disk) in disks {
        check_free(root, label, &disk, floor)?;
    }
    Ok(())
}

fn check_free(root: &Path, label: &str, disk: &Path, floor: i64) -> Result<(), String> {
    if !disk.is_absolute() || !disk.is_dir() {
        return Err(format!("{label} is not an accessible absolute directory"));
    }
    let disk = disk.to_str().ok_or(UNREADABLE)?;
    // Blocks free to an unprivileged user, and the size of one.
    let usage = command(root, &["stat", "-f", "-c", "%a %S", "--", disk])?;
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
fn instant(text: &str) -> Option<i64> {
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
fn admit(evidence: &str, hosts: &[String], backing: Option<&Path>) -> Result<String, String> {
    let required: BTreeSet<&str> = hosts.iter().map(String::as_str).collect();
    if required.len() != hosts.len() || hosts.iter().any(|h| blank(h)) {
        return Err("required host names must be nonempty and unique".into());
    }
    let root = Path::new(".").canonicalize().map_err(unreadable)?;
    let commit = release_revision(&root)?;
    check_headroom(&root, backing)?;
    let data = support::text(Path::new(evidence)).map_err(unreadable)?;
    let data = serde_json::from_str(&data).map_err(unreadable)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(unreadable)?;
    let now = i64::try_from(now.as_micros()).map_err(unreadable)?;
    check_evidence(&data, &commit, &required, now)?;
    Ok(commit)
}

/// Checks the release inputs of the clone in the current directory without cleaning, building,
/// deploying or creating evidence.
fn release_readiness(args: &[String]) -> i32 {
    let usage = |why: &str| {
        eprintln!("{USAGE}\ncheck-release-readiness.py: error: {why}");
        2
    };
    let mut backing = std::env::var_os("MIOS_RELEASE_BACKING_STORE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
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
        } else if flag.len() > 2 && "--backing-store".starts_with(flag) {
            hosts_closed = positional.len() > 1;
            let next = || {
                args.next()
                    .map(String::as_str)
                    .filter(|v| !v.starts_with('-'))
            };
            let Some(value) = inline.or_else(next) else {
                return usage("argument --backing-store: expected one argument");
            };
            backing = Some(value.into());
        } else {
            return usage(&format!("unrecognized arguments: {arg}"));
        }
    }
    let Some((evidence, hosts)) = positional.split_first().filter(|(_, h)| !h.is_empty()) else {
        return usage("the following arguments are required: evidence, hosts");
    };
    match admit(evidence, hosts, backing.as_deref()) {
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

    fn audit(ssot: &str) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(support::SSOT);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, ssot).unwrap();
        provisioning(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        })
    }

    #[test]
    fn the_audit_names_each_bad_item_and_passes_a_good_tree() {
        let good = audit("[meta]\nmios_version = \"1.2.3-rc.1+b\"\n[branding]\nliving_wallpaper = true\n[build.bake]\nrunner_disk_budget_gb = 40\n");
        assert!(good.findings.is_empty() && good.cannot_run.is_none());
        assert_eq!(good.notes[1], "[OK] Living Wallpaper Enabled: True");
        let bad = audit(
            "[meta]\nmios_version = \"1.02.3\"\n[build.bake]\nrunner_disk_budget_gb = true\n",
        );
        assert_eq!(
            bad.findings,
            [
                "[FAIL] SSOT Version: [meta].mios_version must be a SemVer string, got '1.02.3'",
                "[FAIL] Living Wallpaper Enabled: [branding].living_wallpaper is absent",
                "[FAIL] Bake Runner Disk Budget (GB): [build.bake].runner_disk_budget_gb must be a positive integer, got True",
            ]
        );
        assert!(audit("[meta").cannot_run.is_some());
    }

    #[test]
    fn only_a_present_scalar_is_printed() {
        let data = "[a]\nb = \"x y\"\nc = true\nd = [1]\n"
            .parse::<toml::Table>()
            .unwrap()
            .into();
        assert_eq!(scalar(&data, "a.b"), Ok("x y".into()));
        assert_eq!(scalar(&data, "a.c"), Ok("True".into()));
        assert_eq!(scalar(&data, "a.b.c"), Err("SSOT key absent: a.b.c".into()));
        assert_eq!(
            scalar(&data, "a.d"),
            Err("SSOT key a.d is a list, not a scalar".into())
        );
        assert_eq!(
            scalar(&data, "a"),
            Err("SSOT key a is a dict, not a scalar".into())
        );
    }

    #[test]
    fn timestamps_are_instants_and_need_a_zone() {
        let at = 1_797_789_300_000_000;
        for (text, micros) in [
            ("2026-12-20T17:55:00Z", at),
            ("20261220 1755Z", at),
            ("2026-12-20 17:55:00 +0000", at),
            ("2026-12-20T17:55:00,25+00:00", at + 250_000),
            ("2026-12-20T17:55:00.1234567-08", 1_797_818_100_123_456),
            ("2024-02-29T00:00Z", 1_709_164_800_000_000),
            ("0001-01-01T00:00Z", -62_135_596_800_000_000),
        ] {
            assert_eq!(instant(text), Some(micros), "{text}");
        }
        for text in [
            "2026-12-20T17:55:00",
            "2026-12-20",
            "2026-1220T17:55Z",
            "2026-12-20T17:5500Z",
            "2026-12-20T24:00Z",
            "2026-12-20T17:55:00+24:00",
            "2100-02-29T00:00Z",
            "2026-00-10T00:00Z",
            "0000-01-01T00:00Z",
        ] {
            assert_eq!(instant(text), None, "{text}");
        }
    }

    #[test]
    fn evidence_must_be_fresh_and_cover_this_revision_on_every_host() {
        let commit = "a".repeat(40);
        let row = json!({"status": "verified", "running_revision": commit,
            "checked_at": "2026-12-20T17:45:00Z", "evidence_ref": "fixture"});
        let good = json!({"source_commit": commit, "required_work_committed": true,
            "reviewed_by": "reviewer", "reviewed_at": "2026-12-20T17:55:00Z",
            "expires_at": "2026-12-20T18:30:00Z", "live": {"one": row, "two": row}});
        let hosts = BTreeSet::from(["one", "two"]);
        let now = instant("2026-12-20T18:00:00Z").unwrap();
        let verdict = |data: &Value| check_evidence(data, &commit, &hosts, now);
        assert_eq!(verdict(&good), Ok(()));
        for (pointer, value, why) in [
            ("/required_work_committed", json!(1), "evidence must identify this main commit, reviewer and completed required source work"),
            ("/expires_at", json!("2026-12-20T18:00:00Z"), "evidence review is future-dated or expired"),
            ("/reviewed_at", json!("2026-12-20T18:01:00Z"), "evidence review is future-dated or expired"),
            ("/reviewed_at", json!(5), "evidence timestamps must be ISO 8601 with a time zone"),
            ("/live", json!({"one": row}), "evidence must cover exactly the required live hosts"),
            ("/live/two/evidence_ref", json!(" \u{1c}"), "two: no reviewed live verification for this revision"),
            ("/live/one/checked_at", json!("2026-12-20T17:56:00Z"), "one: the recorded verification happened after review"),
        ] {
            let mut bad = good.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert_eq!(verdict(&bad), Err(why.into()), "{pointer}");
        }
        assert!(verdict(&json!([])).is_err());
    }

    #[test]
    fn a_backing_store_is_needed_only_under_wsl_and_off_the_guest_disk() {
        let root = Path::new("/");
        let wsl = |store: Option<&str>| {
            check_backing_volume(root, "6.6-Microsoft-standard-WSL2", store.map(Path::new))
        };
        let inside = "WSL backing-store path must be on the mounted Windows host volume, not inside the guest";
        assert_eq!(check_backing_volume(root, "6.6.fc", None), Ok(()));
        assert_eq!(wsl(Some("/proc")), Ok(()));
        assert_eq!(wsl(Some("proc")), Err(inside.into()));
        assert_eq!(wsl(Some("/")), Err(inside.into()));
        assert_eq!(
            wsl(None),
            Err("WSL requires --backing-store on the Windows volume holding the build VHDX".into())
        );
    }

    #[test]
    fn a_disk_below_the_floor_or_out_of_reach_is_refused() {
        let root = Path::new("/");
        let free = |disk: &str, floor| check_free(root, "disk", Path::new(disk), floor);
        assert_eq!(free("/", 0), Ok(()));
        let low = free("/", i64::MAX).unwrap_err();
        assert!(low.contains("GiB free, below the"), "{low}");
        for gone in ["tmp", "/no/such/directory"] {
            let why = "disk is not an accessible absolute directory";
            assert_eq!(free(gone, 0), Err(why.into()));
        }
    }

    #[test]
    fn a_linked_worktree_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(
            release_revision(tmp.path()),
            Err("build from a full MiOS clone, not a linked worktree".into())
        );
    }

    #[test]
    fn a_failing_command_is_named_without_its_output() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            command(tmp.path(), &["ls", "missing", "x"]),
            Err("could not verify ls missing".into())
        );
    }
}
