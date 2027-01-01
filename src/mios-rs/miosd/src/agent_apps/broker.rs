// AI-hint: Starts one agent app through a dedicated Cage and one connected descriptor; only the disposable canary is admitted yet.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
use super::{broker_plan, err, field, image_ok, lower_hex, storage, string, uid, Temp, OWNER};
use serde_json::Value as Json;
use std::{
    env,
    fs::{self, DirBuilder},
    os::{
        fd::{AsRawFd, RawFd},
        unix::{
            fs::{symlink, DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
            net::UnixStream,
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use toml::Value;

const CAGE: &str = "/usr/bin/cage";
const PODMAN: &str = "/usr/bin/podman";
/// Apps whose graphical canary was reviewed. Without that an app has no normal launch.
const GUI_VERIFIED: &[&str] = &[];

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
    // The image's own theme first; mios-cursor-ensure seeds the operator's directory.
    let own = env::var_os("HOME").map(|home| Path::new(&home).join(".local/share/icons"));
    let roots = [Some("/usr/share/icons".into()), own];
    let mut found = roots.into_iter().flatten().map(|root| root.join(theme));
    let source = found
        .find(|p| fs::symlink_metadata(p).is_ok_and(|st| st.is_dir()))
        .ok_or("MiOS canonical cursor theme not installed; no Debian default fallback")?;
    Ok((theme.into(), size.to_string(), source))
}
fn trust_asset(p: &Path) -> Result<fs::Metadata, String> {
    let s = fs::symlink_metadata(p).map_err(err)?;
    if ![0, uid()].contains(&s.uid()) || (!s.file_type().is_symlink() && s.mode() & 0o022 != 0) {
        return Err("untrusted canonical cursor asset".into());
    }
    Ok(s)
}
fn private_dir(p: &Path) -> Result<(), String> {
    DirBuilder::new().mode(0o700).create(p).map_err(err)
}
/// Copies the cursors of `source` below `target`, aliases included, and returns the hash of the pointer.
fn stage_theme(source: &Path, target: &Path, theme: &str) -> Result<String, String> {
    let source = &source.canonicalize().map_err(err)?;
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
    let mut pointer = None;
    for entry in fs::read_dir(&cursors).map_err(err)? {
        let p = entry.map_err(err)?.path();
        let st = trust_asset(&p)?;
        let name = p.file_name().ok_or("invalid cursor file")?;
        let target = out.join(name);
        if st.file_type().is_symlink() {
            let link = fs::read_link(&p).map_err(err)?;
            let real = p.canonicalize().map_err(err)?;
            if link.is_absolute() || !real.starts_with(&cursors) || !real.is_file() {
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
                pointer = Some(super::sha256(&raw));
            }
        } else {
            return Err("invalid cursor asset type/size".into());
        }
    }
    let pointer = pointer.ok_or("canonical cursor pointer missing")?;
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
    Ok(pointer)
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
pub(super) fn podman_private(runtime: &Path, storage: &Path) -> Command {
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
            .is_some_and(|s| lower_hex(s, 64))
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

/// The operator's session runtime directory.
pub(super) fn session() -> Result<PathBuf, String> {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?);
    if runtime != Path::new("/run/user/1000") {
        return Err("invalid operator runtime".into());
    }
    storage::private_dir(&runtime, OWNER, 0o077)?;
    Ok(runtime)
}

pub(super) fn dock_metadata(store: &Path, image: &str) -> Result<Json, String> {
    if !image_ok(image) {
        return Err("immutable private image ID required".into());
    }
    if uid() != OWNER {
        return Err("dock catalog requires operator UID1000".into());
    }
    let runtime = session()?;
    let store = storage::admit(store, false, &storage::Host::real())?.path;
    image_metadata(&runtime, &store, image)
}

/// Gives `fd` to the program as its descriptor 3. miosd's own runtime may hold that number here, so only the child moves it.
pub(super) fn pass_as_three(command: &mut Command, fd: RawFd) {
    // SAFETY: dup2 and fcntl are async-signal-safe, and the caller keeps `fd` open until the program has started.
    unsafe {
        command.pre_exec(move || {
            let rc = match fd {
                3 => libc::fcntl(3, libc::F_SETFD, 0),
                _ => libc::dup2(fd, 3),
            };
            match rc {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            }
        });
    }
}

#[derive(clap::Args, Debug)]
pub struct LaunchArgs {
    #[arg(long, default_value = "/")]
    root: String,
    #[arg(long)]
    app: String,
    #[arg(long)]
    image_id: String,
    #[arg(long)]
    storage_config: PathBuf,
    /// The installed seccomp filter with only its chroot rule opened; for the canary alone.
    #[arg(long)]
    seccomp_profile: Option<PathBuf>,
    #[arg(long, hide = true)]
    nested_parent: Option<String>,
}

impl LaunchArgs {
    pub(super) fn root(&self) -> &str {
        &self.root
    }
}

/// What the container of one app gets from the host.
struct Mounts<'a> {
    name: &'a str,
    icons: &'a Path,
    theme: &'a str,
    size: &'a str,
    seccomp: Option<&'a Path>,
    /// Home and runtime directories of a normal launch. The canary has none: it gets empty tmpfs ones and no network.
    kept: Option<[&'a Path; 2]>,
}

/// The podman arguments. No display socket is mounted: the app gets a connected descriptor to its own Cage.
fn container(image: &str, plan: &Json, mounts: &Mounts) -> Result<Vec<String>, String> {
    let bind = |path: &Path, to: &str| {
        let path = path.to_str().filter(|p| !p.contains([',', ':']));
        path.map(|p| format!("{p}:{to}"))
            .ok_or("invalid bind path".to_string())
    };
    let mut argv: Vec<String> = ["--remote=false", "run", "--rm", "--pull=never", "--init"]
        .map(String::from)
        .into();
    let mut add = |parts: &[&str]| argv.extend(parts.iter().map(|x| x.to_string()));
    add(&[
        "--user=1000:1000",
        "--cap-drop=all",
        "--memory=1g",
        "--cpus=1",
    ]);
    add(&["--security-opt=no-new-privileges", "--preserve-fds=1"]);
    match mounts.kept {
        Some([home, runtime]) => {
            add(&[
                "--userns=keep-id",
                "--network=slirp4netns:allow_host_loopback=false",
            ]);
            add(&["--volume", &bind(runtime, "/run/user/1000:rw,Z")?]);
            add(&["--volume", &bind(home, "/home/app:rw,Z")?]);
        }
        None => {
            // Rootless mode was verified before launch. The default Podman
            // namespace shares its existing image mapping, not host root.
            add(&[
                "--userns=host",
                "--network=none",
                "--read-only",
                "--name",
                mounts.name,
            ]);
            for to in ["/home/app", "/run/user/1000"] {
                add(&["--mount", &format!("type=tmpfs,destination={to},tmpfs-mode=0700,tmpfs-size=128M,U=true,notmpcopyup")]);
            }
            add(&[
                "--env",
                "WAYLAND_DEBUG=1",
                "--env",
                "ELECTRON_ENABLE_LOGGING=1",
            ]);
        }
    }
    if let Some(profile) = mounts.seccomp {
        if mounts.kept.is_some() {
            return Err("seccomp derivative is for disposable canary only".into());
        }
        add(&["--security-opt", &format!("seccomp={}", profile.display())]);
    }
    add(&["--volume", &bind(mounts.icons, "/run/mios-cursors:ro,Z")?]);
    for value in [
        "HOME=/home/app",
        "XDG_RUNTIME_DIR=/run/user/1000",
        "WAYLAND_SOCKET=3",
        "GDK_BACKEND=wayland",
        "XDG_SESSION_TYPE=wayland",
        "XCURSOR_PATH=/run/mios-cursors",
        &format!("XCURSOR_THEME={}", mounts.theme),
        &format!("XCURSOR_SIZE={}", mounts.size),
    ] {
        add(&["--env", value]);
    }
    add(&[
        image,
        plan["entrypoint"].as_str().ok_or("entrypoint absent")?,
    ]);
    let flags = plan["launch_flags"].as_array().ok_or("invalid app flags")?;
    for flag in flags {
        add(&[flag.as_str().ok_or("invalid flag")?]);
    }
    if !flags.is_empty() {
        // Only reviewed Chromium entrypoints use Electron-specific flags.
        add(&["--disable-gpu", "--ui-toolkit=gtk", "--gtk-version=3"]);
        if mounts.kept.is_none() {
            add(&["--enable-logging=stderr", "--v=1"]);
        }
    }
    Ok(argv)
}

/// Refuses all but a reviewed app, or the canary, before it looks at the session or the store.
fn admitted(cfg: &Value, args: &LaunchArgs, canary: bool, uid: u32) -> Result<Json, String> {
    if uid != OWNER {
        return Err("launch as graphical MiOS operator UID 1000".into());
    }
    let plan = broker_plan(cfg, &args.app, &args.image_id, env::consts::ARCH)?;
    if !canary && !GUI_VERIFIED.iter().any(|id| plan["app"] == *id) {
        return Err("graphical runtime canary not verified; normal launch not admitted".into());
    }
    Ok(plan)
}

pub(super) fn launch(cfg: &Value, args: &LaunchArgs, canary: bool) -> Result<(), String> {
    let plan = admitted(cfg, args, canary, uid())?;
    let id = plan["app"].as_str().ok_or("app ID missing")?;
    let (image, nested) = (args.image_id.as_str(), args.nested_parent.as_deref());
    let runtime = session()?;
    let display = env::var("WAYLAND_DISPLAY").map_err(err)?;
    let (socket, identity) = actual_socket(&runtime, &display)?;
    // The user-requested outer launcher may initialize the session child. A
    // nested child must only read the directory initialized by its real parent.
    let host = storage::Host::real();
    let store = storage::admit(&args.storage_config, nested.is_none(), &host)?.path;
    let (theme, size, theme_source) = cursor_theme(cfg)?;
    let profile = args.seccomp_profile.as_deref();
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
            .args(["agent-apps", if canary { "canary" } else { "launch" }])
            .args(["--root", &args.root, "--app", id, "--image-id", image])
            .args(["--nested-parent", &identity])
            .arg("--storage-config")
            .arg(&store);
        if let Some(p) = profile.as_ref() {
            c.arg("--seccomp-profile").arg(p);
        }
        if !c.status().map_err(err)?.success() {
            return Err("nested compositor launch failed".into());
        }
        return Ok(());
    }
    verify_image(&runtime, &store, image, id)?;
    let parent = PathBuf::from(format!("/proc/{}", std::os::unix::process::parent_id()));
    if fs::read_link(parent.join("exe"))
        .map_err(err)?
        .canonicalize()
        .map_err(err)?
        != Path::new(CAGE).canonicalize().map_err(err)?
    {
        return Err("nested launcher must be spawned directly by Cage".into());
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
    let temp = Temp::new(&runtime, "mios-agent-apps-")?;
    let icons = temp.0.join("icons");
    let pointer = stage_theme(&theme_source, &icons, &theme)?;
    // The outer temporary directory remains owner-private.  Only the
    // nonsecret, read-only cursor projection needs subordinate-UID access.
    let cursors = icons.join(&theme).join("cursors");
    for dir in [&icons, &icons.join(&theme), &cursors] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).map_err(err)?;
        for entry in fs::read_dir(dir).map_err(err)? {
            let asset = entry.map_err(err)?.path();
            if fs::symlink_metadata(&asset).map_err(err)?.is_file() {
                fs::set_permissions(&asset, fs::Permissions::from_mode(0o644)).map_err(err)?;
            }
        }
    }
    println!("MiOS cursor projection {theme} logical-size={size} left_ptr_sha256={pointer}");
    let name = format!("mios-agent-apps-native-canary-{id}-{}", std::process::id());
    let mut kept = None;
    if !canary {
        let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is unset")?);
        let state = home.join(".local/share/mios/agent-apps").join(id);
        let own = temp.0.join("runtime");
        for dir in [&state, &own] {
            let mut builder = DirBuilder::new();
            builder
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(err)?;
            storage::private_dir(dir, OWNER, 0o077)?;
        }
        kept = Some([state, own]);
    }
    let argv = container(
        image,
        &plan,
        &Mounts {
            name: &name,
            icons: &icons,
            theme: &theme,
            size: &size,
            seccomp: profile.as_deref(),
            kept: kept.as_ref().map(|[home, own]| [home.as_path(), own]),
        },
    )?;
    // No bind of either compositor socket. Connected FD to dedicated Cage only.
    let fd = UnixStream::connect(&socket).map_err(err)?;
    let mut command = podman_private(&runtime, &store);
    if canary {
        if container_exists(&runtime, &store, &name)? {
            return Err("exact disposable canary name is not free".into());
        }
        command = Command::new("/usr/bin/timeout");
        safe_env(&mut command, &runtime);
        command.env("CONTAINERS_STORAGE_CONF", &store);
        command.args(["-k", "3s", "45s", PODMAN]).args(&argv);
    } else {
        // podman_private already gave the first argument.
        command.args(&argv[1..]);
    }
    command.stdin(Stdio::null());
    pass_as_three(&mut command, fd.as_raw_fd());
    let status = command.status().map_err(err)?;
    // Remove only the unique disposable container we started. No app or
    // image elsewhere is touched, even if the child timed out.
    if canary && container_exists(&runtime, &store, &name)? {
        let inspection = podman_private(&runtime, &store)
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
        if !podman_private(&runtime, &store)
            .args(["rm", "-f", &name])
            .status()
            .map_err(err)?
            .success()
        {
            return Err("disposable canary cleanup failed".into());
        }
    }
    if !status.success() {
        return Err(
            "native confined GUI proof ended or failed; inspect actual renderer/frame evidence"
                .into(),
        );
    }
    Ok(())
}

fn container_exists(runtime: &Path, store: &Path, name: &str) -> Result<bool, String> {
    let status = podman_private(runtime, store)
        .args(["container", "exists", name])
        .status()
        .map_err(err)?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err("unable to look up the disposable canary".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{real, ADMITTED};
    use super::*;

    #[test]
    fn a_cursor_theme_is_copied_whole_and_never_from_outside_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let theme = root.join("Theme");
        let cursors = theme.join("cursors");
        fs::create_dir_all(&cursors).unwrap();
        let payload = b"Xcurcursor-canary";
        fs::write(cursors.join("left_ptr"), payload).unwrap();
        fs::write(theme.join("index.theme"), "[Icon Theme]").unwrap();
        symlink("left_ptr", cursors.join("arrow")).unwrap();
        let hash = stage_theme(&theme, &root.join("icons"), "Theme").unwrap();
        assert_eq!(hash, super::super::sha256(payload));
        let staged = root.join("icons/Theme");
        assert_eq!(fs::read(staged.join("cursors/arrow")).unwrap(), payload);
        assert!(staged.join("cursors/arrow").is_symlink());
        assert_eq!(
            fs::read(staged.join("index.theme")).unwrap(),
            b"[Icon Theme]"
        );

        let odd = cursors.join("odd");
        let refused = |to: &str, why: &str| {
            let got = stage_theme(&theme, &root.join(to), "Theme").unwrap_err();
            assert!(got.contains(why), "{why}: {got}");
            fs::remove_file(&odd).unwrap();
        };
        symlink("/etc/passwd", &odd).unwrap();
        refused("absolute", "escaping cursor alias");
        symlink("../index.theme", &odd).unwrap();
        refused("outside", "escaping cursor alias");
        fs::write(&odd, "GIF").unwrap();
        refused("format", "invalid cursor asset");
        fs::write(&odd, payload).unwrap();
        fs::set_permissions(&odd, fs::Permissions::from_mode(0o666)).unwrap();
        refused("writable", "untrusted canonical cursor asset");
        fs::remove_file(cursors.join("arrow")).unwrap();
        fs::rename(cursors.join("left_ptr"), &odd).unwrap();
        refused("pointer", "pointer missing");
    }

    #[test]
    fn an_app_gets_a_descriptor_and_no_part_of_the_host() {
        let (cfg, image) = (real(), format!("sha256:{}", "0".repeat(64)));
        let args = |app: &str| LaunchArgs {
            root: "/".into(),
            app: app.into(),
            image_id: image.clone(),
            storage_config: "/nonexistent".into(),
            seccomp_profile: None,
            nested_parent: None,
        };
        let canary = Mounts {
            name: "canary",
            icons: Path::new("/tmp/icons"),
            theme: "Bibata-Modern-Classic",
            size: "24",
            seccomp: Some(Path::new("/tmp/seccomp.json")),
            kept: None,
        };
        let homes = [Path::new("/tmp/app"), Path::new("/tmp/runtime")];
        for app in config_apps(&cfg) {
            let plan = admitted(&cfg, &args(&app), true, OWNER);
            assert_eq!(
                plan.is_ok(),
                ADMITTED.contains(&app.as_str()),
                "{app}: {plan:?}"
            );
            let Ok(plan) = plan else { continue };
            // No app has a reviewed canary, so nothing starts and the store is not even looked at.
            let why = launch_error(&cfg, &args(&app), false, OWNER);
            assert!(
                why.contains("graphical runtime canary not verified"),
                "{app}: {why}"
            );

            let argv = container(&image, &plan, &canary).unwrap();
            let has = |x: &str| argv.iter().any(|arg| arg == x);
            for want in [
                "--preserve-fds=1",
                "WAYLAND_SOCKET=3",
                "XCURSOR_THEME=Bibata-Modern-Classic",
                "XCURSOR_SIZE=24",
                "--network=none",
                "--read-only",
                "--userns=host",
                "--cap-drop=all",
                "--security-opt=no-new-privileges",
                "seccomp=/tmp/seccomp.json",
                "type=tmpfs,destination=/home/app,tmpfs-mode=0700,tmpfs-size=128M,U=true,notmpcopyup",
                "type=tmpfs,destination=/run/user/1000,tmpfs-mode=0700,tmpfs-size=128M,U=true,notmpcopyup",
            ] {
                assert!(has(want), "{app} lacks {want}");
            }
            assert!(!has("--no-sandbox"), "{app}");
            assert!(!argv.iter().any(|x| x.contains("wayland-")), "{app}");
            let volumes = argv.iter().filter(|x| *x == "--volume").count();
            assert_eq!(volumes, 1, "{app} mounts more than the cursors");
            // Only Chromium apps get its flags.
            let chromium = !["copilot", "opencode"].contains(&app.as_str());
            assert_eq!(has("--ozone-platform=wayland"), chromium, "{app}");
            assert_eq!(has("--disable-gpu"), chromium, "{app}");

            let kept = Mounts {
                seccomp: None,
                kept: Some(homes),
                ..canary
            };
            let argv = container(&image, &plan, &kept).unwrap();
            let has = |x: &str| argv.iter().any(|arg| arg == x);
            assert!(
                has("--userns=keep-id") && has("/tmp/app:/home/app:rw,Z"),
                "{app}"
            );
            assert!(
                has("--network=slirp4netns:allow_host_loopback=false"),
                "{app}"
            );
            assert!(!has("--network=none") && !has("--read-only"), "{app}");
            let loose = Mounts {
                seccomp: canary.seccomp,
                ..kept
            };
            assert!(container(&image, &plan, &loose).is_err());
            let split = Mounts {
                icons: Path::new("/tmp/a:b"),
                ..canary
            };
            assert!(container(&image, &plan, &split).is_err());
        }
        assert!(launch_error(&cfg, &args("chatgpt"), true, 0).contains("operator UID 1000"));
    }

    fn launch_error(cfg: &Value, args: &LaunchArgs, canary: bool, uid: u32) -> String {
        admitted(cfg, args, canary, uid).unwrap_err()
    }
    fn config_apps(cfg: &Value) -> Vec<String> {
        let apps = super::super::config(cfg).unwrap()["apps"]
            .as_table()
            .unwrap();
        assert_eq!(apps.len(), 11);
        apps.keys().cloned().collect()
    }

    #[test]
    fn a_program_gets_the_descriptor_as_its_third() {
        use std::io::{Read, Write};
        // Two of them, so that at least one is not number 3 already.
        for _ in 0..2 {
            let (mut ours, theirs) = UnixStream::pair().unwrap();
            let mut command = Command::new("sh");
            command.args(["-c", "read x <&3; echo $x$x >&3"]);
            pass_as_three(&mut command, theirs.as_raw_fd());
            let mut child = command.spawn().unwrap();
            drop(theirs);
            ours.write_all(b"hi\n").unwrap();
            let mut got = String::new();
            ours.read_to_string(&mut got).unwrap();
            assert_eq!(got, "hihi\n");
            assert!(child.wait().unwrap().success());
        }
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
