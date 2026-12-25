// AI-hint: In-place LUKS2 encryption, run by hand only: a read-only plan per disk, backup-check, and apply for one disk at a time while [security.luks].in_place_apply is true, after a fresh verified backup and the owner typing the disk's name.
// AI-related: usr/libexec/mios/mios-luks-enroll, usr/share/mios/mios.toml [security.luks]
//! cryptsetup-reencrypt(8): `--encrypt --reduce-device-size 32m` needs the last 32 MiB of the device free, so the
//! file system is made smaller first. `--init-only` with a name opens the new mapping, the mount moves to it, and
//! `--resume-only` finishes online.
use crate::{
    shared::mios_credentials::refuse_broken_layers,
    support::{self, at, Json, Outcome},
};
use serde_json::{json, Value};
use std::{
    collections::{hash_map::RandomState, BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    hash::{BuildHasher, Hasher},
    io::{self, IsTerminal, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-disk-encrypt", main)];

const TTY: &str = "/dev/tty";
const LOCK: &str = "/run/lock/mios-disk-encrypt.lock";
const RECEIPTS: &str = "/var/lib/mios/disk-encrypt/backups";
const ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const MIB: i64 = 1024 * 1024;
/// What `--reduce-device-size 32m` takes.
const TAIL: i64 = 32 * MIB;
/// Bytes per second for the estimate; real disks differ.
const RATE: f64 = 100.0 * MIB as f64;
/// Files compared byte for byte by backup-check.
const SAMPLED_FILES: usize = 64;
/// What cryptsetup and systemd's tools would take as a password instead of asking for it.
const PERSONAL: [&str; 4] = ["PASSWORD", "NEWPASSWORD", "PIN", "NEWPIN"];

const USAGE: &str = "usage: mios-disk-encrypt [-h] {plan,backup-check,apply} ...";
const HELP: &str = "
Plan and apply in-place LUKS2 encryption, one disk at a time.

  plan [--json]                         read-only: every disk and what encrypting it would take
  backup-check --disk DISK --backup BACKUP
                                        verify a backup of a mounted disk against the disk;
                                        BACKUP is the backup's folder, on other media
  apply --disk DISK [--resume]          encrypt one disk, after its backup and your yes (needs
                                        [security.luks].in_place_apply = true); --resume finishes
                                        a disk whose encryption was started
  -h, --help                            show this help message and exit";

/// An environment setting that points the tool at throwaway files or stub programs; empty on a real machine.
fn seam(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

fn rooted(path: &str) -> String {
    seam("MIOS_DISK_ENCRYPT_ROOT") + path
}

fn refuse<T>(why: impl Into<String>) -> Outcome<T> {
    Err(why.into().into())
}

/// An error of the file system says which file it is about.
fn on<T>(path: &Path, result: io::Result<T>) -> Outcome<T> {
    result.map_err(|e| format!("{}: {e}", path.display()).into())
}

/// Never through PATH.
fn program(name: &str) -> Outcome<String> {
    let bin = seam("MIOS_DISK_ENCRYPT_BIN");
    if !bin.is_empty() {
        return Ok(format!("{bin}/{name}"));
    }
    let runs = |path: &String| {
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin"]
        .iter()
        .map(|folder| format!("{folder}/{name}"))
        .find(runs)
        .ok_or_else(|| format!("{name} is not installed").into())
}

/// What the command `words`, ending in `rest`, printed; None when it ran and failed.
fn run(words: &str, rest: &[&str]) -> Outcome<Option<String>> {
    let (name, fixed) = words.split_once(' ').unwrap_or((words, ""));
    let path = program(name)?;
    let argv: Vec<&str> = std::iter::once(path.as_str())
        .chain(fixed.split_whitespace())
        .chain(rest.iter().copied())
        .collect();
    let done = support::run(&argv, Some(b""), Some(Duration::from_secs(120)))
        .map_err(|e| format!("{name}: {e}"))?;
    if done.timed_out {
        return refuse(format!("{name} did not end within 120 s"));
    }
    let out = (done.code == 0).then(|| String::from_utf8(done.stdout));
    Ok(out.transpose()?)
}

/// `run` where any failure means the same.
fn attempt(words: &str, rest: &[&str]) -> Option<String> {
    run(words, rest).ok().flatten()
}

struct Settings {
    max_age_h: i64,
    allowed: bool,
}

/// From the vendor and host tiers: root's settings only.
fn settings() -> Outcome<Settings> {
    // The resolver skips a layer that is a folder or a dangling link. The user tier, checked last, has no say
    // here even when it is broken.
    if let Err(why) = refuse_broken_layers(None, false) {
        let (.., user, user_d) = mios_resolver::layers::resolve_tier_dirs(None);
        let own = [user, user_d].iter().any(|path| {
            let rest = path.to_str().and_then(|path| why.strip_prefix(path));
            path.is_absolute() && rest.is_some_and(|rest| rest.starts_with([':', '/']))
        });
        if !own {
            return refuse(why);
        }
    }
    let data = mios_resolver::resolve_below_user(None)?;
    if data.as_table().is_none_or(toml::Table::is_empty) {
        return refuse("no vendor/host mios.toml layer could be read");
    }
    let table = |name| at(&data, name).is_none_or(toml::Value::is_table);
    if !table("security") || !table("security.luks") {
        return refuse("[security.luks] must be a table");
    }
    let hours = at(&data, "security.luks.backup_max_age_h");
    let hours = hours.map_or(Some(24), |v| v.as_integer().filter(|hours| *hours >= 1));
    let allowed = at(&data, "security.luks.in_place_apply");
    let allowed = allowed.map_or(Some(false), toml::Value::as_bool);
    Ok(Settings {
        max_age_h: hours
            .ok_or("[security.luks] backup_max_age_h must be a whole number of hours, 1 or more")?,
        allowed: allowed.ok_or("[security.luks] in_place_apply must be true or false")?,
    })
}

// ---- plan

fn list<'a>(node: &'a Json, key: &str) -> &'a [Json] {
    match node.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn text<'a>(node: &'a Json, key: &str) -> &'a str {
    node.get(key).and_then(Json::as_str).unwrap_or_default()
}

/// Older lsblk versions print numbers and flags as strings.
fn number(node: &Json, key: &str) -> Outcome<Option<i64>> {
    match node.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Int(value)) => Ok(Some(*value)),
        Some(Json::Str(digits)) if digits.trim().parse::<i64>().is_ok() => {
            Ok(digits.trim().parse().ok())
        }
        Some(_) => refuse(format!("lsblk gave no number for {key}")),
    }
}

fn flag(node: &Json, key: &str) -> bool {
    let unset = Json::Null;
    let value = node.get(key).unwrap_or(&unset);
    !matches!(value, Json::Null | Json::Bool(false) | Json::Int(0))
}

fn block_devices() -> Outcome<Json> {
    let columns = "NAME,PATH,TYPE,FSTYPE,SIZE,MOUNTPOINTS,RM,HOTPLUG,TRAN,SERIAL,UUID,PARTTYPE,PKNAME,FSUSED,START,LABEL";
    let found = Json::parse(&run("lsblk -J -b -p -o", &[columns])?.ok_or("lsblk failed")?)?;
    match (&found, found.get("blockdevices")) {
        (Json::Dict(_), None | Some(Json::List(_))) => Ok(found),
        _ => refuse("lsblk gave no list of disks"),
    }
}

#[derive(Clone, Copy)]
struct Item<'a> {
    node: &'a Json,
    disk: Option<&'a Json>,
    /// Inside a LUKS container.
    encrypted: bool,
    removable: bool,
}

