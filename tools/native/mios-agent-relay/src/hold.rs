// AI-hint: The waiting half of an agent launch. The Python launcher prepares a launch, then execs this process in its place (same PID, so pane and receipt witnesses stay valid), which starts the child, waits, records the exit and releases the worker's relay identity. Replaces a 100 MB interpreter that only blocked in wait().
// AI-related: usr/libexec/mios/mios-mcp-server, tools/native/mios-agent-relay/src/front/mod.rs, tools/native/mios-agent-relay/src/main.rs
// AI-functions: main, hold, settle_worker, wait_code
//! Plan (JSON, read once from an inherited descriptor, never argv or environment, because it can carry a relay token):
//! `argv` child command; `input` optional text for its stdin; `on_success` optional argv to exec when it exits 0;
//! `after` best-effort argv rows run once it exits; `worker` optional {root, launch_id, agent_id, token, relay_state, config}.
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::fd::FromRawFd,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{atomic::AtomicBool, Arc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Printed by `--hold-version`. A launcher only hands over to a relay that answers it.
const PROTOCOL: &str = "1";
const PLAN_LIMIT: u64 = 8 * 1024 * 1024;
const RECEIPT_LIMIT: u64 = 262_144;
const LOCK_WAIT: Duration = Duration::from_secs(30);
const AFTER_WAIT: Duration = Duration::from_secs(3);

type Outcome<T> = Result<T, String>;

pub fn main(args: &[String]) -> ! {
    if args[1] == "--hold-version" {
        println!("{PROTOCOL}");
        std::process::exit(0);
    }
    let code = match read_plan(args.get(2)).and_then(|plan| hold(&plan)) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("[mios-hold] {error}");
            2
        }
    };
    std::process::exit(code);
}

fn read_plan(descriptor: Option<&String>) -> Outcome<Value> {
    let fd: i32 = descriptor
        .and_then(|v| v.parse().ok())
        .filter(|fd| *fd > 2)
        .ok_or("usage: mios-agent-relay --hold DESCRIPTOR")?;
    let mut raw = String::new();
    // SAFETY: the launcher opened this descriptor for this process alone and nothing else here owns it.
    // Dropping it matters: an inherited copy would show the child the relay token.
    let plan = unsafe { File::from_raw_fd(fd) };
    plan.take(PLAN_LIMIT)
        .read_to_string(&mut raw)
        .map_err(|e| format!("plan descriptor: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("plan: {e}"))
}

fn argv(value: &Value) -> Outcome<Vec<String>> {
    let rows: Option<Vec<String>> = value
        .as_array()
        .map(|rows| rows.iter().map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default();
    rows.filter(|r| !r.is_empty())
        .ok_or_else(|| "plan: a command must be a list of strings".into())
}

/// The status a Python launcher reported for this child: its code, or 256 - N for signal N.
fn wait_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 256 - status.signal().unwrap_or(1))
}

pub(crate) fn hold(plan: &Value) -> Outcome<i32> {
    let command = argv(&plan["argv"])?;
    // Ctrl-C and Ctrl-\ belong to the child in the foreground. Handlers, unlike
    // an ignored signal, reset to the default in the child when it execs.
    let seen = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGQUIT] {
        signal_hook::flag::register(signal, seen.clone()).map_err(|e| e.to_string())?;
    }
    let input = plan["input"].as_str();
    let mut child = Command::new(&command[0]);
    child.args(&command[1..]);
    if input.is_some() {
        child.stdin(Stdio::piped());
    }
    let result = child.spawn().and_then(|mut child| {
        if let (Some(text), Some(mut pipe)) = (input, child.stdin.take()) {
            // A child that exits early reports through its status, not through this pipe.
            let _ = pipe.write_all(text.as_bytes());
        }
        child.wait()
    });
    for row in plan["after"].as_array().into_iter().flatten() {
        if let Ok(row) = argv(row) {
            run_briefly(&row);
        }
    }
    let code = match &result {
        Ok(status) => wait_code(*status),
        Err(error) => {
            eprintln!("[mios-hold] {}: {error}", command[0]);
            2
        }
    };
    if plan["worker"].is_object() {
        settle_worker(&plan["worker"], result.is_ok().then_some(code));
    }
    if code == 0 && plan["on_success"].is_array() {
        let next = argv(&plan["on_success"])?;
        let error = Command::new(&next[0]).args(&next[1..]).exec();
        return Err(format!("{}: {error}", next[0]));
    }
    Ok(code)
}

