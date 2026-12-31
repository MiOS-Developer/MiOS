// AI-hint: Tests: rules every shipped unit follows, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    os::unix::fs::symlink,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

const SYSTEM: &str = "usr/lib/systemd/system";
const QUADLETS: &str = "usr/share/containers/systemd";
const PYTHON: &str = "/usr/lib/mios/agents/.venv/bin/python3";
const ROLES: [&str; 7] = [
    "compute",
    "controller",
    "endpoint",
    "ha-node",
    "headless",
    "hybrid",
    "k3s-master",
];
/// Every string in a settings table with its path, comments left out.
fn strings(value: &toml::Value, path: String, found: &mut Vec<(String, String)>) {
    match value {
        toml::Value::Table(table) => {
            for (key, value) in table {
                if !key.starts_with("comment") && !key.ends_with("_comment") {
                    strings(value, format!("{path}.{key}"), found);
                }
            }
        }
        toml::Value::Array(items) => items.iter().for_each(|v| strings(v, path.clone(), found)),
        toml::Value::String(text) => found.push((path, text.clone())),
        _ => {}
    }
}
/// The numbers of four or five digits that stand alone, and not right after one of `glue`.
fn numbers(text: &str, glue: &str) -> Vec<i64> {
    let joins = |c: char| c.is_alphanumeric() || "_.".contains(c);
    let all = Regex::new(r"\d+").unwrap();
    let alone = all.find_iter(text).filter(|m| {
        let before = text[..m.start()].chars().next_back();
        (4..=5).contains(&m.len())
            && !before.is_some_and(|c| joins(c) || glue.contains(c))
            && !text[m.end()..].starts_with(joins)
    });
    alone.map(|m| m.as_str().parse().unwrap()).collect()
}
/// Unit settings that repeat a number of [ports], or name a port that [ports] lacks.
fn port_mistakes(data: &toml::Table) -> Vec<String> {
    let ports = data["ports"].as_table().unwrap();
    let used: Vec<i64> = ports
        .values()
        .filter_map(|v| v.as_integer())
        .filter(|v| *v >= 1024)
        .collect();
    let keys: Vec<String> = ports.keys().map(|k| k.to_uppercase()).collect();
    let (reference, name) = (
        Regex::new(r"\$\{[^}]*\}").unwrap(),
        Regex::new(r"\$\{MIOS_PORTS_([A-Z0-9_]+)").unwrap(),
    );
    let (mut values, mut wrong) = (Vec::new(), Vec::new());
    strings(&data["units"], "units".into(), &mut values);
    for (path, text) in values {
        let literals = numbers(&reference.replace_all(&text, ""), "-/");
        wrong.extend(
            literals
                .iter()
                .filter(|n| used.contains(n))
                .map(|n| format!("{path}: {n}")),
        );
        let named = name.captures_iter(&text).map(|c| c[1].to_string());
        wrong.extend(
            named
                .filter(|n| !keys.contains(n))
                .map(|n| format!("{path}: {n}")),
        );
    }
    wrong
}

/// A tree with the settings, and the Quadlets and launchers that the build renders from them.
fn rendered() -> Result<tempfile::TempDir, Box<dyn Error>> {
    let mut sources = files(r"^usr/lib/(sysusers|tmpfiles)\.d/|^usr/share/containers/systemd/");
    sources.push("usr/share/mios/mios.toml");
    let dir = tree(&sources);
    for step in ["pod-quadlets", "render-desktop"] {
        native("mios-gen")
            .args([step, "--root"])
            .args([dir.path()])
            .ok()?;
    }
    Ok(dir)
}
/// The files below a folder, as paths from `root`.
fn below(root: &Path, folder: &str) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root.join(folder))
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = format!("{folder}/{}", entry.file_name().to_string_lossy());
        if entry.path().is_dir() {
            found.extend(below(root, &path));
        } else {
            found.push(path);
        }
    }
    found.sort();
    found
}
/// How many binds of MiOS state the containers have, and those whose folder nothing makes before the start.
fn state_binds(root: &Path) -> Result<(usize, Vec<String>), Box<dyn Error>> {
    let mut made = BTreeSet::new();
    for conf in below(root, "usr/lib/tmpfiles.d") {
        for line in fs::read_to_string(root.join(conf))?.lines() {
            let words: Vec<&str> = line.split_whitespace().collect();
            if words.len() > 1
                && "dDvqQfFCL".contains(words[0].trim_end_matches(['!', '-', '+', '=', '~', '^']))
            {
                made.insert(words[1].trim_end_matches('/').to_string());
            }
        }
    }
    let (mut count, mut missing) = (0, Vec::new());
    for unit in below(root, QUADLETS)
        .iter()
        .filter(|u| u.ends_with(".container"))
    {
        let text = fs::read_to_string(root.join(unit))?;
        let guards = unit_values(&text, "Unit", "ConditionPathExists");
        // This command writes the two paths itself, before the container starts.
        let login = ["ExecCondition", "ExecStartPre"].iter().any(|key| {
            unit_values(&text, "Service", key)
                .iter()
                .any(|c| c.contains("/mios-login-db.py "))
        });
        let state = unit_values(&text, "Service", "StateDirectory").join(" ");
        for bind in unit_values(&text, "Container", "Volume") {
            let source = bind.split(':').next().unwrap().trim_end_matches('/');
            if !format!("{source}/").starts_with("/var/lib/mios/")
                && !format!("{source}/").starts_with("/srv/")
            {
                continue;
            }
            count += 1;
            // Only the folder above the part that differs per instance can be made at boot.
            let folder = source.split('%').next().unwrap().trim_end_matches('/');
            let guarded = !source.contains('%')
                && guards.iter().any(|g| {
                    g.trim_start_matches('!')
                        .strip_prefix(source)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                });
            let own = login
                && ["/var/lib/mios/login/hosts", "/var/lib/mios/login/vote"].contains(&source);
            let state = state
                .split_whitespace()
                .any(|dir| source.strip_prefix("/var/lib/") == Some(dir));
            if !made.contains(folder) && !guarded && !own && !state {
                missing.push(format!("{unit}: {source}"));
            }
        }
    }
    Ok((count, missing))
}

