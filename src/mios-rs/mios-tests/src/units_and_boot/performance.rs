// AI-hint: Tests: power, heat, clocks and memory pressure, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const VENDOR: &str = "usr/share/mios/mios.toml";
const REFCLOCK: &str = "poll 3 dpoll -2 offset 0 minsamples 4 prefer trust";
/// What earlier versions wrote, without the owner mark.
const LEGACY: &str = "refclock PHC /dev/ptp0 poll 3 dpoll -2 offset 0 minsamples 4 prefer trust\n";

fn read(path: impl AsRef<Path>) -> Result<String, String> {
    fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.as_ref().display()))
}

/// The shipped settings alone, without a layer of this machine.
fn vendor(run: Run) -> Run {
    run.env("MIOS_VENDOR_TOML", repo().join(VENDOR))
        .env("MIOS_VENDOR_TOML_D", repo().join("usr/lib/mios/mios.d"))
        .env("MIOS_HOST_TOML", "/nonexistent/mios.toml")
        .env("MIOS_USER_TOML", "/nonexistent/mios.toml")
}

/// A host with these PTP clocks: "ptpN=clock name", and no name or a leading "!" for no device node.
fn ptp_host(host: &Path, clocks: &[&str]) {
    for kind in ["sys", "dev"] {
        fs::remove_dir_all(host.join(kind)).ok();
        fs::create_dir_all(host.join(kind)).unwrap();
    }
    for clock in clocks {
        let (ptp, name) = clock.trim_start_matches('!').split_once('=').unwrap();
        fs::create_dir(host.join("sys").join(ptp)).unwrap();
        if !name.is_empty() {
            write(
                &host.join("sys").join(ptp).join("clock_name"),
                &format!("{name}\n"),
            );
        }
        if !clock.starts_with('!') {
            write(&host.join("dev").join(ptp), "");
        }
    }
}

fn ptp_dropin(host: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let chronyc = format!("#!/bin/sh\necho \"$@\" >>{}/chronyc\n", host.display());
    stand_in(&host.join("bin"), "chronyc", &chronyc);
    let done = run(repo().join("usr/libexec/mios/mios-chrony-ptp-dropin"))
        .env("MIOS_TOML", repo().join(VENDOR))
        .env("CHRONY_D", host.join("chrony.d"))
        .env("PTP_SYSFS_DIR", host.join("sys"))
        .env("PTP_DEV_DIR", host.join("dev"))
        .path_first(&host.join("bin"))
        .done()?;
    assert_eq!(done.code, 0, "{done:?}");
    assert!(!host.join("chronyc").exists(), "chronyd was poked");
    Ok(done.out + &done.err)
}

fn profiles() -> &'static toml::Table {
    let profiles = setting(&["host", "tuning", "profiles"]);
    profiles.as_table().unwrap()
}
fn power_rows() -> Vec<[&'static str; 3]> {
    let rows = setting(&["desktop", "topbar", "power_profiles"]);
    let field = |row: &'static toml::Value, key| row.get(key).map_or("", |v| v.as_str().unwrap());
    let rows = rows.as_array().unwrap().iter();
    rows.map(|row| ["profile", "label", "settings"].map(|key| field(row, key)))
        .collect()
}

/// Runs a unit's command where miosd fails: its fallback must write the panel's settings to `out`.
fn panel_settings(command: &str, out: &Path) -> Check {
    let engine = "#!/bin/sh\nexec tools/lib/miosd.sh mios-dotfiles-render \"$@\"\n";
    stand_in(out, "miosd", "#!/bin/sh\nexit 1\n");
    // systemd gives a system service no HOME.
    vendor(run("env").args(["-u", "HOME", "sh", "-c"]))
        .args([command.replace("/usr/libexec/", "usr/libexec/")])
        .path_first(out)
        .env("MIOS_THEME_OUT_DIR", out)
        .env("MIOS_DOTFILES_RENDER", stand_in(out, "engine", engine))
        .ok()?;
    let written: Value = serde_json::from_str(&read(out.join("theme.json"))?)?;
    let shipped = serde_json::to_value(setting(&["desktop", "topbar"]))?;
    assert_eq!(written["topbar"], shipped);
    Ok(())
}

/// The texts of a compiled gettext catalogue.
fn catalogue(mo: &[u8]) -> Vec<(String, String)> {
    let number = |at: usize| u32::from_le_bytes(mo[at..at + 4].try_into().unwrap()) as usize;
    let entry = |table: usize, row: usize| {
        let (len, at) = (
            number(number(table) + 8 * row),
            number(number(table) + 8 * row + 4),
        );
        String::from_utf8(mo[at..at + len].to_vec()).unwrap()
    };
    (0..number(8))
        .map(|row| (entry(12, row), entry(16, row)))
        .collect()
}

