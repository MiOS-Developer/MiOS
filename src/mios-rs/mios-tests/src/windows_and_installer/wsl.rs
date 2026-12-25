// AI-hint: Tests of the WSL guest and its units, the Windows Quadlets and the one-line install's settings, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml, usr/lib/systemd/system/mios-wsl-early.service, etc/profile.d/50-mios.sh
use crate::support::*;
use regex::Regex;
use std::{error::Error, fs, os::unix::fs::PermissionsExt, path::PathBuf};
use tempfile::{tempdir, TempDir};
use toml::Value;

/// A dotted path in a table; a number picks from a list.
fn at<'a>(from: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(from, |v, key| {
        key.parse::<usize>()
            .map_or_else(|_| v.get(key), |i| v.get(i))
    })
}
/// The setting's values as text; none for an absent one.
fn values(from: &Value, path: &str) -> Vec<String> {
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), String::from);
    match at(from, path) {
        Some(Value::Array(all)) => all.iter().map(text).collect(),
        value => value.iter().map(|v| text(v)).collect(),
    }
}
fn must(good: bool, why: &str) -> Check {
    good.then_some(()).ok_or_else(|| why.into())
}
fn refused_for(result: Check, why: &str) {
    let found = result.expect_err(why).to_string();
    assert!(found.contains(why), "wanted {why}: {found}");
}
fn fields<const N: usize>(line: &str) -> [&str; N] {
    let all: Vec<_> = line.trim().split(" | ").collect();
    all.try_into().expect(line)
}
/// The shipped settings pass; each one-value change (a line: path | value | reason) is refused for its reason.
fn two_sided(check: fn(&Value) -> Check, planted: &str) -> Check {
    let shipped = Value::Table(settings().clone());
    check(&shipped)?;
    for line in planted.trim().lines() {
        let [path, value, why] = fields(line);
        let mut broken = shipped.clone();
        let changed = path.split('.').fold(&mut broken, |v, key| match v {
            Value::Array(all) => &mut all[key.parse::<usize>().unwrap()],
            _ => (v.as_table_mut().unwrap().entry(key)).or_insert(false.into()),
        });
        *changed = value.into();
        refused_for(check(&broken), why);
    }
    Ok(())
}

/// Runs a unit's command with stand-ins: miosd comes first, the script only if miosd fails.
fn falls_back(line: &str, action: &str, script: &str) -> Check {
    for (code, wanted) in [(0, "miosd"), (1, "miosd,script")] {
        let dir = tempdir()?;
        let path = dir.path().display();
        let miosd =
            format!("#!/bin/sh\n[ \"$*\" = 'wsl {action}' ] && printf miosd\nexit {code}\n");
        stand_in(dir.path(), "miosd", &miosd);
        stand_in(dir.path(), script, "#!/bin/sh\nprintf ,script\n");
        let line = line.replace("/usr/bin/", &format!("{path}/"));
        let line = line.replace("/usr/libexec/mios/", &format!("{path}/"));
        let out = run("sh").args(["-c", &line]).done()?.out;
        must(out == wanted, &format!("{line} ran {out:?}, not {wanted}"))?;
    }
    Ok(())
}

/// A root that looks like a WSL guest, with stand-ins in bin for the programs that would reach this machine.
fn guest() -> Result<TempDir, Box<dyn Error>> {
    let root = tempdir()?;
    for dir in ["etc", "run/WSL", "dev", "mnt/wslg", "tmp"] {
        fs::create_dir_all(root.path().join(dir))?;
    }
    write(
        &root.path().join("usr/lib/wsl.conf"),
        "[boot]\nsystemd=true\n",
    );
    for name in ["ip", "podman", "logger", "systemd-detect-virt"] {
        stand_in(&root.path().join("bin"), name, "#!/bin/sh\nexit 1\n");
    }
    Ok(root)
}
fn wsl_boot(action: &str, root: &TempDir) -> Run {
    let run = native("miosd").args(["wsl", action, "--root"]);
    run.args([root.path()]).path_first(&root.path().join("bin"))
}

