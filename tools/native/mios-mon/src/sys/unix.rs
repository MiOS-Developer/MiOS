// AI-hint: The monitor's Unix side: poll and pidfd for child programs, file owners, the terminal, client launches and /proc facts.
// AI-related: tools/native/mios-mon/src/sys/mod.rs, tools/native/mios-mon/src/feed.rs, tools/native/mios-mon/src/chooser.rs, usr/libexec/mios/mios-mcp-server
use rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    fs::OFlags,
    process::{getuid, kill_process, pidfd_open, Pid, PidfdFlags, Signal},
};
use std::{
    collections::HashSet,
    fs::{self, File, Metadata},
    io::{self, Read, Write},
    net::Shutdown,
    os::fd::AsFd,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        net::UnixStream,
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

const SERVER: &str = "/usr/libexec/mios/mios-mcp-server";
const ENV: &str = "/usr/bin/env";
/// Starts the agent clients.
pub const AGENTS: &str = "/usr/bin/mios";

/// Ends its `Halt`s when dropped.
pub struct Stop(UnixStream);
impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}
/// Readable once its `Stop` is gone.
pub struct Halt(UnixStream);
pub fn stop_signal() -> io::Result<(Stop, Halt)> {
    UnixStream::pair().map(|(stop, halt)| (Stop(stop), Halt(halt)))
}
/// Any of FDS is ready before UNTIL; None waits without a limit.
fn ready(fds: &mut [PollFd], until: Option<Instant>) -> bool {
    loop {
        let left = until.map(|t| t.saturating_duration_since(Instant::now()));
        let left = left.and_then(|t| Timespec::try_from(t).ok());
        match poll(fds, left.as_ref()) {
            Err(rustix::io::Errno::INTR) => (),
            got => return got.is_ok_and(|n| n > 0),
        }
    }
}
fn exited(child: &mut Child, until: Instant) -> bool {
    pidfd_open(Pid::from_child(child), PidfdFlags::empty())
        .is_ok_and(|fd| ready(&mut [PollFd::new(&fd, PollFlags::IN)], Some(until)))
}
fn terminate(child: &mut Child) {
    let _ = kill_process(Pid::from_child(child), Signal::TERM);
}
impl Halt {
    pub fn try_clone(&self) -> io::Result<Self> {
        self.0.try_clone().map(Halt)
    }
    /// True when the view ended before TIME passed.
    pub fn wait(&self, time: Duration) -> bool {
        let mut fds = [PollFd::new(&self.0, PollFlags::IN)];
        ready(&mut fds, Some(Instant::now() + time))
    }
    /// Feeds INPUT to CHILD and its output to TAKE; true at the end of the output, false when TAKE refuses more,
    /// UNTIL passes or the view ends.
    fn read(
        &self,
        child: &mut Child,
        mut input: &[u8],
        until: Option<Instant>,
        mut take: impl FnMut(&[u8]) -> bool,
    ) -> bool {
        let (mut stdin, Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return false;
        };
        let mut chunk = [0; 16384];
        loop {
            stdin = stdin.filter(|_| !input.is_empty());
            let mut fds = vec![
                PollFd::new(&self.0, PollFlags::IN),
                PollFd::new(&stdout, PollFlags::IN),
            ];
            fds.extend(stdin.iter().map(|s| PollFd::new(s, PollFlags::OUT)));
            if !ready(&mut fds, until) || !fds[0].revents().is_empty() {
                return false;
            }
            let readable = !fds[1].revents().is_empty();
            let writable = fds.get(2).is_some_and(|fd| !fd.revents().is_empty());
            drop(fds);
            if let Some(pipe) = stdin.as_mut().filter(|_| writable) {
                // A pipe that polls writable takes a page without blocking.
                let sent = pipe.write(&input[..input.len().min(4096)]);
                input = &input[sent.unwrap_or(input.len())..];
            }
            if readable {
                match stdout.read(&mut chunk) {
                    Ok(0) => return true,
                    Ok(n) if take(&chunk[..n]) => (),
                    _ => return false,
                }
            }
        }
    }
}
super::children!();

