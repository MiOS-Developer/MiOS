// AI-hint: Tests: a new machine, the doctor and what survives a reboot, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/libexec/mios/mios-doctor, usr/libexec/mios/mios-gpu-roles
use crate::support::*;
use regex::Regex;
use std::{collections::BTreeSet, fs, os::unix::fs::symlink, path::Path};
use tempfile::tempdir;
use toml::Value;

/// One function of a shell script, to run without the rest of the script.
fn function(path: &str, name: &str) -> String {
    let from = &text(path)[text(path).find(&format!("\n{name}() {{")).unwrap()..];
    from[..from.find("\n}\n").unwrap() + 3].into()
}
fn words(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
        one => one.as_str().into_iter().collect(),
    }
}
fn stages() -> Vec<&'static str> {
    let list = setting(&["build", "phases", "list"]).as_array().unwrap();
    list.iter().map(|s| s["script"].as_str().unwrap()).collect()
}
fn preset(line: &str) -> bool {
    let all = text("usr/lib/systemd/system-preset/90-mios.preset");
    all.lines().any(|l| l == line)
}

const DOCTOR: &str = "usr/libexec/mios/mios-doctor";
const SECTIONS: &[&str] = &[
    "privilege chain",
    "mios-agent-pipe service",
    "llm-light + main models",
    "vision grounding",
    "open webui",
    "whisper STT",
    "baked-image store",
    "WSLg / display",
    "GUI shims",
    "build pipeline readiness",
    "observability layer",
    "skill sync",
    "SOUL.md sync",
    "agent config sanity",
    "RESULT:",
];
const HEALTHY: &str = r##"
mkdir -p tools net run dev proc usr/bin usr/lib64 usr/lib/containers/storage/overlay-images var/lib/mios/hermes usr/libexec/mios
ln -s usr/bin bin; ln -s usr/lib lib; ln -s usr/lib64 lib64
tool() { printf '#!/bin/sh\n%s\n' "$2" > "$1"; chmod 755 "$1"; }
tool tools/sudo 'exit 0'
tool tools/id '[ "$1" = -u ] && echo 1000 || echo tester'
tool tools/getent 'exit 0'
tool tools/podman 'echo Up 2 hours'
tool tools/systemctl 'echo active'
tool tools/curl 'for url; do :; done; exec /bin/cat "/net/${url##*/}"'
tool tools/yq 'read -r all; case "$all" in {*) echo "$all" ;; *) exit 1 ;; esac'
tool usr/libexec/mios/flatpak-launch :
tool usr/libexec/mios/mios-build-driver :
echo '{"data":[{"id":"main:8b"},{"id":"qwen3-vl:4b"}]}' > net/models
echo '{"models":[{"name":"older:8b"},{"name":"qwen3-vl:4b"}]}' > net/tags
echo '{}' > net/version; echo '{}' > net/health
echo '{"model": "x"}' > var/lib/mios/hermes/config.yaml
"##;
/// Starts the doctor with the folder as `/` and no network; only the shell and its libraries are this machine's.
const INSIDE: &str = r##"
for path in /dev /usr/bin /usr/lib64 /usr/lib/*-linux-gnu; do
    [ ! -d "$path" ] || { mkdir -p ".$path"; mount --rbind "$path" ".$path"; }
done
touch usr/libexec/mios/miosd
mount --bind "$1" usr/libexec/mios/miosd
exec env -i PATH=/tools HOME=/none MIOS_PORTS_WHISPER=1 "$(command -v chroot)" . /usr/libexec/mios/mios-doctor
"##;

/// Runs the doctor on a healthy machine in a folder, after `change` broke something there.
fn doctor(change: &str) -> Result<Done, Box<dyn std::error::Error>> {
    let root = tempdir()?;
    stand_in(root.path(), DOCTOR, text(DOCTOR));
    let setup = format!("{HEALTHY}\n{change}");
    run("sh").args(["-euc", &setup]).dir(root.path()).ok()?;
    let mut done = run("unshare")
        .args(["-rmn", "sh", "-euc", INSIDE, "sh"])
        .args([native_path("miosd")?])
        .dir(root.path())
        .done()?;
    done.out = Regex::new(r"\x1b\[\d+m")?.replace_all(&done.out, "").into();
    Ok(done)
}

/// Where a path lives: its start, its row in the manual's table, and what that row promises for an update.
type Place = (&'static str, &'static str, &'static str);
const PLACES: &[Place] = &[
    ("%h", "`%h`", "Maps to `/var/home`"),
    ("~", "`%h`", "Maps to `/var/home`"),
    ("%t", "`%t`", "do not expect it to survive reboot"),
    ("/var/run", "`/run/**`", "do not expect it to survive"),
    ("/var", "`/var/**`", "Persists when the image deployment"),
    ("/usr/local", "`/usr/local/**`", "/var/usrlocal"),
    ("/usr", "`/usr/**`", "replaced by the selected deployment"),
    ("/home", "`/home/**`", "Maps to `/var/home`"),
    ("/nix", "`/nix/**`", "Persists through"),
    ("/etc", "`/etc/**`", "three-way merge rules"),
    ("/run", "`/run/**`", "do not expect it to survive"),
    ("/tmp", "`/tmp/**`", "do not expect it to survive"),
    ("/dev", "`/dev/**`", "device and kernel state"),
    ("/sys", "`/sys/**`", "device and kernel state"),
    ("/mnt", "`/mnt/**`", "External mount lifetime"),
    ("/srv", "`/srv/**`", "Retention is unverified"),
    ("/.git", "`/.git`", "git-root FHS"),
    ("/", "`/` bind-mounted", "inherits the host path's rule"),
];
fn place(path: &str) -> Option<&'static Place> {
    let inside = |start: &str| path.strip_prefix(start).is_some_and(|r| r.starts_with('/'));
    PLACES.iter().find(|p| path == p.0 || inside(p.0))
}
fn in_image(path: &str) -> bool {
    place(path).is_some_and(|p| p.0 == "/usr")
}
/// `${NAME:-default}` becomes the default.
fn defaults(value: &str) -> String {
    let name = Regex::new(r"\$\{\w+:-([^}]+)\}").unwrap();
    name.replace_all(value, "$1").into()
}
/// A path something writes to: who, the path, and whether that is allowed.
type Use = (String, String, bool);
fn unit_uses(name: &str, unit: &str) -> Vec<Use> {
    let is = |key, start: &str| {
        let values = unit_values(unit, "Service", key);
        values.iter().any(|v| v.starts_with(start))
    };
    // These two only repair the file modes of machines whose /usr is a git checkout.
    let repairs = ["additionalimagestores", "libexec"].map(|n| format!("mios-{n}-perms.service"));
    let repair = repairs.iter().any(|r| r == name)
        && is("Type", "oneshot")
        && is("ExecStart", "/usr/bin/chmod ");
    let mut found = Vec::new();
    for (key, base) in [
        ("StateDirectory", "/var/lib/"),
        ("CacheDirectory", "/var/cache/"),
        ("LogsDirectory", "/var/log/"),
        ("RuntimeDirectory", "/run/"),
        ("ReadWritePaths", ""),
        ("WorkingDirectory", ""),
    ] {
        for word in unit_values(unit, "Service", key)
            .join(" ")
            .split_whitespace()
        {
            let entry = defaults(word.trim_start_matches(['-', '+', '!']));
            let entry = entry.split(':').next().unwrap();
            let path = format!("{base}{entry}");
            // systemd takes only relative names for its own directories.
            let allowed = if base.is_empty() {
                !in_image(&path) || (repair && key == "ReadWritePaths")
            } else {
                !entry.starts_with('/')
            };
            found.push((format!("{name}: {key}={entry}"), path, allowed));
        }
    }
    found
}
fn tmpfiles_uses(name: &str, rules: &str) -> Vec<Use> {
    let rules = rules.lines().map(|l| l.split('#').next().unwrap());
    let fields = rules.map(|l| l.split_whitespace().collect::<Vec<_>>());
    let found = fields.filter(|f| f.len() > 1).map(|f| {
        let writes = f[0].starts_with(['f', 'F', 'w']);
        let who = format!("{name}: {} {}", f[0], f[1]);
        (who, f[1].into(), !(writes && in_image(f[1])))
    });
    found.collect()
}
fn volume_uses(name: &str, volumes: &[&str]) -> Vec<Use> {
    let volumes = volumes.iter().map(|v| defaults(v));
    let host = volumes.filter(|v| v.starts_with(['/', '%', '~']));
    let found = host.map(|v| {
        let part: Vec<&str> = v.split(':').collect();
        let read_only = part.get(2).is_some_and(|o| o.split(',').any(|o| o == "ro"));
        let allowed = read_only || !in_image(part[0]);
        (format!("{name}: Volume={v}"), part[0].into(), allowed)
    });
    found.collect()
}
fn refusals(uses: &[Use]) -> Vec<&str> {
    let bad = uses.iter().filter(|u| !u.2 || place(&u.1).is_none());
    bad.map(|u| u.0.as_str()).collect()
}

/// The names mios-gpu-roles gives "ADDRESS VENDOR MIB BOOT, ..." cards, and whether it told udev.
fn card_names(cards: &str, owned: bool) -> Result<(Vec<String>, bool), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let at = root.path();
    let (drm, bus) = (at.join("sys/class/drm"), at.join("sys/bus/pci/devices"));
    fs::create_dir_all(&bus)?;
    fs::create_dir_all(at.join("dev/dri"))?;
    for (number, card) in cards.split_terminator(", ").enumerate() {
        let facts: Vec<&str> = card.split(' ').collect();
        let (dev, card) = (
            at.join("sys/devices").join(facts[0]),
            format!("card{number}"),
        );
        fs::create_dir_all(dev.join("drm").join(&card))?;
        fs::create_dir_all(drm.join(&card))?;
        symlink(&dev, drm.join(&card).join("device"))?;
        if let [address, vendor, vram, boot] = facts[..] {
            symlink(&dev, bus.join(address))?;
            for (file, value) in [
                ("class", "0x030000"),
                ("vendor", vendor),
                ("device", "0x1234"),
                ("boot_vga", boot),
            ] {
                write(&dev.join(file), &format!("{value}\n"));
            }
            if vram != "0" {
                write(
                    &dev.join("mem_info_vram_total"),
                    &(vram.parse::<u64>()? << 20).to_string(),
                );
            }
        }
    }
    if owned {
        write(&at.join("dev/dri/igpu"), "");
    }
    let (rule, told) = (at.join("run/names.rules"), at.join("told"));
    stand_in(
        &at.join("bin"),
        "udevadm",
        &format!("#!/bin/sh\n: > {}\n", told.display()),
    );
    run("bash")
        .args(["usr/libexec/mios/mios-gpu-roles", "aliases"])
        .path_first(&at.join("bin"))
        .env("MIOS_SYSFS", at.join("sys"))
        .env("MIOS_DEV", at.join("dev"))
        .env("MIOS_GPU_ALIAS_RULE", &rule)
        .env("MIOS_GPU_ROLES_CONF", "/nonexistent")
        .ok()?;
    let rule = fs::read_to_string(rule).unwrap_or_default();
    let line = Regex::new(r#"(?m)^SUBSYSTEM.*KERNELS=="([^"]+)".*SYMLINK\+="dri/([^"]+)""#)?;
    let names = line
        .captures_iter(&rule)
        .map(|c| format!("{}={}", &c[2], &c[1]));
    let mut names: Vec<String> = names.collect();
    names.sort();
    Ok((names, told.exists()))
}

/// Builds the sign-in program with this stand-in cargo: exit code, written policy, installed program.
fn remote_login(
    cargo: &str,
    present: bool,
) -> Result<(i32, String, String), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let at = root.path();
    let of = |key| {
        setting(&["terminal", "remote_login", key])
            .as_str()
            .unwrap()
    };
    let (greetd, revision) = (of("greetd"), of("greetd_source_revision"));
    let program = at.join(&greetd[1..]);
    if present {
        write(&program, "present");
    }
    let git = format!(
        "case \"$*\" in 'init -q '*) mkdir -p \"$3\";; *rev-parse*) echo {revision};; esac"
    );
    let get = format!(
        "case $1.$2 in terminal.remote_login.greetd) echo {greetd};; terminal.remote_login.greetd_source_revision) echo {revision};;
        terminal.remote_login.greetd_sha256) sha256sum {} 2>/dev/null | grep -o '^[0-9a-f]*' || echo none;; *) echo /nonexistent;; esac",
        program.display()
    );
    let cargo = cargo.replace("REVISION", revision);
    for (name, body) in [
        ("git", &*git),
        ("cargo", &*cargo),
        ("get", &*get),
        ("dnf", ""),
        ("dnf5", ""),
        ("rpm", ""),
    ] {
        stand_in(&at.join("bin"), name, &format!("#!/bin/bash\n{body}\n"));
    }
    let packages = "[packages.rdp-server-build]\npkgs = [\"gcc\"]\n"; // the whole mios.toml is slow here
    write(&at.join("packages.toml"), packages);
    let done = run("bash")
        .args(["automation/74-bake-remote-login.sh"])
        .path_first(&at.join("bin"))
        .env("GREETD_DESTDIR", at)
        .env("MIOS_TOML", at.join("packages.toml"))
        .env("MIOS_TOML_GET", at.join("bin/get"))
        .done()?;
    let policy = fs::read_to_string(at.join("usr/lib/mios/mios.d/20-remote-login.toml"));
    let policy = policy
        .unwrap_or_default()
        .replace(&sha256(&program)?, "DIGEST");
    let policy: toml::Table = policy.parse()?;
    let policy = policy.get("terminal").and_then(|t| t.get("remote_login"));
    let policy = policy.map(Value::to_string).unwrap_or_default();
    Ok((
        done.code,
        policy,
        fs::read_to_string(program).unwrap_or_default(),
    ))
}
fn sha256(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    if !path.exists() {
        return Ok("no program".into());
    }
    let sum = run("sha256sum").args([path]).ok()?;
    Ok(sum.split(' ').next().unwrap().into())
}

const CASES: &[Case] = &[
    ("the doctor finds what is broken and finishes", || {
        const CONFIG: &str = "echo '[unclosed' > var/lib/mios/hermes/config.yaml";
        let store = |mode| format!("chmod {mode} usr/lib/containers/storage/overlay-images");
        if run("unshare").args(["-rmn", "true"]).done()?.code != 0 {
            return skip("this machine lets no test mount anything");
        }
        for (change, says, code) in [
            ("", "RESULT: HEALTHY", 0),
            ("", "models: main:8b,qwen3-vl:4b", 0),
            ("", "ok    /var/lib/mios/hermes/config.yaml parses as YAML (keys: model)", 0),
            ("", "(/run/systemd/system absent); skipping mios-agent-pipe.service checks", 0),
            ("", "systemd not booted as PID 1; skipping service checks (mios-daemon)", 0),
            ("mkdir -p run/systemd/system", "ok    mios-agent-pipe.service active", 0),
            ("mkdir -p run/systemd/system; tool tools/systemctl 'echo failed'", "FAIL  mios-agent-pipe.service: failed", 1),
            ("rm net/models", "models: older:8b,qwen3-vl:4b", 0),
            ("echo '<html>502</html>' > net/models", "models: (none)", 0),
            ("rm net/models; echo '<html>502</html>' > net/tags", "models: (none)", 0),
            ("rm net/models net/tags", "FAIL  llm-light (dGPU/main) not reachable on :8500", 1),
            ("tool tools/sudo 'exit 1'", "FAIL  current user cannot sudo", 1),
            ("tool tools/podman 'echo Exited'", "FAIL  mios-open-webui container not Up", 1),
            (&store("0755"), "ok    overlay-images mode 755", 0),
            (&store("1777"), "ok    overlay-images mode 777", 0),
            (&store("0700"), "FAIL  overlay-images mode 700", 1),
            (&store("0000"), "FAIL  overlay-images mode unknown", 1),
            (CONFIG, "FAIL  /var/lib/mios/hermes/config.yaml has YAML PARSE ERROR", 1),
            ("rm tools/yq", "warn  yq not available; skipping YAML syntax validation", 0),
            ("rm -r net var usr/lib/containers usr/libexec/mios/flatpak-launch usr/libexec/mios/mios-build-driver; tool tools/podman 'exit 1'; tool tools/sudo 'exit 1'",
                "RESULT: 6 failures", 1),
        ] {
            let done = doctor(change)?;
            assert_eq!(done.code, code, "{change}\n{}{}", done.out, done.err);
            has(&done.out, &[says]).and(has(&done.out, SECTIONS)).map_err(|e| format!("{change}: {e}\n{}", done.out))?;
            lacks(&done.err, &["unbound variable", "integer expression expected", "syntax error"])?;
        }
        Ok(())
    }),
    ("the manual says what survives an update", || {
        let mut uses = Vec::new();
        let name = |path: &'static str| path.rsplit('/').next().unwrap();
        for path in files(r"^usr/lib/tmpfiles\.d/.*\.conf$") {
            uses.extend(tmpfiles_uses(name(path), text(path)));
        }
        for path in [
            "/var/lib/mios/agent-pipe",
            "/var/lib/mios/llamacpp/slots",
            "/var/lib/mios/pgvector",
            "/var/cache/mios/crawl4ai",
            "/var/log/mios/forge",
            "/var/home",
            "/var/nix",
        ] {
            assert!(
                uses.iter().any(|u| u.1 == path),
                "no tmpfiles rule makes {path}"
            );
        }
        let units = files(r"^usr/lib/systemd/(system|user)/.*\.service$");
        assert!(units.len() > 50);
        for path in units {
            uses.extend(unit_uses(name(path), text(path)));
        }
        for path in files(r"^usr/share/containers/systemd/.*\.container$") {
            uses.extend(volume_uses(
                name(path),
                &unit_values(text(path), "Container", "Volume"),
            ));
        }
        for (name, container) in setting(&["containers"]).as_table().unwrap() {
            if let Some(volumes) = container.get("Container").and_then(|c| c.get("Volume")) {
                uses.extend(volume_uses(name, &words(volumes)));
            }
        }
        assert_eq!(refusals(&uses), [""; 0]);
        let manual = text("usr/share/doc/mios/manual/ch16-immutable-root-and-composefs-sealing.md");
        let used: BTreeSet<_> = uses.iter().filter_map(|u| place(&u.1)).collect();
        assert!(used.len() > 8);
        for (path, row, promise) in used {
            let told = |l: &str| {
                l.starts_with('|')
                    && l.split('|').nth(1).unwrap().contains(row)
                    && l.contains(promise)
            };
            assert!(
                manual.lines().any(told),
                "the manual does not say what happens to {path}"
            );
        }
        for (who, path) in [
            ("mios-open-terminal.service: StateDirectory=", "/var/lib/mios/open-terminal"),
            ("mios-finetune-serve.service: CacheDirectory=", "/var/cache/mios/finetune"),
            ("mios-agent-pipe.service: RuntimeDirectory=", "/run/mios-agent-pipe"),
            ("mios-pgvector: Volume=/var/lib/mios/pgvector:/var/lib/postgresql/data:Z", "/var/lib/mios/pgvector"),
            ("mios-llm-light: Volume=/var/lib/mios/llamacpp/slots:/var/lib/mios/llamacpp/slots:Z", "/var/lib/mios/llamacpp/slots"),
            ("mios-llm-light: Volume=/usr/share/mios/llamacpp/models:/models:ro", "/usr/share/mios/llamacpp/models"),
        ] {
            assert!(uses.iter().any(|u| u.0.starts_with(who) && u.1 == path), "{who} {path}");
        }
        let home = text("usr/lib/systemd/system/var-home.mount");
        assert_eq!(unit_values(home, "Mount", "Where"), ["/var/home"]);
        assert_eq!(unit_values(home, "Mount", "What"), ["mios@.cephfs=/home"]);
        Ok(())
    }),
    ("a write into the image is refused", || {
        let repair =
            "Type=oneshot\nExecStart=/usr/bin/chmod -R go+rX /usr/lib/x\nReadWritePaths=/usr/lib/x";
        let (perms, bad) = ("mios-libexec-perms.service", "mios-bad.service");
        for (name, body, wrong) in [
            (
                bad,
                "ReadWritePaths=/usr/share/mios/state",
                "ReadWritePaths=/usr/share/mios/state",
            ),
            (bad, "StateDirectory=/usr/lib/mios-bad", "StateDirectory="),
            (bad, "CacheDirectory=/usr/cache/mios-bad", "CacheDirectory="),
            (bad, "WorkingDirectory=/usr/share/mios", "WorkingDirectory="),
            (bad, "ReadWritePaths=/unknown", "ReadWritePaths=/unknown"),
            (
                bad,
                "ReadWritePaths=-/var/lib/mios /usr/local/bin %t\nStateDirectory=mios",
                "",
            ),
            (bad, repair, "ReadWritePaths="),
            (perms, repair, ""),
            (
                perms,
                "Type=simple\nReadWritePaths=/usr/lib/x",
                "ReadWritePaths=",
            ),
        ] {
            let uses = unit_uses(name, &format!("[Service]\n{body}\n"));
            let found = refusals(&uses);
            assert_eq!(
                found.len(),
                usize::from(!wrong.is_empty()),
                "{body}: {found:?}"
            );
            assert!(found.iter().all(|f| f.contains(wrong)), "{body}: {found:?}");
        }
        let rules = "f /usr/share/mios/a 0644\nw+ /usr/b - x\nL+ /usr/local/bin/c - - - - x\nf /var/d # f /usr/e\n";
        assert_eq!(
            refusals(&tmpfiles_uses("x", rules)),
            ["x: f /usr/share/mios/a", "x: w+ /usr/b"]
        );
        let volumes = [
            "/usr/share/a:/a:Z",
            "/usr/share/b:/b:ro,z",
            "${X:-/usr/c}:/c",
            "/var/d:/d",
            "named:/e",
        ];
        assert_eq!(
            refusals(&volume_uses("x", &volumes)),
            ["x: Volume=/usr/share/a:/a:Z", "x: Volume=/usr/c:/c"]
        );
        Ok(())
    }),
    ("graphics cards get the names the desktop opens", || {
        // Processor graphics beside a discrete card, only discrete cards, a virtual display, the owner's own name, no card.
        for (cards, owned, wanted) in [
            (
                "0000:01:00.0 0x10de 0 1, 0000:7a:00.0 0x1002 512 0",
                false,
                "dgpu=0000:01:00.0 igpu=0000:7a:00.0",
            ),
            (
                "0000:01:00.0 0x10de 0 0, 0000:02:00.0 0x10de 0 1",
                false,
                "dgpu=0000:01:00.0 igpu=0000:02:00.0",
            ),
            ("virtio0", false, "igpu=virtio0"),
            ("0000:7a:00.0 0x1002 512 0", true, ""),
            ("", false, ""),
        ] {
            let (names, told) = card_names(cards, owned)?;
            assert_eq!(names.join(" "), wanted, "{cards}");
            assert_eq!(told, !wanted.is_empty(), "{cards}: udev");
        }
        let unit = setting(&["units", "mios-gpu-roles.service"]);
        has(
            unit["Unit"]["Before"].as_str().unwrap(),
            &["display-manager.service"],
        )?;
        assert_eq!(
            unit["Service"]["ExecStart"].as_str(),
            Some("/usr/libexec/mios/mios-gpu-roles aliases")
        );
        assert!(preset("enable mios-gpu-roles.service"));
        for (name, profile) in setting(&["desktop", "hyprland", "hardware_profiles"])
            .as_table()
            .unwrap()
        {
            assert!(
                ["/dev/dri/igpu", "/dev/dri/dgpu"].contains(&profile["device"].as_str().unwrap()),
                "{name}"
            );
        }
        Ok(())
    }),
    ("a converted machine gets an empty image store", || {
        let script = format!(
            "mios_ok() {{ :; }}\n{}\nensure_image_store usr/lib/bootc/storage run",
            function("automation/34-render-quadlets.sh", "ensure_image_store")
        );
        for (setup, wanted) in [
            ("mkdir -p run/systemd/system", "empty"),
            ("mkdir run", "missing"),
            (
                "mkdir -p run/systemd/system; touch run/ostree-booted",
                "missing",
            ),
            (
                "mkdir -p run/systemd/system sysroot/ostree/bootc/storage/overlay-images",
                "overlay-images",
            ),
        ] {
            let root = tempdir()?;
            let link = "mkdir -p usr/lib/bootc; ln -s ../../../sysroot/ostree/bootc/storage usr/lib/bootc/storage";
            let look = "cd sysroot/ostree/bootc/storage 2>/dev/null || { echo missing; exit; }; [ \"$(ls)\" ] && ls || echo empty";
            let all = format!("{setup}; {link}\n{script}\n{look}");
            let seen = run("bash")
                .args(["-euo", "pipefail", "-c", &all])
                .dir(root.path())
                .ok()?;
            assert_eq!(seen.trim(), wanted, "{setup}");
        }
        has(
            text("automation/34-render-quadlets.sh"),
            &["\nensure_image_store \"${MIOS_BUILD_BAKE_ADDITIONAL_IMAGE_STORE:?"],
        )?;
        let out = tempdir()?;
        native("mios-gen")
            .args(["pod-quadlets"])
            .env("MIOS_POD_OUT", out.path())
            .ok()?;
        let store = setting(&["build", "bake", "additional_image_store"])
            .as_str()
            .unwrap();
        let quadlet = fs::read_to_string(out.path().join("mios-pgvector.container"))?;
        has(
            &quadlet,
            &[&format!("--storage-opt=additionalimagestore={store}\n")],
        )
    }),
    ("podman services keep their SELinux transition", || {
        let mut podman = 0;
        for (name, unit) in setting(&["units"]).as_table().unwrap() {
            let Some(service) = unit.get("Service").and_then(Value::as_table) else {
                continue;
            };
            if service
                .iter()
                .any(|(k, v)| k.starts_with("Exec") && v.to_string().contains("/podman run"))
            {
                podman += 1;
                let locked = service
                    .get("NoNewPrivileges")
                    .map_or("no".into(), |v| v.to_string().to_lowercase());
                assert!(
                    !["yes", "true", "1", "on"].contains(&locked.trim_matches('"')),
                    "{name}"
                );
            }
        }
        assert!(podman > 0);
        Ok(())
    }),
    ("busy machines read pages and long conversations", || {
        for name in [
            "mios-webtools-firecrawl-api",
            "mios-webtools-firecrawl-worker",
        ] {
            let values = words(setting(&["containers", name, "Container", "Environment"]));
            for limit in ["MAX_RAM=", "MAX_CPU="] {
                let value = values
                    .iter()
                    .find_map(|v| v.strip_prefix(limit))
                    .ok_or(limit)?;
                assert!(value.parse::<f64>()? >= 0.95, "{name} {limit}{value}");
            }
        }
        let tokens = |path: &[&str]| setting(path).as_integer().unwrap();
        let limit = tokens(&["memory", "n_ctx"]);
        assert!(limit >= 24576);
        for key in ["cpu_node_context", "heavy_context"] {
            assert!(limit <= tokens(&["llamacpp", key]), "{key}");
        }
        Ok(())
    }),
    ("strict clients accept the desktop certificate", || {
        if !installed("openssl") {
            return skip("needs openssl");
        }
        let root = tempdir()?;
        stand_in(root.path(), "hostname", "#!/bin/sh\necho box\n");
        let days = setting(&["remote", "rdp", "cert_days"]).to_string();
        let script = format!("log() {{ :; }}; RDP_CERT_DIR=; RDP_CERT_DAYS=\n{}\nensure_cert \"$PWD/tls\" \"$(id -un)\" {days}",
            function("usr/libexec/mios/mios-rdp", "ensure_cert"));
        run("bash")
            .args(["-euo", "pipefail", "-c", &script])
            .dir(root.path())
            .path_first(root.path())
            .ok()?;
        let look = || {
            run("openssl")
                .args(["x509", "-noout", "-in", "tls/cert.pem"])
                .dir(root.path())
        };
        has(
            &look().args(["-text"]).ok()?,
            &["CA:FALSE", "TLS Web Server Authentication", "DNS:box"],
        )?;
        look()
            .args(["-checkend", &(825 * 86400 + 3600).to_string()])
            .refused("will expire")?;
        Ok(())
    }),
    ("phone apps can connect over SSH", || {
        let offered = |path| {
            text(path)
                .lines()
                .filter_map(|l| l.strip_prefix("KexAlgorithms "))
                .collect::<Vec<_>>()
        };
        let shared = offered("usr/lib/ssh/sshd_config.d/50-mios-hardened.conf");
        assert_eq!(shared.len(), 1);
        lacks(shared[0], &["mlkem", "sntrup"])?;
        assert!(shared[0].split(',').any(|k| k == "curve25519-sha256"));
        assert_eq!(
            shared,
            offered("usr/share/mios/arm-blade/01-mios-arm-blade.conf")
        );
        Ok(())
    }),
    ("SSH passwords work from the chosen networks only", || {
        let root = tempdir()?;
        let at = root.path().to_str().unwrap();
        let (toml, config, key) = (
            root.path().join("toml"),
            root.path().join("config"),
            root.path().join("key"),
        );
        write(
            &toml,
            r#"ports = { ssh = 22 }
            [ssh]
            user = "user"
            login_networks = ["100.64.0.0/10", "fd7a:115c:a1e0::/48"]
            ca = { ca_file = "/nonexistent", principals_dir = "/principals" }"#,
        );
        native("miosd")
            .args(["render-sshd", "--root", at, "--toml"])
            .args([&toml])
            .ok()?;
        let rules = "etc/ssh/sshd_config.d/04-mios-password-login.conf";
        has(
            &fs::read_to_string(root.path().join(rules))?,
            &["Match Address 100.64.0.0/10,fd7a:115c:a1e0::/48 User *,!root\n"],
        )?;
        let sshd = run("sh")
            .args(["-c", "PATH=$PATH:/usr/sbin:/sbin command -v sshd || true"])
            .ok()?;
        if sshd.is_empty() || !installed("ssh-keygen") {
            return skip("needs OpenSSH");
        }
        run("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .args([&key])
            .ok()?;
        let hardened = repo().join("usr/lib/ssh/sshd_config.d/50-mios-hardened.conf");
        write(
            &config,
            &format!(
                "HostKey {at}/key\nInclude {at}/{rules}\nInclude {}\n",
                hardened.display()
            ),
        );
        for (who, password, methods) in [
            ("user=user,host=h,addr=100.64.1.2", "yes", "any"),
            ("user=user,host=h,addr=fd7a:115c:a1e0::5", "yes", "any"),
            ("user=user,host=h,addr=192.168.1.9", "no", "publickey"),
            ("user=root,host=h,addr=100.64.1.2", "no", "publickey"),
        ] {
            let shown = run(sshd.trim())
                .args(["-T", "-C", who, "-f"])
                .args([&config])
                .ok()?
                .to_lowercase();
            let wanted = [
                format!("passwordauthentication {password}"),
                format!("authenticationmethods {methods}"),
            ];
            assert!(
                wanted.iter().all(|w| shown.lines().any(|l| l == w)),
                "{who}: {shown}"
            );
        }
        Ok(())
    }),
    ("a failed sign-in build locks no one out", || {
        let build = r#"[ "$1" = build ] || exit 0; mkdir -p target/release
            printf '#!/bin/bash\necho "{\\"source_revision\\":\\"%s\\"}"\n' REVISION > target/release/greetd; chmod +x target/release/greetd"#;
        let (code, policy, program) = remote_login(build, false)?;
        assert_eq!((code, &*policy), (0, "{ greetd_sha256 = \"DIGEST\" }"));
        has(&program, &["source_revision"])?;
        assert_eq!(
            remote_login("exit 1", false)?,
            (1, "{ enabled = false }".into(), String::new())
        );
        assert_eq!(
            remote_login("exit 1", true)?,
            (0, String::new(), "present".into())
        );
        assert!(stages().contains(&"74-bake-remote-login.sh"));
        Ok(())
    }),
    ("a converted machine trusts its programs", || {
        for (live, state, miosd, wanted) in [
            ("1", "enabled", 0, (0, "harden --refresh-trust-only\n")),
            ("1", "enabled", 1, (1, "harden --refresh-trust-only\n")),
            ("0", "enabled", 0, (0, "")),
            ("1", "masked", 0, (0, "")),
        ] {
            let root = tempdir()?;
            let (dir, calls) = (root.path(), root.path().join("calls"));
            stand_in(dir, "systemctl", &format!("#!/bin/sh\necho {state}\n"));
            stand_in(dir, "fapolicyd-cli", "#!/bin/sh\nexit 1\n");
            let program = stand_in(
                dir,
                "miosd",
                &format!(
                    "#!/bin/sh\necho \"$*\" >> {}\nexit {miosd}\n",
                    calls.display()
                ),
            );
            let done = run("bash")
                .args(["automation/87-program-trust.sh"])
                .path_first(dir)
                .env("MIOS_MIOSD_BIN", program)
                .env("MIOS_LIVE_APPLY", live)
                .done()?;
            let calls = fs::read_to_string(calls).unwrap_or_default();
            assert_eq!((done.code, &*calls), wanted, "{live} {state}: {}", done.err);
        }
        let installs = Regex::new(r"install [^\n]*(/usr/libexec/mios|/usr/bin)/")?;
        let after = stages()
            .into_iter()
            .skip_while(|s| *s != "87-program-trust.sh")
            .skip(1);
        assert!(stages().contains(&"87-program-trust.sh"));
        for stage in after {
            assert!(
                !installs.is_match(text(&format!("automation/{stage}"))),
                "{stage} installs programs too late"
            );
        }
        Ok(())
    }),
    ("the coding agent asks the local model", || {
        let url = format!("http://localhost:{}/v1", setting(&["ports", "llm_light"]));
        for path in [
            "etc/mios/opencode/opencode.json",
            "usr/share/mios/opencode/opencode.json",
        ] {
            let config: serde_json::Value = serde_json::from_str(text(path))?;
            assert_eq!(
                config["provider"]["local"]["options"]["baseURL"], *url,
                "{path}"
            );
        }
        Ok(())
    }),
    ("each user service and timer runs where it should", || {
        for name in ["mios-inputd.service", "mios-computer-use-server.service"] {
            let user = setting(&["user_units", name, "Unit", "ConditionUser"]);
            assert_eq!(user.as_str(), Some("!@system"), "{name}");
        }
        let service = setting(&["units", "mios-usb-approvals.service", "Service"]);
        assert_eq!(
            service["ExecStart"].as_str(),
            Some("/usr/libexec/mios/mios-usbguard --sync-peers")
        );
        has(&service["ExecStartPre"].to_string(), &["disable --now"])?;
        assert!(preset("enable mios-usb-approvals.timer"));
        assert!(setting(&["user_units"])
            .get("mios-usb-allow-sync.timer")
            .is_none());
        Ok(())
    }),
];
#[test]
fn cases() {
    table(CASES);
}