/// The words of a [Unit] or [Install] key: lines add up, and an empty value starts over.
fn words(unit: &str, key: &str) -> Vec<String> {
    let unit = unit.replace("\\\n", " ");
    let mut found = Vec::new();
    for value in ["Unit", "Install"]
        .iter()
        .flat_map(|section| unit_values(&unit, section, key))
    {
        if value.is_empty() {
            found.clear();
        }
        found.extend(value.split_whitespace().map(str::to_string));
    }
    found
}
/// The shipped units that the presets enable; the first line that names a unit counts.
fn roster() -> Vec<String> {
    let mut units: Vec<(&str, bool)> = Vec::new();
    for line in files(r"^usr/lib/systemd/system-preset/.*mios.*\.preset$")
        .iter()
        .flat_map(|f| text(f).lines())
    {
        let mut line = line.split_whitespace();
        if let (Some(what @ ("enable" | "disable")), Some(unit)) = (line.next(), line.next()) {
            if !units.iter().any(|(known, _)| *known == unit) {
                units.push((unit, what == "enable"));
            }
        }
    }
    let shipped = |unit: &str| !unit.contains("@.") && repo().join(SYSTEM).join(unit).exists();
    units
        .iter()
        .filter(|(unit, on)| *on && shipped(unit))
        .map(|(unit, _)| unit.to_string())
        .collect()
}
/// Runs `check` in a tree with systemd's own units, the shipped ones over them, and the roster enabled.
fn booted(check: fn(&Path) -> Check) -> Check {
    if !installed("systemd-analyze") {
        return skip("needs systemd-analyze");
    }
    let lists = [
        (
            "rpm",
            vec!["-ql", "systemd", "systemd-udev", "systemd-resolved"],
        ),
        ("dpkg", vec!["-L", "systemd"]),
    ];
    let mut own = String::new();
    for (program, args) in lists {
        if own.is_empty() && installed(program) {
            own = run(program).args(args).done()?.out;
        }
    }
    let own: Vec<&str> = own
        .lines()
        .filter(|p| p.starts_with(&format!("/{SYSTEM}/")))
        // cp takes a folder with all its files; naming those files again makes it link each to itself.
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir()) && Path::new(p).exists())
        .collect();
    if own.is_empty() {
        return skip("needs systemd's own units from a package");
    }
    let dir = tempfile::tempdir()?;
    let (vendor, admin) = (
        dir.path().join(SYSTEM),
        dir.path().join("etc/systemd/system"),
    );
    run("cp")
        .args(["-a", "--parents"])
        .args(own)
        .args([dir.path()])
        .ok()?;
    run("cp")
        .args(["-a", "--remove-destination", &format!("{SYSTEM}/.")])
        .args([&vendor])
        .ok()?;
    for other in ["corosync.service", "pacemaker.service"] {
        write(&vendor.join(other), "[Service]\nExecStart=/usr/bin/true\n");
    }
    let mut units = roster();
    assert!(units.len() > 20, "{units:?}");
    let mut enabled = BTreeSet::new();
    while let Some(unit) = units.pop() {
        if !enabled.insert(unit.clone()) {
            continue;
        }
        let body = fs::read_to_string(vendor.join(&unit)).unwrap_or_default();
        units.extend(words(&body, "Also"));
        for (key, folder) in [
            ("WantedBy", "wants"),
            ("RequiredBy", "requires"),
            ("UpheldBy", "upholds"),
        ] {
            for target in words(&body, key) {
                let folder = admin.join(format!("{target}.{folder}"));
                fs::create_dir_all(&folder)?;
                symlink(vendor.join(&unit), folder.join(&unit)).ok();
            }
        }
    }
    check(dir.path())
}
/// The ordering cycles of a boot into `target`. systemd leaves out a target that does not load, and every cycle
/// through it, so that is an error here.
fn cycles(root: &Path, target: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let units = format!("{0}/etc/systemd/system:{0}/{SYSTEM}", root.display());
    let done = run("systemd-analyze")
        .args(["verify", "--man=no", "--generators=no", target])
        .env("SYSTEMD_UNIT_PATH", units)
        .env("SYSTEMD_LOG_LEVEL", "debug")
        .limit(100)
        .done()?;
    let lost = Regex::new(r"ignoring: Unit \S+\.target ")?;
    let all = done.out + &done.err;
    let named = |line: &&str| {
        lost.is_match(line)
            || line.contains(&format!("{target}/start: "))
            || line.starts_with(&format!("Unit {target}"))
    };
    if done.code != 0 || lost.is_match(&all) {
        return Err(format!(
            "{target}: exit {}\n{}",
            done.code,
            all.lines().filter(named).collect::<Vec<_>>().join("\n")
        )
        .into());
    }
    let cycle = |line: &&str| line.to_lowercase().contains("ordering cycle");
    Ok(all.lines().filter(cycle).map(str::to_string).collect())
}

