// AI-hint: Tests: start-up health checks, rollback and recovery: runs the shipped greenboot scripts with every system path and program replaced by a stand-in.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/lib/greenboot, usr/libexec/mios/mios-boot-checks, automation/78-greenboot.sh, src/mios-rs/miosd/src/healthcheck.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    thread,
};

const CHECKS: &str = "usr/lib/greenboot/check";
const AI_PLANE: &str = "usr/lib/greenboot/check/wanted.d/40-mios-ai-plane.sh";
const HARDWARE: &str = "usr/lib/greenboot/check/wanted.d/20-hardware-degrade.sh";
const HEALTH: &str = "usr/lib/greenboot/check/wanted.d/45-mios-healthcheck.sh";
const COMPOSEFS: &str = "usr/lib/greenboot/check/required.d/10-mios-composefs.sh";
/// Nothing listens on this port.
const CLOSED: u16 = 1;

/// A copy of a shipped script in which these texts, mostly system paths, are replaced.
fn copy(script: &str, to: &Path, swaps: &[(&str, String)]) -> PathBuf {
    let body = swaps.iter().fold(text(script).to_owned(), |body, swap| {
        assert!(body.contains(swap.0), "{script} no longer has {}", swap.0);
        body.replace(swap.0, &swap.1)
    });
    stand_in(
        to.parent().unwrap(),
        to.file_name().unwrap().to_str().unwrap(),
        &body,
    )
}

/// A web server that answers every request with 200, and its port.
fn serve() -> u16 {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    thread::spawn(move || {
        for client in server.incoming().flatten() {
            let mut client = client;
            BufReader::new(&client).read_line(&mut String::new()).ok();
            client.write_all(b"HTTP/1.0 200 OK\r\n\r\n{}").ok();
        }
    });
    port
}

fn names(path: &[&str]) -> Vec<&'static str> {
    let list = setting(path).as_array().unwrap();
    list.iter().map(|name| name.as_str().unwrap()).collect()
}

/// Fails, with the whole output, unless the program ended well exactly when `good` and said all of `said`.
fn ended(done: &Done, good: bool, said: &[&str]) -> Check {
    let all = format!("exit {}\n{}{}", done.code, done.out, done.err);
    if (done.code == 0) != good {
        return Err(format!(
            "expected {}: {all}",
            if good { "success" } else { "failure" }
        )
        .into());
    }
    has(&all, said).map_err(|e| format!("{e}\n{all}").into())
}

/// The composefs check on a made-up host, with nothing but the stand-ins on PATH.
fn composefs(host: [bool; 5], mount: &str) -> Result<Done, Box<dyn Error>> {
    let [booted, corrupt, verity, info, sealed] = host;
    let dir = tempfile::tempdir()?;
    let (root, bin) = (dir.path(), dir.path().join("bin"));
    fs::create_dir(&bin)?;
    let path = std::env::var_os("PATH").unwrap();
    for tool in ["bash", "grep"] {
        let mut found = std::env::split_paths(&path).map(|dir| dir.join(tool));
        std::os::unix::fs::symlink(found.find(|p| p.is_file()).unwrap(), bin.join(tool))?;
    }
    if booted {
        write(&root.join("booted"), "");
    }
    let mode = if verity { "verity" } else { "yes" };
    write(
        &root.join("prepare.conf"),
        &format!("[composefs]\nenabled = {mode}\n"),
    );
    stand_in(
        root,
        "verify",
        &format!("#!/bin/sh\necho probed\nexit {}\n", corrupt as u8),
    );
    stand_in(&bin, "mount", &format!("#!/bin/sh\necho '{mount}'\n"));
    stand_in(
        &bin,
        "fsverity",
        &format!("#!/bin/sh\nexit {}\n", !sealed as u8),
    );
    if info {
        stand_in(&bin, "composefs-info", "#!/bin/sh\n");
    }
    let at = |name: &str| root.join(name).display().to_string();
    let swaps = [
        ("/run/ostree-booted", at("booted")),
        ("/usr/lib/ostree/prepare-root.conf", at("prepare.conf")),
        ("/usr/libexec/mios/verify-root.sh", at("verify")),
    ];
    let check = copy(COMPOSEFS, &root.join("check.sh"), &swaps);
    run("bash").args([check]).env("PATH", bin).done()
}

