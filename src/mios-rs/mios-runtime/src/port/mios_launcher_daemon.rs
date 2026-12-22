// AI-hint: Operator-side launcher broker: runs one shell line per Unix-socket connection in the operator's validated session environment.
// AI-related: usr/lib/systemd/user/mios-launcher.service, usr/libexec/mios/mios-launch, usr/libexec/mios/mios-as-operator, usr/lib/mios/agent-pipe/mios_dispatch.py
//! A request is one line. `CAPTURE_JSON: CMD` answers with a JSON record, `CAPTURE: CMD` with the raw output,
//! and any other line is started detached and answered `OK` at once. Socket permissions are the only
//! authentication: the operator and the agent group, nobody else.
use crate::support::{at, Finished, Json, Outcome};
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr, OsString},
    fs::{self, DirBuilder, File, Permissions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{chown, DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-launcher-daemon", main)];

const CLIENT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_REQUEST: usize = 65536;
const GUI_KEYS: [&str; 8] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "PULSE_SERVER",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "XDG_DATA_DIRS",
];

type Env = BTreeMap<OsString, OsString>;

fn note(text: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "[mios-launcher] {text}");
}

fn text(env: &Env, key: &str) -> String {
    env.get(OsStr::new(key))
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The one shell word on `line`, unquoted; None for several words or unbalanced quoting.
fn shell_word(line: &str) -> Option<String> {
    let (mut word, mut ended, mut quote) = (None::<String>, false, None);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if quote.is_none() && " \t\r\n".contains(c) {
            ended = word.is_some();
            continue;
        }
        if ended {
            return None;
        }
        let word = word.get_or_insert_with(String::new);
        match (quote, c) {
            (Some(open), c) if open == c => quote = None,
            (Some('"'), '\\') => {
                let next = chars.next()?;
                if !matches!(next, '"' | '\\') {
                    word.push('\\');
                }
                word.push(next);
            }
            (None, '\\') => word.push(chars.next()?),
            (None, '\'' | '"') => quote = Some(c),
            _ => word.push(c),
        }
    }
    word.filter(|_| quote.is_none())
}

/// A system call's result, or its errno.
fn checked(result: i64) -> io::Result<i32> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        value => Ok(value as i32),
    }
}

/// Connect without blocking: std's connect would hang on a compositor whose backlog is full.
fn probe_socket(path: &Path) -> io::Result<()> {
    let name = path.as_os_str().as_bytes();
    // SAFETY: an all-zero sockaddr_un is valid.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if name.len() >= address.sun_path.len() {
        return Err(io::Error::other("AF_UNIX path too long"));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as libc::c_char;
    }
    let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    // SAFETY: the new descriptor is owned here, and `address` outlives the call that reads it.
    unsafe {
        let socket = OwnedFd::from_raw_fd(checked(libc::socket(libc::AF_UNIX, kind, 0).into())?);
        let size = std::mem::size_of_val(&address) as libc::socklen_t;
        checked(libc::connect(socket.as_raw_fd(), (&raw const address).cast(), size).into())?;
    }
    Ok(())
}

