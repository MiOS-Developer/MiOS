// AI-hint: Agent code execution: mios-coderun runs one snippet in the bubblewrap jail; mios-coderun-broker relays a sandbox session's tool calls from its unix socket to agent-pipe.
// AI-related: usr/libexec/mios/mios-coderun, usr/libexec/mios/mios-coderun-broker, usr/libexec/mios/mios-codemode-api.py, usr/libexec/mios/mios-sandbox-exec, usr/libexec/mios/mios-coderun-session
use crate::support::{Json, Outcome};
use std::{
    ffi::CString,
    fs,
    io::{self, IsTerminal, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

pub const TOOLS: &[crate::Tool] = &[("mios-coderun", coderun), ("mios-coderun-broker", broker)];

const CODERUN_USAGE: &str =
    "usage: mios-coderun [-h] [--code CODE] [--lang {bash,sh,python}] [--net] [--timeout TIMEOUT]

Run a snippet (--code, else stdin) in the sandbox and print its result as JSON.
--net allows network egress (default off).";
const BROKER_USAGE: &str = "usage: mios-coderun-broker [-h] --session SESSION

Relay the session's tool calls from $XDG_RUNTIME_DIR/mios-coderun-SESSION.sock to agent-pipe.";
/// A jailed client chooses the request size, so it must not choose the broker's memory use.
const MAX_REQUEST: u64 = 64 << 20;
const MAX_REPLY: u64 = 256 << 20;
const SOCKET_TYPE: &str = "mios_coderun_broker_socket_t";

/// Long options the way argparse reads them. `known` pairs a name with whether it takes a value.
fn options<'a>(
    args: &[String],
    known: &[(&'a str, bool)],
) -> Result<Vec<(&'a str, String)>, String> {
    let mut found = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "-h" || arg == "--help" {
            return Ok(vec![("--help", String::new())]);
        }
        let (name, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(name, value)| (name, Some(value)));
        let mut matching = known
            .iter()
            .filter(|row| name.len() > 2 && row.0.starts_with(name));
        let (Some(&(name, valued)), None) = (matching.next(), matching.next()) else {
            return Err(format!("unrecognized arguments: {arg}"));
        };
        let value = match (valued, inline) {
            (false, None) => String::new(),
            (false, Some(_)) => return Err(format!("argument {name}: takes no value")),
            (true, Some(value)) => value.to_owned(),
            (true, None) => args
                .next()
                .filter(|v| {
                    !v.starts_with('-')
                        || v.len() == 1
                        || v.contains(' ')
                        || v.parse::<f64>().is_ok()
                })
                .ok_or(format!("argument {name}: expected one argument"))?
                .clone(),
        };
        found.push((name, value));
    }
    Ok(found)
}

fn refuse(usage: &str, program: &str, why: &str) -> i32 {
    let usage = usage.lines().next().unwrap_or_default();
    eprintln!("{usage}\n{program}: error: {why}");
    2
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn owned(fd: libc::c_long) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the caller passes the result of a call that just returned a new descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// Blocks or unblocks SIGINT for this thread and returns the set that holds it.
fn mask_interrupt(how: i32) -> libc::sigset_t {
    // SAFETY: sigemptyset initialises the set before it is used; all three calls are async-signal-safe.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGINT);
        libc::pthread_sigmask(how, &set, std::ptr::null_mut());
        set
    }
}

/// Turns SIGINT into a readable descriptor, so an interrupt still cleans up.
fn interrupts() -> io::Result<OwnedFd> {
    let set = mask_interrupt(libc::SIG_BLOCK);
    // SAFETY: `set` is initialised and outlives the call.
    owned(unsafe { libc::signalfd(-1, &set, libc::SFD_CLOEXEC) }.into())
}

/// Which of `fds` are ready; none on a timeout or a signal. A negative descriptor is never ready.
fn ready<const N: usize>(fds: [i32; N], limit: Option<Duration>) -> io::Result<[bool; N]> {
    let mut polled = fds.map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let ms = limit.map_or(-1, |t| i32::try_from(t.as_millis() + 1).unwrap_or(i32::MAX));
    // SAFETY: `polled` is a live array of N entries.
    if unsafe { libc::poll(polled.as_mut_ptr(), N as libc::nfds_t, ms) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(polled.map(|p| p.revents != 0))
}

fn on_path(program: &str) -> bool {
    let runs = |path: &Path| {
        path.is_file()
            && CString::new(path.as_os_str().as_bytes())
                // SAFETY: `c` is a NUL-terminated string that outlives the call.
                .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0)
    };
    if program.contains('/') {
        return runs(Path::new(program));
    }
    !program.is_empty()
        && std::env::var_os("PATH")
            .is_some_and(|path| std::env::split_paths(&path).any(|dir| runs(&dir.join(program))))
}

enum Ended {
    Exited(i32, [Vec<u8>; 2]),
    TimedOut,
    Interrupted,
}

/// Run `command`, keeping the first `keep` bytes of each output stream and discarding the rest.
fn execute(command: &mut Command, limit: Duration, keep: usize) -> io::Result<Ended> {
    let interrupt = interrupts()?;
    let deadline = Instant::now() + limit;
    // SAFETY: the hook only changes the signal mask, which exec would otherwise pass on.
    unsafe {
        command.pre_exec(|| {
            mask_interrupt(libc::SIG_UNBLOCK);
            Ok(())
        })
    };
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let ended = watch(&mut child, &interrupt, deadline, keep);
    if !matches!(ended, Ok(Ended::Exited(..))) {
        let _ = child.kill();
        let _ = child.wait();
    }
    ended
}

fn watch(
    child: &mut Child,
    interrupt: &OwnedFd,
    deadline: Instant,
    keep: usize,
) -> io::Result<Ended> {
    // SAFETY: pidfd_open takes a pid and flags; the unreaped child keeps its pid.
    let mut exit = Some(owned(unsafe {
        libc::syscall(libc::SYS_pidfd_open, child.id(), 0)
    })?);
    let mut pipes = [
        child
            .stdout
            .take()
            .map(|p| fs::File::from(OwnedFd::from(p))),
        child
            .stderr
            .take()
            .map(|p| fs::File::from(OwnedFd::from(p))),
    ];
    let mut kept = [Vec::new(), Vec::new()];
    let mut chunk = vec![0; 65536];
    while exit.is_some() || pipes.iter().any(Option::is_some) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(Ended::TimedOut);
        }
        let raw = |pipe: &Option<fs::File>| pipe.as_ref().map_or(-1, AsRawFd::as_raw_fd);
        let [interrupted, exited, out, err] = ready(
            [
                interrupt.as_raw_fd(),
                exit.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                raw(&pipes[0]),
                raw(&pipes[1]),
            ],
            Some(left),
        )?;
        if interrupted {
            return Ok(Ended::Interrupted);
        }
        if exited {
            exit = None;
        }
        for (index, _) in [out, err].iter().enumerate().filter(|row| *row.1) {
            let Some(pipe) = &mut pipes[index] else {
                continue;
            };
            let got = pipe.read(&mut chunk)?;
            if got == 0 {
                pipes[index] = None;
            }
            let room = keep.saturating_sub(kept[index].len());
            kept[index].extend_from_slice(&chunk[..got.min(room)]);
        }
    }
    let status = child.wait()?;
    let code = status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0));
    Ok(Ended::Exited(code, kept))
}