/// What the AI plane check finds on a made-up host.
struct Host {
    /// The resolver's answer: the merged settings and the exported names.
    resolved: Value,
    /// /run/mios/blade.env.
    blade: String,
    /// The capability markers in /etc/mios/blade.d; None without that folder.
    markers: Option<&'static [&'static str]>,
    /// The settings that name the core units, and `UNIT=STATE` for each unit that is not simply enabled.
    core: String,
    states: &'static str,
}
impl Host {
    fn new() -> Host {
        Host {
            resolved: json!({
                "merged": {"greenboot": {"critical_services": ["agent-pipe"]}},
                "exports": {"MIOS_PORTS_AGENT_PIPE": "14567", "MIOS_GREENBOOT_PROBE_AGENT_PIPE_KIND": "http",
                    "MIOS_GREENBOOT_PROBE_AGENT_PIPE_PATH": "/health"},
            }),
            blade: "MIOS_BLADE_AUTH_POSTURE=\"local\"\nMIOS_BLADE_AI_ENDPOINT=\"http://localhost:${MIOS_PORTS_AGENT_PIPE}/v1\"\n".into(),
            markers: None,
            core: "[units.\"mios-a.service\".Install]\nWantedBy = \"multi-user.target\"\n[units.\"mios-b.timer\".Install]\nWantedBy = \"timers.target\"\n[units.\"mios-root.target\".Unit]\nDescription = \"root\"\n[units.\"mios-c.service.d/10-x.conf\".Service]\nEnvironment = \"A=1\"\n".into(),
            states: "",
        }
    }
    fn services(&mut self, names: &[&str]) {
        self.resolved["merged"]["greenboot"]["critical_services"] = json!(names);
    }
    fn export(&mut self, name: &str, value: impl ToString) {
        self.resolved["exports"][name] = json!(value.to_string());
    }
    /// This host offloads to the blade at `endpoint`.
    fn offload(&mut self, endpoint: &str) {
        self.blade = format!("MIOS_BLADE_AUTH_POSTURE=armed\nMIOS_BLADE_AI_ENDPOINT={endpoint}\n");
    }
    /// Runs the whole shipped check. Also gives the connections it tried, one per line.
    fn check(&self) -> Result<(Done, String), Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        let (root, bin) = (dir.path(), dir.path().join("bin"));
        let at = |name: &str| root.join(name).display().to_string();
        let tried = at("tried");
        write(&root.join("resolved"), &self.resolved.to_string());
        write(&root.join("blade.env"), &self.blade);
        write(&root.join("core.toml"), &self.core);
        write(&root.join("states"), self.states);
        write(&root.join("tried"), "");
        write(
            &root.join("units/mios-pgvector.service.d/50-blade-service-plane.conf"),
            "[Unit]\n",
        );
        if let Some(markers) = self.markers {
            fs::create_dir(root.join("markers"))?;
            markers
                .iter()
                .for_each(|name| write(&root.join("markers").join(name), ""));
        }
        let resolver = stand_in(
            &bin,
            "resolver",
            &format!("#!/bin/sh\ncat {}\n", at("resolved")),
        );
        stand_in(
            &bin,
            "curl",
            &format!("#!/bin/sh\necho \"$*\" >> {tried}\nprintf 200\n"),
        );
        // The one blade that answers by name is [::1]:8700; every other name does not.
        stand_in(&bin, "timeout", &format!("#!/bin/sh\necho \"$*\" >> {tried}\ncase \"$*\" in *tcp/::1/8700*) exit 0;; */blade-01/*) exit 1;; esac\nshift\nexec \"$@\"\n"));
        stand_in(&bin, "systemctl", &format!("#!/bin/sh\nfor unit; do :; done\nstate=$(sed -n \"s/^$unit=//p\" {})\ncase \"$1 $2 $state\" in\n'show -p not-found') echo not-found;;\nshow*) echo loaded;;\n*--quiet*) [ -z \"$state\" ];;\n*) echo \"${{state:-enabled}}\";;\nesac\n", at("states")));
        let swaps = [
            (
                "/usr/libexec/mios/mios-resolver",
                resolver.display().to_string(),
            ),
            ("/run/mios/blade.env", at("blade.env")),
            ("/usr/lib/systemd/system/", at("units/")),
            ("/etc/mios/blade.d", at("markers")),
            ("\nTIMEOUT=60 ", "\nTIMEOUT=0 ".into()),
        ];
        let done = run("bash")
            .args(["-C".into(), copy(AI_PLANE, &root.join("check.sh"), &swaps)])
            .env("MIOS_CORE_UNITS_SSOT", at("core.toml"))
            .path_first(&bin)
            .done()?;
        Ok((done, fs::read_to_string(tried)?))
    }
}

