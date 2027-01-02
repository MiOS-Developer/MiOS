// AI-hint: Tests of what the scripts do for repositories, Quadlets, ports, services, signing policy.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_build_step/early.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use std::{fs, path::Path};

const TOML: &str = "usr/share/mios/mios.toml";
const QUADLETS: &str = "usr/share/containers/systemd";

/// The lines of a script from the one that starts with `from` up to, not with, the next that starts with `to`.
fn part(script: &str, from: &str, to: &str) -> String {
    let mut lines = text(script)
        .lines()
        .skip_while(|line| !line.starts_with(from));
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("{script} has no {from}"));
    let rest = lines.take_while(|line| !line.starts_with(to));
    [first]
        .into_iter()
        .chain(rest)
        .collect::<Vec<_>>()
        .join("\n")
}

/// These lines of a build phase as a script of their own, with the reader and MiOS programs of this checkout.
fn phase(dir: &Path, lines: &str) -> Run {
    let native = repo().join("tools/lib/native.sh");
    let reader = format!(
        "#!/bin/sh\nexec bash '{}' mios-toml-get \"$@\"\n",
        native.display()
    );
    let log = "die() { echo \"$*\"; exit 1; }; mios_warn() { :; }; mios_ok() { :; }; mios_err() { echo \"$*\"; }";
    run("bash")
        .args([
            "-c",
            &format!("set -euo pipefail\n{log}\n{lines}"),
            "automation/x.sh",
        ])
        .env("MIOS_TOML_GET", stand_in(dir, "reader", &reader))
}

