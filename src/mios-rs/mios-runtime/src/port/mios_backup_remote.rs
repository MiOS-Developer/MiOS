// AI-hint: Backs up a directory as deduplicated Zstandard chunks plus a manifest, sent by local copy, rsync or rclone.
// AI-related: usr/libexec/mios/storage/mios-backup-remote, usr/lib/systemd/system/mios-backup-remote.service
use crate::support::{float_repr, Json, Outcome};
use sha2::{Digest, Sha256};
use std::{
    collections::{btree_map::Entry, BTreeMap, HashSet},
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

pub const TOOLS: &[crate::Tool] = &[("mios-backup-remote", main)];

const ZSTD_MAGIC: &[u8] = b"\x28\xb5\x2f\xfd";
const USAGE: &str = "\
usage: mios-backup-remote [-h] [--source SOURCE] [--dest DEST]
                          [--backend {auto,rsync,rclone,local}]
                          [--manifest-dir MANIFEST_DIR]
                          [--chunk-size CHUNK_SIZE] [--zstd-level ZSTD_LEVEL]
                          [--retention-count RETENTION_COUNT] [--dry-run]
                          [--verify] [--json]
";
const HELP: &str = "
MiOS Remote Delta Snapshot Backup Synchronizer

options:
  -h, --help            show this help message and exit
  --source SOURCE       Source directory to back up
  --dest, --remote DEST
                        Remote backup destination endpoint
  --backend {auto,rsync,rclone,local}
                        Sync transport backend
  --manifest-dir MANIFEST_DIR
                        Local manifest repository
  --chunk-size CHUNK_SIZE
                        Chunk size in bytes (default 4MB)
  --zstd-level ZSTD_LEVEL
                        zstd compression level
  --retention-count RETENTION_COUNT
                        Number of snapshot manifests to retain
  --dry-run             Calculate delta without transferring
  --verify              Verify remote manifest after sync
  --json                Output results in JSON format
";

struct Args {
    source: PathBuf,
    dest: String,
    backend: String,
    manifest_dir: PathBuf,
    chunk_size: u64,
    zstd_level: i64,
    retention: i64,
    dry_run: bool,
    verify: bool,
    json: bool,
}

/// None asks for the help text. A long option may be shortened to any unambiguous prefix.
fn parse(args: &[String]) -> Result<Option<Args>, String> {
    const OPTIONS: &str = "--source --dest --remote --backend --manifest-dir --chunk-size \
        --zstd-level --retention-count --dry-run --verify --json --help";
    let mut out = Args {
        source: "/var/lib/mios/backups".into(),
        dest: "/var/lib/mios/remote-backups".into(),
        backend: "auto".into(),
        manifest_dir: "/var/lib/mios/backups/.manifests".into(),
        chunk_size: 4 << 20,
        zstd_level: 3,
        retention: 7,
        dry_run: false,
        verify: false,
        json: false,
    };
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        if arg == "-h" {
            return Ok(None);
        }
        let (typed, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let named = |test: &dyn Fn(&str) -> bool| -> Vec<&str> {
            OPTIONS.split(' ').filter(|option| test(option)).collect()
        };
        let mut found = named(&|option| option == typed);
        if found.is_empty() && typed.len() > 2 {
            found = named(&|option| option.starts_with(typed));
        }
        let option = match found[..] {
            [one] => one,
            [] => return Err(format!("unrecognized arguments: {arg}")),
            _ => {
                return Err(format!(
                    "ambiguous option: {arg} could match {}",
                    found.join(", ")
                ))
            }
        };
        if matches!(option, "--dry-run" | "--verify" | "--json" | "--help") {
            if let Some(value) = inline {
                return Err(format!(
                    "argument {option}: ignored explicit argument '{value}'"
                ));
            }
            match option {
                "--dry-run" => out.dry_run = true,
                "--verify" => out.verify = true,
                "--json" => out.json = true,
                _ => return Ok(None),
            }
            continue;
        }
        let is_value =
            |next: &&String| !next.starts_with('-') || *next == "-" || next.parse::<f64>().is_ok();
        let value = inline
            .or_else(|| rest.next_if(is_value).cloned())
            .ok_or_else(|| format!("argument {option}: expected one argument"))?;
        // Digits may be grouped as in 4_194_304.
        let number = || {
            let grouped = |text: &str| text.split('_').all(|part| part.ends_with(char::is_numeric));
            Some(value.trim())
                .filter(|text| grouped(text))
                .and_then(|text| text.replace('_', "").parse::<i64>().ok())
                .ok_or_else(|| format!("argument {option}: invalid int value: '{value}'"))
        };
        match option {
            "--source" => out.source = value.into(),
            "--manifest-dir" => out.manifest_dir = value.into(),
            "--zstd-level" => out.zstd_level = number()?,
            "--retention-count" => out.retention = number()?,
            // A size of 0 would record every file as empty and still report success.
            "--chunk-size" => {
                out.chunk_size = u64::try_from(number()?)
                    .ok()
                    .filter(|size| *size > 0)
                    .ok_or_else(|| format!("argument {option}: must be at least 1"))?
            }
            "--backend" if !["auto", "rsync", "rclone", "local"].contains(&value.as_str()) => {
                return Err(format!(
                    "argument --backend: invalid choice: '{value}' (choose from auto, rsync, rclone, local)"
                ))
            }
            "--backend" => out.backend = value,
            _ => out.dest = value,
        }
    }
    Ok(Some(out))
}

/// Ctrl-C must still remove the staging directory, so it is noted here and acted on between chunks.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn note_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

fn check_interrupt() -> Outcome<()> {
    if INTERRUPTED.load(Ordering::Relaxed) {
        return Err("interrupted".into());
    }
    Ok(())
}

fn on<E: std::fmt::Display>(path: &Path) -> impl FnOnce(E) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

struct Snapshot {
    /// The file, offset and length of the first copy of each distinct chunk.
    chunks: BTreeMap<String, (PathBuf, u64, usize)>,
    files: i64,
    bytes: i64,
    manifest: Json,
}

/// Regular files below `source`, each directory's own files (by name) before its subdirectories.
/// Symlinks are left out, and so is a directory that cannot be read.
fn walk(source: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![source.to_owned()];
    while let Some(dir) = pending.pop() {
        let (mut here, mut below) = (Vec::new(), Vec::new());
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => below.push(entry.path()),
                Ok(kind) if kind.is_file() => here.push(entry.path()),
                _ => {}
            }
        }
        here.sort();
        files.append(&mut here);
        pending.extend(below.into_iter().rev());
    }
    files
}

