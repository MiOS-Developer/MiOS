// AI-hint: Disposable native graphical proof through dedicated Cage and one connected FD.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
use super::{broker_plan, field, string};
use serde_json::Value as Json;
use sha2::{Digest, Sha256};
use std::env;
use std::ffi::CString;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{
    symlink, DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt,
};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use toml::Value;

const CAGE: &str = "/usr/bin/cage";
const PODMAN: &str = "/usr/bin/podman";
const OWNER: u32 = 1000;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn owner() -> u32 {
    unsafe { libc::geteuid() }
}
fn private_dir(p: &Path) -> Result<(), String> {
    let mut d = DirBuilder::new();
    d.mode(0o700).create(p).map_err(err)?;
    Ok(())
}
struct Temp(PathBuf);
impl Temp {
    fn new(runtime: &Path) -> Result<Self, String> {
        let path = runtime.join("mios-agent-apps-XXXXXX");
        let mut raw = CString::new(path.to_string_lossy().as_bytes())
            .map_err(err)?
            .into_bytes_with_nul();
        let rc = unsafe { libc::mkdtemp(raw.as_mut_ptr().cast()) };
        if rc.is_null() {
            return Err(err(std::io::Error::last_os_error()));
        }
        raw.pop();
        let path = PathBuf::from(String::from_utf8(raw).map_err(err)?);
        Ok(Self(path))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn actual_socket(runtime: &Path, name: &str) -> Result<(PathBuf, String), String> {
    let suffix = name
        .strip_prefix("wayland-")
        .ok_or("invalid display socket name")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return Err("invalid display socket name".into());
    }
    let p = runtime.join(name);
    let st = fs::symlink_metadata(&p).map_err(err)?;
    if !st.file_type().is_socket() || st.uid() != OWNER {
        return Err("display socket is not owned by graphical operator".into());
    }
    Ok((p, format!("{}:{}", st.dev(), st.ino())))
}
fn private_directory(path: &Path) -> Result<PathBuf, String> {
    let p = path.canonicalize().map_err(err)?;
    let st = fs::symlink_metadata(path).map_err(err)?;
    if p != path || !st.is_dir() || st.uid() != OWNER || (st.mode() & 0o077) != 0 {
        return Err("not an operator-owned private directory".into());
    }
    Ok(p)
}
fn storage_path(p: &Path, initialize: bool) -> Result<PathBuf, String> {
    let canonical = p.canonicalize().map_err(err)?;
    let st = fs::symlink_metadata(p).map_err(err)?;
    if !st.is_file() || st.uid() != OWNER || st.mode() & 0o022 != 0 || canonical != p {
        return Err("invalid private storage config".into());
    }
    let dir = private_directory(canonical.parent().ok_or("storage parent absent")?)?;
    let cfg: Value = toml::from_str(&fs::read_to_string(&canonical).map_err(err)?).map_err(err)?;
    let storage = field(&cfg, "storage")?;
    let graph = private_directory(Path::new(string(storage, "graphroot")?))?;
    let runroot = PathBuf::from(string(storage, "runroot")?);
    if !graph.starts_with(&dir) {
        return Err("graphroot is outside own private store".into());
    }
    if !runroot.starts_with(&dir) {
        if initialize && (owner() != OWNER || unsafe { libc::getuid() } != OWNER) {
            return Err("runtime setup requires MiOS operator UID1000".into());
        }
        if string(storage, "driver")? != "overlay" {
            return Err("split store requires overlay".into());
        }
        verify_split_storage(&dir, &graph, &runroot, initialize)?;
    } else {
        // Never recreate legacy contained stores or their persistent directories.
        private_directory(&runroot)?;
    }
    Ok(canonical)
}

fn checked_output(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("/usr/bin/timeout")
        .arg("5")
        .arg(program)
        .args(args)
        .output()
        .map_err(err)?;
    if !out.status.success() {
        return Err(format!("storage check failed: {program}"));
    }
    String::from_utf8(out.stdout).map_err(err)
}
fn mounted(path: &Path) -> Result<Json, String> {
    let p = path.to_str().ok_or("invalid storage path")?;
    let raw = checked_output(
        "/usr/bin/findmnt",
        &[
            "--json",
            "-o",
            "SOURCE,TARGET,FSTYPE,OPTIONS",
            "--target",
            p,
        ],
    )?;
    let data: Json = serde_json::from_str(&raw).map_err(err)?;
    data["filesystems"]
        .as_array()
        .and_then(|a| a.first())
        .cloned()
        .ok_or("missing storage mount".into())
}
fn exact_runtime_mount(runtime: &Path, mount: &Json) -> bool {
    mount["target"].as_str() == runtime.to_str()
        && mount["fstype"] == "tmpfs"
        && mount["options"]
            .as_str()
            .is_some_and(|s| s.split(',').any(|x| x == "rw"))
}

fn split_layout(
    parent: &Path,
    graph: &Path,
    runroot: &Path,
    graph_mount: &Json,
    runtime_mount: &Json,
    xfs: &str,
) -> Result<(), String> {
    let base = parent.parent().ok_or("missing mounted base")?;
    let digest = format!(
        "{:x}",
        Sha256::digest(parent.to_str().ok_or("invalid store parent")?.as_bytes())
    );
    let expected =
        Path::new("/run/user/1000").join(format!("mios-agent-apps-store-1000-{}", &digest[..16]));
    if parent.file_name().and_then(|n| n.to_str()) != Some(".mios-agent-apps-store-1000")
        || graph != parent.join("graph")
        || runroot != expected
        || graph_mount["target"].as_str() != base.to_str()
        || graph_mount["fstype"] != "xfs"
        || !graph_mount["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("/dev/"))
        || !graph_mount["options"]
            .as_str()
            .is_some_and(|s| s.split(',').any(|x| x == "rw"))
        || !xfs.contains("ftype=1")
        || !exact_runtime_mount(Path::new("/run/user/1000"), runtime_mount)
    {
        return Err("split store is not exact local XFS + private tmpfs runroot".into());
    }
    Ok(())
}
fn verify_runtime_child(runtime: &Path, runroot: &Path, initialize: bool) -> Result<(), String> {
    if runroot.parent() != Some(runtime) {
        return Err("runtime child is outside operator session".into());
    }
    let initial = fs::symlink_metadata(runtime).map_err(err)?;
    if private_directory(runtime)? != runtime
        || initial.mode() & 0o7777 != 0o700
        || !exact_runtime_mount(runtime, &mounted(runtime)?)
    {
        return Err("operator runtime is not exact writable private session tmpfs".into());
    }
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(runtime)
        .map_err(err)?;
    let actual = parent.metadata().map_err(err)?;
    if (initial.dev(), initial.ino()) != (actual.dev(), actual.ino())
        || actual.uid() != OWNER
        || actual.mode() & 0o7777 != 0o700
    {
        return Err("operator runtime identity changed".into());
    }
    let name = CString::new(
        runroot
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("invalid runroot name")?,
    )
    .map_err(err)?;
    if initialize {
        // Only the exact deterministic child has already passed the split-layout
        // and persistent graph gates. Never create parents or modify existing modes.
        let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(err(error));
            }
        }
    }
    let raw = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            return Err("private session runroot is absent; initialize the configured runtime before dock inspection".into());
        }
        return Err(err(error));
    }
    let child = unsafe { fs::File::from_raw_fd(raw) };
    let st = child.metadata().map_err(err)?;
    let by_path = fs::symlink_metadata(runroot).map_err(err)?;
    if private_directory(runroot)? != runroot
        || !st.is_dir()
        || st.uid() != OWNER
        || st.mode() & 0o7777 != 0o700
        || st.dev() != actual.dev()
        || (st.dev(), st.ino()) != (by_path.dev(), by_path.ino())
        || !exact_runtime_mount(runtime, &mounted(runroot)?)
    {
        return Err("runtime child is not exact owner-private session directory".into());
    }
    Ok(())
}