fn flatten(found: &Json) -> Vec<Item<'_>> {
    fn walk<'a>(nodes: &'a [Json], above: Item<'a>, out: &mut Vec<Item<'a>>) {
        for node in nodes {
            let disk = Some(node).filter(|node| text(node, "type") == "disk");
            let disk = disk.or(above.disk);
            let item = Item {
                node,
                disk,
                removable: above.removable
                    || flag(node, "rm")
                    || flag(node, "hotplug")
                    || disk.is_some_and(|disk| text(disk, "tran") == "usb"),
                ..above
            };
            out.push(item);
            let encrypted = above.encrypted || text(node, "fstype") == "crypto_LUKS";
            walk(list(node, "children"), Item { encrypted, ..item }, out);
        }
    }
    let mut out = Vec::new();
    let top = Item {
        node: found,
        disk: None,
        encrypted: false,
        removable: false,
    };
    walk(list(found, "blockdevices"), top, &mut out);
    out
}

/// Bytes of unpartitioned space right after this partition (XFS's way out).
fn free_after(item: Item) -> Outcome<i64> {
    let (Some(disk), Some(start)) = (item.disk, number(item.node, "start")?) else {
        return Ok(0);
    };
    if text(item.node, "type") != "part" {
        return Ok(0);
    }
    let end = start * 512 + number(item.node, "size")?.unwrap_or(0);
    let mut limit = None;
    for part in list(disk, "children") {
        let next = number(part, "start")?.map(|start| start * 512);
        limit = next
            .filter(|next| *next >= end && limit.is_none_or(|l| *next < l))
            .or(limit);
    }
    // GPT keeps its backup at the very end.
    let last = number(disk, "size")?.unwrap_or(0) - MIB;
    Ok((limit.unwrap_or(last) - end).max(0))
}

fn now() -> f64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs_f64()
}

/// Hours since this file system's backup was verified; a receipt from the future counts as none.
fn backup_age_h(uuid: &str) -> Option<f64> {
    if uuid.is_empty() {
        return None;
    }
    let receipt = fs::read_to_string(rooted(&format!("{RECEIPTS}/{uuid}.json"))).ok()?;
    let receipt = Json::parse(&receipt).ok()?;
    if text(&receipt, "uuid") != uuid || receipt.get("verified") != Some(&Json::Bool(true)) {
        return None;
    }
    let checked = match receipt.get("checked_wall")? {
        Json::Int(at) => *at as f64,
        Json::Float(at) => *at,
        _ => return None,
    };
    Some((now() - checked) / 3600.0).filter(|age| *age >= 0.0)
}

struct Entry {
    device: String,
    fs: String,
    size: i64,
    mount: Vec<String>,
    uuid: String,
    can_apply: bool,
    method: &'static str,
    notes: Vec<String>,
    /// Its age in hours, and that in words; None for what is never encrypted or already is.
    backup: Option<(Option<f64>, String)>,
}

/// /etc/fstab lines that mount this file system without nofail. Once the LUKS2 header is on the device its file
/// system UUID is hidden until crypttab opens it, so a restart during the hours of encryption would stop the boot
/// at such a line.
fn fstab_without_nofail(entry: &Entry) -> Vec<String> {
    let table = fs::read(rooted("/etc/fstab")).unwrap_or_default();
    let table = String::from_utf8_lossy(&table);
    let named = |name: &str| {
        name == entry.device
            || !entry.uuid.is_empty()
                && ["UUID=", "/dev/disk/by-uuid/"]
                    .iter()
                    .any(|kind| name.strip_prefix(kind) == Some(&entry.uuid))
    };
    let stops = |line: &&str| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.len() >= 4
            && named(fields[0].trim_matches('"'))
            && !fields[3].split(',').any(|option| option == "nofail")
    };
    let lines = table.split(['\n', '\r']).filter(stops);
    lines.map(|line| line.trim().to_owned()).collect()
}

fn estimate(size: i64) -> String {
    let minutes = (size as f64 / RATE / 60.0).round_ties_even().max(1.0);
    if minutes < 120.0 {
        format!("about {minutes} min")
    } else {
        format!("about {:.1} h", minutes / 60.0)
    }
}

/// How a file system can be encrypted (apply does only the two `shrink-` methods), and the notes, one a line.
fn verdict(item: Item, mount: &[String], shared: bool) -> Outcome<(&'static str, String)> {
    let node = item.node;
    let root = mount.iter().any(|m| m == "/");
    let boot = |m: &String| ["/boot", "/boot/efi", "/efi"].contains(&m.as_str());
    if mount.iter().any(boot) || text(node, "parttype").eq_ignore_ascii_case(ESP) {
        let note = "/boot or the EFI system partition: the firmware and the boot loader read it";
        return Ok(("never", note.into()));
    }
    if item.removable {
        return Ok(("never", "removable media".into()));
    }
    let (method, note) = match text(node, "fstype") {
        "crypto_LUKS" => {
            let inner = list(node, "children");
            let lvm = inner.iter().any(|c| text(c, "fstype") == "LVM2_member");
            let nested = inner.iter().flat_map(|c| list(c, "children"));
            let nested: BTreeSet<&str> = nested.map(|g| text(g, "fstype")).collect();
            let nested: Vec<&str> = nested.into_iter().filter(|fs| !fs.is_empty()).collect();
            let what = if lvm { "LVM on LUKS" } else { "LUKS" };
            let holds = if nested.is_empty() { "" } else { ": " };
            let nested = nested.join(", ");
            return Ok(("encrypted", format!("already encrypted ({what}{holds}{nested}). mios-luks-enroll gives it the key, password and recovery slots")));
        }
        "btrfs" if shared => ("manual", "Btrfs over several devices: not planned"),
        "btrfs" if mount.is_empty() => ("mount-first", "Btrfs shrinks only while mounted: mount it, then plan again"),
        // The running root cannot be unmounted, so it would still be written through the raw device once the LUKS2
        // header is on it.
        "btrfs" if root => ("rescue-boot", "the running root file system: encrypt it from a rescue boot (unmounted), never while the system runs from it"),
        "btrfs" if mount.len() > 1 => {
            let (times, places) = (mount.len(), mount.join(", "));
            return Ok(("manual", format!("mounted {times} times ({places}: subvolumes or bind mounts): unmount all but one, then plan again")));
        }
        "btrfs" => ("shrink-online", "Btrfs gives up its last 32 MiB while mounted, then encrypts online"),
        "ext4" | "ext3" | "ext2" if mount.is_empty() => ("shrink-offline", "ext4 gives up its last 32 MiB, unmounted"),
        "ext4" | "ext3" | "ext2" if root => ("unmount-first", "ext4 shrinks only unmounted: the root file system, so from a rescue boot"),
        "ext4" | "ext3" | "ext2" => ("unmount-first", "ext4 shrinks only unmounted: unmount it, then apply"),
        "xfs" => {
            let room = free_after(item)?;
            let grow = format!("{} MiB are free right after the partition: grow the partition by 32 MiB into them, then encrypt (not done by this tool)\n", room / MIB);
            let grow = if room >= TAIL { &grow } else { "" };
            return Ok(("xfs", format!("XFS cannot shrink\n{grow}or a detached LUKS header kept on other media (--header)\nor a backup, an encrypted new file system, and the restore")));
        }
        "ntfs" => ("windows", "used by Windows: as LUKS, Windows could no longer read it. BitLocker is the Windows way to encrypt it"),
        "LVM2_member" => ("manual", "an unencrypted LVM physical volume: its last 32 MiB must be free (pvresize) or a detached header used; not done by this tool"),
        "swap" => ("manual", "swap holds nothing worth keeping: use encrypted swap in crypttab"),
        fs => return Ok(("manual", format!("{fs} cannot shrink in place: a backup, a new encrypted file system and the restore"))),
    };
    Ok((method, note.into()))
}

