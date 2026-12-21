// AI-hint: Creates, shares and reports Linux core-scheduling cookies (PR_SCHED_CORE) that keep untrusted processes off a trusted SMT sibling.
// AI-related: automation/24-cpu-affinity.sh, tests/test-core-sched.sh, usr/lib/systemd/system/subagent.slice
use crate::support::{quiet_pipe, Outcome};
use std::{
    collections::BTreeMap,
    fs,
    io::Error,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

pub const TOOLS: &[crate::Tool] = &[("mios-core-sched", main)];

const PROG: &str = "mios-core-sched";
const COOKIE_ENV: &str = "MIOS_CORE_SCHED_COOKIE";
const PIDTYPES: &[&str] = &["pid", "tgid", "pgid"];
const SCOPES: &[&str] = &["thread", "group", "thread-group", "pgrp", "process-group"];

const HELP: &str = "\
usage: mios-core-sched [-h]
                       {exec,tag-pid,tag-cgroup,status,create,get,share,verify-smt} ...

MiOS Linux Core Scheduling (PR_SCHED_CORE) cookie manager and SMT isolator.

positional arguments:
  {exec,tag-pid,tag-cgroup,status,create,get,share,verify-smt}
                        Available subcommands
    exec                Run a command inside an isolated core scheduling
                        cookie.
    tag-pid             Assign or share a core scheduling cookie with a
                        running PID.
    tag-cgroup          Tag all processes in a cgroup / slice with a shared
                        cookie.
    status              Query Core Scheduling support, SMT state, and task
                        cookies.
    create              Create a unique Core Scheduling cookie.
    get                 Get Core Scheduling cookie for process.
    share               Share Core Scheduling cookie between processes.
    verify-smt          Verify SMT throughput is preserved and nosmt is
                        absent.

options:
  -h, --help            show this help message and exit
";

/// Each subcommand and its help. The usage line is also what `parse` accepts: a bare word is required.
const SUBCOMMANDS: &[(&str, &str)] = &[
    (
        "exec",
        "\
usage: mios-core-sched exec [-h] [--cookie-name COOKIE_NAME]
                            [--pidtype {pid,tgid,pgid}] [--strict]
                            ...

positional arguments:
  cmd                   Command and arguments to execute.

options:
  -h, --help            show this help message and exit
  --cookie-name COOKIE_NAME
                        Human-readable label for tracking.
  --pidtype {pid,tgid,pgid}
                        Scope of the cookie (default: tgid).
  --strict              Fail if core scheduling is unsupported rather than
                        falling back.
",
    ),
    (
        "tag-pid",
        "\
usage: mios-core-sched tag-pid [-h] [--cookie-from COOKIE_FROM]
                               [--cookie-to COOKIE_TO]
                               [--pidtype {pid,tgid,pgid}] [--strict]
                               pid

positional arguments:
  pid                   Target process ID.

options:
  -h, --help            show this help message and exit
  --cookie-from COOKIE_FROM
                        Share cookie from this existing PID.
  --cookie-to COOKIE_TO
                        Share calling process's cookie to this PID.
  --pidtype {pid,tgid,pgid}
                        Scope of the cookie (default: tgid).
  --strict              Fail if core scheduling is unsupported.
",
    ),
    (
        "tag-cgroup",
        "\
usage: mios-core-sched tag-cgroup [-h] [--strict] cgroup

positional arguments:
  cgroup      Cgroup directory path or slice name (e.g. subagent.slice).

options:
  -h, --help  show this help message and exit
  --strict    Fail if core scheduling is unsupported.
",
    ),
    (
        "status",
        "\
usage: mios-core-sched status [-h] [--pid PID] [--json]

options:
  -h, --help  show this help message and exit
  --pid PID   Query cookie for specific PID (default: self).
  --json      Output status in JSON format.
",
    ),
    (
        "create",
        "\
usage: mios-core-sched create [-h] [--pid PID]
                              [--scope {thread,group,thread-group,pgrp,process-group}]

options:
  -h, --help            show this help message and exit
  --pid PID             Target PID (default: self).
  --scope {thread,group,thread-group,pgrp,process-group}
                        Scheduling scope.
",
    ),
    (
        "get",
        "\
usage: mios-core-sched get [-h] [--pid PID]
                           [--scope {thread,group,thread-group,pgrp,process-group}]

options:
  -h, --help            show this help message and exit
  --pid PID             Target PID (default: self).
  --scope {thread,group,thread-group,pgrp,process-group}
                        Scheduling scope.
",
    ),
    (
        "share",
        "\
usage: mios-core-sched share [-h] --src SRC --dst DST
                             [--scope {thread,group,thread-group,pgrp,process-group}]

options:
  -h, --help            show this help message and exit
  --src SRC             Source PID.
  --dst DST             Destination PID.
  --scope {thread,group,thread-group,pgrp,process-group}
                        Scheduling scope.
",
    ),
    (
        "verify-smt",
        "\
usage: mios-core-sched verify-smt [-h]

options:
  -h, --help  show this help message and exit
",
    ),
];

#[derive(Debug, Default)]
struct Args {
    values: Vec<(&'static str, String)>,
    unknown: Vec<String>,
    /// For `exec`: everything from the first word that is not an option.
    command: Vec<String>,
}

impl Args {
    fn get(&self, name: &str) -> Option<&str> {
        let row = self.values.iter().rev().find(|row| row.0 == name)?;
        Some(&row.1)
    }
    fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
    fn int(&self, name: &str) -> Option<i64> {
        self.get(name)?.trim().parse().ok()
    }
    fn pidtype(&self) -> u64 {
        match self.get("--pidtype").or(self.get("--scope")) {
            Some("pid" | "thread") => 0,
            Some("pgid" | "pgrp" | "process-group") => 2,
            _ => 1,
        }
    }
}

/// What argparse answers instead of running: help on stdout or a usage error.
#[derive(Debug)]
enum Stop {
    Help,
    Usage(String),
}

/// A negative number is a value. So is a word with a space, unless it is `--known=some text`.
fn is_option(arg: &str, known: &[&str]) -> bool {
    let number = arg.bytes().skip(1).all(|b| b.is_ascii_digit() || b == b'.');
    let named = arg
        .split_once('=')
        .is_some_and(|(flag, _)| known.contains(&flag));
    arg.len() > 1 && arg.starts_with('-') && !number && (named || !arg.contains(' '))
}

fn check(name: &str, value: &str) -> Result<(), Stop> {
    let allowed = match name {
        "--pidtype" => PIDTYPES,
        "--scope" => SCOPES,
        "--cookie-name" | "cgroup" => return Ok(()),
        _ if value.trim().parse::<i64>().is_ok() => return Ok(()),
        _ => return bad(name, &format!("invalid int value: '{value}'")),
    };
    if allowed.contains(&value) {
        return Ok(());
    }
    let allowed = allowed.join("', '");
    bad(
        name,
        &format!("invalid choice: '{value}' (choose from '{allowed}')"),
    )
}

fn bad<T>(name: &str, why: &str) -> Result<T, Stop> {
    Err(Stop::Usage(format!("argument {name}: {why}")))
}

fn parse(help: &'static str, args: &[String]) -> Result<Args, Stop> {
    let words = help
        .split("\n\n")
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .skip(3);
    let options: Vec<&str> = words
        .clone()
        .map(|word| word.trim_matches(['[', ']']))
        .filter(|word| word.starts_with("--"))
        .collect();
    let positional = words.clone().last().filter(|word| !word.ends_with(']'));
    let required = words.filter(|word| word.starts_with("--") || Some(*word) == positional);
    let mut parsed = Args::default();
    let mut rest = args.iter();
    let mut literal = false;
    while let Some(arg) = rest.next() {
        if arg == "--" && !literal {
            literal = true;
            continue;
        }
        if literal || !is_option(arg, &options) {
            match positional {
                Some("...") => {
                    parsed.command = std::iter::once(arg).chain(rest).cloned().collect();
                    break;
                }
                Some(name) if !parsed.has(name) => {
                    check(name, arg)?;
                    parsed.values.push((name, arg.clone()));
                }
                _ => parsed.unknown.push(arg.clone()),
            }
            continue;
        }
        let (flag, given) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, value)| (flag, Some(value)));
        if flag == "-h" || flag == "--help" {
            return Err(Stop::Help);
        }
        let Some(&name) = options.iter().find(|name| **name == flag) else {
            parsed.unknown.push(arg.clone());
            continue;
        };
        let switch = matches!(name, "--strict" | "--json");
        let value = match (switch, given) {
            (true, None) => String::new(),
            (true, Some(value)) => {
                return bad(name, &format!("ignored explicit argument '{value}'"))
            }
            (false, Some(value)) => value.to_owned(),
            (false, None) => match rest.as_slice().first() {
                Some(next) if !is_option(next, &options) => {
                    rest.next();
                    next.clone()
                }
                _ => return bad(name, "expected one argument"),
            },
        };
        if !switch {
            check(name, &value)?;
        }
        parsed.values.push((name, value));
    }
    let missing: Vec<&str> = required
        .filter(|name| *name != "..." && !parsed.has(name))
        .collect();
    if !missing.is_empty() {
        let missing = missing.join(", ");
        return Err(Stop::Usage(format!(
            "the following arguments are required: {missing}"
        )));
    }
    Ok(parsed)
}

