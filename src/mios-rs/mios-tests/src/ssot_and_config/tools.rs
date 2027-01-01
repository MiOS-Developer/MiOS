// AI-hint: Tests of the command line tools that read or check settings, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;
use std::{fs, path::Path, time::SystemTime};

const VENDOR: &str = "usr/share/mios/mios.toml";
const VERBS: &str = "build dash mini mon config code ai xbox virt vfio tune summary profile assess
    theme dotfiles new iommu env sync-env blade flatpaks user flight models update check status logs backup";
/// The automation phases that hand their rendering to miosd, and the subcommand each one calls.
const PHASES: [(&str, &str); 4] = [
    ("automation/46-sshd-port.sh", "render-sshd"),
    ("automation/48-mios-dropin-fanout.sh", "render-dropins"),
    ("automation/12-hostname.sh", "render-hostname"),
    ("automation/10-locale-theme.sh", "render-locale"),
];

const SSHD: [(&str, &str); 5] = [
    (
        "etc/ssh/sshd_config.d/04-mios-password-login.conf",
        "Match Address 10.0.0.0/8 User *,!root
    PasswordAuthentication yes
    KbdInteractiveAuthentication yes
    AuthenticationMethods any
Match all
",
    ),
    (
        "etc/ssh/sshd_config.d/09-mios-ssh-port.conf",
        "Port 8100\nPort 22\n",
    ),
    (
        "etc/ssh/sshd_config.d/05-mios-vendor.conf",
        "Include /usr/lib/ssh/sshd_config.d/*.conf\n",
    ),
    (
        "usr/lib/ssh/sshd_config.d/20-mios-user-ca.conf",
        "TrustedUserCAKeys /etc/ssh/ca.pub\nAuthorizedPrincipalsFile /usr/lib/ssh/p/%u\n",
    ),
    ("usr/lib/ssh/p/agent", "agent\n"),
];

fn set(root: &Path, settings: &str) {
    write(&root.join(VENDOR), settings);
}