fn verify_split_storage(
    parent: &Path,
    graph: &Path,
    runroot: &Path,
    initialize: bool,
) -> Result<(), String> {
    let base = parent
        .parent()
        .and_then(Path::to_str)
        .ok_or("missing mounted XFS base")?;
    let runtime = Path::new("/run/user/1000");
    if env::var_os("XDG_RUNTIME_DIR").as_deref() != Some(runtime.as_os_str())
        || private_directory(runtime)? != runtime
    {
        return Err("canonical operator graphical session runtime required".into());
    }
    split_layout(
        parent,
        graph,
        runroot,
        &mounted(graph)?,
        &mounted(runtime)?,
        &checked_output("/usr/bin/xfs_info", &[base])?,
    )?;
    // Require the normal graphroot SELinux equivalence before touching the
    // tmpfs child, rather than changing policy, access or labels.
    let home =
        PathBuf::from(env::var("HOME").map_err(err)?).join(".local/share/containers/storage");
    let home = home.to_str().ok_or("invalid default storage")?;
    let graph = graph.to_str().ok_or("invalid graph path")?;
    let expected = checked_output("/usr/bin/matchpathcon", &["-n", home])?;
    let actual = checked_output("/usr/bin/matchpathcon", &["-n", graph])?;
    let typ = expected
        .trim()
        .split(':')
        .nth(2)
        .filter(|t| !t.is_empty())
        .ok_or("missing default graph SELinux type")?;
    if actual.trim().split(':').nth(2) != Some(typ) {
        return Err("missing normal rootless graph SELinux equivalence".into());
    }
    checked_output("/usr/bin/matchpathcon", &["-V", graph])?;
    verify_runtime_child(runtime, runroot, initialize)
}

