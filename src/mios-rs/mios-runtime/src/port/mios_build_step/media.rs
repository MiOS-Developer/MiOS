// AI-hint: Steps of the installers: which disk may be erased, what a signed image or release says of itself, and copying a signed archive to the stick.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step.rs, tools/install.sh, usr/libexec/mios/mios-stage-oci-archive, usr/libexec/mios/ps5/mios-ps5
use super::Step;
use crate::{
    port::mios_tailscale_sync::unquote,
    support::{run, Json, Outcome},
};
use base64::Engine;
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    os::unix::fs::FileExt,
    path::{Component, Path},
    time::Duration,
};
use tiny_http::{Method, Response};

pub const STEPS: &[Step] = &[
    ("install-target", |args| {
        ended("install-target", install_target(args))
    }),
    ("stage-archive", |args| {
        ended("mios-stage-oci-archive", stage_archive(args))
    }),
    ("largest-layer", |args| {
        ended("largest-layer", largest_layer(args))
    }),
    ("flash-disks", |args| {
        ended("flash-disks", flash_disks(args))
    }),
    ("flash-layout", |args| {
        ended("flash-layout", flash_layout(args))
    }),
    ("signed-source", |args| {
        ended("signed-source", signed_source(args))
    }),
    ("serve-folder", |args| {
        ended("serve-folder", serve_folder(args))
    }),
];

fn ended(step: &str, result: Outcome<String>) -> i32 {
    match result {
        Ok(said) => {
            print!("{said}");
            0
        }
        Err(e) => {
            eprintln!("{step}: {e}");
            1
        }
    }
}

/// BIND PORT FOLDER: answers GET and HEAD for what is in the folder, until it is stopped.
fn serve_folder(args: &[String]) -> Outcome<String> {
    let [bind, port, folder] = args else {
        return Err("usage: serve-folder BIND PORT FOLDER".into());
    };
    need(Path::new(folder).is_dir(), "the folder is no folder")?;
    let server = tiny_http::Server::http((bind.as_str(), port.parse::<u16>()?))
        .map_err(|why| format!("cannot listen on {bind} port {port}: {why}"))?;
    std::thread::scope(|scope| {
        for request in server.incoming_requests() {
            // A whole system image takes minutes, and another machine may ask meanwhile.
            scope.spawn(|| answer(request, Path::new(folder)));
        }
    });
    Ok(String::new())
}

fn answer(request: tiny_http::Request, folder: &Path) {
    let asked = request.url().split(['?', '#']).next().unwrap_or_default();
    let asked = unquote(asked);
    let parts = asked.split('/');
    let parts = parts.filter(|part| !matches!(*part, "" | "." | ".."));
    let path = folder.join(parts.collect::<std::path::PathBuf>());
    let from = request.remote_addr().map(|from| from.ip().to_string());
    let line = format!(
        "{} {} {}",
        from.unwrap_or_default(),
        request.method(),
        request.url().escape_debug()
    );
    let names = || -> std::io::Result<String> {
        let names = fs::read_dir(&path)?
            .flatten()
            .map(|entry| entry.file_name());
        let names: BTreeSet<_> = names.collect();
        let names = names.iter().map(|name| name.to_string_lossy() + "\n");
        Ok(names.collect())
    };
    let sent = if !matches!(request.method(), Method::Get | Method::Head) {
        eprintln!("{line} 501");
        request.respond(Response::empty(501))
    } else if path.is_dir() {
        eprintln!("{line} 200");
        request.respond(Response::from_string(names().unwrap_or_default()))
    } else if let Some(file) = File::open(&path).ok().filter(|_| path.is_file()) {
        eprintln!("{line} 200");
        // With its size, so that the reader can tell a cut-off copy.
        request.respond(Response::from_file(file).with_chunked_threshold(usize::MAX))
    } else {
        eprintln!("{line} 404");
        request.respond(Response::empty(404))
    };
    if let Err(why) = sent {
        eprintln!("{line}: {why}");
    }
}

fn need(ok: bool, why: &str) -> Outcome<()> {
    ok.then_some(()).ok_or_else(|| why.into())
}

fn stdin() -> Outcome<String> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

/// Text without control characters or unusual spaces.
fn plain(text: &str) -> bool {
    let odd = |c: char| c.is_control() || (c.is_whitespace() && c != ' ');
    !text.trim().is_empty() && !text.chars().any(odd)
}

/// A text field, trimmed; empty when it is null or missing.
fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default().trim()
}