/// The diff-bake check and, if it fails, the rollback hook, while only `active` runs.
fn diff_bake(
    dir: &Path,
    active: &str,
    pending: bool,
) -> Result<(Done, Option<Done>), Box<dyn Error>> {
    let at = |name: &str| dir.join(name).display().to_string();
    write(&dir.join("mios.toml"), "[greenboot]\ncritical_services = [\"alpha\"]\n[greenboot.probe]\nalpha = { unit = \"alpha.service\" }\n");
    write(&dir.join("etc/edit.conf"), "x");
    // The image ships both folders, so the scripts must accept that they exist.
    for folder in ["state/etc-restore", "diff/quarantine"] {
        fs::create_dir_all(dir.join(folder))?;
    }
    if pending {
        write(&dir.join("diff/pending-1"), "d");
    }
    let bin = dir.join("bin");
    stand_in(
        &bin,
        "systemctl",
        &format!("#!/bin/sh\nfor unit; do :; done\n[ \"$unit\" = {active} ]\n"),
    );
    stand_in(
        &bin,
        "bootc",
        &format!(
            "#!/bin/sh\necho \"$*\" >> {}\n[ \"$1\" != status ] || echo '{}'\n",
            at("bootc.log"),
            r#"{"status": {"booted": {"image": {"imageDigest": "sha256:bad"}}, "rollback": {"image": {"imageDigest": "sha256:good"}}}}"#
        ),
    );
    let script = |path: &str| {
        run("bash")
            .args([path])
            .path_first(&bin)
            .env("GREENBOOT_FORCE", "1")
            .env("MIOS_GB_STATE_DIR", at("state"))
            .env("MIOS_GB_TOML", at("mios.toml"))
            .env("MIOS_GB_OVERLAYS", at("none.toml"))
            .env("MIOS_GB_ETC", at("etc"))
            .env("MIOS_GB_DIFF_DIR", at("diff"))
            .done()
    };
    let check = script("usr/lib/greenboot/check/required.d/60-mios-diff-bake-verify.sh")?;
    let failed = check.code != 0;
    let rollback = failed.then(|| script("usr/lib/greenboot/fail.d/60-mios-diff-rollback.sh"));
    Ok((check, rollback.transpose()?))
}

/// The hardware check on a made-up host, its log in `dir`, its database client a stand-in that records its arguments.
fn hardware(dir: &Path, args: &[&str]) -> Result<Done, Box<dyn Error>> {
    let (bin, at) = (dir.join("bin"), |name: &str| {
        dir.join(name).display().to_string()
    });
    for quiet in ["ip", "aplay", "systemd-cat", "logger", "sudo"] {
        stand_in(&bin, quiet, "#!/bin/sh\n");
    }
    let database = stand_in(
        &bin,
        "psql",
        &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n", at("sql")),
    );
    let swaps = [
        (
            "/workspaces/MiOS/usr/libexec/mios/mios-pg-query",
            at("none"),
        ),
        (
            "/usr/libexec/mios/mios-pg-query",
            database.display().to_string(),
        ),
        ("/var/log/mios-hardware-degrade.log", at("log")),
    ];
    // bash reads the copy: running a file just written can fail as "text file busy" beside other cases.
    run("bash")
        .args([copy(HARDWARE, &dir.join("check.sh"), &swaps)])
        .args(args)
        .env("MIOS_SYSFS_NET_DIR", at("net"))
        .env("MIOS_ASOUND_CARDS_FILE", at("cards"))
        .env("MIOS_DEV_DRI_DIR", at("dri"))
        .env("MIOS_SYSFS_DRM_DIR", at("drm"))
        .path_first(&bin)
        .done()
}

/// `miosd healthcheck` through the shipped check, with these answers of `systemctl show`.
fn healthcheck(units: &str, port: u16) -> Result<Done, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name).display().to_string();
    write(&dir.path().join("mios.toml"), "[ports]\nhermes = 1\n[greenboot.healthcheck]\ncore_units = [\"core.service\"]\nhermes_unit = \"hermes.service\"\nwait_secs = 0\n");
    stand_in(dir.path(), "systemctl", &format!("#!/bin/sh\nfor unit; do :; done\ncase $unit in\n{units}\n*) printf 'not-found\\ninactive\\n';;\nesac\n"));
    let native = repo().join("tools/lib/native.sh");
    stand_in(
        dir.path(),
        "miosd",
        &format!("#!/bin/sh\nexec bash {} miosd \"$@\"\n", native.display()),
    );
    let swaps = [("/usr/bin/miosd", at("miosd"))];
    run("bash")
        .args([copy(HEALTH, &dir.path().join("check.sh"), &swaps)])
        .env("MIOS_HEALTHCHECK_SSOT", at("mios.toml"))
        .env("MIOS_HEALTHCHECK_SYSTEMCTL", at("systemctl"))
        .env("MIOS_PORT_HERMES", port.to_string())
        .done()
}

