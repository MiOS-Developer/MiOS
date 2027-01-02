// AI-hint: mios-apply: plans and runs the install stages of mios.toml [build.phases] on a running machine, and keeps a per-machine receipt of every stage.
// AI-related: usr/share/mios/mios.toml, installation/mios-install.sh, automation/build.sh, automation/55-native-build.sh
use crate::support::{at, quiet_pipe, Json, Outcome};
use regex::Regex;
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CString, OsString},
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const TOOLS: &[crate::Tool] = &[("mios-apply", main)];

const USAGE: &str = "usage: mios-apply [-h] (--list-stages | --apply | --mark-applied | --status)
                  [--resume] [--stage NAME]
";
const HELP: &str = "
mios-apply: install stages on a running machine.

  --apply                       every stage this machine takes; the run goes on after a failed stage
  --apply --resume              only those still missing, failed or held back
  --apply --stage NAME          exactly the named stages (repeatable)
  --mark-applied --stage NAME   record stages that an earlier install ran, without running them
  --status                      what this machine has and lacks
  --list-stages                 the stages this machine takes, in order

A stage that decides who can reach or log in to the machine (access = true in [build.phases]) runs once.
After that it runs only when it is named, whatever changed in the source since.

Mutation uses the installed /automation/mios-apply at the live / target. With MIOS_ROOT set to a source
checkout, --list-stages and --status look at that one; its stages cannot safely target another root.

Exit 3: a required stage failed, or --status found something missing. Any other failure: nothing to rely on.

An image build runs automation/build.sh instead.

options:
  -h, --help      show this help message and exit
  --list-stages
  --apply
  --mark-applied
  --status
  --resume
  --stage NAME
";
const ACTIONS: [&str; 4] = ["--list-stages", "--apply", "--mark-applied", "--status"];

const RUNNER: &str = "/automation/mios-apply";
const SSOT: &str = "usr/share/mios/mios.toml";
/// The later stages dispatch to the programs this one installs.
const FIRST: &str = "55-native-build.sh";
const INCOMPLETE: i32 = 3;
/// What a stage could change under /etc that decides whether the machine can still be reached.
const ACCESS: &str =
    "ssh pam.d authselect nsswitch.conf passwd group shadow gshadow subuid subgid \
     sudoers sudoers.d firewalld containers usbguard fapolicyd selinux/config systemd/resolved.conf.d NetworkManager/conf.d";

/// The signal that asked this run to end, or 0.
static STOP: AtomicI32 = AtomicI32::new(0);

extern "C" fn stop(signal: libc::c_int) {
    STOP.store(signal, Ordering::Relaxed);
}

/// The exit code of a run that a signal has asked to end.
fn stopped() -> Option<i32> {
    let signal = STOP.load(Ordering::Relaxed);
    (signal != 0).then_some(128 + signal)
}

/// The [build.phases].apply_class values each kind of machine takes.
fn classes(kind: &str) -> Option<&'static [&'static str]> {
    Some(match kind {
        "oci-bake" => &["universal", "bake-only", "dev-only", "boot-only"],
        "bootc-live" | "fhs-host" => &["universal", "boot-only"],
        "wsl-dev" => &["universal", "dev-only"],
        _ => return None,
    })
}

#[derive(Clone, Deserialize)]
struct Phase {
    script: String,
    apply_class: String,
    fatal: bool,
    #[serde(default)]
    access: bool,
    #[serde(default)]
    renders: bool,
    native: Option<String>,
    product: Option<String>,
}

impl Phase {
    fn runs_on(&self, kind: &str) -> bool {
        classes(kind).is_some_and(|taken| taken.contains(&self.apply_class.as_str()))
    }

    /// Why a machine that does not take this stage skips it.
    fn skip_reason(&self) -> Outcome<&'static str> {
        Ok(match self.apply_class.as_str() {
            "bake-only" => "image build only",
            "containerfile" => "run by the image build or CI",
            "dev-only" => "MiOS-DEV guest only",
            "boot-only" => "machines that boot their own kernel only",
            other => return Err(format!("{}: unknown apply_class {other}", self.script).into()),
        })
    }
}

fn read<T: DeserializeOwned>(ssot: &toml::Value, key: &str) -> Outcome<T> {
    let value = at(ssot, key).ok_or_else(|| format!("{SSOT} has no {key}"))?;
    Ok(value.clone().try_into()?)
}

/// The stages `kind` takes, in [build.phases] order with the native build first.
fn plan(phases: &[Phase], kind: &str) -> Vec<Phase> {
    let mut chosen: Vec<_> = phases.iter().filter(|p| p.runs_on(kind)).cloned().collect();
    chosen.sort_by_key(|p| p.script != FIRST);
    chosen
}

struct Host {
    env: BTreeMap<OsString, OsString>,
    kind: String,
    root: PathBuf,
    state: PathBuf,
    logs: PathBuf,
    backups: PathBuf,
    miosd: OsString,
    target: PathBuf,
}

