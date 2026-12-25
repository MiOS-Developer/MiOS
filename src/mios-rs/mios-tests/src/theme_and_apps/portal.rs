// AI-hint: Tests of the real document portal: launches restart it once, and a second portal ends the first only in a shared runtime folder. Each runs on a private bus with private folders, never on the user's.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tools/native/mios-gen/src/app_preflight.rs, usr/lib/systemd/user/xdg-document-portal.service.d/10-mios-restart.conf, src/mios-rs/mios-tests/src/theme_and_apps/flatpak.rs
use crate::support::*;
use serde_json::{json, Value};
use std::os::unix::{fs::DirBuilderExt, net::UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

const PORTAL: &str = "/usr/libexec/xdg-document-portal";

/// Asks until it holds, at most this long.
fn wait(seconds: u64, mut holds: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !holds() {
        if Instant::now() > end {
            return false;
        }
        thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Whether this /proc/self/mountinfo has a document portal exactly here.
fn portal_at(mounts: &str, path: &Path) -> bool {
    let here = |line: &str| line.split(' ').nth(4).map(Path::new) == Some(path);
    let mut lines = mounts.lines();
    lines.any(|line| here(line) && line.contains(" - fuse.portal "))
}
fn mounted(runtime: &Path) -> bool {
    let mounts = fs::read_to_string("/proc/self/mountinfo").unwrap();
    portal_at(&mounts, &runtime.join("doc"))
}
/// Whether exactly one of two launches restarted the portal, and did so once.
fn one_recovery(launches: [&Value; 2], restarts: &str) -> bool {
    let mut recovered = launches.map(|launch| launch["document_portal_recovered"].as_bool());
    recovered.sort();
    recovered == [Some(false), Some(true)] && restarts.lines().count() == 1
}

/// Private buses and portals in a temporary folder. Dropping it ends them and removes their mounts.
struct Lab {
    dir: tempfile::TempDir,
    programs: Vec<Child>,
    runtimes: Vec<PathBuf>,
}
impl Lab {
    fn new() -> Result<Lab, Box<dyn std::error::Error>> {
        let programs = ["dbus-daemon", "fusermount3", "gdbus"].map(|name| (name, installed(name)));
        let paths = [PORTAL, "/dev/fuse"].map(|path| (path, Path::new(path).exists()));
        if let Some((missing, _)) = paths.iter().chain(&programs).find(|(_, there)| !there) {
            skip(format!("needs {missing}"))?;
        }
        Ok(Lab {
            // Not TMPDIR: a socket path has at most 108 bytes.
            dir: tempfile::tempdir_in("/var/tmp")?,
            programs: Vec::new(),
            runtimes: Vec::new(),
        })
    }
    fn runtime(&mut self, name: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        self.runtimes.push(path.clone());
        path
    }
    fn start(&mut self, bus: &str, runtime: &Path, program: &str, args: &[&str]) {
        let mut command = Command::new(program);
        command.args(args).env_clear();
        command.env("PATH", std::env::var_os("PATH").unwrap());
        command.env("HOME", self.dir.path().join(bus));
        command.env("DBUS_SESSION_BUS_ADDRESS", self.address(bus));
        command.env("XDG_RUNTIME_DIR", runtime).stdin(Stdio::null());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        self.programs.push(command.spawn().unwrap());
    }
    fn address(&self, bus: &str) -> String {
        format!("unix:path={}/{bus}/bus", self.dir.path().display())
    }
    /// The bus gives its environment to what it starts, so it is born with the private runtime folder.
    fn bus(&mut self, name: &str, runtime: &Path) {
        let home = self.dir.path().join(name);
        fs::create_dir(&home).unwrap();
        let address = format!("--address={}", self.address(name));
        let args = ["--session", "--nofork", &address];
        self.start(name, runtime, "dbus-daemon", &args);
        let up = || UnixStream::connect(home.join("bus")).is_ok();
        assert!(wait(10, up), "the bus {name} did not start");
    }
    /// A portal on a new bus of its own.
    fn portal(&mut self, name: &str, runtime: &Path) {
        self.bus(name, runtime);
        self.start(name, runtime, PORTAL, &[]);
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        for mut child in self.programs.drain(..).rev() {
            child.kill().ok();
            child.wait().ok();
        }
        for runtime in &self.runtimes {
            let doc = [runtime.join("doc")];
            let clean = wait(5, || {
                let unmount = run("fusermount3").args(["-u", "-z"]).args(&doc);
                !mounted(runtime) || unmount.done().is_ok() && !mounted(runtime)
            });
            assert!(clean || thread::panicking(), "{doc:?} is still mounted");
        }
    }
}

fn launches() -> Check {
    let mut lab = Lab::new()?;
    let runtime = lab.runtime("runtime");
    lab.bus("a", &runtime);
    let restart = r#"#!/bin/sh
[ "$*" = "--user restart xdg-document-portal.service" ] || exit 9
echo "$*" >>"$0.calls"
exec timeout 2 gdbus call --session --dest org.freedesktop.portal.Documents \
  --object-path /org/freedesktop/portal/documents --method org.freedesktop.portal.Documents.GetMountPoint
"#;
    let flatpak = "#!/bin/sh\necho 'runtime is not installed' >&2\nexit 7\n";
    let dir = lab.dir.path();
    let stand_in = |name, script| stand_in(dir, name, script).display().to_string();
    let mut policy = setting(&["desktop", "launch"]).clone();
    policy["overall_timeout_ms"] = 5000.into();
    policy["probe_timeout_ms"] = 3000.into();
    policy["systemctl_program"] = stand_in("restart", restart).into();
    policy["flatpak_program"] = stand_in("flatpak", flatpak).into();
    let policy = toml::toml! { desktop = { launch = policy } };
    let shipped = dir.join("root/usr/share/mios");
    write(&shipped.join("referenced_names.txt"), "");
    write(&shipped.join("mios.toml"), &policy.to_string());
    let check = |args: &[&str]| {
        let check = native("mios-gen").args(["app-preflight", "--root"]);
        let check = check.args([dir.join("root")]).args(args).limit(8);
        let check = check.env("DBUS_SESSION_BUS_ADDRESS", lab.address("a"));
        check.env("XDG_RUNTIME_DIR", &runtime)
    };
    assert!(!mounted(&runtime));
    // Two apps start at once, while the portal is gone.
    let launch = || check(&["--portal-only"]).ok().map_err(|e| e.to_string());
    let [first, second] = thread::scope(|scope| {
        let both = [scope.spawn(launch), scope.spawn(launch)];
        both.map(|one| one.join().unwrap())
    });
    let (first, second) = (first?, second?);
    assert!(mounted(&runtime) && runtime.join("doc/by-app").is_dir());
    let calls = fs::read_to_string(dir.join("restart.calls"))?;
    let answers: [Value; 2] = [
        serde_json::from_str(&first)?,
        serde_json::from_str(&second)?,
    ];
    assert!(
        one_recovery(answers.each_ref(), &calls),
        "{first}{second}{calls}"
    );
    // With the portal back, an app whose runtime is missing is still refused, and says why.
    let refused = check(&["--flatpak", "org.mios.Probe"]).done()?;
    assert_ne!(refused.code, 0);
    let answer: Value = serde_json::from_str(&refused.out)?;
    has(answer["error"].as_str().unwrap(), &["not installed"])
}

fn second_portal() -> Check {
    for shared in [true, false] {
        let mut lab = Lab::new()?;
        let mine = lab.runtime("mine");
        lab.portal("a", &mine);
        assert!(wait(5, || mounted(&mine)), "the first portal never mounted");
        let theirs = if shared {
            mine.clone()
        } else {
            lab.runtime("theirs")
        };
        lab.portal("b", &theirs);
        if shared {
            let first = &mut lab.programs[1];
            wait(3, || first.try_wait().unwrap().is_some());
            // What it says is "Fuse filesystem unmounted".
            assert_eq!(first.try_wait()?.and_then(|status| status.code()), Some(21));
        } else {
            assert!(wait(5, || mounted(&theirs)), "the second never mounted");
            thread::sleep(Duration::from_secs(2));
            assert_eq!(lab.programs[1].try_wait()?, None);
            assert!(mounted(&mine));
        }
    }
    Ok(())
}

fn installed_restart() -> Check {
    if std::env::var("MIOS_LIVE").as_deref() != Ok("1") {
        skip("needs an installed MiOS desktop session and MIOS_LIVE=1; it only reads")?;
    }
    let ours = "usr/lib/systemd/user/xdg-document-portal.service.d/10-mios-restart.conf";
    let unit = format!("/{ours}");
    let same = fs::read(&unit).is_ok_and(|unit| unit == text(ours).as_bytes());
    assert!(same, "{unit} is not this checkout's");
    let show = "--user show xdg-document-portal.service -p Restart -p DropInPaths";
    let shown = Command::new("systemctl").args(show.split(' ')).output()?;
    let shown = String::from_utf8(shown.stdout)?;
    has(&shown, &["Restart=on-failure", &unit])
}

fn judgements() -> Check {
    let doc = |line: &str| portal_at(line, Path::new("/run/x/doc"));
    assert!(doc(
        "1 1 0:1 / / rw - xfs a rw\n57 1 0:9 / /run/x/doc rw - fuse.portal portal rw"
    ));
    assert!(!doc("57 1 0:9 / /run/x/doc2 rw - fuse.portal portal rw"));
    assert!(!doc("57 1 0:9 / /run/x/doc rw - tmpfs portal rw"));
    let [yes, no] = [true, false].map(|one| json!({ "document_portal_recovered": one }));
    assert!(one_recovery([&yes, &no], "a\n") && one_recovery([&no, &yes], "a\n"));
    assert!(!one_recovery([&yes, &yes], "a\n") && !one_recovery([&no, &no], "a\n"));
    assert!(!one_recovery([&yes, &no], "a\na\n") && !one_recovery([&yes, &Value::Null], "a\n"));
    Ok(())
}

pub const CASES: &[Case] = &[
    ("two launches restart the portal once", launches),
    (
        "a second portal needs its own runtime folder",
        second_portal,
    ),
    ("the user manager restarts the portal", installed_restart),
    ("a portal mount and one restart are told apart", judgements),
];