fn usage_error(help: &str, prog: &str, why: &str) -> i32 {
    let usage = help.split("\n\n").next().unwrap_or_default();
    eprintln!("{usage}\n{prog}: error: {why}");
    2
}

/// Tests need no kernel support: a registry file stands in for the kernel's cookies.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Registry {
    cookies: BTreeMap<i64, u64>,
    next_id: u64,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            cookies: BTreeMap::new(),
            next_id: 1001,
        }
    }
}

impl Registry {
    fn load(path: &Path) -> Registry {
        fs::read(path)
            .ok()
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default()
    }
    fn save(&self, path: &Path) {
        if let (Some(parent), Ok(text)) = (path.parent(), serde_json::to_vec(self)) {
            let _ = fs::create_dir_all(parent).and_then(|()| fs::write(path, text));
        }
    }
    fn assign(&mut self, pid: i64) -> u64 {
        let cookie = self.next_id;
        self.next_id += 1;
        self.cookies.insert(pid, cookie);
        cookie
    }
}

fn own_pid() -> i64 {
    i64::from(std::process::id())
}

fn or_self(pid: i64) -> i64 {
    if pid == 0 {
        own_pid()
    } else {
        pid
    }
}

/// One PR_SCHED_CORE call; Err holds the errno.
fn sched_core(command: u64, pid: i64, pidtype: u64, cookie: Option<&mut u64>) -> Result<(), i32> {
    const PR_SCHED_CORE: i32 = 62;
    let out = cookie.map_or(std::ptr::null_mut(), |cookie| cookie as *mut u64);
    // SAFETY: the only pointer is null or a live, aligned u64 the kernel writes for GET.
    let status = unsafe { libc::prctl(PR_SCHED_CORE, command, pid as u64, pidtype, out) };
    if status == 0 {
        return Ok(());
    }
    Err(Error::last_os_error().raw_os_error().unwrap_or(0))
}
const GET: u64 = 0;
const CREATE: u64 = 1;
const SHARE_TO: u64 = 2;
const SHARE_FROM: u64 = 3;