/// The program miosd with its state in `state`.
fn daemon(args: &[&str], state: &Path) -> Run {
    native("miosd").args(args).env("STATE_DIRECTORY", state)
}

const CASES: &[Case] = &[
    ("the settings list exactly the checks that ship, and each one parses", || {
        for kind in ["required", "wanted"] {
            let mut listed = names(&["greenboot", kind, "scripts"]);
            listed.sort_unstable();
            let folder = format!("{CHECKS}/{kind}.d/");
            let shipped = files(&format!("^{folder}"));
            let found: Vec<_> = shipped.iter().map(|path| &path[folder.len()..]).collect();
            assert_eq!(listed, found, "{kind}");
            for path in shipped {
                assert!(text(path).starts_with("#!/"), "{path} has no interpreter line");
                run("bash").args(["-n", path]).ok()?;
            }
        }
        for path in [HARDWARE, HEALTH] {
            let mode = fs::metadata(repo().join(path))?.permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "{path} is not executable");
        }
        Ok(())
    }),
    ("a check of the AI plane or the database never decides over a rollback", || {
        for app in ["40-mios-ai-plane.sh", "45-mios-healthcheck.sh", "55-mios-db-check.sh"] {
            assert!(names(&["greenboot", "wanted", "scripts"]).contains(&app), "{app}");
            assert!(!names(&["greenboot", "required", "scripts"]).contains(&app), "{app}");
        }
        assert!(!names(&["greenboot", "required", "forbidden_markers"]).is_empty());
        native("mios-gate").args(["greenboot"]).ok()?;
        Ok(())
    }),
    ("the health settings name services, core units, the gateway and three attempts", || {
        assert!(names(&["greenboot", "critical_services"]).len() >= 3);
        assert!(!names(&["greenboot", "healthcheck", "core_units"]).is_empty());
        assert_ne!(setting(&["greenboot", "healthcheck", "hermes_unit"]).as_str(), Some(""));
        assert_eq!(setting(&["greenboot", "blade_reachability_critical"]).as_bool(), Some(false));
        let attempts = setting(&["greenboot", "max_boot_attempts"]).as_integer().unwrap();
        assert_eq!(attempts, 3);
        for conf in ["usr/lib/greenboot/greenboot.conf", "etc/greenboot/greenboot.conf"] {
            let line = format!("GREENBOOT_MAX_BOOT_ATTEMPTS={attempts}");
            assert!(text(conf).lines().any(|found| found == line), "{conf}");
        }
        Ok(())
    }),
    ("the recovery entry of the boot menu starts a kernel with its own initramfs", || {
        assert_eq!(setting(&["boot", "grub", "recovery_kernel"]).as_str(), Some("profile"));
        Ok(())
    }),
    ("the image build turns the installed greenboot services on and makes the checks executable", || {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name);
        write(&at("lib/systemd/system/greenboot-healthcheck.service"), "[Unit]\n");
        let checks = ["lib/greenboot/check/required.d/a.sh", "etc/greenboot/check/required.d/b.sh", "etc/greenboot/check/wanted.d/c.sh"];
        for check in checks {
            write(&at(check), "#!/bin/sh\n");
        }
        let root = dir.path().display();
        let swaps = [
            ("=/usr/lib/", format!("={root}/lib/")),
            ("\"/usr/lib/", format!("\"{root}/lib/")),
            (" /usr/lib/greenboot", format!(" {root}/lib/greenboot")),
            (" /etc/", format!(" {root}/etc/")),
        ];
        let script = copy("automation/78-greenboot.sh", &at("automation/78-greenboot.sh"), &swaps);
        for shared in ["automation/lib", "usr", "tools"] {
            std::os::unix::fs::symlink(repo().join(shared), at(shared))?;
        }
        let done = run("bash").args([script]).done()?;
        ended(&done, true, &["Enabled greenboot-healthcheck.service", "greenboot-set-rollback-trigger.service not installed"])?;
        let wants = at("lib/systemd/system/multi-user.target.wants");
        assert!(wants.join("greenboot-healthcheck.service").is_file());
        assert_eq!(fs::read_dir(wants)?.count(), 1);
        for check in checks {
            run(at(check)).ok().map_err(|e| format!("{check}: {e}"))?;
        }
        Ok(())
    }),
    ("only a failed required check turns the boot red", || {
        for (required, wanted) in [(0, 0), (1, 0), (0, 1)] {
            let dir = tempfile::tempdir()?;
            let (root, at) = (dir.path().display(), |name: &str| dir.path().join(name));
            let script = |folder: &str, body: String| {
                stand_in(&at(&format!("usr/lib/greenboot/{folder}")), "10-x.sh", &format!("#!/bin/sh\n{body}\n"));
            };
            script("check/required.d", format!("exit {required}"));
            script("check/wanted.d", format!("exit {wanted}"));
            script("green.d", format!("echo green >> {root}/ran"));
            script("red.d", format!("echo red >> {root}/ran"));
            fs::create_dir_all(at("etc/motd.d"))?;
            stand_in(&at("bin"), "grub2-editenv", &format!("#!/bin/sh\necho \"$*\" >> {root}/grub\n"));
            let swaps = ["/usr/lib/greenboot", "/etc/greenboot", "/etc/motd.d", "/run/ostree-booted", "/boot/loader"]
                .map(|path| (path, format!("{root}{path}")));
            let runner = copy("usr/libexec/mios/mios-boot-checks", &at("runner"), &swaps);
            let done = run("bash").args([runner]).path_first(&at("bin")).done()?;
            let good = required == 0;
            ended(&done, good, &[])?;
            assert_eq!(fs::read_to_string(at("ran"))?, if good { "green\n" } else { "red\n" });
            assert_eq!(fs::read_to_string(at("grub"))?.contains("boot_success=1"), good);
            has(&fs::read_to_string(at("etc/motd.d/boot-status"))?, &[if good { "GREEN" } else { "RED" }])?;
        }
        Ok(())
    }),
    ("the composefs check fails for a corrupt, inactive or unsealed root, and only on an image boot", || {
        for bits in 0..64u8 {
            let [booted, corrupt, verity, info, sealed, mounted] = std::array::from_fn(|i| bits >> i & 1 == 1);
            let mount = if mounted { "x on / type composefs (ro)" } else { "x on / type xfs (rw)" };
            let done = composefs([booted, corrupt, verity, info, sealed], mount)?;
            let good = !booted || !corrupt && (!verity || mounted && (!info || sealed));
            let mut said = vec!["skipping ostree composefs check"];
            if booted {
                said = vec!["probed", if verity { "composefs verity is enabled" } else { "composefs verity not requested" }];
                if verity {
                    said.push(if mounted { "root is mounted as composefs" } else { "composefs requested but not active" });
                }
                if verity && mounted && info {
                    said.push(if sealed { "fsverity is active" } else { "fsverity missing on critical binary" });
                }
            } else {
                lacks(&done.out, &["composefs verity"])?;
            }
            ended(&done, good, &said).map_err(|e| format!("host {bits:06b}: {e}"))?;
        }
        Ok(())
    }),
    ("composefs is recognised as a source of an overlay and as a file system type", || {
        for (mount, active) in [
            ("composefs on / type overlay (ro,relatime,lowerdir+=/run/ostree/.private/cfsroot-lower,verity=require)", true),
            ("composefs on / type composefs (ro)", true),
            ("/dev/mapper/root on / type xfs (rw)", false),
            ("overlay on / type overlay (rw,lowerdir=/a,upperdir=/b)", false),
            ("overlay on /var/lib/containers/x type overlay (rw)", false),
        ] {
            let done = composefs([true, false, true, false, true], mount)?;
            ended(&done, active, &[]).map_err(|e| format!("{mount}: {e}"))?;
        }
        Ok(())
    }),
    ("the composefs check has no shellcheck warnings", || {
        if !installed("shellcheck") {
            return skip("needs shellcheck");
        }
        run("shellcheck").args(["--severity=warning", COMPOSEFS]).ok()?;
        Ok(())
    }),
    ("a self-built update with a dead service is rolled back, and /etc is kept", || {
        let dir = tempfile::tempdir()?;
        let (check, rollback) = diff_bake(dir.path(), "other.service", true)?;
        ended(&check, false, &["alpha.service not active"])?;
        ended(&rollback.unwrap(), true, &["queued=true"])?;
        assert!(fs::read_to_string(dir.path().join("bootc.log"))?.lines().any(|call| call == "rollback"));
        let events = fs::read_to_string(dir.path().join("state/rollback-events.jsonl"))?;
        let event: Value = serde_json::from_str(events.lines().last().unwrap())?;
        for (key, value) in [
            ("rollback_queued", json!(true)),
            ("etc_saved", json!(true)),
            ("failed_deployment", json!("sha256:bad")),
            ("restore_deployment", json!("sha256:good")),
            ("quarantined", json!(["pending-1"])),
        ] {
            assert_eq!(event[key], value, "{key}");
        }
        has(event["reason"].as_str().unwrap(), &["alpha"])?;
        assert!(!dir.path().join("diff/pending-1").exists(), "the bad update would be tried again");
        let archive = event["etc_restore_archive"].as_str().unwrap();
        has(&run("tar").args(["-tzf", archive]).ok()?, &["etc/edit.conf"])
    }),
    ("a healthy update, or a boot without one, changes nothing", || {
        for (active, pending, said) in [
            ("alpha.service", true, "alpha.service active"),
            ("other.service", false, "no pending diff-bake"),
        ] {
            let dir = tempfile::tempdir()?;
            let (check, _) = diff_bake(dir.path(), active, pending)?;
            ended(&check, true, &[said])?;
            assert!(!dir.path().join("state/diff-bake-failure").exists());
            assert!(!dir.path().join("bootc.log").exists());
        }
        Ok(())
    }),
    ("broken hardware is reported and logged but never fails the boot", || {
        for part in ["network", "audio", "display", "all"] {
            let dir = tempfile::tempdir()?;
            let done = hardware(dir.path(), &["--mock-degrade", part])?;
            let all = ["network", "audio", "display"];
            let bad: Vec<_> = all.into_iter().filter(|p| [p, "all"].contains(&part)).collect();
            ended(&done, true, &["[greenboot-hardware]", &format!("DEGRADED [subsystems: {}]", bad.join(","))])?;
            let log = fs::read_to_string(dir.path().join("log"))?;
            let event: Value = serde_json::from_str(log.split_once("EVENT_JSON: ").unwrap().1)?;
            assert_eq!(event["policy"], "degrade-not-refuse");
            assert_eq!(event["action"], "log_and_promote");
            assert_eq!(event["overall_status"], "degraded");
            assert_eq!(event["event_type"], "hardware_degraded");
            assert_eq!(event["degraded_count"], bad.len());
            assert!(event["timestamp"].is_string());
            for name in all {
                let found = &event["subsystems"][name];
                assert_eq!(found["status"], if bad.contains(&name) { "degraded" } else { "healthy" }, "{part}: {name}");
                assert_ne!(found["details"].as_str().unwrap(), "");
            }
            // The same record reaches the database, whole.
            let sql = fs::read_to_string(dir.path().join("sql"))?;
            let sent = sql.split_once("20-hardware-degrade.sh', '").ok_or("no record")?.1;
            let sent = sent.split_once("'::jsonb").ok_or("no end")?.0;
            assert_eq!(serde_json::from_str::<Value>(sent)?, event);
        }
        Ok(())
    }),
    ("the hardware check reads the network, sound and display devices", || {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name);
        ended(&hardware(dir.path(), &["--dry-run"])?, true, &["DEGRADED [subsystems: network,audio,display]"])?;
        assert!(!at("log").exists() && !at("sql").exists(), "a dry run writes nothing");
        write(&at("net/eth0/operstate"), "up\n");
        write(&at("cards"), " 0 [PCH            ]: HDA-Intel - HDA Intel PCH\n");
        write(&at("dri/card0"), "");
        ended(&hardware(dir.path(), &[])?, true, &["[greenboot-hardware]", "NOMINAL"])?;
        has(&fs::read_to_string(at("log"))?, &["[NOMINAL]"])?;
        write(&at("net/eth0/operstate"), "down\n");
        ended(&hardware(dir.path(), &[])?, true, &["DEGRADED [subsystems: network]"])
    }),
    ("the hardware check explains itself and passes its own simulation", || {
        let dir = tempfile::tempdir()?;
        for (args, said) in [("-h", "Usage:"), ("--help", "Usage:"), ("--mock", "5 passed, 0 failed")] {
            ended(&hardware(dir.path(), &[args])?, true, &[said])?;
        }
        ended(&hardware(dir.path(), &["--nonsense"])?, false, &["Unknown argument"])
    }),
    ("the AI plane check probes each critical service at its own unit, port and path", || {
        let mut host = Host::new();
        let services = names(&["greenboot", "critical_services"]);
        host.services(&services);
        host.resolved["exports"] = json!({});
        for (name, probe) in setting(&["greenboot", "probe"]).as_table().unwrap() {
            for (key, value) in probe.as_table().unwrap() {
                let export = format!("MIOS_GREENBOOT_PROBE_{name}_{key}").to_uppercase();
                host.export(&export, value.as_str().unwrap());
            }
        }
        let ports = [CLOSED, serve(), serve(), serve()];
        for (name, port) in ["AGENT_PIPE", "LLM_LIGHT", "PGVECTOR", "HERMES"].iter().zip(ports) {
            host.export(&format!("MIOS_PORTS_{name}"), port);
        }
        let (done, tried) = host.check()?;
        let [front, light, database, hermes] = ports;
        let wanted = [
            format!("mios-agent-pipe.service: probing http 127.0.0.1:{front}/v1/models"),
            format!("mios-llm-light.service: probing tcp 127.0.0.1:{light}"),
            format!("mios-pgvector.service: probing tcp 127.0.0.1:{database}"),
            format!("hermes-worker.service: probing tcp 127.0.0.1:{hermes}"),
        ];
        let probed: Vec<_> = done.out.lines().filter_map(|line| line.strip_prefix("[mios-greenboot] ")).filter(|line| line.contains(": probing")).collect();
        assert_eq!(probed, wanted);
        ended(&done, true, &["AI plane healthy"])?;
        has(&tried, &[&format!("http://127.0.0.1:{front}/v1/models")])?;
        host.export("MIOS_PORTS_PGVECTOR", CLOSED);
        ended(&host.check()?.0, false, &["FAIL: mios-pgvector.service did not answer"])
    }),
    ("a service that this blade does not run is not probed", || {
        for (markers, probed) in [
            (Some(&[][..]), false),
            (Some(&["service-plane"][..]), true),
            (None, true), // nothing decided the role yet, so everything is probed
        ] {
            let mut host = Host::new();
            host.services(&["pgvector", "agent-pipe"]);
            host.export("MIOS_PORTS_PGVECTOR", CLOSED);
            host.markers = markers;
            let (done, tried) = host.check()?;
            ended(&done, !probed, &["mios-agent-pipe.service: healthy"])?;
            assert_eq!(tried.contains("tcp/127.0.0.1/1"), probed, "{markers:?}");
            assert_eq!(done.out.contains("mios-pgvector.service not activated"), !probed);
        }
        Ok(())
    }),
    ("the AI plane check refuses settings it cannot resolve, and never runs them", || {
        let probes = |host: Host| host.check().map(|(done, tried)| (done, !tried.is_empty()));
        let (done, probed) = probes(Host::new())?;
        ended(&done, true, &["14567/health", "AI plane healthy"])?;
        assert!(probed);
        let mut empty = Host::new();
        empty.services(&[]);
        let (done, probed) = probes(empty)?;
        ended(&done, true, &["explicitly empty"])?;
        assert!(!probed);
        let mut missing = Host::new();
        missing.resolved["merged"]["greenboot"] = json!({});
        let mut unknown = Host::new();
        unknown.blade = unknown.blade.replace("AGENT_PIPE", "UNKNOWN");
        let dir = tempfile::tempdir()?;
        let planted = dir.path().join("ran");
        let mut command = Host::new();
        command.blade = format!("MIOS_BLADE_AI_ENDPOINT=\"$(touch {})\"\n", planted.display());
        for host in [missing, unknown, command] {
            let (done, probed) = probes(host)?;
            ended(&done, false, &["cannot resolve"])?;
            assert!(!probed && !planted.exists());
        }
        Ok(())
    }),
    ("an unreachable blade is only recorded, unless the settings make it critical", || {
        let port = serve();
        let mut host = Host::new();
        host.export("MIOS_PORTS_BLADE", port);
        host.offload("'http://127.0.0.1:${MIOS_PORTS_BLADE}/v1'");
        ended(&host.check()?.0, true, &[&format!("blade 127.0.0.1:{port} reachable")])?;
        host.offload(&format!("http://127.0.0.1:{CLOSED}/v1"));
        for (critical, good) in [("", true), ("False", true), ("true", false), ("ON", false)] {
            host.export("MIOS_GREENBOOT_BLADE_REACHABILITY_CRITICAL", critical);
            let (done, _) = host.check()?;
            ended(&done, good, &["blade 127.0.0.1:1 UNREACHABLE"])?;
            assert_eq!(done.out.contains("RECORDED, not critical"), good, "{critical}");
        }
        Ok(())
    }),
    ("the blade's address is read from any form of endpoint", || {
        for (endpoint, said, connected) in [
            ("http://blade-01:8700/v1", "blade blade-01:8700 UNREACHABLE", "/blade-01/8700"),
            ("https://blade-01/v1", "blade blade-01:443 UNREACHABLE", "/blade-01/443"),
            ("http://blade-01/v1", "blade blade-01:80 UNREACHABLE", "/blade-01/80"),
            ("http://[::1]:8700/v1", "blade [::1]:8700 reachable", "/::1/8700"),
        ] {
            let mut host = Host::new();
            host.offload(endpoint);
            let (done, tried) = host.check()?;
            ended(&done, true, &[said])?;
            has(&tried, &[connected])?;
        }
        for blade in [&Host::new().blade, ""] {
            let mut host = Host::new();
            host.blade = blade.into();
            let (done, tried) = host.check()?;
            ended(&done, true, &["nothing off-box to reach"])?;
            lacks(&tried, &["/dev/tcp"])?;
        }
        Ok(())
    }),
    ("a masked or missing core unit fails the check, a unit outside the core does not", || {
        for (states, good, said) in [
            ("", true, "2 checked"),
            ("mios-b.timer=masked", true, "2 checked"),
            ("mios-a.service=disabled", true, "disabled (role-gated)"),
            ("mios-a.service=masked", false, "core unit mios-a.service is-enabled=masked"),
            ("mios-root.target=not-found", false, "core unit mios-root.target LoadState=not-found"),
        ] {
            let mut host = Host::new();
            host.states = states;
            ended(&host.check()?.0, good, &[said])?;
        }
        let mut host = Host::new();
        host.core = "[x]\na = 1\n".into();
        ended(&host.check()?.0, false, &["yielded no core units"])?;
        host.core = text("usr/share/mios/mios.toml").into();
        ended(&host.check()?.0, true, &["core units loadable"])
    }),
    ("the boot health check fails for a dead gateway or core unit and skips absent ones", || {
        let up = |unit: &str| format!("{unit}) printf 'loaded\\nactive\\n';;");
        let both = up("core.service|hermes.service");
        ended(&healthcheck(&both, serve())?, true, &["Hermes answers"])?;
        ended(&healthcheck(&both, CLOSED)?, false, &["Hermes did not answer"])?;
        let dead = "core.service) printf 'loaded\\ninactive\\n';;";
        ended(&healthcheck(dead, CLOSED)?, false, &["core.service installed but not active"])?;
        ended(&healthcheck("", CLOSED)?, true, &["skip core.service", "skip hermes.service"])
    }),
    ("the rollback command explains itself, rehearses without a trace and wants a target", || {
        let state = tempfile::tempdir()?;
        let rollback = |arg: &str| daemon(&["bootc-rollback", arg], state.path());
        has(&rollback("--help").ok()?, &["Inspect, dry-run, or execute atomic bootc rollback", "--check", "--dry-run"])?;
        has(&rollback("--dry-run").ok()?, &["/var persistence verified", "Simulating atomic bootc rollback", "0 state alterations"])?;
        assert_eq!(fs::read_dir(state.path())?.count(), 0);
        has(&rollback("--check").env("MIOS_TEST_ROLLBACK_AVAILABLE", "1").ok()?, &["verified and armed for recovery"])?;
        rollback("--check").env("MIOS_TEST_FAIL_NO_ROLLBACK", "1").refused("No rollback deployment available")?;
        Ok(())
    }),
    ("the core health check needs a state folder it can write to", || {
        let state = tempfile::tempdir()?;
        // Past these two lines it checks the installed programs, which only a MiOS host has.
        let done = daemon(&["greenboot"], state.path()).done()?;
        has(&done.out, &["/var persistence & writability verified", "mios.toml accessibility verified"])?;
        assert_eq!(done.out.contains("SUCCESS: Core OS and SSOT health verified"), done.code == 0);
        daemon(&["greenboot"], Path::new("/dev/null/mios")).refused("/dev/null/mios is not writable")?;
        Ok(())
    }),
];
#[test]
fn cases() {
    table(CASES);
}