pub(super) fn initialize_runtime(storage: &Path) -> Result<Json, String> {
    if owner() != OWNER || unsafe { libc::getuid() } != OWNER {
        return Err("runtime setup requires MiOS operator UID1000".into());
    }
    let storage = storage_path(storage, true)?;
    Ok(serde_json::json!({"storage_config":storage,"activation":false,"copy_started":false}))
}

fn non_chroot_rules(v: &Json) -> Result<(Json, Vec<Json>), String> {
    let mut header = v.as_object().ok_or("invalid seccomp profile")?.clone();
    let rules = header
        .remove("syscalls")
        .ok_or("missing seccomp syscalls")?;
    let rules = rules
        .as_array()
        .ok_or("invalid seccomp rules")?
        .iter()
        .filter(|r| {
            !r["names"]
                .as_array()
                .is_some_and(|n| n.iter().any(|s| s == "chroot"))
        })
        .cloned()
        .collect();
    Ok((Json::Object(header), rules))
}
fn scoped_profile(original: &Json, modified: &Json) -> Result<(), String> {
    if non_chroot_rules(original)? != non_chroot_rules(modified)?
        || original["defaultAction"] != "SCMP_ACT_ERRNO"
    {
        return Err("not the existing confinement plus one chroot syscall change".into());
    }
    let orig: Vec<&Json> = original["syscalls"]
        .as_array()
        .ok_or("invalid default profile")?
        .iter()
        .filter(|r| {
            r["names"]
                .as_array()
                .is_some_and(|a| a.iter().any(|s| s == "chroot"))
        })
        .collect();
    if orig.len() != 2
        || orig
            .iter()
            .any(|r| r["names"] != serde_json::json!(["chroot"]))
        || !orig.iter().any(|r| {
            r["action"] == "SCMP_ACT_ALLOW"
                && r["includes"]["caps"] == serde_json::json!(["CAP_SYS_CHROOT"])
        })
        || !orig.iter().any(|r| {
            r["action"] == "SCMP_ACT_ERRNO"
                && r["excludes"]["caps"] == serde_json::json!(["CAP_SYS_CHROOT"])
        })
    {
        return Err("unexpected default chroot admission; manual review required".into());
    }
    let rows: Vec<&Json> = modified["syscalls"]
        .as_array()
        .ok_or("invalid scoped profile")?
        .iter()
        .filter(|r| {
            r["names"]
                .as_array()
                .is_some_and(|a| a.iter().any(|s| s == "chroot"))
        })
        .collect();
    if rows.len() != 1 {
        return Err("invalid single chroot rule".into());
    }
    let r = rows[0];
    if r["names"] != serde_json::json!(["chroot"])
        || r["action"] != "SCMP_ACT_ALLOW"
        || ["args", "includes", "excludes"].iter().any(|k| {
            r.get(k).is_some_and(|x| match x {
                Json::Array(a) => !a.is_empty(),
                Json::Object(o) => !o.is_empty(),
                _ => true,
            })
        })
    {
        return Err("invalid single chroot rule".into());
    }
    Ok(())
}
fn seccomp_file(p: &Path) -> Result<PathBuf, String> {
    let st = fs::symlink_metadata(p).map_err(err)?;
    if !st.is_file()
        || st.uid() != OWNER
        || st.mode() & 0o077 != 0
        || p.canonicalize().map_err(err)? != p
    {
        return Err("canary seccomp derivative must be private owner-owned regular file".into());
    }
    let def = Path::new("/usr/share/containers/seccomp.json");
    let ds = fs::metadata(def).map_err(err)?;
    if !ds.is_file() || ds.uid() != 0 || ds.mode() & 0o022 != 0 {
        return Err("untrusted system seccomp profile".into());
    }
    let original = serde_json::from_str(&fs::read_to_string(def).map_err(err)?).map_err(err)?;
    let modified = serde_json::from_str(&fs::read_to_string(p).map_err(err)?).map_err(err)?;
    scoped_profile(&original, &modified)?;
    Ok(p.to_path_buf())
}
fn cursor_theme(cfg: &Value) -> Result<(String, String, PathBuf), String> {
    let a = field(cfg, "appearance")?;
    let theme = string(a, "cursor_theme")?;
    let size = field(a, "cursor_size")?
        .as_integer()
        .ok_or("invalid cursor size")?;
    if theme.is_empty()
        || theme == "."
        || theme == ".."
        || !theme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        || !(8..=128).contains(&size)
    {
        return Err("invalid MiOS cursor projection".into());
    }
    let p = Path::new("/usr/share/icons").join(theme);
    if !p.is_dir() || p.canonicalize().map_err(err)? != p {
        return Err("canonical system cursor not installed".into());
    }
    Ok((theme.into(), size.to_string(), p))
}
fn trust_asset(p: &Path) -> Result<fs::Metadata, String> {
    let s = fs::symlink_metadata(p).map_err(err)?;
    if s.uid() != 0 || (!s.file_type().is_symlink() && s.mode() & 0o022 != 0) {
        return Err("untrusted canonical cursor asset".into());
    }
    Ok(s)
}
fn stage_theme(source: &Path, target: &Path, theme: &str) -> Result<(), String> {
    trust_asset(source)?;
    let cursors = source.join("cursors");
    if !trust_asset(&cursors)?.is_dir() {
        return Err("cursor source missing".into());
    }
    private_dir(target)?;
    let dest = target.join(theme);
    private_dir(&dest)?;
    let out = dest.join("cursors");
    private_dir(&out)?;
    let mut pointer = false;
    for entry in fs::read_dir(&cursors).map_err(err)? {
        let p = entry.map_err(err)?.path();
        let st = trust_asset(&p)?;
        let name = p.file_name().ok_or("invalid cursor file")?;
        let target = out.join(name);
        if st.file_type().is_symlink() {
            let link = fs::read_link(&p).map_err(err)?;
            if link.is_absolute() || !p.canonicalize().map_err(err)?.starts_with(&cursors) {
                return Err("escaping cursor alias".into());
            }
            symlink(&link, &target).map_err(err)?;
        } else if st.is_file() && st.len() <= 32 * 1024 * 1024 {
            let raw = fs::read(&p).map_err(err)?;
            if !raw.starts_with(b"Xcur") {
                return Err("invalid cursor asset".into());
            }
            fs::write(&target, &raw).map_err(err)?;
            if name == "left_ptr" {
                pointer = true;
            }
        } else {
            return Err("invalid cursor asset type/size".into());
        }
    }
    if !pointer {
        return Err("canonical cursor pointer missing".into());
    }
    for entry in fs::read_dir(&out).map_err(err)? {
        let p = entry.map_err(err)?.path();
        if fs::symlink_metadata(&p)
            .map_err(err)?
            .file_type()
            .is_symlink()
            && !p.canonicalize().map_err(err)?.starts_with(&out)
        {
            return Err("staged cursor alias escape".into());
        }
    }
    for name in ["index.theme", "cursor.theme"] {
        let p = source.join(name);
        if p.exists() {
            let st = trust_asset(&p)?;
            if !st.is_file() || st.len() > 65536 {
                return Err("invalid cursor metadata".into());
            }
            fs::copy(&p, dest.join(name)).map_err(err)?;
        }
    }
    Ok(())
}
fn safe_env(cmd: &mut Command, runtime: &Path) {
    cmd.env_clear()
        .env("PATH", "/usr/bin:/usr/sbin")
        .env("XDG_RUNTIME_DIR", runtime)
        .env("LANG", "C.UTF-8");
    for k in ["HOME", "USER", "LOGNAME"] {
        if let Some(v) = env::var_os(k) {
            cmd.env(k, v);
        }
    }
}
fn podman_private(runtime: &Path, storage: &Path) -> Command {
    let mut c = Command::new(PODMAN);
    safe_env(&mut c, runtime);
    c.env("CONTAINERS_STORAGE_CONF", storage)
        .arg("--remote=false");
    c
}