fn scratch(settings: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    set(dir.path(), settings);
    dir
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

/// A miosd renderer reading the settings of `dir`.
fn render(dir: &Path, verb: &str) -> Run {
    native("miosd")
        .args([verb, "--toml"])
        .args([dir.join(VENDOR)])
}

/// Whether a script writes a configuration file itself instead of calling a renderer.
fn writes_config(script: &str) -> bool {
    let writer =
        r#"flatpak override|(printf|echo|cat)\b[^|]*>\s*["$/]|python3\s+-\s*<<|<<\s*'?EOF"#;
    let writer = regex::Regex::new(writer).unwrap();
    let mut code = script.lines().filter(|l| !l.trim_start().starts_with('#'));
    code.any(|line| writer.is_match(line))
}

/// The normalized environment snapshot of a tree at `root` with some extra settings.
fn snapshot(root: &Path, extra: &str) -> Result<Done, Box<dyn std::error::Error>> {
    let script = "usr/libexec/mios/mios-env-snapshot";
    write(&root.join(script), text(script));
    let home = root.join("usr/share/demo");
    let demo = "[demo]\nname = \"alpha\"\nport = 8080\nlist = [\"a\", \"b\"]\nhome = ";
    set(root, &format!("{demo}{home:?}\n{extra}"));
    // The script clears the environment, so the program's folder is written into the stand-in.
    let built = std::env::var("MIOS_NATIVE_BIN_DIR").unwrap_or_default();
    let find = repo().join("tools/lib/native.sh");
    let program = format!(
        "#!/bin/sh\nMIOS_NATIVE_BIN_DIR='{built}' exec bash '{}' mios-gen \"$@\"\n",
        find.display()
    );
    let bin = tempfile::tempdir()?;
    stand_in(bin.path(), "mios-gen", &program);
    run("bash")
        .args([root.join(script).as_os_str(), "--normalize".as_ref()])
        .env("MIOS_NATIVE_BIN_DIR", bin.path())
        .done()
}

const CASES: &[Case] = &[
    ("miosd check names bad settings", || {
        let good = "[meta]\nmios_version = \"0.3.0\"\n[versions]\nfedora = \"44\"\n[identity]\nusername = \"mios\"\n\
            fullname = \"MiOS Operator\"\nhostname = \"mios\"\nshell = \"/bin/bash\"\n[ports]\nalpha = 9090\nbeta = 9091\n";
        let check = |body: &str| {
            let dir = scratch(body);
            let done = native("miosd")
                .args(["check"])
                .args([dir.path().join(VENDOR)]);
            (dir, done)
        };
        let (_dir, passes) = check(good);
        passes.ok()?;
        for (from, to, why) in [
            ("9091", "9090", "Port Collision"),
            ("\"0.3.0\"", "\"\"", "Law 7 Violation"),
            ("\"mios\"\nfull", "\"   \"\nfull", "Law 7 Violation"),
        ] {
            let (_dir, fails) = check(&good.replace(from, to));
            fails.refused(why)?;
        }
        Ok(())
    }),
    ("mios help and completions list the verbs", || {
        let done = native("miosd").args(["cli", "--help"]).done()?;
        assert_eq!(done.code, 0);
        let help = done.out + &done.err;
        for verb in VERBS.split_whitespace() {
            has(&help, &[&format!("mios {verb} ")])?;
        }
        for (shell, own) in [
            ("bash", "complete -F _mios mios"),
            ("zsh", "#compdef mios"),
            ("fish", "complete -c mios"),
            ("pwsh", "Register-ArgumentCompleter"),
        ] {
            let script = native("miosd")
                .args(["cli", "--generate-completion", shell])
                .ok()?;
            has(&script, &[own, "build", "dash"])?;
        }
        Ok(())
    }),
    ("mios update runs mios-update", || {
        let cmd = setting(&["verbs", "update", "cmd"]).as_str();
        assert_eq!(cmd, Some("/usr/bin/mios-update"));
        let bin = tempfile::tempdir()?;
        stand_in(
            bin.path(),
            "mios-update",
            "#!/bin/sh\necho \"updating $*\"\n",
        );
        // Only an interactive shell defines the function, so take it out of the file.
        let shell =
            "eval \"$(sed -n '/^mios() {/,/^}/p' etc/profile.d/50-mios.sh)\"; mios update --check";
        let shown = run("bash")
            .args(["-c", shell])
            .path_first(bin.path())
            .ok()?;
        has(&shown, &["updating --check"])
    }),
    ("the small config phases only call miosd", || {
        let native_render = setting(&["build", "native_render", "enable"]).as_bool();
        assert_eq!(native_render, Some(true));
        for (phase, verb) in PHASES {
            has(text(phase), &[&format!("\"$_miosd\" {verb} ")])?;
            assert!(!writes_config(text(phase)), "{phase} writes config itself");
        }
        assert!(writes_config("printf 'Port %s\\n' 22 > /etc/ssh/x.conf"));
        assert!(writes_config("python3 - <<'EOF' \"$ROOT\""));
        assert!(!writes_config(
            "# printf x > /etc/y\n\"$_miosd\" render-hostname"
        ));
        Ok(())
    }),
    ("render-hostname writes a valid name only", || {
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("hostname");
        let write_name = |name| {
            native("miosd")
                .args(["render-hostname", "--hostname", name, "--out"])
                .args([&out])
        };
        assert_ne!(write_name("a b\nc").done()?.code, 0);
        assert!(!out.exists());
        write_name("mios").ok()?;
        assert_eq!(read(dir.path(), "hostname"), "mios\n");
        Ok(())
    }),
    ("render-dropins copies known drop-ins only", || {
        let dir = scratch("[blade.requires]\n\"mios-a\" = [\"gpu\"]\n");
        let root = dir.path();
        write(
            &root.join("usr/share/mios/dropins/blade-gpu.conf"),
            "[Service]\nX=1\n",
        );
        let fan_out = || {
            native("miosd")
                .args(["render-dropins", "--root"])
                .args([root])
        };
        fan_out().ok()?;
        let made = "usr/lib/systemd/system/mios-a.service.d/50-blade-gpu.conf";
        assert_eq!(read(root, made), "[Service]\nX=1\n");
        set(root, "[blade.requires]\n\"mios-a\" = [\"nope\"]\n");
        fan_out().refused("nope").map(drop)
    }),
    (
        "render-dropins copies an any-of drop-in, which must exist",
        || {
            const ANY: &str = "usr/share/mios/dropins/blade-any-mios-llm-light.conf";
            let kept = |line: &&str| !line.is_empty() && !line.starts_with('#');
            assert_eq!(
                text(ANY).lines().filter(kept).collect::<Vec<_>>(),
                [
                    "[Unit]",
                    "ConditionPathExists=|/etc/mios/blade.d/service-plane",
                    "ConditionPathExists=|/etc/mios/blade.d/seat-floor",
                ]
            );
            let lone = files("^usr/share/mios/dropins/blade-seat-floor.conf$");
            assert!(lone.is_empty(), "an opt-in capability has its own drop-in");
            let dir =
                scratch("[blade.any_of]\nmios-llm-light = [\"service-plane\", \"seat-floor\"]\n");
            write(&dir.path().join(ANY), text(ANY));
            let fan_out = || {
                native("miosd")
                    .args(["render-dropins", "--root"])
                    .args([dir.path()])
            };
            fan_out().ok()?;
            let made = "usr/lib/systemd/system/mios-llm-light.service.d/50-blade-any.conf";
            assert_eq!(read(dir.path(), made), text(ANY));
            fs::remove_file(dir.path().join(ANY))?;
            fan_out().refused("blade-any-mios-llm-light").map(drop)
        },
    ),
    ("render-sshd writes the sshd files", || {
        let good = "[ports]\nssh=8100\nssh_wsl=22\n[ssh]\nuser=\"agent\"\nlogin_networks=[\"10.0.0.0/8\"]\n\
            [ssh.ca]\nca_file=\"/etc/ssh/ca.pub\"\nprincipals_dir=\"/usr/lib/ssh/p\"\n";
        let dir = scratch(good);
        let sshd = |root: &Path| {
            render(dir.path(), "render-sshd")
                .args(["--root"])
                .args([root])
        };
        sshd(dir.path()).ok()?;
        let login = SSHD[0].0;
        for (file, want) in SSHD {
            assert_eq!(read(dir.path(), file), want, "{file}");
        }
        let host_cert = "etc/ssh/sshd_config.d/25-mios-host-cert.conf";
        assert!(!dir.path().join(host_cert).exists());
        // No login network takes the password file away again.
        set(dir.path(), &good.replace("\"10.0.0.0/8\"", ""));
        sshd(dir.path()).ok()?;
        assert!(!dir.path().join(login).exists());
        let off = tempfile::tempdir()?;
        set(dir.path(), "[build.native_render]\nenable=false\n");
        sshd(off.path()).ok()?;
        assert!(!off.path().join("etc").exists());
        set(dir.path(), "[ssh]\nuser='a'\n");
        sshd(dir.path()).refused("ports").map(drop)
    }),
    ("render-locale prints Flatpak overrides", || {
        let dir = scratch(
            "[flatpak.overrides.global]\nfilesystems=[\"/etc/gtk-3.0:ro\",\"!/usr/share/fonts\"]\n\
            [flatpak.overrides.global.environment_from]\nXCURSOR_SIZE=\"appearance.cursor_size\"\n[appearance]\ncursor_size=24\n",
        );
        let printed = render(dir.path(), "render-locale").ok()?;
        let printed: Vec<&str> = printed.lines().collect();
        let want = [
            "--env=XCURSOR_SIZE=24",
            "--unset-env=GTK_THEME",
            "--filesystem=/etc/gtk-3.0:ro",
            "--nofilesystem=/usr/share/fonts",
        ]
        .map(|flag| format!("flatpak override --system {flag}"));
        assert_eq!(printed, want);
        set(
            dir.path(),
            "[flatpak.overrides.global.environment_from]\nX=\"no.such\"\n",
        );
        render(dir.path(), "render-locale")
            .refused("no.such")
            .map(drop)
    }),
    ("mios-resolver shows where a bad setting is", || {
        let parse = |root: &Path| {
            let run = native("mios-resolver").env("NO_COLOR", "1");
            run.args(["--check-parse", "--root"]).args([root])
        };
        parse(repo()).ok()?;
        parse(scratch("[colors]\nbg = \"#363450\"\n[ports]\nssh = 22\n").path()).ok()?;
        for (body, code, shown) in [
            (
                "# éé café\n[colors]\nbg = \"#36345\"\n",
                "invalid_color_hex",
                "[colors].bg|bg = \"#36345\"|3 │ bg",
            ),
            (
                "[ports]\nssh = \"twenty-two\"\n",
                "invalid_port",
                "ssh = \"twenty-two\"|2 │ ssh",
            ),
            ("[ports]\nssh = 70000\n", "invalid_port", "ssh = 70000"),
            ("[colors]\nbg = \n", "parse", "bg ="),
        ] {
            let said = parse(scratch(body).path()).refused(&format!("mios_resolver::{code}"))?;
            has(&said, &shown.split('|').collect::<Vec<_>>())?;
            assert!(
                said.contains('^') || said.contains('─'),
                "no marker:\n{said}"
            );
        }
        Ok(())
    }),
    ("the snapshot is the same in any folder", || {
        let dir = tempfile::tempdir()?;
        let trees = ["runner-a/deep", "srv/other-runner-b/deep"].map(|name| dir.path().join(name));
        let [a, b] = [snapshot(&trees[0], "")?, snapshot(&trees[1], "")?];
        assert_eq!((a.code, b.code), (0, 0), "{}{}", a.err, b.err);
        assert_eq!(a.out, b.out);
        lacks(&a.out, &[dir.path().to_str().unwrap()])?;
        let ours =
            |line: &&str| line.starts_with("MIOS_DEMO_") || line.starts_with("MIOS_PG_BIND_ADDR=");
        assert_eq!(
            a.out.lines().filter(ours).collect::<Vec<_>>(),
            [
                "MIOS_DEMO_HOME=@ROOT@/usr/share/demo",
                "MIOS_DEMO_LIST=a,b",
                "MIOS_DEMO_NAME=alpha",
                "MIOS_DEMO_PORT=8080",
                "MIOS_PG_BIND_ADDR=127.0.0.1",
            ]
        );
        let pinned = "[pin]\nepoch = 1796337697\ndir = \"/var/tmp/mios-bake-cache\"\n";
        let pinned = snapshot(&dir.path().join("pinned"), pinned)?;
        assert_eq!(pinned.code, 0, "{}", pinned.err);
        has(&pinned.out, &["MIOS_PIN_EPOCH=1796337697\n"])
    }),
    ("the snapshot refuses values of one run", || {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_secs();
        for value in [
            "\"/tmp/tmp.AbCdEf1234/work\"",
            "\"pid=4242\"",
            "\"/proc/31337/fd\"",
            "\"2026-12-17T10:11:12Z\"",
            &now.to_string(),
        ] {
            let dir = tempfile::tempdir()?;
            let done = snapshot(dir.path(), &format!("[leak]\nvalue = {value}\n"))?;
            assert_eq!(
                (done.code, done.out.as_str()),
                (3, ""),
                "{value}: {}",
                done.err
            );
            has(&done.err, &["runner-bound", "MIOS_LEAK_VALUE="])?;
        }
        Ok(())
    }),
    ("the old install.env writer keeps host settings", || {
        let emit = |own: &str| {
            let home = tempfile::tempdir().unwrap();
            write(&home.path().join(".config/mios/mios.toml"), own);
            run("bash")
                .args(["usr/libexec/mios/system-sync-env.sh", "--dry-run"])
                .env("MIOS_ROOT", repo())
                .env("MIOS_MIGRATION_USE_RUST_RESOLVER_INSTALL_ENV", "false")
                .env("HOME", home.path())
                .ok()
        };
        has(
            &emit("")?,
            &[
                "\nMIOS_NETWORK_LOOPBACK=127.0.0.1\n",
                "\nMIOS_AI_DIR=",
                "\nMIOS_SRV_AGENT_SHARE_DIR=",
                "\nMIOS_RUN_OPERATOR_TOGGLES=",
                "\nMIOS_RUN_CREDENTIAL_INBOX_DIR=",
            ],
        )?;
        let own = emit("[network]\nloopback = \"127.0.0.2\"\n")?;
        has(&own, &["\nMIOS_NETWORK_LOOPBACK=127.0.0.2\n"])
    }),
    ("read-ssot-key prints a present scalar or fails", || {
        for (key, code, said) in [
            ("field.repo_partition.label", 0, "MiOS-Repo\n"),
            ("cat.no_such_table.label", 9, "SSOT key absent: cat.no_such"),
            ("mios_absent_table.key", 9, "SSOT key absent: mios_absent"),
            ("cat.repo_partition", 9, "is a dict, not a scalar"),
            ("", 2, "usage: "),
        ] {
            let args = ["read-ssot-key.py", key];
            let args = args.into_iter().filter(|a| !a.is_empty());
            let done = native("mios-gate").args(args).done()?;
            assert_eq!(done.code, code, "{key}: {}", done.err);
            assert_eq!(code == 0, !done.out.is_empty(), "{key}: {}", done.out);
            has(&(done.out + &done.err), &[said])?;
        }
        Ok(())
    }),
    ("the USB stager needs its partition labels", || {
        for table in ["repo_partition", "data_partition"] {
            let label = setting(&["field", table, "label"]).as_str();
            assert!(label.is_some_and(|label| !label.is_empty()), "{table}");
        }
        let stager = "installation/stage-mios-repo.sh";
        let own = regex::Regex::new("\"/(usr/share|etc)/mios/mios.toml\"")?;
        // The script has a reader of its own for when the shared one is not beside it.
        for beside in [&[stager][..], &[stager, "installation/mios-common.sh"]] {
            let dir = tree(beside);
            let root = dir.path();
            if let Some(common) = beside.get(1) {
                // Without the settings of a MiOS that this machine runs.
                let alone = own.replace_all(text(common), "\"\"");
                assert_ne!(alone, text(common));
                write(&root.join(common), &alone);
            }
            write(&root.join("usr/share/mios/ventoy/mios-oci-install.ks"), "");
            write(&root.join("oci-archive/mios-0.3.0.tar"), "");
            let stage = |settings: &str| {
                set(root, settings);
                run("bash")
                    .args([root.join(stager).as_os_str(), "--dry-run".as_ref()])
                    .env("MIOS_ROOT", root)
                    .env("MIOS_BUILD_DIR", root)
                    .env("MIOS_REPO_MP", root)
                    .env("MIOS_DATA_MP", root)
            };
            let [repo, data] =
                ["repo", "data"].map(|p| format!("[field.{p}_partition]\nlabel = \"My-{p}\"\n"));
            let shown = stage(&format!("{repo}{data}")).ok()?;
            has(&shown, &["My-repo -> ", "My-data -> "])?;
            stage(&data).refused("[field.repo_partition].label is not set")?;
            stage(&repo).refused("[field.data_partition].label is not set")?;
        }
        Ok(())
    }),
];
#[test]
fn tools() {
    table(CASES);
}