type Health = (i32, String, Vec<String>, String);
/// Runs the start-up health checks on a host with this many images, where every check ends with `status`:
/// the exit code, what was reported, the checks that ran and the programs that were called.
fn health(images: usize, status: i32) -> Result<Health, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let at = |path: &str| dir.path().join(path);
    for empty in ["ran", "called", "etc/motd.d/boot-status"] {
        write(&at(empty), "");
    }
    for check in shipped_checks() {
        write(
            &at(check),
            &format!(
                "#!/bin/bash\necho {check} >>{}\nexit {status}\n",
                at("ran").display()
            ),
        );
        fs::set_permissions(at(check), fs::metadata(repo().join(check))?.permissions())?;
    }
    let log = format!(
        "#!/bin/bash\necho \"${{0##*/}} $*\" >>{}\n",
        at("called").display()
    );
    for program in [
        "bin/grub2-editenv",
        "bin/systemctl",
        "bin/bootc",
        "bin/rpm-ostree",
        "usr/libexec/greenboot/greenboot",
    ] {
        stand_in(dir.path(), program, &log);
    }
    // A package install has an entry for each kernel.
    let entries = (1..=images)
        .map(|n| format!("ostree-{n}"))
        .chain(["kernel-1".into(), "kernel-2".into()]);
    entries.for_each(|entry| write(&at(&format!("boot/loader/entries/{entry}.conf")), ""));
    if images > 0 {
        write(&at("run/ostree-booted"), "");
    }
    let drop_ins = files(&format!("^{SYSTEM}/greenboot-healthcheck.service.d/"))
        .iter()
        .map(|f| text(f))
        .collect::<String>();
    let program = unit_values(&drop_ins, "Service", "ExecStart")
        .pop()
        .unwrap_or_default()
        .trim_start_matches('/');
    let absolute = Regex::new(r"([\s(])/(boot/|etc/|run/|usr/lib)")?;
    let script = absolute.replace_all(text(program), format!("${{1}}{}/$2", dir.path().display()));
    let done = run("bash")
        .args([stand_in(dir.path(), program, &script)])
        .path_first(&at("bin"))
        .done()?;
    let ran = fs::read_to_string(at("ran"))?
        .lines()
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
    let said = done.out + &fs::read_to_string(at("etc/motd.d/boot-status"))?;
    Ok((
        done.code,
        said,
        ran.into_iter().collect(),
        fs::read_to_string(at("called"))?,
    ))
}
fn shipped_checks() -> Vec<&'static str> {
    files(r"^(etc|usr/lib)/greenboot/check/[^/]+/[^/]+$")
}

type Crashes = (Value, Vec<String>, Vec<String>);
/// Boots that left kernel crash dumps with these file times, after a saved `state`: the last report, the log of
/// bootc calls after each boot, and the state files.
fn crashes(state: Option<&str>, dumps: &[Option<u64>]) -> Result<Crashes, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let at = |path: &str| dir.path().join(path);
    let (log, saved) = (at("log"), at("state/boot_fails.json"));
    write(&log, "");
    write(&at("pstore/console"), "a clean boot\n");
    write(&saved, state.unwrap_or_default());
    if state.is_none() {
        fs::remove_file(&saved)?;
    }
    let bootc = format!("#!/bin/sh\necho \"$@\" >>{}\n", log.display());
    stand_in(&at("bin"), "bootc", &bootc);
    let (mut report, mut calls) = (Value::Null, Vec::new());
    for time in dumps {
        if let Some(time) = time {
            let dump = at("pstore/dmesg-ramoops-0");
            write(
                &dump,
                "Kernel panic - not syncing: VFS: Unable to mount root fs\n",
            );
            let dump = fs::File::options().write(true).open(dump)?;
            dump.set_modified(UNIX_EPOCH + Duration::from_secs(*time))?;
        }
        let tool = "usr/libexec/mios/sec/panic_rollback.py";
        let out = run("python3")
            .args([tool, "--evaluate-rollback", "--json", "--pstore-dir"])
            .args([at("pstore")])
            .args(["--state-file"])
            .args([&saved])
            .path_first(&at("bin"))
            .ok()?;
        report = serde_json::from_str(&out)?;
        calls.push(fs::read_to_string(&log)?);
    }
    Ok((report, calls, below(dir.path(), "state")))
}

/// What `git check-ignore` says about a path, tracked or not.
fn ignored(path: &str) -> Result<bool, Box<dyn Error>> {
    let git = run("git")
        .args([
            "-c",
            "safe.directory=*",
            "check-ignore",
            "-q",
            "--no-index",
            path,
        ])
        .done()?;
    assert!(git.code < 2, "{}", git.err);
    Ok(git.code == 0)
}