enum Backend {
    Kernel,
    Mock(PathBuf),
    Unsupported,
}

impl Backend {
    fn from_env() -> Backend {
        let on = |name| std::env::var(name).is_ok_and(|value| value == "1");
        if on("MIOS_CORE_SCHED_FORCE_UNSUPPORTED") {
            return Backend::Unsupported;
        }
        if !on("MIOS_CORE_SCHED_MOCK") {
            return Backend::Kernel;
        }
        Backend::Mock(std::env::var_os("MIOS_MOCK_COOKIE_FILE").map_or_else(
            || std::env::temp_dir().join("mios_mock_core_sched.json"),
            PathBuf::from,
        ))
    }

    fn supported(&self) -> (bool, String) {
        match self {
            Backend::Unsupported => (
                false,
                "Forced unsupported via MIOS_CORE_SCHED_FORCE_UNSUPPORTED=1".into(),
            ),
            Backend::Mock(_) => (
                true,
                "Mock Linux Core Scheduling active (MIOS_CORE_SCHED_MOCK=1)".into(),
            ),
            Backend::Kernel => match sched_core(GET, 0, 0, Some(&mut 0)) {
                Ok(()) => (true, "CONFIG_SCHED_CORE supported by running kernel".into()),
                Err(errno @ (libc::ENOSYS | libc::EINVAL)) => (
                    false,
                    format!(
                        "Kernel does not support PR_SCHED_CORE (errno={errno}: {})",
                        strerror(errno)
                    ),
                ),
                Err(libc::EPERM) => (
                    true,
                    "CONFIG_SCHED_CORE supported (query restricted)".into(),
                ),
                Err(errno) => (
                    false,
                    format!("prctl check returned errno={errno} ({})", strerror(errno)),
                ),
            },
        }
    }