/// Text as Python's universal-newline mode reads it.
fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Python's str.strip(), which also drops the ASCII separators U+001C to U+001F.
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

fn coderun(args: &[String]) -> i32 {
    let bad = |why: &str| refuse(CODERUN_USAGE, "mios-coderun", why);
    let known = [
        ("--code", true),
        ("--lang", true),
        ("--net", false),
        ("--timeout", true),
    ];
    let found = match options(args, &known) {
        Ok(found) => found,
        Err(why) => return bad(&why),
    };
    let (mut code, mut lang, mut net, mut timeout) =
        (String::new(), "bash".to_owned(), false, 60i32);
    for (name, value) in found {
        match name {
            "--help" => {
                let _ = writeln!(io::stdout(), "{CODERUN_USAGE}");
                return 0;
            }
            "--code" => code = value,
            "--lang" if ["bash", "sh", "python"].contains(&value.as_str()) => lang = value,
            "--lang" => {
                return bad(&format!(
                "argument --lang: invalid choice: '{value}' (choose from 'bash', 'sh', 'python')"
            ))
            }
            "--net" => net = true,
            _ => match value.trim().parse() {
                Ok(seconds) => timeout = seconds,
                Err(_) => return bad(&format!("argument --timeout: invalid int value: '{value}'")),
            },
        }
    }
    let (reply, status) = jail(code, &lang, net, timeout).unwrap_or_else(|error| {
        let error = text(error.to_string());
        (Some(dict([("ok", Json::Bool(false)), ("error", error)])), 1)
    });
    if let Some(reply) = reply {
        let _ = writeln!(io::stdout(), "{}", reply.dumps(false, true));
    }
    status
}