const CASES: &[Case] = &[
    ("a unit setting takes its ports from the settings", || {
        assert_eq!(port_mistakes(settings()), [""; 0]);
        for (value, wrong) in [
            ("P=${MIOS_PORTS_DB}", None),
            ("P=${MIOS_PORTS_DB:-8600} /x/8600 a-8600 86001", None),
            ("P=8600", Some("8600")),
            ("P=${MIOS_PORTS_NOPE}", Some("NOPE")),
        ] {
            let data = format!("ports.db = 8600\nunits.u.Service = {{ Environment = [\"{value}\"], comment_1 = \"8600\" }}\n");
            let wrong: Vec<String> = wrong
                .iter()
                .map(|w| format!("units.u.Service.Environment: {w}"))
                .collect();
            assert_eq!(port_mistakes(&data.parse()?), wrong, "{value}");
        }
        Ok(())
    }),
    ("no unit or container names a retired port", || {
        let retired: Vec<i64> = setting(&["docs", "retired_ports"])
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_integer().unwrap())
            .collect();
        let named = |text: &str| {
            numbers(text, "")
                .into_iter()
                .filter(|n| retired.contains(n))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            named("u=http://localhost:8432/v1\nPublishPort=18432:1\n-8432"),
            [8432, 8432]
        );
        let dir = rendered()?;
        let mut units: Vec<(String, String)> = files(&format!("^{SYSTEM}/"))
            .iter()
            .map(|f| (f.to_string(), text(f).into()))
            .collect();
        for path in below(dir.path(), QUADLETS) {
            units.push((path.clone(), fs::read_to_string(dir.path().join(&path))?));
        }
        let found: Vec<_> = units
            .iter()
            .map(|(path, text)| (path, named(text)))
            .filter(|(_, ports)| !ports.is_empty())
            .collect();
        assert!(units.len() > 200 && found.is_empty(), "{found:?}");
        Ok(())
    }),
    (
        "the agents container reads its second model from the settings",
        || {
            let unit = text("usr/lib/systemd/system/mios-agents.service");
            lacks(
                unit,
                &[
                    setting(&["frontier", "lane_b_model"]).as_str().unwrap(),
                    "Environment=\"MIOS_FRONTIER_LANE_B_MODEL=",
                ],
            )?;
            lacks(unit, &["Environment=MIOS_FRONTIER_LANE_B_MODEL="])?;
            let file = "/run/mios-agents-frontier.env";
            let reads = unit_values(unit, "Service", "ExecStartPre");
            let write = reads.iter().find(|c| c.contains(file)).unwrap();
            // As systemd starts it: %% is a percent sign, any other % is a specifier, and
            // the tools of MiOS are not on the PATH.
            assert!(!write.replace("%%", "").contains('%'), "{write}");
            let dir = tempfile::tempdir()?;
            let out = dir.path().join("env");
            let script = write
                .strip_prefix("/bin/sh -c '")
                .and_then(|c| c.strip_suffix('\''));
            let script = script
                .unwrap()
                .replace("%%", "%")
                .replace(file, out.to_str().unwrap())
                .replace(
                    "/usr/libexec/mios/",
                    &format!("{}/usr/libexec/mios/", repo().display()),
                );
            run("sh")
                .args(["-c", &script])
                .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin")
                .env("MIOS_TOML_ROOT", repo())
                .ok()?;
            let model = setting(&["frontier", "lane_b_model"]);
            assert_eq!(
                fs::read_to_string(out)?,
                format!("MIOS_FRONTIER_LANE_B_MODEL={model}\n")
            );
            assert!(unit_values(unit, "Service", "EnvironmentFile")
                .contains(&format!("-{file}").as_str()));
            Ok(())
        },
    ),
    (
        "a container with extra rights must be on the roster",
        || {
            let dir = rendered()?;
            let check = || {
                native("mios-gate")
                    .args(["privileged-quadlets", "--root"])
                    .args([dir.path()])
            };
            check().ok()?;
            for (body, refused) in [
                ("User=900\nGroup=900\nPodmanArgs=--privileged", true),
                ("User=900\nAddCapability=CAP_SYS_ADMIN", true),
                ("User=900\nPrivileged=true", true),
                ("User=900\nAddDevice=", false),
            ] {
                write(
                    &dir.path().join(QUADLETS).join("x.container"),
                    &format!("[Container]\nImage=x\n{body}\n"),
                );
                if refused {
                    check()
                        .refused("x.container")
                        .map_err(|e| format!("{body}: {e}"))?;
                } else {
                    check().ok()?;
                }
            }
            Ok(())
        },
    ),
    (
        "every folder of MiOS state that a container binds exists before it starts",
        || {
            let dir = rendered()?;
            let (count, missing) = state_binds(dir.path())?;
            assert!(
                count > 20 && missing.is_empty(),
                "{count} binds, {missing:?}"
            );
            let conf = dir.path().join("usr/lib/tmpfiles.d/50-mios.conf");
            let kept: Vec<&str> = text("usr/lib/tmpfiles.d/50-mios.conf")
                .lines()
                .filter(|l| l.split_whitespace().nth(1) != Some("/var/lib/mios/radosgw"))
                .collect();
            write(&conf, &kept.join("\n"));
            let unit = "[Unit]\nConditionPathExists=/srv/ready/file\nConditionPathExists=/srv/each/%i\n[Container]\nVolume=/srv/ready:/a\nVolume=/srv/nope:/b:Z\nVolume=/srv/each/%i:/c\nVolume=/etc/x:/d\nVolume=/var/lib/mios/login/vote:/e\n";
            write(&dir.path().join(QUADLETS).join("x.container"), unit);
            let wrong = [
                "mios-radosgw.container: /var/lib/mios/radosgw",
                "x.container: /srv/nope",
                "x.container: /srv/each/%i",
                "x.container: /var/lib/mios/login/vote",
            ];
            assert_eq!(
                state_binds(dir.path())?.1,
                wrong.map(|w| format!("{QUADLETS}/{w}"))
            );
            Ok(())
        },
    ),
    (
        "files that the build renders are ignored, and those written by hand are tracked",
        || {
            let listed: Vec<&str> = text(".gitignore")
                .lines()
                .filter_map(|l| l.strip_prefix('/'))
                .collect();
            let dir = rendered()?;
            let mut outputs: Vec<String> = ["usr/share/applications", QUADLETS]
                .iter()
                .flat_map(|f| below(dir.path(), f))
                .collect();
            outputs.retain(|path| !path.ends_with("@.container") || !path.contains("/users/"));
            let drop_ins = listed
                .iter()
                .filter(|l| l.starts_with("usr/share/mios/dropins/"))
                .map(|l| l.to_string());
            outputs.extend(drop_ins);
            for (folder, least) in [
                ("usr/share/applications/", 10),
                (QUADLETS, 30),
                ("usr/share/mios/dropins/", 7),
            ] {
                assert!(
                    outputs.iter().filter(|o| o.starts_with(folder)).count() >= least,
                    "{folder}"
                );
            }
            for path in &outputs {
                assert!(
                    ignored(path)? && files(&format!("^{}$", regex::escape(path))).is_empty(),
                    "{path}"
                );
            }
            for path in [
                "usr/share/applications/hyprland-mimeapps.list",
                "usr/share/mios/dropins/bare-metal-only.conf",
                "usr/share/mios/dropins/mios-virt-gate.conf",
                "usr/share/mios/dropins/mios-wsl2.conf",
                "usr/share/containers/systemd/users/mios-coderun-sandbox@.container",
                "usr/share/containers/systemd/users/mios-microvm-krun@.container",
            ] {
                assert!(
                    !outputs.contains(&path.into())
                        && files(&format!("^{}$", regex::escape(path))).len() == 1,
                    "{path}"
                );
            }
            let steps = format!("{:?}", setting(&["generation", "sync", "steps"]));
            has(&steps, &["pod-quadlets", "render-desktop", "blade-dropins"])
        },
    ),
    (
        "one tmpfiles file holds every folder, the greeter's once",
        || {
            let one = "usr/lib/tmpfiles.d/50-mios.conf";
            assert_eq!(files("^usr/lib/tmpfiles.d/"), [one]);
            let greeter =
                |line: &&str| line.trim() == "d /var/cache/mios-greeter 0750 greetd greetd -";
            assert_eq!(text(one).lines().filter(greeter).count(), 1);
            assert!(!ignored(one)? && ignored("usr/lib/tmpfiles.d/mios-greeter.conf")?);
            Ok(())
        },
    ),
    (
        "the live-boot overlay masks only the second console",
        || {
            let units =
                files(r"^docs/agy/w10-live-boot/overlay/etc/systemd/system/getty@tty\d+\.service$");
            assert_eq!(units.len(), 1, "{units:?}");
            assert!(units[0].ends_with("/getty@tty2.service"));
            assert_eq!(
                fs::read_link(repo().join(units[0]))?,
                Path::new("/dev/null")
            );
            Ok(())
        },
    ),
    ("a timer without a calendar time is not persistent", || {
        // systemd counts the saved stamp of a persistent timer as a run: started after its boot delay, it never fires.
        let timers = files(r"^usr/lib/systemd/(system|user)/[^/]+\.timer$");
        assert!(timers
            .iter()
            .any(|t| t.ends_with("/mios-suggestion-refresh.timer")));
        let wrong = |path: &&&str| {
            let of = |key| unit_values(text(path), "Timer", key);
            of("Persistent")
                .iter()
                .any(|v| ["true", "yes", "on", "1"].contains(&v.to_lowercase().as_str()))
                && of("OnCalendar").is_empty()
        };
        assert_eq!(timers.iter().filter(wrong).collect::<Vec<_>>(), [&""; 0]);
        Ok(())
    }),
    (
        "a pod does not start a container that replaces a native service",
        || {
            let pulled = |containers: &toml::Table| {
                let of = |c: &toml::Value, section: &str, key: &str| {
                    c.get(section).and_then(|s| s.get(key)).cloned()
                };
                let wrong = containers.iter().filter(|(_, c)| {
                    of(c, "Unit", "Conflicts").is_some()
                        && of(c, "Container", "Pod").is_some()
                        && of(c, "Container", "StartWithPod")
                            .is_none_or(|v| v.as_str() != Some("false"))
                });
                wrong.map(|(name, _)| name.clone()).collect::<Vec<_>>()
            };
            assert_eq!(
                pulled(setting(&["containers"]).as_table().unwrap()),
                [""; 0]
            );
            let planted = "a = { Unit.Conflicts = \"n\", Container.Pod = \"p\" }\nb = { Unit.Conflicts = \"n\", Container = { Pod = \"p\", StartWithPod = \"false\" } }";
            assert_eq!(pulled(&planted.parse()?), ["a"]);
            Ok(())
        },
    ),
    (
        "the gateway and its dashboard start only with complete packages",
        || {
            let dir = tempfile::tempdir()?;
            let base = dir.path();
            if run("python3")
                .args(["-m", "venv", "--without-pip"])
                .args([base.join("venv")])
                .done()
                .map_or(true, |d| d.code != 0)
            {
                return skip("needs python3 with venv");
            }
            let python = base.join("venv/bin/python3").display().to_string();
            let site = run(&python)
                .args([
                    "-c",
                    "import sysconfig; print(sysconfig.get_paths()['purelib'])",
                ])
                .ok()?;
            let site = Path::new(site.trim());
            let packages = |root: &Path, names: &[&str]| {
                for name in names {
                    write(
                        &root.join(name).join("__init__.py"),
                        "raise RuntimeError('a readiness check must not start the program')\n",
                    );
                }
                write(&root.join("hermes_cli/main.py"), "");
                write(&root.join("hermes_cli/web_server.py"), "");
            };
            let editable = |finder: &str| {
                write(&site.join("mios_condition_finder.py"), finder);
                write(
                    &site.join("mios_condition.pth"),
                    "import mios_condition_finder\n",
                );
            };
            let finder = |source: &Path| {
                format!(
                "import importlib.machinery, sys\nclass Finder:\n    @classmethod\n    def find_spec(cls, name, path=None, target=None):\n        \
                 if name in ('hermes_cli', 'gateway'):\n            return importlib.machinery.PathFinder.find_spec(name, [{:?}])\nsys.meta_path.append(Finder)\n",
                source.display().to_string()
            )
            };
            // The dashboard's page belongs to the two backend files whose hashes it names: here, empty files.
            let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
            let receipt = base.join("page/mios-dashboard-artifact.json");
            let hashes = format!("{{\"source_inputs_sha256\": {{\"hermes_cli/main.py\": \"{empty}\", \"hermes_cli/web_server.py\": \"{empty}\"}}}}");
            write(&base.join("page/index.html"), "<script src=assets/app.js>");
            write(&base.join("page/assets/app.js"), "1");
            write(&receipt, &hashes);
            let starts = |name: &str| -> Result<bool, Box<dyn Error>> {
                let unit = text(&format!("{SYSTEM}/{name}.service")).to_string();
                let command = unit_values(&unit, "Service", "ExecCondition")[0];
                assert!(command.starts_with(&format!("{PYTHON} ")), "{command}");
                let home = base.join("home");
                let done = run("sh")
                    .args(["-c", &command.replacen(PYTHON, &python, 1)])
                    .dir(base)
                    .env("HOME", &home)
                    .env("HERMES_HOME", &home)
                    .env("PYTHONPATH", base)
                    .env("HERMES_WEB_DIST", base.join("page"))
                    .done()?;
                assert!(!home.exists(), "a readiness check made application state");
                lacks(&done.err, &["must not start the program"])?;
                Ok(done.code == 0)
            };
            let both = |expected: bool, what: &str| -> Check {
                for name in ["hermes-worker", "hermes-dashboard"] {
                    assert_eq!(starts(name)?, expected, "{name} with {what}");
                }
                Ok(())
            };
            packages(site, &["hermes_cli", "gateway"]);
            both(true, "copied packages")?;
            for (path, broken) in [
                ("page/assets/app.js", ""),
                ("page/index.html", "x"),
                ("page/mios-dashboard-artifact.json", "{}"),
            ] {
                let good = fs::read_to_string(base.join(path))?;
                write(&base.join(path), broken);
                assert!(
                    !starts("hermes-dashboard")? && starts("hermes-worker")?,
                    "broken {path}"
                );
                write(&base.join(path), &good);
            }
            fs::remove_dir_all(site.join("gateway"))?;
            packages(base, &["gateway"]);
            both(false, "one package only in the working folder")?;
            fs::remove_dir_all(site.join("hermes_cli"))?;
            let source = base.join("source");
            editable(&finder(&source));
            both(false, "a missing editable source")?;
            packages(&source, &["hermes_cli", "gateway"]);
            both(true, "editable packages")?;
            editable("raise RuntimeError('planted broken finder')\n");
            both(false, "a broken finder")?;
            for (name, programs) in [
                ("hermes-worker", &["hermes"][..]),
                ("hermes-dashboard", &["hermes", "fastapi"]),
            ] {
                let unit = text(&format!("{SYSTEM}/{name}.service"));
                let paths = words(unit, "ConditionPathExists");
                assert!(
                    programs
                        .iter()
                        .all(|p| paths.contains(&format!("/usr/lib/mios/agents/.venv/bin/{p}"))),
                    "{name}: {paths:?}"
                );
                assert_eq!(words(unit, "ConditionPathExistsGlob"), [""; 0]);
            }
            Ok(())
        },
    ),
    (
        "a guard for a missing device or a read-only folder only adds conditions",
        || {
            for (path, conditions) in GUARDS
                .iter()
                .map(|(path, conditions, _)| (path, conditions))
            {
                let unit = text(&format!("{SYSTEM}/{path}"));
                let lines: Vec<&str> = unit
                    .lines()
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .collect();
                assert_eq!(lines[0], "[Unit]", "{path}");
                assert_eq!(&lines[1..], *conditions, "{path}");
            }
            Ok(())
        },
    ),
    (
        "a guard holds a unit back exactly when its device or folder is missing",
        || {
            let base = [
                "--ro-bind",
                "/",
                "/",
                "--tmpfs",
                "/tmp",
                "--tmpfs",
                "/run",
                "--dev",
                "/dev",
            ];
            let ready = |program: &str, args: &[&str]| {
                installed(program) && run(program).args(args).done().is_ok_and(|d| d.code == 0)
            };
            if !ready("bwrap", &["--ro-bind", "/", "/", "true"])
                || !ready(
                    "systemd-analyze",
                    &["condition", "ConditionPathIsReadWrite=/usr"],
                )
            {
                return skip("needs bwrap, systemd-analyze and a writable /usr");
            }
            for (path, conditions, hosts) in GUARDS {
                for (mounts, starts) in *hosts {
                    let done = run("bwrap")
                        .args(base)
                        .args(mounts.split_whitespace())
                        .args(["--", "systemd-analyze", "condition"])
                        .args(*conditions)
                        .done()?;
                    let said = done.out + &done.err;
                    has(
                        &said,
                        &[if *starts {
                            "Conditions succeeded"
                        } else {
                            "Conditions failed"
                        }],
                    )
                    .map_err(|e| format!("{path} {mounts}: {e}\n{said}"))?;
                    assert_eq!(done.code == 0, *starts, "{path} {mounts}");
                }
            }
            Ok(())
        },
    ),
    (
        "the text greeter starts although it cannot remember the last session",
        || {
            if Path::new("/var/lib/greetd").exists() {
                return skip("would touch this machine's greeter");
            }
            let dir = tempfile::tempdir()?;
            let greeter = stand_in(dir.path(), "greeter", "#!/bin/sh\necho greeter ran\n");
            let shipped = text("usr/share/mios/mios.toml");
            let changed = Regex::new(r#"(?m)^tuigreet\s*=\s*"/usr/bin/tuigreet""#)?
                .replace_all(shipped, format!("tuigreet = {greeter:?}"));
            let changed = Regex::new(r"(?m)^console_palette\s*=\s*true")?
                .replace(&changed, "console_palette = false");
            write(&dir.path().join("usr/share/mios/mios.toml"), &changed);
            let done = run("bash")
                .args([
                    "tools/lib/native.sh",
                    "mios-gen",
                    "hyprland-greeter",
                    "--kind",
                    "tuigreet",
                    "--root",
                ])
                .args([dir.path()])
                .env("XDG_RUNTIME_DIR", dir.path())
                .env("MIOS_USER_TOML", dir.path().join("none"))
                .env("MIOS_USER_TOML_D", dir.path().join("none.d"))
                .done()?;
            assert_eq!(
                (done.code, done.out.as_str()),
                (0, "greeter ran\n"),
                "{}",
                done.err
            );
            has(&done.err, &["/var/lib/greetd"])
        },
    ),
    ("no role's boot has an ordering cycle", || {
        booted(|root| {
            for role in ROLES {
                assert_eq!(
                    cycles(root, &format!("mios-{role}.target"))?,
                    [""; 0],
                    "{role}"
                );
            }
            Ok(())
        })
    }),
    (
        "the cycle check sees a cycle, a missing role and a missing target",
        || {
            booted(|root| {
                for missing in ["mios-compute.target", "local-fs.target"] {
                    let (unit, aside) = (root.join(SYSTEM).join(missing), root.join(missing));
                    fs::rename(&unit, &aside)?;
                    let why = cycles(root, "mios-compute.target")
                        .expect_err(missing)
                        .to_string();
                    has(&why, &[missing])?;
                    fs::rename(aside, unit)?;
                }
                let unit = root.join(SYSTEM).join("test-cycle.service");
                write(&unit, "[Unit]\nBefore=basic.target\n[Service]\nType=oneshot\nExecStart=/usr/bin/true\n");
                symlink(
                    &unit,
                    root.join("etc/systemd/system/multi-user.target.wants/test-cycle.service"),
                )?;
                assert!(cycles(root, "multi-user.target")?
                    .iter()
                    .any(|c| c.contains("test-cycle.service")));
                Ok(())
            })
        },
    ),
    ("a boot starts every enabled unit", || {
        booted(|root| {
            let folders = [root.join("etc/systemd/system"), root.join(SYSTEM)];
            let mut started = BTreeSet::new();
            let mut queue: Vec<String> = ROLES
                .iter()
                .map(|role| format!("mios-{role}.target"))
                .collect();
            queue.extend(["default.target".into(), "graphical.target".into()]);
            while let Some(unit) = queue.pop() {
                if !started.insert(unit.clone()) {
                    continue;
                }
                for folder in &folders {
                    let names = |suffix: &str| below(folder, &format!("{unit}.{suffix}"));
                    queue.extend(
                        ["wants", "requires", "upholds"]
                            .iter()
                            .flat_map(|s| names(s))
                            .map(|p| p.rsplit('/').next().unwrap().to_string()),
                    );
                    for path in names("d")
                        .iter()
                        .filter(|p| p.ends_with(".conf"))
                        .chain([&unit])
                    {
                        let body = fs::read_to_string(folder.join(path)).unwrap_or_default();
                        queue.extend(
                            ["Wants", "Requires", "BindsTo", "Upholds"]
                                .iter()
                                .flat_map(|key| words(&body, key)),
                        );
                    }
                }
            }
            let triggers = |unit: &str| {
                unit.strip_suffix(".service").is_some_and(|stem| {
                    ["timer", "path", "socket"]
                        .iter()
                        .any(|kind| started.contains(&format!("{stem}.{kind}")))
                })
            };
            // The initrd starts mios-verify.service, through initrd-root-fs.target.
            let idle: Vec<String> = roster()
                .into_iter()
                .filter(|u| !started.contains(u) && !triggers(u) && u != "mios-verify.service")
                .collect();
            assert_eq!(idle, [""; 0], "nothing that a boot starts pulls these in");
            Ok(())
        })
    }),
    ("no unit is ordered both before and after another", || {
        assert_eq!(
            words(
                "[Unit]\nWants=old\nWants=\nWants=a \\\n b\n[Install]\nWantedBy=x\nWantedBy=\n",
                "Wants"
            ),
            ["a", "b"]
        );
        assert_eq!(
            words("[Install]\nWantedBy=x\nWantedBy=\n", "WantedBy"),
            [""; 0]
        );
        let mut wrong = BTreeMap::new();
        for path in files(&format!(r"^{SYSTEM}/[^/]+\.[^/]+$")) {
            let after = words(text(path), "After");
            let both: Vec<String> = words(text(path), "Before")
                .into_iter()
                .filter(|unit| after.contains(unit))
                .collect();
            if !both.is_empty() {
                wrong.insert(path, both);
            }
        }
        assert!(wrong.is_empty(), "{wrong:?}");
        // systemd drops local-fs.target when a unit of another package makes a cycle with it.
        let secrets = text("usr/lib/systemd/system/mios-secret-init.service");
        assert!(words(secrets, "After").contains(&"systemd-remount-fs.service".into()));
        Ok(())
    }),
    (
        "only a third boot in a row that crashed goes back to the previous image",
        || {
            let half = Some("{\"failure_count\": 2, \"histo");
            for (what, state, dumps, count, calls) in [
                (
                    "three crashes",
                    None,
                    &[Some(1), Some(2), Some(3)][..],
                    3,
                    &["", "", "rollback\n"][..],
                ),
                ("two crashes", None, &[Some(1), Some(2)], 2, &["", ""]),
                ("one dump read again", None, &[Some(2); 5], 1, &[""; 5]),
                ("no crash", None, &[None], 0, &[""]),
                (
                    "a half-written state",
                    half,
                    &[Some(3), Some(4)],
                    2,
                    &["", ""],
                ),
            ] {
                let (report, called, left) = crashes(state, dumps)?;
                assert_eq!(called, calls, "{what}");
                let status = if count == 3 {
                    "rollback_triggered"
                } else {
                    "healthy"
                };
                assert_eq!(
                    (&report["status"], &report["failure_count"]),
                    (&status.into(), &count.into()),
                    "{what}"
                );
                // The broken state is kept aside, and no temporary file stays.
                let mut kept = vec!["state/boot_fails.json"; usize::from(count > 0)];
                kept.extend(state.map(|_| "state/boot_fails.json.corrupt"));
                assert_eq!(left, kept, "{what}");
            }
            Ok(())
        },
    ),
    (
        "every health check runs and reports, and only a host with a previous image may reboot",
        || {
            let unit = "greenboot-healthcheck.service";
            let hides = Regex::new("^(Exec)?(Condition|Assert)")?;
            for line in files(&format!("^{SYSTEM}/{unit}.d/"))
                .iter()
                .flat_map(|f| text(f).lines())
            {
                assert!(!hides.is_match(line), "{line} skips every check");
            }
            lacks(
                &setting(&["security", "preset_hold", "units"]).to_string(),
                &[unit],
            )?;
            let checks = shipped_checks();
            for (images, status) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let (code, said, ran, called) = health(images, status)?;
                let (word, verdict) = if status == 0 {
                    ("passed: ", "GREEN")
                } else {
                    ("FAILED: ", "RED")
                };
                assert_eq!(
                    (code, ran),
                    (status, checks.iter().map(|c| c.to_string()).collect())
                );
                assert_eq!(
                    said.lines().filter(|l| l.starts_with(word)).count(),
                    checks.len(),
                    "{said}"
                );
                has(&said, &[&format!("status is {verdict}")])?;
                if status == 1 {
                    // GRUB boots another entry once a counter that is left behind runs out.
                    assert_eq!(called, "grub2-editenv - unset boot_counter\n");
                }
            }
            assert_eq!(health(2, 1)?.3, "greenboot health-check\n");
            Ok(())
        },
    ),
];
/// The drop-ins that hold a unit back, their conditions, and hosts as bwrap mounts with whether the unit starts there.
type Guard = (
    &'static str,
    &'static [&'static str],
    &'static [(&'static str, bool)],
);
const GUARDS: &[Guard] = &[
    (
        "akmods.service.d/20-mios-runtime-writable.conf",
        &[
            "ConditionPathIsReadWrite=/var",
            "ConditionPathIsReadWrite=/usr",
        ],
        &[
            ("--tmpfs /var --bind /usr /usr", true),
            ("--bind /usr /usr", false),
            ("--tmpfs /var", false),
        ],
    ),
    (
        "mios-rdp-firewall.service.d/20-mios-config-writable.conf",
        &["ConditionPathIsReadWrite=/etc/firewalld"],
        &[
            ("--tmpfs /etc --dir /etc/firewalld", true),
            ("--tmpfs /etc --dir /etc/firewalld --remount-ro /etc", false),
        ],
    ),
    (
        "nvidia-persistenced.service.d/20-mios-device-present.conf",
        &["ConditionPathExists=/dev/nvidiactl"],
        &[("--dir /dev/nvidiactl", true), ("", false)],
    ),
    (
        "systemd-repart.service.d/20-mios-image-boot.conf",
        &["ConditionPathExists=/run/ostree-booted"],
        &[("--dir /run/ostree-booted", true), ("", false)],
    ),
];
#[test]
fn cases() {
    table(CASES);
}