/// The same where a field that is missing or no text may hide what the disk holds.
fn told<'a>(row: &'a Value, key: &str) -> Outcome<&'a str> {
    match &row[key] {
        Value::String(text) => Ok(text.trim()),
        Value::Null if row.get(key).is_some() => Ok(""),
        _ => Err(format!("lsblk does not say the {key} of {}", row["path"]).into()),
    }
}

/// The disks lsblk lists. An answer without a list is an error.
fn disks(listing: &Value) -> Outcome<Vec<&Value>> {
    let rows = listing["blockdevices"].as_array();
    let rows = rows.ok_or("lsblk gave no list of devices")?;
    Ok(rows.iter().filter(|row| row["type"] == "disk").collect())
}

/// A disk and its partitions; None when something is built on top of a partition.
fn parts(disk: &Value) -> Option<Vec<&Value>> {
    let children = match disk.get("children") {
        None => &[][..],
        Some(list) => list.as_array()?,
    };
    let simple = |part: &Value| {
        let below = part.get("children").filter(|below| !below.is_null());
        part["type"] == "part" && below.is_none_or(|below| below == &json!([]))
    };
    children
        .iter()
        .all(simple)
        .then(|| std::iter::once(disk).chain(children).collect())
}

/// Writable, and lsblk says that nothing of it is mounted.
fn unused(part: &Value) -> bool {
    let mounts = part["mountpoints"].as_array();
    part["ro"] == false
        && mounts.is_some_and(|list| {
            list.iter()
                .all(|at| at.is_null() || at.as_str() == Some(""))
        })
}

/// DEVICE SEQUENCE PLAN LSBLK ARCHIVE-DEVICE REPO-DEVICE: the identity of the disk that is to be erased, as one JSON
/// line, or a refusal. PLAN is the dry run of `mios-install disk`; the last two hold the archive and this source.
fn install_target(args: &[String]) -> Outcome<String> {
    let [device, sequence, plan, listing, archive, repo] = args else {
        return Err("needs DEVICE SEQUENCE PLAN LSBLK ARCHIVE-DEVICE REPO-DEVICE".into());
    };
    let (plan, listing): (Value, Value) =
        (serde_json::from_str(plan)?, serde_json::from_str(listing)?);
    let rows = disks(&listing)?;
    let target = &plan["target"];
    let refused = "Unsafe, ambiguous or unavailable installer target";
    let known = !archive.is_empty() && !repo.is_empty() && sequence.parse::<u64>()? > 0;
    need(known, refused)?;
    let mut same = rows.iter().filter(|row| row["path"] == device.as_str());
    let (Some(disk), None) = (same.next(), same.next()) else {
        return Err(refused.into());
    };
    let planned = plan["status"] == "success"
        && plan["dry_run"] == true
        && plan["executed"] == false
        && target["device_path"] == device.as_str()
        && target["status"] == "eligible"
        && target["is_current_boot"] == false
        && target["is_removable"] == false
        && plain(target["serial"].as_str().unwrap_or_default());
    let size = disk["size"].as_u64().unwrap_or(0);
    let real = disk["rm"] == false && size > 0 && target["size_bytes"].as_u64() == Some(size);
    need(planned && real, refused)?;
    let mut named = false;
    for key in ["serial", "wwn"] {
        if !told(disk, key)?.is_empty() {
            named = true;
            let count = rows.iter().filter(|row| row[key] == disk[key]).count();
            need(count == 1, refused)?;
        }
    }
    need(named, refused)?;
    for part in parts(disk).ok_or(refused)? {
        let number = part["maj:min"].as_str().ok_or(refused)?;
        need(number != archive && number != repo && unused(part), refused)?;
        for key in ["label", "partlabel"] {
            let label = told(part, key)?.to_lowercase();
            let media = ["mios-repo", "mios-data", "mios-field", "ventoy", "vtoyefi"];
            need(!media.contains(&label.as_str()), refused)?;
        }
    }
    let identity = json!([
        device,
        sequence,
        disk["maj:min"],
        target["model"],
        target["serial"],
        disk["serial"],
        disk["wwn"],
        size
    ]);
    Ok(serde_json::from_value::<Json>(identity)?.dumps(false, true) + "\n")
}