/// Take only GUI values from the session manager; the broker's own stale ones never survive.
fn refresh_gui(base: &Env, manager: &str, runtime: &Path, uid: u32) -> Outcome<Env> {
    let mut env = base.clone();
    env.retain(|key, _| !GUI_KEYS.iter().any(|gui| key == gui));
    // Without a trailing slash, which would make the check below follow a symlink.
    let runtime = &runtime.components().collect::<PathBuf>();
    let folder = fs::symlink_metadata(runtime)?;
    if !folder.is_dir() || folder.uid() != uid || folder.mode() & 0o022 != 0 {
        return Err("Operator runtime directory is not private and owned".into());
    }
    for word in manager.lines().filter_map(shell_word) {
        if let Some((key, value)) = word.split_once('=') {
            if GUI_KEYS.contains(&key) && !value.chars().any(|c| c < ' ') {
                env.insert(key.into(), value.into());
            }
        }
    }
    let signature = text(&env, "HYPRLAND_INSTANCE_SIGNATURE");
    let desktop = text(&env, "XDG_CURRENT_DESKTOP").to_lowercase();
    if signature.is_empty() && !desktop.contains("hyprland") {
        return Ok(env);
    }
    let named = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if matches!(signature.as_str(), "" | "." | "..") || !signature.chars().all(named) {
        return Err("Active compositor signature is unavailable or invalid".into());
    }
    let display = text(&env, "WAYLAND_DISPLAY");
    if display.is_empty() {
        return Err("Active compositor display is unavailable".into());
    }
    let control = control_socket(runtime, &signature);
    for path in [&control, &runtime.join(display)] {
        owned_socket(path, uid)?;
        if !path.canonicalize()?.starts_with(runtime.canonicalize()?) {
            return Err("Active compositor socket escaped the operator runtime".into());
        }
    }
    probe_socket(&control)?;
    Ok(env)
}

fn owned_socket(path: &Path, uid: u32) -> Outcome<()> {
    let found = fs::symlink_metadata(path)?;
    if !found.file_type().is_socket() || found.uid() != uid {
        return Err("Active compositor socket is not owned by the operator".into());
    }
    Ok(())
}

fn control_socket(runtime: &Path, signature: &str) -> PathBuf {
    runtime.join("hypr").join(signature).join(".socket.sock")
}

/// The session the broker runs commands in, which may differ from where a forwarded app lands.
fn execution_context(env: &Env) -> Json {
    let signature = text(env, "HYPRLAND_INSTANCE_SIGNATURE");
    if signature.is_empty() {
        return Json::Null;
    }
    let control = control_socket(Path::new(&text(env, "XDG_RUNTIME_DIR")), &signature);
    let id = control.canonicalize().unwrap_or(control);
    Json::Dict(vec![
        ("id".into(), Json::Str(id.to_string_lossy().into_owned())),
        ("platform".into(), Json::Str("linux".into())),
        ("session_id".into(), Json::Str(signature)),
        ("backend".into(), Json::Str("hyprland".into())),
    ])
}

/// Run `command` until it has exited and both pipes are closed, or kill it at `limit`.
fn capture(command: &mut Command, limit: Duration) -> io::Result<Finished> {
    let deadline = Instant::now() + limit;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut output = [Vec::new(), Vec::new()];
    let ended = drain(&mut child, &mut output, deadline);
    if !matches!(ended, Ok(true)) {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let [stdout, stderr] = output;
    Ok(Finished {
        code: status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(0)),
        stdout,
        stderr,
        timed_out: !ended?,
    })
}

/// False when `deadline` came first.
fn drain(child: &mut Child, output: &mut [Vec<u8>; 2], deadline: Instant) -> io::Result<bool> {
    // SAFETY: pidfd_open returns a new descriptor for our own unreaped child.
    let exited = unsafe {
        OwnedFd::from_raw_fd(checked(libc::syscall(libc::SYS_pidfd_open, child.id(), 0))?)
    };
    let mut pipes = [
        child.stdout.take().map(OwnedFd::from),
        child.stderr.take().map(OwnedFd::from),
    ]
    .map(|fd| fd.map(File::from));
    let fd = |index: usize| pipes[index].as_ref().map_or(-1, AsRawFd::as_raw_fd);
    let mut waits = [fd(0), fd(1), exited.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let mut chunk = [0; 65536];
    // A finished descriptor is set to -1, which poll skips.
    while waits.iter().any(|wait| wait.fd >= 0) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(false);
        }
        let ms = left.as_millis().saturating_add(1).min(i32::MAX as u128) as i32;
        // SAFETY: `waits` is a live array of three pollfd.
        match checked(unsafe { libc::poll(waits.as_mut_ptr(), 3, ms) }.into()) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            ready => ready?,
        };
        for (index, wait) in waits.iter_mut().enumerate() {
            if wait.revents == 0 {
                continue;
            }
            let size = match pipes.get_mut(index) {
                Some(Some(pipe)) => pipe.read(&mut chunk)?,
                _ => 0,
            };
            if size == 0 {
                wait.fd = -1;
            } else {
                output[index].extend_from_slice(&chunk[..size]);
            }
        }
    }
    Ok(true)
}

