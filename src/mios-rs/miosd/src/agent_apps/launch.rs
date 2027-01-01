// AI-hint: Opens one app of the graphical agent container for the calling account: its own home, a security-context Wayland socket, a filtered session bus and a private network namespace.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
// AI-related: usr/share/mios/mios.toml [agent_cli.desktop_apps], usr/lib/systemd/system/mios-agent-apps.service
use super::{attach::Installed, config, field, string, workspace};
use std::ffi::CString;
use std::fs::{self, DirBuilder, File, Permissions};
use std::io::{Read, Write};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use toml::Value;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::wl_registry;
use wayland_client::{delegate_noop, Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::security_context::v1::client::{
    wp_security_context_manager_v1::WpSecurityContextManagerV1,
    wp_security_context_v1::WpSecurityContextV1,
};

/// The resolver address inside the app's network namespace; pasta forwards it to this machine's own resolver.
const DNS: &str = "169.254.1.1";
/// pasta's arguments. An app listens for its browser sign-in on its own 127.0.0.1, so the browser's answer has to arrive there.
const NETWORK: [&str; 18] = [
    "--config-net",
    "--quiet",
    "--no-map-gw",
    "--map-host-loopback",
    "none",
    "--map-guest-addr",
    "none",
    "--host-lo-to-ns-lo",
    "--dns-forward",
    DNS,
    "-t",
    "127.0.0.1/auto",
    "-u",
    "none",
    "-T",
    "none",
    "-U",
    "none",
];
/// What an app may ask the desktop portal for: open a link, pick a file, notify, read the colour scheme.
const PORTALS: [&str; 5] = [
    "OpenURI",
    "FileChooser",
    "Notification",
    "Settings",
    "Request",
];

pub(super) fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(super) struct Account {
    pub uid: u32,
    pub gid: u32,
    pub name: String,
    pub home: PathBuf,
}

fn account() -> Result<Account, String> {
    let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
    if uid == 0 {
        return Err("open the app from a person's own desktop, not as root".into());
    }
    let home = PathBuf::from(std::env::var_os("HOME").ok_or("HOME is not set")?)
        .canonicalize()
        .map_err(err)?;
    let name = ["USER", "LOGNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok())
        .filter(|n| name_ok(n))
        .ok_or("the account name is not set")?;
    if fs::metadata(&home).map_err(err)?.uid() != uid {
        return Err("the home folder belongs to another account".into());
    }
    Ok(Account {
        uid,
        gid,
        name,
        home,
    })
}

pub(super) fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '.'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// A folder only this account can open, created when missing.
pub(super) fn private_dir(path: &Path, uid: u32) -> Result<(), String> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = fs::symlink_metadata(path).map_err(err)?;
    if !meta.is_dir() || meta.uid() != uid {
        return Err(format!("{} is not this account's folder", path.display()));
    }
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(path, Permissions::from_mode(0o700)).map_err(err)?;
    }
    Ok(())
}