impl Host {
    fn new(env: BTreeMap<OsString, OsString>) -> io::Result<Host> {
        let named = |key: &str| env.get(key.as_ref() as &std::ffi::OsStr);
        let path = |key, default: &str| -> PathBuf {
            let path = named(key).map_or(Path::new(default), Path::new);
            path.components().collect()
        };
        let kind = match named("MIOS_SUBSTRATE").filter(|kind| !kind.is_empty()) {
            Some(kind) => kind.to_string_lossy().into_owned(),
            None if Path::new("/run/ostree-booted").exists() => "bootc-live".into(),
            None => {
                let kernel = fs::read_to_string("/proc/sys/kernel/osrelease")?.to_lowercase();
                let guest = kernel.contains("microsoft");
                if guest { "wsl-dev" } else { "fhs-host" }.into()
            }
        };
        let mut root = path("MIOS_ROOT", "/");
        if root.as_os_str().is_empty() {
            root = "/".into();
        }
        Ok(Host {
            kind,
            root,
            state: path("MIOS_VAR_DIR", "/var/lib/mios"),
            logs: path("MIOS_APPLY_LOG_DIR", "/var/log/mios/apply"),
            backups: path("MIOS_APPLY_BACKUP_DIR", "/var/backups"),
            miosd: named("MIOS_MIOSD_BIN")
                .map_or_else(|| "/usr/libexec/mios/miosd".into(), OsString::clone),
            target: "/".into(),
            env,
        })
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command.env_clear().envs(&self.env);
        command
    }

    fn git(&self, args: &[&str]) -> Outcome<Output> {
        let mut command = self.command("git");
        for key in self
            .env
            .keys()
            .filter(|k| k.as_bytes().starts_with(b"GIT_"))
        {
            command.env_remove(key);
        }
        let root = self.root.display();
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args(["--no-replace-objects", "-c", "protocol.allow=never"])
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(["-c", &format!("safe.directory={root}"), "-C"])
            .arg(&self.root)
            .args(args)
            .output()
            .map_err(|error| format!("git: {error}").into())
    }

    /// The tree the stages come from.
    fn commit(&self) -> Outcome<String> {
        let head = said(&self.git(&["rev-parse", "HEAD"])?);
        Ok(if head.is_empty() {
            "unknown".into()
        } else {
            head
        })
    }

    fn ssot(&self) -> Outcome<toml::Value> {
        let path = self.root.join(SSOT);
        let text =
            fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(toml::from_str(&text)?)
    }
}

fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Whether the running program is the installed one, with the live / as its source.
fn source_refusal(root: &Path, installed: bool, uid: u32) -> Outcome<()> {
    if root != Path::new("/") || !installed {
        return Err(format!(
            "apply and mark-applied require the installed {RUNNER} with MIOS_ROOT=/"
        )
        .into());
    }
    if uid != 0 {
        return Err("live application requires root".into());
    }
    Ok(())
}

/// Whether / is a live MiOS system. `top` and `head` are empty where git gave no answer.
fn target_refusal(manager: bool, pid1: &str, top: &str, tracked: bool, head: &str) -> Outcome<()> {
    if !manager || pid1 != "systemd" {
        return Err(
            "live application requires this namespace's running systemd; image builds use build.sh"
                .into(),
        );
    }
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    if top != "/" || !tracked || head.len() != 40 || !head.bytes().all(hex) {
        return Err(
            "the live / must be the committed MiOS Git top level tracking its SSOT and runner"
                .into(),
        );
    }
    Ok(())
}

/// Recognize the one target of the stages' absolute paths. No setting names another one.
fn mutation_target(host: &Host) -> Outcome<PathBuf> {
    // The installed runner is a link to this program, so its resolved path is what has to match.
    let program = std::env::current_exe()?;
    let installed = fs::canonicalize(RUNNER).is_ok_and(|runner| runner == program);
    // SAFETY: geteuid has no preconditions and cannot fail.
    source_refusal(&host.root, installed, unsafe { libc::geteuid() })?;
    // A copied source tree or an environment hint is not a live target.
    for path in [program, Path::new("/").join(SSOT)] {
        let info =
            fs::symlink_metadata(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if !info.is_file() || info.uid() != 0 || info.mode() & 0o022 != 0 {
            return Err(
                "installed source and SSOT must be protected regular root-owned files".into(),
            );
        }
    }
    let ask = |args: &[&str]| -> Outcome<Option<String>> {
        let output = host.git(args)?;
        Ok(output.status.success().then(|| said(&output)))
    };
    let top = ask(&["rev-parse", "--show-toplevel"])?.unwrap_or_default();
    let runner = RUNNER.trim_start_matches('/');
    let tracked = ask(&["ls-files", "--error-unmatch", "--", SSOT, runner])?.is_some();
    let head = ask(&["rev-parse", "--verify", "HEAD^{commit}"])?.unwrap_or_default();
    let pid1 = fs::read_to_string("/proc/1/comm")?;
    let manager = Path::new("/run/systemd/system").is_dir();
    target_refusal(manager, pid1.trim(), &top, tracked, &head)?;
    Ok("/".into())
}

/// `path` with its links resolved, also where its last parts do not exist yet.
fn resolve(path: &Path) -> io::Result<PathBuf> {
    // An empty path is the current directory.
    let path = std::path::absolute(Path::new(".").join(path))?;
    match (fs::canonicalize(&path), path.parent(), path.file_name()) {
        (Err(_), Some(parent), Some(name)) if fs::symlink_metadata(&path).is_err() => {
            Ok(resolve(parent)?.join(name))
        }
        (found, ..) => found,
    }
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn put(rows: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push((key.into(), value)),
    }
}

struct Receipt {
    path: PathBuf,
    data: Vec<(String, Json)>,
    stages: Vec<(String, Json)>,
}

impl Receipt {
    fn open(host: &Host, phases: &[Phase]) -> Outcome<Receipt> {
        let path = host.state.join("install-stages.json");
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let data = vec![("schema".into(), Json::Int(1))];
                let stages = Vec::new();
                let mut fresh = Receipt { path, data, stages };
                // Native programs without a receipt: an earlier install or an image made this machine. Nothing
                // tells which stages it took, and repeating one of these could lock its owner out.
                if host.root.join("usr/libexec/mios/miosd").exists() {
                    for phase in phases.iter().filter(|p| p.access) {
                        let reason = "MiOS was here before this receipt: run it with --stage, or record it with --mark-applied";
                        let entry = [("status", text("unconfirmed")), ("reason", text(reason))];
                        fresh.record(&phase.script, entry);
                    }
                }
                return Ok(fresh);
            }
            Err(error) => return Err(format!("{}: {error}", path.display()).into()),
        };
        let parsed = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|t| Json::parse(t).ok());
        if let Some(Json::Dict(data)) = parsed {
            let stages = data.iter().find(|row| row.0 == "stages");
            if let Some((_, Json::Dict(stages))) = stages {
                // An unreadable entry must not pass for a stage that never ran.
                if stages.iter().all(|row| matches!(row.1, Json::Dict(_))) {
                    let stages = stages.clone();
                    return Ok(Receipt { path, data, stages });
                }
            }
        }
        Err(format!(
            "{} is damaged; move it away and record the stages with --mark-applied",
            path.display()
        )
        .into())
    }

    fn get(&self, script: &str, key: &str) -> Option<&Json> {
        let entry = self.stages.iter().find(|row| row.0 == script)?;
        entry.1.get(key)
    }

    fn word(&self, script: &str, key: &str) -> Option<&str> {
        self.get(script, key)?.as_str()
    }

    fn record<'a>(&mut self, script: &str, entry: impl IntoIterator<Item = (&'a str, Json)>) {
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
        let entry = entry.into_iter().chain([("at", text(now))]);
        let entry = entry.map(|(key, value)| (key.to_owned(), value)).collect();
        put(&mut self.stages, script, Json::Dict(entry));
    }

    fn save(&mut self, host: &Host) -> Outcome<()> {
        let name = fs::read_to_string("/proc/sys/kernel/hostname")?;
        let stages = Json::Dict(self.stages.clone());
        for (key, value) in [
            ("stages", stages),
            ("host", text(name.trim())),
            ("substrate", text(&host.kind)),
            ("source_root", text(host.root.to_string_lossy())),
            ("target_root", text(host.target.to_string_lossy())),
        ] {
            put(&mut self.data, key, value);
        }
        fs::create_dir_all(&host.state)?;
        let new = self.path.with_extension("new");
        let mut file = File::create(&new)?;
        writeln!(
            file,
            "{}",
            Json::Dict(self.data.clone()).pretty(1, false, true)
        )?;
        file.sync_all()?; // a crash must not leave an empty receipt
        Ok(fs::rename(new, &self.path)?)
    }
}