fn plan(s: &Settings) -> Outcome<Vec<Entry>> {
    let found = block_devices()?;
    let items = flatten(&found);
    let mut out = Vec::new();
    for item in &items {
        let node = item.node;
        let (fs, kind, uuid) = (text(node, "fstype"), text(node, "type"), text(node, "uuid"));
        let partitioned = kind == "disk" && !list(node, "children").is_empty();
        if fs.is_empty() || item.encrypted || kind == "crypt" || partitioned {
            continue;
        }
        let device = text(node, "path");
        if device.is_empty() {
            return refuse("lsblk gave no path");
        }
        let mount = list(node, "mountpoints").iter().filter_map(Json::as_str);
        let mount: Vec<String> = mount.filter(|m| !m.is_empty()).map(str::to_owned).collect();
        let twins = items.iter().filter(|i| text(i.node, "uuid") == uuid);
        let shared = !uuid.is_empty() && twins.count() > 1;
        let (method, notes) = verdict(*item, &mount, shared)?;
        let mut entry = Entry {
            device: device.into(),
            fs: fs.into(),
            size: number(node, "size")?.unwrap_or(0),
            mount,
            uuid: uuid.into(),
            can_apply: method.starts_with("shrink-"),
            method,
            notes: notes.lines().map(str::to_owned).collect(),
            backup: None,
        };
        if !["never", "encrypted"].contains(&method) {
            let age = backup_age_h(uuid);
            let mut words = age.map_or("no verified backup".into(), |age| {
                format!("verified backup {age:.1} h old")
            });
            if age.is_some_and(|age| !fresh(age, s)) {
                words += &format!(" (older than {} h)", s.max_age_h);
            }
            entry.backup = Some((age, words));
            if entry.can_apply && !fstab_without_nofail(&entry).is_empty() {
                let note = "its /etc/fstab line has no nofail: add it before apply";
                entry.notes.push(note.into());
            }
        }
        out.push(entry);
    }
    Ok(out)
}

fn fresh(age: f64, s: &Settings) -> bool {
    age < s.max_age_h as f64
}

/// The size, and where it is mounted.
fn extent(e: &Entry) -> (String, String) {
    let size = format!("{:.1} GiB", e.size as f64 / (1024 * MIB) as f64);
    let place = if e.mount.is_empty() {
        "not mounted".into()
    } else {
        e.mount.join(", ")
    };
    (size, place)
}

fn show<'a>(entries: impl IntoIterator<Item = &'a Entry>) -> String {
    let mut out = String::new();
    for e in entries {
        let (size, place) = extent(e);
        let verdict = match e.method {
            "never" => "never planned",
            "encrypted" => "encrypted",
            _ if e.can_apply => "can be encrypted here",
            _ => "not by this tool",
        };
        out += &format!("{}  {}  {size}  {place}: {verdict}\n", e.device, e.fs);
        for note in &e.notes {
            out += &format!("    {note}\n");
        }
        if let Some((_, backup)) = &e.backup {
            out += &format!("    {backup}; encryption takes {}\n", estimate(e.size));
        }
    }
    out
}

fn as_json(e: &Entry) -> Value {
    let mut row = json!({
        "device": e.device, "fs": e.fs, "size": e.size, "mount": e.mount, "uuid": e.uuid,
        "can_apply": e.can_apply, "method": e.method, "notes": e.notes,
    });
    if let Some((age, words)) = &e.backup {
        row["backup_age_h"] = json!(age);
        row["backup"] = json!(words);
        row["time"] = json!(estimate(e.size));
    }
    row
}

// ---- backup-check

/// The size of every regular file below `top` on its file system. A folder that cannot be read is left out.
fn tree(top: &Path) -> Outcome<BTreeMap<PathBuf, u64>> {
    let mut files = BTreeMap::new();
    let device = on(top, fs::metadata(top))?.dev();
    let mut folders = vec![top.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = fs::read_dir(folder).and_then(Iterator::collect::<io::Result<Vec<_>>>)
        else {
            continue;
        };
        for entry in entries {
            let path = entry.path();
            let info = on(&path, entry.metadata())?;
            if info.is_file() {
                let name = path.strip_prefix(top).unwrap_or(&path).to_path_buf();
                files.insert(name, info.len());
            } else if info.is_dir() && info.dev() == device {
                folders.push(path);
            }
        }
    }
    Ok(files)
}

fn same_bytes(a: &Path, b: &Path) -> Outcome<bool> {
    let (mut mine, mut theirs) = (on(a, File::open(a))?, on(b, File::open(b))?);
    let (mut left, mut right) = (Vec::new(), Vec::new());
    loop {
        left.clear();
        right.clear();
        on(a, (&mut mine).take(MIB as u64).read_to_end(&mut left))?;
        on(b, (&mut theirs).take(MIB as u64).read_to_end(&mut right))?;
        if left != right || left.is_empty() {
            return Ok(left == right);
        }
    }
}

/// Whether the backup lives on the disk being encrypted. st_dev alone misses a Btrfs subvolume of the same file
/// system and another partition of the same disk, so the file system and the whole disk are compared too.
fn same_disk(backup: &str, device: &str) -> Outcome<bool> {
    let found = attempt("findmnt -J -o UUID,SOURCE --target", &[backup]);
    let found = found.and_then(|out| Json::parse(&out).ok());
    let Some(found) = found else {
        return refuse(format!(
            "cannot tell which disk holds {backup}; nothing was checked"
        ));
    };
    let none = Json::Null;
    let holder = list(&found, "filesystems").first().unwrap_or(&none);
    let uuid = text(holder, "uuid");
    let source = text(holder, "source").split('[').next().unwrap_or_default();
    let devices = block_devices()?;
    let items = flatten(&devices);
    let find = |path: &str| items.iter().find(|i| text(i.node, "path") == path);
    // A disk that cannot be placed counts as the same: the owner names other media.
    let Some(mine) = find(device) else {
        return Ok(true);
    };
    if !uuid.is_empty() && uuid == text(mine.node, "uuid") {
        return Ok(true);
    }
    let theirs = find(source).and_then(|item| item.disk);
    Ok(theirs
        .zip(mine.disk)
        .is_some_and(|(a, b)| text(a, "path") == text(b, "path")))
}

fn backup_check(s: &Settings, device: &str, backup: &str) -> Outcome<String> {
    let entries = plan(s)?;
    let entry = entries.iter().find(|e| e.device == device);
    let Some(entry) = entry.filter(|e| !e.mount.is_empty() && !e.uuid.is_empty()) else {
        return refuse(format!(
            "{device} is not a mounted file system: mount it to compare it with the backup"
        ));
    };
    let source = PathBuf::from(rooted(&entry.mount[0]));
    let folder = Path::new(backup);
    if !folder.is_dir() {
        return refuse(format!("{backup} is not a folder"));
    }
    let real = on(folder, folder.canonicalize())?;
    let inside = on(&source, source.canonicalize())?;
    if on(folder, fs::metadata(folder))?.dev() == on(&source, fs::metadata(&source))?.dev()
        || same_disk(backup, device)?
        || inside != Path::new("/") && real.starts_with(&inside)
    {
        return refuse("the backup is on the same disk; it must be on other media");
    }
    let (mine, theirs) = (tree(&source)?, tree(folder)?);
    let differs = |path: &PathBuf| theirs.get(path) != mine.get(path);
    let missing: Vec<&PathBuf> = mine.keys().filter(|path| differs(path)).collect();
    let mut sample: Vec<&PathBuf> = mine.keys().collect();
    let compared = sample.len().min(SAMPLED_FILES);
    for i in 0..compared {
        let random = RandomState::new().build_hasher().finish() as usize;
        let other = i + random % (sample.len() - i);
        sample.swap(i, other);
    }
    sample.truncate(compared);
    let mut other = Vec::new();
    for path in sample.into_iter().filter(|path| !differs(path)) {
        if !same_bytes(&source.join(path), &folder.join(path))? {
            other.push(path);
        }
    }
    if !missing.is_empty() || !other.is_empty() {
        let listed = missing.iter().chain(&other).take(10);
        let listed: Vec<_> = listed.map(|path| path.to_string_lossy()).collect();
        let (missing, other, listed) = (missing.len(), other.len(), listed.join(", "));
        return refuse(format!("the backup does not match: {missing} files missing or of another size, {other} of {compared} compared differ ({listed})"));
    }
    let record = json!({
        "uuid": entry.uuid, "device": device, "backup": real.to_string_lossy(), "files": mine.len(),
        "bytes": mine.values().sum::<u64>(), "compared": compared, "verified": true, "checked_wall": now(),
    });
    let receipts = PathBuf::from(rooted(RECEIPTS));
    // Only the last folder is private; its parents are other tools' too.
    let above = receipts.parent().unwrap_or(&receipts);
    on(above, fs::create_dir_all(above))?;
    let mut private = DirBuilder::new();
    private.recursive(true).mode(0o700);
    on(&receipts, private.create(&receipts))?;
    let receipt = receipts.join(format!("{}.json", entry.uuid));
    on(&receipt, fs::write(&receipt, record.to_string()))?;
    let (files, hours) = (mine.len(), s.max_age_h);
    Ok(format!(
        "Backup verified: {files} files, {compared} compared byte for byte. Good for {hours} h.\n"
    ))
}