    fn get(&self, pid: i64, pidtype: u64) -> Result<u64, i32> {
        match self {
            Backend::Unsupported => Err(libc::ENOSYS),
            Backend::Mock(path) => {
                if let Some(cookie) = Registry::load(path).cookies.get(&or_self(pid)) {
                    return Ok(*cookie);
                }
                let inherited = std::env::var(COOKIE_ENV).unwrap_or_default();
                if inherited.is_empty() {
                    return Ok(0);
                }
                u64::from_str_radix(inherited.trim_start_matches("0x"), 16)
                    .map_err(|_| libc::EINVAL)
            }
            Backend::Kernel => {
                let mut cookie = 0;
                sched_core(GET, pid, pidtype, Some(&mut cookie)).map(|()| cookie)
            }
        }
    }

    /// CREATE and SHARE_TO act on `pid`; SHARE_FROM reads the cookie of `source`.
    /// The kernel's SHARE_FROM changes only the caller, so there `pid` counts in the mock alone.
    fn change(&self, command: u64, source: i64, pid: i64, pidtype: u64) -> Result<(), i32> {
        let path = match self {
            Backend::Unsupported => return Err(libc::ENOSYS),
            Backend::Kernel => {
                let subject = if command == SHARE_FROM { source } else { pid };
                return sched_core(command, subject, pidtype, None);
            }
            Backend::Mock(path) => path,
        };
        let mut registry = Registry::load(path);
        match command {
            CREATE => {
                let cookie = registry.assign(or_self(pid));
                std::env::set_var(COOKIE_ENV, format!("{cookie:#x}"));
            }
            SHARE_FROM => {
                let cookie = *registry.cookies.get(&source).ok_or(libc::ESRCH)?;
                registry.cookies.insert(or_self(pid), cookie);
            }
            _ => {
                let own = registry.cookies.get(&own_pid()).copied();
                let cookie = own.unwrap_or_else(|| registry.assign(own_pid()));
                registry.cookies.insert(pid, cookie);
            }
        }
        registry.save(path);
        Ok(())
    }

    fn create(&self, pid: i64, pidtype: u64) -> Result<(), i32> {
        self.change(CREATE, 0, pid, pidtype)
    }
}

fn strerror(errno: i32) -> String {
    let text = Error::from_raw_os_error(errno).to_string();
    let end = text.rfind(" (os error").unwrap_or(text.len());
    text[..end].to_owned()
}

fn os_error(error: &Error) -> String {
    error.raw_os_error().map_or_else(
        || error.to_string(),
        |errno| format!("[Errno {errno}] {}", strerror(errno)),
    )
}

#[derive(serde::Serialize)]
struct Status {
    supported: bool,
    support_reason: String,
    smt_control: String,
    smt_active: bool,
    physical_cores: usize,
    logical_cpus: usize,
    sibling_groups: Vec<String>,
    target_pid: i64,
    cookie: String,
    raw_cookie: u64,
}

/// CPUs in a kernel list such as `0-3,8`. musl's sysconf would count only this process's affinity mask.
fn cpu_count(list: &str) -> Option<usize> {
    list.split(',').try_fold(0, |total: usize, part| {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (first.parse::<usize>().ok()?, last.parse::<usize>().ok()?);
        total.checked_add(last.checked_sub(first)?.checked_add(1)?)
    })
}

fn status(backend: &Backend, pid: i64, cpus: &Path) -> Status {
    let read = |path: PathBuf| fs::read_to_string(path).map(|text| text.trim().to_owned());
    let logical_cpus = read(cpus.join("online"))
        .ok()
        .and_then(|list| cpu_count(&list))
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from));
    let mut dirs: Vec<_> = fs::read_dir(cpus)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.strip_prefix("cpu")
                .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
        .collect();
    dirs.sort();
    let mut sibling_groups: Vec<String> = Vec::new();
    for dir in dirs {
        match read(dir.join("topology/thread_siblings_list")) {
            Ok(group) if !group.is_empty() && !sibling_groups.contains(&group) => {
                sibling_groups.push(group);
            }
            _ => {}
        }
    }
    let (supported, support_reason) = backend.supported();
    let raw_cookie = backend.get(pid, 0).unwrap_or(0);
    Status {
        supported,
        support_reason,
        smt_control: read(cpus.join("smt/control")).unwrap_or_else(|_| "unknown".into()),
        smt_active: read(cpus.join("smt/active")).is_ok_and(|text| text == "1")
            || sibling_groups
                .iter()
                .any(|group| group.contains([',', '-'])),
        physical_cores: match sibling_groups.len() {
            0 => logical_cpus,
            groups => groups,
        },
        logical_cpus,
        sibling_groups,
        target_pid: pid,
        cookie: match raw_cookie {
            0 => "0 (default)".into(),
            cookie => format!("{cookie:#018x}"),
        },
        raw_cookie,
    }
}