fn image_metadata(runtime: &Path, storage: &Path, image: &str) -> Result<Json, String> {
    let rootless = podman_private(runtime, storage)
        .args(["info", "--format", "{{.Host.Security.Rootless}}"])
        .output()
        .map_err(err)?;
    if !rootless.status.success() || String::from_utf8_lossy(&rootless.stdout).trim() != "true" {
        return Err("actual podman store is not rootless".into());
    }
    let inspection = podman_private(runtime, storage)
        .args(["image", "inspect", image])
        .output()
        .map_err(err)?;
    if !inspection.status.success() {
        return Err("private local image unavailable".into());
    }
    let v: Json = serde_json::from_slice(&inspection.stdout).map_err(err)?;
    let data = v
        .as_array()
        .and_then(|a| a.first())
        .ok_or("invalid image inspection")?;
    let id = data["Id"].as_str().ok_or("image ID missing")?;
    if id.strip_prefix("sha256:").unwrap_or(id)
        != image
            .strip_prefix("sha256:")
            .ok_or("image ID missing digest")?
    {
        return Err("private image identity mismatch".into());
    }
    if data["Labels"]["io.mios.agent-apps.distribution"] != "local-private-only"
        || !data["Labels"]["io.mios.agent-apps.recipe"]
            .as_str()
            .is_some_and(|s| super::lower_hex(s, 64))
    {
        return Err("image lacks exact private app membership and recipe labels".into());
    }
    Ok(data.clone())
}