/// Whether anything matches `pattern`.
fn matches_any(pattern: &Path) -> bool {
    let Ok(pattern) = CString::new(pattern.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: the pattern is NUL-terminated, and an all-zero glob_t is valid for both calls.
    unsafe {
        let mut found: libc::glob_t = std::mem::zeroed();
        let status = libc::glob(pattern.as_ptr(), libc::GLOB_NOESCAPE, None, &mut found);
        libc::globfree(&mut found);
        status == 0
    }
}

/// One word of a command line that a shell reads back unchanged.
fn shell_word(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.into();
    }
    format!("'{}'", word.replace('\'', "'\"'\"'"))
}

struct Ran {
    code: i32,
    log: PathBuf,
    last: String,
    warnings: Vec<Json>,
}

struct Run {
    host: Host,
    ssot: toml::Value,
    phases: Vec<Phase>,
    receipt: Receipt,
    head: String,
}

impl Run {
    fn new(host: Host, ssot: toml::Value, phases: Vec<Phase>) -> Outcome<Run> {
        Ok(Run {
            receipt: Receipt::open(&host, &phases)?,
            head: host.commit()?,
            host,
            ssot,
            phases,
        })
    }

    /// Whether stage 55 installed the programs of this source. Older ones write older configuration.
    fn programs_current(&self) -> Outcome<bool> {
        let applied = self.receipt.word(FIRST, "status") == Some("applied");
        let built = self.receipt.word(FIRST, "commit").unwrap_or_default();
        if !applied || built.is_empty() || built == self.head {
            return Ok(applied && !built.is_empty());
        }
        let workspaces: Vec<String> = read(&self.ssot, "build.native.workspaces")?;
        let mut args = vec!["diff", "--quiet", built, &self.head, "--"];
        args.extend(workspaces.iter().map(String::as_str));
        args.push(":(exclude,glob)**/tests/**");
        Ok(self.host.git(&args)?.status.success())
    }

    /// (state, note) of one stage. Only "applied" and "skipped" leave nothing to do.
    fn state(&self, phase: &Phase) -> Outcome<(String, String)> {
        if !phase.runs_on(&self.host.kind) {
            if let Some(product) = &phase.product {
                if !matches_any(&self.host.root.join(product.trim_start_matches('/'))) {
                    let note =
                        format!("only an image build runs this stage, and {product} is not here");
                    return Ok(("missing".into(), note));
                }
            }
            return Ok(("skipped".into(), phase.skip_reason()?.into()));
        }
        let word = |key| self.receipt.word(&phase.script, key);
        let status = word("status").unwrap_or("not run");
        if phase.script == FIRST && status == "applied" && !self.programs_current()? {
            let note = "the source of the native programs has changed since they were installed";
            return Ok(("stale".into(), note.into()));
        }
        Ok((status.into(), word("reason").unwrap_or_default().into()))
    }

