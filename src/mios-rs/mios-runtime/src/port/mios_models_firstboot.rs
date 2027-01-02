// AI-hint: First-boot model provisioner: downloads the configured GGUFs this host can serve, installs only bytes whose sha256 is proven, and records them; failures exit 0 and leave the run eligible for retry.
// AI-related: usr/libexec/mios/mios-models-firstboot, usr/libexec/mios/mios-models, usr/lib/systemd/system/mios-models-firstboot.service, tools/native/mios-gen/src/light_tiers.rs
use crate::support::{at, config, run, Outcome};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{fchown, symlink, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::ExitStatusExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    time::{Duration, SystemTime},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-models-firstboot", main)];

const LEDGER: &str = "models.tsv";
const HUB: &str = "https://huggingface.co";

struct Paths {
    models: PathBuf,
    sentinel: PathBuf,
    progress: PathBuf,
    hub: String,
}

/// A line on stdout; a reader that went away must not stop the provisioning.
fn say(line: impl std::fmt::Display) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

/// The result with the path in its error.
fn on<T>(path: &Path, result: std::io::Result<T>) -> Outcome<T> {
    result.map_err(|error| format!("{}: {error}", path.display()).into())
}

fn main(_: &[String]) -> i32 {
    let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
    let state = set("MIOS_MODELS_STATE_DIR").unwrap_or_else(|| "/var/lib/mios".into());
    let state = PathBuf::from(state);
    let paths = Paths {
        models: set("MIOS_MODELS_DIR")
            .unwrap_or_else(|| "/var/lib/mios/llamacpp/models".into())
            .into(),
        sentinel: state.join(".models-firstboot-done-v2"),
        progress: state.join(".models-firstboot-progress"),
        hub: std::env::var("MIOS_HF_ENDPOINT")
            .unwrap_or_else(|_| HUB.into())
            .trim_end_matches('/')
            .into(),
    };
    let lock = fs::create_dir_all(&state).and_then(|()| {
        File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(state.join(".models-firstboot.lock"))
    });
    match lock {
        Err(error) => say(format_args!(
            "WARN: model provisioning could not acquire its state directory {}: {error}",
            state.display()
        )),
        Ok(lock) if lock.try_lock().is_err() => {
            say("Model provisioning is already running; leaving its state untouched.")
        }
        Ok(_held) => {
            attempt(config(), &paths);
        }
    }
    0
}

/// Provision under the caller's lock; an error leaves no completion or readiness marker.
fn attempt(cfg: Outcome<Value>, paths: &Paths) {
    let mut ready = Some(paths.models.join(".ready"));
    if let Err(error) = cfg.and_then(|cfg| provision(&cfg, paths, &mut ready)) {
        clear_marker(Some(&paths.sentinel));
        clear_marker(ready.as_deref());
        say(format_args!("WARN: model provisioning incomplete: {error}"));
    }
}

/// The file's sha256, or None when it cannot be read.
pub fn sha256_file(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut block = vec![0; 1 << 20];
    loop {
        match file.read(&mut block) {
            Ok(0) => return Some(format!("{:x}", hash.finalize())),
            Ok(count) => hash.update(&block[..count]),
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// True for the same address, or the same file of the same hub repository at any revision.
fn same_origin(a: &str, b: &str) -> bool {
    let file = |source| hub_source(source).map(|(repo, _, path)| (repo, path));
    a == b || (file(a).is_some() && file(a) == file(b))
}

/// (repository, revision, path) of a hub `resolve/<revision>` source.
fn hub_source(source: &str) -> Option<(String, &str, &str)> {
    let mut parts = source.strip_prefix(HUB)?.strip_prefix('/')?.splitn(5, '/');
    let mut next = || parts.next().filter(|part| !part.is_empty());
    let (owner, name, verb, revision, path) = (next()?, next()?, next()?, next()?, next()?);
    (verb == "resolve").then(|| (format!("{owner}/{name}"), revision, path))
}

fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0))
}

struct Resolved {
    url: String,
    commit: String,
    sha256: String,
    size: Option<i64>,
}

/// The immutable URL and published digest behind a floating hub source. The outer error (no curl)
/// ends the run; the inner one is a reason to refuse this model only.
fn resolve_hub(hub: &str, source: &str) -> Outcome<Result<Resolved, String>> {
    let Some((repo, revision, path)) = hub_source(source) else {
        return Ok(Err(
            "refusing an unverified weight: source publishes no digest".into(),
        ));
    };
    let api = format!("{hub}/api/models/{repo}/revision/{revision}?blobs=true");
    let done = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "--max-time", "60", &api])
        .output()
        .map_err(|error| format!("curl: {error}"))?;
    if !done.status.success() {
        let code = exit_code(done.status);
        return Ok(Err(format!("revision API unreachable (curl exit {code})")));
    }
    Ok(
        published(&done.stdout, &repo, path).map(|(commit, sha256, size)| Resolved {
            url: format!("{hub}/{repo}/resolve/{commit}/{path}"),
            commit,
            sha256,
            size,
        }),
    )
}

/// (commit, sha256, size) the revision API's reply publishes for `path` in `repo`.
fn published(
    reply: &[u8],
    repo: &str,
    path: &str,
) -> Result<(String, String, Option<i64>), String> {
    use serde_json::Value as Json;
    let meta: Json =
        serde_json::from_slice(reply).map_err(|_| "revision API returned no JSON".to_owned())?;
    if !meta.is_object() {
        return Err("revision API returned an invalid object".into());
    }
    let commit = meta["sha"]
        .as_str()
        .filter(|sha| is_hex(sha, 40))
        .ok_or("revision API returned no commit id")?;
    let files = match &meta["siblings"] {
        Json::Null => &[],
        Json::Array(files) => files.as_slice(),
        _ => return Err("revision API returned invalid file metadata".into()),
    };
    let file = files
        .iter()
        .find(|file| file["rfilename"] == path)
        .ok_or_else(|| format!("{path} is not in {repo}@{commit}"))?;
    let digest = file["lfs"]["sha256"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    if !is_hex(&digest, 64) {
        return Err(format!("{path} has no LFS sha256 at {commit}"));
    }
    let size = [&file["lfs"]["size"], &file["size"]]
        .iter()
        .find_map(|size| size.as_i64().filter(|size| *size > 0));
    Ok((commit.into(), digest, size))
}

fn host_ram_mib() -> Option<i64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
    let kib: i64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    Some(kib / 1024)
}

/// A number the operator may also have written as a string; absent and empty are 0.
fn number(table: Option<&Value>, key: &str) -> Outcome<f64> {
    match table.and_then(|table| table.get(key)) {
        None | Some(Value::Boolean(false)) => Ok(0.0),
        Some(Value::Integer(value)) => Ok(*value as f64),
        Some(Value::Float(value)) => Ok(*value),
        Some(Value::String(text)) if text.is_empty() => Ok(0.0),
        Some(Value::String(text)) => Ok(text.trim().parse()?),
        Some(_) => Err(format!("{key} must be a number").into()),
    }
}

fn mib(table: Option<&Value>, key: &str) -> Outcome<i64> {
    Ok(number(table, key)? as i64)
}