pub const CASES: &[Case] = &[
    (
        "no package repository switches off a signature check that the settings require",
        || {
            let dir = tempfile::tempdir()?;
            let (host, repos) = (dir.path().join("host.toml"), dir.path().join("repos"));
            let gate = |policy: &str, rows: &str| {
                write(&host, policy);
                write(&repos.join("a.repo"), rows);
                let gate = part(
                    "automation/06-enable-external-repos.sh",
                    "rpm_gpg_gate() {",
                    "rpm_gpg_gate \"",
                );
                let lines = format!("{gate}\nrpm_gpg_gate '{}'", repos.display());
                phase(dir.path(), &lines)
                    .env("MIOS_SSOT_TOML", &host)
                    .dir(&repo().join("automation"))
            };
            let shipped = text(TOML);
            let good =
                "[fedora-44]\ngpgcheck=1\nrepo_gpgcheck=0\n[x]\nbaseurl=http://x/?gpgcheck=0\n";
            assert_eq!(gate(shipped, good).ok()?, "");
            for (repo, breach) in [
                ("[x]\ngpgcheck=0\n", "a.repo[x] gpgcheck=0"),
                ("[x]\nrepo_gpgcheck = 0\n", "a.repo[x] repo_gpgcheck=0"),
                ("[fedora-44]\ngpgcheck=0\n", "a.repo[fedora-44] gpgcheck=0"),
                (
                    "[xfedora-44] # x\nGPGCheck: 0\n",
                    "a.repo[xfedora-44] gpgcheck=0",
                ),
                ("not a key\n[x]\ngpgcheck=0\n", "a.repo[x] gpgcheck=0"),
                ("[x]\ngpgcheck =\n 0\n", "a.repo[x] gpgcheck=0"),
            ] {
                let breach = format!("ERROR: rpm-gpg policy violation: {breach}\n");
                gate(shipped, repo).refused(&breach)?;
            }
            let bad = "[x]\ngpgcheck=0\n";
            let warns = "[security.rpm]\nenforce = false\n";
            has(
                &gate(warns, bad).ok()?,
                &["WARN: rpm-gpg policy violation: a.repo[x]"],
            )?;
            gate(warns, bad)
                .env("MIOS_RPM_GPG_ENFORCE", "1")
                .refused("ERROR: ")?;
            let allows = "[security.rpm]\nenforce = true\ngpgcheck_allow = [\n  'x',\n]\n";
            assert_eq!(gate(allows, bad).ok()?, "");
            gate("[security.rpm]\nenforce = false\nbroken", good).refused("TOML parse error")?;
            Ok(())
        },
    ),
    (
        "the generated units and the service ports are read from the rendered tree",
        || {
            let dir = tree(&[TOML]);
            let script = "automation/34-render-quadlets.sh";
            let head = format!("ROOT='{}' _SRC_ROOT=.\n", dir.path().display());
            let mode = part(script, "_gen_mode=off", "_gen_snapshot()");
            let mode = format!("{head}{mode}\necho \"$_gen_mode|$_gen_marker|$_gen_dirs\"");
            let mode = || phase(dir.path(), &mode);
            let render = setting(&["build", "quadlet_render"]);
            let of = |key: &str| render[key].as_str().unwrap();
            let dirs = render["generated_dirs"].as_array().unwrap();
            let dirs: Vec<_> = dirs.iter().map(|dir| dir.as_str().unwrap()).collect();
            let shipped = format!("|{}|{}\n", of("generated_marker"), dirs.join(":"));
            assert_eq!(mode().ok()?, of("generated_mode").to_owned() + &shipped);
            let forced = mode().env("MIOS_BUILD_QUADLET_RENDER_GENERATED_MODE", "enforce");
            assert_eq!(forced.ok()?, "enforce".to_owned() + &shipped);
            let table = "[build.quadlet_render]\n";
            let (usual, mark) = (of("generated_mode"), of("generated_marker"));
            let folders = dirs.join(":");
            // The host file wins key by key; one that cannot be read changes nothing.
            for (host, wanted) in [
                (
                    "generated_mode = 'enforce'\ngenerated_dirs = ['/a', '/b']",
                    ["enforce", mark, "/a:/b"],
                ),
                ("generated_mode = 'off'", ["off", mark, &folders]),
                ("generated_dirs = ['/a']", [usual, mark, "/a"]),
                (
                    "generated_marker = 'm'\ngenerated_dirs = []",
                    [usual, "m", ""],
                ),
                ("generated_mode = ", [usual, mark, &folders]),
            ] {
                write(
                    &dir.path().join("etc/mios/mios.toml"),
                    &format!("{table}{host}\n"),
                );
                assert_eq!(mode().ok()?, wanted.join("|") + "\n", "{host}");
            }

            let ports = head + &part(script, "for _want in", "mios_ok ");
            let ports = || phase(dir.path(), &ports);
            ports().ok()?;
            for (unit, good, bad) in [
                (
                    "mios-piper",
                    "Exec=-m 'a b' --port 1",
                    &[
                        "Exec=--host x --port",
                        "Exec=--port 1 'x",
                        "Environment=PORT=1",
                    ],
                ),
                (
                    "mios-open-webui",
                    "Environment=A=b \"PORT=65535\"",
                    &["Environment=PORT=a", "Environment=PORT=0", "Exec=PORT=1"],
                ),
            ] {
                let path = dir.path().join(QUADLETS).join(format!("{unit}.container"));
                let set = |line: &str| write(&path, line);
                set(&format!("[Service]\n{good}0\n[Container]\n{good}\n"));
                ports().ok()?;
                let twice = format!("{good}\n{good}");
                for line in
                    bad.iter()
                        .chain(&["Image=x", twice.as_str(), format!("{good}00000").as_str()])
                {
                    set(&format!("[Container]\n{line}\n"));
                    let why = format!(
                        "{unit}.container: final Quadlet must set exactly one numeric service port"
                    );
                    ports().refused(&why).map_err(|e| format!("{line}: {e}"))?;
                }
                set(&format!("[Container]\n{good}\n"));
            }
            Ok(())
        },
    ),
    (
        "the port exemptions of the address check are made from the ports",
        || {
            let dir = tree(&[TOML]);
            let file = dir.path().join(TOML);
            let ports = |mode: &str| {
                run("bash")
                    .args(["automation/35-render-ports.sh", mode])
                    .args([&file])
            };
            assert_eq!(
                ports("--nohc-check").ok()?,
                "nohc: exempt_patterns match [ports]\n"
            );
            let block = ports("--nohc-print").ok()?;
            has(
                text(TOML),
                &[&format!("--nohc-check)\n{block}    # END GENERATED")],
            )?;
            let line = block.lines().next().unwrap();
            let drifted = text(TOML).replacen(&format!("{line}\n"), "", 1);
            write(&file, &drifted);
            ports("--nohc-check").refused("exempt_patterns drift")?;
            ports("--nohc-write").ok()?;
            assert!(
                fs::read_to_string(&file)? == text(TOML),
                "the block was not restored alone"
            );
            let list = "loopback_port_keys = [";
            for (from, to, why) in [
                (
                    list,
                    format!("{list}\"no_such_port\", "),
                    "not in [ports]: no_such_port",
                ),
                (
                    "# END GENERATED nohc-ports",
                    String::new(),
                    "markers missing",
                ),
                (list, "loopback_port_keys = ".into(), "TOML parse error"),
            ] {
                let broken = text(TOML).replacen(from, &to, 1);
                write(&file, &broken);
                ports("--nohc-write").refused(why)?;
                assert!(
                    fs::read_to_string(&file)? == broken,
                    "{why}: the file was changed"
                );
            }
            Ok(())
        },
    ),
    (
        "the admission policy goes to the folder of the settings when no other is named",
        || {
            let dir = tempfile::tempdir()?;
            let (file, out) = (dir.path().join("m.toml"), dir.path().join("out"));
            let mut settings = settings().clone();
            let admission = &mut settings["security"]["sigstore"]["admission"];
            admission["output_dir"] = out.display().to_string().into();
            write(&file, &settings.to_string());
            write(&out.join("policy.yaml"), "old");
            write(&dir.path().join("policy.yaml"), "not ours");
            let lines = part(
                "automation/36-ceph-k3s.sh",
                "mios_render_admission() {",
                "mios_log ",
            );
            let here = repo().join("automation");
            let render = phase(
                dir.path(),
                &format!("SCRIPT_DIR='{}'\n{lines}", here.display()),
            );
            let render = render.args(["--render-admission"]).args([&file]).args([""]);
            render.dir(dir.path()).ok()?;
            assert!(!out.join("policy.yaml").exists() && dir.path().join("policy.yaml").exists());
            Ok(())
        },
    ),
    (
        "the web terminal page belongs to the one package list with ttyd",
        || {
            let dir = tempfile::tempdir()?;
            let file = dir.path().join("m.toml");
            let step = part("automation/41-services.sh", "_ttyd_section=", "_ttyd_sel=");
            let owner = |settings: &str| {
                write(&file, settings);
                phase(dir.path(), &format!("{step}\necho \"$_ttyd_section\""))
                    .env("MIOS_TOML", &file)
            };
            let name = owner(text(TOML)).ok()?;
            let packages = setting(&["packages", name.trim(), "pkgs"])
                .as_array()
                .unwrap();
            assert!(packages.contains(&"ttyd".into()));
            let one = "[packages.a]\npkgs = ['ttyd', 'x']\n[packages.b]\npkgs = ['ttyd-x']\n[packages.c]\n";
            assert_eq!(owner(one).ok()?, "a\n");
            owner(&one.replace("ttyd-x", "ttyd")).refused("must carry ttyd, found: a b")?;
            owner(&one.replace("'ttyd',", "")).refused("must carry ttyd, found:")?;
            owner("[packages").refused("cannot parse")?;
            Ok(())
        },
    ),
    (
        "every key that the signing policy trusts is read, or the build stops",
        || {
            if !installed("jq") {
                return skip("no jq");
            }
            let dir = tempfile::tempdir()?;
            let step = part("automation/49-cosign-policy.sh", "_trusted=", "for _dst");
            let keys = |policy: &str| {
                let file = dir.path().join("policy.json");
                write(&file, policy);
                phase(
                    dir.path(),
                    &format!("{step}\nprintf '<%s>' \"${{_keys[@]}}\""),
                )
                .env("_policy", &file)
            };
            let shipped = keys(text("usr/lib/containers/policy.json")).ok()?;
            has(&shipped, &["mios-cosign.pub><", "mios-cosign-backup.pub>"])?;
            let policy = r#"{"default":[{"keyPath":"/d"}],"transports":{"docker":{"":[{}],"h/x":[{"keyPaths":["/a b","/d"]}]},"atomic":{"y":[{"keyPath":"/c"}]}}}"#;
            assert_eq!(keys(policy).ok()?, "</d></a b></c>");
            for broken in [
                "{",
                "[]",
                r#"{"default":[{"keyPath":""}]}"#,
                r#"{"default":[{"keyPath":null}]}"#,
                r#"{"default":[{"keyPath":"/d"}],"transports":{"docker":{"x":[1]}}}"#,
            ] {
                keys(broken).refused("could not be read")?;
            }
            Ok(())
        },
    ),
];
