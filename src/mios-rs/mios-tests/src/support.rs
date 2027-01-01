// AI-hint: What every MiOS repo test table shares: the table runner, the repo's files and settings, and a command runner with a clean environment.
// AI-related: src/mios-rs/mios-tests/src/lib.rs, tools/lib/miosd.sh, tools/lib/native.sh

use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{Read, Write},
    os::unix::process::CommandExt,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Mutex, OnceLock,
    },
    thread,
    time::Duration,
};

pub type Check = Result<(), Box<dyn Error>>;
pub type Case = (&'static str, fn() -> Check);

/// Why a case could not run here; see [`skip`].
#[derive(Debug)]
struct Skipped(String);
impl std::fmt::Display for Skipped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "skipped: {}", self.0)
    }
}
impl Error for Skipped {}

/// What CI cannot have, and why: how the reason of a skip starts. Every other skip fails there, as it names a tool that belongs in `[ci.fedora]`.
const NEEDS_MACHINE: &[(&str, &str)] = &[
    (
        "needs a machine with the two graphics cards named in /etc/mios/hyprland",
        "CI has no graphics card",
    ),
    (
        "needs a MiOS desktop session and MIOS_LIVE_NESTED=1",
        "opens windows in a real desktop with a graphics card",
    ),
    (
        "needs an installed MiOS desktop session",
        "reads the desktop somebody is signed in to",
    ),
    (
        "needs /usr/lib64/mios/",
        "only the image build makes our compositor plugins",
    ),
    (
        "needs Hyprland",
        "only the image build makes our compositor",
    ),
    (
        "needs /usr/include/hyprland",
        "only the image build makes our compositor",
    ),
    (
        "needs hyprlock",
        "only the image build makes our compositor's tools",
    ),
    (
        "gnome-control-center is missing",
        "compares the copy a MiOS desktop has installed",
    ),
    (
        "needs openssl and MiOS's wayvnc",
        "only the image build makes our wayvnc",
    ),
    (
        "mios-apps would read this installed MiOS",
        "CI installs the MCP server; only a machine without any MiOS file shows it",
    ),
];
fn needs_machine(reason: &str) -> bool {
    NEEDS_MACHINE
        .iter()
        .any(|(need, _)| reason.starts_with(need))
}

/// Ends a case that needs a program this machine lacks. With `MIOS_TESTS_REQUIRE_TOOLS=1` (CI) that is a failure, unless [`NEEDS_MACHINE`] has it.
pub fn skip(reason: impl Into<String>) -> Check {
    Err(Box::new(Skipped(reason.into())))
}

/// Runs every case, several at once, and names every one that failed. `MIOS_CASE=text` runs only the matching ones, and fails if there are none.
pub fn table<F: Fn() -> Check + Sync>(cases: &[(&'static str, F)]) {
    let wanted = std::env::var("MIOS_CASE").unwrap_or_default();
    let strict = std::env::var("MIOS_TESTS_REQUIRE_TOOLS").is_ok_and(|v| v == "1");
    let cases: Vec<&(&str, F)> = cases.iter().filter(|c| c.0.contains(&wanted)).collect();
    assert!(
        wanted.is_empty() || !cases.is_empty(),
        "no case matches MIOS_CASE={wanted}"
    );
    let mut names: Vec<&str> = cases.iter().map(|c| c.0).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), cases.len(), "two cases share a name");
    let (next, failed) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    thread::scope(|scope| {
        for _ in 0..thread::available_parallelism().map_or(4, usize::from) {
            scope.spawn(|| {
                while let Some((name, run)) = cases.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let why = match catch_unwind(AssertUnwindSafe(run)) {
                        Ok(Ok(())) => continue,
                        Ok(Err(e)) => match e.downcast::<Skipped>() {
                            Ok(skipped) if !strict || needs_machine(&skipped.0) => {
                                println!("{name}: {skipped}");
                                continue;
                            }
                            Ok(skipped) => skipped.to_string(),
                            Err(e) => e.to_string(),
                        },
                        Err(_) => "panicked, see above".into(),
                    };
                    failed.lock().unwrap().push(format!("{name}: {why}"));
                }
            });
        }
    });
    let mut failed = failed.into_inner().unwrap();
    failed.sort();
    let total = cases.len();
    assert!(
        failed.is_empty(),
        "{} of {total} cases failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// The top of this checkout.
pub fn repo() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
}