/// Fails where a Windows Quadlet differs from the Linux one and `[windows_quadlets]` does not allow it.
fn quadlet(name: &str, file: &str) -> Check {
    let spec = setting(&["windows_quadlets", name]);
    let text = |key: &str| spec[key].as_str().unwrap();
    let (kind, item) = text("source").split_once('.').unwrap();
    let (source, allowed) = (setting(&[kind, item]), values(spec, "platform_keys"));
    let mut same = match kind {
        "containers" => vec![("Container", "Image"), ("Container", "ContainerName")],
        _ => ["Gateway", "Subnet", "Label"]
            .map(|k| ("Network", k))
            .to_vec(),
    };
    let mut section = "";
    for line in file.lines().filter(|line| !line.starts_with('#')) {
        match line.split_once('=') {
            Some((key, _)) if !allowed.iter().any(|k| k == key) => same.push((section, key)),
            None if line.starts_with('[') => section = line.trim_matches(['[', ']']),
            _ => {}
        }
    }
    for (section, key) in same {
        let linux = match key {
            "Image" => format!("engine.{}.{section}.{key}", text("image_engine")),
            _ => format!("{section}.{key}"),
        };
        let shipped = unit_values(file, section, key);
        let good = !shipped.is_empty() && shipped == values(source, &linux);
        must(good, &format!("{section}.{key} differs: {shipped:?}"))?;
    }
    if kind == "containers" {
        let shipped = |key| unit_values(file, "Container", key).join(" ");
        let image = Regex::new(r"^\$\{[A-Z0-9_]+:-[^}@]*\}$")?;
        must(image.is_match(&shipped("Image")), "a fixed image")?;
        let port = format!(r"\$\{{{}(:-\d+)?\}}", text("port_key"));
        let linux = values(source, "Container.Exec").concat();
        must(Regex::new(&port)?.is_match(&linux), "a fixed Linux port")?;
        let float = Regex::new(&port.replace(")?", ")"))?;
        must(float.is_match(&shipped("Exec")), "a fixed port")?;
        let library = format!("LD_LIBRARY_PATH={}", text("wsl_ld_library_path"));
        let mut paths = unit_values(file, "Container", "Environment");
        paths.retain(|v| v.starts_with("LD_LIBRARY_PATH="));
        must(paths == [library], "wrong LD_LIBRARY_PATH")?;
    }
    Ok(())
}