// ---- apply

/// Held until the file is closed here and in every program started meanwhile, so an interrupted run keeps others
/// out until its cryptsetup has ended too.
fn one_at_a_time() -> Outcome<File> {
    let path = PathBuf::from(rooted(LOCK));
    let folder = path.parent().unwrap_or(&path);
    on(folder, fs::create_dir_all(folder))?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    let options = options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let lock = on(&path, options.open(&path))?;
    match lock.try_lock() {
        Err(TryLockError::WouldBlock) => refuse("another disk is being encrypted; one at a time")?,
        locked => locked?,
    }
    // SAFETY: clears close-on-exec on a descriptor `lock` keeps open.
    if unsafe { libc::fcntl(lock.as_raw_fd(), libc::F_SETFD, 0) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(lock)
}

fn reencrypting(device: &str) -> Outcome<bool> {
    let out = run("cryptsetup luksDump --dump-json-metadata", &[device])?;
    let header = out.and_then(|out| Json::parse(&out).ok());
    if header.as_ref().is_some_and(|h| !matches!(h, Json::Dict(_))) {
        return refuse(format!("cannot read the LUKS2 header of {device}"));
    }
    let required = header
        .as_ref()
        .and_then(|h| h.get("config")?.get("requirements"));
    Ok(required.is_some_and(|r| {
        let mut names = list(r, "mandatory").iter().filter_map(Json::as_str);
        names.any(|name| name.starts_with("online-reencrypt"))
    }))
}

fn on_terminal(terminal: &File, words: &str, rest: &[&str]) -> Outcome<()> {
    let (name, fixed) = words.split_once(' ').unwrap_or((words, ""));
    let mut command = Command::new(program(name)?);
    for secret in PERSONAL {
        command.env_remove(secret);
    }
    command.args(fixed.split_whitespace()).args(rest);
    command
        .stdin(terminal.try_clone()?)
        .stdout(terminal.try_clone()?);
    let status = command.stderr(terminal.try_clone()?).status();
    let status = status.map_err(|e| format!("{name}: {e}"))?;
    if status.success() {
        return Ok(());
    }
    let code = status.code().unwrap_or(-status.signal().unwrap_or(0));
    refuse(format!(
        "{name} stopped (exit {code}); see the terminal. Nothing after it ran."
    ))
}

/// One line of the owner's answer, read byte by byte so nothing typed ahead for cryptsetup is lost.
fn answer(mut terminal: &File) -> io::Result<String> {
    let (mut line, mut byte) = (Vec::new(), [0]);
    while terminal.read(&mut byte)? == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&line).trim().to_owned())
}

fn restart_plan(device: &str) -> String {
    let uuid = attempt("cryptsetup luksUUID", &[device]);
    let uuid = uuid.unwrap_or_else(|| format!("<its LUKS UUID: cryptsetup luksUUID {device}>"));
    let uuid = uuid.trim();
    // Without the TPM2 slot it asks for the password.
    let options = "tpm2-device=auto";
    format!(
        "    /etc/crypttab: luks-{uuid} UUID={uuid} none {options}
    /etc/fstab: mount /dev/mapper/luks-{uuid} where the disk was mounted
    root file system: rd.luks.uuid={uuid} rd.luks.options={uuid}={options} (grubby or bootc kargs), and dracut with the tpm2-tss module"
    )
}

/// The owner's yes, the smaller file system, the LUKS2 header and the mount through the new mapping.
fn start(mut terminal: &File, entry: &Entry, backup: &str) -> Outcome<()> {
    let (device, fs) = (entry.device.as_str(), entry.fs.as_str());
    let short = device.rsplit('/').next().unwrap_or_default();
    let ((size, place), time) = (extent(entry), estimate(entry.size));
    writeln!(
        terminal,
        "{device}: {fs}, {size}, {place}; {backup}; takes {time}.
Until it finishes the data has no protection; an interruption is safe and resumes.
Type {short} to encrypt this disk now, anything else stops:"
    )?;
    if answer(terminal)? != short {
        return refuse("not approved; nothing changed");
    }
    let mut mounted = None;
    if let Some(folder) = entry.mount.first() {
        // As they are now (subvol= and the rest), so the new mapping mounts the same thing.
        let options = attempt("findmnt -n -o OPTIONS --mountpoint", &[folder]);
        let options = options.map(|options| options.trim().to_owned());
        let Some(options) = options.filter(|options| !options.is_empty()) else {
            return refuse(format!(
                "cannot read the mount options of {folder}; nothing changed"
            ));
        };
        mounted = Some((folder.as_str(), options));
    }
    writeln!(terminal, "[1/6] making the file system 32 MiB smaller")?;
    if let (Some((folder, _)), "btrfs") = (&mounted, fs) {
        on_terminal(terminal, "btrfs filesystem resize -32m", &[folder])?;
    } else {
        let size = format!("{}K", (entry.size - TAIL).div_euclid(1024));
        on_terminal(terminal, "e2fsck -f -p", &[device])?;
        on_terminal(terminal, "resize2fs", &[device, &size])?;
    }
    if let Some((folder, _)) = &mounted {
        // Before the LUKS2 header goes onto the device: a file system still mounted on the raw device would write
        // over the header and the moved first segment.
        writeln!(terminal, "[2/6] unmounting {folder}")?;
        on_terminal(terminal, "umount", &[folder])?;
    }
    let step = "[3/6] starting the encryption: type the password for this disk";
    writeln!(terminal, "{step}")?;
    let name = format!("luks-{short}");
    let words = "cryptsetup reencrypt --encrypt --type luks2 --init-only --reduce-device-size 32m";
    let started = on_terminal(terminal, words, &[device, &name]);
    if let Some((folder, options)) = &mounted {
        if started.is_err() {
            // The file system goes back where it was, only 32 MiB smaller.
            let outcome = match on_terminal(terminal, "mount -o", &[options, device, folder]) {
                Ok(()) => format!("{folder} is mounted again from {device}"),
                Err(_) => format!("could not mount {device} on {folder} again: mount it by hand"),
            };
            writeln!(terminal, "    {outcome}; the data is unchanged")?;
            return started;
        }
        let mapping = format!("/dev/mapper/{name}");
        writeln!(terminal, "    mounting {mapping} on {folder}")?;
        on_terminal(terminal, "mount -o", &[options, &mapping, folder])?;
    }
    started?;
    writeln!(terminal, "    Add this now, before the long part: a restart while it runs then finds the disk again (a fstab line without nofail would otherwise stop the boot at this disk):")?;
    Ok(writeln!(terminal, "{}", restart_plan(device))?)
}