/// A machine to tune: GRUB, or systemd-boot entries, with stand-ins that log what is run.
fn untuned(boot: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, text: &str| write(&dir.path().join(name), text);
    file("etc/systemd/system.conf", "[Manager]\n#CPUAffinity=\n");
    file(VENDOR, text(VENDOR));
    if boot {
        for entry in ["b.conf", "a.conf", "a.conf.backup-1", "old-backup.conf"] {
            file(&format!("boot/loader/entries/{entry}"), "options quiet\n");
        }
    } else {
        file(
            "etc/default/grub",
            "GRUB_CMDLINE_LINUX_DEFAULT=\"quiet isolcpus=1,2 splash\"\n",
        );
    }
    for tool in ["bootctl", "grub-mkconfig", "systemctl"] {
        let script = format!("#!/bin/sh\necho {tool} $* >>{}/log\n", dir.path().display());
        stand_in(&dir.path().join("bin"), tool, &script);
    }
    dir
}
fn tune(rust: bool, mode: &str, root: &Path, args: &str) -> Run {
    let tool = if rust {
        native("miosd").args(["tune"])
    } else {
        run("bash").args(["usr/libexec/mios/tune-performance.sh"])
    };
    tool.args([mode, "--root"])
        .args([root])
        .args(args.split_whitespace())
        .path_first(&root.join("bin"))
}

/// Ends the process with the case.
struct Kept(Child);
impl Drop for Kept {
    fn drop(&mut self) {
        let pid = self.0.id().to_string();
        Command::new("kill").arg(pid).status().ok();
        self.0.wait().ok();
    }
}

type Log = Arc<Mutex<Vec<String>>>;
struct Power(String, Log);
#[zbus::interface(name = "org.freedesktop.UPower.PowerProfiles")]
impl Power {
    #[zbus(property)]
    fn active_profile(&self) -> String {
        self.0.clone()
    }
    #[zbus(property)]
    fn set_active_profile(&mut self, name: String) {
        self.1.lock().unwrap().push(name.clone());
        self.0 = name;
    }
    #[zbus(property)]
    fn performance_degraded(&self) -> String {
        String::new()
    }
    #[zbus(property)]
    fn active_profile_holds(
        &self,
    ) -> Vec<std::collections::HashMap<String, zbus::zvariant::Value<'_>>> {
        Vec::new()
    }
    #[zbus(property)]
    fn profiles(&self) -> Vec<std::collections::HashMap<String, zbus::zvariant::Value<'_>>> {
        ["power-saver", "balanced", "performance"]
            .map(|name| [("Profile".to_owned(), name.into())].into())
            .into()
    }
}
struct Game(Log);
#[zbus::interface(name = "com.feralinteractive.GameMode")]
impl Game {
    fn register_game(&self, _pid: i32) -> i32 {
        self.0.lock().unwrap().push("RegisterGame".into());
        0
    }
    fn unregister_game(&self, _pid: i32) -> i32 {
        self.0.lock().unwrap().push("UnregisterGame".into());
        0
    }
    fn query_status(&self, _pid: i32) -> i32 {
        2
    }
}
/// settings(): GNOME Settings selects a mode, without the panel.
const SHELL: &str = r#"import Quickshell
import Quickshell.Io
import Quickshell.Services.UPower
ShellRoot { IpcHandler { target: "power"
    function select(name: string): void { PowerModes.select(name) }
    function settings(): void { PowerProfiles.profile = PowerProfile.Balanced }
    function active(): string { return PowerModes.active } } }
"#;

fn until(what: &str, log: &Log, reached: impl Fn() -> bool) {
    let start = Instant::now();
    while !reached() {
        let late = start.elapsed() > Duration::from_secs(15);
        assert!(!late, "{what}: not reached; the services saw {log:?}");
        thread::sleep(Duration::from_millis(100));
    }
}