fn snapshot(source: &Path, id: &str, chunk_size: u64) -> Outcome<Snapshot> {
    let created = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false);
    let mut absolute = PathBuf::new();
    for part in std::env::current_dir()?.join(source).components() {
        match part {
            std::path::Component::ParentDir => drop(absolute.pop()),
            part => absolute.push(part),
        }
    }
    let (mut files, mut index, mut chunks) = (Vec::new(), Vec::new(), BTreeMap::new());
    let (mut total_bytes, mut total_chunks) = (0, 0);
    let mut data = Vec::new();
    for path in walk(source) {
        // Hashing takes time: a file that has since gone, or is no longer regular, is not in the snapshot.
        if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let relative = path.strip_prefix(source)?;
        let name = relative.to_str().map_or_else(
            || {
                relative
                    .as_os_str()
                    .as_encoded_bytes()
                    .escape_ascii()
                    .to_string()
            },
            str::to_owned,
        );
        let file = File::open(&path).map_err(on(&path))?;
        let meta = file.metadata().map_err(on(&path))?;
        let mut rows = Vec::new();
        let mut offset = 0;
        loop {
            data.clear();
            let length = (&file)
                .take(chunk_size)
                .read_to_end(&mut data)
                .map_err(on(&path))?;
            if length == 0 {
                break;
            }
            let digest = hash(&data);
            rows.push(dict([
                ("index", Json::Int(rows.len() as i64)),
                ("offset", Json::Int(offset as i64)),
                ("length", Json::Int(length as i64)),
                ("sha256", Json::Str(digest.clone())),
            ]));
            if let Entry::Vacant(slot) = chunks.entry(digest) {
                let place = dict([
                    ("file", Json::Str(name.clone())),
                    ("offset", Json::Int(offset as i64)),
                    ("length", Json::Int(length as i64)),
                ]);
                index.push((slot.key().clone(), place));
                slot.insert((path.clone(), offset, length));
            }
            offset += length as u64;
        }
        total_bytes += meta.len() as i64;
        total_chunks += rows.len() as i64;
        let mtime = meta.mtime() as f64 + 1e-9 * meta.mtime_nsec() as f64;
        let row = dict([
            ("size", Json::Int(meta.len() as i64)),
            ("mtime", Json::Float(mtime)),
            ("chunks", Json::List(rows)),
        ]);
        files.push((name, row));
    }
    Ok(Snapshot {
        chunks,
        files: files.len() as i64,
        bytes: total_bytes,
        manifest: dict([
            ("snapshot_id", Json::Str(id.into())),
            ("created_at", Json::Str(created)),
            ("source_dir", Json::Str(absolute.display().to_string())),
            ("chunk_size", Json::Int(chunk_size as i64)),
            ("total_files", Json::Int(files.len() as i64)),
            ("total_bytes", Json::Int(total_bytes)),
            ("total_chunks", Json::Int(total_chunks)),
            ("files", Json::Dict(files)),
            ("chunk_index", Json::Dict(index)),
        ]),
    })
}