/// LISTING of `podman history --format json` on stdin: the bytes of the largest layer.
fn largest_layer(args: &[String]) -> Outcome<String> {
    need(args.is_empty(), "takes no argument")?;
    let layers: Vec<Value> = serde_json::from_str(&stdin()?)?;
    let size = |layer: &Value| layer["size"].as_u64().or(layer["Size"].as_u64());
    let largest = layers.iter().filter_map(size).max();
    Ok(format!("{}\n", largest.ok_or("no layer has a size")?))
}

/// STICK STICK-MODEL DISK DISK-MODEL, lsblk's listing on stdin: both disks are there, not in use, and the only ones of
/// their model and hardware id. Prints who they are as one JSON line.
fn flash_disks(args: &[String]) -> Outcome<String> {
    let [stick, stick_model, disk, disk_model] = args else {
        return Err("needs STICK STICK-MODEL DISK DISK-MODEL".into());
    };
    let listing: Value = serde_json::from_str(&stdin()?)?;
    flash_pair(&listing, (stick, stick_model), (disk, disk_model))
}

fn flash_pair(listing: &Value, stick: (&str, &str), disk: (&str, &str)) -> Outcome<String> {
    let rows = disks(listing)?;
    let id = |row: &Value| {
        let wwn = field(row, "wwn");
        let id = if wwn.is_empty() {
            field(row, "serial")
        } else {
            wwn
        };
        id.to_owned()
    };
    let number = |value: &Value| {
        value
            .as_u64()
            .or_else(|| value.as_str()?.trim().parse().ok())
    };
    let find = |(path, model): (&str, &str)| -> Outcome<Value> {
        need(plain(model), "invalid model")?;
        let mut same = rows.iter().filter(|row| field(row, "model") == model);
        let (Some(row), None) = (same.next(), same.next()) else {
            return Err(format!("wrong or ambiguous disk model: {model}").into());
        };
        let there = row["path"] == path;
        need(there, &format!("wrong or ambiguous disk model: {model}"))?;
        let own = id(row);
        need(
            plain(&own) && row["tran"] == "usb" && number(&row["log-sec"]) == Some(512),
            "expected an identified USB disk with 512-byte sectors",
        )?;
        let count = rows.iter().filter(|row| id(row) == own).count();
        need(count == 1, "ambiguous hardware identity")?;
        let parts = parts(row).filter(|parts| parts.iter().all(|part| part["ro"] == false));
        let parts = parts.ok_or("device is read-only or has active holders")?;
        need(
            parts.into_iter().all(unused),
            "mounted or uninspectable disk, including a possible source filesystem",
        )?;
        let size = number(&row["size"]).ok_or("a disk without a size")?;
        let place = row["maj:min"]
            .as_str()
            .ok_or("a disk without a device number")?;
        Ok(json!([path, model, own, place, size]))
    };
    let (first, second) = (find(stick)?, find(disk)?);
    need(first[3] != second[3] && first[0] != second[0], "same disk")?;
    Ok(format!("{}\n", json!([first, second])))
}

/// DISK SECTORS TABLE-SECTOR TAIL LABEL: the disk holds exactly the table that `mios-ps5 m2-init` writes. Prints the
/// first and last sector of its one partition and a digest of the table.
fn flash_layout(args: &[String]) -> Outcome<String> {
    let [path, sectors, base, tail, label] = args else {
        return Err("needs DISK SECTORS TABLE-SECTOR TAIL LABEL".into());
    };
    let (sectors, base, tail): (u64, u64, u64) = (sectors.parse()?, base.parse()?, tail.parse()?);
    let disk = File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let place = table(&disk, sectors, base, tail, label)?;
    let (start, end, digest) = place.ok_or("invalid or corrupt PS5 m2-init geometry")?;
    Ok(format!("{start} {end} {digest}\n"))
}