fn apply(s: &Settings, device: &str, resume: bool) -> Outcome<String> {
    let entries = plan(s)?;
    if !s.allowed {
        return refuse("in-place encryption is off on this machine ([security.luks].in_place_apply = false); set it to true in /etc/mios/mios.toml to allow apply; nothing changed");
    }
    let _lock = one_at_a_time()?;
    let devices = block_devices()?;
    let mut busy = Vec::new();
    for item in flatten(&devices) {
        let path = text(item.node, "path");
        if text(item.node, "fstype") == "crypto_LUKS" && reencrypting(path)? {
            busy.push(path);
        }
    }
    let mut approved = None;
    if resume {
        if !busy.contains(&device) {
            return refuse(format!(
                "{device} is not being encrypted; nothing to resume"
            ));
        }
    } else {
        let Some(entry) = entries.iter().find(|e| e.device == device) else {
            return refuse(format!(
                "{device} is not in the plan (mios-disk-encrypt plan)"
            ));
        };
        if !entry.can_apply {
            return refuse(format!("{device}: {}", entry.notes.join("; ")));
        }
        if !busy.is_empty() {
            let busy = busy.join(", ");
            return refuse(format!(
                "{busy} is still being encrypted; finish it first (apply --resume)"
            ));
        }
        if let Some(line) = fstab_without_nofail(entry).first() {
            return refuse(format!("add nofail to its /etc/fstab line first ({line}): a restart while it encrypts would otherwise stop the boot at this disk; nothing changed"));
        }
        approved = match &entry.backup {
            Some((Some(age), words)) if fresh(*age, s) => Some((entry, words)),
            _ => return refuse(format!("{device} needs a verified backup younger than {} h (mios-disk-encrypt backup-check --disk {device} --backup <folder on other media>)", s.max_age_h)),
        };
    }
    let terminal = OpenOptions::new().read(true).write(true).open(rooted(TTY));
    let mut terminal = &terminal.map_err(|e| format!("needs the owner's terminal ({TTY}: {e})"))?;
    if !terminal.is_terminal() {
        return refuse("needs the owner's terminal");
    }
    if let Some((entry, backup)) = approved {
        start(terminal, entry, backup)?;
    }
    let step = "[4/6] encrypting online (this takes a while; Ctrl+C is safe and it resumes)";
    writeln!(terminal, "{step}")?;
    on_terminal(terminal, "cryptsetup reencrypt --resume-only", &[device])?;
    writeln!(terminal, "[5/6] encrypted; its only slot is the password typed in [3/6]
    with the /etc/crypttab line below in place, /usr/libexec/mios/mios-luks-enroll --interactive adds the TPM2 slot and the recovery key ([security.luks].enabled = true); not run by this tool
[6/6] for the next start (plan only, nothing below was changed):")?;
    writeln!(terminal, "{}", restart_plan(device))?;
    Ok(show(plan(s)?.iter().filter(|e| e.device == device)))
}

// ---- command line

type Asked<'a> = (&'a str, BTreeMap<&'a str, &'a str>);

/// A command and its options by full name; as in argparse, a unique prefix names an option. None asks for the help.
fn arguments(args: &[String]) -> Result<Option<Asked<'_>>, String> {
    let (command, rest) = args
        .split_first()
        .ok_or("the following arguments are required: command")?;
    let (needed, switch): (&[&str], _) = match command.as_str() {
        "-h" | "--help" => return Ok(None),
        "plan" => (&[], "--json"),
        "backup-check" => (&["--disk", "--backup"], ""),
        "apply" => (&["--disk"], "--resume"),
        other => {
            return Err(format!(
                "argument command: invalid choice: '{other}' (choose from 'plan', 'backup-check', 'apply')"
            ))
        }
    };
    let (mut found, mut unknown) = (BTreeMap::new(), Vec::new());
    let mut rest = rest.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg, None), |(n, v)| (n, Some(v)));
        let mut names = needed.iter().copied().chain([switch, "--help"]);
        let option = names.find(|full| name.len() > 2 && full.starts_with(name));
        match option {
            _ if arg == "-h" => return Ok(None),
            Some(option) if needed.contains(&option) => {
                let value = inline.or_else(|| rest.next().filter(|v| !v.starts_with('-')));
                let value = value.ok_or(format!("argument {option}: expected one argument"))?;
                found.insert(option, value);
            }
            Some(option) if inline.is_some() => {
                return Err(format!("argument {option}: takes no value"))
            }
            Some("--help") => return Ok(None),
            Some(option) => {
                found.insert(option, "");
            }
            None => unknown.push(arg),
        }
    }
    if let Some(absent) = needed.iter().find(|name| !found.contains_key(*name)) {
        return Err(format!("the following arguments are required: {absent}"));
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok(Some((command, found)))
}

fn main(args: &[String]) -> i32 {
    let (command, options) = match arguments(args) {
        Ok(Some(asked)) => asked,
        Ok(None) => return i32::from(writeln!(io::stdout(), "{USAGE}\n{HELP}").is_err()),
        Err(message) => {
            let _ = writeln!(io::stderr(), "{USAGE}\nmios-disk-encrypt: error: {message}");
            return 2;
        }
    };
    let option = |name: &str| options.get(name).copied().unwrap_or_default();
    let outcome = settings().and_then(|s| {
        let out = match command {
            "backup-check" => backup_check(&s, option("--disk"), option("--backup")),
            "apply" => apply(&s, option("--disk"), options.contains_key("--resume")),
            _ if options.contains_key("--json") => {
                let entries: Value = plan(&s)?.iter().map(as_json).collect();
                Ok(format!("{entries:#}\n"))
            }
            _ => plan(&s).map(|entries| show(&entries)),
        }?;
        Ok(io::stdout().write_all(out.as_bytes())?)
    });
    let Err(error) = outcome else { return 0 };
    let _ = writeln!(io::stderr(), "mios-disk-encrypt: {error}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::fd::FromRawFd, os::unix::fs::symlink, process::Stdio, ptr::null_mut};

    const STUB: &str = r##"#!/bin/sh
name=${0##*/}; for last; do :; done
case "$name $*" in
"lsblk "*) cat "$FAKE/lsblk";;
"findmnt "*OPTIONS*) echo rw,subvol=/data;;
"findmnt "*) cat "$FAKE/findmnt";;
"cryptsetup luksDump"*) cat "$FAKE/luks-${last##*/}";;
"cryptsetup luksUUID"*) echo 1111;;
*) echo "$name $*$PASSWORD" >> "$FAKE/log"
while [ -e "$FAKE/hold" ]; do sleep 0.05; done
[ ! -e "$FAKE/fail" ] || ! grep -q "$(cat "$FAKE/fail")" "$FAKE/log";;
esac
"##;
    /// What the Python printed for the disks below.
    const PLAN: &str = "/dev/sda1  xfs  10.0 GiB  /boot: never planned
    /boot or the EFI system partition: the firmware and the boot loader read it
/dev/sda2  crypto_LUKS  10.0 GiB  not mounted: encrypted
    already encrypted (LVM on LUKS: xfs). mios-luks-enroll gives it the key, password and recovery slots
/dev/sdb1  btrfs  10.0 GiB  /data: can be encrypted here
    Btrfs gives up its last 32 MiB while mounted, then encrypts online
    verified backup 2.0 h old; encryption takes about 2 min
/dev/sdb2  ext4  10.0 GiB  not mounted: can be encrypted here
    ext4 gives up its last 32 MiB, unmounted
    its /etc/fstab line has no nofail: add it before apply
    verified backup 30.0 h old (older than 24 h); encryption takes about 2 min
/dev/sdb3  xfs  10.0 GiB  not mounted: not by this tool
    XFS cannot shrink
    1024 MiB are free right after the partition: grow the partition by 32 MiB into them, then encrypt (not done by this tool)
    or a detached LUKS header kept on other media (--header)
    or a backup, an encrypted new file system, and the restore
    no verified backup; encryption takes about 2 min