/// `[desktop.launch].probe_timeout_ms` of the highest layer that sets it; an empty string is unset.
/// A broken or unreadable layer is passed over, so a bad edit cannot take away the broker needed to
/// repair it.
fn configured_probe(layers: &[PathBuf]) -> Option<Duration> {
    let value = layers.iter().rev().find_map(|path| {
        let (layer, _) = mios_resolver::layers::merge_readable_layer_files(&[path]).ok()?;
        at(&layer, "desktop.launch.probe_timeout_ms")
            .filter(|value| value.as_str() != Some(""))
            .cloned()
    })?;
    let ms = u64::try_from(value.as_integer()?).ok()?;
    (100..=30000)
        .contains(&ms)
        .then(|| Duration::from_millis(ms))
}

struct Broker {
    uid: u32,
    home: Option<OsString>,
    env: Env,
    log_dir: PathBuf,
    capture_limit: Duration,
    probe_limit: OnceLock<Duration>,
    /// Detached commands, reaped at the next request so none stays a zombie for long.
    started: Mutex<Vec<Child>>,
}

impl Broker {
    fn probe_limit(&self) -> Outcome<Duration> {
        if let Some(limit) = self.probe_limit.get() {
            return Ok(*limit);
        }
        let limit = configured_probe(&mios_resolver::layers::resolve_layer_paths(None))
            .ok_or("Operator session probe timeout is not configured")?;
        Ok(*self.probe_limit.get_or_init(|| limit))
    }

    fn operator_environment(&self, allow_headless: bool) -> Outcome<Env> {
        let limit = self.probe_limit()?;
        let home = self.home.as_ref().ok_or("the operator has no account")?;
        let under = |tail: &str| Path::new(home).join(tail).into_os_string();
        let mut env = self.env.clone();
        // Noninteractive bash would source this file, whatever its flags.
        env.remove(OsStr::new("BASH_ENV"));
        let runtime = match text(&env, "XDG_RUNTIME_DIR") {
            unset if unset.is_empty() => format!("/run/user/{}", self.uid),
            set => set,
        };
        let bus = format!("unix:path={runtime}/bus");
        for (key, value) in [
            ("HOME", home.clone()),
            ("XDG_CONFIG_HOME", under(".config")),
            ("XDG_DATA_HOME", under(".local/share")),
            ("XDG_RUNTIME_DIR", runtime.clone().into()),
            ("DBUS_SESSION_BUS_ADDRESS", bus.into()),
        ] {
            env.insert(key.into(), value);
        }
        let mut show = Command::new("systemctl");
        show.args(["--user", "show-environment"])
            .stdin(Stdio::null())
            .env_clear()
            .envs(&env);
        let shown = capture(&mut show, limit)?;
        if shown.timed_out {
            return Err("Operator session manager timed out".into());
        }
        if shown.code != 0 {
            return Err("Operator session manager is unavailable".into());
        }
        let manager = String::from_utf8_lossy(&shown.stdout);
        let runtime = Path::new(&runtime);
        match refresh_gui(&env, &manager, runtime, self.uid) {
            // Captured filesystem and console commands need no compositor, only a private runtime
            // directory and no stale GUI value.
            Err(_) if allow_headless => refresh_gui(&env, "", runtime, self.uid),
            done => done,
        }
    }