/// A tracked file's text, read once.
pub fn text(path: &str) -> &'static str {
    static READ: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let mut read = READ
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(text) = read.get(path) {
        return text;
    }
    let bytes = fs::read(repo().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    let text: &str = Box::leak(
        String::from_utf8_lossy(&bytes)
            .into_owned()
            .into_boxed_str(),
    );
    read.insert(path.into(), text);
    text
}

/// Every tracked file whose path matches the pattern.
pub fn files(pattern: &str) -> Vec<&'static str> {
    static ALL: OnceLock<String> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo())
            .arg("ls-files")
            .output()
            .unwrap();
        assert!(out.status.success(), "git ls-files failed");
        String::from_utf8_lossy(&out.stdout).into_owned()
    });
    let pattern = regex::Regex::new(pattern).unwrap();
    all.lines().filter(|path| pattern.is_match(path)).collect()
}

/// The shipped mios.toml.
pub fn settings() -> &'static toml::Table {
    static DATA: OnceLock<toml::Table> = OnceLock::new();
    DATA.get_or_init(|| text("usr/share/mios/mios.toml").parse().unwrap())
}

/// A shipped setting by path: `setting(&["ports", "mcp"])`.
pub fn setting(path: &[&str]) -> &'static toml::Value {
    let mut here = settings().get(path[0]);
    for key in &path[1..] {
        here = here.and_then(|value| value.get(key));
    }
    here.unwrap_or_else(|| panic!("mios.toml has no {}", path.join(".")))
}

/// The shipped workspace policy: [mcp.tmux.workspace] with the desktop layout's own table over it.
pub fn workspace_policy() -> &'static toml::Value {
    static POLICY: OnceLock<toml::Value> = OnceLock::new();
    POLICY.get_or_init(|| {
        let table = |path: &[&str]| setting(path).as_table().unwrap().clone();
        let mut policy = table(&["mcp", "tmux", "workspace"]);
        policy.extend(table(&["terminal", "desktop", "layout", "workspace"]));
        policy.into()
    })
}

/// The values of KEY in [SECTION] of a unit, Quadlet or desktop file, in order.
pub fn unit_values<'a>(file: &'a str, section: &str, key: &str) -> Vec<&'a str> {
    let (mut inside, mut found) = (false, Vec::new());
    for line in file.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == format!("[{section}]");
        } else if let Some((name, value)) = line.split_once('=').filter(|_| inside) {
            if name.trim() == key {
                found.push(value.trim());
            }
        }
    }
    found
}

/// Fails unless every one of the texts is in `whole`.
pub fn has(whole: &str, wanted: &[&str]) -> Check {
    match wanted.iter().find(|text| !whole.contains(*text)) {
        Some(text) => Err(format!("missing: {text}").into()),
        None => Ok(()),
    }
}

/// Fails if one of the texts is in `whole`.
pub fn lacks(whole: &str, unwanted: &[&str]) -> Check {
    match unwanted.iter().find(|text| whole.contains(*text)) {
        Some(text) => Err(format!("must not contain: {text}").into()),
        None => Ok(()),
    }
}

/// A temporary tree with copies of these tracked files, for cases that break one and expect a refusal.
pub fn tree(paths: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for path in paths {
        // A link to a program that is only built later stays a link.
        if let (false, Ok(to)) = (repo().join(path).exists(), fs::read_link(repo().join(path))) {
            let link = dir.path().join(path);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(to, link).unwrap();
            continue;
        }
        write(&dir.path().join(path), text(path));
        let mode = fs::metadata(repo().join(path)).unwrap().permissions();
        fs::set_permissions(dir.path().join(path), mode).unwrap();
    }
    dir
}