/// This user's own file.
pub fn owned(meta: &Metadata) -> bool {
    meta.uid() == getuid().as_raw()
}
/// This user's own file, closed to everyone else.
pub fn private(meta: &Metadata) -> bool {
    owned(meta) && meta.mode() & 0o077 == 0
}
/// The same for two names or handles of one file.
pub fn file_id(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}
/// What this user's own FILE holds: a regular one of mode 0600 with at most MAX bytes, never behind a link.
pub fn manifest(path: &Path, max: u64) -> Option<Vec<u8>> {
    let flags = OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let flags = flags.bits() as i32;
    let file = File::options().read(true).custom_flags(flags).open(path);
    let file = file.ok()?;
    let meta = file.metadata().ok()?;
    let (mut text, sound) = (Vec::new(), owned(&meta) && meta.mode() & 0o7777 == 0o600);
    file.take(max + 1).read_to_end(&mut text).ok()?;
    (meta.is_file() && sound && text.len() as u64 <= max).then_some(text)
}
/// When this user's own process PID began, in ticks since boot; None when it is not alive.
pub fn process_start(pid: u64) -> Option<u64> {
    let folder = format!("/proc/{pid}");
    let stat = fs::read_to_string(format!("{folder}/stat")).ok()?;
    let mut fields = stat.rsplit_once(") ")?.1.split(' ');
    let alive = fields.next()? != "Z" && owned(&fs::metadata(folder).ok()?);
    alive.then(|| fields.nth(18)?.parse().ok())?
}
/// Whether somebody looks at the terminal desktop whose panel this process is. None when anything about the answer
/// of its tmux BINARY is not about exactly this process, or it takes longer than LIMIT.
pub fn attached(halt: &Halt, binary: &str, limit: Duration) -> Option<bool> {
    let ambient = std::env::var("TMUX").ok()?;
    let mut ambient = ambient.rsplitn(3, ',').skip(1);
    let (server, socket) = (ambient.next()?, ambient.next()?);
    let pane = std::env::var("TMUX_PANE").ok()?;
    let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !number(server) || !pane.strip_prefix('%').is_some_and(number) {
        return None;
    }
    let path = Path::new(socket);
    let node = fs::symlink_metadata(path).ok()?;
    let folder = fs::symlink_metadata(path.parent()?).ok()?;
    let terminal = File::from(io::stdin().as_fd().try_clone_to_owned().ok()?);
    let terminal = terminal.metadata().ok()?;
    if fs::canonicalize(path).ok()? != path
        || !node.file_type().is_socket()
        || !owned(&node)
        || !private(&folder)
        || !terminal.file_type().is_char_device()
    {
        return None;
    }
    let format = "#{socket_path}|#{pid}|#{pane_id}|#{pane_pid}|#{pane_tty}|#{session_attached}|#{@mios-desktop-panel}";
    let mut ask = Command::new(binary);
    ask.args(["-S", socket, "display-message", "-p", "-t", &pane, format]);
    let (0, answer) = halt.output(&mut ask, "", limit)? else {
        return None;
    };
    let fields: Vec<_> = answer.trim_end_matches('\n').split('|').collect();
    let [socket_path, pid, pane_id, pane_pid, tty, clients, "1"] = fields[..] else {
        return None;
    };
    let own = std::process::id().to_string();
    let tty = fs::metadata(tty).ok()?;
    let same = [socket_path, pid, pane_id, pane_pid] == [socket, server, &pane, &own]
        && file_id(&tty) == file_id(&terminal)
        && tty.rdev() == terminal.rdev();
    let clients = clients.parse::<u32>().ok()?;
    same.then_some(clients > 0)
}
/// Options that create a file only this user can open.
pub fn private_file() -> fs::OpenOptions {
    let mut options = File::options();
    options.write(true).mode(0o600);
    options
}
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)
}

/// The names this PC's MiOS installation was bound to; only Windows has them.
pub fn binding() -> serde_json::Value {
    serde_json::Value::Null
}
/// Makes the terminal standard input again after a request was read from it: the keyboard, and every client
/// started from here, must not read the spent pipe.
pub fn terminal_stdin() -> io::Result<()> {
    Ok(rustix::stdio::dup2_stdin(File::open("/dev/tty")?)?)
}
/// Ctrl-C belongs to the client on the terminal, never to this waiting process. An ignored signal is the only
/// disposition that needs no handler here and it survives exec, so start over with it set; clients get it back.
pub fn hold_interrupt(args: &[String]) {
    let held = fs::read_to_string("/proc/self/status").is_ok_and(|status| {
        status
            .lines()
            .find_map(|l| u64::from_str_radix(l.strip_prefix("SigIgn:")?.trim(), 16).ok())
            .is_some_and(|mask| mask & 2 != 0)
    });
    if let (false, Ok(exe)) = (held, std::env::current_exe()) {
        // Only returns when it failed; then this process goes on without the protection.
        let _ = Command::new(ENV)
            .arg("--ignore-signal=INT")
            .arg(exe)
            .args(["run", "mios-mon"])
            .args(args)
            .exec();
    }
}
/// PROGRAM where the agents run: here.
pub fn in_guest(_: &Halt, program: &str) -> io::Result<Command> {
    Ok(Command::new(program))
}
/// The command that prints the --monitor-request document.
pub fn monitor_request() -> io::Result<Command> {
    let mut command = Command::new(SERVER);
    command.arg("--monitor-request");
    Ok(command)
}
/// Runs PROGRAM's agent CLIENT as a head on this terminal.
pub fn run_client(client: &str, program: &str) -> io::Result<ExitStatus> {
    // env would report a missing program as an exit status.
    if fs::metadata(program)?.mode() & 0o111 == 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Command::new(ENV)
        .args(["--default-signal=INT", program, "agent", client])
        .env("MIOS_AGENT_ROLE", "head")
        .status()
}
/// The signal that ended a program.
pub fn signal(status: ExitStatus) -> Option<i32> {
    status.signal()
}