    /// The detached commands still running; the finished ones are reaped here.
    fn started(&self) -> MutexGuard<'_, Vec<Child>> {
        let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        started.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        started
    }

    fn dispatch(&self, line: &str, env: &Env) -> io::Result<()> {
        let mut command = shell(line, env);
        let mut shown = "(none)".to_owned();
        match self.dispatch_log() {
            Ok((path, log)) => {
                command.stdout(log.try_clone()?).stderr(log);
                shown = path.display().to_string();
            }
            Err(error) => {
                note(format_args!(
                    "per-dispatch log unavailable ({error}) -- launching without a log file"
                ));
                command.stdout(Stdio::null()).stderr(Stdio::null());
            }
        }
        // SAFETY: setsid is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| checked(libc::setsid().into()).map(|_| ()));
        }
        let child = command.spawn()?;
        note(format_args!("dispatched pid={} log={shown}", child.id()));
        self.started().push(child);
        Ok(())
    }

    fn dispatch_log(&self) -> io::Result<(PathBuf, File)> {
        if self.log_dir.as_os_str().is_empty() {
            return Err(io::ErrorKind::NotFound.into());
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&self.log_dir)?;
        let stamp = chrono::Local::now().format("dispatch-%Y%m%d-%H%M%S-%f.log");
        let path = self.log_dir.join(stamp.to_string());
        let file = File::create(&path)?;
        let _ = file.set_permissions(Permissions::from_mode(0o644));
        Ok((path, file))
    }

    fn handle(&self, conn: &mut UnixStream) -> io::Result<()> {
        drop(self.started());
        conn.set_read_timeout(Some(CLIENT_TIMEOUT))?;
        conn.set_write_timeout(Some(CLIENT_TIMEOUT))?;
        let (mut data, mut chunk) = (Vec::new(), [0; 4096]);
        while !data.ends_with(b"\n") && data.len() < MAX_REQUEST {
            match conn.read(&mut chunk)? {
                0 => break,
                size => data.extend_from_slice(&chunk[..size]),
            }
        }
        let request = String::from_utf8_lossy(&data);
        let line = request.trim_end_matches('\n').trim_end_matches('\r');
        if line.is_empty() {
            return conn.write_all(b"ERROR: empty request\n");
        }
        let json = line.strip_prefix("CAPTURE_JSON: ");
        let wanted = json.or(line.strip_prefix("CAPTURE: "));
        let mut env = match self.operator_environment(wanted.is_some()) {
            Ok(env) => env,
            Err(error) => {
                let message = format!("Operator session unavailable: {error}");
                let reply = match json {
                    Some(_) => Json::Dict(captured("", &message, 1)).dumps(false, true),
                    None => format!("ERROR: {message}"),
                };
                return conn.write_all(format!("{reply}\n").as_bytes());
            }
        };
        env.entry("GDK_BACKEND".into())
            .or_insert_with(|| "wayland".into());
        let start: String = wanted.unwrap_or(line).chars().take(200).collect();
        let Some(command) = wanted else {
            note(format_args!("dispatch: {start}"));
            return match self.dispatch(line, &env) {
                Ok(()) => conn.write_all(b"OK\n"),
                Err(error) => {
                    note(format_args!("dispatch failed: {error}"));
                    conn.write_all(format!("ERROR: {error}\n").as_bytes())
                }
            };
        };
        let kind = if json.is_some() {
            "capture_json"
        } else {
            "capture"
        };
        note(format_args!("{kind}: {start}"));
        let done = match capture(&mut shell(command, &env), self.capture_limit) {
            Ok(done) if done.timed_out => {
                let limit = self.capture_limit.as_secs();
                Err(format!("ERROR: capture timeout (>{limit}s)"))
            }
            done => done.map_err(|error| format!("ERROR: {error}")),
        };
        if json.is_none() {
            return match done {
                Ok(done) => conn.write_all(&[done.stdout, done.stderr].concat()),
                Err(error) => conn.write_all(format!("{error}\n").as_bytes()),
            };
        }
        let mut reply = match done {
            Ok(done) => captured(
                &String::from_utf8_lossy(&done.stdout),
                &String::from_utf8_lossy(&done.stderr),
                done.code,
            ),
            Err(error) => captured("", &error, -1),
        };
        reply.push(("operator_context".into(), execution_context(&env)));
        let reply = Json::Dict(reply).dumps(false, true);
        conn.write_all(format!("{reply}\n").as_bytes())
    }
}