    /// Run one stage with its output in a log.
    fn run_stage(&self, phase: &Phase) -> Outcome<Ran> {
        let (host, script) = (&self.host, &phase.script);
        let name = script.strip_suffix(".sh").unwrap_or(script);
        let log = host.logs.join(format!("{name}.log"));
        let mut command = if phase.native.is_some() {
            let mut command = host.command(&host.miosd);
            command.args(["build-phase", "--root"]).arg(&host.root);
            command.args(["--phase", script]);
            command
        } else {
            let mut command = host.command("bash");
            command.arg(host.root.join("automation").join(script));
            command
        };
        if !host.env.contains_key("HOME".as_ref() as &std::ffi::OsStr) {
            command.env("HOME", "/root");
        }
        let mut out = File::create(&log)?;
        command
            .env("MIOS_LIVE_APPLY", "1")
            .current_dir(&host.root)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out.try_clone()?);
        let code = match command.spawn() {
            Ok(mut child) => loop {
                if let Some(status) = child.try_wait()? {
                    let signal = status.signal().unwrap_or_default();
                    break status.code().unwrap_or(-signal);
                }
                if stopped().is_some() {
                    child.kill()?;
                }
                std::thread::sleep(Duration::from_millis(20));
            },
            Err(error) => {
                writeln!(out, "{}: {error}", command.get_program().to_string_lossy())?;
                126
            }
        };
        let output = String::from_utf8_lossy(&fs::read(&log)?).into_owned();
        // A progress display redraws its line with carriage returns; only its last state counts.
        let breaks = |c: char| "\n\r\x0b\x0c\x1c\x1d\x1e\u{85}\u{2028}\u{2029}".contains(c);
        let mut lines = output
            .split(breaks)
            .map(str::trim)
            .filter(|l| !l.is_empty());
        let cut = |line: &str| line.chars().take(300).collect::<String>();
        let warning = Regex::new(r"\bWARN(ING)?\b")?;
        let mut warnings: Vec<_> = lines.clone().filter(|l| warning.is_match(l)).collect();
        warnings.drain(..warnings.len().saturating_sub(5));
        Ok(Ran {
            code,
            log,
            last: lines.next_back().map(cut).unwrap_or_default(),
            warnings: warnings.into_iter().map(|line| text(cut(line))).collect(),
        })
    }

    /// Save the files that decide access to this machine; the copy holds password hashes, so root only.
    fn snapshot(&self) -> Outcome<()> {
        let host = &self.host;
        let saved = ACCESS.split(' ').map(|name| format!("etc/{name}"));
        let saved = saved.filter(|name| host.target.join(name).exists());
        fs::create_dir_all(&host.backups)
            .map_err(|error| format!("{}: {error}", host.backups.display()))?;
        let name = chrono::Local::now().format("mios-apply-%Y%m%d-%H%M%S-%6f.tgz");
        let archive = host.backups.join(name.to_string());
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&archive)?;
        let status = host
            .command("tar")
            .arg("-C")
            .arg(&host.target)
            .args(["--xattrs", "--selinux", "-czpf"])
            .arg(&archive)
            .args(saved)
            .status()?;
        // tar exits 1 when a file changed while it was read; the copy is still usable.
        if !matches!(status.code(), Some(0 | 1)) {
            return Err("the access files could not be saved, so no stage was run".into());
        }
        println!(
            "[mios-apply] access files saved; undo with: tar -C {} --xattrs --selinux -xzpf {}",
            shell_word(&host.target.to_string_lossy()),
            shell_word(&archive.to_string_lossy())
        );
        Ok(())
    }

    /// fapolicyd refuses a program it has not recorded, including the one a stage has just installed.
    fn trust_new_programs(&self, since: SystemTime) -> Outcome<()> {
        let host = &self.host;
        let active = host
            .command("systemctl")
            .args(["is-active", "--quiet", "fapolicyd.service"])
            .stderr(Stdio::null())
            .status()
            .map_err(|error| format!("systemctl: {error}"))?;
        if !active.success() {
            return Ok(());
        }
        // File times come from a coarser clock than the system time, hence the second of margin.
        let since = since.duration_since(UNIX_EPOCH)?.as_secs_f64() - 1.0;
        let roots: Vec<String> = read(&self.ssot, "security.fapolicyd_trust.roots")?;
        let roots = roots
            .iter()
            .map(|r| host.root.join(r.trim_start_matches('/')));
        let found = host
            .command("find")
            .args(roots.filter(|root| root.is_dir()))
            .args(["-type", "f", "-newerct", &format!("@{since:.3}")])
            .args(["-print", "-quit"])
            .output()?;
        if found.stdout.is_empty() {
            return Ok(());
        }
        let miosd = host.miosd.to_string_lossy();
        for (program, args) in [
            (&*miosd, &["harden", "--refresh-trust-only"][..]),
            ("fapolicyd-cli", &["--update"]),
        ] {
            let status = host
                .command(program)
                .args(args)
                .stdout(Stdio::null())
                .status()
                .map_err(|error| format!("{program}: {error}"))?;
            if !status.success() {
                eprintln!(
                    "[WARN] mios-apply: fapolicyd may refuse new programs: {program} {} failed",
                    args.join(" ")
                );
            }
        }
        Ok(())
    }

    fn apply(&mut self, resume: bool, only: &BTreeSet<String>) -> Outcome<i32> {
        for phase in self.phases.iter().filter(|p| !p.runs_on(&self.host.kind)) {
            let reason = text(phase.skip_reason()?);
            let entry = [("status", text("skipped")), ("reason", reason)];
            self.receipt.record(&phase.script, entry);
        }
        self.receipt.save(&self.host)?;
        let mut stages = Vec::new();
        for phase in plan(&self.phases, &self.host.kind) {
            let named = only.contains(&phase.script);
            if !named && !only.is_empty() {
                continue;
            }
            let state = self.state(&phase)?.0;
            let done = state == "applied" || state == "unconfirmed";
            if named || !done || !(resume || phase.access) {
                stages.push(phase);
            }
        }
        if stages.is_empty() {
            println!("[mios-apply] every selected stage is applied");
            return Ok(0);
        }
        fs::create_dir_all(&self.host.logs)?;
        self.snapshot()?;
        for signal in [libc::SIGINT, libc::SIGTERM] {
            // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
            unsafe { libc::signal(signal, stop as *const () as libc::sighandler_t) };
        }
        let mut failed = 0;
        for phase in &stages {
            if let Some(code) = stopped() {
                return Ok(code);
            }
            let script = &phase.script;
            let (status, reason, log, entry);
            if phase.renders && !self.programs_current()? {
                status = "held";
                reason = format!("needs the native programs of this source: {FIRST} first");
                log = "not run".to_owned();
                entry = vec![("status", text(status)), ("reason", text(&reason))];
            } else {
                println!("[mios-apply] {script}");
                let began = SystemTime::now();
                // A stage cut short by a reboot must not keep the "applied" of an earlier run.
                let interrupted = [
                    ("status", text("failed")),
                    ("reason", text("interrupted")),
                    ("commit", text(&self.head)),
                ];
                self.receipt.record(script, interrupted);
                self.receipt.save(&self.host)?;
                let ran = self.run_stage(phase);
                self.trust_new_programs(began)?;
                let ran = ran?;
                if let Some(code) = stopped() {
                    return Ok(code);
                }
                status = if ran.code == 0 { "applied" } else { "failed" };
                reason = ran.last;
                log = ran.log.to_string_lossy().into_owned();
                let seconds = began.elapsed().unwrap_or_default().as_secs_f64().round();
                let mut ended = vec![
                    ("status", text(status)),
                    ("commit", text(&self.head)),
                    ("seconds", Json::Int(seconds as i64)),
                    ("log", text(&log)),
                ];
                if !ran.warnings.is_empty() {
                    ended.push(("warnings", Json::List(ran.warnings)));
                }
                if ran.code != 0 {
                    ended.push(("exit", Json::Int(ran.code.into())));
                    ended.push(("reason", text(&reason)));
                }
                entry = ended;
            }
            self.receipt.record(script, entry);
            self.receipt.save(&self.host)?;
            if status != "applied" {
                // [build.phases].fatal = false marks a stage the machine is complete without.
                let level = if phase.fatal { "FAIL" } else { "WARN" };
                eprintln!("[{level}] {script} {status}: {reason} ({log})");
                failed += usize::from(phase.fatal);
            }
        }
        println!(
            "[mios-apply] {} stage(s) selected, {failed} required one(s) failed or held back; receipt {}",
            stages.len(),
            self.receipt.path.display()
        );
        Ok(if failed > 0 { INCOMPLETE } else { 0 })
    }

    fn mark_applied(&mut self, only: &BTreeSet<String>) -> Outcome<i32> {
        for script in only {
            let reason = text("by an earlier install");
            let entry = [("status", text("applied")), ("reason", reason)];
            self.receipt.record(script, entry);
        }
        self.receipt.save(&self.host)?;
        println!(
            "[mios-apply] {} stage(s) recorded in {}",
            only.len(),
            self.receipt.path.display()
        );
        Ok(0)
    }

    fn status(&self) -> Outcome<i32> {
        let mut code = 0;
        for phase in &self.phases {
            let (now, note) = self.state(phase)?;
            if now != "applied" && now != "skipped" {
                code = INCOMPLETE;
            }
            let mut notes = vec![note.as_str()];
            if let (true, Some(Json::List(warnings))) = (
                now == "applied",
                self.receipt.get(&phase.script, "warnings"),
            ) {
                notes.extend(warnings.last().and_then(Json::as_str));
            }
            notes.retain(|note| !note.is_empty());
            let line = format!("{now:11} {:32} {}", phase.script, notes.join("; "));
            println!("{}", line.trim_end());
        }
        Ok(code)
    }
}