fn verify_image(runtime: &Path, storage: &Path, image: &str, app: &str) -> Result<(), String> {
    let data = image_metadata(runtime, storage, image)?;
    if !data["Labels"]["io.mios.agent-apps.members"]
        .as_str()
        .is_some_and(|s| s.split(',').any(|x| x == app))
    {
        return Err("private image lacks exact app membership".into());
    }
    Ok(())
}

pub(super) fn dock_metadata(storage: &Path, image: &str) -> Result<Json, String> {
    if !image
        .strip_prefix("sha256:")
        .is_some_and(|x| super::lower_hex(x, 64))
    {
        return Err("immutable private image ID required".into());
    }
    if owner() != OWNER {
        return Err("dock catalog requires operator UID1000".into());
    }
    let runtime = PathBuf::from(env::var("XDG_RUNTIME_DIR").map_err(err)?);
    if runtime != Path::new("/run/user/1000") || private_directory(&runtime)? != runtime {
        return Err("invalid operator runtime".into());
    }
    let storage = storage_path(storage, false)?;
    image_metadata(&runtime, &storage, image)
}

// The normal launcher remains blocked.  Preserve a previously generated
// local icon receipt only after bounded structural and content verification.
fn private_read(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(err)?;
    let st = file.metadata().map_err(err)?;
    if !st.is_file() || st.uid() != OWNER || st.mode() & 0o077 != 0 || st.len() > max as u64 {
        return Err("invalid private icon receipt file".into());
    }
    let mut raw = Vec::new();
    file.take((max + 1) as u64)
        .read_to_end(&mut raw)
        .map_err(err)?;
    if raw.len() > max {
        return Err("oversized icon receipt".into());
    }
    Ok(raw)
}
fn png_crc(raw: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in raw {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb88320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
fn png_dimensions(raw: &[u8]) -> Option<(u32, u32)> {
    if raw.len() < 45 || raw.len() > 256 * 1024 || &raw[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut offset = 8usize;
    let mut dim = None;
    let mut image_data = false;
    while offset.checked_add(12)? <= raw.len() {
        let n = u32::from_be_bytes(raw.get(offset..offset + 4)?.try_into().ok()?) as usize;
        let end = offset.checked_add(12)?.checked_add(n)?;
        if end > raw.len() {
            return None;
        }
        let expected_crc = u32::from_be_bytes(raw.get(end - 4..end)?.try_into().ok()?);
        if png_crc(raw.get(offset + 4..end - 4)?) != expected_crc {
            return None;
        }
        let kind = raw.get(offset + 4..offset + 8)?;
        let bytes = raw.get(offset + 8..offset + 8 + n)?;
        match kind {
            b"IHDR" if offset == 8 && n == 13 => {
                let w = u32::from_be_bytes(bytes[..4].try_into().ok()?);
                let h = u32::from_be_bytes(bytes[4..8].try_into().ok()?);
                if !(1..=256).contains(&w)
                    || !(1..=256).contains(&h)
                    || bytes[8..] != [8, 6, 0, 0, 0]
                {
                    return None;
                }
                dim = Some((w, h));
            }
            b"IDAT" if dim.is_some() && n > 0 => image_data = true,
            b"IEND" if image_data && n == 0 && end == raw.len() => return dim,
            _ => return None,
        }
        offset = end;
    }
    None
}
pub(super) fn preserve_verified_icons(catalog: &mut Json) {
    // Missing or stale receipts never prevent the ordinary generic fallback.
    let runtime = Path::new("/run/user/1000");
    if owner() != OWNER || private_directory(runtime).ok().as_deref() != Some(runtime) {
        return;
    }
    let icons = runtime.join("mios-agent-apps-icons");
    if private_directory(&icons).ok().as_deref() != Some(icons.as_path()) {
        return;
    }
    let Ok(raw) = private_read(&runtime.join("mios-agent-apps-catalog.json"), 128 * 1024) else {
        return;
    };
    let Ok(old) = serde_json::from_slice::<Json>(&raw) else {
        return;
    };
    if old["schema_version"] != 1
        || old["image_id"] != catalog["image_id"]
        || old["image_digest"] != catalog["image_digest"]
    {
        return;
    }
    let Some(rows) = old["apps"].as_array() else {
        return;
    };
    let Some(new) = catalog["apps"].as_array_mut() else {
        return;
    };
    for row in new {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let mut matches = rows
            .iter()
            .filter(|a| a["id"] == id && a["desktop_id"] == row["desktop_id"]);
        let Some(previous) = matches.next() else {
            continue;
        };
        if matches.next().is_some() {
            continue;
        }
        let asset = &previous["icon_asset"];
        let Some(sha) = asset["sha256"].as_str().filter(|x| super::lower_hex(x, 64)) else {
            continue;
        };
        let name = format!("{id}-{sha}.png");
        if asset["file"].as_str() != Some(name.as_str()) {
            continue;
        }
        let Ok(payload) = private_read(&icons.join(&name), 256 * 1024) else {
            continue;
        };
        if format!("{:x}", Sha256::digest(&payload)) != sha {
            continue;
        }
        let Some((w, h)) = png_dimensions(&payload) else {
            continue;
        };
        if asset["width"].as_u64() != Some(w as u64) || asset["height"].as_u64() != Some(h as u64) {
            continue;
        }
        row["icon_asset"] = serde_json::json!({"file":name,"sha256":sha,"width":w,"height":h});
    }
}

pub(super) fn canary(
    cfg: &Value,
    root: &str,
    app: &str,
    image: &str,
    storage: &Path,
    profile: Option<&Path>,
    nested: Option<&str>,
) -> Result<(), String> {
    if owner() != OWNER {
        return Err("canary requires MiOS operator UID1000".into());
    }
    let plan = broker_plan(cfg, app, image, env::consts::ARCH)?;
    let id = plan["app"].as_str().ok_or("app ID missing")?;
    let runtime = PathBuf::from(env::var("XDG_RUNTIME_DIR").map_err(err)?);
    if runtime != Path::new("/run/user/1000") || private_directory(&runtime)? != runtime {
        return Err("invalid user runtime".into());
    }
    let display = env::var("WAYLAND_DISPLAY").map_err(err)?;
    let (socket, identity) = actual_socket(&runtime, &display)?;
    // The user-requested outer canary may initialize the session child. A
    // nested child must only read the directory initialized by its real parent.
    let storage = storage_path(storage, nested.is_none())?;
    let (theme, size, theme_source) = cursor_theme(cfg)?;
    let profile = profile.map(seccomp_file).transpose()?;
    if nested.is_none() {
        let mut c = Command::new(CAGE);
        safe_env(&mut c, &runtime);
        c.env("WAYLAND_DISPLAY", display)
            .env("WLR_BACKENDS", "wayland")
            .env("XCURSOR_THEME", &theme)
            .env("XCURSOR_SIZE", &size)
            .env(
                "XCURSOR_PATH",
                theme_source.parent().ok_or("invalid theme root")?,
            )
            .arg("--")
            .arg(env::current_exe().map_err(err)?)
            .args([
                "agent-apps",
                "canary",
                "--root",
                root,
                "--app",
                id,
                "--image-id",
                image,
                "--nested-parent",
                &identity,
            ])
            .arg("--storage-config")
            .arg(&storage);
        if let Some(p) = profile.as_ref() {
            c.arg("--seccomp-profile").arg(p);
        }
        if !c.status().map_err(err)?.success() {
            return Err("nested compositor canary failed".into());
        }
        return Ok(());
    }
    verify_image(&runtime, &storage, image, id)?;
    let parent = PathBuf::from(format!("/proc/{}", unsafe { libc::getppid() }));
    if fs::read_link(parent.join("exe"))
        .map_err(err)?
        .canonicalize()
        .map_err(err)?
        != Path::new(CAGE).canonicalize().map_err(err)?
    {
        return Err("native canary must be direct child of Cage".into());
    }
    let original = fs::read(parent.join("environ")).map_err(err)?;
    let parent_display = original
        .split(|b| *b == 0)
        .find_map(|x| x.strip_prefix(b"WAYLAND_DISPLAY="))
        .ok_or("parent display missing")?;
    let (_, parent_identity) =
        actual_socket(&runtime, std::str::from_utf8(parent_display).map_err(err)?)?;
    if nested != Some(parent_identity.as_str()) || identity == parent_identity {
        return Err("refusing raw host display".into());
    }
    let temp = Temp::new(&runtime)?;
    let icons = temp.0.join("icons");
    stage_theme(&theme_source, &icons, &theme)?;
    // The outer temporary directory remains owner-private.  Only the
    // nonsecret, read-only cursor projection needs subordinate-UID access.
    for dir in [
        &icons,
        &icons.join(&theme),
        &icons.join(&theme).join("cursors"),
    ] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).map_err(err)?;
        for entry in fs::read_dir(dir).map_err(err)? {
            let asset = entry.map_err(err)?.path();
            if fs::symlink_metadata(&asset).map_err(err)?.is_file() {
                fs::set_permissions(&asset, fs::Permissions::from_mode(0o644)).map_err(err)?;
            }
        }
    }
    let name = format!("mios-agent-apps-native-canary-{id}-{}", std::process::id());
    let exists = podman_private(&runtime, &storage)
        .args(["container", "exists", &name])
        .status()
        .map_err(err)?;
    if exists.code() != Some(1) {
        return Err("exact disposable canary name is not free".into());
    }
    // No bind of either compositor socket. Connected FD to dedicated Cage only.
    let fd = UnixStream::connect(&socket).map_err(err)?;
    if fd.as_raw_fd() != 3 {
        return Err("unexpected broker FD; refusing overwrite".into());
    }
    let mut command = Command::new("/usr/bin/timeout");
    safe_env(&mut command, &runtime);
    command.env("CONTAINERS_STORAGE_CONF", &storage);
    command.args(["-k", "3s", "45s", PODMAN]);
    command
        .args([
            "--remote=false",
            "run",
            "--rm",
            "--pull=never",
            "--init",
            // Rootless mode was verified before launch.  The default Podman
            // namespace shares its existing image mapping, not host root.
            "--userns=host",
            "--user=1000:1000",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--network=none",
            "--read-only",
            "--memory=1g",
            "--cpus=1",
            "--preserve-fds=1",
        ])
        .args(["--name", &name])
        .args([
            "--mount",
            "type=tmpfs,destination=/home/app,tmpfs-mode=0700,tmpfs-size=128M,U=true,notmpcopyup",
            "--mount",
            "type=tmpfs,destination=/run/user/1000,tmpfs-mode=0700,tmpfs-size=128M,U=true,notmpcopyup",
        ])
        .arg("--volume")
        .arg(format!("{}:/run/mios-cursors:ro,Z", icons.display()))
        .args([
            "--env",
            "HOME=/home/app",
            "--env",
            "XDG_RUNTIME_DIR=/run/user/1000",
            "--env",
            "WAYLAND_SOCKET=3",
            "--env",
            "GDK_BACKEND=wayland",
            "--env",
            "XDG_SESSION_TYPE=wayland",
            "--env",
            "XCURSOR_PATH=/run/mios-cursors",
            "--env",
            "WAYLAND_DEBUG=1",
            "--env",
            "ELECTRON_ENABLE_LOGGING=1",
        ])
        .arg("--env")
        .arg(format!("XCURSOR_THEME={theme}"))
        .arg("--env")
        .arg(format!("XCURSOR_SIZE={size}"));
    if let Some(p) = profile.as_ref() {
        command
            .arg("--security-opt")
            .arg(format!("seccomp={}", p.display()));
    }
    let entry = plan["entrypoint"].as_str().ok_or("entrypoint absent")?;
    let flags = plan["launch_flags"].as_array().ok_or("invalid app flags")?;
    if flags
        .iter()
        .any(|v| v.as_str() != Some("--ozone-platform=wayland"))
    {
        return Err("unreviewed launch flag".into());
    }
    command.arg(image).arg(entry);
    for f in flags {
        command.arg(f.as_str().ok_or("invalid flag")?);
    }
    if !flags.is_empty() {
        // Only reviewed Chromium entrypoints use Electron-specific flags.
        command.args([
            "--disable-gpu",
            "--ui-toolkit=gtk",
            "--gtk-version=3",
            "--enable-logging=stderr",
            "--v=1",
        ]);
    }
    command.stdin(Stdio::null());
    // Clear close-on-exec only in the child, and only this connected FD.
    unsafe {
        command.pre_exec(|| {
            if libc::fcntl(3, libc::F_SETFD, 0) == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let status = command.status().map_err(err)?;
    // Remove only the unique disposable container we started. No app or
    // image elsewhere is touched, even if the child timed out.
    let exists = podman_private(&runtime, &storage)
        .args(["container", "exists", &name])
        .status()
        .map_err(err)?;
    if exists.success() {
        let inspection = podman_private(&runtime, &storage)
            .args(["inspect", &name, "--format", "{{.Image}}"])
            .output()
            .map_err(err)?;
        let found = String::from_utf8_lossy(&inspection.stdout);
        if !inspection.status.success()
            || found.trim().strip_prefix("sha256:").unwrap_or(found.trim())
                != image.strip_prefix("sha256:").unwrap_or("")
        {
            return Err("canary identity changed; refusing cleanup".into());
        }
        if !podman_private(&runtime, &storage)
            .args(["rm", "-f", &name])
            .status()
            .map_err(err)?
            .success()
        {
            return Err("disposable canary cleanup failed".into());
        }
    } else if exists.code() != Some(1) {
        return Err("unable to verify disposable canary cleanup".into());
    }
    if !status.success() {
        return Err(
            "native confined GUI proof ended or failed; inspect actual renderer/frame evidence"
                .into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_storage_is_exact_local_xfs_and_tmpfs() {
        let parent = Path::new("/srv/VAULT-0/.mios-agent-apps-store-1000");
        let graph = parent.join("graph");
        let digest = format!("{:x}", Sha256::digest(parent.to_str().unwrap().as_bytes()));
        let run = Path::new("/run/user/1000")
            .join(format!("mios-agent-apps-store-1000-{}", &digest[..16]));
        let mount = serde_json::json!({"source":"/dev/md127","target":"/srv/VAULT-0","fstype":"xfs","options":"rw,nosuid,nodev"});
        let runtime = serde_json::json!({"target":"/run/user/1000","fstype":"tmpfs","options":"rw,nosuid,nodev"});
        assert!(split_layout(parent, &graph, &run, &mount, &runtime, "ftype=1").is_ok());
        assert!(split_layout(
            parent,
            &graph,
            Path::new("/run/user/1000/other"),
            &mount,
            &runtime,
            "ftype=1"
        )
        .is_err());
        assert!(split_layout(parent, &graph, &run, &mount, &runtime, "ftype=0").is_err());
        let mut wrong = mount.clone();
        wrong["fstype"] = serde_json::json!("cifs");
        assert!(split_layout(parent, &graph, &run, &wrong, &runtime, "ftype=1").is_err());
        let mut wrong_runtime = runtime.clone();
        wrong_runtime["target"] = serde_json::json!("/run");
        assert!(split_layout(parent, &graph, &run, &mount, &wrong_runtime, "ftype=1").is_err());
        wrong_runtime = runtime.clone();
        wrong_runtime["options"] = serde_json::json!("ro");
        assert!(split_layout(parent, &graph, &run, &mount, &wrong_runtime, "ftype=1").is_err());
    }

    #[test]
    fn projected_png_requires_bounds_crc_and_only_raster_chunks() {
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            let crc = png_crc(&out[start..]);
            out.extend_from_slice(&crc.to_be_bytes());
        }
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut png, b"IHDR", &[0, 0, 1, 0, 0, 0, 1, 0, 8, 6, 0, 0, 0]);
        chunk(&mut png, b"IDAT", &[1, 2, 3]);
        chunk(&mut png, b"IEND", &[]);
        assert_eq!(png_dimensions(&png), Some((256, 256)));
        let mut broken = png.clone();
        broken[16] = 255;
        assert!(png_dimensions(&broken).is_none());
        png.push(0);
        assert!(png_dimensions(&png).is_none());
    }

    #[test]
    fn one_syscall_only() {
        let base = serde_json::json!({"defaultAction":"SCMP_ACT_ERRNO","syscalls":[
            {"names":["read"],"action":"SCMP_ACT_ALLOW"},
            {"names":["chroot"],"action":"SCMP_ACT_ALLOW","includes":{"caps":["CAP_SYS_CHROOT"]}},
            {"names":["chroot"],"action":"SCMP_ACT_ERRNO","excludes":{"caps":["CAP_SYS_CHROOT"]}}
        ]});
        let mut changed = serde_json::json!({"defaultAction":"SCMP_ACT_ERRNO","syscalls":[
            {"names":["read"],"action":"SCMP_ACT_ALLOW"},
            {"names":["chroot"],"action":"SCMP_ACT_ALLOW"}
        ]});
        assert!(scoped_profile(&base, &changed).is_ok());
        changed["syscalls"][0]["names"] = serde_json::json!(["read", "mount"]);
        assert!(scoped_profile(&base, &changed).is_err());
    }
}