fn zstd(args: &[&str], data: &[u8]) -> Outcome<Vec<u8>> {
    let mut child = Command::new("zstd")
        .args(args)
        .args(["-c", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            format!(
                "The zstd CLI could not be executed: {error}. Install it; \
                 refusing to produce or trust falsely labeled Zstandard data."
            )
        })?;
    let stdin = child.stdin.take();
    let done = std::thread::scope(|scope| {
        // An encoder that stops early is reported by its exit status, not by the broken pipe.
        scope.spawn(move || stdin.map(|mut pipe| pipe.write_all(data)));
        child.wait_with_output()
    })?;
    if !done.status.success() {
        let detail = String::from_utf8_lossy(&done.stderr);
        return Err(format!("zstd CLI failed ({}): {}", done.status, detail.trim()).into());
    }
    Ok(done.stdout)
}

fn compress(data: &[u8], level: i64) -> Outcome<Vec<u8>> {
    if !(1..=22).contains(&level) {
        return Err(format!("Invalid zstd compression level: {level} (must be 1-22)").into());
    }
    let level_flag = format!("-{level}");
    let mut args = vec![level_flag.as_str(), "-T0", "--check"];
    if level > 19 {
        args.insert(0, "--ultra");
    }
    let frame = zstd(&args, data)?;
    if !frame.starts_with(ZSTD_MAGIC) {
        return Err("zstd CLI encoder returned output without a Zstandard frame header".into());
    }
    Ok(frame)
}

fn decompress(frame: &[u8]) -> Outcome<Vec<u8>> {
    if !frame.starts_with(ZSTD_MAGIC) {
        return Err("Payload is not a Zstandard frame: invalid magic bytes".into());
    }
    zstd(&["-d"], frame)
}

/// Mode 0600, on disk before it gets its name.
fn write_staged(path: &Path, payload: &[u8]) -> Outcome<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(path))?;
    file.write_all(payload)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Write the chunks `wanted` and then the manifest into `staging`; returns the compressed size.
fn stage(
    snapshot: &Snapshot,
    wanted: &[&String],
    manifest: (&str, &str),
    staging: &Path,
    level: i64,
) -> Outcome<i64> {
    fs::create_dir_all(staging).map_err(on(staging))?;
    let mut total = 0;
    for digest in wanted {
        check_interrupt()?;
        let (path, offset, length) = &snapshot.chunks[*digest];
        let mut data = vec![0; *length];
        let file = File::open(path).map_err(on(path))?;
        match file.read_exact_at(&mut data, *offset) {
            Err(error) if error.kind() != ErrorKind::UnexpectedEof => {
                return Err(on(path)(error).into())
            }
            Ok(()) if hash(&data) == **digest => {}
            _ => {
                return Err(format!(
                    "Source chunk changed since snapshot: {} at offset {}",
                    path.display(),
                    offset
                )
                .into())
            }
        }
        let frame = compress(&data, level)?;
        write_staged(&staging.join(format!("{digest}.chunk.zst")), &frame)?;
        total += frame.len() as i64;
    }
    write_staged(&staging.join(manifest.0), manifest.1.as_bytes())?;
    Ok(total)
}