fn entrypoints(shell: &str, powershell: &str) -> Check {
    let known = setting(&["bootstrap", "entrypoints"]);
    let urls = ["raw_install_url", "raw_getmios_url"].map(|key| known[key].as_str().unwrap());
    let keys = values(known, "guarded_env_keys");
    let url = Regex::new(r#"https?://[^\s"')]+"#)?;
    let name = Regex::new(r"\$\{?(?:env:)?(MIOS_[A-Z0-9_]+)")?;
    for (file, own) in [(shell, urls[0]), (powershell, urls[1])] {
        must(file.contains(own), &format!("lacks {own}"))?;
        for url in url.find_iter(file).map(|m| m.as_str()) {
            must(urls.contains(&url), &format!("undeclared {url}"))?;
        }
        for line in file.lines() {
            for key in name.captures_iter(line).map(|c| c[1].to_string()) {
                must(keys.contains(&key), &format!("undeclared {key}"))?;
                let guarded = file != shell || line.contains(":-");
                must(guarded, &format!("unguarded {key}"))?;
            }
        }
    }
    Ok(())
}

fn one_line_install(settings: &Value) -> Check {
    let text = |path: &str| values(settings, &format!("bootstrap.{path}")).concat();
    let url = r"^https://raw\.githubusercontent\.com/[A-Za-z0-9_./%-]+/Get-MiOS\.ps1$";
    must(
        Regex::new(url)?.is_match(&text("oneliner_url")),
        "oneliner_url",
    )?;
    has(&text("oneliner.failure_format"), &["{step}", "{key}"])?;
    must(!text("oneliner.ledger").is_empty(), "no ledger")?;
    let phases = values(settings, "install_phases.full.names");
    must(text("oneliner.steps.3").is_empty(), "a fourth step")?;
    for (i, wanted) in ["install", "build", "runtime"].iter().enumerate() {
        let [step, key, gate] =
            ["step", "key", "gate"].map(|k| text(&format!("oneliner.steps.{i}.{k}")));
        must(step == *wanted, &format!("step {i} is {step}"))?;
        must(
            at(settings, &key).is_some(),
            &format!("{step} names no setting: {key}"),
        )?;
        must(
            phases.contains(&gate),
            &format!("{step} names no phase: {gate}"),
        )?;
    }
    Ok(())
}

fn windows_host(settings: &Value) -> Check {
    let dsc = |key: &str| values(settings, &format!("windows.dsc.{key}"));
    let kinds = ["package_resource", "feature_resource", "registry_resource"];
    for key in ["enable", "schema", "document_path"].iter().chain(&kinds) {
        must(!dsc(key).concat().is_empty(), &format!("no {key}"))?;
    }
    has(&dsc("set_cmd").concat(), &["dsc config set"])?;
    has(&dsc("test_cmd").concat(), &["dsc config test"])?;
    let entry = Regex::new(r"^HK[A-Z]+\\[^|]+\|[^|]+\|\d+$")?;
    let registry = dsc("registry");
    let good = !registry.is_empty() && registry.iter().all(|line| entry.is_match(line));
    must(good, "a registry line is not KEY|NAME|NUMBER")?;
    let prereqs = &settings["bootstrap"]["prereqs"];
    let features = prereqs["features"].as_table();
    let named = features.is_some_and(|all| all.values().any(Value::is_str));
    must(named, "no Windows feature")?;
    let mut packages = values(settings, "packages.windows.pkgs");
    let needed = prereqs.as_table().unwrap().iter();
    let needed = needed.filter(|(key, value)| key.ends_with("_pkg") && value.is_str());
    packages.extend(needed.map(|(_, value)| value.as_str().unwrap().into()));
    let mut packages: Vec<_> = packages.iter().map(|p| p.to_lowercase()).collect();
    packages.sort();
    let twice = packages.windows(2).find(|pair| pair[0] == pair[1]);
    must(
        !packages.is_empty() && twice.is_none(),
        &format!("declared twice: {twice:?}"),
    )
}

/// The mios-wsl-keepalive unit's command; Windows and the WSL programs are stand-ins.
fn keep_alive(value: &str, powershell: &str) -> Result<Done, Box<dyn Error>> {
    let unit = setting(&["units", "mios-wsl-keepalive.service"]);
    let line = &unit["Service"]["ExecStart"];
    let bin = tempdir()?;
    let get = format!("#!/bin/sh\ncase $* in 'paths powershell_exe') echo {powershell};; 'wsl2 keep_alive true') echo {value};; esac\n");
    stand_in(bin.path(), "mios-toml-get", &get);
    let path = "#!/bin/sh\ncase $1 in -m) printf //wsl.localhost/podman-Guest;; *) printf W:;; esac\nprintf %s \"$2\"\n";
    stand_in(bin.path(), "wslpath", path);
    // Its tools are named by their full path: a system service has no /usr/libexec/mios on PATH.
    let tools = format!("{}/", bin.path().display());
    let line = line.as_str().unwrap().replace("/usr/libexec/mios/", &tools);
    run("sh").args(["-c", &line]).path_first(bin.path()).done()
}

const CASES: &[Case] = &[
    ("the boot units fall back to the script", || {
        for (unit, action, script) in [
            ("system/mios-wsl-early", "early", "wsl-early"),
            ("system/mios-wsl-init", "init", "wsl-init"),
            (
                "user/mios-wsl-theme-bridge",
                "theme-bridge",
                "wsl-theme-bridge.sh",
            ),
            ("user/mios-wslg-env", "wslg-env", "mios-wslg-env-import"),
        ] {
            let unit = text(&format!("usr/lib/systemd/{unit}.service"));
            assert_eq!(
                unit_values(unit, "Unit", "ConditionVirtualization"),
                ["wsl"]
            );
            falls_back(unit_values(unit, "Service", "ExecStart")[0], action, script)?;
        }
        let (miosd, script) = ("/usr/bin/miosd wsl early", "/usr/libexec/mios/wsl-early");
        for broken in [script, miosd, &format!("{script} || {miosd}")] {
            refused_for(falls_back(broken, "early", "wsl-early"), "not miosd");
        }
        // A sandbox would get its own mounts, and the early unit changes those of the host.
        let early = text("usr/lib/systemd/system/mios-wsl-early.service");
        let own = Regex::new("(?m)^(PrivateTmp|ProtectSystem|ReadWritePaths)=")?;
        must(!own.is_match(early), "the early unit is sandboxed")
    }),
    ("miosd wsl init repairs the guest", || {
        let guest = guest()?;
        let conf = guest.path().join("etc/wsl.conf");
        let tail = "usr/libexec/mios/wsl-init";
        write(&conf, "drifted\n");
        stand_in(guest.path(), tail, "#!/bin/sh\necho \"tail got $*\"\n");
        has(&wsl_boot("init", &guest).ok()?, &["tail got --tail\n"])?;
        assert_eq!(fs::read_to_string(&conf)?, "[boot]\nsystemd=true\n");
        assert_eq!(fs::metadata(&conf)?.permissions().mode() & 0o777, 0o644);
        let mut etc = fs::read_dir(guest.path().join("etc"))?.flatten();
        assert!(etc.any(|e| e
            .file_name()
            .to_string_lossy()
            .starts_with("wsl.conf.drifted-")));
        let link = fs::read_link(guest.path().join("tmp/.X11-unix"))?;
        assert_eq!(link, PathBuf::from("/mnt/wslg/.X11-unix"));
        stand_in(guest.path(), tail, "#!/bin/sh\nexit 1\n");
        wsl_boot("init", &guest).refused("wsl-init --tail failed")?;
        has(text(tail), &["== --tail ]]"])
    }),
    ("miosd wsl early marks only a WSL guest", || {
        let (wsl, other, linked) = (guest()?, guest()?, guest()?);
        let marker = |root: &TempDir| root.path().join("run/mios-is-wsl");
        fs::remove_dir(other.path().join("run/WSL"))?;
        std::os::unix::fs::symlink("/nonexistent", marker(&linked))?;
        wsl_boot("early", &wsl).ok()?;
        wsl_boot("early", &other).ok()?;
        assert!(marker(&wsl).is_file() && !marker(&other).exists());
        let done = wsl_boot("early", &linked).done()?;
        assert_eq!(done.code, 0);
        has(&done.err, &["refused WSL runtime marker"])
    }),
    ("the guest sets the Windows keep-alive", || {
        let script = "usr/share/mios/windows/mios-wsl-keepalive.ps1";
        assert!(repo().join(script).is_file());
        for (value, action) in [("true", "-Install"), ("false", "-Uninstall")] {
            let done = keep_alive(value, "/usr/bin/echo")?;
            assert_eq!(done.code, 0, "{done:?}");
            let wanted = format!("-ExecutionPolicy Bypass -File W:/{script} {action} -FromConfig -Distro podman-Guest\n");
            assert!(done.out.ends_with(&wanted), "{done:?}");
        }
        assert_ne!(keep_alive("true", "/usr/bin/false")?.code, 0);
        Ok(())
    }),
    ("every WSL boot sets the keep-alive", || {
        assert_eq!(setting(&["wsl2", "keep_alive"]).as_bool(), Some(true));
        let unit = setting(&["units", "mios-wsl-keepalive.service"]);
        let value = |path: &str| values(unit, path).join(" ");
        assert_eq!(value("Unit.ConditionVirtualization"), "wsl");
        has(&value("Unit.After"), &["mios-wsl-interop-priority.service"])?;
        // operator-identity writes the host's login name into every unit with this User.
        assert_eq!(value("Service.User"), "${MIOS_IDENTITY_USERNAME}");
        // systemd would expand ${...} before the shell sees it.
        lacks(&value("Service.ExecStart"), &["${"])?;
        let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
        has(preset, &["\nenable mios-wsl-keepalive.service\n"])?;
        // A guest updated with git never replays the presets; this unit is already enabled there.
        let enabled = setting(&["units", "mios-wsl-interop-priority.service"]);
        let wants = values(enabled, "Unit.Wants").join(" ");
        has(&wants, &["mios-wsl-keepalive.service"])
    }),
    ("only a WSL shell gets the host's GPU tools", || {
        let profile = text("etc/profile.d/50-mios.sh");
        let snippet = profile.split_once("# Snippet: mios-wslg-gpu.sh").unwrap().1;
        let snippet = snippet.split_once("# Snippet: mios-wslg.sh").unwrap().0;
        let dir = tempdir()?;
        let code = format!("{snippet}\n_mios_profile_step\nprintf %s \"$PATH\"");
        let root = dir.path().to_str().unwrap();
        fs::create_dir(dir.path().join("lib"))?;
        let code = code.replace("/usr/lib/wsl/lib", &format!("{root}/lib"));
        for (wslg, wanted) in [
            (root, format!("/usr/bin:{root}/lib")),
            ("/none", "/usr/bin".into()),
        ] {
            let shell = run("/bin/sh").args(["-c", &code.replace("/mnt/wslg", wslg)]);
            assert_eq!(shell.env("PATH", "/usr/bin").ok()?, wanted);
        }
        Ok(())
    }),
    ("Windows Quadlets differ only where declared", || {
        let specs = setting(&["windows_quadlets"]).as_table().unwrap();
        let file = |name: &str| text(specs[name]["file"].as_str().unwrap());
        for name in specs.keys() {
            quadlet(name, file(name))?;
        }
        let sources = specs.values().map(|s| s["source"].as_str().unwrap());
        assert!(sources.eq(["containers.mios-llm-light", "networks.mios"]));
        let planted = "
                mios-llm-light | ${MIOS_LLM_LIGHT_IMAGE:- | ${X:- | Container.Image differs
                mios-llm-light | swap:cuda} | swap@sha256:abc} | Container.Image differs
                mios-llm-light | ContainerName= | Label= | Container.ContainerName differs
                mios-llm-light | ${MIOS_PORTS_LLM_LIGHT:-8500} | 11450 | a fixed port
                mios-llm-light | /usr/lib/wsl/lib | /usr/lib/other | wrong LD_LIBRARY_PATH
                mios-llm-light | Delegate=yes | TimeoutStopSec=5 | Service.TimeoutStopSec differs
                mios-network | 10.89.0.0/24 | 10.99.0.0/24 | Network.Subnet differs";
        for line in planted.trim().lines() {
            let [name, old, new, why] = fields(line);
            has(file(name), &[old])?;
            refused_for(quadlet(name, &file(name).replace(old, new)), why);
        }
        Ok(())
    }),
    ("Windows Quadlets are what is rendered", || {
        let light = "usr/share/mios/windows/quadlets/mios-llm-light.container";
        let network = "usr/share/mios/windows/quadlets/mios.network";
        let tree = tree(&["usr/share/mios/mios.toml", light, network]);
        let generate = || {
            let run = native("mios-unit-gen").args(["windows-quadlets", "--root"]);
            run.args([tree.path()])
        };
        generate().args(["--write"]).ok()?;
        generate().ok()?;
        // The published header leaves out a unit that exists only in a built image.
        let related = Regex::new("(?m)^# AI-related:.*$")?;
        for file in [light, network] {
            let path = tree.path().join(file);
            let rendered = fs::read_to_string(&path)?;
            assert_eq!(
                related.replace(&rendered, ""),
                related.replace(text(file), "")
            );
            has(rendered.lines().next().unwrap(), &["DO NOT EDIT"])?;
            write(&path, &rendered.replace("DO NOT EDIT", "edit"));
            generate().refused(&format!("DRIFTED {file}"))?;
            write(&path, &rendered);
        }
        Ok(())
    }),
    ("entrypoints use only declared settings", || {
        let known = setting(&["bootstrap", "entrypoints"]);
        let [install, get] =
            ["raw_install_url", "raw_getmios_url"].map(|k| known[k].as_str().unwrap());
        assert!(install.starts_with("https://"));
        let shell = format!("x=\"${{MIOS_BOOTSTRAP_REPO:-}}\"\ncurl {install}\n");
        let powershell = format!("$e=$env:MIOS_AGREEMENT_BANNER\n\"{get}\"\n");
        entrypoints(&shell, &powershell)?;
        for (broken, why) in [
            (shell.replace(":-", ""), "unguarded MIOS_BOOTSTRAP_REPO"),
            (
                shell.clone() + "echo $MIOS_RETIRED\n",
                "undeclared MIOS_RETIRED",
            ),
            (
                shell + "curl https://x.invalid/\n",
                "undeclared https://x.invalid/",
            ),
            (String::new(), "lacks https://"),
        ] {
            refused_for(entrypoints(&broken, &powershell), why);
        }
        let root = std::env::var_os("MIOS_BOOTSTRAP_ROOT");
        let root = root.map_or_else(|| repo().join("../mios-bootstrap"), PathBuf::from);
        if !root.join("bootstrap.sh").is_file() {
            return skip("no mios-bootstrap checkout: set MIOS_BOOTSTRAP_ROOT");
        }
        let read = |name| fs::read_to_string(root.join(name));
        entrypoints(&read("bootstrap.sh")?, &read("bootstrap.ps1")?)
    }),
    ("the one-line install names real settings", || {
        two_sided(one_line_install, "
                bootstrap.oneliner_url | http://evil.example/x.ps1 | oneliner_url
                bootstrap.oneliner.failure_format | {step} | missing: {key}
                bootstrap.oneliner.ledger |  | no ledger
                bootstrap.oneliner.steps.0.step | build | step 0 is build
                bootstrap.oneliner.steps.1.key | bootstrap.nope | build names no setting: bootstrap.nope
                bootstrap.oneliner.steps.2.gate | Nope | runtime names no phase: Nope")
    }),
    ("the Windows host declares packages once", || {
        let first = &values(setting(&["packages", "windows"]), "pkgs")[0].to_uppercase();
        let planted = format!(
            "
                windows.dsc.schema |  | no schema
                windows.dsc.set_cmd | winget | missing: dsc config set
                windows.dsc.registry | HKLM\\SOFTWARE\\MiOS|Managed|yes | a registry line
                bootstrap.prereqs.features |  | no Windows feature
                packages.windows.pkgs.1 | {first} | declared twice
                bootstrap.prereqs.x_pkg | {first} | declared twice"
        );
        two_sided(windows_host, &planted)
    }),
];
#[test]
fn wsl() {
    table(CASES);
}