/// The strings of an array, or `default` when it is absent or empty.
fn strings<'a>(value: Option<&'a Value>, default: &[&'a str]) -> Vec<&'a str> {
    match value.and_then(Value::as_array) {
        Some(rows) if !rows.is_empty() => rows.iter().filter_map(Value::as_str).collect(),
        _ => default.to_vec(),
    }
}

struct Gpu {
    vram: i64,
    gtt: i64,
    apu: bool,
}

/// The largest card's VRAM from the first nvidia-smi that answers.
fn nvidia_vram_mib(policy: Option<&Value>) -> Option<i64> {
    let default = ["/usr/lib/wsl/lib/nvidia-smi", "/usr/bin/nvidia-smi"];
    let query = ["--query-gpu=memory.total", "--format=csv,noheader,nounits"];
    strings(policy.and_then(|p| p.get("nvidia_smi")), &default)
        .into_iter()
        .find_map(|exe| {
            let done = run(
                &[exe, query[0], query[1]],
                None,
                Some(Duration::from_secs(10)),
            );
            let done = done.ok().filter(|done| done.code == 0)?;
            String::from_utf8_lossy(&done.stdout)
                .split_whitespace()
                .filter_map(|word| word.parse::<u32>().ok())
                .max()
                .map(i64::from)
        })
}

/// (VRAM, GTT) of the lowest-numbered DRM card on one of `drivers` that has a render node.
fn amdgpu_mem_mib(drm: &Path, drivers: &[&str]) -> Option<(i64, i64)> {
    let link = |path: PathBuf| fs::read_link(path).ok()?.file_name().map(|n| n.to_owned());
    let size = |path: PathBuf| -> Option<i64> {
        let bytes: i64 = fs::read_to_string(path).ok()?.trim().parse().ok()?;
        Some(bytes >> 20)
    };
    let mut renders = Vec::new();
    let mut cards: Vec<(u32, PathBuf)> = Vec::new();
    for entry in fs::read_dir(drm).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let device = entry.path().join("device");
        if name.starts_with("renderD") {
            renders.extend(link(device));
        } else if let Some(Ok(index)) = name.strip_prefix("card").map(str::parse) {
            cards.push((index, device));
        }
    }
    cards.sort();
    let device = cards.into_iter().map(|card| card.1).find(|device| {
        link(device.clone()).is_some_and(|name| renders.contains(&name))
            && link(device.join("driver")).is_some_and(|name| drivers.iter().any(|d| name == *d))
    })?;
    Some((
        size(device.join("mem_info_vram_total"))?,
        size(device.join("mem_info_gtt_total")).unwrap_or(0),
    ))
}

/// The GPU [ai].heavy_engine serves on. Unlike `mios-gen model-tier`, detection falls through
/// from a failing nvidia-smi to an amdgpu card.
fn heavy_gpu(cfg: &Value, drm: &Path) -> Outcome<Option<Gpu>> {
    let policy = at(cfg, "llamacpp.tier_policy");
    let engine = match at(cfg, "ai.heavy_engine") {
        Some(engine) => engine.as_str().unwrap_or_default(),
        None => "auto",
    };
    let kind = match at(cfg, "llamacpp.tier_lanes.heavy.engines").and_then(Value::as_table) {
        Some(engines) if !engines.is_empty() => engines.get(engine).and_then(Value::as_str),
        _ => (engine == "auto").then_some("detect"),
    };
    let backends = match kind {
        Some("detect") => strings(at(cfg, "llamacpp.heavy_auto.prefer"), &["cuda", "vulkan"]),
        kind => kind.into_iter().collect(),
    };
    for backend in backends {
        if backend == "cuda" {
            if let Some(vram) = nvidia_vram_mib(policy) {
                let (gtt, apu) = (0, false);
                return Ok(Some(Gpu { vram, gtt, apu }));
            }
        } else if backend == "vulkan" {
            let drivers = strings(at(cfg, "llamacpp.heavy_vulkan.drivers"), &["amdgpu"]);
            if let Some((vram, gtt)) = amdgpu_mem_mib(drm, &drivers) {
                let apu = vram <= mib(policy, "apu_max_vram_mib")?;
                return Ok(Some(Gpu { vram, gtt, apu }));
            }
        }
    }
    Ok(None)
}

fn enabled(row: &Value) -> bool {
    row.get("enable").and_then(Value::as_bool) != Some(false)
}

fn model_file(row: &Value) -> Option<&str> {
    row.get("model_file")?.as_str()
}

/// The first shards of the heavy rows' GGUFs this host can be given: every row that fits, else
/// the first row (the picker's floor), and the pinned row.
fn heavy_files(cfg: &Value, gpu: &Gpu, ram_mib: i64) -> Outcome<BTreeSet<String>> {
    let policy = at(cfg, "llamacpp.tier_policy");
    let budget = if gpu.apu {
        let share = ram_mib as f64 * number(policy, "apu_gpu_ram_fraction")?;
        (gpu.vram + gpu.gtt).min(share as i64)
    } else {
        (gpu.vram - mib(policy, "vram_reserve_mib")?).max(0)
    };
    let pin = at(cfg, "llamacpp.tier_pin.heavy")
        .and_then(Value::as_str)
        .filter(|pin| !pin.is_empty());
    let rows = at(cfg, "llamacpp.tiers.heavy").and_then(Value::as_array);
    let (mut chosen, mut floor, mut any_fits) = (BTreeSet::new(), None, false);
    for row in rows.into_iter().flatten().filter(|row| enabled(row)) {
        let Some(file) = model_file(row).map(first_shard) else {
            continue;
        };
        if pin.is_some() && row.get("name").and_then(Value::as_str) == pin {
            chosen.insert(file.clone());
        }
        if gpu.apu && row.get("discrete_only").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        floor.get_or_insert_with(|| file.clone());
        if mib(Some(row), "need_mib")? <= budget && mib(Some(row), "min_ram_mib")? <= ram_mib {
            any_fits = true;
            chosen.insert(file);
        }
    }
    if !any_fits {
        chosen.extend(floor);
    }
    Ok(chosen)
}

/// The name tier rows use for a split GGUF's shard: its set's first; any other name as is.
fn first_shard(name: &str) -> String {
    let five = |text: &str| text.len() == 5 && text.bytes().all(|b| b.is_ascii_digit());
    let first = || {
        let (head, total) = name.strip_suffix(".gguf")?.rsplit_once("-of-")?;
        let (base, index) = head.rsplit_once('-')?;
        (five(total) && five(index)).then(|| format!("{base}-00001-of-{total}.gguf"))
    };
    first().unwrap_or_else(|| name.to_owned())
}

/// True when an enabled tier row naming this GGUF fits the host, or no tier row names it.
fn eligible(
    name: &str,
    tiers: Option<&Value>,
    ram_mib: Option<i64>,
    heavy: &BTreeSet<String>,
) -> Outcome<bool> {
    let name = first_shard(name);
    if heavy.contains(&name) {
        return Ok(true);
    }
    let mut named = false;
    for lane in ["heavy", "cpu_node", "micro", "embed"] {
        let rows = tiers.and_then(|t| t.get(lane)).and_then(Value::as_array);
        for row in rows.into_iter().flatten() {
            if model_file(row).map(first_shard).as_ref() != Some(&name) {
                continue;
            }
            named = true;
            if lane != "heavy" && enabled(row) {
                let need = mib(Some(row), "need_mib")?.max(mib(Some(row), "min_ram_mib")?);
                if ram_mib.is_none_or(|ram| ram >= need) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(!named)
}

fn free_bytes(directory: &Path) -> Outcome<i64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes())?;
    // SAFETY: statvfs is plain data, and `path` is NUL-terminated and outlives the call.
    let (result, stat) = unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut stat), stat)
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((stat.f_bavail as i64).saturating_mul(stat.f_frsize as i64))
}

/// The kernel's SELinux file labels; the tests keep their own.
#[cfg(not(test))]
mod selinux {
    use super::*;

    const KEY: &std::ffi::CStr = c"security.selinux";

    pub fn active() -> bool {
        Path::new("/sys/fs/selinux/enforce").is_file()
    }