fn pick_backend(target: &str) -> &'static str {
    let remote_shell = target.contains('@') || target.starts_with("rsync://");
    if target.starts_with("s3:")
        || target.starts_with("b2:")
        || (target.contains(':') && !remote_shell)
    {
        "rclone"
    } else if remote_shell {
        "rsync"
    } else {
        "local"
    }
}

fn copy_local(staging: &Path, target: &Path) -> Outcome<()> {
    if target.as_os_str().is_empty() {
        return Err("the destination is empty".into());
    }
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        let to = target.join(entry.file_name());
        fs::copy(entry.path(), &to)?;
        let meta = entry.metadata()?;
        let times = fs::FileTimes::new()
            .set_accessed(meta.accessed()?)
            .set_modified(meta.modified()?);
        File::options().write(true).open(&to)?.set_times(times)?;
    }
    Ok(())
}

fn sync(staging: &Path, target: &str, backend: &str) -> Outcome<()> {
    let mut command = Command::new(backend);
    match backend {
        "local" => return copy_local(staging, Path::new(target)),
        "rsync" => command
            .args(["-avz", "--partial"])
            .arg(staging.join(""))
            .arg(target),
        _ => command
            .arg("copy")
            .arg(staging)
            .args([target, "--transfers=4", "--checkers=8"]),
    };
    let status = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| format!("{backend}: {error}"))?;
    if !status.success() {
        return Err(format!("{backend} failed ({status})").into());
    }
    Ok(())
}

/// Only a target reachable as a local path can be read back.
fn can_verify(target: &str, backend: &str) -> bool {
    backend == "local" || !target.contains([':', '@'])
}

/// Later backups skip every chunk a record lists, so it is written only once the snapshot is sent.
/// A failed check of a target that cannot be read back says nothing.
fn delivered(status: &str, verified: bool, target: &str, backend: &str) -> bool {
    status == "success" && (verified || !can_verify(target, backend))
}

/// Every chunk the stored manifest names must decode to the bytes its digest promises.
fn verify(target: &str, id: &str, backend: &str) -> Outcome<String> {
    if !can_verify(target, backend) {
        return Err(
            format!("Restore verification unavailable for non-local backend: {backend}").into(),
        );
    }
    let target = Path::new(target);
    let path = target.join(format!("manifest_{id}.json"));
    if !path.is_file() {
        return Err(format!("Manifest file missing: {}", path.display()).into());
    }
    let invalid = |error: String| format!("Manifest validation error: {error}");
    let text = fs::read_to_string(&path).map_err(|e| invalid(e.to_string()))?;
    let stored: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?;
    let index = stored["chunk_index"]
        .as_object()
        .filter(|_| stored["snapshot_id"] == id && stored["files"].is_object())
        .ok_or("Invalid snapshot manifest identity or structure")?;
    let mut chunks = Vec::new();
    for (digest, meta) in index {
        let length = meta["length"].as_u64().filter(|length| *length > 0);
        let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        match length {
            Some(length) if digest.len() == 64 && digest.bytes().all(hex) => {
                chunks.push((digest, length, target.join(format!("{digest}.chunk.zst"))))
            }
            _ => return Err("Invalid snapshot chunk digest or length".into()),
        }
    }
    let missing = chunks.iter().filter(|chunk| !chunk.2.is_file()).count();
    if missing > 0 {
        return Err(format!("Missing {missing} chunk archives on target").into());
    }
    for (digest, length, path) in &chunks {
        check_interrupt()?;
        let frame = fs::read(path).map_err(|e| format!("Chunk {digest} unreadable: {e}"))?;
        let plain = decompress(&frame)
            .map_err(|e| format!("Chunk {digest} failed restore validation: {e}"))?;
        if plain.len() as u64 != *length || hash(&plain) != **digest {
            return Err(format!(
                "Chunk {digest} content mismatch after decompression (sha256/length differ from manifest)"
            )
            .into());
        }
    }
    Ok(format!(
        "Verified {} chunks successfully (decodable Zstandard frames, sha256 matched)",
        chunks.len()
    ))
}