fn table(
    disk: &File,
    sectors: u64,
    base: u64,
    tail: u64,
    label: &str,
) -> Outcome<Option<(u64, u64, String)>> {
    let number = |bytes: &[u8]| {
        let digits = bytes.iter().rev();
        digits.fold(0, |sum, byte| sum << 8 | u64::from(*byte))
    };
    let crc = |parts: &[&[u8]]| {
        let mut crc = flate2::Crc::new();
        parts.iter().for_each(|part| crc.update(part));
        u64::from(crc.sum())
    };
    let Some(last) = sectors
        .checked_sub(tail + 1)
        .filter(|last| *last > base + 20)
    else {
        return Ok(None);
    };
    let primary = base + 1;
    let (first, limit) = (primary + 9, last - 9);
    // The header at `at` and its entries: the disk's id and the entries, None when a field is not as written.
    let header = |at: u64, other: u64, entries_at: u64| -> Outcome<Option<Vec<u8>>> {
        let (mut raw, mut entries) = ([0; 92], [0; 4096]);
        disk.read_exact_at(&mut raw, at * 512)?;
        disk.read_exact_at(&mut entries, entries_at * 512)?;
        let fields = [
            (8..12, 0x10000),
            (12..16, 92),
            (16..20, crc(&[&raw[..16], &[0; 4], &raw[20..]])),
            (20..24, 0),
            (24..32, at),
            (32..40, other),
            (40..48, first),
            (48..56, limit),
            (72..80, entries_at),
            (80..84, 32),
            (84..88, 128),
            (88..92, crc(&[&entries])),
        ];
        let written = fields
            .into_iter()
            .all(|(bytes, wanted)| number(&raw[bytes]) == wanted);
        let one = entries[128..].iter().all(|byte| *byte == 0);
        let good = raw.starts_with(b"EFI PART") && written && one;
        Ok(good.then(|| [&raw[56..72], &entries[..]].concat()))
    };
    let Some(whole) = header(primary, last, primary + 1)? else {
        return Ok(None);
    };
    if header(last, primary, last - 8)?.as_ref() != Some(&whole) {
        return Ok(None);
    }
    let (id, entry) = whole.split_at(16);
    // 0fc63daf-8483-4772-8e79-3d69d8477de4, a Linux file system, in the byte order of the table.
    const LINUX: [u8; 16] = [
        0xaf, 0x3d, 0xc6, 0x0f, 0x83, 0x84, 0x72, 0x47, 0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d,
        0xe4,
    ];
    let units = entry[56..128].as_chunks().0.iter();
    let name: Vec<u16> = units.map(|pair| u16::from_le_bytes(*pair)).collect();
    let name = String::from_utf16(&name).unwrap_or_default();
    let (start, end) = (number(&entry[32..40]), number(&entry[40..48]));
    let good = entry[..16] == LINUX
        && id.iter().any(|byte| *byte != 0)
        && entry[16..32].iter().any(|byte| *byte != 0)
        && number(&entry[48..56]) == 0
        && name.trim_end_matches('\0') == label
        && start == first.div_ceil(2048) * 2048
        && end + 1 == (limit + 1) / 2048 * 2048
        && start < end;
    Ok(good.then(|| (start, end, format!("{:x}", Sha256::digest(&whole)))))
}

/// DIGEST REVISION, the checked attestations on stdin: one of them says that this image was built from this revision.
fn signed_source(args: &[String]) -> Outcome<String> {
    let [digest, revision] = args else {
        return Err("needs DIGEST REVISION".into());
    };
    for line in stdin()?.lines() {
        let envelope: Value = serde_json::from_str(line)?;
        let payload = envelope["payload"].as_str().ok_or("no payload")?;
        let payload = base64::engine::general_purpose::STANDARD.decode(payload)?;
        if says(&serde_json::from_slice(&payload)?, digest, revision) {
            return Ok(String::new());
        }
    }
    Err("no matching signed PS5 provenance".into())
}

fn says(statement: &Value, digest: &str, revision: &str) -> bool {
    let source = &statement["predicate"]["buildDefinition"]["externalParameters"]["source"];
    let home = field(source, "uri").to_lowercase();
    let homes = [
        "https://github.com/mios-dev/mios",
        "https://github.com/mios-developer/mios",
    ];
    let subjects = statement["subject"].as_array();
    statement["predicateType"] == "https://slsa.dev/provenance/v1"
        && homes.contains(&home.strip_suffix(".git").unwrap_or(&home))
        && source["digest"]["sha1"] == revision
        && subjects.is_some_and(|list| list.iter().any(|one| one["digest"]["sha256"] == digest))
}

/// ARCHIVE DATA-ROOT TARGET LABEL [REPO]: copies the archive to TARGET, if the signed manifest.json in DATA-ROOT names
/// exactly this file for exactly the release in REPO. The old file stays until the new one is checked.
fn stage_archive(args: &[String]) -> Outcome<String> {
    let [archive, root, target, label, repo @ ..] = args else {
        return Err("needs ARCHIVE DATA-ROOT TARGET LABEL [REPO]".into());
    };
    let beside = Path::new(root).join("../MiOS-Repo");
    let repo = match repo.first().filter(|repo| !repo.is_empty()) {
        Some(repo) => Path::new(repo),
        None if beside.is_dir() => &beside,
        None => Path::new("/mnt/mios-repo"),
    };
    let files = [archive, root, target].map(Path::new);
    stage(files, label, repo, authentic).map(|()| String::new())
}