fn captured(stdout: &str, stderr: &str, code: i32) -> Vec<(String, Json)> {
    vec![
        ("stdout".into(), Json::Str(stdout.into())),
        ("stderr".into(), Json::Str(stderr.into())),
        ("exit_code".into(), Json::Int(code.into())),
    ]
}

fn shell(command: &str, env: &Env) -> Command {
    let mut bash = Command::new("bash");
    bash.args(["--noprofile", "--norc", "-c", command])
        .stdin(Stdio::null())
        .env_clear()
        .envs(env);
    bash
}

fn restrict(path: &Path, group: &str) -> Outcome<()> {
    let name = CString::new(group)?;
    // SAFETY: the static record is read at once, and no other thread runs yet.
    let gid = unsafe { libc::getgrnam(name.as_ptr()).as_ref() }
        .map(|entry| entry.gr_gid)
        .ok_or("no such group")?;
    chown(path, None, Some(gid))?;
    fs::set_permissions(path, Permissions::from_mode(0o660))?;
    Ok(())
}

/// Listen at `path` for its owner and `group` only. The socket is born 0600, so no other user can
/// connect before the group is set, and it is removed again when that fails.
fn listen(path: &Path, group: &str) -> Outcome<UnixListener> {
    // SAFETY: umask cannot fail, and no other thread runs yet.
    let umask = unsafe { libc::umask(0o177) };
    let bound = UnixListener::bind(path);
    // SAFETY: as above.
    unsafe { libc::umask(umask) };
    let listener = bound.map_err(|error| format!("can't bind {}: {error}", path.display()))?;
    if let Err(error) = restrict(path, group) {
        let _ = fs::remove_file(path);
        return Err(format!(
            "refusing to listen: cannot restrict {} to group {group} ({error}). \
             Create the group or run the broker as a member of it.",
            path.display()
        )
        .into());
    }
    Ok(listener)
}

static SOCKET: OnceLock<CString> = OnceLock::new();

extern "C" fn interrupted(_: libc::c_int) {
    const LAST: &[u8] = b"[mios-launcher] shutting down\n";
    // SAFETY: write, unlink and _exit are async-signal-safe; SOCKET is set before the handler is.
    unsafe {
        libc::write(2, LAST.as_ptr().cast(), LAST.len());
        if let Some(path) = SOCKET.get() {
            libc::unlink(path.as_ptr());
        }
        libc::_exit(0);
    }
}

fn main(_: &[String]) -> i32 {
    // serve() only ever ends in an error.
    if let Err(error) = serve() {
        note(error);
    }
    1
}