/// Busy and total processor ticks since boot.
pub fn cpu_times() -> Option<(f64, f64)> {
    ticks(fs::read_to_string("/proc/stat").ok()?.lines().next()?)
}
/// The same for each processor; empty when unknown.
pub fn cores() -> Vec<(f64, f64)> {
    let stat = fs::read_to_string("/proc/stat").unwrap_or_default();
    let cores = stat.lines().skip(1).take_while(|l| l.starts_with("cpu"));
    cores.filter_map(ticks).collect()
}
fn ticks(line: &str) -> Option<(f64, f64)> {
    // user nice system idle iowait irq softirq steal; the guest columns after them are already counted in user and nice.
    let ticks = line.split_whitespace().skip(1).take(8);
    let ticks = ticks.map(str::parse).collect::<Result<Vec<f64>, _>>();
    let ticks = ticks.ok().filter(|t| t.len() > 3)?;
    let total: f64 = ticks.iter().sum();
    Some((total - ticks.iter().skip(3).take(2).sum::<f64>(), total))
}
/// Used and total bytes of memory.
pub fn memory() -> Option<(f64, f64)> {
    used("MemTotal:", "MemAvailable:")
}
/// Used and total bytes of swap space.
pub fn swap() -> Option<(f64, f64)> {
    used("SwapTotal:", "SwapFree:")
}
fn used(total: &str, free: &str) -> Option<(f64, f64)> {
    let info = fs::read_to_string("/proc/meminfo").ok()?;
    let field = |name| {
        let line = info.lines().find_map(|l| l.strip_prefix(name))?;
        Some(line.split_whitespace().next()?.parse::<f64>().ok()? * 1024.0)
    };
    let total = field(total)?;
    Some((total - field(free)?, total))
}
/// Bytes sent and received by all interfaces since boot.
pub fn network() -> Option<(f64, f64)> {
    let table = fs::read_to_string("/proc/net/dev").ok()?;
    let rows = table.lines().skip(2).filter_map(|line| {
        let count: Vec<_> = line.rsplit_once(':')?.1.split_whitespace().collect();
        Some((
            count.get(8)?.parse::<f64>().ok()?,
            count.first()?.parse::<f64>().ok()?,
        ))
    });
    Some(rows.fold((0.0, 0.0), |sum, row| (sum.0 + row.0, sum.1 + row.1)))
}
/// Used bytes and those a user can use at all, of the file system that holds PATH.
pub fn disk(path: &str) -> Option<(f64, f64)> {
    let fs = rustix::fs::statvfs(path).ok()?;
    let bytes = |blocks: u64| blocks as f64 * fs.f_frsize as f64;
    let used = bytes(fs.f_blocks - fs.f_bfree);
    Some((used, used + bytes(fs.f_bavail)))
}
pub fn uptime() -> Option<Duration> {
    let up = fs::read_to_string("/proc/uptime").ok()?;
    Duration::try_from_secs_f64(up.split_whitespace().next()?.parse().ok()?).ok()
}
/// Mean number of runnable tasks over the last 1, 5 and 15 minutes.
pub fn load_average() -> Option<[f64; 3]> {
    let load = fs::read_to_string("/proc/loadavg").ok()?;
    let mut load = load.split_whitespace().map(|n| n.parse().ok());
    Some([load.next()??, load.next()??, load.next()??])
}
/// Name and version of the operating system.
pub fn os_name() -> Option<String> {
    let release = fs::read_to_string("/etc/os-release").ok()?;
    let mut lines = release.lines();
    let name = lines.find_map(|l| l.strip_prefix("PRETTY_NAME="))?;
    Some(name.trim().trim_matches('"').to_owned())
}
pub fn cpu_model() -> Option<String> {
    let info = fs::read_to_string("/proc/cpuinfo").ok()?;
    let line = info.lines().find(|l| l.starts_with("model name"))?;
    Some(line.split_once(':')?.1.trim().to_owned())
}
pub fn hostname() -> String {
    kernel("hostname")
}
pub fn kernel_release() -> String {
    kernel("osrelease")
}
fn kernel(name: &str) -> String {
    let text = fs::read_to_string(Path::new("/proc/sys/kernel").join(name));
    text.unwrap_or_default().trim().to_owned()
}
/// Whether a WSL distro runs.
pub fn wsl(_: &Halt) -> bool {
    kernel_release().to_lowercase().contains("microsoft")
}
/// Where the settings and assets live when that is not the root directory.
pub fn root() -> Option<std::path::PathBuf> {
    None
}
/// Local TCP ports that listen; None when that cannot be told.
pub fn tcp_listeners() -> Option<HashSet<u16>> {
    ports(["/proc/net/tcp", "/proc/net/tcp6"], "0A")
}
/// Local UDP ports in use; None when that cannot be told.
pub fn udp_ports() -> Option<HashSet<u16>> {
    ports(["/proc/net/udp", "/proc/net/udp6"], "07")
}
/// Local ports of the socket tables PATHS in the given state.
fn ports(paths: [&str; 2], state: &str) -> Option<HashSet<u16>> {
    let port = |line: &str| {
        let fields: Vec<_> = line.split_whitespace().take(4).collect();
        let hex = fields.get(1)?.rsplit_once(':')?.1;
        (fields.get(3) == Some(&state)).then(|| u16::from_str_radix(hex, 16).ok())?
    };
    // A kernel without IPv6 has only the first table.
    let tables = paths.iter().filter_map(|p| fs::read_to_string(p).ok());
    tables
        .map(|t| t.lines().skip(1).filter_map(port).collect::<HashSet<_>>())
        .reduce(|all, more| &all | &more)
}
/// Percent of the last 10 seconds in which some task waited for a processor.
pub fn cpu_pressure() -> Option<f64> {
    let psi = fs::read_to_string("/proc/pressure/cpu").ok()?;
    let some = psi.lines().find_map(|l| l.strip_prefix("some avg10="))?;
    some.split(' ').next()?.parse().ok()
}
/// Whether an interface other than the loopback one is up; None when that cannot be told.
pub fn network_up() -> Option<bool> {
    let found = fs::read_dir("/sys/class/net").ok()?.flatten();
    let mut links = found.filter(|e| e.file_name() != "lo").peekable();
    if links.peek().is_none() {
        return Some(false);
    }
    let states = links.filter_map(|e| fs::read_to_string(e.path().join("operstate")).ok());
    states.map(|s| s.trim() == "up").reduce(|any, up| any || up)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn host_facts_are_plausible() {
        let (busy, total) = cpu_times().unwrap();
        assert!(busy > 0.0 && busy < total);
        assert!(!cores().is_empty() && cpu_model().is_none_or(|p| !p.is_empty()));
        let pairs = [memory(), swap(), disk("/")];
        for (used, total) in pairs.map(Option::unwrap) {
            assert!((0.0..=total).contains(&used));
        }
        assert!(load_average().unwrap()[0] >= 0.0 && network().is_some());
        for bad in ["", "cpu", "cpu 1 2 3", "cpu 1 x 3 4"] {
            assert_eq!(ticks(bad), None, "{bad}");
        }
        assert_eq!(ticks("cpu0 1 2 3 4 5 6 7 8 9 9"), Some((27.0, 36.0)));
    }

    #[test]
    fn only_own_private_files_and_live_processes_count() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        for (name, mode) in [("own", 0o600), ("open", 0o640), ("odd", 0o400)] {
            private_file()
                .create(true)
                .open(at(name))
                .unwrap()
                .write_all(b"text")
                .unwrap();
            fs::set_permissions(at(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        std::os::unix::fs::symlink("own", at("link")).unwrap();
        for (name, max, sound) in [
            ("own", 4, true),
            ("own", 3, false),
            ("open", 4, false),
            ("odd", 4, false),
            ("link", 4, false),
            ("none", 4, false),
            (".", 4, false),
        ] {
            let found = manifest(&at(name), max);
            assert_eq!(found, sound.then(|| b"text".to_vec()), "{name} {max}");
        }
        assert!(process_start(std::process::id().into()).is_some_and(|start| start > 0));
        assert_eq!(process_start(u64::from(u32::MAX)), None);
    }

    #[test]
    fn socket_tables_give_ports_or_nothing() {
        let table = tempfile::NamedTempFile::new().unwrap();
        fs::write(
            &table,
            "header\n1: 00000000:21CA 00000000:0000 07\n2: 0:0050 0:0 0A\nbroken\n",
        )
        .unwrap();
        let path = table.path().to_str().unwrap();
        for (paths, state, found) in [
            ([path, "/nonexistent"], "07", Some(vec![8650])),
            (["/nonexistent", path], "0A", Some(vec![80])),
            ([path, path], "01", Some(vec![])),
            (["/nonexistent"; 2], "0A", None),
        ] {
            let got = ports(paths, state).map(|p| p.into_iter().collect::<Vec<_>>());
            assert_eq!(got, found, "{paths:?} {state}");
        }
    }
}