/// Manifests in `dir`, newest first.
fn manifests(dir: &Path) -> Outcome<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).map_err(on(dir))? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().as_encoded_bytes();
        if name.starts_with(b"manifest_") && name.ends_with(b".json") {
            let modified = fs::metadata(&path).and_then(|meta| meta.modified());
            found.push((modified.map_err(on(&path))?, path));
        }
    }
    found.sort_by_key(|row| std::cmp::Reverse(row.0));
    Ok(found.into_iter().map(|row| row.1).collect())
}

/// The digests in the newest record of a snapshot that reached `target`. A record without the synced_to
/// mark may come from a dry run or a failed sync, so it is not trusted: the next backup then sends
/// every chunk, including any that were skipped.
fn baseline(dir: &Path, target: &str) -> Outcome<HashSet<String>> {
    let sent_there = |path: PathBuf| {
        let stored: serde_json::Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let index = stored["chunk_index"].as_object()?;
        (stored["synced_to"] == target_id(target)).then(|| index.keys().cloned().collect())
    };
    Ok(manifests(dir)?
        .into_iter()
        .find_map(sent_there)
        .unwrap_or_default())
}

/// Names a target in a local record without storing credentials its address may carry.
fn target_id(target: &str) -> String {
    hash(target.as_bytes())
}

fn rounded(value: f64, places: usize) -> f64 {
    format!("{value:.places$}").parse().unwrap_or(value)
}

fn backup(args: &Args) -> Outcome<i32> {
    let dir = &args.manifest_dir;
    if dir.as_os_str().is_empty() {
        return Err("the manifest directory is empty".into());
    }
    fs::create_dir_all(dir).map_err(on(dir))?;
    let known = baseline(dir, &args.dest)?;
    let id = chrono::Utc::now().format("%Y%m%d_%H%M%SZ").to_string();
    let snapshot = snapshot(&args.source, &id, args.chunk_size)?;
    let (reused, wanted): (Vec<_>, Vec<_>) =
        snapshot.chunks.keys().partition(|h| known.contains(*h));
    if !wanted.is_empty() {
        if let Err(error) = compress(b"mios-zstd-encoder-preflight-probe", 3) {
            eprintln!("[mios-backup-remote] ERROR: {error}");
            return Ok(2);
        }
    }
    let staging = dir.join(format!(".staging_{id}"));
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(
            libc::SIGINT,
            note_interrupt as *const () as libc::sighandler_t,
        )
    };
    let result = publish(args, &id, &snapshot, &reused, &wanted, &staging);
    let _ = fs::remove_dir_all(&staging);
    if INTERRUPTED.load(Ordering::Relaxed) {
        // SAFETY: restores the default action, so the caller sees a death by SIGINT.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::raise(libc::SIGINT);
        }
    }
    result
}