/// Whether one of this system's own keys signed the manifest. Keys on the stick prove nothing.
fn authentic(document: &[u8], bundle: &[u8]) -> Outcome<bool> {
    let folder = tempfile::tempdir()?;
    let paths = ["manifest", "bundle"].map(|name| folder.path().join(name).display().to_string());
    fs::write(&paths[0], document)?;
    fs::write(&paths[1], bundle)?;
    for name in ["mios-cosign.pub", "mios-cosign-backup.pub"] {
        let key = format!("/usr/share/pki/containers/{name}");
        if !Path::new(&key).is_file() {
            continue;
        }
        let words = ["cosign", "verify-blob", "--offline", "--key", &key];
        let words = [&words[..], &["--bundle", &paths[1], &paths[0]]].concat();
        let done = run(&words, Some(b""), Some(Duration::from_secs(60)))?;
        if done.code == 0 && !done.timed_out {
            return Ok(true);
        }
        std::io::stderr().write_all(&done.stderr)?;
    }
    Ok(false)
}

/// A file itself, never what a link points to.
fn real_file(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|file| file.is_file())
}

/// Any JSON in which no object names a field twice. The other readers keep the last of two.
struct Unique;

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> Visitor<'de> for Visit {
            type Value = Unique;
            fn expecting(&self, to: &mut std::fmt::Formatter) -> std::fmt::Result {
                to.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_str<E>(self, _: &str) -> Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Unique, A::Error> {
                while list.next_element::<Unique>()?.is_some() {}
                Ok(Unique)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
                let mut names = BTreeSet::new();
                while let Some((name, Unique)) = map.next_entry::<String, Unique>()? {
                    if !names.insert(name) {
                        return Err(A::Error::custom("duplicate manifest fields"));
                    }
                }
                Ok(Unique)
            }
        }
        from.deserialize_any(Visit)
    }
}