const CASES: &[Case] = &[
    (
        "only a hypervisor's PTP clock becomes a time source",
        || {
            let dir = tempfile::tempdir()?;
            let host = dir.path();
            let file = host.join("chrony.d/10-ptp.conf");
            let refclock =
                |ptp: &str| format!("refclock PHC {}/dev/{ptp} {REFCLOCK}", host.display());
            // Every row starts with the drop-in that the row before it left.
            for (clocks, source, said) in [
                (&["ptp0=hyperv"][..], Some("ptp0"), ""),
                (&["ptp0=KVM virtual PTP"], Some("ptp0"), ""),
                (&["ptp0=igc"], None, "not a hypervisor clock"),
                (&["ptp0=atlantic ptp"], None, "not a hypervisor clock"),
                (&["ptp0=atlantic ptp", "ptp1=hyperv"], Some("ptp1"), ""),
                (&["ptp0="], None, "'unknown'"),
                (&["!ptp0=hyperv"], None, "no device node"),
            ] {
                ptp_host(host, clocks);
                has(&ptp_dropin(host)?, &[said])?;
                let Some(ptp) = source else {
                    assert!(!file.exists(), "{clocks:?} left a drop-in");
                    continue;
                };
                let written = read(&file)?;
                let found: Vec<_> = written
                    .lines()
                    .filter(|l| l.starts_with("refclock"))
                    .collect();
                assert_eq!(found, [refclock(ptp)], "{clocks:?}");
                assert!(written.starts_with("# Generated by mios-chrony-ptp-dropin;"));
                let before = (file.metadata()?.ino(), file.metadata()?.modified()?);
                ptp_dropin(host)?;
                let after = (file.metadata()?.ino(), file.metadata()?.modified()?);
                assert_eq!(before, after, "a second run rewrote the drop-in");
            }
            fs::remove_dir_all(host.join("sys"))?;
            ptp_dropin(host)?;
            assert!(!file.exists(), "a drop-in without any PTP clock");
            // The unmarked line of an earlier version is ours, anything else is the operator's.
            let operator = "# operator-owned\nrefclock PHC /dev/ptp0 poll 2 prefer\n";
            for (clock, content, kept) in [
                ("ptp0=r8169 PHC", LEGACY, false),
                ("ptp0=atlantic ptp", operator, true),
                ("ptp0=hyperv", operator, true),
            ] {
                ptp_host(host, &[clock]);
                write(&file, content);
                let said = ptp_dropin(host)?;
                assert_eq!(said.contains("is not ours"), kept, "{clock}: {said}");
                assert_eq!(read(&file).ok().as_deref(), kept.then_some(content));
            }
            Ok(())
        },
    ),
    (
        "chrony.conf loads the drop-in and has no PTP clock of its own",
        || {
            let baked = text("etc/chrony.conf");
            assert!(!baked
                .lines()
                .any(|l| l.trim_start().starts_with("refclock")));
            let loads = baked.lines().filter(|l| *l == "confdir /etc/chrony.d");
            assert_eq!(loads.count(), 1);
            let sbin = Path::new("/usr/sbin");
            if !installed("chronyd") && !sbin.join("chronyd").exists() {
                return skip("chronyd is missing");
            }
            let dir = tempfile::tempdir()?;
            ptp_host(dir.path(), &["ptp1=hyperv"]);
            ptp_dropin(dir.path())?;
            let here = dir.path().display();
            let conf = dir.path().join("chrony.conf");
            write(
                &conf,
                &baked.replace("confdir /etc", &format!("confdir {here}")),
            );
            // -p prints the merged configuration and exits.
            let merged = run("chronyd")
                .args(["-p", "-f"])
                .args([&conf])
                .path_first(sbin)
                .ok()?;
            let found: Vec<_> = merged
                .lines()
                .filter(|l| l.starts_with("refclock"))
                .collect();
            assert_eq!(found, [format!("refclock PHC {here}/dev/ptp1 {REFCLOCK}")]);
            Ok(())
        },
    ),
    (
        "commands and cgroups get their own core scheduling cookie",
        || {
            let dir = tempfile::tempdir()?;
            let with = |mode: &str, args: &[&str]| {
                miosd("mios-core-sched")
                    .args(args)
                    .env(mode, "1")
                    .env("MIOS_MOCK_COOKIE_FILE", dir.path().join("cookies.json"))
            };
            let mock = |args: &[&str]| with("MIOS_CORE_SCHED_MOCK", args);
            let off = |args: &[&str]| with("MIOS_CORE_SCHED_FORCE_UNSUPPORTED", args);
            let me = std::process::id().to_string();
            write(&dir.path().join("cgroup.procs"), &format!("{me}\n1\n"));
            let cgroup = dir.path().to_str().unwrap();
            for (args, says) in [
                (
                    &["--help"][..],
                    &["exec", "tag-pid", "tag-cgroup", "status"][..],
                ),
                (&["status"], &["MiOS Linux Core Scheduling Status"]),
                (&["tag-pid", &me], &["successfully assigned"]),
                (&["tag-cgroup", cgroup], &["2 processes tagged"]),
            ] {
                has(&mock(args).ok()?, says)?;
            }
            // The cookie reaches the command's own children, and each command has another one.
            let child = [
                "exec",
                "--",
                "sh",
                "-c",
                "sh -c 'echo $MIOS_CORE_SCHED_COOKIE'",
            ];
            let cookies = [mock(&child).ok()?, mock(&child).ok()?];
            assert!(cookies.iter().all(|c| c.starts_with("0x")), "{cookies:?}");
            assert_ne!(cookies[0], cookies[1]);

            mock(&["exec"]).refused("missing command")?;
            mock(&["tag-pid", "999999999"]).refused("ESRCH")?;
            off(&["tag-cgroup", "/nonexistent", "--strict"]).refused("has no cgroup.procs")?;
            // Without kernel support the command still runs, unless told otherwise.
            let done = off(&["exec", "--", "echo", "it ran"]).done()?;
            assert_eq!((done.code, done.out.as_str()), (0, "it ran\n"));
            has(&done.err, &["WARNING", "not supported"])?;
            let refusal = off(&["exec", "--strict", "--", "echo", "it ran"])
                .refused("ERROR: core scheduling is unsupported")?;
            lacks(&refusal, &["it ran"])?;
            // "" is this machine's own kernel.
            for (mode, supported) in [
                ("MIOS_CORE_SCHED_FORCE_UNSUPPORTED", Some(false)),
                ("MIOS_X", None),
            ] {
                let status: Value = serde_json::from_str(&with(mode, &["status", "--json"]).ok()?)?;
                let got = status["supported"].as_bool().ok_or("no answer")?;
                assert_eq!(got, supported.unwrap_or(got));
                assert!(status["logical_cpus"].as_u64() > Some(0), "{status}");
            }
            Ok(())
        },
    ),
    (
        "system services outrank the desktop, and the desktop agents",
        || {
            let dir = tempfile::tempdir()?;
            run("bash")
                .args(["automation/24-cpu-affinity.sh"])
                .env("CPU_AFFINITY_TARGET_ROOT", dir.path())
                .ok()?;
            let units = dir.path().join("usr/lib/systemd/system");
            for (unit, key, value) in [
                ("system.slice.d/20-cpu-affinity.conf", "CPUWeight", "200"),
                ("user.slice.d/20-cpu-affinity.conf", "CPUWeight", "100"),
                ("subagent.slice.d/20-cpu-affinity.conf", "CPUWeight", "50"),
                ("subagent.slice.d/20-cpu-affinity.conf", "CPUQuota", "200%"),
                ("subagent.slice.d/20-cpu-affinity.conf", "TasksMax", "256"),
                ("subagent.slice", "ManagedOOMMemoryPressure", "kill"),
            ] {
                let written = read(units.join(unit))?;
                assert_eq!(unit_values(&written, "Slice", key), [value], "{unit}");
            }
            let cached = read(dir.path().join("var/lib/mios/cpu-topology.json"))?;
            let topology: Value = serde_json::from_str(&cached)?;
            assert!(topology["total_cpus"].as_u64() > Some(0), "{topology}");
            assert!(
                topology["smt_control"].is_string() && topology["sched_core_enabled"].is_boolean()
            );
            Ok(())
        },
    ),
    (
        "the panel's settings follow mios.toml at boot and in a session",
        || {
            let service = |unit: &[&str]| setting(&[unit, &["Service"]].concat()).clone();
            let session = service(&["user_units", "mios-shell-settings.service"]);
            let folder = session["Environment"].as_str();
            assert_eq!(
                folder,
                Some("MIOS_THEME_OUT_DIR=%S/mios/theme"),
                "the session's own folder"
            );
            for service in [service(&["units", "mios-sync-theme.service"]), session] {
                let out = tempfile::tempdir()?;
                panel_settings(service["ExecStart"].as_str().unwrap(), out.path())?;
            }
            let wants = &setting(&["user_units", "mios-desktop.target", "Unit"])["Wants"];
            let mut wants = wants.as_str().unwrap().split(' ');
            assert!(wants.any(|unit| unit == "mios-shell-settings.path"));
            let layers = "import sys; sys.path.insert(0, 'usr/lib/mios'); import mios_toml
print(*mios_toml._tier_dirs({'MIOS_VENDOR_TOML': '/usr/share/mios/mios.toml', 'XDG_CONFIG_HOME': '%E'}), sep='\\n')";
            let layers = run("python3").args(["-c", layers]).ok()?;
            let mut layers: Vec<_> = layers.lines().collect();
            let watched =
                &setting(&["user_units", "mios-shell-settings.path", "Path"])["PathChanged"];
            let mut watched: Vec<_> = watched
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|p| p.as_str())
                .collect();
            layers.sort_unstable();
            watched.sort_unstable();
            assert_eq!(watched, layers);
            Ok(())
        },
    ),
    (
        "every desktop power mode is a MiOS profile, and an install keeps the chosen one",
        || {
            // tuned-ppd refuses to start when a mapped profile does not exist.
            let ppd = text("etc/tuned/ppd.conf");
            for (section, all) in [("profiles", true), ("battery", false)] {
                for mode in ["power-saver", "balanced", "performance"] {
                    let mapped = unit_values(ppd, section, mode);
                    assert!(
                        mapped.iter().all(|name| profiles().contains_key(*name)),
                        "{mapped:?}"
                    );
                    assert!(!all || mapped.len() == 1, "{mode}: {mapped:?}");
                }
            }
            let modes = ppd.split("[profiles]").nth(1).unwrap().lines();
            assert_eq!(
                modes
                    .filter(|l| l.contains('=') && !l.starts_with('#'))
                    .count(),
                3
            );

            let step: String = text("automation/41-services.sh")
                .lines()
                .filter(|l| l.contains("tuned-adm profile") || l.starts_with("_mode="))
                .map(|l| format!("{l}\n"))
                .collect();
            for (active, mode, selected) in [
                ("mios-host-performance", "performance", ""),
                ("mios-host-powersave", "power-saver", ""),
                (
                    "throughput-performance",
                    "performance",
                    "profile mios-host-performance\n",
                ),
                ("throughput-performance", "", "profile mios-host\n"),
            ] {
                let dir = tempfile::tempdir()?;
                write(&dir.path().join("ppd.conf"), ppd);
                write(&dir.path().join("active_profile"), &format!("{active}\n"));
                if !mode.is_empty() {
                    write(&dir.path().join("ppd_base_profile"), &format!("{mode}\n"));
                }
                let step = step.replace("/etc/tuned", dir.path().to_str().unwrap());
                let script = format!("set -euo pipefail\ntuned-adm() {{ echo \"$@\"; }}\n{step}");
                assert_eq!(
                    run("bash").args(["-c", &script]).ok()?,
                    selected,
                    "{active} {mode}"
                );
            }
            Ok(())
        },
    ),
    (
        "the power saver caps the GPU and gives the limit back",
        || {
            let saver = &profiles()["mios-host-powersave"];
            let hook = saver["script"]["script"].as_str().unwrap();
            // TuneD ignores a script outside this folder, and fapolicyd refuses one outside its trust.
            assert!(hook.starts_with("/usr/lib/tuned/profiles/"));
            let trusted = setting(&["security", "fapolicyd_trust", "roots"])
                .as_array()
                .unwrap();
            assert!(trusted.contains(&"/usr/lib/tuned/profiles".into()));
            let hook = repo().join(&hook[1..]);
            assert_eq!(hook.metadata()?.permissions().mode() & 0o111, 0o111);
            // Two GPUs, one without a settable limit.
            let dir = tempfile::tempdir()?;
            let smi = "#!/bin/sh\ncase $1 in --query*) printf '0, 450.00\\n1, [N/A]\\n' ;; *) echo \"$@\" ;; esac\n";
            stand_in(dir.path(), "nvidia-smi", smi);
            for (event, set) in [
                ("start", "-i 0 -pl 247\n"),
                ("verify", ""),
                ("stop", "-i 0 -pl 450\n"),
            ] {
                let percent = saver["variables"]["gpu_power_pct"].to_string();
                let hook = run(&hook).args([event]).env("TUNED_gpu_power_pct", percent);
                assert_eq!(hook.path_first(dir.path()).ok()?, set, "{event}");
            }
            Ok(())
        },
    ),
    ("GNOME Settings shows the MiOS power profile names", || {
        let rows = power_rows();
        assert!(
            rows.iter().all(|[_, label, _]| label.starts_with("MiOS ")),
            "{rows:?}"
        );
        let rows: Vec<_> = rows.iter().filter(|row| !row[2].is_empty()).collect();
        let modes: Vec<_> = rows.iter().map(|row| row[0]).collect();
        assert_eq!(modes, ["power-saver", "balanced", "performance"]);
        let dir = tempfile::tempdir()?;
        let out = dir
            .path()
            .join("en_US/LC_MESSAGES/gnome-control-center-2.0.mo");
        vendor(miosd("mios-settings-names")).args([&out]).ok()?;
        let mut texts = catalogue(&fs::read(out)?);
        texts.retain(|(from, _)| !from.is_empty());
        for (_, to) in &mut texts {
            *to = to.replace('_', "");
        }
        // Nothing but these names: every other text stays.
        let mut wanted: Vec<_> = rows
            .iter()
            .map(|[_, label, name]| (format!("Power profile\u{4}{name}"), label.to_string()))
            .collect();
        wanted.sort();
        assert_eq!(texts, wanted);
        Ok(())
    }),
    (
        "the installed GNOME Settings still uses these names",
        || {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let mut found =
                std::env::split_paths(&path).map(|dir| dir.join("gnome-control-center"));
            let Some(app) = found.find(|app| app.is_file()) else {
                return skip("gnome-control-center is missing");
            };
            let app = fs::read(app)?;
            for [_, _, name] in power_rows().iter().filter(|row| !row[2].is_empty()) {
                let text = format!("Power profile\u{4}{name}\0");
                assert!(
                    app.windows(text.len()).any(|part| part == text.as_bytes()),
                    "{name}"
                );
            }
            Ok(())
        },
    ),
    (
        "the panel selects power profiles and ends gaming cleanly",
        || {
            for tool in ["quickshell", "dbus-daemon", "gamemoded", "setpriv"] {
                if !installed(tool) {
                    return skip(format!("{tool} is missing"));
                }
            }
            let dir = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()?;
            // A bus of our own, away from the running desktop.
            let (home, path) = (dir.path().display(), std::env::var("PATH")?);
            let address = format!("unix:path={home}/bus");
            let clean = [
                ("PATH", format!("{home}:{path}")),
                ("HOME", home.to_string()),
                ("XDG_RUNTIME_DIR", home.to_string()),
                ("QT_QPA_PLATFORM", "offscreen".into()),
                ("DBUS_SYSTEM_BUS_ADDRESS", address.clone()),
                ("DBUS_SESSION_BUS_ADDRESS", address.clone()),
            ];
            let start = |program: &str, args: &[&str]| {
                let mut command = Command::new(program);
                command.args(args).envs(clean.clone());
                command.stdout(Stdio::null()).stderr(Stdio::null());
                command.spawn().map(Kept)
            };
            let bus = ["--session", "--nofork", "--address", &address];
            let _bus = start("dbus-daemon", &bus)?;
            let log = Log::default();
            until("the bus", &log, || dir.path().join("bus").exists());
            let _services = zbus::blocking::connection::Builder::address(address.as_str())?
                .serve_at(
                    "/org/freedesktop/UPower/PowerProfiles",
                    Power("balanced".into(), log.clone()),
                )?
                .serve_at("/com/feralinteractive/GameMode", Game(log.clone()))?
                .name("org.freedesktop.UPower.PowerProfiles")?
                .name("com.feralinteractive.GameMode")?
                .build()?;
            let modes = text("usr/share/mios/quickshell/PowerModes.qml");
            write(&dir.path().join("PowerModes.qml"), modes);
            let shell = dir.path().join("shell.qml");
            write(&shell, SHELL);
            let tuned = format!("#!/bin/sh\necho $1 >>{}/tuned\n", dir.path().display());
            stand_in(dir.path(), "tuned-adm", &tuned);
            let shell = shell.to_str().unwrap();
            let panel = start("quickshell", &["--path", shell])?;
            let ipc = |args: &[&str]| {
                let call = ["ipc", "--path", shell, "--any-display", "call", "power"];
                let call = run("quickshell").args(call).args(args).limit(20);
                let call = clean
                    .iter()
                    .fold(call, |call, (name, value)| call.env(name, value));
                call.done().unwrap().out.trim().to_owned()
            };
            let active = |name: &str| until(name, &log, || ipc(&["active"]) == name);
            let seen = |what: &str| log.lock().unwrap().iter().any(|line| line == what);
            let choose = |name: &str| {
                ipc(&["select", name]);
                active(name);
            };
            let forget = || {
                log.lock().unwrap().clear();
                fs::remove_file(dir.path().join("tuned")).ok();
            };
            // Starts gaming, and forgets what the services saw until then.
            let play = || {
                choose("gaming");
                until("RegisterGame", &log, || seen("RegisterGame"));
                assert!(seen("performance"));
                forget();
            };
            active("balanced");
            for [name, ..] in power_rows().iter().filter(|row| row[0] != "gaming") {
                forget();
                choose(name);
                assert_eq!(*log.lock().unwrap(), [*name]);
            }
            // GameMode puts back the CPU governor that it found, so it must end before the next profile applies.
            play();
            choose("power-saver");
            assert_eq!(*log.lock().unwrap(), ["UnregisterGame", "power-saver"]);
            for (leave, mode) in [
                (&["select", "performance"][..], "performance"),
                (&["settings"], "balanced"),
            ] {
                play();
                ipc(leave);
                active(mode);
                until("the profile again", &log, || {
                    assert!(!dir.path().join("tuned").exists() || seen("UnregisterGame"));
                    read(dir.path().join("tuned")).is_ok_and(|t| t == "profile\n")
                });
            }
            play();
            drop(panel);
            until("the end of gaming with the panel", &log, || {
                seen("UnregisterGame")
            });
            Ok(())
        },
    ),
    (
        "CPU package power is a coarse average, never the raw counter",
        || {
            let sample =
                |zone: &str, joules: i64| -> Result<Option<i64>, Box<dyn std::error::Error>> {
                    let dir = tempfile::tempdir()?;
                    let zone = dir.path().join("sys/class/powercap").join(zone);
                    let (energy, out) = (
                        zone.join("energy_uj"),
                        dir.path().join("out/cpu_package_uw"),
                    );
                    let name = if zone.ends_with("intel-rapl:0") {
                        "package-0"
                    } else {
                        "core"
                    };
                    write(&zone.join("name"), name);
                    write(&energy, "1000000");
                    write(&zone.join("max_energy_range_uj"), "262143328850");
                    write(&out, "9999999\n");
                    let start = Instant::now();
                    let bump = thread::spawn(move || {
                        thread::sleep(Duration::from_millis(300));
                        write(
                            &energy.with_extension("new"),
                            &(1_000_000 + joules * 1_000_000).to_string(),
                        );
                        fs::rename(energy.with_extension("new"), energy)
                    });
                    // An interval below one second would let a reader follow the counter.
                    miosd("mios-power-sampler")
                        .args(["--once"])
                        .env("MIOS_POWER_ROOT", dir.path())
                        .env("MIOS_POWER_DIR", dir.path().join("out"))
                        .env("MIOS_POWER_INTERVAL_S", "0.01")
                        .ok()?;
                    let took = start.elapsed().as_secs_f64();
                    bump.join().unwrap()?;
                    let uw = read(&out)
                        .ok()
                        .map(|text| text.trim().parse())
                        .transpose()?;
                    if uw.is_some_and(|uw| uw != 9_999_999) {
                        assert!(took >= 0.95, "a sample after {took} s");
                        assert_eq!(out.metadata()?.permissions().mode() & 0o777, 0o644);
                        assert_eq!(fs::read_dir(out.parent().unwrap())?.count(), 1);
                        let least = (joules * 1_000_000) as f64 / took - 100_000.0;
                        assert!(uw.unwrap() as f64 >= least, "{uw:?} after {took} s");
                    }
                    Ok(uw)
                };
            let watts = sample("intel-rapl:0", 25)?.unwrap();
            assert!(watts <= 25_000_000 && watts % 100_000 == 0, "{watts}");
            assert_eq!(
                sample("intel-rapl:0", 0)?,
                Some(9_999_999),
                "0 W is not a reading"
            );
            assert_eq!(sample("intel-rapl:0:0", 25)?, None, "a stale value stays");
            Ok(())
        },
    ),
    (
        "the raw energy counters stay with root, and readers use the sampler",
        || {
            for path in files(r"^(usr/lib|etc)/(udev/rules|tmpfiles)\.d/") {
                lacks(
                    &text(path).to_lowercase(),
                    &["rapl", "powercap", "energy_uj"],
                )
                .map_err(|e| format!("{path}: {e}"))?;
            }
            for reader in [
                "usr/share/mios/quickshell/Sysmon.qml",
                "usr/libexec/mios/mios-sysmon-line",
            ] {
                has(text(reader), &["/run/mios/power/cpu_package_uw"])?;
            }
            lacks(
                text("usr/libexec/mios/mios-sysmon-line"),
                &["intel-rapl:0/energy_uj"],
            )
        },
    ),
    (
        "the thermal service throttles a hot machine until it has been cool for ten seconds",
        || {
            let unit = text("usr/lib/systemd/system/mios-thermald.service");
            for (section, key, value) in [
                ("Service", "Restart", "on-failure"),
                ("Install", "WantedBy", "multi-user.target"),
            ] {
                assert_eq!(unit_values(unit, section, key), [value]);
            }
            let start = unit_values(unit, "Service", "ExecStart");
            let start = start[0]
                .strip_prefix("/usr/libexec/mios/mios-thermald ")
                .unwrap();
            let dir = tempfile::tempdir()?;
            let governor = |args: &str| {
                miosd("mios-thermald")
                    .args(args.split(' '))
                    .args(["--mock", "--sysfs-root"])
                    .args([dir.path()])
            };
            let status = || -> Result<Value, Box<dyn std::error::Error>> {
                Ok(serde_json::from_str(&governor("status --json").ok()?)?)
            };
            let sys = dir.path().join("sys");
            let cpu = sys.join("class/hwmon/hwmon0/temp1_input");
            // No sensors, and an unreadable one, are no reason to fail.
            for broken in [false, true] {
                if broken {
                    write(&cpu, "CORRUPT\n");
                }
                has(&status()?["cpu"]["sensor"].to_string(), &["fallback:"])?;
            }
            let card = sys.join("class/drm/card0/device/hwmon/hwmon0");
            let epp = sys.join("devices/system/cpu/cpu0/cpufreq/energy_performance_preference");
            write(
                &sys.join("class/hwmon/hwmon0/temp1_label"),
                "Package id 0\n",
            );
            write(&card.join("power1_cap"), "250000000\n");
            write(&epp, "performance\n");
            for (step, degrees, ticks, state, profile, cap) in [
                ("idle", 54, 1, "NORMAL", "performance", 250),
                ("hot", 84, 1, "PROACTIVE_THROTTLE", "balance_power", 200),
                ("cooling", 64, 5, "RECOVERING", "balance_performance", 225),
                ("cool", 62, 6, "NORMAL", "performance", 250),
            ] {
                write(&cpu, &format!("{degrees}000\n"));
                write(&card.join("temp1_input"), &format!("{}000\n", degrees - 3));
                governor(&format!("{start} --dt 1 --ticks {ticks}")).ok()?;
                let watts = read(card.join("power1_cap"))?.trim().parse::<i64>()? / 1_000_000;
                assert_eq!((read(&epp)?.trim(), watts), (profile, cap), "{step}");
                let now = status()?;
                let got = (&now["cpu"]["temperature_c"], &now["gpu"]["temperature_c"]);
                assert_eq!(
                    got,
                    (&(degrees as f64).into(), &(degrees as f64 - 3.0).into()),
                    "{step}"
                );
                assert_eq!(now["governor"]["state"], state, "{step}");
                assert_eq!(now["cpu"]["epp"], profile, "{step}");
            }
            Ok(())
        },
    ),
    (
        "memory pressure ends agents and apps, never system services",
        || {
            for file in [
                "etc/systemd/oomd.conf",
                "usr/lib/systemd/oomd.conf.d/10-mios-oomd.conf",
            ] {
                let value = |key| unit_values(text(file), "OOM", key);
                assert_eq!(value("DefaultMemoryPressureLimit"), ["50%"], "{file}");
                assert_eq!(value("DefaultMemoryPressureDurationSec"), ["5s"], "{file}");
            }
            // systemd reads OOMScoreAdjust only in units that start a process.
            for unit in files(r"^usr/lib/systemd/.*\.(slice|scope|target)(\.d/.*\.conf)?$") {
                lacks(text(unit), &["\nOOMScoreAdjust="]).map_err(|e| format!("{unit}: {e}"))?;
            }
            for (unit, section, key, value) in [
                (
                    "system.slice.d/10-oom-protect.conf",
                    "Slice",
                    "ManagedOOMPreference",
                    "omit",
                ),
                (
                    "init.scope.d/10-oom-protect.conf",
                    "Scope",
                    "ManagedOOMPreference",
                    "omit",
                ),
                (
                    "user@.service.d/10-oom-kill.conf",
                    "Service",
                    "ManagedOOMPreference",
                    "avoid",
                ),
                (
                    "user@.service.d/10-oom-kill.conf",
                    "Service",
                    "ManagedOOMMemoryPressure",
                    "kill",
                ),
                (
                    "subagent.slice",
                    "Slice",
                    "ManagedOOMMemoryPressure",
                    "kill",
                ),
            ] {
                let unit = text(&format!("usr/lib/systemd/system/{unit}"));
                assert_eq!(unit_values(unit, section, key), [value]);
            }
            Ok(())
        },
    ),
    (
        "huge pages are given on request and memory is compacted ahead of need",
        || {
            for file in [
                "usr/lib/sysctl.d/99-mios.conf",
                "etc/sysctl.d/20-memory.conf",
            ] {
                let mut lines = text(file).lines();
                assert!(
                    lines.any(|l| l == "vm.compaction_proactiveness = 20"),
                    "{file}"
                );
            }
            for (knob, value) in [
                ("enabled", "madvise"),
                ("defrag", "defer+madvise"),
                ("khugepaged/scan_sleep_millisecs", "10000"),
            ] {
                let line =
                    format!("w- /sys/kernel/mm/transparent_hugepage/{knob} - - - - {value}\n");
                has(text("usr/lib/tmpfiles.d/50-mios.conf"), &[&line])?;
            }
            Ok(())
        },
    ),
    (
        "CPU isolation is planned alike by the script and miosd, and changes nothing yet",
        || {
            let args = "--isolated 8-9,12 --host 0-7 --method both";
            let isolated = "isolcpus=8,9,12 nohz_full=8,9,12 rcu_nocbs=8,9,12";
            for (boot, files) in [
                (false, &["grub /etc/default/grub"][..]),
                (
                    true,
                    &[
                        "systemd-boot /boot/loader/entries/a.conf",
                        "systemd-boot /boot/loader/entries/b.conf",
                    ],
                ),
            ] {
                let dir = untuned(boot);
                let content = || run("grep").args(["-r", ""]).args([dir.path()]).ok();
                let before = content()?;
                let plan = tune(false, "--dry-run", dir.path(), args).ok()?;
                assert_eq!(plan, tune(true, "--dry-run", dir.path(), args).ok()?);
                for file in files {
                    has(&plan, &[&format!("PLAN cmdline {file} {isolated}\n")])?;
                }
                has(
                    &plan,
                    &["PLAN file /etc/systemd/system.conf CPUAffinity=0 1 2 3 4 5 6 7\n"],
                )?;
                lacks(&plan, &["backup"])?;
                assert!(content()? == before, "the plan changed a file");
            }
            let dir = untuned(false);
            for (args, why) in [
                ("--isolated 1-3 --host 3-5", "overlap"),
                ("--isolated 9-2 --host 0", "reversed range"),
                ("--isolated 1 --host 0 --method x", "'x'"),
                ("", "no isolated cpus"),
                ("--isolated 1", "no host cpus"),
            ] {
                for rust in [false, true] {
                    tune(rust, "--dry-run", dir.path(), args).refused(why)?;
                }
            }
            // The shipped settings leave the choice of CPUs to the operator.
            let empty = |key| setting(&["tune", key]).as_str() == Some("");
            assert!(empty("isolated_cpus") && empty("host_cpus"));
            assert!(setting(&["migration", "use_rust_tune"]).is_bool());
            Ok(())
        },
    ),
    (
        "miosd applies the CPU isolation and reports a file it cannot write",
        || {
            let args = "--isolated 8-9,12 --host 0-7 --method both";
            for broken in [false, true] {
                let dir = untuned(false);
                let file = |name: &str| dir.path().join(name);
                let hook = "etc/libvirt/hooks/qemu";
                if broken {
                    // Not even root can write over a folder.
                    fs::create_dir_all(file(hook))?;
                    let said = tune(true, "--apply", dir.path(), args).refused("FAILED: write")?;
                    has(&said, &[hook])?;
                } else {
                    tune(true, "--apply", dir.path(), args).ok()?;
                    for tool in ["cpu-isolate", "cpu-verify", "cpu-topology"]
                        .map(|t| format!("usr/local/bin/{t}"))
                    {
                        assert_eq!(file(&tool).metadata()?.permissions().mode() & 0o777, 0o755);
                    }
                    assert_eq!(file(hook).metadata()?.permissions().mode() & 0o777, 0o755);
                    let backups = fs::read_dir(file("etc/default"))?.flatten();
                    assert_eq!(
                        backups
                            .filter(|f| f.path() != file("etc/default/grub"))
                            .count(),
                        1
                    );
                }
                let line = "GRUB_CMDLINE_LINUX_DEFAULT=\"quiet splash isolcpus=8,9,12 nohz_full=8,9,12 rcu_nocbs=8,9,12\"\n";
                assert_eq!(read(file("etc/default/grub"))?, line);
                has(
                    &read(file("etc/systemd/system.conf"))?,
                    &["CPUAffinity=0 1 2 3 4 5 6 7\n"],
                )?;
                has(
                    &read(file("log"))?,
                    &["grub-mkconfig -o", "systemctl daemon-reexec"],
                )?;
            }
            Ok(())
        },
    ),
];
#[test]
fn cases() {
    table(CASES);
}