fn serve() -> Outcome<()> {
    let setting = |name: &str, default: &str| std::env::var_os(name).unwrap_or(default.into());
    let path = PathBuf::from(setting(
        "MIOS_LAUNCHER_SOCK",
        "/run/mios-launcher/launcher.sock",
    ));
    let group = setting("MIOS_LAUNCHER_GROUP", "mios-ai");
    let group = group.to_string_lossy();
    let seconds = setting("MIOS_LAUNCHER_CAPTURE_TIMEOUT_S", "120");
    let seconds: u32 = match seconds.to_string_lossy().trim() {
        "" => 120,
        set => set
            .parse()
            .map_err(|error| format!("MIOS_LAUNCHER_CAPTURE_TIMEOUT_S={set}: {error}"))?,
    };
    // SAFETY: no memory is touched. Commands must not inherit a descriptor the broker was started with.
    unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    // SAFETY: getuid cannot fail; the static passwd record is copied before any other thread runs.
    let (uid, home) = unsafe {
        let uid = libc::getuid();
        let home = libc::getpwuid(uid).as_ref().map(|account| {
            let home = std::ffi::CStr::from_ptr(account.pw_dir);
            OsStr::from_bytes(home.to_bytes()).to_owned()
        });
        (uid, home)
    };
    let broker = Arc::new(Broker {
        uid,
        home,
        env: std::env::vars_os().collect(),
        log_dir: setting("MIOS_LAUNCHER_LOG_DIR", "/run/mios-launcher/log").into(),
        capture_limit: Duration::from_secs(seconds.into()),
        probe_limit: OnceLock::new(),
        started: Mutex::default(),
    });

    if let Some(folder) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        DirBuilder::new()
            .recursive(true)
            .mode(0o770)
            .create(folder)
            .map_err(|error| {
                let folder = folder.display();
                format!(
                    "socket directory {folder} does not exist and could not be created: {error}"
                )
            })?;
    }
    match fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => note(format_args!(
            "can't remove stale socket {}: {error}",
            path.display()
        )),
        _ => {}
    }
    let listener = listen(&path, &group)?;
    SOCKET.get_or_init(|| CString::new(path.as_os_str().as_bytes()).unwrap_or_default());
    // SAFETY: the handler only makes async-signal-safe calls.
    unsafe {
        libc::signal(libc::SIGINT, interrupted as *const () as libc::sighandler_t);
    }
    note(format_args!(
        "listening on {} (uid={uid}, group={group}, mode=0660)",
        path.display()
    ));
    loop {
        let served = listener.accept().and_then(|(mut conn, _)| {
            let broker = Arc::clone(&broker);
            std::thread::Builder::new().spawn(move || {
                if let Err(error) = broker.handle(&mut conn) {
                    note(format_args!("connection error: {error}"));
                }
            })
        });
        if let Err(error) = served {
            let _ = fs::remove_file(&path);
            return Err(format!("cannot serve a connection: {error}").into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HYPRLAND: &str =
        "XDG_CURRENT_DESKTOP=Hyprland\nHYPRLAND_INSTANCE_SIGNATURE=sig-1\nWAYLAND_DISPLAY=wayland-1\n\
         LD_PRELOAD=/x\nDISPLAY=\":9 1\"\n";

    /// A broker over a private runtime directory with live compositor sockets and a stub `systemctl`.
    struct Desk {
        folder: tempfile::TempDir,
        broker: Broker,
        _sockets: [UnixListener; 2],
    }

    fn desk(manager: &str, seconds: u64) -> Desk {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        fs::create_dir_all(root.join("hypr/sig-1")).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::write(root.join("manager"), manager).unwrap();
        // Written by a child, so no other test's fork can hold it open for writing when it is run.
        let script =
            "printf '#!/bin/sh\\ncat \"$XDG_RUNTIME_DIR/manager\"\\n' >\"$1\"; chmod 755 \"$1\"";
        let made = Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(root.join("bin/systemctl"))
            .status();
        assert!(made.unwrap().success());
        let env = [
            ("PATH", format!("{}/bin:/usr/bin:/bin", root.display())),
            ("XDG_RUNTIME_DIR", root.display().to_string()),
            ("WAYLAND_DISPLAY", "stale".into()),
            ("KEEP", "kept".into()),
            ("BASH_ENV", "/x".into()),
        ];
        Desk {
            broker: Broker {
                // SAFETY: getuid cannot fail.
                uid: unsafe { libc::getuid() },
                home: Some("/operator".into()),
                env: env.map(|(k, v)| (k.into(), v.into())).into(),
                log_dir: root.join("log"),
                capture_limit: Duration::from_secs(seconds),
                probe_limit: Duration::from_secs(20).into(),
                started: Mutex::default(),
            },
            _sockets: ["hypr/sig-1/.socket.sock", "wayland-1"]
                .map(|name| UnixListener::bind(root.join(name)).unwrap()),
            folder,
        }
    }

    impl Desk {
        fn ask(&self, request: &str) -> String {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            client.write_all(request.as_bytes()).unwrap();
            self.broker.handle(&mut server).unwrap();
            drop(server);
            let mut reply = String::new();
            client.read_to_string(&mut reply).unwrap();
            reply.replace(&self.folder.path().display().to_string(), "T")
        }
    }

    #[test]
    fn captures_return_output_status_and_context() {
        let desk = desk(HYPRLAND, 20);
        assert_eq!(
            desk.ask("CAPTURE_JSON: printf 'a\\xff\\x7f\\xc3\\xa9'; echo err >&2; kill -9 $$\r\n"),
            "{\"stdout\": \"a\\ufffd\\u007f\\u00e9\", \"stderr\": \"err\\n\", \"exit_code\": -9, \
             \"operator_context\": {\"id\": \"T/hypr/sig-1/.socket.sock\", \"platform\": \"linux\", \
             \"session_id\": \"sig-1\", \"backend\": \"hyprland\"}}\n"
        );
        assert_eq!(
            desk.ask("CAPTURE: echo $KEEP $HOME $DISPLAY $WAYLAND_DISPLAY $GDK_BACKEND; echo err >&2; echo ${LD_PRELOAD-none}${BASH_ENV-}\n"),
            "kept /operator :9 1 wayland-1 wayland\nnone\nerr\n"
        );
        assert_eq!(desk.ask("\r\n"), "ERROR: empty request\n");
    }

    #[test]
    fn a_capture_past_its_limit_is_killed_and_reported() {
        let desk = desk("", 1);
        assert_eq!(
            desk.ask("CAPTURE_JSON: echo x; exec sleep 30\n"),
            "{\"stdout\": \"\", \"stderr\": \"ERROR: capture timeout (>1s)\", \"exit_code\": -1, \
             \"operator_context\": null}\n"
        );
    }

    #[test]
    fn dispatch_answers_at_once_and_logs_apart() {
        let desk = desk(HYPRLAND, 20);
        assert_eq!(
            desk.ask("echo out; echo err >&2; ps -o sid= -p $$ | grep -qw $$ && echo leader\n"),
            "OK\n"
        );
        let mut child = desk.broker.started.lock().unwrap().pop().unwrap();
        assert!(child.wait().unwrap().success());
        desk.broker.started.lock().unwrap().push(child);
        desk.ask("CAPTURE: true\n");
        assert!(desk.broker.started.lock().unwrap().is_empty());
        let log = fs::read_dir(desk.folder.path().join("log"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(log.metadata().unwrap().mode() & 0o777, 0o644);
        assert_eq!(
            fs::read_to_string(log.path()).unwrap(),
            "out\nerr\nleader\n"
        );
    }

    #[test]
    fn a_bad_session_refuses_apps_but_not_headless_captures() {
        for (manager, reason) in [
            (
                HYPRLAND.replace("sig-1", "../x"),
                "Active compositor signature is unavailable or invalid",
            ),
            (
                HYPRLAND.replace("WAYLAND_DISPLAY", "W"),
                "Active compositor display is unavailable",
            ),
            (
                HYPRLAND.replace("=wayland-1", "=/dev/null"),
                "Active compositor socket is not owned by the operator",
            ),
        ] {
            let desk = desk(&manager, 20);
            assert_eq!(
                desk.ask("touch \"$XDG_RUNTIME_DIR/ran\"\n"),
                format!("ERROR: Operator session unavailable: {reason}\n")
            );
            assert!(!desk.folder.path().join("ran").exists());
            assert_eq!(desk.ask("CAPTURE: echo hi${DISPLAY-}\n"), "hi\n");
        }
        let desk = desk(HYPRLAND, 20);
        fs::set_permissions(desk.folder.path(), Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            desk.ask("CAPTURE_JSON: echo hi\n"),
            "{\"stdout\": \"\", \"stderr\": \"Operator session unavailable: Operator runtime \
             directory is not private and owned\", \"exit_code\": 1}\n"
        );
    }

    #[test]
    fn a_symlinked_runtime_directory_is_refused_even_with_a_trailing_slash() {
        let mut desk = desk(HYPRLAND, 20);
        let link = desk.folder.path().join("link");
        std::os::unix::fs::symlink(desk.folder.path(), &link).unwrap();
        for tail in ["", "/"] {
            let runtime = format!("{}{tail}", link.display());
            desk.broker
                .env
                .insert("XDG_RUNTIME_DIR".into(), runtime.into());
            assert_eq!(
                desk.ask("CAPTURE: echo hi\n"),
                "ERROR: Operator session unavailable: Operator runtime directory is not private and owned\n"
            );
        }
    }

    #[test]
    fn the_highest_layer_that_sets_the_probe_timeout_decides() {
        let folder = tempfile::tempdir().unwrap();
        for (higher, ms) in [
            ("", Some(800)),
            ("probe_timeout_ms = \"\"", Some(800)),
            ("probe_timeout_ms = [[", Some(800)),
            ("probe_timeout_ms = 100", Some(100)),
            ("probe_timeout_ms = 99", None),
            ("probe_timeout_ms = 30001", None),
            ("probe_timeout_ms = true", None),
        ] {
            let layers = ["vendor.toml", "host.toml"].map(|name| folder.path().join(name));
            for (path, line) in layers.iter().zip(["probe_timeout_ms = 800", higher]) {
                fs::write(path, format!("[desktop.launch]\n{line}\n")).unwrap();
            }
            let wanted = ms.map(Duration::from_millis);
            assert_eq!(configured_probe(&layers), wanted, "{higher}");
        }
    }

    #[test]
    fn a_session_outside_the_operators_own_runtime_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        let display = outside.path().join("wayland-1");
        let _socket = UnixListener::bind(&display).unwrap();
        let named = format!("={}", display.display());
        let mut desk = desk(&HYPRLAND.replace("=wayland-1", &named), 20);
        assert_eq!(
            desk.ask("true\n"),
            "ERROR: Operator session unavailable: Active compositor socket escaped the operator runtime\n"
        );
        desk.broker.uid += 1;
        assert_eq!(
            desk.ask("CAPTURE: true\n"),
            "ERROR: Operator session unavailable: Operator runtime directory is not private and owned\n"
        );
    }

    #[test]
    fn a_socket_of_another_user_is_refused() {
        let desk = desk(HYPRLAND, 20);
        let control = desk.folder.path().join("hypr/sig-1/.socket.sock");
        owned_socket(&control, desk.broker.uid).unwrap();
        let error = owned_socket(&control, desk.broker.uid + 1).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Active compositor socket is not owned by the operator"
        );
    }

    #[test]
    fn only_the_owner_and_the_group_may_use_the_socket() {
        let file = tempfile::NamedTempFile::new().unwrap();
        // SAFETY: the static record is copied at once; no other test reads the group file by id.
        let (gid, group) = unsafe {
            let entry = libc::getgrgid(libc::getgid()).as_ref().unwrap();
            let name = std::ffi::CStr::from_ptr(entry.gr_name);
            (entry.gr_gid, name.to_str().unwrap().to_owned())
        };
        restrict(file.path(), &group).unwrap();
        let found = file.path().metadata().unwrap();
        assert_eq!((found.mode() & 0o777, found.gid()), (0o660, gid));
        assert!(restrict(file.path(), "no-such-group-here").is_err());
    }

    #[test]
    fn a_dead_compositor_is_refused() {
        let desk = desk(HYPRLAND, 20);
        let control = desk.folder.path().join("hypr/sig-1/.socket.sock");
        fs::remove_file(&control).unwrap();
        drop(UnixListener::bind(&control).unwrap());
        assert!(desk
            .ask("true\n")
            .starts_with("ERROR: Operator session unavailable: Connection refused"));
    }

    #[test]
    fn manager_lines_unquote_as_shlex_does() {
        for (line, word) in [
            ("A=b", Some("A=b")),
            (" A='b c'\\ d ", Some("A=b c d")),
            ("A=\"b\\\"\\$c\"''", Some("A=b\"\\$c")),
            ("A=$'a\\nb'", Some("A=$a\\nb")),
            ("''", Some("")),
            ("A=b c", None),
            ("A=\"b", None),
            ("A=b\\", None),
            ("", None),
        ] {
            assert_eq!(shell_word(line).as_deref(), word, "{line}");
        }
    }
}