/// Writes a file and the folders above it.
pub fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// A stand-in program: an executable script `name` in `dir`. Put `dir` first in PATH with [`Run::path_first`].
pub fn stand_in(dir: &Path, name: &str, script: &str) -> PathBuf {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Another process writes the file: one started here meanwhile would hold it open, and nobody could run it.
    let mut text = tempfile::NamedTempFile::new().unwrap();
    text.write_all(script.as_bytes()).unwrap();
    let mut copy = Command::new("install");
    let copied = copy.args(["-m755", "-T", "--"]).args([text.path(), &path]);
    assert!(copied.status().unwrap().success(), "{}", path.display());
    path
}

/// Whether a program is on PATH.
pub fn installed(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
}

/// A command with a clean environment: PATH, a private HOME and nothing of the caller's settings.
pub struct Run {
    command: Command,
    input: Vec<u8>,
    limit: Duration,
    home: tempfile::TempDir,
}
#[derive(Debug)]
pub struct Done {
    /// The exit code; 128 plus the signal for a killed program.
    pub code: i32,
    pub out: String,
    pub err: String,
}

/// The path that tools/lib/native.sh would start this program from.
pub fn native_path(program: &str) -> Result<PathBuf, String> {
    let script = r#"exec() { printf %s "$1"; exit; }; . tools/lib/native.sh "$0""#;
    let mut bash = Command::new("bash");
    let asked = bash.args(["-c", script, program]).current_dir(repo());
    let done = asked.output().map_err(|e| e.to_string())?;
    if !done.status.success() {
        return Err(String::from_utf8_lossy(&done.stderr).trim().into());
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned().into())
}

/// This checkout's settings reader, for scripts that otherwise start the installed one. The program itself:
/// a launcher in bash takes a second to load what the build scripts export.
fn settings_reader() -> &'static Path {
    static READER: OnceLock<PathBuf> = OnceLock::new();
    READER.get_or_init(|| {
        native_path("mios-toml-get").unwrap_or_else(|_| "/usr/bin/mios-toml-get".into())
    })
}

pub fn run(program: impl AsRef<std::ffi::OsStr>) -> Run {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(program);
    command
        .current_dir(repo())
        .env_clear()
        .env("HOME", home.path())
        .env("LC_ALL", "C.UTF-8")
        .env("MIOS_TOML_GET", settings_reader());
    for keep in ["PATH", "MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR"] {
        if let Some(value) = std::env::var_os(keep) {
            command.env(keep, value);
        }
    }
    Run {
        command,
        input: Vec::new(),
        // Only against a hang: a busy machine can take over a minute for a script that asks the settings often.
        limit: Duration::from_secs(180),
        home,
    }
}
/// A tool built into miosd, from this checkout.
pub fn miosd(tool: &str) -> Run {
    run("bash").args(["tools/lib/miosd.sh", tool])
}
/// A program built from this checkout: mios-gate, mios-gen, mios-agent-relay...
pub fn native(program: &str) -> Run {
    run("bash").args(["tools/lib/native.sh", program])
}

/// The miosd to test with: the one named, else the newest built here, as tools/lib/miosd.sh finds it.
fn built_miosd() -> Option<PathBuf> {
    let named = std::env::var_os("MIOS_MIOSD_BIN").map(PathBuf::from);
    let native = std::env::var_os("MIOS_NATIVE_BIN_DIR").map(|dir| Path::new(&dir).join("miosd"));
    let chosen = [named, native]
        .into_iter()
        .flatten()
        .find(|bin| bin.is_file());
    let target = repo().join("src/mios-rs/target");
    let arches = [
        "",
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
    ];
    let built = arches.iter().flat_map(|arch| {
        ["release", "debug"].map(|kind| target.join(arch).join(kind).join("miosd"))
    });
    chosen.or_else(|| built.max_by_key(|bin| bin.metadata().and_then(|m| m.modified()).ok()))
}