/// The result to print, if any, and the exit status. The scratch directory is gone on return.
fn jail(mut code: String, lang: &str, net: bool, timeout: i32) -> Outcome<(Option<Json>, i32)> {
    let fail = |why: String, status| {
        let reply = dict([("ok", Json::Bool(false)), ("error", text(why))]);
        Ok((Some(reply), status))
    };
    if code.is_empty() && !io::stdin().is_terminal() {
        code = io::read_to_string(io::stdin())?;
    }
    let code = strip(&code);
    if code.is_empty() {
        return fail("no --code provided".into(), 2);
    }
    let sandbox = env_or("MIOS_SANDBOX_BIN", "mios-sandbox-exec");
    if !on_path(&sandbox) {
        let why = "not on PATH -- cannot sandbox; refusing to run unsandboxed";
        return fail(format!("{sandbox} {why}"), 126);
    }
    let max_out: usize = env_or("MIOS_CODERUN_MAX_OUTPUT", "8000")
        .trim()
        .parse()
        .map_err(|e| format!("MIOS_CODERUN_MAX_OUTPUT: {e}"))?;
    let root = env_or("MIOS_CODERUN_SCRATCH", "/var/lib/mios/ai/coderun");
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs();
    let made = fs::create_dir_all(&root).and_then(|()| {
        tempfile::Builder::new()
            .prefix(&format!("cr-{now}-"))
            .rand_bytes(8)
            .tempdir_in(std::path::absolute(&root)?)
    });
    let scratch = match made {
        Ok(scratch) => scratch,
        Err(error) => return fail(format!("scratch mkdir failed: {error}"), 1),
    };
    let (interpreter, name) = if lang == "python" {
        ("python3", "snippet.py")
    } else {
        ("bash", "snippet.sh")
    };
    let source = scratch.path().join(name);
    fs::write(&source, code)?;

    let mut command = Command::new(&sandbox);
    command.arg("--workspace").arg(scratch.path());
    command.args(["--level", "enforce", "--timeout", &timeout.to_string()]);
    if net {
        command.arg("--net");
    }
    command.args(["--", interpreter]).arg(&source);
    let limit = Duration::from_secs(u64::try_from(i64::from(timeout) + 15).unwrap_or(0));
    // Four bytes hold any one character, so this keeps at least max_out of them.
    Ok(
        match execute(&mut command, limit, max_out.saturating_mul(4))? {
            Ended::Interrupted => (None, 130),
            Ended::TimedOut => {
                let reply = dict([
                    ("ok", Json::Bool(false)),
                    ("error", text("timeout")),
                    ("lang", text(lang)),
                    ("sandboxed", Json::Bool(true)),
                ]);
                (Some(reply), 1)
            }
            Ended::Exited(status, output) => {
                let [stdout, stderr] = output.map(|bytes| {
                    let shown = newlines(&String::from_utf8_lossy(&bytes));
                    Json::Str(shown.chars().take(max_out).collect())
                });
                let reply = dict([
                    ("ok", Json::Bool(status == 0)),
                    ("lang", text(lang)),
                    ("exit_code", Json::Int(status.into())),
                    ("stdout", stdout),
                    ("stderr", stderr),
                    ("sandboxed", Json::Bool(true)),
                    ("net", Json::Bool(net)),
                ]);
                (Some(reply), i32::from(status != 0))
            }
        },
    )
}