    /// The file's label, empty when it has none.
    pub fn get(file: &File) -> std::io::Result<Vec<u8>> {
        let mut held = vec![0u8; 4096];
        // SAFETY: the descriptor is open, KEY is NUL-terminated and the length is the buffer's.
        let size = unsafe {
            let buffer = held.as_mut_ptr().cast();
            libc::fgetxattr(file.as_raw_fd(), KEY.as_ptr(), buffer, held.len())
        };
        if size < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENODATA) {
                return Err(error);
            }
        }
        held.truncate(size.max(0) as usize);
        Ok(held)
    }

    pub fn set(file: &File, label: &[u8]) -> std::io::Result<()> {
        let (fd, key) = (file.as_raw_fd(), KEY.as_ptr());
        // SAFETY: the descriptor is open, KEY is NUL-terminated and `label` is valid for its length.
        match unsafe { libc::fsetxattr(fd, key, label.as_ptr().cast(), label.len(), 0) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}
#[cfg(test)]
use tests::selinux;

/// Give an open model artifact the shared read-only container label; false without SELinux.
fn publish_label(file: &File) -> std::io::Result<bool> {
    if !selinux::active() {
        return Ok(false);
    }
    let label = c"system_u:object_r:container_ro_file_t:s0";
    if selinux::get(file)?.split(|b| *b == 0).next() != Some(label.to_bytes()) {
        selinux::set(file, label.to_bytes_with_nul())?;
    }
    Ok(true)
}

/// A verified artifact gets its serving directory's owner, mode 0640 and the shared label.
pub fn publish_access(path: &Path, directory: &Path) -> Outcome<()> {
    let owner = on(directory, fs::metadata(directory))?;
    let open = |path: &Path, flags| {
        File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | flags)
            .open(path)
    };
    let file = on(path, open(path, 0))?;
    let current = file.metadata()?;
    if !current.is_file() || current.nlink() != 1 {
        return Err("refusing a linked or nonregular model artifact".into());
    }
    if (current.uid(), current.gid()) != (owner.uid(), owner.gid()) {
        on(path, fchown(&file, Some(owner.uid()), Some(owner.gid())))?;
    }
    on(
        path,
        file.set_permissions(fs::Permissions::from_mode(0o640)),
    )?;
    if on(path, publish_label(&file))? {
        publish_label(&open(&directory.canonicalize()?, libc::O_DIRECTORY)?)?;
    }
    Ok(())
}

/// Add a provenance row to `directory`'s ledger, once. The caller holds the provisioning lock.
pub fn record(
    name: &str,
    source: &str,
    commit: &str,
    digest: &str,
    directory: &Path,
) -> Outcome<()> {
    let ledger = directory.join(LEDGER);
    if ledger.is_symlink() {
        return Err("refusing symbolic-link provenance ledger".into());
    }
    let prior = match fs::read_to_string(&ledger) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            "name\tsource\tcommit\tsha256\trecorded_at\n".into()
        }
        read => on(&ledger, read)?,
    };
    let row = format!("{name}\t{source}\t{commit}\t{digest}\t");
    // A row naming the commit is not repeated by a later run that proved the file from that row.
    let known = |line: &str| match line.split('\t').collect::<Vec<_>>()[..] {
        [n, recorded, _, d, ..] => n == name && d == digest && same_origin(recorded, source),
        _ => false,
    };
    if prior.lines().any(known) {
        return publish_access(&ledger, directory);
    }
    let now = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%z");
    let mut output = tempfile::Builder::new()
        .prefix(".models-ledger-")
        .tempfile_in(directory)?;
    output.write_all(format!("{prior}{row}{now}\n").as_bytes())?;
    output.as_file().sync_all()?;
    publish_access(output.path(), directory)?;
    output.persist(&ledger)?;
    Ok(())
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name == name.trim()
        && !name.contains('/')
        && !name.starts_with('.')
        && name != LEDGER
        && !name.ends_with(".part")
}

/// The digest a runtime ledger (name/source/commit/sha256/time) or a bake SBOM
/// (name/format/repository/file/sha256) holds for this model from this source.
fn seed_digest(directory: &Path, name: &str, source: &str) -> Option<String> {
    let wanted = hub_source(source).map(|(repo, _, path)| (repo, path));
    let bake = directory.parent().and_then(Path::parent);
    let ledgers = [
        Some(directory.join(LEDGER)),
        bake.map(|root| root.join("artifacts/sbom/models.tsv")),
    ];
    for text in ledgers.iter().flatten().flat_map(fs::read_to_string) {
        for row in text.lines() {
            let fields: Vec<_> = row.split('\t').collect();
            let (same, digest) = match fields[..] {
                [n, "gguf", repo, file, digest, ..] if n == name => (
                    wanted.as_ref().is_some_and(|w| w.0 == repo && w.1 == file),
                    digest,
                ),
                [n, recorded, _, digest, ..] if n == name => {
                    (same_origin(recorded, source), digest)
                }
                _ => continue,
            };
            if same && is_hex(digest, 64) {
                return Some(digest.into());
            }
        }
    }
    None
}

struct Model {
    name: String,
    source: String,
    sha256: String,
    size: Option<i64>,
}

fn declared(entry: &Value) -> Option<Model> {
    let sha256 = match entry.get("sha256") {
        Some(value) => value.as_str()?.trim().to_lowercase(),
        None => String::new(),
    };
    Some(Model {
        name: entry
            .get("name")?
            .as_str()
            .filter(|n| valid_name(n))?
            .into(),
        source: entry
            .get("source")?
            .as_str()
            .filter(|s| !s.trim().is_empty())?
            .into(),
        sha256,
        size: entry.get("size_bytes").and_then(Value::as_integer),
    })
}

fn baked_spec(spec: &str) -> Option<Model> {
    let (name, rest) = spec.split_once('=')?;
    let (repo, file) = rest.split_once(':')?;
    let (name, repo, file) = (name.trim(), repo.trim(), file.trim());
    (valid_name(name) && !repo.is_empty() && !file.is_empty()).then(|| Model {
        name: name.into(),
        source: format!("{HUB}/{repo}/resolve/main/{file}"),
        sha256: String::new(),
        size: None,
    })
}

fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn clear_marker(path: Option<&Path>) {
    if let Some(Err(error)) = path.map(remove_if_present) {
        say(format_args!(
            "WARN: could not invalidate provisioning marker: {error}"
        ));
    }
}

fn touch(path: &Path) -> std::io::Result<()> {
    let file = File::options().create(true).append(true).open(path)?;
    file.set_modified(SystemTime::now())
}