/// Where an image phase calls the installed programs the script gets this checkout's miosd, which is
/// also the settings reader when started through the link made in `dir`.
pub fn with_programs(run: Run, dir: &Path) -> Run {
    let Some(miosd) = built_miosd().filter(|bin| bin.is_file()) else {
        return run;
    };
    let reader = dir.join("mios-toml-get");
    fs::create_dir_all(dir).unwrap();
    fs::remove_file(&reader).ok();
    std::os::unix::fs::symlink(&miosd, &reader).unwrap();
    run.env("MIOS_MIOSD_BIN", miosd)
        .env("MIOS_TOML_GET", reader)
}

impl Run {
    pub fn args<S: AsRef<std::ffi::OsStr>>(mut self, args: impl IntoIterator<Item = S>) -> Run {
        self.command.args(args);
        self
    }
    pub fn env(mut self, name: &str, value: impl AsRef<std::ffi::OsStr>) -> Run {
        self.command.env(name, value);
        self
    }
    pub fn path_first(self, dir: &Path) -> Run {
        let path = std::env::var("PATH").unwrap_or_default();
        self.env("PATH", format!("{}:{path}", dir.display()))
    }
    pub fn dir(mut self, dir: &Path) -> Run {
        self.command.current_dir(dir);
        self
    }
    pub fn input(mut self, text: &str) -> Run {
        self.input = text.into();
        self
    }
    /// Stops the program, and everything it started, after this many seconds (60 unless set).
    pub fn limit(mut self, seconds: u64) -> Run {
        self.limit = Duration::from_secs(seconds);
        self
    }
    pub fn done(mut self) -> Result<Done, Box<dyn Error>> {
        let what = format!("{:?}", self.command.get_program());
        let mut child = self
            .command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{what}: {e}"))?;
        let (mut to, input) = (child.stdin.take().unwrap(), std::mem::take(&mut self.input));
        thread::spawn(move || to.write_all(&input).ok());
        let read = |mut from: Box<dyn Read + Send>| {
            let (tell, told) = mpsc::channel();
            thread::spawn(move || {
                let mut bytes = Vec::new();
                from.read_to_end(&mut bytes).ok();
                tell.send(String::from_utf8_lossy(&bytes).into_owned()).ok();
            });
            told
        };
        let out = read(Box::new(child.stdout.take().unwrap()));
        let err = read(Box::new(child.stderr.take().unwrap()));
        let group = format!("-{}", child.id());
        let texts = out
            .recv_timeout(self.limit)
            .and_then(|out| Ok((out, err.recv_timeout(Duration::from_secs(5))?)));
        let Ok((out, err)) = texts else {
            Command::new("kill")
                .args(["-KILL", "--", &group])
                .status()?;
            child.wait()?;
            return Err(format!("{what} still ran after {:?}", self.limit).into());
        };
        let status = child.wait()?;
        drop(self.home);
        use std::os::unix::process::ExitStatusExt;
        let code = status
            .code()
            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
        Ok(Done { code, out, err })
    }
    /// The output of a command that must succeed.
    pub fn ok(self) -> Result<String, Box<dyn Error>> {
        let done = self.done()?;
        if done.code != 0 {
            return Err(format!("exit {}\n{}{}", done.code, done.out, done.err).into());
        }
        Ok(done.out)
    }
    /// The whole output of a command that must fail, saying `why`.
    pub fn refused(self, why: &str) -> Result<String, Box<dyn Error>> {
        let done = self.done()?;
        let all = done.out + &done.err;
        if done.code == 0 {
            return Err(format!("was accepted, expected: {why}\n{all}").into());
        }
        if !all.contains(why) {
            return Err(format!("refused, but not for: {why}\n{all}").into());
        }
        Ok(all)
    }
}