fn run_briefly(command: &[String]) {
    let Ok(mut child) = Command::new(&command[0])
        .args(&command[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let end = Instant::now() + AFTER_WAIT;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Record the exit, then give back the relay identity this launch registered.
/// Each step is attempted even when an earlier one fails.
fn settle_worker(worker: &Value, code: Option<i32>) {
    let ledger = match Ledger::open(worker) {
        Ok(ledger) => ledger,
        Err(error) => {
            eprintln!("[mios-worker] {error}");
            return;
        }
    };
    let (allowed, fields): (&[&str], Value) = match code {
        Some(code) => (
            &["bootstrap_registered", "cli_started"],
            json!({"state":"exited","exit_code":code}),
        ),
        None => (
            &["bootstrapping", "bootstrap_registered", "cli_started"],
            json!({"state":"outcome_unknown","blocker":"worker_startup_unverified"}),
        ),
    };
    if let Err(error) = ledger.update(allowed, &fields) {
        eprintln!("[mios-worker] {error}");
    }
    let request = json!({"action":"unregister","agent_id":worker["agent_id"],"token":worker["token"],
        "config":worker["config"]});
    if let Some(state) = worker["relay_state"].as_str() {
        let _ = crate::run(Path::new(state), &request);
    }
    // A resumable chat keeps its lease for the same worker, unless a handoff file already holds it.
    let resumable = ledger
        .read()
        .ok()
        .flatten()
        .is_some_and(|row| truthy(&row["resume_chat"]));
    if !resumable
        || ledger
            .root
            .join(format!("{}.handoff", ledger.launch_id))
            .exists()
    {
        let _ = fs::remove_file(ledger.root.join(format!("{}.lease", ledger.launch_id)));
    }
}

fn truthy(value: &Value) -> bool {
    value.as_bool().unwrap_or(false) || value.as_str().is_some_and(|s| !s.is_empty())
}

/// The UID-private launch receipts of mios_worker_launch.Ledger: same lock, same checks, same atomic replace.
struct Ledger {
    root: PathBuf,
    launch_id: String,
    uid: u32,
}

impl Ledger {
    fn open(worker: &Value) -> Outcome<Self> {
        let root = PathBuf::from(worker["root"].as_str().unwrap_or_default());
        let launch_id = worker["launch_id"].as_str().unwrap_or_default().to_owned();
        if launch_id.len() != 64
            || !launch_id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("invalid_launch_id".into());
        }
        let uid = fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid();
        let info = fs::symlink_metadata(&root).map_err(|_| "unsafe_state_directory")?;
        if !root.is_absolute() || !info.is_dir() || info.uid() != uid || info.mode() & 0o077 != 0 {
            return Err("unsafe_state_directory".into());
        }
        Ok(Self {
            root,
            launch_id,
            uid,
        })
    }

    fn private(&self, file: &File) -> bool {
        file.metadata()
            .is_ok_and(|m| m.is_file() && m.uid() == self.uid && m.mode() & 0o077 == 0)
    }

    fn lock(&self) -> Outcome<File> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.root.join(".lock"))
            .map_err(|_| "unsafe_receipt_lock")?;
        if !self.private(&file) {
            return Err("unsafe_receipt_lock".into());
        }
        let end = Instant::now() + LOCK_WAIT;
        while file.try_lock().is_err() {
            if Instant::now() >= end {
                return Err("receipt_store_busy".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(file)
    }

    fn path(&self) -> PathBuf {
        self.root.join(format!("{}.json", self.launch_id))
    }

    fn read(&self) -> Outcome<Option<Value>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.path())
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("unsafe_receipt".into()),
        };
        if !self.private(&file) || file.metadata().map_or(true, |m| m.len() > RECEIPT_LIMIT) {
            return Err("unsafe_receipt".into());
        }
        let row: Value = serde_json::from_reader(file).map_err(|_| "invalid_receipt")?;
        if row["launch_id"] != self.launch_id.as_str() {
            return Err("invalid_receipt".into());
        }
        Ok(Some(row))
    }

    fn update(&self, allowed: &[&str], fields: &Value) -> Outcome<()> {
        let _lock = self.lock()?;
        let mut row = self.read()?.ok_or("receipt_not_found")?;
        if !row["state"]
            .as_str()
            .is_some_and(|state| allowed.contains(&state))
        {
            return Ok(());
        }
        for (key, value) in fields.as_object().into_iter().flatten() {
            row[key] = value.clone();
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| e.to_string())?;
        row["updated"] = json!(now.as_nanos() as u64);
        self.write(&row).map_err(|e| format!("receipt write: {e}"))
    }

    fn write(&self, row: &Value) -> std::io::Result<()> {
        let mut temporary = tempfile::Builder::new()
            .prefix(".receipt-")
            .tempfile_in(&self.root)?;
        writeln!(temporary, "{row}")?;
        temporary.as_file().sync_all()?;
        temporary.persist(self.path())?;
        File::open(&self.root)?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;

    const LAUNCH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn store(state: &str, extra: Value) -> (tempfile::TempDir, Value) {
        let parent = tempfile::tempdir().unwrap();
        let root = parent
            .path()
            .canonicalize()
            .unwrap()
            .join("worker-launches");
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let mut row = json!({"launch_id":LAUNCH,"state":state,"worker_id":"w1","caption":"é"});
        for (key, value) in extra.as_object().unwrap() {
            row[key] = value.clone();
        }
        let worker = json!({"root":root,"launch_id":LAUNCH,"agent_id":"w1","token":"t".repeat(64),
            "relay_state":parent.path().join("relay"),"config":{}});
        Ledger::open(&worker).unwrap().write(&row).unwrap();
        fs::write(root.join(format!("{LAUNCH}.lease")), "x").unwrap();
        (parent, worker)
    }

    fn row(worker: &Value) -> Value {
        Ledger::open(worker).unwrap().read().unwrap().unwrap()
    }

    fn lease(worker: &Value) -> bool {
        Path::new(worker["root"].as_str().unwrap())
            .join(format!("{LAUNCH}.lease"))
            .exists()
    }

    fn shell(script: &str) -> Value {
        json!(["/bin/sh", "-c", script])
    }

    #[test]
    fn records_the_exit_and_drops_the_lease() {
        let (_keep, worker) = store("cli_started", json!({}));
        assert_eq!(
            hold(&json!({"argv":shell("exit 7"),"worker":worker})).unwrap(),
            7
        );
        let row = row(&worker);
        assert_eq!(
            (&row["state"], &row["exit_code"]),
            (&json!("exited"), &json!(7))
        );
        assert_eq!(row["caption"], "é");
        assert!(row["updated"].as_u64().unwrap() > 0);
        assert!(!lease(&worker));
    }

    #[test]
    fn a_signalled_child_keeps_the_python_status() {
        assert_eq!(hold(&json!({"argv":shell("kill -TERM $$")})).unwrap(), 241);
    }

    #[test]
    fn a_blocked_receipt_is_not_overwritten() {
        let (_keep, worker) = store("blocked", json!({"blocker":"folder_trust_x"}));
        hold(&json!({"argv":shell("exit 2"),"worker":worker})).unwrap();
        assert_eq!(row(&worker)["state"], "blocked");
    }

    #[test]
    fn a_resumable_chat_keeps_its_lease_until_a_handoff_holds_it() {
        let (_keep, worker) = store("cli_started", json!({"resume_chat":"thread"}));
        hold(&json!({"argv":shell("exit 0"),"worker":worker})).unwrap();
        assert!(lease(&worker));
        fs::write(
            Path::new(worker["root"].as_str().unwrap()).join(format!("{LAUNCH}.handoff")),
            "x",
        )
        .unwrap();
        hold(&json!({"argv":shell("exit 0"),"worker":worker})).unwrap();
        assert!(!lease(&worker));
    }

    #[test]
    fn a_child_that_cannot_start_is_an_unknown_outcome() {
        let (_keep, worker) = store("bootstrap_registered", json!({}));
        assert_eq!(
            hold(&json!({"argv":["/nonexistent/cli"],"worker":worker})).unwrap(),
            2
        );
        assert_eq!(row(&worker)["blocker"], "worker_startup_unverified");
        assert!(!lease(&worker));
    }

    #[test]
    fn a_receipt_readable_by_others_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let (_keep, worker) = store("cli_started", json!({}));
        let ledger = Ledger::open(&worker).unwrap();
        fs::set_permissions(ledger.path(), fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(ledger.read().unwrap_err(), "unsafe_receipt");
        assert_eq!(
            ledger
                .update(&["cli_started"], &json!({"state":"exited"}))
                .unwrap_err(),
            "unsafe_receipt"
        );
    }

    #[test]
    fn input_reaches_the_child_and_after_rows_run() {
        let dir = tempfile::tempdir().unwrap();
        let (got, ran) = (dir.path().join("got"), dir.path().join("ran"));
        let plan = json!({"argv":shell(&format!("(ls -l /proc/$$/fd | grep -c hold-kept; cat) > {}", got.display())),"input":"request",
            "after":[["/nonexistent/tool"],["/bin/sh","-c",format!("echo yes > {}", ran.display())]]});
        // SAFETY: the name is a C string; without MFD_CLOEXEC a child would inherit the descriptor.
        let fd = unsafe { libc::memfd_create(c"mios-hold-kept".as_ptr(), 0) };
        fs::write(format!("/proc/self/fd/{fd}"), plan.to_string()).unwrap();
        let plan = read_plan(Some(&fd.to_string())).unwrap();
        assert_eq!(hold(&plan).unwrap(), 0);
        assert_eq!(fs::read_to_string(got).unwrap(), "0\nrequest");
        assert_eq!(fs::read_to_string(ran).unwrap(), "yes\n");
    }

    #[test]
    fn malformed_commands_are_refused_before_anything_runs() {
        for bad in [json!([]), json!("ls"), json!(["ls", 1]), json!(null)] {
            assert!(hold(&json!({"argv":bad})).is_err());
        }
    }
}