/// One run. `ready` becomes the marker an error must clear: None when the serving directory is
/// a baked, immutable seed.
fn provision(cfg: &Value, paths: &Paths, ready: &mut Option<PathBuf>) -> Outcome<()> {
    let ai = cfg
        .get("ai")
        .filter(|ai| ai.is_table())
        .ok_or("[ai] must be a table")?;
    match ai.get("firstboot_pulls") {
        None | Some(Value::Boolean(true)) => {}
        Some(Value::Boolean(false)) => {
            say("[ai].firstboot_pulls is false: no first-boot model is downloaded");
            return Ok(());
        }
        Some(_) => return Err("[ai].firstboot_pulls must be a boolean".into()),
    }
    // The unit's ConditionPathExists must stay open until this run verifies everything again.
    on(&paths.sentinel, remove_if_present(&paths.sentinel))?;
    on(&paths.models, fs::create_dir_all(&paths.models))?;
    let progress = |text: &str| on(&paths.progress, fs::write(&paths.progress, text));
    progress("Parsing config...\n")?;

    let mut failures: Vec<String> = Vec::new();
    let mut models: Vec<Model> = Vec::new();
    let entries = match ai.get("firstboot_models") {
        None => &[],
        Some(Value::Array(entries)) => entries.as_slice(),
        Some(_) => return Err("[ai].firstboot_models must be an array".into()),
    };
    for entry in entries {
        match declared(entry) {
            None => failures.push("invalid firstboot_models entry".into()),
            Some(model) => match models.iter_mut().find(|held| held.name == model.name) {
                Some(held) => *held = model,
                None => models.push(model),
            },
        }
    }
    let lane = cfg.get("llamacpp");
    if lane.is_some_and(|lane| !lane.is_table()) {
        return Err("[llamacpp] must be a table".into());
    }
    let lane = |key: &str| lane.and_then(|lane| lane.get(key));
    let specs = match lane("bake_models") {
        None => "",
        Some(Value::String(specs)) => specs,
        Some(_) => return Err("[llamacpp].bake_models must be a string".into()),
    };
    let mut required = BTreeSet::new();
    let mut invalid_required = false;
    for spec in specs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some(model) = baked_spec(spec) else {
            failures.push("invalid [llamacpp].bake_models entry".into());
            invalid_required = true;
            continue;
        };
        required.insert(model.name.clone());
        if !models.iter().any(|held| held.name == model.name) {
            models.push(model);
        }
    }

    let serving = match lane("models_dir") {
        None => paths.models.clone(),
        Some(Value::String(path)) if !path.trim().is_empty() => path.into(),
        Some(_) => return Err("[llamacpp].models_dir must be a nonempty path".into()),
    };
    let same_directory = || serving.canonicalize().ok() == paths.models.canonicalize().ok();
    let baked = serving.is_dir()
        && !serving.is_symlink()
        && !same_directory()
        && serving.join(".ready").is_file();
    if !required.is_empty() {
        // A mutable overlay install may lack the image's link; an immutable /usr is never rewritten.
        if serving != paths.models && !serving.exists() && !serving.is_symlink() {
            match symlink(&paths.models, &serving) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists && same_directory() => {}
                Err(e) => {
                    return Err(format!("configured serving directory is unavailable: {e}").into())
                }
                Ok(()) => {}
            }
        }
        if !serving.is_dir() {
            return Err("configured serving directory is unavailable".into());
        }
    }
    *ready = (!baked).then(|| serving.join(".ready"));

    let tiers = lane("tiers").filter(|tiers| {
        ["heavy", "cpu_node", "micro", "embed"]
            .iter()
            .any(|lane| tiers.get(lane).is_some_and(Value::is_array))
    });
    let (mut ram, mut gpu, mut heavy) = (None, None, BTreeSet::new());
    if tiers.is_some() {
        ram = host_ram_mib();
        gpu = heavy_gpu(cfg, Path::new("/sys/class/drm"))?;
        if let Some(gpu) = &gpu {
            heavy = heavy_files(cfg, gpu, ram.unwrap_or(0))?;
        }
    }
    let floor_gib = ai
        .get("firstboot_min_free_gib")
        .and_then(Value::as_integer)
        .filter(|gib| *gib >= 0)
        .unwrap_or(if tiers.is_some() { 25 } else { 0 });
    let floor = floor_gib.saturating_mul(1 << 30);

    let total = models.len();
    let mut missing = BTreeSet::new();
    let mut verified = BTreeSet::new();
    for (index, model) in models.into_iter().enumerate() {
        let Model {
            name,
            mut source,
            sha256: mut digest,
            mut size,
        } = model;
        let needed = required.contains(&name);
        if !needed && !eligible(&name, tiers, ram, &heavy)? {
            let ram = ram.map_or("unknown".into(), |mib| format!("{mib} MiB"));
            let gpu = gpu.as_ref().map_or("none".into(), |gpu| {
                format!("{}+{} MiB VRAM+GTT", gpu.vram, gpu.gtt)
            });
            say(format_args!("INFO: skipping {name}: host hardware (ram={ram}, gpu={gpu}) does not meet [llamacpp.tiers]"));
            continue;
        }
        missing.insert(name.clone());
        progress(&format!("{index}/{total}\n{name}\n"))?;
        let directory = if needed { &serving } else { &paths.models };
        let seeded = baked && needed;
        let dest = directory.join(&name);
        let mut commit = String::new();
        // A pre-seeded weight's recorded digest spares an air-gapped boot the network.
        if digest.is_empty() && (seeded || dest.is_file()) {
            digest = seed_digest(directory, &name, &source).unwrap_or_default();
        }
        if dest.is_symlink() {
            say(format_args!(
                "ERROR: refusing symbolic-link model destination {name}"
            ));
            failures.push(name);
            continue;
        }
        if digest.is_empty() {
            match resolve_hub(&paths.hub, &source)? {
                Ok(found) => {
                    (source, commit, digest) = (found.url, found.commit, found.sha256);
                    size = size.or(found.size);
                }
                Err(reason) => {
                    say(format_args!("WARN: {name}: upstream digest unavailable ({reason}); not downloading an unverifiable weight"));
                    failures.push(name);
                    continue;
                }
            }
        }
        if !is_hex(&digest, 64) {
            say(format_args!("ERROR: {name}: invalid sha256"));
            failures.push(name);
            continue;
        }
        if dest.is_file() && sha256_file(&dest).as_ref() == Some(&digest) {
            if !seeded {
                publish_access(&dest, directory)?;
                record(&name, &source, &commit, &digest, directory)?;
            }
            verified.insert(name);
            continue;
        }
        if seeded {
            say(format_args!("WARN: baked model {name} is unavailable or fails verification; refusing immutable seed writes"));
            failures.push(name);
            continue;
        }
        if !needed && floor > 0 {
            let free = free_bytes(directory)?;
            if free <= floor || free.saturating_sub(size.unwrap_or(0)) < floor {
                let free = free >> 30;
                say(format_args!("INFO: skipping {name}: free space ({free} GiB) would breach {floor_gib} GiB safety floor"));
                missing.remove(&name);
                continue;
            }
        }
        let part = directory.join(format!("{name}.part"));
        if part.is_symlink() {
            say(format_args!(
                "ERROR: refusing symbolic-link partial destination {name}"
            ));
            failures.push(name);
            continue;
        }
        let status = Command::new("curl")
            .args(["--http1.1", "-fL", "-C", "-", "--retry", "3"])
            .args(["--retry-all-errors", "--max-time", "1800", "-o"])
            .arg(&part)
            .arg(&source)
            .status()
            .map_err(|error| format!("curl: {error}"))?;
        if !status.success() {
            let code = exit_code(status);
            say(format_args!(
                "WARN: Failed to download {name} (curl exit {code})"
            ));
            failures.push(name);
            continue;
        }
        if sha256_file(&part).as_ref() != Some(&digest) {
            say(format_args!("ERROR: sha256 MISMATCH for {name}"));
            on(&part, remove_if_present(&part))?;
            failures.push(name);
            continue;
        }
        publish_access(&part, directory)?;
        on(&dest, fs::rename(&part, &dest))?;
        record(&name, &source, &commit, &digest, directory)?;
        say(format_args!("Successfully provisioned {name}"));
        verified.insert(name);
    }

    if !required.is_empty() && required.is_subset(&verified) && !invalid_required {
        if let Some(marker) = ready {
            on(marker, touch(marker))?;
            publish_access(marker, &serving)?;
        }
    } else if !required.is_empty() || !failures.is_empty() {
        clear_marker(ready.as_deref());
    }
    let mut unfinished: Vec<_> = missing.difference(&verified).cloned().collect();
    unfinished.append(&mut failures);
    if unfinished.is_empty() {
        on(&paths.sentinel, touch(&paths.sentinel))?;
        progress("Complete\n")?;
        say("First-boot model provisioning complete (sentinel written).");
    } else {
        let names = unfinished.join(", ");
        progress(&format!("Incomplete: {names}\n"))?;
        say("Sentinel NOT written -- the timer will retry.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn hex(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    /// A hub on loopback that publishes `digest` for the weight and serves `body`, until dropped.
    struct Hub(
        std::sync::Arc<tiny_http::Server>,
        Option<std::thread::JoinHandle<()>>,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    );

    impl Hub {
        fn url(&self) -> String {
            format!("http://{}", self.0.server_addr())
        }

        /// The paths asked for since the last call.
        fn asked(&self) -> Vec<String> {
            std::mem::take(&mut self.2.lock().unwrap())
        }

        fn start(digest: &str, body: &'static [u8]) -> Hub {
            Hub::sized(digest, body, body.len())
        }

        fn sized(digest: &str, body: &'static [u8], size: usize) -> Hub {
            let server = std::sync::Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
            let api = format!(
                r#"{{"sha":"{COMMIT}","siblings":[{{"rfilename":"w.gguf","lfs":{{"sha256":"{digest}","size":{size}}}}}]}}"#
            );
            let held = server.clone();
            let asked = std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default();
            let log = asked.clone();
            let worker = std::thread::spawn(move || {
                for request in held.incoming_requests() {
                    log.lock().unwrap().push(request.url().to_owned());
                    let reply = match request.url() {
                        "/api/models/acme/repo/revision/main?blobs=true" => api.clone().into(),
                        url if url == format!("/acme/repo/resolve/{COMMIT}/w.gguf") => {
                            body.to_vec()
                        }
                        _ => Vec::new(),
                    };
                    let _ = request.respond(tiny_http::Response::from_data(reply));
                }
            });
            Hub(server, Some(worker), asked)
        }
    }

    impl Drop for Hub {
        fn drop(&mut self) {
            self.0.unblock();
            let _ = self.1.take().map(|worker| worker.join());
        }
    }

    /// A stand-in for the kernel's labels, kept per test thread and off until `start`.
    pub mod selinux {
        use super::*;
        use std::{cell::RefCell, collections::HashMap};

        #[derive(Default)]
        pub struct Labels {
            pub active: bool,
            pub deny: bool,
            held: HashMap<u64, Vec<u8>>,
            /// (path of the labelled descriptor, label) of every attempt.
            pub attempts: Vec<(PathBuf, String)>,
        }

        thread_local!(pub static LABELS: RefCell<Labels> = RefCell::default());

        pub fn active() -> bool {
            LABELS.with_borrow(|labels| labels.active)
        }

        pub fn get(file: &File) -> std::io::Result<Vec<u8>> {
            let inode = file.metadata()?.ino();
            let other = || b"system_u:object_r:var_lib_t:s0\0".to_vec();
            Ok(LABELS.with_borrow(|labels| labels.held.get(&inode).cloned().unwrap_or_else(other)))
        }

        pub fn set(file: &File, label: &[u8]) -> std::io::Result<()> {
            let inode = file.metadata()?.ino();
            let path = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
            let text = std::ffi::CStr::from_bytes_with_nul(label).unwrap();
            let text = text.to_str().unwrap().to_owned();
            LABELS.with_borrow_mut(|labels| {
                labels.attempts.push((path, text));
                if labels.deny {
                    return Err(std::io::Error::other("planted label denial"));
                }
                labels.held.insert(inode, label.to_vec());
                Ok(())
            })
        }

        pub fn start(deny: bool) {
            LABELS.set(Labels {
                active: true,
                deny,
                ..Labels::default()
            });
        }
    }

    fn ssot(serving: &Path) -> Value {
        toml::from_str(&format!(
            "[ai]\n[llamacpp]\nmodels_dir = {serving:?}\nbake_models = \"w.gguf=acme/repo:w.gguf\"\n"
        ))
        .unwrap()
    }

    #[test]
    fn a_run_installs_only_proven_weights_and_marks_only_verified_state() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let models = base.join("models");
        let (ready, weight) = (models.join(".ready"), models.join("w.gguf"));
        let good = hex(b"GGUF good");
        let mut paths = Paths {
            models: models.clone(),
            sentinel: base.join("done"),
            progress: base.join("progress"),
            hub: String::new(),
        };

        // Linked artifacts and ledgers are refused.
        let file = base.join("a");
        fs::write(&file, "x").unwrap();
        fs::hard_link(&file, base.join("b")).unwrap();
        let error = publish_access(&file, &base).unwrap_err().to_string();
        assert_eq!(error, "refusing a linked or nonregular model artifact");
        symlink(&file, base.join(LEDGER)).unwrap();
        let error = record("n", "s", "", "d", &base).unwrap_err().to_string();
        assert_eq!(error, "refusing symbolic-link provenance ledger");
        assert_eq!(fs::read_to_string(&file).unwrap(), "x");

        // A refused weight leaves nothing behind and clears both markers; without a digest it is not even fetched.
        for (label, digest) in [("mismatch", good.as_str()), ("no digest", "")] {
            let hub = Hub::start(digest, b"GGUF evil");
            paths.hub = hub.url();
            fs::create_dir(&models).unwrap();
            touch(&paths.sentinel).unwrap();
            touch(&ready).unwrap();
            provision(&ssot(&models), &paths, &mut None).unwrap();
            let fetched = hub.asked().iter().any(|path| path.contains("/resolve/"));
            assert_eq!(fetched, !digest.is_empty(), "{label}");
            assert_eq!(fs::read_dir(&models).unwrap().count(), 0, "{label}");
            assert!(!paths.sentinel.exists(), "{label}");
            let progress = fs::read_to_string(&paths.progress).unwrap();
            assert_eq!(progress, "Incomplete: w.gguf, w.gguf\n", "{label}");
            fs::remove_file(&paths.progress).unwrap();
            fs::remove_dir(&models).unwrap();
        }

        // A proven weight is published, and recorded once however often it is verified.
        let hub = Hub::start(&good, b"GGUF good");
        paths.hub = hub.url();
        for _ in 0..2 {
            provision(&ssot(&models), &paths, &mut None).unwrap();
        }
        assert_eq!(fs::read(&weight).unwrap(), b"GGUF good");
        assert_eq!(fs::metadata(&weight).unwrap().mode() & 0o777, 0o640);
        let ledger = fs::read_to_string(models.join(LEDGER)).unwrap();
        let rows: Vec<_> = ledger.lines().collect();
        let source = format!("{}/acme/repo/resolve/{COMMIT}/w.gguf", paths.hub);
        assert_eq!(rows[0], "name\tsource\tcommit\tsha256\trecorded_at");
        assert!(rows[1].starts_with(&format!("w.gguf\t{source}\t{COMMIT}\t{good}\t")));
        assert_eq!(rows.len(), 2);
        assert!(paths.sentinel.is_file() && ready.is_file());
        assert_eq!(fs::read_to_string(&paths.progress).unwrap(), "Complete\n");

        // A label denial clears both markers but keeps the weight.
        selinux::start(true);
        attempt(Ok(ssot(&models)), &paths);
        assert!(!paths.sentinel.exists() && !ready.exists());
        assert_eq!(fs::read(&weight).unwrap(), b"GGUF good");
        assert!(selinux::LABELS.with_borrow(|labels| !labels.attempts.is_empty()));
        let error = provision(&ssot(&models), &paths, &mut None).unwrap_err();
        assert!(error.to_string().contains("planted label denial"));

        // Behind a linked serving directory, the labels go to the real one.
        fs::remove_dir_all(&models).unwrap();
        fs::create_dir(&models).unwrap();
        let served = base.join("served");
        symlink(&models, &served).unwrap();
        selinux::start(false);
        attempt(Ok(ssot(&served)), &paths);
        assert!(paths.sentinel.is_file() && served.join(".ready").is_file());
        let attempts = selinux::LABELS.with_borrow(|labels| labels.attempts.clone());
        for path in ["", ".ready", "w.gguf.part"] {
            let path = models.join(path);
            assert!(attempts.iter().any(|row| row.0 == path), "{path:?}");
        }
        for (path, label) in attempts {
            assert!(!path.starts_with(&served), "{path:?}");
            assert_eq!(label, "system_u:object_r:container_ro_file_t:s0");
        }

        // A baked seed is verified without the hub, and neither labelled nor rewritten.
        fs::remove_dir_all(&models).unwrap();
        fs::remove_file(&paths.sentinel).unwrap();
        paths.hub = "http://127.0.0.1:1".into();
        let seed = base.join("seed");
        fs::create_dir(&seed).unwrap();
        fs::write(seed.join("w.gguf"), "GGUF good").unwrap();
        fs::write(seed.join(".ready"), "").unwrap();
        let row =
            format!("w.gguf\t{HUB}/acme/repo/resolve/{COMMIT}/w.gguf\t{COMMIT}\t{good}\tbuilt\n");
        fs::write(seed.join(LEDGER), row).unwrap();
        let state = || {
            ["w.gguf", ".ready", LEDGER].map(|name| {
                let meta = fs::metadata(seed.join(name)).unwrap();
                let stamp = (meta.mode(), meta.mtime(), meta.mtime_nsec());
                (fs::read(seed.join(name)).unwrap(), stamp)
            })
        };
        let before = state();
        selinux::start(true);
        attempt(Ok(ssot(&seed)), &paths);
        assert!(paths.sentinel.is_file());
        assert_eq!(state(), before);
        assert_eq!(fs::read_dir(&seed).unwrap().count(), 3);
        assert!(selinux::LABELS.with_borrow(|labels| labels.attempts.is_empty()));
    }

    /// A scratch /sys/class/drm of (node, PCI device, driver) rows.
    fn drm(rows: &[(&str, &str, &str)]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for (node, pci, driver) in rows {
            let (device, node) = (root.path().join(pci), root.path().join(node));
            fs::create_dir_all(&device).unwrap();
            fs::create_dir(&node).unwrap();
            symlink(&device, node.join("device")).unwrap();
            if !driver.is_empty() {
                symlink(format!("/drivers/{driver}"), device.join("driver")).unwrap();
            }
        }
        root
    }

    #[test]
    fn the_host_gpu_and_ram_choose_the_weights() {
        // The lowest-numbered amdgpu card with a render node is the one measured.
        let cards = drm(&[
            ("card10", "0000:0a", "amdgpu"),
            ("card2", "0000:02", "amdgpu"),
            ("card1", "0000:01", "amdgpu"),
            ("card0", "0000:00", "other"),
            ("renderD128", "0000:02", ""),
            ("renderD129", "0000:0a", ""),
            ("renderD130", "0000:00", ""),
            ("card2-DP-1", "0000:02", ""),
        ]);
        assert_eq!(amdgpu_mem_mib(cards.path(), &["amdgpu"]), None);
        let vram = cards.path().join("0000:02/mem_info_vram_total");
        fs::write(vram, "536870912\n").unwrap();
        assert_eq!(amdgpu_mem_mib(cards.path(), &["amdgpu"]), Some((512, 0)));

        let cfg: Value = toml::from_str(
            r#"
            [llamacpp]
            tier_policy = { vram_reserve_mib = 1000, apu_gpu_ram_fraction = 0.4 }
            tier_pin = { heavy = "big" }
            [llamacpp.tiers]
            heavy = [
                { model_file = "small.gguf", need_mib = 4000 },
                { model_file = "split-00002-of-00003.gguf", need_mib = 9000 },
                { name = "big", model_file = "big.gguf", need_mib = 90000, discrete_only = true },
            ]
            cpu_node = [
                { model_file = "cpu.gguf", min_ram_mib = 8000 },
                { model_file = "cpu-00001-of-00002.gguf", need_mib = 8000 },
            ]
            "#,
        )
        .unwrap();
        let split = "split-00001-of-00003.gguf";
        for (vram, gtt, apu, ram, split_fits) in [
            (10000, 0, false, 1, true),
            (9999, 0, false, 1, false),
            (500, 0, false, 1, false),
            (512, 9000, true, 22600, true),
            (512, 9000, true, 20000, false),
        ] {
            let files = heavy_files(&cfg, &Gpu { vram, gtt, apu }, ram).unwrap();
            let mut expected = vec!["big.gguf", "small.gguf"];
            expected.extend(split_fits.then_some(split));
            let label = format!("vram={vram} gtt={gtt} apu={apu} ram={ram}");
            assert_eq!(Vec::from_iter(files), expected, "{label}");
        }
        let heavy = BTreeSet::from([split.to_owned()]);
        for (name, ram, expected) in [
            ("split-00003-of-00003.gguf", Some(1), true),
            ("unlisted.gguf", Some(1), true),
            ("small.gguf", Some(99999), false),
            ("cpu.gguf", Some(7999), false),
            ("cpu.gguf", Some(8000), true),
            ("cpu.gguf", None, true),
            ("cpu-00002-of-00002.gguf", Some(7999), false),
            ("cpu-00002-of-00002.gguf", Some(8000), true),
            ("loose-00002-of-00002.gguf", Some(1), true),
        ] {
            let fits = eligible(name, at(&cfg, "llamacpp.tiers"), ram, &heavy).unwrap();
            assert_eq!(fits, expected, "{name} ram={ram:?}");
        }

        // The shipped tier rows, on a host whose only GPU is one DRM card.
        const Q4: &str = "Qwen3.5-4B-Q4_K_M.gguf";
        const Q8: &str = "Qwen3.5-4B-Q8_0.gguf";
        const MOE: &str = "gpt-oss-20b-MXFP4.gguf";
        const DENSE: &str = "Muse-Glimmer-1.5-30B-Q4_K_M.gguf";
        const DENSE8: &str = "Muse-Glimmer-1.5-30B-Q8_0.gguf";
        const HELD: &[&str] = &[Q4, Q8, MOE];
        const ALL: &[&str] = &[DENSE, Q4, Q8, MOE];
        /// (VRAM, GTT, RAM) in MiB.
        type Host = (i64, i64, i64);
        let (small, large) = ((1024, 6965, 13931), (512, 64250, 128500));
        let (starved, dgpu) = ((1024, 6965, 4096), (24560, 16000, 32100));
        let rows: [(&str, &str, &str, Host, &[&str]); 7] = [
            ("auto", "", "amdgpu", small, &[Q4]),
            // Below every row: still the first row's GGUF, the picker's fallback.
            ("auto", "", "amdgpu", starved, &[Q4]),
            // An engine pinned to the other GPU kind has no GPU here.
            ("llamacpp", "", "amdgpu", small, &[]),
            // An APU gets a discrete-only GGUF only when it is pinned.
            ("auto", "", "amdgpu", large, HELD),
            ("auto", "gpu-24g-dense", "amdgpu", large, ALL),
            ("auto", "", "amdgpu", dgpu, ALL),
            ("auto", "", "nouveau", dgpu, &[]),
        ];
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let mut cfg: Value = toml::from_str(&fs::read_to_string(shipped).unwrap()).unwrap();
        cfg["llamacpp"]["tier_policy"]["nvidia_smi"] = vec!["/absent/nvidia-smi"].into();
        for (engine, pin, driver, host, expected) in rows {
            let pci = "0000:7a:00.0";
            let card = drm(&[("card1", pci, driver), ("renderD128", pci, "")]);
            for (kind, mib) in [("vram", host.0), ("gtt", host.1)] {
                let file = card.path().join(format!("{pci}/mem_info_{kind}_total"));
                fs::write(file, format!("{}\n", mib << 20)).unwrap();
            }
            cfg["ai"]["heavy_engine"] = engine.into();
            cfg["llamacpp"]["tier_pin"]["heavy"] = pin.into();
            let gpu = heavy_gpu(&cfg, card.path()).unwrap();
            let files = gpu.map(|gpu| heavy_files(&cfg, &gpu, host.2).unwrap());
            let label = format!("engine={engine} pin={pin} driver={driver} host={host:?}");
            assert_eq!(
                Vec::from_iter(files.unwrap_or_default()),
                expected,
                "{label}"
            );
        }

        // The same rows on an NVIDIA card, measured by the first tool that answers.
        cfg["ai"]["heavy_engine"] = "auto".into();
        cfg["llamacpp"]["tier_pin"]["heavy"] = "".into();
        let rows = |path: &str, key: &str| -> BTreeSet<String> {
            let rows = at(&cfg, path).unwrap().as_array().unwrap();
            let name = |row: &Value| row[key].as_str().unwrap().to_owned();
            rows.iter().map(name).collect()
        };
        let heavy = rows("llamacpp.tiers.heavy", "model_file");
        assert!(heavy.is_subset(&rows("ai.firstboot_models", "name")));
        let tools = tempfile::tempdir().unwrap();
        let tool = |name: &str, body: &str| {
            let path = tools.path().join(name).to_str().unwrap().to_owned();
            // Written by a shell: a file this process still has open cannot be run.
            let write = "printf '#!/bin/sh\n%s\n' \"$2\" >\"$1\" && chmod +x \"$1\"";
            let done = run(&["sh", "-c", write, "sh", &path, body], None, None);
            assert_eq!(done.unwrap().code, 0);
            Value::from(path)
        };
        for (cards, expected) in [
            ("", &[][..]),
            ("2048", &[Q4]),
            ("6144", &[Q4]),
            ("8192", &[Q4]),
            ("12282", &[Q4, Q8]),
            ("16380", HELD),
            ("8192 24564", ALL),
            ("32607", &[DENSE, DENSE8, Q4, Q8, MOE]),
        ] {
            let answer = match cards {
                "" => "exit 9".into(),
                _ => format!("printf '%s\\n' {cards}"),
            };
            cfg["llamacpp"]["tier_policy"]["nvidia_smi"] = Value::Array(vec![
                "/absent/nvidia-smi".into(),
                tool("dead", "echo 99999; exit 9"),
                tool("answers", &answer),
                tool("later", if cards.is_empty() { "" } else { "echo 99999" }),
            ]);
            let gpu = heavy_gpu(&cfg, Path::new("/absent")).unwrap();
            let files = gpu.map(|gpu| heavy_files(&cfg, &gpu, 32100).unwrap());
            let files = Vec::from_iter(files.unwrap_or_default());
            assert_eq!(files, expected, "cards of {cards} MiB");
        }
    }

    #[test]
    fn a_run_starts_from_any_state_the_host_is_in() {
        const GOOD: &[u8] = b"GGUF good";
        const LISTED: &str = "https://huggingface.co/acme/repo/resolve/main/w.gguf";
        let api = "/api/models/acme/repo/revision/main?blobs=true".to_owned();
        let blob = format!("/acme/repo/resolve/{COMMIT}/w.gguf");
        let good = hex(GOOD);
        let hub = Hub::start(&good, GOOD);
        let start = || {
            let root = tempfile::tempdir().unwrap();
            let paths = paths(root.path(), &hub.url());
            fs::create_dir(&paths.models).unwrap();
            (root, paths)
        };
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        let optional = |more: &str| -> Value {
            let list = format!("[{{ name = 'w.gguf', source = '{LISTED}' }}]");
            toml::from_str(&format!("[ai]\nfirstboot_models = {list}\n{more}")).unwrap()
        };

        // Settings that cannot be used leave no marker, and nothing is asked of the hub.
        let models = "firstboot_models = ";
        let bake = "[llamacpp]\nbake_models = ";
        for (setting, value, asked) in [
            (
                models,
                "[{ name = '../escaped', source = 'https://x.invalid/w' }]",
                0,
            ),
            (models, "[{ name = 'x.gguf', source = 7 }]", 0),
            (
                models,
                "[{ name = { bad = 1 }, source = 'https://x.invalid/x' }]",
                0,
            ),
            (models, "{}", 0),
            ("firstboot_pulls = ", "'false'", 0),
            (bake, "['bad']", 0),
            (
                bake,
                "'w.gguf=acme/repo:w.gguf'\nmodels_dir = '/absent/served'",
                0,
            ),
            (bake, "'missing.gguf=acme/repo:missing.gguf'", 1),
        ] {
            let config = format!("[ai]\n{setting}{value}");
            let (root, paths) = start();
            let ready = paths.models.join(".ready");
            touch(&paths.sentinel).unwrap();
            touch(&ready).unwrap();
            attempt(Ok(toml::from_str(&config).unwrap()), &paths);
            assert!(!paths.sentinel.exists() && !ready.exists(), "{config}");
            assert!(!root.path().join("escaped").exists(), "{config}");
            assert_eq!(hub.asked().len(), asked, "{config}");
        }

        // Pulls turned off: nothing is fetched, and a later run may still do it.
        let (_root, paths) = start();
        let mut cfg = ssot(&paths.models);
        let ai = cfg["ai"].as_table_mut().unwrap();
        ai.insert("firstboot_pulls".into(), false.into());
        attempt(Ok(cfg), &paths);
        assert!(hub.asked().is_empty() && !paths.sentinel.exists());

        // A broken file is replaced; a model that is both listed and required is fetched once.
        let weight = paths.models.join("w.gguf");
        fs::write(&weight, "broken").unwrap();
        let mut cfg = optional("");
        let lane = ssot(&paths.models)["llamacpp"].clone();
        cfg.as_table_mut().unwrap().insert("llamacpp".into(), lane);
        attempt(Ok(cfg), &paths);
        assert_eq!(fs::read(&weight).unwrap(), GOOD);
        assert_eq!(hub.asked(), [api.clone(), blob]);
        assert!(paths.sentinel.is_file() && paths.models.join(".ready").is_file());

        // A file its ledger proves needs no network; only its permissions are repaired.
        let (_root, paths) = start();
        let (weight, ledger) = (paths.models.join("w.gguf"), paths.models.join(LEDGER));
        let at_commit = LISTED.replace("main", COMMIT);
        let row = format!("w.gguf\t{at_commit}\t{COMMIT}\t{good}\tbuilt\n");
        let written = format!("name\tsource\tcommit\tsha256\trecorded_at\n{row}");
        for (file, content) in [(&weight, GOOD), (&ledger, written.as_bytes())] {
            fs::write(file, content).unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        attempt(Ok(optional("")), &paths);
        assert!(hub.asked().is_empty() && paths.sentinel.is_file());
        assert_eq!((mode(&weight), mode(&ledger)), (0o640, 0o640));
        assert_eq!(fs::read_to_string(&ledger).unwrap(), written);

        // A baked seed is proven by the image's bill of materials, but only for the same source.
        for (repo, sbom, proven) in [
            ("acme/repo", true, true),
            ("other/repo", true, false),
            ("other/repo", false, false),
        ] {
            let (root, paths) = start();
            let seed = root.path().join("llamacpp/models");
            fs::create_dir_all(&seed).unwrap();
            fs::create_dir_all(root.path().join("artifacts/sbom")).unwrap();
            fs::write(seed.join("w.gguf"), GOOD).unwrap();
            touch(&seed.join(".ready")).unwrap();
            if sbom {
                let row = format!("w.gguf\tgguf\t{repo}\tw.gguf\t{good}\n");
                fs::write(root.path().join("artifacts/sbom/models.tsv"), row).unwrap();
            } else {
                let row = row.replace("acme/repo", repo);
                fs::write(seed.join(LEDGER), row.replace(&good, &hex(b"prior"))).unwrap();
                fs::write(seed.join("w.gguf"), "prior").unwrap();
            }
            let held = fs::read(seed.join("w.gguf")).unwrap();
            attempt(Ok(ssot(&seed)), &paths);
            let label = format!("{repo} sbom={sbom}");
            // Without a record the hub's digest decides; the seed itself is never written.
            assert_eq!(hub.asked().len(), usize::from(!proven), "{label}");
            assert_eq!(paths.sentinel.exists(), held == GOOD, "{label}");
            assert_eq!(fs::read(seed.join("w.gguf")).unwrap(), held, "{label}");
            assert!(!paths.models.join("w.gguf").exists(), "{label}");
        }

        // A serving directory that does not exist yet becomes a link to the store.
        let (root, paths) = start();
        let served = root.path().join("served");
        attempt(Ok(ssot(&served)), &paths);
        assert!(served.is_symlink() && served.join(".ready").is_file());
        assert_eq!(fs::read(served.join("w.gguf")).unwrap(), GOOD);
        hub.asked();

        // A model this host cannot serve is left out and does not keep the run open.
        let ram = host_ram_mib().unwrap();
        let huge = Hub::sized(&good, GOOD, 1 << 60);
        let tier = |lane: &str, need: i64| {
            format!(
                "firstboot_min_free_gib = 0\n[llamacpp.heavy_auto]\nprefer = ['cuda']\n\
                 [llamacpp.tier_policy]\nnvidia_smi = ['/absent']\n\
                 [[llamacpp.tiers.{lane}]]\nmodel_file = 'w.gguf'\nneed_mib = {need}"
            )
        };
        let floor = |gib: i64| format!("firstboot_min_free_gib = {gib}");
        let (no_gpu, full) = (tier("heavy", 1), floor(1 << 30));
        for (label, hub, more, held, fetched) in [
            ("fits the memory", &hub, tier("cpu_node", ram), false, true),
            (
                "too much memory",
                &hub,
                tier("cpu_node", ram + 1),
                false,
                false,
            ),
            ("needs a GPU", &hub, no_gpu, false, false),
            ("fits the disk", &hub, floor(1), false, true),
            ("too big for the disk", &huge, floor(1), false, false),
            ("a full disk", &hub, full.clone(), false, false),
            ("already there on a full disk", &hub, full, true, true),
        ] {
            let (_root, mut paths) = start();
            paths.hub = hub.url();
            let weight = paths.models.join("w.gguf");
            if held {
                fs::write(&weight, GOOD).unwrap();
            }
            attempt(Ok(optional(&more)), &paths);
            assert_eq!(weight.is_file(), fetched, "{label}");
            assert!(paths.sentinel.is_file(), "{label}");
        }

        // A failed download keeps its partial file for the next run, and marks nothing.
        let (_root, paths) = start();
        let part = paths.models.join("w.gguf.part");
        fs::write(&part, "GGUF").unwrap();
        let mut cfg = optional("");
        let entry = cfg["ai"]["firstboot_models"][0].as_table_mut().unwrap();
        entry.insert("source".into(), "--no-such-option".into());
        entry.insert("sha256".into(), good.as_str().into());
        attempt(Ok(cfg), &paths);
        assert!(!paths.sentinel.exists() && !paths.models.join("w.gguf").exists());
        assert_eq!(fs::read(&part).unwrap(), b"GGUF");
    }

    #[test]
    fn an_interrupted_download_resumes_where_it_stopped() {
        use std::{io::BufRead, net::TcpListener};
        let payload: Vec<u8> = (0..16384u32).map(|n| (n % 251) as u8).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/w.gguf", listener.local_addr().unwrap());
        let (tell, ranges) = std::sync::mpsc::channel();
        let served = payload.clone();
        std::thread::spawn(move || {
            for (turn, stream) in listener.incoming().flatten().enumerate() {
                let head = std::io::BufReader::new(&stream)
                    .lines()
                    .map_while(Result::ok);
                let head: Vec<String> = head.take_while(|line| !line.is_empty()).collect();
                let range = head
                    .iter()
                    .find_map(|line| line.strip_prefix("Range: bytes="));
                let range = range.unwrap_or("0-").trim_end_matches('-').to_owned();
                let from: usize = range.parse().unwrap();
                tell.send(from).unwrap();
                let (rest, all) = (&served[from..], served.len());
                let length = rest.len();
                let _ = write!(
                    &stream,
                    "HTTP/1.1 206 Partial Content\r\nConnection: close\r\nContent-Length: {length}\r\n\
                     Content-Range: bytes {from}-{}/{all}\r\n\r\n",
                    all - 1
                );
                // The first answer breaks off halfway.
                let cut = if turn == 0 { length / 2 } else { length };
                let _ = (&stream).write_all(&rest[..cut]);
            }
        });
        let root = tempfile::tempdir().unwrap();
        let paths = paths(root.path(), "");
        fs::create_dir(&paths.models).unwrap();
        let part = paths.models.join("w.gguf.part");
        fs::write(&part, &payload[..1024]).unwrap();
        // What a service with a strict umask leaves behind.
        fs::set_permissions(&part, fs::Permissions::from_mode(0o600)).unwrap();
        let mut cfg = ssot(&paths.models);
        let entry = format!(
            "name = 'w.gguf'\nsource = '{url}'\nsha256 = '{}'",
            hex(&payload)
        );
        let entry: Value = toml::from_str(&entry).unwrap();
        let ai = cfg["ai"].as_table_mut().unwrap();
        ai.insert("firstboot_models".into(), vec![entry].into());
        attempt(Ok(cfg), &paths);
        let weight = paths.models.join("w.gguf");
        assert_eq!(fs::read(&weight).unwrap(), payload);
        assert_eq!(fs::metadata(&weight).unwrap().mode() & 0o777, 0o640);
        assert!(!part.exists() && paths.sentinel.is_file());
        assert!(paths.models.join(".ready").is_file());
        let ranges: Vec<usize> = ranges.try_iter().collect();
        assert_eq!(ranges[0], 1024);
        assert!(ranges.len() >= 2, "{ranges:?}");
    }

    fn paths(root: &Path, hub: &str) -> Paths {
        Paths {
            models: root.join("models"),
            sentinel: root.join("done"),
            progress: root.join("progress"),
            hub: hub.into(),
        }
    }

    #[test]
    fn a_store_seeded_by_the_cache_command_boots_without_the_network() {
        use super::super::mios_models::cache;
        for tampered in [false, true] {
            let root = tempfile::tempdir().unwrap();
            // Every address a download could use; it counts callers and hangs up.
            let network = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let hub = format!("http://{}", network.local_addr().unwrap());
            let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = calls.clone();
            std::thread::spawn(move || {
                for _ in network.incoming() {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            });
            let paths = paths(root.path(), &hub);
            let sources = [
                ("hub.gguf", format!("{HUB}/acme/repo/resolve/main/hub.gguf")),
                ("url.gguf", format!("{hub}/url.gguf")),
            ];
            let usb = root.path().join("usb");
            fs::create_dir(&usb).unwrap();
            let mut ledger = "name\tsource\tcommit\tsha256\trecorded_at\n".to_owned();
            let mut models = Vec::new();
            for (name, source) in &sources {
                let held: &[u8] = if tampered { b"EVIL" } else { b"GGUF good" };
                fs::write(usb.join(name), held).unwrap();
                ledger += &format!("{name}\t{source}\t\t{}\tx\n", hex(b"GGUF good"));
                let model = format!("name = {name:?}\nsource = {source:?}");
                models.push(toml::from_str::<toml::Table>(&model).unwrap());
            }
            fs::write(usb.join(LEDGER), ledger).unwrap();
            let entries: Vec<_> = models
                .iter()
                .zip(&sources)
                .map(|(model, (name, _))| (name.to_string(), Value::Table(model.clone())))
                .collect();
            let code = cache(&usb, &paths.models, &entries).unwrap();
            if tampered {
                assert_eq!(code, 1);
                assert_eq!(fs::read_dir(&paths.models).unwrap().count(), 0);
                continue;
            }
            assert_eq!(code, 0);

            let mut cfg = ssot(root.path());
            cfg["llamacpp"]["bake_models"] = "".into();
            let list = models.into_iter().map(Value::Table).collect();
            let ai = cfg["ai"].as_table_mut().unwrap();
            ai.insert("firstboot_models".into(), Value::Array(list));
            provision(&cfg, &paths, &mut None).unwrap();
            assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
            for (name, _) in &sources {
                assert_eq!(fs::read(paths.models.join(name)).unwrap(), b"GGUF good");
            }
            assert!(paths.sentinel.is_file());
            assert_eq!(fs::read_to_string(&paths.progress).unwrap(), "Complete\n");
        }
    }

    #[test]
    fn from_test_mios_models() {
        let digest = hex(b"GGUF good");
        for (label, body, sha256, accepted) in [
            ("matching", &b"GGUF good"[..], digest.as_str(), true),
            ("substituted", b"GGUF evil", &digest, false),
            ("empty", b"", &digest, false),
            ("invalid digest", b"GGUF good", "deadbeef", false),
            ("unprovable digest", b"GGUF good", "", false),
            ("missing", b"GGUF good", &digest, false),
        ] {
            let root = tempfile::tempdir().unwrap();
            let hub = Hub::start("", body);
            let paths = paths(root.path(), &format!("http://{}", hub.0.server_addr()));
            let ready = paths.models.join(".ready");
            fs::create_dir(&paths.models).unwrap();
            if !accepted {
                touch(&paths.sentinel).unwrap();
                touch(&ready).unwrap();
            }
            // With `--version` as its address curl succeeds and leaves no file.
            let source = match label {
                "missing" => "--version".into(),
                _ => format!("{}/acme/repo/resolve/{COMMIT}/w.gguf", paths.hub),
            };
            let mut cfg = ssot(&paths.models);
            let entry = format!("name = 'w.gguf'\nsource = '{source}'\nsha256 = '{sha256}'");
            let entry: Value = toml::from_str(&entry).unwrap();
            cfg["ai"]
                .as_table_mut()
                .unwrap()
                .insert("firstboot_models".into(), vec![entry].into());
            provision(&cfg, &paths, &mut None).unwrap();

            assert_eq!(paths.sentinel.is_file(), accepted, "{label}");
            let progress = fs::read_to_string(&paths.progress).unwrap();
            if accepted {
                assert_eq!(progress, "Complete\n");
                assert_eq!(fs::read(paths.models.join("w.gguf")).unwrap(), body);
                let ledger = fs::read_to_string(paths.models.join(LEDGER)).unwrap();
                let row = format!("w.gguf\t{source}\t\t{digest}\t");
                assert!(ledger.lines().any(|line| line.starts_with(&row)));
                assert!(ready.is_file() && !paths.models.join("w.gguf.part").exists());
            } else {
                assert_eq!(fs::read_dir(&paths.models).unwrap().count(), 0, "{label}");
                assert!(progress.contains("w.gguf"), "{label}: {progress}");
            }
        }
    }
}