/dev/sdb4  btrfs  10.0 GiB  /, /home: not by this tool
    the running root file system: encrypt it from a rescue boot (unmounted), never while the system runs from it
    no verified backup; encryption takes about 2 min
/dev/sdc1  ext4  10.0 GiB  not mounted: never planned
    removable media";
    const BUSY: &str = r#"{"config":{"requirements":{"mandatory":["online-reencrypt-v2"]}}}"#;
    const INIT: &str = "cryptsetup reencrypt --encrypt --type luks2 --init-only --reduce-device-size 32m /dev/sdb1 luks-sdb1\n";

    /// A throwaway machine: one disk of each kind that matters, stub programs and a terminal.
    struct Machine {
        dir: tempfile::TempDir,
        owner: File,
        _tty: File,
    }

    impl Machine {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            for folder in ["bin", "dev", "etc", "data/sub"] {
                fs::create_dir_all(dir.path().join(folder)).unwrap();
            }
            for name in [
                "lsblk",
                "findmnt",
                "cryptsetup",
                "btrfs",
                "e2fsck",
                "resize2fs",
                "umount",
                "mount",
            ] {
                let path = dir.path().join("bin").join(name);
                fs::write(&path, STUB).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            let (mut owner, mut tty, none) = (0, 0, null_mut());
            // SAFETY: openpty fills both descriptors, which the Files then own.
            let (owner, tty) = unsafe {
                let status = libc::openpty(&mut owner, &mut tty, none, none.cast(), none.cast());
                assert_eq!(status, 0);
                (File::from_raw_fd(owner), File::from_raw_fd(tty))
            };
            let name = fs::read_link(format!("/proc/self/fd/{}", tty.as_raw_fd())).unwrap();
            symlink(name, dir.path().join("dev/tty")).unwrap();
            let gib = 1i64 << 30;
            let part = |name: &str, fs: &str, start: i64, mount: Value| {
                json!({"path": format!("/dev/{name}"), "type": "part", "fstype": fs, "size": 10 * gib,
                    "start": 2048 + start * gib / 512, "uuid": format!("U-{name}"), "mountpoints": mount})
            };
            let mut luks = part("sda2", "crypto_LUKS", 10, json!([null]));
            luks["children"] = json!([{"path": "/dev/mapper/x", "type": "crypt", "fstype": "LVM2_member",
                "children": [{"path": "/dev/mapper/r", "type": "lvm", "fstype": "xfs", "mountpoints": ["/"]}]}]);
            let machine = Machine {
                dir,
                owner,
                _tty: tty,
            };
            machine.put("vendor.toml", "[security.luks]\nin_place_apply = true\n");
            machine.put("luks-sda2", "{}");
            machine.put(
                "findmnt",
                r#"{"filesystems": [{"uuid": "O", "source": "/dev/sdx1"}]}"#,
            );
            machine.put(
                "lsblk",
                &json!({"blockdevices": [
                    {"path": "/dev/sda", "type": "disk", "size": 100 * gib, "children": [
                        part("sda1", "xfs", 0, json!(["/boot"])), luks]},
                    {"path": "/dev/sdb", "type": "disk", "size": 100 * gib, "children": [
                        part("sdb1", "btrfs", 0, json!(["/data"])),
                        part("sdb2", "ext4", 10, json!([null])),
                        part("sdb3", "xfs", 20, json!([null])),
                        part("sdb4", "btrfs", 31, json!(["/", "/home"]))]},
                    {"path": "/dev/sdc", "type": "disk", "size": gib, "tran": "usb", "children": [
                        part("sdc1", "ext4", 0, json!([null]))]},
                ]})
                .to_string(),
            );
            machine
        }

        fn put(&self, name: &str, text: &str) {
            let path = self.dir.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        /// Only /dev/sdb1, backed up, with `change` on top of an unmounted Btrfs.
        fn only(&self, change: Value) {
            let mut part = json!({"path": "/dev/sdb1", "type": "part", "fstype": "btrfs", "size": 1 << 30,
                "uuid": "U-sdb1"});
            for (key, value) in change.as_object().unwrap() {
                part[key] = value.clone();
            }
            let twin = json!({"path": "/dev/sdx1", "type": "part", "uuid": part["twin"]});
            self.put("lsblk", &json!({"blockdevices": [part, twin]}).to_string());
            self.backed_up("sdb1", 1.0);
        }

        fn backed_up(&self, name: &str, hours_ago: f64) {
            let wall = now() - hours_ago * 3600.0;
            let uuid = format!("U-{name}");
            self.receipt(
                name,
                json!({"uuid": uuid, "verified": true, "checked_wall": wall}),
            );
        }

        fn receipt(&self, name: &str, receipt: Value) {
            let path = format!("{}/U-{name}.json", &RECEIPTS[1..]);
            self.put(&path, &receipt.to_string());
        }

        /// This test binary again, as the tool: its settings come from the environment.
        fn command(&self, args: &str) -> Command {
            let path = |name: &str| self.dir.path().join(name);
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "port::mios_disk_encrypt::tests::every_refusal_and_step",
                    "--nocapture",
                ])
                .env("DISK_ENCRYPT_ARGS", args)
                .env("FAKE", self.dir.path())
                .env("PASSWORD", "-leaked")
                .env("MIOS_DISK_ENCRYPT_ROOT", self.dir.path())
                .env("MIOS_DISK_ENCRYPT_BIN", path("bin"))
                .env("MIOS_VENDOR_TOML", path("vendor.toml"))
                .env("MIOS_VENDOR_TOML_D", path("vendor.d"))
                .env("MIOS_HOST_TOML", path("host.toml"))
                .env("MIOS_USER_TOML", path("user.toml"));
            command
        }

        /// The exit code, what was printed, and the programs that changed something.
        fn run(&mut self, args: &str, typed: &str) -> (i32, String, String) {
            self.owner.write_all(typed.as_bytes()).unwrap();
            let done = self.command(args).stdin(Stdio::null()).output().unwrap();
            let shown = [done.stdout, done.stderr].concat();
            let log = fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
            (
                done.status.code().unwrap(),
                String::from_utf8(shown).unwrap(),
                log,
            )
        }
    }

    #[test]
    fn every_refusal_and_step() {
        if let Ok(args) = std::env::var("DISK_ENCRYPT_ARGS") {
            let args: Vec<String> = args.split_whitespace().map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let mut machine = Machine::new();
        machine.backed_up("sdb1", 2.0);
        machine.backed_up("sdb2", 30.0);
        machine.put("etc/fstab", "UUID=U-sdb2 /x ext4 defaults 0 0\n");
        // Broken, but no business of root's.
        machine.put("user.toml", "x = = 1");
        let (code, shown, log) = machine.run("plan", "");
        assert_eq!((code, log.as_str()), (0, ""), "{shown}");

        assert!(shown.contains(PLAN), "{shown}");

        type Setup = fn(&Machine);
        let (nothing, fresh): (Setup, Setup) = (|_| {}, |m| m.backed_up("sdb1", 1.0));
        let apply = "apply --disk /dev/sdb1";
        let rows: [(&str, &str, Setup, &str); 45] = [
            ("", "", nothing, "required: command"),
            ("apply", "", nothing, "required: --disk"),
            ("apply --disk", "", nothing, "--disk: expected one argument"),
            ("plan x", "", nothing, "unrecognized arguments: x"),
            (
                apply,
                "sdb1\n",
                |m| m.put("vendor.toml", "[security.luks]\nenabled = true\n"),
                "encryption is off",
            ),
            // A person's own settings never open the gate.
            (
                apply,
                "sdb1\n",
                |m| {
                    m.put("user.toml", "[security.luks]\nin_place_apply = true\n");
                    m.put("vendor.toml", "[security.luks]\nin_place_apply = false\n");
                },
                "encryption is off",
            ),
            (
                "plan",
                "",
                |m| m.put("host.toml", "[security.luks]\nin_place_apply = 1\n"),
                "must be true or false",
            ),
            (
                "plan",
                "",
                |m| m.put("host.toml", "[security.luks]\nbackup_max_age_h = 0\n"),
                "whole number of hours",
            ),
            (
                "plan",
                "",
                |m| m.put("host.toml", "[security.luks]\nin_place_apply = \"yes\"\n"),
                "must be true or false",
            ),
            (
                "plan",
                "",
                |m| m.put("host.toml", "[security.luks]\nbackup_max_age_h = \"24\"\n"),
                "whole number of hours",
            ),
            (
                "plan",
                "",
                |m| m.put("host.toml", "password = \"x"),
                "host.toml:1: does not parse",
            ),
            ("plan", "", |m| m.put("lsblk", "[]"), "no list of disks"),
            ("plan", "", |m| m.put("vendor.toml", ""), "no vendor/host"),
            (
                "apply --disk /dev/sda2 --resume",
                "",
                |m| m.put("luks-sda2", "[]"),
                "cannot read the LUKS2 header",
            ),
            (
                "plan",
                "",
                |m| symlink("/nowhere", m.dir.path().join("host.toml")).unwrap(),
                "not a regular file",
            ),
            (
                apply,
                "sdb1\n",
                nothing,
                "needs a verified backup younger than 24 h",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.backed_up("sdb1", 24.1),
                "needs a verified backup",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.backed_up("sdb1", -1.0),
                "needs a verified backup",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.receipt("sdb1", json!({"uuid": "U-sdb1", "checked_wall": now()})),
                "needs a verified backup",
            ),
            (
                apply,
                "sdb1\n",
                |m| {
                    m.receipt(
                        "sdb1",
                        json!({"uuid": "U", "verified": true, "checked_wall": now()}),
                    )
                },
                "needs a verified backup",
            ),
            (
                apply,
                "sdb1\n",
                |m| {
                    m.receipt(
                        "sdb1",
                        json!({"uuid": "U-sdb1", "verified": false, "checked_wall": now()}),
                    )
                },
                "needs a verified backup",
            ),
            // Another disk's backup.
            (
                apply,
                "sdb1\n",
                |m| m.backed_up("sdb2", 1.0),
                "needs a verified backup",
            ),
            // The host's own limit counts.
            (
                apply,
                "sdb1\n",
                |m| {
                    m.backed_up("sdb1", 7.0);
                    m.put("host.toml", "[security.luks]\nbackup_max_age_h = 6\n");
                },
                "needs a verified backup younger than 6 h",
            ),
            (apply, "\n", fresh, "not approved"),
            (apply, "yes\n", fresh, "not approved"),
            (apply, "sdb2\n", fresh, "not approved"),
            (apply, "\x04", fresh, "not approved"),
            (
                apply,
                "sdb1\n",
                |m| {
                    m.backed_up("sdb1", 1.0);
                    m.put("etc/fstab", "/dev/sdb1 /data btrfs defaults 0 0\n");
                },
                "add nofail",
            ),
            (
                apply,
                "sdb1\n",
                |m| {
                    m.backed_up("sdb1", 1.0);
                    m.put("luks-sda2", BUSY);
                },
                "/dev/sda2 is still being encrypted",
            ),
            (
                apply,
                "sdb1\n",
                |m| {
                    m.backed_up("sdb1", 1.0);
                    fs::remove_file(m.dir.path().join("dev/tty")).unwrap();
                    m.put("dev/tty", "sdb1\n");
                },
                "needs the owner's terminal",
            ),
            (
                "apply --disk /dev/sda1",
                "sda1\n",
                |m| m.backed_up("sda1", 1.0),
                "/boot or the EFI",
            ),
            (
                "apply --disk /dev/sda2",
                "sda2\n",
                |m| m.backed_up("sda2", 1.0),
                "already encrypted",
            ),
            (
                "apply --disk /dev/sdb3",
                "sdb3\n",
                |m| m.backed_up("sdb3", 1.0),
                "XFS cannot shrink",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.only(json!({"fstype": "ntfs"})),
                "BitLocker is the Windows way",
            ),
            (
                "apply --disk /dev/sdb4",
                "sdb4\n",
                |m| m.backed_up("sdb4", 1.0),
                "running root",
            ),
            (
                "apply --disk /dev/sdc1",
                "sdc1\n",
                |m| m.backed_up("sdc1", 1.0),
                "removable media",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.only(json!({})),
                "shrinks only while mounted",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.only(json!({"mountpoints": ["/a", null, "/b"]})),
                "mounted 2 times (/a, /b",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.only(json!({"mountpoints": ["/data"], "twin": "U-sdb1"})),
                "Btrfs over several devices",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.only(json!({"mountpoints": ["/data"], "fstype": "ext4"})),
                "unmount it, then apply",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.only(json!({"fstype": "ext4", "parttype": ESP.to_uppercase()})),
                "/boot or the EFI",
            ),
            (
                apply,
                "sdb1\n",
                |m| m.only(json!({"fstype": "ext4", "hotplug": true})),
                "removable media",
            ),
            (
                "apply --disk /dev/nope",
                "nope\n",
                nothing,
                "not in the plan",
            ),
            (
                "apply --disk /dev/sda2 --resume",
                "",
                nothing,
                "nothing to resume",
            ),
            (
                "backup-check --disk /dev/sdb2 --backup /",
                "",
                nothing,
                "not a mounted file system",
            ),
        ];
        for (args, typed, setup, want) in rows {
            let mut machine = Machine::new();
            setup(&machine);
            let (code, shown, log) = machine.run(args, typed);
            // Only what the command line itself gets wrong exits 2.
            let usage = shown.contains("usage: mios-disk-encrypt");
            assert_eq!(code, 1 + i32::from(usage), "{args}: {shown}");
            assert!(shown.contains(want), "{args}: {shown}");
            assert_eq!(log, "", "{args}: {want}");
        }

        let shrink = "btrfs filesystem resize -32m /data\numount /data\n";
        let through = |source: &str| format!("mount -o rw,subvol=/data {source} /data\n");
        let resume = "cryptsetup reencrypt --resume-only /dev/sdb1\n";
        let mapped = through("/dev/mapper/luks-sdb1");
        let ext4 = "e2fsck -f -p /dev/sdb2\n";
        for (disk, fail, want, code, last) in [
            (
                "sdb1",
                "",
                format!("{shrink}{INIT}{mapped}{resume}"),
                0,
                "mapper/luks-1111 where",
            ),
            // A step that fails is the last one, except that a disk whose encryption did not start is mounted again.
            (
                "sdb1",
                "init-only",
                format!("{shrink}{INIT}{}", through("/dev/sdb1")),
                1,
                "the data is unchanged",
            ),
            (
                "sdb1",
                "btrfs",
                "btrfs filesystem resize -32m /data\n".into(),
                1,
                "32 MiB smaller",
            ),
            (
                "sdb1",
                "mapper",
                format!("{shrink}{INIT}{mapped}"),
                1,
                "mounting /dev/mapper/luks-sdb1",
            ),
            (
                "sdb2",
                "",
                format!(
                    "{ext4}resize2fs /dev/sdb2 10452992K\n{}{}",
                    INIT.replace("sdb1", "sdb2"),
                    resume.replace("sdb1", "sdb2")
                ),
                0,
                "mapper/luks-1111 where",
            ),
            ("sdb2", "e2fsck", ext4.into(), 1, "32 MiB smaller"),
            (
                "sdb2",
                "resize2fs",
                format!("{ext4}resize2fs /dev/sdb2 10452992K\n"),
                1,
                "32 MiB smaller",
            ),
        ] {
            let mut machine = Machine::new();
            machine.backed_up(disk, 1.0);
            // With nofail the line does not stop anything.
            let table = format!(
                "# x\nUUID=R / xfs defaults 0 0\nUUID=U-{disk} /data btrfs defaults,nofail 0 0\n"
            );
            machine.put("etc/fstab", &table);
            if !fail.is_empty() {
                machine.put("fail", fail);
            }
            let done = machine.run(&format!("apply --disk /dev/{disk}"), &format!("{disk}\n"));
            assert_eq!((done.0, done.2), (code, want), "{disk} {fail}: {}", done.1);
            let mut screen = [0; 8192];
            let size = machine.owner.read(&mut screen).unwrap();
            let screen = String::from_utf8_lossy(&screen[..size]).into_owned();
            assert!(screen.contains(last), "{disk} {fail}: {screen}");
            if code == 0 {
                // What is left to do is shown, not done, and the crypttab line before the long part too.
                let [plan, enroll, tpm, table, long] = [
                    "plan only",
                    "mios-luks-enroll --interactive",
                    "tpm2-device=auto",
                    "/etc/crypttab",
                    "[4/6]",
                ]
                .map(|part| screen.find(part));
                assert!(
                    plan.is_some() && enroll.is_some() && tpm.is_some(),
                    "{screen}"
                );
                assert!(table.is_some() && table < long, "{screen}");
            }
        }

        // Windows' partition, and an XFS one with less than 1 GiB behind it.
        let mut machine = Machine::new();
        let mib = 1i64 << 20;
        machine.put(
            "lsblk",
            &json!({"blockdevices": [{"path": "/dev/sdb", "type": "disk", "size": 4096 * mib, "children": [
                {"path": "/dev/sdb1", "type": "part", "fstype": "xfs", "size": 512 * mib, "start": 2048, "uuid": "U-sdb1"},
                {"path": "/dev/sdb2", "type": "part", "fstype": "ntfs", "size": 512 * mib,
                    "start": 2048 + 612 * mib / 512, "uuid": "U-sdb2"}]}]})
            .to_string(),
        );
        machine.backed_up("sdb2", -5.0); // from the future: counts as none
        let (code, shown, _) = machine.run("plan --json", "");
        let rows: Value = serde_json::from_str(shown.split_once('\n').map_or("", |_| {
            &shown[shown.find("[\n").unwrap()..=shown.rfind("\n]").unwrap() + 1]
        }))
        .unwrap();
        assert_eq!(code, 0);
        for (row, method, note) in [
            (&rows[0], "xfs", "100 MiB are free right after"),
            (&rows[1], "windows", "BitLocker"),
        ] {
            assert_eq!(
                (&row["method"], &row["can_apply"]),
                (&json!(method), &json!(false))
            );
            assert!(row["notes"].to_string().contains(note), "{row}");
            assert_eq!(row["backup"], "no verified backup");
        }

        // Off as shipped, and nothing on the system starts it by itself.
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
        let shipped = fs::read_to_string(repo.join("usr/share/mios/mios.toml")).unwrap();
        let shipped: toml::Table = shipped.parse().unwrap();
        let luks = &shipped["security"]["luks"];
        assert_eq!(luks["in_place_apply"].as_bool(), Some(false));
        assert!(luks["backup_max_age_h"].is_integer());
        let units = [
            "usr/lib/systemd/system",
            "usr/lib/systemd/user",
            "usr/share/containers/systemd",
            "etc/systemd",
        ];
        let mut found = 0;
        for unit in units.iter().filter(|folder| repo.join(folder).is_dir()) {
            for name in tree(&repo.join(unit)).unwrap().keys() {
                let text = fs::read(repo.join(unit).join(name)).unwrap();
                let text = String::from_utf8_lossy(&text);
                assert!(
                    !text.contains("mios-disk-encrypt"),
                    "{unit}/{}",
                    name.display()
                );
                found += 1;
            }
        }
        assert!(found > 0);
    }

    #[test]
    fn a_backup_is_compared_and_an_interrupted_run_keeps_its_lock() {
        let mut machine = Machine::new();
        let root = machine.dir.path().to_path_buf();
        // Another file system than the source's.
        let backup = tempfile::tempdir_in("/dev/shm").unwrap();
        fs::create_dir(backup.path().join("sub")).unwrap();
        for folder in [&root.join("data"), backup.path()] {
            fs::write(folder.join("a"), "alpha").unwrap();
            fs::write(folder.join("sub/b"), vec![0; 3 << 20]).unwrap();
        }
        let check = format!(
            "backup-check --disk /dev/sdb1 --backup {}",
            backup.path().display()
        );
        let near = format!(
            "backup-check --disk /dev/sdb1 --backup {}",
            root.join("etc").display()
        );
        let holder =
            |source: &str| json!({"filesystems": [{"uuid": "O", "source": source}]}).to_string();
        let same = "the backup is on the same disk";
        for (args, found, a, code, want) in [
            (&near, holder("/dev/sdx1"), "alpha", 1, same),
            (&check, holder("/dev/sdb1[/b]"), "alpha", 1, same),
            (&check, holder("/dev/sdb2"), "alpha", 1, same),
            (
                &check,
                holder("/dev/sdx1").replace('O', "U-sdb1"),
                "alpha",
                1,
                same,
            ),
            (
                &check,
                String::new(),
                "alpha",
                1,
                "cannot tell which disk holds",
            ),
            (
                &check,
                holder("/dev/sdx1"),
                "alphX",
                1,
                "0 files missing or of another size, 1 of 2 compared differ (a)",
            ),
            (
                &check,
                holder("/dev/sdx1"),
                "alph",
                1,
                "1 files missing or of another size, 0 of 2 compared differ (a)",
            ),
            (
                &check,
                holder("/dev/sdx1"),
                "alpha",
                0,
                "Backup verified: 2 files, 2 compared byte for byte. Good for 24 h.",
            ),
        ] {
            machine.put("findmnt", &found);
            fs::write(backup.path().join("a"), a).unwrap();
            let done = machine.run(args, "");
            assert!(
                done.0 == code && done.1.contains(want),
                "{found} {a}: {}",
                done.1
            );
            assert_eq!(root.join(&RECEIPTS[1..]).exists(), code == 0);
        }
        // Other media, but mounted below the disk itself.
        let mut around = Machine::new();
        around.only(json!({"mountpoints": ["/../../../../../../../../dev"]}));
        let done = around.run(&check, "");
        assert!(done.0 == 1 && done.1.contains(same), "{}", done.1);

        let private = fs::metadata(root.join(&RECEIPTS[1..])).unwrap().mode();
        assert_eq!(private & 0o777, 0o700);
        assert!(machine
            .run("plan", "")
            .1
            .contains("verified backup 0.0 h old; "));

        machine.put("luks-sda2", BUSY);
        machine.put("hold", "");
        let resume = "apply --disk /dev/sda2 --resume";
        let mut first = machine.command(resume).spawn().unwrap();
        let wait = |ready: &dyn Fn() -> bool| {
            let begun = std::time::Instant::now();
            while !ready() {
                assert!(begun.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait(&|| root.join("log").exists());
        first.kill().unwrap();
        first.wait().unwrap();
        let second = machine.run(resume, "");
        assert!(
            second.0 == 1 && second.1.contains("one at a time"),
            "{}",
            second.1
        );
        fs::remove_file(root.join("hold")).unwrap();
        let lock = File::open(root.join(&LOCK[1..])).unwrap();
        wait(&|| lock.try_lock().is_ok());
        lock.unlock().unwrap();
        let third = machine.run(resume, "");
        let step = "cryptsetup reencrypt --resume-only /dev/sda2
";
        assert_eq!((third.0, third.2), (0, step.repeat(2)), "{}", third.1);
    }
}