fn show_status(status: &Status, json: bool) -> i32 {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(status).unwrap_or_default()
        );
        return 0;
    }
    let pick = |on, yes, no| if on { yes } else { no };
    println!("=== MiOS Linux Core Scheduling Status ===");
    println!(
        "Core Scheduling (PR_SCHED_CORE): {}",
        pick(status.supported, "ENABLED", "DISABLED")
    );
    println!("Status Note: {}", status.support_reason);
    println!("SMT Control: {}", status.smt_control);
    println!("SMT Active: {}", pick(status.smt_active, "YES", "NO"));
    println!(
        "Physical Cores: {}, Logical CPUs: {}",
        status.physical_cores, status.logical_cpus
    );
    if !status.sibling_groups.is_empty() {
        println!("SMT Sibling Groups: {}", status.sibling_groups.join(", "));
    }
    println!("Target PID: {}", status.target_pid);
    println!("Assigned Cookie: {}", status.cookie);
    0
}

/// Give every process in a cgroup one cookie; returns (tagged, errors).
fn tag_cgroup(backend: &Backend, cgroup: &str, strict: bool) -> (usize, usize) {
    let root = Path::new("/sys/fs/cgroup");
    let procs = [
        PathBuf::from(cgroup),
        root.join(cgroup),
        root.join(format!("{cgroup}.slice")),
        root.join("system.slice").join(cgroup),
    ]
    .into_iter()
    .find(|path| path.is_dir())
    .map(|path| path.join("cgroup.procs"))
    .filter(|path| path.is_file());
    let Some(procs) = procs else {
        eprintln!("{PROG}: cgroup path '{cgroup}' does not exist or has no cgroup.procs");
        return (0, 1);
    };
    let text = match fs::read_to_string(&procs) {
        Ok(text) => text,
        Err(error) => {
            eprintln!(
                "{PROG}: failed to read {}: {}",
                procs.display(),
                os_error(&error)
            );
            return (0, 1);
        }
    };
    let pids: Vec<i64> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.bytes().all(|b| b.is_ascii_digit()))
        .filter_map(|line| line.parse().ok())
        .collect();
    let Some((&first, others)) = pids.split_first() else {
        return (0, 0);
    };
    let (supported, reason) = backend.supported();
    if !supported {
        if strict {
            eprintln!("{PROG}: core scheduling unsupported ({reason})");
            return (0, pids.len());
        }
        eprintln!("{PROG}: WARNING: {reason}; cgroup tagging skipped");
        return (0, 0);
    }
    if let Err(errno) = backend.create(first, 1) {
        eprintln!("{PROG}: failed to create cookie for PID {first} (errno={errno})");
        return (0, 1);
    }
    let (mut tagged, mut errors) = (1, 0);
    for &pid in others {
        match backend.change(SHARE_FROM, first, pid, 1) {
            Ok(()) => tagged += 1,
            // The process ended while the list was being walked.
            Err(libc::ESRCH) => {}
            Err(_) => errors += 1,
        }
    }
    (tagged, errors)
}

/// A diagnostic on stderr, and the exit status that goes with it.
fn say(status: i32, text: String) -> i32 {
    eprintln!("{PROG}{text}");
    status
}