fn publish(
    args: &Args,
    id: &str,
    snapshot: &Snapshot,
    reused: &[&String],
    wanted: &[&String],
    staging: &Path,
) -> Outcome<i32> {
    let name = format!("manifest_{id}.json");
    let manifest = snapshot.manifest.pretty(2, false, true);
    let payload = stage(
        snapshot,
        wanted,
        (&name, &manifest),
        staging,
        args.zstd_level,
    )?;

    let started = Instant::now();
    let mut backend = args.backend.as_str();
    let status = if args.dry_run {
        "dry_run"
    } else {
        if backend == "auto" {
            backend = pick_backend(&args.dest);
        }
        let sent = sync(staging, &args.dest, backend);
        check_interrupt()?;
        match sent {
            Ok(()) => "success",
            Err(error) => {
                eprintln!("[mios-backup-remote] ERROR: sync failed: {error}");
                "failed"
            }
        }
    };
    let duration = rounded(started.elapsed().as_secs_f64(), 3);

    let (verified, message) = if args.verify && !args.dry_run {
        let checked = verify(&args.dest, id, backend);
        check_interrupt()?;
        match checked {
            Ok(message) => (true, message),
            Err(error) => (false, error.to_string()),
        }
    } else {
        (true, "Verification skipped".into())
    };
    let mut pruned = 0;
    if delivered(status, verified, &args.dest, backend) {
        let mut record = snapshot.manifest.clone();
        if let Json::Dict(rows) = &mut record {
            rows.push(("synced_to".into(), Json::Str(target_id(&args.dest))));
        }
        let record = record.pretty(2, false, true);
        write_staged(&args.manifest_dir.join(&name), record.as_bytes())?;
        if args.retention > 0 {
            let old = manifests(&args.manifest_dir)?;
            for path in old.iter().skip(args.retention as usize) {
                pruned += i64::from(fs::remove_file(path).is_ok());
            }
        }
    }

    let reused_bytes: usize = reused.iter().map(|h| snapshot.chunks[*h].2).sum();
    let saved = if snapshot.bytes > 0 {
        rounded(reused_bytes as f64 / snapshot.bytes as f64 * 100.0, 2)
    } else {
        0.0
    };
    let (files, bytes) = (snapshot.files, snapshot.bytes);
    let text = if args.json {
        dict([
            ("snapshot_id", Json::Str(id.into())),
            ("status", Json::Str(status.into())),
            ("backend", Json::Str(backend.into())),
            ("total_files", Json::Int(files)),
            ("total_raw_bytes", Json::Int(bytes)),
            ("new_chunks_count", Json::Int(wanted.len() as i64)),
            ("reused_chunks_count", Json::Int(reused.len() as i64)),
            ("compressed_payload_bytes", Json::Int(payload)),
            ("dedup_ratio_pct", Json::Float(saved)),
            ("transfer_duration_sec", Json::Float(duration)),
            ("verified", Json::Bool(verified)),
            ("verification_msg", Json::Str(message)),
            ("pruned_manifests", Json::Int(pruned)),
        ])
        .pretty(2, false, true)
    } else {
        format!(
            "[mios-backup-remote] Snapshot {id} synchronized via {backend}\n  \
             Files: {files}, Raw Size: {bytes} bytes\n  \
             Chunks: {} new, {} deduped ({}% saved)\n  \
             Payload: {payload} bytes compressed, Duration: {}s\n  \
             Verification: {message}",
            wanted.len(),
            reused.len(),
            float_repr(saved),
            float_repr(duration)
        )
    };
    let _ = writeln!(std::io::stdout(), "{text}");
    Ok(i32::from(status == "failed" || !verified))
}