struct Args {
    action: &'static str,
    resume: bool,
    stages: Vec<String>,
}

/// The arguments, or the exit code once help or a usage error has been printed.
fn parse(args: &[String]) -> Result<Args, i32> {
    let error = |message: String| {
        eprintln!("{USAGE}mios-apply: error: {message}");
        2
    };
    let (mut action, mut resume, mut stages) = (None, false, Vec::new());
    let mut unknown = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            unknown.push(arg.as_str());
            unknown.extend(rest.by_ref().map(String::as_str));
            break;
        }
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let all = ACTIONS.into_iter().chain(["--resume", "--stage", "--help"]);
        // Any unambiguous beginning of an option names it.
        let hits: Vec<&str> = match name {
            "-h" => vec!["--help"],
            _ if name.starts_with("--") => all.filter(|o| o.starts_with(name)).collect(),
            _ => vec![],
        };
        let option = match hits[..] {
            [] => {
                unknown.push(arg);
                continue;
            }
            [option] => option,
            _ => {
                let hits = hits.join(", ");
                return Err(error(format!("ambiguous option: {arg} could match {hits}")));
            }
        };
        if option == "--stage" {
            let mut next = || rest.next().filter(|next| !next.starts_with('-'));
            match value.or_else(|| next().map(String::as_str)) {
                Some(stage) => stages.push(stage.to_owned()),
                None => return Err(error("argument --stage: expected one argument".into())),
            }
            continue;
        }
        if let Some(value) = value {
            let option = if option == "--help" {
                "-h/--help"
            } else {
                option
            };
            return Err(error(format!(
                "argument {option}: ignored explicit argument '{value}'"
            )));
        }
        match (option, action) {
            ("--help", _) => {
                print!("{USAGE}{HELP}");
                return Err(0);
            }
            ("--resume", _) => resume = true,
            (_, Some(other)) if other != option => {
                return Err(error(format!(
                    "argument {option}: not allowed with argument {other}"
                )));
            }
            _ => action = Some(option),
        }
    }
    let Some(action) = action else {
        return Err(error(format!(
            "one of the arguments {} is required",
            ACTIONS.join(" ")
        )));
    };
    if !unknown.is_empty() {
        return Err(error(format!(
            "unrecognized arguments: {}",
            unknown.join(" ")
        )));
    }
    Ok(Args {
        action,
        resume,
        stages,
    })
}