const SUPPORT: &[Case] = &[
    ("a program that hangs is stopped with its children", || {
        let run = run("sh").args(["-c", "sleep 30 & sleep 30"]).limit(1);
        assert!(run.done().unwrap_err().to_string().contains("still ran"));
        Ok(())
    }),
    ("a filter that matches no case is a failure", || {
        let again = |wanted: &str| {
            let this = run(std::env::current_exe().unwrap()).args(["--exact", "support::support"]);
            this.env("MIOS_CASE", wanted)
        };
        again("no such case").refused("no case matches MIOS_CASE=no such case")?;
        again("unit values keep").ok().map(drop)
    }),
    ("the caller's settings do not leak in", || {
        let seen = run("sh")
            .args(["-c", "env; cat"])
            .env("MIOS_X", "1")
            .input("in")
            .ok()?;
        has(&seen, &["MIOS_X=1", "in"])?;
        lacks(&seen, &["CARGO"])
    }),
    ("a refusal must be the right one", || {
        let fail = || run("sh").args(["-c", "echo no rule >&2; exit 3"]);
        fail().refused("no rule")?;
        assert!(fail().refused("other").is_err());
        assert!(run("true").refused("").is_err());
        assert_eq!(fail().done()?.code, 3);
        Ok(())
    }),
    ("unit values keep their section and order", || {
        let unit = "[Unit]\nAfter=x\n[Service]\nExecStart=a\n ExecStart = b=c\n";
        assert_eq!(unit_values(unit, "Service", "ExecStart"), ["a", "b=c"]);
        assert!(unit_values(unit, "Service", "After").is_empty());
        Ok(())
    }),
    (
        "a stand-in program and a copied tree take the place of the real ones",
        || {
            let dir = tree(&["tools/lib/miosd.sh", "tools/lib/native.sh"]);
            let bin = dir.path().join("bin");
            stand_in(&bin, "mios-stand-in", "#!/bin/sh\nls tools/lib\n");
            assert!(installed("sh") && !installed("mios-stand-in"));
            let seen = run("sh")
                .args(["-c", "mios-stand-in"])
                .path_first(&bin)
                .dir(dir.path());
            assert_eq!(seen.ok()?, "miosd.sh\nnative.sh\n");
            Ok(())
        },
    ),
    ("a program that is not built is named", || {
        let nowhere = "/nonexistent";
        native("mios-none").refused("mios-none is not built")?;
        let lost = miosd("mios-none")
            .env("MIOS_MIOSD_BIN", nowhere)
            .env("MIOS_NATIVE_BIN_DIR", nowhere);
        lost.refused("mios-none needs miosd")?;
        assert!(skip("no tool").unwrap_err().is::<Skipped>());
        Ok(())
    }),
    (
        "CI lets off only what it cannot have, and every such need is still asked for",
        || {
            assert!(!needs_machine("pwsh is not installed"));
            let sources = files(r"^src/mios-rs/mios-tests/src/.*\.rs$");
            for (need, why) in NEEDS_MACHINE {
                assert!(needs_machine(need) && !why.is_empty());
                let words = need.trim_start_matches("needs ");
                let asks = |f: &&&str| !f.ends_with("/support.rs") && text(f).contains(words);
                sources
                    .iter()
                    .find(asks)
                    .ok_or(format!("no case says: {need}"))?;
            }
            Ok(())
        },
    ),
];
#[test]
fn support() {
    table(SUPPORT);
    let one = |run: fn() -> Check| std::panic::catch_unwind(move || table(&[("x", run)])).is_err();
    assert!(
        one(|| Err("broken".into())),
        "a failing case fails the table"
    );
    assert!(one(|| panic!("a planted panic")), "so does a panicking one");
    assert!(!files(r"^tests/").is_empty() && setting(&["ports"]).is_table());
}