fn exec(backend: &Backend, args: &Args) -> i32 {
    let Some((program, rest)) = args.command.split_first() else {
        return say(2, format!(" exec: missing command to execute. Syntax: {PROG} exec [opts] -- <command> [args...]"));
    };
    let strict = args.has("--strict");
    let (supported, reason) = backend.supported();
    if !supported {
        if strict {
            return say(
                1,
                format!(" exec: ERROR: core scheduling is unsupported on this system ({reason})"),
            );
        }
        say(0, format!(": WARNING: Linux Core Scheduling (PR_SCHED_CORE) not supported ({reason}); continuing in fallback mode"));
    } else if let Err(errno) = backend.create(0, args.pidtype()) {
        if strict {
            return say(
                1,
                format!(" exec: ERROR: failed to create core scheduling cookie (errno={errno})"),
            );
        }
        say(0, format!(": WARNING: failed to create core scheduling cookie (errno={errno}); continuing in fallback mode"));
    }
    let error = os_error(&Command::new(program).args(rest).exec());
    say(
        127,
        format!(" exec: failed to execute '{program}': {error}"),
    )
}

fn tag_pid(backend: &Backend, args: &Args) -> i32 {
    let pid = args.int("pid").unwrap_or(0);
    let strict = args.has("--strict");
    if pid <= 0 {
        return say(1, format!(" tag-pid: invalid PID: {pid}"));
    }
    let exists = i32::try_from(pid).is_ok_and(|pid| {
        // SAFETY: signal 0 only checks that the process exists.
        let status = unsafe { libc::kill(pid, 0) };
        status == 0 || Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    });
    if !exists {
        return say(1, format!(" tag-pid: PID {pid} does not exist (ESRCH)"));
    }
    let (supported, reason) = backend.supported();
    if !supported {
        if strict {
            return say(
                1,
                format!(" tag-pid: ERROR: core scheduling unsupported ({reason})"),
            );
        }
        return say(0, format!(": WARNING: {reason}; tag-pid skipped"));
    }
    let asked = |name| args.int(name).filter(|pid| *pid != 0);
    let (command, source, action) = if let Some(source) = asked("--cookie-from") {
        (
            SHARE_FROM,
            source,
            format!("shared cookie from PID {source}"),
        )
    } else if asked("--cookie-to").is_some() {
        (SHARE_TO, 0, format!("shared caller cookie to PID {pid}"))
    } else {
        (CREATE, 0, "assigned new unique cookie".into())
    };
    match backend.change(command, source, pid, args.pidtype()) {
        Ok(()) => {
            println!("{PROG}: successfully {action} for PID {pid}");
            0
        }
        Err(libc::ESRCH) => say(
            1,
            " tag-pid: process vanished before tagging (ESRCH)".into(),
        ),
        Err(errno) if strict => {
            let why = strerror(errno);
            say(
                1,
                format!(" tag-pid: failed to tag PID {pid} (errno={errno}: {why})"),
            )
        }
        Err(errno) => say(
            0,
            format!(": WARNING: failed to tag PID {pid} (errno={errno})"),
        ),
    }
}