/// `admit` names the root the stages may change, or says why there is none.
fn run(args: Args, mut host: Host, admit: fn(&Host) -> Outcome<PathBuf>) -> Outcome<i32> {
    let kind = host.kind.clone();
    if classes(&kind).is_none() {
        return Err(format!("unknown MIOS_SUBSTRATE '{kind}'").into());
    }
    let mutates = args.action == "--apply" || args.action == "--mark-applied";
    if args.resume && args.action != "--apply" || !args.stages.is_empty() && !mutates {
        return Err("--resume belongs to --apply, --stage to --apply or --mark-applied".into());
    }
    if args.action == "--mark-applied" && args.stages.is_empty() {
        return Err("--mark-applied needs --stage".into());
    }
    if mutates {
        // Stages write to the running system wherever their source is, and its receipt and saved access files must
        // describe the same system. Only a tree that holds its own receipt and backups can be another root.
        let root = resolve(&host.root)?;
        let own =
            resolve(&host.state)?.starts_with(&root) && resolve(&host.backups)?.starts_with(&root);
        if !own {
            let root = root.display();
            return Err(format!("{root} is not the running system; run {RUNNER}").into());
        }
        if kind != "fhs-host" && kind != "wsl-dev" {
            return Err(format!("a {kind} machine takes its stages from its image").into());
        }
        host.target = admit(&host)?;
    }
    let ssot = host.ssot()?;
    let phases: Vec<Phase> = read(&ssot, "build.phases.list")?;
    let planned = plan(&phases, &kind);
    if args.action == "--list-stages" {
        for phase in planned {
            println!("{}", phase.script);
        }
        return Ok(0);
    }
    if args.action == "--status" {
        return Run::new(host, ssot, phases)?.status();
    }
    let script = |name: &String| format!("{}.sh", name.strip_suffix(".sh").unwrap_or(name));
    let only: BTreeSet<String> = args.stages.iter().map(script).collect();
    let foreign = |name: &&String| !planned.iter().any(|p| p.script == **name);
    let unknown: Vec<_> = only.iter().filter(foreign).cloned().collect();
    if !unknown.is_empty() {
        let unknown = unknown.join(", ");
        return Err(format!("not a stage of this machine ({kind}): {unknown}").into());
    }
    fs::create_dir_all(&host.state)?;
    let lock = File::create(host.state.join(".install-stages.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Err("another run is in progress".into()),
        Err(fs::TryLockError::Error(error)) => return Err(error.into()),
    }
    let mut run = Run::new(host, ssot, phases)?;
    if args.action == "--mark-applied" {
        run.mark_applied(&only)
    } else {
        run.apply(args.resume, &only)
    }
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args = match parse(args) {
        Ok(args) => args,
        Err(code) => return code,
    };
    let host = Host::new(std::env::vars_os().collect());
    host.map_err(Into::into)
        .and_then(|host| run(args, host, mutation_target))
        .unwrap_or_else(|error| {
            eprintln!("[FAIL] mios-apply: {error}");
            2
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const LIST: &str = r#"[build.phases]
list = [
  { script = "10-a.sh", fatal = true, apply_class = "universal" },
  { script = "20-b.sh", fatal = true, apply_class = "universal" },
  { script = "25-sshd.sh", fatal = true, apply_class = "universal", access = true },
  { script = "30-c.sh", fatal = false, apply_class = "universal" },
  { script = "42-n.sh", native = "chrony", fatal = true, apply_class = "universal", renders = true },
  { script = "55-native-build.sh", fatal = true, apply_class = "universal" },
  { script = "79-boot.sh", fatal = true, apply_class = "boot-only" },
  { script = "94-cleanup.sh", fatal = true, apply_class = "bake-only", product = "/usr/bin/feature*" },
]
[build.native]
workspaces = ["src"]
[security.fapolicyd_trust]
roots = ["/usr/bin"]
"#;
    const EVERY: &str = "55-native-build 10-a 20-b 25-sshd 30-c 79-boot";

    /// A root whose stages only write their name to a trace, and whose PATH starts with stubs.
    struct Tree(tempfile::TempDir);

    impl Tree {
        fn new() -> Tree {
            let tree = Tree(tempfile::tempdir().unwrap());
            tree.write("usr/share/mios/mios.toml", LIST);
            tree.write("etc/ssh/sshd_config", "Port 22\n");
            for name in EVERY.split(' ') {
                tree.stage(name, "");
            }
            tree.stub("systemctl", "exit 3");
            tree.stub("miosd", "exit 0");
            tree
        }
        fn path(&self, name: &str) -> PathBuf {
            self.0.path().join(name)
        }
        fn write(&self, name: &str, text: &str) {
            fs::create_dir_all(self.path(name).parent().unwrap()).unwrap();
            fs::write(self.path(name), text).unwrap();
        }
        fn stage(&self, name: &str, body: &str) {
            let text = format!("[ \"$MIOS_LIVE_APPLY\" = 1 ] && echo {name} >> trace\n{body}\n");
            self.write(&format!("automation/{name}.sh"), &text);
        }
        fn stub(&self, name: &str, body: &str) {
            let name = format!("stubs/{name}");
            self.write(&name, &format!("#!/bin/sh\n{body}\n"));
            fs::set_permissions(self.path(&name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        fn host(&self, kind: &str) -> Host {
            let stubs = self.path("stubs").display().to_string();
            let path = format!("{stubs}:{}", std::env::var("PATH").unwrap());
            let at = |name| self.path(name).display().to_string();
            let env = [
                ("PATH", path),
                ("MIOS_SUBSTRATE", kind.into()),
                ("MIOS_ROOT", at("")),
                ("MIOS_VAR_DIR", at("var")),
                ("MIOS_APPLY_LOG_DIR", at("log")),
                ("MIOS_APPLY_BACKUP_DIR", at("back ups")),
                ("MIOS_MIOSD_BIN", at("stubs/miosd")),
            ];
            Host::new(env.map(|(k, v)| (k.into(), v.into())).into()).unwrap()
        }
        fn run_as(&self, kind: &str, args: &str) -> Result<i32, String> {
            let _ = fs::remove_file(self.path("trace"));
            let args: Vec<String> = args.split_whitespace().map(Into::into).collect();
            let admit = |host: &Host| Ok(host.root.clone());
            let once = || {
                run(parse(&args).ok().unwrap(), self.host(kind), admit).map_err(|e| e.to_string())
            };
            // A process another test is starting holds a copy of the released lock until its exec.
            for _ in 0..50 {
                match once() {
                    Err(e) if e == "another run is in progress" => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    ended => return ended,
                }
            }
            once()
        }
        fn run(&self, args: &str) -> Result<i32, String> {
            self.run_as("fhs-host", args)
        }
        fn ran(&self) -> String {
            let trace = fs::read_to_string(self.path("trace")).unwrap_or_default();
            trace.split_whitespace().collect::<Vec<_>>().join(" ")
        }
        fn state(&self, script: &str) -> (String, String) {
            let host = self.host("fhs-host");
            let ssot = host.ssot().unwrap();
            let phases: Vec<Phase> = read(&ssot, "build.phases.list").unwrap();
            let phase = phases.iter().find(|p| p.script == script).unwrap().clone();
            Run::new(host, ssot, phases).unwrap().state(&phase).unwrap()
        }
        fn sh(&self, line: &str) {
            let mut shell = Command::new("sh");
            let ended = shell
                .args(["-ec", line])
                .current_dir(self.path(""))
                .status();
            assert!(ended.unwrap().success(), "{line}");
        }
        fn commit(&self, name: &str, text: &str) {
            self.write(name, text);
            self.sh(
                "git init -q; git add usr src; git -c user.name=t -c user.email=t@t commit -qm x",
            );
        }
    }

    #[test]
    fn stages_run_in_order_and_the_receipt_decides_the_next_run() {
        let tree = Tree::new();
        let receipt = tree.path("var/install-stages.json");

        // A refused run starts no stage.
        let refused = |kind, args, reason: &str| {
            assert_eq!(tree.run_as(kind, args), Err(reason.into()));
            assert_eq!(tree.ran(), "", "{reason}");
        };
        for (kind, args, reason) in [
            (
                "fhs-host",
                "--apply --stage 94-cleanup",
                "not a stage of this machine (fhs-host): 94-cleanup.sh",
            ),
            (
                "bootc-live",
                "--apply",
                "a bootc-live machine takes its stages from its image",
            ),
            ("toaster", "--status", "unknown MIOS_SUBSTRATE 'toaster'"),
            (
                "fhs-host",
                "--status --resume",
                "--resume belongs to --apply, --stage to --apply or --mark-applied",
            ),
        ] {
            refused(kind, args, reason);
        }
        tree.write("back ups", "");
        assert!(tree.run("--apply").is_err());
        assert_eq!(tree.ran(), "", "nowhere to save the access files");
        fs::remove_file(tree.path("back ups")).unwrap();
        for damaged in ["{}", r#"{"stages": {"25-sshd.sh": "applied"}}"#] {
            fs::write(&receipt, damaged).unwrap();
            let reason = format!(
                "{} is damaged; move it away and record the stages with --mark-applied",
                receipt.display()
            );
            refused("fhs-host", "--apply", &reason);
        }
        fs::remove_file(&receipt).unwrap();
        let held = File::open(tree.path("var/.install-stages.lock")).unwrap();
        held.lock().unwrap();
        refused("fhs-host", "--apply", "another run is in progress");
        drop(held);

        // A failed stage does not withhold the rest.
        tree.stage("10-a", "echo 'WARN kept the installed build'");
        tree.stage(
            "20-b",
            "echo changed > etc/ssh/sshd_config; printf '10%%\\rno network'; exit 7",
        );
        tree.stage("30-c", "kill -9 $$");
        assert_eq!(tree.run("--apply"), Ok(3));
        assert_eq!(tree.ran(), EVERY);
        let written = Json::parse(&fs::read_to_string(&receipt).unwrap()).unwrap();
        let stages = written.get("stages").unwrap();
        for (script, entry) in [
            (
                "10-a.sh",
                r#"{"status": "applied", "commit": "unknown", "warnings": ["WARN kept the installed build"]}"#,
            ),
            (
                "20-b.sh",
                r#"{"status": "failed", "commit": "unknown", "exit": 7, "reason": "no network"}"#,
            ),
            (
                "30-c.sh",
                r#"{"status": "failed", "commit": "unknown", "exit": -9, "reason": ""}"#,
            ),
            (
                "94-cleanup.sh",
                r#"{"status": "skipped", "reason": "image build only"}"#,
            ),
        ] {
            let Some(Json::Dict(mut rows)) = stages.get(script).cloned() else {
                panic!("{script} has no entry")
            };
            rows.retain(|row| !["at", "log", "seconds"].contains(&row.0.as_str()));
            assert_eq!(Json::Dict(rows).dumps(false, true), entry, "{script}");
        }
        assert_eq!(tree.run("--status"), Ok(3));

        // The access files were saved before the stages, for root only, and come back.
        let mut saved = fs::read_dir(tree.path("back ups")).unwrap();
        let saved = saved.next().unwrap().unwrap();
        assert_eq!(saved.metadata().unwrap().mode() & 0o777, 0o600);
        tree.sh(&format!(
            "tar -C {} -xzpf {}",
            shell_word(tree.path("").to_str().unwrap()),
            shell_word(saved.path().to_str().unwrap())
        ));
        let sshd = fs::read_to_string(tree.path("etc/ssh/sshd_config")).unwrap();
        assert_eq!(sshd, "Port 22\n");

        tree.stage("20-b", "");
        let resumed = tree.run("--apply --resume");
        assert_eq!(resumed, Ok(0), "30-c is not a required stage");
        assert_eq!(tree.ran(), "20-b 30-c");

        // A moved head repeats no access stage, and old programs write nothing.
        tree.stage("30-c", "");
        tree.commit("src/main.rs", "old");
        assert_eq!(tree.run("--apply"), Ok(0));
        tree.commit("src/tests/case.rs", "");
        assert_eq!(tree.run("--apply --resume"), Ok(0));
        assert_eq!(tree.ran(), "", "a test does not change the programs");
        tree.commit("src/main.rs", "new");
        assert_eq!(tree.state(FIRST).0, "stale");
        tree.stage("55-native-build", "exit 1");
        assert_eq!(tree.run("--apply"), Ok(3));
        assert_eq!(tree.ran(), "55-native-build 10-a 20-b 30-c 79-boot");
        assert_eq!(
            tree.state("42-n.sh"),
            (
                "held".into(),
                "needs the native programs of this source: 55-native-build.sh first".into()
            )
        );
        assert_eq!(tree.run("--apply --stage 25-sshd"), Ok(0));
        assert_eq!(tree.ran(), "25-sshd");

        // A machine older than its receipt keeps its access.
        tree.stage("55-native-build", "");
        fs::remove_file(&receipt).unwrap();
        tree.write("usr/libexec/mios/miosd", "");
        tree.write("usr/bin/feature-1", "");
        assert_eq!(tree.run("--apply"), Ok(0));
        assert_eq!(tree.ran(), EVERY.replace(" 25-sshd", ""));
        assert_eq!(tree.state("25-sshd.sh").0, "unconfirmed");
        assert_eq!(tree.run("--status"), Ok(3));
        assert_eq!(tree.run("--mark-applied --stage 25-sshd"), Ok(0));
        assert_eq!(tree.ran(), "");
        assert_eq!(tree.run("--status"), Ok(0));
        fs::remove_file(tree.path("usr/bin/feature-1")).unwrap();
        assert_eq!(
            tree.state("94-cleanup.sh"),
            (
                "missing".into(),
                "only an image build runs this stage, and /usr/bin/feature* is not here".into()
            )
        );

        // A new program is trusted before the next stage; one from before the run is not new.
        tree.stub("systemctl", "exit 0");
        for program in ["miosd", "fapolicyd-cli"] {
            tree.stub(program, "echo \"$1\" >> \"$MIOS_ROOT/trace\"");
        }
        tree.write("usr/bin/old", "");
        std::thread::sleep(Duration::from_millis(1100));
        tree.stage("20-b", "touch usr/bin/program");
        assert_eq!(tree.run("--apply --stage 10-a --stage 20-b.sh"), Ok(0));
        assert_eq!(tree.ran(), "10-a 20-b harden --update");
    }

    #[test]
    fn only_the_installed_program_on_a_live_system_may_change_it() {
        let tree = Tree::new();
        let refusal = |host: Host, admit: fn(&Host) -> Outcome<PathBuf>| {
            let args = parse(&["--apply".into()]).ok().unwrap();
            run(args, host, admit).unwrap_err().to_string()
        };
        assert_eq!(
            refusal(tree.host("fhs-host"), mutation_target),
            "apply and mark-applied require the installed /automation/mios-apply with MIOS_ROOT=/"
        );
        let mut host = tree.host("fhs-host");
        host.state = std::env::temp_dir().join("elsewhere");
        let elsewhere = refusal(host, |_| panic!("asked for a target"));
        assert!(elsewhere.contains("is not the running system"));

        for (root, installed, uid, admitted) in [
            ("/", true, 0, true),
            ("/checkout", true, 0, false),
            ("/", false, 0, false),
            ("/", true, 1000, false),
        ] {
            let answer = source_refusal(Path::new(root), installed, uid);
            assert_eq!(answer.is_ok(), admitted, "{root} {installed} {uid}");
        }
        let head = "a".repeat(40);
        let head = head.as_str();
        for (manager, pid1, top, tracked, head, admitted) in [
            (true, "systemd", "/", true, head, true),
            (false, "systemd", "/", true, head, false),
            (true, "bash", "/", true, head, false),
            (true, "systemd", "/parent", true, head, false),
            (true, "systemd", "/", false, head, false),
            (true, "systemd", "/", true, "unknown", false),
        ] {
            let answer = target_refusal(manager, pid1, top, tracked, head);
            let label = format!("{manager} {pid1} {top} {tracked} {head}");
            assert_eq!(answer.is_ok(), admitted, "{label}");
        }
    }
}