/// libselinux's is_selinux_enabled(): a writable selinuxfs and a configuration.
fn selinux_enabled() -> bool {
    let root = c"/sys/fs/selinux".as_ptr();
    // SAFETY: both calls fill a zeroed struct of their own; the path is a NUL-terminated literal.
    let mounted = unsafe {
        let mut kind: libc::statfs = std::mem::zeroed();
        let mut flags: libc::statvfs = std::mem::zeroed();
        libc::statfs(root, &mut kind) == 0
            && kind.f_type as u32 == 0xf97c_ff8c
            && libc::statvfs(root, &mut flags) == 0
            && flags.f_flag & libc::ST_RDONLY == 0
    };
    mounted && Path::new("/etc/selinux/config").exists()
}

/// Bind with the socket labelled for the broker, so containers need no access to unconfined peers.
/// `attr` is this thread's procfs attribute directory.
fn bind_labelled(
    attr: &Path,
    path: &Path,
    bind: impl FnOnce(&Path) -> io::Result<UnixListener>,
) -> Outcome<UnixListener> {
    let context = |name: &str| fs::read_to_string(attr.join(name));
    let (current, previous) = context("current")
        .and_then(|current| Ok((current, context("sockcreate")?)))
        .map_err(|e| format!("cannot read SELinux broker socket context: {e}"))?;
    let user = current.split(':').next().unwrap_or_default();
    if user.is_empty() {
        return Err("cannot read SELinux broker socket context".into());
    }
    let select = |context: &str| fs::write(attr.join("sockcreate"), context);
    select(&format!("{user}:object_r:{SOCKET_TYPE}:s0"))
        .map_err(|e| format!("cannot select the coderun broker socket SELinux type: {e}"))?;
    let bound = bind(path);
    // A zero-length write never reaches the kernel; a newline is what clears the attribute.
    if let Err(error) = select(if previous.is_empty() { "\n" } else { &previous }) {
        if bound.is_ok() {
            let _ = fs::remove_file(path);
        }
        return Err(format!("cannot restore the caller socket SELinux context: {error}").into());
    }
    Ok(bound?)
}

fn broker(args: &[String]) -> i32 {
    let bad = |why: &str| refuse(BROKER_USAGE, "mios-coderun-broker", why);
    let session = match options(args, &[("--session", true)]).map(|mut found| found.pop()) {
        Err(why) => return bad(&why),
        Ok(None) => return bad("the following arguments are required: --session"),
        Ok(Some(("--help", _))) => {
            let _ = writeln!(io::stdout(), "{BROKER_USAGE}");
            return 0;
        }
        Ok(Some((_, session))) => session,
    };
    let valid = session.len() <= 64
        && session.starts_with(|c: char| c.is_ascii_alphanumeric())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    if !valid {
        return bad("invalid session ID");
    }
    match serve(&session) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios-coderun-broker: {error}");
            1
        }
    }
}