/// Whether any kernel command-line source turns SMT off. An unreadable source is an error.
fn nosmt(sources: &[&Path]) -> Outcome<bool> {
    let mut files = Vec::new();
    for source in sources {
        if source.is_file() {
            files.push(source.to_path_buf());
        }
        files.extend(
            fs::read_dir(source)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|e| e == "conf" || e == "toml")),
        );
    }
    for file in files {
        let text = fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        if text.windows(5).any(|word| word == b"nosmt") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn verify_smt() -> i32 {
    let sources = ["/proc/cmdline", "/etc/cmdline.d", "/usr/lib/bootc/kargs.d"].map(Path::new);
    match nosmt(&sources) {
        Ok(false) => {
            println!("{PROG} verify-smt: SMT verification passed: nosmt absent, full throughput preserved.");
            return 0;
        }
        Ok(true) => eprintln!("{PROG} verify-smt: ERROR: nosmt detected in kernel parameters! Violates SMT invariant."),
        Err(error) => eprintln!("{PROG} verify-smt: ERROR: cannot read kernel parameters: {error}"),
    }
    1
}

fn main(argv: &[String]) -> i32 {
    quiet_pipe();
    let Some((name, mut rest)) = argv.split_first() else {
        print!("{HELP}");
        return 1;
    };
    if name == "-h" || name == "--help" {
        print!("{HELP}");
        return 0;
    }
    if is_option(name, &[]) {
        return usage_error(HELP, PROG, &format!("unrecognized arguments: {name}"));
    }
    let Some(&(_, help)) = SUBCOMMANDS.iter().find(|row| row.0 == name) else {
        let names: Vec<_> = SUBCOMMANDS.iter().map(|row| row.0).collect();
        let why = format!(
            "argument subcommand: invalid choice: '{name}' (choose from '{}')",
            names.join("', '")
        );
        return usage_error(HELP, PROG, &why);
    };
    let split = rest.iter().position(|arg| arg == "--");
    let command = split.filter(|_| name == "exec").map(|at| {
        let command = rest[at + 1..].to_vec();
        rest = &rest[..at];
        command
    });
    let prog = format!("{PROG} {name}");
    let mut args = match parse(help, rest) {
        Ok(args) => args,
        Err(Stop::Help) => {
            print!("{}", help);
            return 0;
        }
        Err(Stop::Usage(why)) => return usage_error(help, &prog, &why),
    };
    if !args.unknown.is_empty() {
        let why = format!("unrecognized arguments: {}", args.unknown.join(" "));
        return match command {
            Some(_) => usage_error(help, &prog, &why),
            None => usage_error(HELP, PROG, &why),
        };
    }
    if let Some(command) = command {
        args.command = command;
    }
    let backend = &Backend::from_env();
    let pid = args.int("--pid");
    let pidtype = args.pidtype();
    let scope = args.get("--scope").unwrap_or("group");
    let failed = |what: &str, errno: i32| {
        eprintln!("{prog}: failed to {what} cookie (errno={errno})");
        1
    };
    match name.as_str() {
        "exec" => exec(backend, &args),
        "tag-pid" => tag_pid(backend, &args),
        "tag-cgroup" => {
            let (cgroup, strict) = (args.get("cgroup").unwrap_or_default(), args.has("--strict"));
            let (tagged, errors) = tag_cgroup(backend, cgroup, strict);
            if errors > 0 && strict {
                return 1;
            }
            println!(
                "{PROG}: cgroup '{cgroup}' processed: {tagged} processes tagged ({errors} errors)"
            );
            0
        }
        "status" => show_status(
            &status(
                backend,
                pid.unwrap_or_else(own_pid),
                Path::new("/sys/devices/system/cpu"),
            ),
            args.has("--json"),
        ),
        "create" => {
            let pid = pid.unwrap_or(0);
            if let Err(errno) = backend.create(pid, pidtype) {
                return failed("create", errno);
            }
            let cookie = backend.get(pid, pidtype).unwrap_or(0);
            println!("cookie={cookie:#018x} (pid={pid}, scope={scope})");
            0
        }
        "get" => {
            let pid = pid.unwrap_or(0);
            if !(0..900_000_000).contains(&pid) {
                eprintln!("{prog}: PID {pid} does not exist (ESRCH: No such process)");
                return 1;
            }
            match backend.get(pid, pidtype) {
                Ok(cookie) => println!("cookie={cookie:#018x} (pid={pid}, scope={scope})"),
                Err(errno) => return failed("get", errno),
            }
            0
        }
        "share" => {
            let [source, target] = ["--src", "--dst"].map(|name| args.int(name).unwrap_or(0));
            if let Err(errno) = backend.change(SHARE_FROM, source, target, pidtype) {
                return failed("share", errno);
            }
            let cookie = backend.get(target, pidtype).unwrap_or(0);
            println!("shared cookie={cookie:#018x} (src={source} -> dst={target}, scope={scope})");
            0
        }
        _ => verify_smt(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(name: &str, words: &str) -> Result<Args, String> {
        let help = SUBCOMMANDS.iter().find(|row| row.0 == name).unwrap().1;
        let words: Vec<String> = words.split_whitespace().map(str::to_owned).collect();
        parse(help, &words).map_err(|stop| match stop {
            Stop::Help => "help".into(),
            Stop::Usage(why) => why,
        })
    }

    #[test]
    fn arguments_are_read_as_argparse_reads_them() {
        let args = parse_words("exec", "--cookie-name x --strict echo --strict a").unwrap();
        assert!(args.has("--strict"));
        assert_eq!(args.command, ["echo", "--strict", "a"]);
        // A label with a space must not end the options and drop --strict.
        let help = SUBCOMMANDS[0].1;
        let words = ["--cookie-name=my label", "--strict", "echo", "a b"].map(str::to_owned);
        let args = parse(help, &words).unwrap();
        assert_eq!(args.get("--cookie-name"), Some("my label"));
        assert!(args.has("--strict"));
        assert_eq!(args.command, ["echo", "a b"]);
        let args = parse_words("tag-pid", "--pidtype=pgid -5").unwrap();
        assert_eq!((args.int("pid"), args.pidtype()), (Some(-5), 2));
        for (name, words, why) in [
            ("tag-pid", "", "the following arguments are required: pid"),
            ("tag-pid", "x", "argument pid: invalid int value: 'x'"),
            (
                "exec",
                "--cookie-name",
                "argument --cookie-name: expected one argument",
            ),
            (
                "exec",
                "--pidtype=bad",
                "argument --pidtype: invalid choice: 'bad' (choose from 'pid', 'tgid', 'pgid')",
            ),
            (
                "share",
                "--src 1",
                "the following arguments are required: --dst",
            ),
            ("status", "--pid 1 -h", "help"),
        ] {
            assert_eq!(parse_words(name, words).unwrap_err(), why);
        }
        assert_eq!(
            parse_words("status", "extra --bogus").unwrap().unknown,
            ["extra", "--bogus"]
        );
    }

    #[test]
    fn a_cgroup_shares_one_cookie_and_strict_counts_the_untagged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("made/registry.json");
        fs::write(dir.path().join("cgroup.procs"), "41\n42\n x\n\n43\n").unwrap();
        let cgroup = dir.path().to_str().unwrap();
        let mock = Backend::Mock(path.clone());
        assert_eq!(tag_cgroup(&mock, cgroup, true), (3, 0));
        for pid in [41, 42, 43] {
            assert_eq!(mock.get(pid, 1), Ok(1001));
        }
        assert_eq!(mock.change(SHARE_FROM, 99, 41, 1), Err(libc::ESRCH));
        assert_eq!(mock.change(SHARE_TO, 0, 44, 1), Ok(()));
        assert_eq!(mock.get(44, 1), Ok(1002));
        // The form the Python writes still loads.
        fs::write(&path, r#"{"cookies": {"41": 1018}, "next_id": 1019}"#).unwrap();
        assert_eq!(mock.get(41, 1), Ok(1018));

        assert_eq!(tag_cgroup(&Backend::Unsupported, cgroup, true), (0, 3));
        assert_eq!(tag_cgroup(&Backend::Unsupported, cgroup, false), (0, 0));
        assert_eq!(tag_cgroup(&mock, "/no/such/cgroup", true), (0, 1));
        fs::write(dir.path().join("cgroup.procs"), b"\xff\n").unwrap();
        assert_eq!(tag_cgroup(&mock, cgroup, false), (0, 1));
    }

    #[test]
    fn status_reads_the_sibling_groups() {
        let dir = tempfile::tempdir().unwrap();
        for (cpu, group) in [("cpu0", "0,2\n"), ("cpu1", "1,3\n"), ("cpu2", "0,2\n")] {
            let topology = dir.path().join(cpu).join("topology");
            fs::create_dir_all(&topology).unwrap();
            fs::write(topology.join("thread_siblings_list"), group).unwrap();
        }
        fs::write(dir.path().join("online"), "0-2,8\n").unwrap();
        assert_eq!(cpu_count("0"), Some(1));
        assert_eq!(cpu_count("3-1"), None);
        let found = status(&Backend::Unsupported, 7, dir.path());
        assert_eq!(
            serde_json::to_string_pretty(&found).unwrap(),
            r#"{
  "supported": false,
  "support_reason": "Forced unsupported via MIOS_CORE_SCHED_FORCE_UNSUPPORTED=1",
  "smt_control": "unknown",
  "smt_active": true,
  "physical_cores": 2,
  "logical_cpus": 4,
  "sibling_groups": [
    "0,2",
    "1,3"
  ],
  "target_pid": 7,
  "cookie": "0 (default)",
  "raw_cookie": 0
}"#
        );
    }

    #[test]
    fn nosmt_is_found_in_a_drop_in_and_an_unreadable_one_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "nosmt").unwrap();
        assert!(!nosmt(&[dir.path()]).unwrap());
        fs::write(dir.path().join("b.toml"), "kargs = [\"nosmt=force\"]").unwrap();
        assert!(nosmt(&[dir.path()]).unwrap());
        fs::remove_file(dir.path().join("b.toml")).unwrap();
        fs::create_dir(dir.path().join("c.conf")).unwrap();
        assert!(nosmt(&[dir.path()]).is_err());
    }
}