pub(in crate::port) fn stage(
    [archive, root, target]: [&Path; 3],
    label: &str,
    repo: &Path,
    authentic: fn(&[u8], &[u8]) -> Outcome<bool>,
) -> Outcome<()> {
    let (root, target) = (std::path::absolute(root)?, std::path::absolute(target)?);
    let below = target
        .strip_prefix(&root)
        .map_err(|_| "unsafe archive path")?;
    let simple = below
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let named = below.components().next().is_some();
    need(!label.is_empty() && simple && named, "unsafe archive path")?;
    let manifest = root.join("manifest.json");
    let signature = root.join("manifest.json.bundle");
    need(
        target != manifest && target != signature && !root.is_symlink(),
        "unsafe release destination",
    )?;
    let metadata = real_file(&manifest) && real_file(&signature);
    need(metadata, "missing signed release metadata")?;
    let (document, bundle) = (fs::read(&manifest)?, fs::read(&signature)?);
    let trusted = authentic(&document, &bundle)?;
    need(trusted, "unauthenticated release manifest")?;

    let text = std::str::from_utf8(&document)?;
    serde_json::from_str::<Unique>(text)?;
    let record: Value = serde_json::from_str(text)?;
    let entry = &record["oci_archive"];
    let hex = |text: &str, length| {
        let digit = |c: u8| matches!(c, b'0'..=b'9' | b'a'..=b'f');
        text.len() == length && text.bytes().all(digit)
    };
    let word = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let commit = word(&record["release_commit"]);
    let approved = record["gate_passed"] == true && hex(&commit, 40);
    need(approved, "release has no approved commit")?;
    let wanted = word(&entry["sha256"]);
    let path = format!("{label}/{}", below.to_str().ok_or("unsafe archive path")?);
    need(
        entry["path"] == path && hex(&wanted, 64),
        "archive path or digest mismatch",
    )?;

    let release = repo.join("RELEASE.txt");
    need(real_file(&release), "missing Field RELEASE.txt")?;
    let release_bytes = fs::read(&release)?;
    let lines: Vec<&str> = std::str::from_utf8(&release_bytes)?.lines().collect();
    let first = |line: usize| lines.get(line)?.split_whitespace().next();
    let digest = format!("{:x}", Sha256::digest(&release_bytes));
    let same = record["release_sha256"] == digest
        && lines.len() == 2
        && first(0) == Some(&commit)
        && first(1).is_some_and(|other| record["bootstrap_commit"] == other);
    need(same, "different Field release")?;
    need(real_file(archive), "invalid archive source")?;
    let mut parent = root.clone();
    let folders = below.parent().into_iter().flat_map(Path::components);
    for part in folders {
        parent.push(part);
        need(
            !parent.is_symlink() && parent.is_dir(),
            "unsafe or absent archive directory",
        )?;
    }
    let free = !target.is_symlink() && !target.exists();
    need(free || real_file(&target), "invalid archive destination")?;

    // Removed again unless it is moved into place.
    let mut pending = tempfile::Builder::new()
        .prefix(".mios-")
        .tempfile_in(&parent)?;
    std::io::copy(&mut File::open(archive)?, &mut pending)?;
    pending.as_file().sync_all()?;
    let mut sum = Sha256::new();
    let size = std::io::copy(&mut File::open(pending.path())?, &mut sum)?;
    let whole = size > 0
        && (entry["size_bytes"].is_null() || entry["size_bytes"] == size)
        && format!("{:x}", sum.finalize()) == wanted;
    need(whole, "copied archive does not match the signed manifest")?;
    let unchanged = fs::read(&manifest)? == document
        && fs::read(&signature)? == bundle
        && fs::read(&release)? == release_bytes;
    need(unchanged, "release changed during copy")?;
    pending.persist(&target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(path: &str, id: &str) -> Value {
        json!({"path": path, "type": "disk", "rm": false, "ro": false, "size": 1024, "model": format!("M {id}"),
            "serial": id, "wwn": null, "maj:min": format!("8:{}", id.len()), "mountpoints": [null],
            "label": null, "partlabel": null, "tran": "usb", "log-sec": 512})
    }

    /// `row` with these fields changed.
    fn with(row: &Value, changes: Value) -> Value {
        let mut row = row.clone();
        for (key, value) in changes.as_object().unwrap() {
            row[key] = value.clone();
        }
        row
    }

    #[test]
    fn only_the_approved_whole_disk_may_be_installed_to() {
        let own = disk("/dev/example", "test-ID");
        let part = |more| {
            let part = with(&own, json!({"type": "part", "maj:min": "8:9"}));
            with(&own, json!({"children": [with(&part, more)]}))
        };
        let try_it = |rows: Value, sequence: &str, target: Value, plan: Value| {
            let chosen = json!({"device_path": "/dev/example", "status": "eligible", "model": "example",
                "size_bytes": 1024, "serial": "test-ID", "is_current_boot": false, "is_removable": false});
            let whole = json!({"target": with(&chosen, target), "status": "success", "executed": false, "dry_run": true});
            let words = [
                "/dev/example",
                sequence,
                &with(&whole, plan).to_string(),
                &json!({"blockdevices": rows}).to_string(),
                "8:1",
                "8:2",
            ];
            install_target(&words.map(str::to_owned))
        };
        let same = json!({});
        let mut unlabelled = own.clone();
        unlabelled.as_object_mut().unwrap().remove("label");
        let good = try_it(json!([own]), "1", same.clone(), same.clone()).unwrap();
        let wanted = r#"["/dev/example", "1", "8:7", "example", "test-ID", "test-ID", null, 1024]"#;
        assert_eq!(good, format!("{wanted}\n"));
        assert_ne!(
            good,
            try_it(json!([own]), "2", same.clone(), same.clone()).unwrap()
        );
        assert!(try_it(json!([part(json!({}))]), "1", same.clone(), same.clone()).is_ok());
        for rows in [
            json!([]),
            json!([own, with(&own, json!({"path": "/dev/other"}))]),
            json!([with(&own, json!({"mountpoints": ["/boot"]}))]),
            json!([with(&own, json!({"mountpoints": null}))]),
            json!([with(&own, json!({"label": "MiOS-Field"}))]),
            json!([with(&own, json!({"serial": null}))]),
            json!([part(json!({"maj:min": "8:1"}))]),
            json!([part(json!({"type": "crypt"}))]),
            json!([part(json!({"partlabel": "VTOYEFI"}))]),
            json!([part(json!({"children": [{"type": "crypt"}]}))]),
            // What lsblk leaves unsaid may be what the disk holds.
            json!([with(&own, json!({"label": 5}))]),
            json!([with(&own, json!({"wwn": [""]}))]),
            json!([with(&own, json!({"children": 1}))]),
            json!([part(json!({"children": 1}))]),
            json!([unlabelled]),
        ] {
            let told = try_it(rows.clone(), "1", same.clone(), same.clone());
            assert!(told.is_err(), "{rows}");
        }
        for (target, plan) in [
            (json!({"is_current_boot": true}), json!({})),
            (json!({"serial": ""}), json!({})),
            (json!({"size_bytes": 1025}), json!({})),
            (json!({}), json!({"executed": true})),
        ] {
            assert!(
                try_it(json!([own]), "1", target.clone(), plan).is_err(),
                "{target}"
            );
        }
        assert!(try_it(json!([own]), "0", same.clone(), same).is_err());
    }

    #[test]
    fn only_the_named_unused_pair_may_be_flashed() {
        let (stick, disk) = (disk("/dev/a", "one"), disk("/dev/b", "other"));
        let names = (("/dev/a", "M one"), ("/dev/b", "M other"));
        let pair = |rows: Value| flash_pair(&json!({"blockdevices": rows}), names.0, names.1);
        let wanted =
            r#"[["/dev/a","M one","one","8:3",1024],["/dev/b","M other","other","8:5",1024]]"#;
        assert_eq!(pair(json!([stick, disk])).unwrap(), format!("{wanted}\n"));
        for (rows, why) in [
            (json!([stick]), "wrong or ambiguous disk model: M other"),
            (
                json!([stick, stick, disk]),
                "wrong or ambiguous disk model: M one",
            ),
            (
                json!([stick, with(&disk, json!({"path": "/dev/c"}))]),
                "wrong or ambiguous disk model: M other",
            ),
            (
                json!([with(&stick, json!({"tran": "sata"})), disk]),
                "expected an identified USB",
            ),
            (
                json!([with(&stick, json!({"log-sec": 4096})), disk]),
                "expected an identified USB",
            ),
            (
                json!([with(&stick, json!({"wwn": "other"})), disk]),
                "ambiguous hardware identity",
            ),
            (
                json!([with(&stick, json!({"ro": true})), disk]),
                "read-only or has active holders",
            ),
            (
                json!([with(&stick, json!({"mountpoints": ["/x"]})), disk]),
                "mounted or uninspectable",
            ),
        ] {
            let told = pair(rows).unwrap_err().to_string();
            assert!(told.contains(why), "{told}");
        }
    }

    #[test]
    fn only_the_table_that_m2_init_writes_is_accepted() {
        let (sectors, base, tail, label) = (40960u64, 64u64, 33u64, "root");
        let (primary, last) = (base + 1, sectors - tail - 1);
        let (first, limit) = (primary + 9, last - 9);
        let write = |change: fn(&mut Vec<u8>)| {
            let mut entry = vec![0; 4096];
            let kind = "af3dc60f838472478e793d69d8477de4";
            for at in 0..16 {
                entry[at] = u8::from_str_radix(&kind[2 * at..2 * at + 2], 16).unwrap();
            }
            entry[16] = 7;
            entry[32..40].copy_from_slice(&2048u64.to_le_bytes());
            entry[40..48].copy_from_slice(&((limit + 1) / 2048 * 2048 - 1).to_le_bytes());
            for (at, unit) in label.encode_utf16().enumerate() {
                entry[56 + 2 * at..58 + 2 * at].copy_from_slice(&unit.to_le_bytes());
            }
            change(&mut entry);
            let crc = |bytes: &[u8]| {
                let mut crc = flate2::Crc::new();
                crc.update(bytes);
                crc.sum()
            };
            let file = tempfile::tempfile().unwrap();
            file.set_len(sectors * 512).unwrap();
            for (at, other, entries) in [(primary, last, primary + 1), (last, primary, last - 8)] {
                let mut raw = b"EFI PART\0\0\x01\0\x5c\0\0\0\0\0\0\0\0\0\0\0".to_vec();
                for value in [at, other, first, limit] {
                    raw.extend(value.to_le_bytes());
                }
                raw.extend([9; 16]);
                raw.extend(entries.to_le_bytes());
                for value in [32, 128, crc(&entry)] {
                    raw.extend(u32::to_le_bytes(value));
                }
                let sum = crc(&raw);
                raw[16..20].copy_from_slice(&sum.to_le_bytes());
                file.write_all_at(&raw, at * 512).unwrap();
                file.write_all_at(&entry, entries * 512).unwrap();
            }
            file
        };
        let read = |file: &File| table(file, sectors, base, tail, label).unwrap();
        let good = write(|_| ());
        let (start, end, _) = read(&good).unwrap();
        assert_eq!((start, end), (2048, 38911));
        for change in [
            (|entry| entry[0] = 0) as fn(&mut Vec<u8>),
            |entry| entry[16] = 0,
            |entry| entry[33] = 0,
            |entry| entry[48] = 1,
            |entry| entry[56] = b'x',
            |entry| entry[128] = 1,
        ] {
            assert!(read(&write(change)).is_none());
        }
        // A fault in either header or either table is found.
        for sector in [primary, primary + 1, last - 8, last] {
            let broken = write(|_| ());
            broken.write_all_at(b"!", sector * 512).unwrap();
            assert!(read(&broken).is_none(), "{sector}");
        }
        assert!(table(&good, 60, base, tail, label).unwrap().is_none());
    }

    #[test]
    fn provenance_names_the_image_the_source_and_the_revision() {
        let statement = |home: &str| {
            json!({"predicateType": "https://slsa.dev/provenance/v1", "subject": [{"digest": {"sha256": "d"}}],
            "predicate": {"buildDefinition": {"externalParameters": {"source": {"uri": home, "digest": {"sha1": "r"}}}}}})
        };
        let good = statement("https://github.com/mios-dev/MiOS.git");
        assert!(says(&good, "d", "r"));
        assert!(!says(&good, "x", "r") && !says(&good, "d", "x"));
        assert!(!says(&statement("https://github.com/other/MiOS"), "d", "r"));
    }

    #[test]
    fn a_restage_accepts_only_the_signed_archive() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        for name in ["data/images", "repo"] {
            fs::create_dir_all(at(name)).unwrap();
        }
        let (archive, target) = (at("new.tar"), at("data/images/mios.tar"));
        let (commit, other) = ("a".repeat(40), "c".repeat(40));
        let release = format!("{commit} mios\n{other} bootstrap\n");
        let digest = |text: &str| format!("{:x}", Sha256::digest(text));
        let record = json!({"gate_passed": true, "release_commit": commit, "bootstrap_commit": other,
            "release_sha256": digest(&release),
            "oci_archive": {"path": "MiOS-Data/images/mios.tar", "sha256": digest("new"), "size_bytes": 3}});
        let reset = || {
            fs::write(&archive, "new").unwrap();
            fs::write(&target, "old").unwrap();
            fs::write(at("repo/RELEASE.txt"), &release).unwrap();
            fs::write(at("data/manifest.json"), record.to_string()).unwrap();
            fs::write(at("data/manifest.json.bundle"), "signature").unwrap();
        };
        let go = |signed: fn(&[u8], &[u8]) -> Outcome<bool>| {
            let data = at("data");
            let files = [&archive, &data, &target].map(|path| path.as_path());
            stage(files, "MiOS-Data", &at("repo"), signed)
        };
        type Change<'a> = &'a dyn Fn();
        let manifest = |text: String| fs::write(at("data/manifest.json"), text).unwrap();
        let changes: [(&str, Change); 7] = [
            ("does not match the signed manifest", &|| {
                fs::write(&archive, "bad").unwrap()
            }),
            ("different Field release", &|| {
                fs::write(at("repo/RELEASE.txt"), "b").unwrap()
            }),
            ("missing signed release metadata", &|| {
                fs::remove_file(at("data/manifest.json.bundle")).unwrap()
            }),
            ("duplicate manifest fields", &|| {
                manifest(
                    record
                        .to_string()
                        .replacen('{', "{\"gate_passed\": true, ", 1),
                )
            }),
            ("duplicate manifest fields", &|| {
                manifest(
                    record
                        .to_string()
                        .replace("\"size_bytes\":3", "\"size_bytes\":3,\"size_bytes\":3"),
                )
            }),
            ("no approved commit", &|| {
                manifest(with(&record, json!({"gate_passed": 1})).to_string())
            }),
            ("archive path or digest mismatch", &|| {
                manifest(record.to_string().replace("images/mios", "images/other"))
            }),
        ];
        reset();
        let told = go(|_, _| Ok(false)).unwrap_err().to_string();
        assert_eq!(told, "unauthenticated release manifest");
        for (why, change) in changes {
            reset();
            change();
            let told = go(|_, _| Ok(true)).unwrap_err().to_string();
            assert!(told.contains(why), "{told}");
            assert_eq!(fs::read_to_string(&target).unwrap(), "old", "{why}");
            assert_eq!(fs::read_dir(at("data/images")).unwrap().count(), 1, "{why}");
        }
        reset();
        go(|_, _| Ok(true)).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    }
}