fn serve(session: &str) -> Outcome<()> {
    // SAFETY: umask and getuid have no preconditions.
    let uid = unsafe {
        libc::umask(0o077);
        libc::getuid()
    };
    let dir = std::env::var("XDG_RUNTIME_DIR")
        .ok()
        .filter(|dir| !dir.is_empty())
        .unwrap_or_else(|| format!("/run/user/{uid}"));
    fs::create_dir_all(&dir)?;
    let socket = Path::new(&dir).join(format!("mios-coderun-{session}.sock"));
    let pid = Path::new(&dir).join(format!("mios-coderun-{session}.pid"));
    fs::write(&pid, std::process::id().to_string())?;
    let _ = fs::remove_file(&socket);
    let interrupt = interrupts()?;
    let listener = if selinux_enabled() {
        bind_labelled(Path::new("/proc/thread-self/attr"), &socket, |path| {
            UnixListener::bind(path)
        })?
    } else {
        UnixListener::bind(&socket)?
    };
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
    let served = accept(&listener, &interrupt, session);
    let _ = fs::remove_file(&socket);
    let _ = fs::remove_file(&pid);
    Ok(served?)
}

fn accept(listener: &UnixListener, interrupt: &OwnedFd, session: &str) -> io::Result<()> {
    loop {
        let [interrupted, waiting] = ready([interrupt.as_raw_fd(), listener.as_raw_fd()], None)?;
        if interrupted {
            return Ok(());
        }
        if waiting {
            let (client, session) = (listener.accept()?.0, session.to_owned());
            std::thread::Builder::new().spawn(move || answer(client, &session))?;
        }
    }
}

fn answer(mut client: UnixStream, session: &str) {
    let reply = relay(&client, session).unwrap_or_else(|e| failure(format!("Broker error: {e}")));
    let _ = client.write_all(&reply);
}

fn failure(why: String) -> Vec<u8> {
    dict([("error", text(why))]).dumps(false, true).into_bytes()
}

fn relay(client: &UnixStream, session: &str) -> Outcome<Vec<u8>> {
    let mut data = Vec::new();
    client.take(MAX_REQUEST + 1).read_to_end(&mut data)?;
    if data.is_empty() {
        return Ok(data);
    }
    if data.len() as u64 > MAX_REQUEST {
        return Err("request too large".into());
    }
    let request: Json = serde_json::from_slice(&data)?;
    if !matches!(request, Json::Dict(_)) {
        return Err("request is not a JSON object".into());
    }
    let field = |key: &str| request.get(key).cloned();
    let payload = dict([
        ("tool", field("verb").unwrap_or(Json::Null)),
        ("args", field("args").unwrap_or(Json::Dict(Vec::new()))),
        ("session_id", text(session)),
    ]);
    let port = env_or("MIOS_PORTS_AGENT_PIPE", "8700");
    Ok(match dispatch(&port, payload.dumps(false, true)) {
        Ok((status, body)) if (200..300).contains(&status) => body,
        Ok((status, body)) => {
            let body = String::from_utf8_lossy(&body);
            failure(format!("HTTP {status}: {body}"))
        }
        Err(error) => failure(format!("HTTP request failed: {error}")),
    })
}

