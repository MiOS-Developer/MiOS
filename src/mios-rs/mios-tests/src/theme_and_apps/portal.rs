// AI-hint: Tests of the real document portal: launches restart it once, and two portals cannot share a runtime folder. Each runs on a private bus with private folders, never on the user's.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tools/native/mios-gen/src/app_preflight.rs, usr/lib/systemd/user/xdg-document-portal.service.d/10-mios-restart.conf, src/mios-rs/mios-tests/src/theme_and_apps/flatpak.rs
use super::*;
use serde_json::{json, Value};
use std::os::unix::{fs::DirBuilderExt, net::UnixStream};
use std::process::{Child, Command, Stdio};

const PORTAL: &str = "/usr/libexec/xdg-document-portal";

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

/// Whether one of two portals gave up the shared folder: an older second one unmounts the first ("Fuse filesystem
/// unmounted", 21), one of 1.22 refuses to start ("in use by another instance", 6).
fn one_portal_left(ended: [Option<i32>; 2]) -> bool {
    matches!(ended, [Some(21), None] | [None, Some(6)])
}

/// Private buses and portals in a temporary folder. Dropping it ends them and removes their mounts.
struct Lab {
    tree: Tree,
    programs: Vec<Child>,
    runtimes: Vec<PathBuf>,
}
impl Lab {
    fn new() -> Fallible<Lab> {
        needs(&[PORTAL, "/dev/fuse", "dbus-daemon", "fusermount3", "gdbus"])?;
        Ok(Lab {
            // Not TMPDIR: a socket path has at most 108 bytes.
            tree: Tree(tempfile::tempdir_in("/var/tmp")?),
            programs: Vec::new(),
            runtimes: Vec::new(),
        })
    }
    fn runtime(&mut self, name: &str) -> PathBuf {
        let path = self.tree.at(name);
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        self.runtimes.push(path.clone());
        path
    }
    fn start(&mut self, bus: &str, runtime: &Path, program: &str, args: &[&str]) {
        let mut command = Command::new(program);
        command.args(args).env_clear();
        command.env("PATH", std::env::var_os("PATH").unwrap());
        command.env("HOME", self.tree.at(bus));
        command.env("DBUS_SESSION_BUS_ADDRESS", self.address(bus));
        command.env("XDG_RUNTIME_DIR", runtime).stdin(Stdio::null());
        command.stdout(Stdio::null()).stderr(Stdio::null());
        self.programs.push(command.spawn().unwrap());
    }
    fn address(&self, bus: &str) -> String {
        format!("unix:path={}/bus", self.tree.at(bus).display())
    }
    /// The bus gives its environment to what it starts, so it is born with the private runtime folder.
    fn bus(&mut self, name: &str, runtime: &Path) {
        let home = self.tree.at(name);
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
    let t = &lab.tree;
    let stand_in = |name, script| stand_in(t.0.path(), name, script).display().to_string();
    let mut policy = setting(&["desktop", "launch"]).clone();
    policy["overall_timeout_ms"] = 5000.into();
    policy["probe_timeout_ms"] = 3000.into();
    policy["systemctl_program"] = stand_in("restart", restart).into();
    policy["flatpak_program"] = stand_in("flatpak", flatpak).into();
    let policy = toml::toml! { desktop = { launch = policy } };
    t.put("root/usr/share/mios/referenced_names.txt", "");
    t.put("root/usr/share/mios/mios.toml", &policy.to_string());
    let check = |args: &[&str]| {
        let check = native("mios-gen").args(["app-preflight", "--root"]);
        let check = check.args([t.at("root")]).args(args).limit(8);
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
    let calls = t.get("restart.calls");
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
            // Programs 1 and 3 are the portals; 0 and 2 their buses.
            let mut ended = || {
                [1, 3].map(|at| {
                    let status = lab.programs[at].try_wait().unwrap();
                    status.and_then(|status| status.code())
                })
            };
            wait(5, || ended() != [None, None]);
            thread::sleep(Duration::from_secs(1));
            let ended = ended();
            assert!(one_portal_left(ended), "{ended:?}");
            // The portal that stays still serves the folder.
            assert!(ended[0].is_some() || mounted(&mine));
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
    assert!(one_portal_left([Some(21), None]) && one_portal_left([None, Some(6)]));
    assert!(!one_portal_left([None, None]) && !one_portal_left([Some(21), Some(6)]));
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