/// Removes the folder of one launch (sockets, passwd, resolv.conf) when the app ends.
struct RunDir(PathBuf);
/// Folders of launches that were killed before they could tidy up.
fn clear_ended(shared: &Path) {
    for entry in fs::read_dir(shared).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.parse::<u32>().is_ok() && !Path::new("/proc").join(&name).exists() {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
/// A child stopped with the launch, and the pipe that tells it the launch still runs.
struct Helper(Child, OwnedFd);
impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

struct Wl;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Wl {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Wl: WpSecurityContextManagerV1);
delegate_noop!(Wl: WpSecurityContextV1);

/// The display socket the app gets, and what keeps it open. The compositor knows every client of a security-context
/// socket as sandboxed and hides screen capture, input injection and the like from it; the socket closes with the pipe.
struct Display {
    socket: PathBuf,
    _alive: Option<OwnedFd>,
}

fn display(run: &Path, desktop_id: &str) -> Result<Display, String> {
    let connection = Connection::connect_to_env()
        .map_err(|e| format!("no Wayland desktop in this session: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Wl>(&connection).map_err(err)?;
    let handle = queue.handle();
    let Ok(manager) = globals.bind::<WpSecurityContextManagerV1, _, _>(&handle, 1..=1, ()) else {
        // Same answer as Flatpak on a desktop without the protocol: the session's own socket.
        eprintln!("[miosd] agent-apps: this desktop has no security-context protocol; using its own display socket");
        let name = PathBuf::from(std::env::var_os("WAYLAND_DISPLAY").ok_or("no WAYLAND_DISPLAY")?);
        let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default());
        return Ok(Display {
            socket: runtime.join(name).canonicalize().map_err(err)?,
            _alive: None,
        });
    };
    let socket = run.join("wayland");
    let listener = UnixListener::bind(&socket).map_err(err)?;
    let (closed, alive) = pipe()?;
    let context = manager.create_listener(listener.as_fd(), closed.as_fd(), &handle, ());
    context.set_sandbox_engine("io.mios.agent-apps".into());
    context.set_app_id(desktop_id.trim_end_matches(".desktop").into());
    context.set_instance_id(std::process::id().to_string());
    context.commit();
    context.destroy();
    queue.roundtrip(&mut Wl).map_err(err)?;
    Ok(Display {
        socket,
        _alive: Some(alive),
    })
}

/// A session bus that only carries the portal calls in [`PORTALS`], notifications and the tray.
fn bus(run: &Path) -> Result<Option<(Helper, PathBuf)>, String> {
    let Ok(address) = std::env::var("DBUS_SESSION_BUS_ADDRESS") else {
        return Ok(None);
    };
    let socket = run.join("bus");
    let (ready, child_end) = pipe()?;
    let raw = std::os::fd::AsRawFd::as_raw_fd(&child_end);
    let mut command = Command::new("xdg-dbus-proxy");
    command
        .arg(format!("--fd={raw}"))
        .arg(address)
        .arg(&socket)
        .arg("--filter");
    for portal in PORTALS {
        command.arg(format!(
            "--call=org.freedesktop.portal.Desktop=org.freedesktop.portal.{portal}.*@/org/freedesktop/portal/desktop/*"
        ));
    }
    command
        .arg("--call=org.freedesktop.portal.Desktop=org.freedesktop.DBus.Properties.*@/org/freedesktop/portal/desktop")
        // gdbus, which xdg-open runs, asks for the argument types first.
        .arg("--call=org.freedesktop.portal.Desktop=org.freedesktop.DBus.Introspectable.*@/org/freedesktop/portal/desktop")
        .arg("--broadcast=org.freedesktop.portal.Desktop=org.freedesktop.portal.*@/org/freedesktop/portal/desktop/*")
        .arg("--talk=org.freedesktop.Notifications")
        .arg("--talk=org.kde.StatusNotifierWatcher")
        .stdin(Stdio::null());
    unsafe {
        command.pre_exec(move || {
            libc::fcntl(raw, libc::F_SETFD, 0);
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let child = match command.spawn() {
        Ok(child) => Helper(child, ready),
        Err(e) => {
            eprintln!("[miosd] agent-apps: no session bus for the app, links will not open: {e}");
            return Ok(None);
        }
    };
    drop(child_end);
    let mut byte = [0; 1];
    let mut answer = File::from(child.1.try_clone().map_err(err)?);
    if answer.read(&mut byte).map_err(err)? != 1 {
        eprintln!("[miosd] agent-apps: the session bus filter did not start; links will not open");
        return Ok(None);
    }
    Ok(Some((child, socket)))
}

/// The host's cursor theme and size, from the same keys the Flatpak apps use.
fn cursor(cfg: &Value, home: &Path) -> Option<(String, i64, PathBuf)> {
    let look = cfg.get("appearance")?;
    let theme = look.get("cursor_theme")?.as_str().filter(|t| name_ok(t))?;
    let size = look
        .get("cursor_size")?
        .as_integer()
        .filter(|s| (8..=128).contains(s))?;
    [
        PathBuf::from("/usr/share/icons"),
        home.join(".local/share/icons"),
    ]
    .into_iter()
    .map(|dir| dir.join(theme))
    .find(|dir| dir.join("cursors").is_dir())
    .map(|dir| (theme.to_string(), size, dir))
}

/// Folders of the person's home that the apps may use as well, at the same path.
fn shared_dirs(cfg: &Value, home: &Path, uid: u32) -> Result<Vec<(String, PathBuf)>, String> {
    let mut out = Vec::new();
    for item in cfg
        .get("share_dirs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = item
            .as_str()
            .filter(|n| name_ok(n))
            .ok_or("share_dirs takes names of folders directly in the home")?;
        let host = home.join(name);
        if !host.exists() {
            fs::create_dir(&host).map_err(|e| format!("{}: {e}", host.display()))?;
        }
        let real = host.canonicalize().map_err(err)?;
        let meta = fs::metadata(&real).map_err(err)?;
        if !meta.is_dir() || meta.uid() != uid {
            return Err(format!("{} is not this account's folder", host.display()));
        }
        out.push((name.to_string(), real));
    }
    Ok(out)
}

/// Only links of the app's own schemes are handed on; a file outside the shared folders would not exist in there.
fn link_ok(link: &str, schemes: &[String]) -> bool {
    link.split_once(':')
        .is_some_and(|(scheme, _)| schemes.iter().any(|s| s == scheme))
        && !link.chars().any(char::is_control)
}

/// Only a local, account-owned endpoint in the private session directory, never TCP or a user-supplied server.
fn audio_endpoint(runtime: &Path, uid: u32) -> Option<(PathBuf, u64, u64)> {
    use std::os::unix::fs::FileTypeExt;
    if runtime != Path::new(&format!("/run/user/{uid}")) {
        return None;
    }
    let pulse = runtime.join("pulse");
    for dir in [runtime, pulse.as_path()] {
        let meta = fs::symlink_metadata(dir).ok()?;
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
            return None;
        }
    }
    let socket = pulse.join("native");
    let meta = fs::symlink_metadata(&socket).ok()?;
    (meta.file_type().is_socket() && meta.uid() == uid).then_some((socket, meta.dev(), meta.ino()))
}

/// Prompt on the host, not in the app. Browser redirects are handoffs, never new permission requests.
fn allow_audio(app: &str, links: &[String]) -> bool {
    if !links.is_empty() || !super::id_ok(app) || std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return false;
    }
    let text = format!(
        "Allow {app} to use your session audio until it exits?\n\n\
         This includes microphone recording, speaker playback, recording other apps' playback, \
         and control of the audio mixer. Deny opens the app without audio."
    );
    Command::new("/usr/bin/zenity")
        .env("GDK_BACKEND", "wayland")
        .args([
            "--question",
            "--no-markup",
            "--default-cancel",
            "--title=MiOS audio permission",
            "--timeout=60",
            "--ok-label=Allow once",
            "--cancel-label=Deny",
            "--text",
            &text,
        ])
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn timezone() -> Option<String> {
    let link = fs::read_link("/etc/localtime").ok()?;
    let text = link.to_str()?;
    text.split_once("zoneinfo/").map(|(_, zone)| zone.into())
}

pub(super) fn write(path: &Path, text: &str) -> Result<(), String> {
    let mut file = File::create(path).map_err(err)?;
    file.write_all(text.as_bytes()).map_err(err)
}

pub fn launch(root_cfg: &Value, app: &str, links: &[String]) -> Result<i32, String> {
    let cfg = config(root_cfg)?;
    let installed = Installed::read(cfg)?;
    let member = installed.app(app)?;
    let spec = field(field(cfg, "apps")?, &member.id)?;
    let who = account()?;
    if let Some(bad) = links.iter().find(|l| !link_ok(l, &member.schemes)) {
        return Err(format!("{} does not open {bad}", member.id));
    }

    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?);
    let shared = runtime.join("mios-agent-apps").join(&member.id);
    private_dir(&shared, who.uid)?;
    // Every start of one app shares /tmp: a second start finds the first one's socket there and hands its link over.
    let tmp = shared.join("tmp");
    private_dir(&tmp, who.uid)?;
    clear_ended(&shared);
    let run = RunDir(shared.join(std::process::id().to_string()));
    private_dir(&run.0, who.uid)?;
    let state = who
        .home
        .join(".local/share/mios/agent-apps")
        .join(&member.id);
    private_dir(&state, who.uid)?;

    let display = display(&run.0, &member.desktop_id)?;
    let bus = bus(&run.0)?;
    write(&run.0.join("resolv.conf"), &format!("nameserver {DNS}\n"))?;
    write(
        &run.0.join("passwd"),
        &format!(
            "root:x:0:0:root:/root:/usr/sbin/nologin\n{0}:x:{1}:{2}:{0}:/home/{0}:/bin/bash\nnobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin\n",
            who.name, who.uid, who.gid
        ),
    )?;
    write(
        &run.0.join("group"),
        &format!("root:x:0:\n{}:x:{}:\nnogroup:x:65534:\n", who.name, who.gid),
    )?;
    // xdg-open inside the container opens links through the desktop portal when it finds this file.
    write(&run.0.join("flatpak-info"), "[Application]\n")?;

    let home = format!("/home/{}", who.name);
    let inner_runtime = format!("/run/user/{}", who.uid);
    let rootfs = installed.rootfs.to_string_lossy().into_owned();
    let mut args: Vec<String> = Vec::new();
    let mut add = |parts: &[&str]| args.extend(parts.iter().map(|p| p.to_string()));
    add(&["--unshare-user", "--uid", &who.uid.to_string()]);
    add(&["--gid", &who.gid.to_string(), "--cap-drop", "ALL"]);
    add(&["--unshare-pid", "--unshare-ipc", "--unshare-cgroup-try"]);
    add(&["--new-session", "--die-with-parent", "--clearenv"]);
    add(&[
        "--ro-bind",
        &rootfs,
        "/",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
    ]);
    add(&["--tmpfs", "/run", "--tmpfs", "/var/tmp", "--tmpfs", "/home"]);
    add(&["--bind", &tmp.to_string_lossy(), "/tmp"]);
    add(&["--bind", &state.to_string_lossy(), &home]);
    add(&["--perms", "0700", "--dir", &inner_runtime]);
    let shares = shared_dirs(cfg, &who.home, who.uid)?;
    for (name, host) in &shares {
        add(&["--bind", &host.to_string_lossy(), &format!("{home}/{name}")]);
    }
    // The operator's apps work in the MiOS IDE's checkouts, at the IDE's own path, and reach its tools over ssh.
    let ide = workspace::prepare(root_cfg, cfg, &who, &installed.rootfs).unwrap_or_else(|e| {
        eprintln!("[miosd] agent-apps: not connected to the MiOS IDE: {e}");
        None
    });
    let mut path = String::from("/usr/local/bin:/usr/bin:/bin");
    let mut exact_ide_cwd = Vec::new();
    if let Some(ide) = &ide {
        let socket = run.0.join("ide");
        ide.listen(&socket)?;
        ide.ssh_settings(&state, &who)?;
        add(&["--bind", &ide.checkouts.to_string_lossy(), &ide.at]);
        if member.id == "chatgpt" {
            let legacy = workspace::legacy_chatgpt_paths(cfg, &who, &shares, &state)?;
            if let Some(alias) = &legacy.alias {
                add(&["--symlink", &home, alias]);
            }
            for root in legacy.roots {
                if let Some(alias) = &legacy.alias {
                    if let Some(suffix) = root.strip_prefix(&format!("{home}/")) {
                        exact_ide_cwd.push(format!("{alias}/{suffix}"));
                    }
                }
                exact_ide_cwd.push(root.clone());
                add(&["--tmpfs", &root]);
            }
            for (host, destination) in legacy.mounts {
                add(&["--bind", &host.to_string_lossy(), &destination]);
            }
        }
        // Root's files belong to nobody in here, and ssh refuses settings that are neither root's nor the person's.
        add(&["--tmpfs", "/etc/ssh"]);
        add(&["--ro-bind", &ide.client.to_string_lossy()]);
        add(&[workspace::CLIENT]);
        add(&["--ro-bind", &socket.to_string_lossy(), workspace::SOCKET]);
        path.push_str(&format!(":{}/bin", workspace::CLIENT));
    }
    for (file, inner) in [
        ("resolv.conf", "/etc/resolv.conf".to_string()),
        ("passwd", "/etc/passwd".to_string()),
        ("group", "/etc/group".to_string()),
        ("flatpak-info", format!("{inner_runtime}/flatpak-info")),
    ] {
        add(&["--ro-bind", &run.0.join(file).to_string_lossy(), &inner]);
    }
    add(&["--ro-bind", &display.socket.to_string_lossy()]);
    add(&[&format!("{inner_runtime}/wayland-0")]);
    add(&["--ro-bind-try", "/usr/share/fonts", "/usr/share/fonts"]);
    let mut env = vec![
        ("HOME", home.clone()),
        ("USER", who.name.clone()),
        ("LOGNAME", who.name.clone()),
        ("SHELL", "/bin/bash".into()),
        ("PATH", path),
        ("LANG", "C.UTF-8".into()),
        ("XDG_RUNTIME_DIR", inner_runtime.clone()),
        ("XDG_SESSION_TYPE", "wayland".into()),
        ("WAYLAND_DISPLAY", "wayland-0".into()),
        ("GDK_BACKEND", "wayland".into()),
        ("QT_QPA_PLATFORM", "wayland".into()),
        // No GPU device in here: WebKit apps draw in software instead of failing.
        ("WEBKIT_DISABLE_DMABUF_RENDERER", "1".into()),
        ("LIBGL_ALWAYS_SOFTWARE", "1".into()),
    ];
    if !exact_ide_cwd.is_empty() {
        env.push(("MIOS_IDE_EXACT_CWD_ROOTS", exact_ide_cwd.join(":")));
    }
    if let Some((_, socket)) = &bus {
        add(&["--ro-bind", &socket.to_string_lossy()]);
        add(&[&format!("{inner_runtime}/bus")]);
        env.push((
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={inner_runtime}/bus"),
        ));
    }
    if let Some((theme, size, dir)) = cursor(root_cfg, &who.home) {
        add(&["--ro-bind", &dir.to_string_lossy()]);
        add(&[&format!("/run/mios-cursors/{theme}")]);
        env.push(("XCURSOR_PATH", "/run/mios-cursors".into()));
        env.push(("XCURSOR_THEME", theme));
        env.push(("XCURSOR_SIZE", size.to_string()));
    }
    if let Some(endpoint) = audio_endpoint(&runtime, who.uid) {
        if allow_audio(&member.id, links)
            && audio_endpoint(&runtime, who.uid).as_ref() == Some(&endpoint)
        {
            let dest = format!("{inner_runtime}/pulse/native");
            add(&["--ro-bind", &endpoint.0.to_string_lossy(), &dest]);
            env.push(("PULSE_SERVER", format!("unix:{dest}")));
        }
    }
    if let Some(zone) = timezone() {
        env.push(("TZ", zone));
    }
    for (key, value) in &env {
        add(&["--setenv", key, value]);
    }
    add(&["--chdir", &home, "--", string(spec, "entrypoint")?]);
    let flags = |key: &str| -> Result<Vec<&str>, String> {
        spec.get(key)
            .map_or(Ok(Vec::new()), |_| super::array(spec, key))
    };
    let launch_flags = flags("launch_flags")?;
    add(&launch_flags);
    if launch_flags.contains(&"--ozone-platform=wayland") {
        // No GPU device and no keyring inside; the profile is in the account's own private folder.
        add(&["--disable-gpu", "--password-store=basic"]);
    }
    if !links.is_empty() {
        add(&flags("link_flags")?);
        add(&links.iter().map(String::as_str).collect::<Vec<_>>());
    }

    // The app's own network namespace: the internet works, this machine's loopback services (MiOS-MCP and friends) are
    // out of reach. A port the app opens for a browser sign-in is offered on this machine's loopback only.
    let mut command = Command::new("pasta");
    command
        .args(NETWORK)
        .args(["--", "bwrap"])
        .args(&args)
        .stdin(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let status = command
        .status()
        .map_err(|e| format!("pasta could not start: {e}"))?;
    drop((display, bus));
    Ok(status.code().unwrap_or(1))
}

/// Tells the person on their desktop: an app started from the Dock has no terminal to print to.
pub fn notify_failure(app: &str, reason: &str) {
    let _ = Command::new("notify-send")
        .args(["--app-name=MiOS", &format!("Could not open {app}"), reason])
        .stdin(Stdio::null())
        .status();
}

/// Read-only, nosuid, nodev bind of the mounted image at the path every account's launcher uses.
pub(super) fn bind_read_only(from: &Path, to: &Path) -> Result<(), String> {
    let path = |p: &Path| CString::new(p.as_os_str().as_encoded_bytes()).map_err(err);
    let (from, to) = (path(from)?, path(to)?);
    let locked =
        libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV;
    for flags in [libc::MS_BIND, locked] {
        let rc = unsafe {
            libc::mount(
                from.as_ptr(),
                to.as_ptr(),
                std::ptr::null(),
                flags,
                std::ptr::null(),
            )
        };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            unsafe { libc::umount2(to.as_ptr(), libc::MNT_DETACH) };
            return Err(format!("mounting the app image: {error}"));
        }
    }
    Ok(())
}

pub(super) fn unmount(at: &Path) {
    if let Ok(path) = CString::new(at.as_os_str().as_encoded_bytes()) {
        unsafe { libc::umount2(path.as_ptr(), libc::MNT_DETACH) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_browser_sign_in_reaches_the_app_and_the_app_reaches_no_host_service() {
        let value = |flag| {
            let at = NETWORK.iter().position(|a| *a == flag).expect(flag);
            NETWORK[at + 1]
        };
        assert!(NETWORK.contains(&"--host-lo-to-ns-lo"));
        assert_eq!(value("-t"), "127.0.0.1/auto");
        for closed in ["--map-host-loopback", "--map-guest-addr", "-u", "-T", "-U"] {
            assert_eq!(value(closed), "none", "{closed}");
        }
        assert!(NETWORK.contains(&"--no-map-gw"));
    }

    #[test]
    fn links_only_of_the_apps_own_schemes() {
        let schemes = vec!["claude".to_string()];
        assert!(!allow_audio("claude", &["claude://login".into()]));
        assert!(!allow_audio("bad\nname", &[]));
        assert!(audio_endpoint(Path::new("/tmp"), 1000).is_none());
        assert!(link_ok("claude://login/x?code=1", &schemes));
        for bad in [
            "https://example.com",
            "--no-sandbox",
            "/etc/passwd",
            "claude",
            "claude:\n",
        ] {
            assert!(!link_ok(bad, &schemes), "{bad}");
        }
    }
    #[test]
    fn shared_folders_stay_directly_in_the_home() {
        let home = tempfile::tempdir().expect("home");
        let uid = unsafe { libc::geteuid() };
        let cfg = |s: &str| toml::from_str::<Value>(s).expect("toml");
        let ok = shared_dirs(&cfg("share_dirs=['Projects']"), home.path(), uid).expect("shared");
        assert_eq!(ok[0].0, "Projects");
        assert!(home.path().join("Projects").is_dir());
        for bad in [
            "share_dirs=['../x']",
            "share_dirs=['.ssh']",
            "share_dirs=['a/b']",
            "share_dirs=['']",
        ] {
            assert!(shared_dirs(&cfg(bad), home.path(), uid).is_err(), "{bad}");
        }
        std::os::unix::fs::symlink("/etc", home.path().join("Out")).expect("symlink");
        if uid != 0 {
            assert!(shared_dirs(&cfg("share_dirs=['Out']"), home.path(), uid).is_err());
        }
    }
}