/// Post one tool call to agent-pipe. support::http would hand it to whatever proxy the environment
/// names, HTTPS_PROXY included; a loopback call that carries tool arguments must not leave the host.
fn dispatch(port: &str, payload: String) -> Outcome<(u16, Vec<u8>)> {
    let port: u16 = port
        .parse()
        .map_err(|_| format!("MIOS_PORTS_AGENT_PIPE is not a port: '{port}'"))?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let mut reply = agent
        .post(format!("http://127.0.0.1:{port}/v1/dispatch"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .send(payload)?;
    let body = reply
        .body_mut()
        .with_config()
        .limit(MAX_REPLY)
        .read_to_vec()?;
    Ok((reply.status().as_u16(), body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn command_lines_and_snippets_are_read_as_python_reads_them() {
        let known = [("--code", true), ("--net", false), ("--timeout", true)];
        assert_eq!(
            options(&args(&["--co", "- x", "--net", "--timeout=-5"]), &known).unwrap(),
            [
                ("--code", "- x".into()),
                ("--net", "".into()),
                ("--timeout", "-5".into())
            ]
        );
        for (line, error) in [
            (
                &["--code", "-x"][..],
                "argument --code: expected one argument",
            ),
            (&["--code"][..], "argument --code: expected one argument"),
            (&["extra"][..], "unrecognized arguments: extra"),
        ] {
            assert_eq!(options(&args(line), &known).unwrap_err(), error, "{line:?}");
        }
        assert_eq!(strip(" \u{1c}\u{a0}echo a\r\nb \u{1f}\n"), "echo a\r\nb");

        // A session name must not lead out of the runtime directory.
        for session in ["../x", "", ".x", "a/b", &"a".repeat(65)] {
            assert_eq!(broker(&args(&["--session", session])), 2, "{session:?}");
        }
        assert_eq!(broker(&[]), 2);
    }

    #[test]
    fn snippets_are_bounded_and_tool_calls_stay_on_the_host() {
        // SAFETY: no handler is installed. A shell starts background jobs with SIGINT ignored, and children inherit that.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        let sh = |script: &str, limit: Duration| {
            execute(Command::new("sh").args(["-c", script]), limit, 4).unwrap()
        };
        let long = Duration::from_secs(20);
        let Ended::Exited(code, [out, err]) = sh("yes | head -c 300000; echo e >&2; exit 3", long)
        else {
            panic!("did not exit")
        };
        assert_eq!((code, &out[..], &err[..]), (3, &b"y\ny\n"[..], &b"e\n"[..]));
        // The child can still be interrupted although this thread blocks SIGINT.
        for (script, status) in [("kill -2 $$; sleep 1", -2), ("kill -9 $$", -9)] {
            let ended = sh(script, long);
            assert!(
                matches!(ended, Ended::Exited(code, _) if code == status),
                "{script}"
            );
        }
        // The background child still holds the pipes after its parent is killed.
        let began = Instant::now();
        let ended = sh("sleep 5 & sleep 5", Duration::from_millis(100));
        assert!(matches!(ended, Ended::TimedOut) && began.elapsed() < Duration::from_secs(3));

        let dir = tempfile::tempdir().unwrap();
        let (attr, socket) = (dir.path(), dir.path().join("s"));
        let set = |name: &str, context: &str| fs::write(attr.join(name), context).unwrap();
        let selected = || fs::read_to_string(attr.join("sockcreate")).unwrap();
        set("sockcreate", "");
        assert!(
            bind_labelled(attr, &socket, |path| UnixListener::bind(path)).is_err()
                && !socket.exists()
        );
        set("current", "unconfined_u:unconfined_r:unconfined_t:s0\0");
        bind_labelled(attr, &socket, |path| UnixListener::bind(path)).unwrap();
        assert_eq!(selected(), "\n");
        // The socket exists, so this bind fails; it restores the context too.
        set("sockcreate", "previous");
        assert!(bind_labelled(attr, &socket, |path| UnixListener::bind(path)).is_err());
        assert_eq!(selected(), "previous");

        let ask = |request: &str| {
            let (mut ours, theirs) = UnixStream::pair().unwrap();
            ours.write_all(request.as_bytes()).unwrap();
            ours.shutdown(std::net::Shutdown::Write).unwrap();
            answer(theirs, "s");
            io::read_to_string(ours).unwrap()
        };
        assert_eq!(ask(""), "");
        assert_eq!(
            ask("[1]"),
            r#"{"error": "Broker error: request is not a JSON object"}"#
        );
        assert!(ask("nope").starts_with(r#"{"error": "Broker error: "#));

        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port().to_string();
        let served = std::thread::spawn(move || {
            let mut peer = server.accept().unwrap().0;
            let mut seen = Vec::new();
            while !seen.ends_with(b"{}") {
                let mut byte = [0];
                peer.read_exact(&mut byte).unwrap();
                seen.push(byte[0]);
            }
            peer.write_all(b"HTTP/1.1 403 No\r\nContent-Length: 2\r\n\r\nno")
                .unwrap();
            String::from_utf8(seen).unwrap()
        });
        assert_eq!(dispatch(&port, "{}".into()).unwrap(), (403, b"no".to_vec()));
        let seen = served.join().unwrap();
        assert!(seen.starts_with("POST /v1/dispatch HTTP/1.1\r\n"));
        for port in ["", "bad", "80/x", "1@evil"] {
            let why = dispatch(port, "{}".into()).unwrap_err().to_string();
            assert!(why.contains("is not a port"), "{port:?}: {why}");
        }
    }

    const CONTEXT: &str = "unconfined_u:unconfined_r:unconfined_t:s0\0";

    #[test]
    fn the_socket_is_labelled_and_the_context_restored() {
        let dir = tempfile::tempdir().unwrap();
        let (attr, socket) = (dir.path(), dir.path().join("s"));
        let create = attr.join("sockcreate");
        let now = || fs::read_to_string(&create).unwrap();
        fs::write(&create, "").unwrap();
        let unread = bind_labelled(attr, &socket, |_| panic!("bound without a context"));
        assert!(unread.is_err());
        fs::write(attr.join("current"), CONTEXT).unwrap();
        let label = "unconfined_u:object_r:mios_coderun_broker_socket_t:s0";
        bind_labelled(attr, &socket, |path| {
            assert_eq!(now(), label);
            UnixListener::bind(path)
        })
        .unwrap();
        assert_eq!(now(), "\n");
        // A failed bind restores the context too.
        fs::write(&create, "previous").unwrap();
        let failed = bind_labelled(attr, &socket, |path| {
            assert_eq!(now(), label);
            UnixListener::bind(path)
        });
        assert!(failed.is_err());
        assert_eq!(now(), "previous");
    }

    #[test]
    fn a_missing_policy_type_stops_the_broker_before_it_has_a_socket() {
        let dir = tempfile::tempdir().unwrap();
        let attr = dir.path();
        fs::write(attr.join("current"), CONTEXT).unwrap();
        // Readable, but every write fails, as for a type the policy does not know.
        std::os::unix::fs::symlink("/proc/version", attr.join("sockcreate")).unwrap();
        let refused = bind_labelled(attr, &attr.join("s"), |_| panic!("bound unlabelled"));
        let why = refused.unwrap_err().to_string();
        assert!(why.starts_with("cannot select the coderun broker"), "{why}");
    }

    #[test]
    fn a_context_that_cannot_be_restored_closes_the_socket() {
        let dir = tempfile::tempdir().unwrap();
        let (attr, socket) = (dir.path(), dir.path().join("s"));
        fs::write(attr.join("current"), CONTEXT).unwrap();
        fs::write(attr.join("sockcreate"), "").unwrap();
        let mut peer = None;
        let refused = bind_labelled(attr, &socket, |path| {
            let listener = UnixListener::bind(path)?;
            peer = Some(UnixStream::connect(path)?);
            fs::remove_file(attr.join("sockcreate"))?;
            fs::create_dir(attr.join("sockcreate"))?;
            Ok(listener)
        });
        let why = refused.unwrap_err().to_string();
        assert!(why.starts_with("cannot restore the caller"), "{why}");
        assert!(!socket.exists());
        // A queued peer is dropped once the listener is closed; until then its read would time out.
        let mut peer = peer.unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let ended = peer.read(&mut [0]);
        assert!(!matches!(&ended, Err(e) if e.kind() == io::ErrorKind::WouldBlock));
    }
}