fn main(args: &[String]) -> i32 {
    match parse(args) {
        Ok(Some(args)) => backup(&args).unwrap_or_else(|error| {
            eprintln!("[mios-backup-remote] ERROR: {error}");
            1
        }),
        Ok(None) => {
            let _ = write!(std::io::stdout(), "{USAGE}{HELP}");
            0
        }
        Err(error) => {
            eprintln!("{USAGE}mios-backup-remote: error: {error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    const DIGEST: &str = "7aa7a5359173d05b63cfd682e3c38487f3cb4f7f1d60659fe59fab1505977d4c";

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn options_follow_argparse_and_backends_follow_the_target() {
        let line = "--dry --remote=u@h:/x --ret -1 --source s --verify";
        let args = parse(&words(line)).unwrap().unwrap();
        assert!(args.dry_run && args.verify && !args.json);
        assert_eq!((args.dest.as_str(), args.retention), ("u@h:/x", -1));
        assert_eq!(args.chunk_size, 4194304);
        let args = parse(&words("--chunk-size 1_024")).unwrap().unwrap();
        assert_eq!(args.chunk_size, 1024);
        for (line, error) in [
            (
                "--re 5",
                "ambiguous option: --re could match --remote, --retention-count",
            ),
            ("--bogus", "unrecognized arguments: --bogus"),
            (
                "--source --json",
                "argument --source: expected one argument",
            ),
            (
                "--chunk-size x",
                "argument --chunk-size: invalid int value: 'x'",
            ),
            (
                "--retention-count 1__0",
                "argument --retention-count: invalid int value: '1__0'",
            ),
            (
                "--chunk-size 0",
                "argument --chunk-size: must be at least 1",
            ),
        ] {
            assert_eq!(parse(&words(line)).err().as_deref(), Some(error), "{line}");
        }
        for (target, backend) in [
            ("s3:b/user@x", "rclone"),
            ("remote:store", "rclone"),
            ("user@h:/x", "rsync"),
            ("rsync://h/x", "rsync"),
            ("/srv/x", "local"),
        ] {
            assert_eq!(pick_backend(target), backend, "{target}");
            assert_eq!(can_verify(target, backend), backend == "local", "{target}");
        }
        // A chosen backend does not change whether the target is a local path.
        assert!(can_verify("/srv/x", "rsync") && can_verify("odd:name", "local"));
        for (status, verified, target, sent) in [
            ("success", true, "/srv/x", true),
            ("success", false, "/srv/x", false),
            ("success", false, "remote:store", true),
            ("failed", true, "remote:store", false),
            ("dry_run", true, "/srv/x", false),
        ] {
            let recorded = delivered(status, verified, target, pick_backend(target));
            assert_eq!(recorded, sent, "{status} {verified} {target}");
        }
    }

    #[test]
    fn snapshots_are_recorded_once_delivered_and_verified() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).display().to_string();
        for name in ["tree/sub", "cut", "named/x.json", "src", "m", "d", "v"] {
            fs::create_dir_all(at(name)).unwrap();
        }
        let write_dated = |name: &str, data: &[u8], age: Duration| {
            fs::write(at(name), data).unwrap();
            let file = File::options().write(true).open(at(name)).unwrap();
            file.set_modified(UNIX_EPOCH + age).unwrap();
        };

        // The manifest has the text Python writes.
        write_dated("tree/z", &[0; 10000], Duration::new(1700000000, 123456789));
        fs::write(at("tree/sub/é"), "é\n").unwrap();
        std::os::unix::fs::symlink("z", at("tree/link")).unwrap();
        let taken = snapshot(Path::new(&at("tree/../tree")), "S", 4096).unwrap();
        assert_eq!(
            (taken.files, taken.bytes, taken.chunks.len()),
            (2, 10003, 3)
        );
        let text = taken.manifest.dumps(false, true);
        assert!(text.contains(&format!("\"source_dir\": \"{}\"", at("tree"))));
        assert!(text.contains(r#""total_chunks": 4, "files": {"z": {"size": 10000, "mtime": 1700000000.1234567, "chunks": [{"index": 0, "offset": 0, "length": 4096, "sha256": "ad7facb2586fc6e966c004d7d1d16b024f5805ff7cb47c7a85dabd8b48892ca7"}, {"index": 1,"#));
        assert!(text.ends_with(r#""285d27b52114b97387abdce62bf55e9e613a68e56e5c5727e4c056d76f211d6b": {"file": "z", "offset": 8192, "length": 1808}, "edd3a863872a04239eb29ad4bc12fc892b3d4ae57cc7e786a3697816f8e141c2": {"file": "sub/\u00e9", "offset": 0, "length": 3}}}"#));

        // A source that changed after hashing is refused before anything is staged under its digest.
        fs::write(at("tree/z"), [1; 10000]).unwrap();
        let staging = dir.path().join("staging");
        let wanted: Vec<_> = taken.chunks.keys().take(1).collect();
        let error = stage(&taken, &wanted, ("m", "{}"), &staging, 3).unwrap_err();
        assert!(error.to_string().starts_with("Source chunk changed"));
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);

        // A file is cut at every full chunk.
        for (size, lengths) in [
            (0, vec![]),
            (2048, vec![1024; 2]),
            (2049, vec![1024, 1024, 1]),
        ] {
            fs::write(at("cut/f"), vec![7; size]).unwrap();
            let taken = snapshot(Path::new(&at("cut")), "S", 1024).unwrap();
            let file = taken.manifest.get("files").unwrap().get("f").unwrap();
            let Some(Json::List(rows)) = file.get("chunks") else {
                panic!("no chunks: {size}")
            };
            let lengths: Vec<_> = lengths.into_iter().map(Json::Int).collect();
            let seen: Vec<_> = rows.iter().map(|row| row.get("length").unwrap()).collect();
            assert_eq!(seen, lengths.iter().collect::<Vec<_>>(), "{size}");
        }

        // A staged file whose name is taken by a directory leaves nothing behind.
        let named = at("named/x.json");
        assert!(write_staged(Path::new(&named), b"complete bytes").is_err());
        assert_eq!(fs::read_dir(at("named")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&named).unwrap().count(), 0);

        fs::write(at("src/a"), "new\n").unwrap();
        let record = |name: &str, seconds: u64, target: &str| {
            let mark = target_id(&at(target));
            let text = format!(r#"{{"chunk_index": {{"{DIGEST}": {{}}}}, "synced_to": "{mark}"}}"#);
            write_dated(name, text.as_bytes(), Duration::from_secs(seconds));
        };
        let known = |target: &str| baseline(Path::new(&at("m")), &at(target)).unwrap();
        // A dry run or a failed sync may leave a record without the mark, so it is not trusted.
        let unmarked = format!(r#"{{"chunk_index": {{"{DIGEST}": {{}}}}}}"#);
        fs::write(at("m/manifest_z.json"), unmarked).unwrap();
        assert!(known("d").is_empty());
        record("m/manifest_a.json", 2, "d");
        assert!(known("d").contains(DIGEST) && known("other").is_empty());
        assert!(manifests(Path::new(&at("m"))).unwrap()[0].ends_with("manifest_z.json"));

        // Nothing is new, so these need no encoder: only the manifest is sent.
        // Each returns the exit status and how many records are left.
        let run = |target: &str, flag: &str| {
            let (source, records, target) = (at("src"), at("m"), at(target));
            let line = format!(
                "--source {source} --manifest-dir {records} --retention-count 1 --dest {target}{flag}"
            );
            let status = backup(&parse(&words(&line)).unwrap().unwrap()).unwrap();
            (status, manifests(Path::new(&records)).unwrap().len())
        };
        assert_eq!(run("d", " --dry-run"), (0, 2));
        // The chunk never reached this target, which verification reports.
        assert_eq!(run("d", " --verify"), (1, 2));
        record("m/manifest_b.json", 3, "src/a/blocked");
        assert_eq!(run("src/a/blocked", ""), (1, 3));
        fs::remove_file(at("m/manifest_z.json")).unwrap();
        assert_eq!(run("d", ""), (0, 1));
        assert!(known("d").contains(DIGEST));
        let sent = manifests(Path::new(&at("d"))).unwrap();
        assert_eq!(sent[0].metadata().unwrap().mode() & 0o777, 0o600);
        assert!(!fs::read_to_string(&sent[0]).unwrap().contains("synced_to"));

        let says = |text: &str| {
            fs::write(at("v/manifest_S.json"), text).unwrap();
            verify(&at("v"), "S", "local").unwrap_err().to_string()
        };
        let good = format!(
            r#"{{"snapshot_id": "S", "files": {{}}, "chunk_index": {{"{DIGEST}": {{"length": 4}}}}}}"#
        );
        for (from, to, error) in [
            (
                "\"S\"",
                "\"T\"",
                "Invalid snapshot manifest identity or structure",
            ),
            (
                good.as_str(),
                "{}",
                "Invalid snapshot manifest identity or structure",
            ),
            (": 4", ": 0", "Invalid snapshot chunk digest or length"),
            (
                DIGEST,
                "../outside",
                "Invalid snapshot chunk digest or length",
            ),
            ("", "", "Missing 1 chunk archives on target"),
        ] {
            assert_eq!(says(&good.replace(from, to)), error, "{from} -> {to}");
        }
        fs::write(at(&format!("v/{DIGEST}.chunk.zst")), "new\n").unwrap();
        assert_eq!(
            says(&good),
            format!("Chunk {DIGEST} failed restore validation: Payload is not a Zstandard frame: invalid magic bytes")
        );
        for backend in ["rclone", "rsync"] {
            assert_eq!(
                verify("remote:store", "S", backend)
                    .unwrap_err()
                    .to_string(),
                format!("Restore verification unavailable for non-local backend: {backend}")
            );
        }
    }
}
