// AI-hint: Tests of GNOME remote login over RDP: its firewall openings, the sign-in that is generated or set, what is given to the daemon and never shown, WSL guests, and how the services are enabled.
// AI-related: usr/libexec/mios/mios-rdp, usr/libexec/mios/role-apply, tools/native/mios-gen/src/gnome_login.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming/stage.rs, usr/share/mios/mios.toml
use super::stage::*;
use crate::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const USER: &str = "MIOS_RDP_GNOME_USER";
const PASSWORD: &str = "MIOS_RDP_GNOME_PASSWORD";
const SECRET: &str = "s3cret-Value_42";
const GENERATED: &str = "fake-generated-Pass_9q";

fn signed_in() -> String {
    format!("{USER}=rdpuser\n{PASSWORD}={SECRET}\n")
}
fn starts(display_manager: &str, daemon: &str) -> Vec<String> {
    let units = ["start", "--no-block", display_manager, daemon];
    units
        .iter()
        .filter(|u| !u.is_empty())
        .map(|u| u.to_string())
        .collect()
}
const LOGIN: &str = "mios-gdm-remote.service";
const DAEMON: &str = "gnome-remote-desktop.service";

/// A machine with GNOME Remote Desktop, run as root.
struct Gnome {
    stage: Stage,
    /// The exit code of grdctl, and of `mios-gen` when it is not to work.
    fails: Arc<Mutex<(i32, i32)>>,
}
impl std::ops::Deref for Gnome {
    type Target = Stage;
    fn deref(&self) -> &Stage {
        &self.stage
    }
}

impl Gnome {
    fn new() -> Gnome {
        let stage = Stage::machine();
        stand_in(&stage.at(""), "grd-daemon", "#!/bin/sh\n");
        let gnome = Gnome {
            stage,
            fails: Arc::default(),
        };
        gnome.gnome(json!({}));
        gnome.set("remote.rdp", json!({"enabled": true}));
        gnome.root(true);
        // It reads the password after its prompt.
        let ask = "[[ \" $* \" != *' set-credentials '* ]] || { printf 'Password: '; IFS= read -r LINE && LINE+=$'\\n'; }";
        let fails = gnome.fails.clone();
        gnome.wrapped("grdctl", ask, "", move |_, _| {
            (lock(&fails).0, String::new())
        });
        let (fails, stamp) = (gnome.fails.clone(), gnome.at("stamp.json"));
        gnome.program("mios-gen", move |call, _| match lock(&fails).1 {
            0 => (0, sign_in(&call.args, &stamp)),
            code => (code, String::new()),
        });
        gnome.says(
            "ip",
            0,
            "default via 172.25.112.1 dev eth0 proto kernel onlink\n",
        );
        gnome
    }
    /// The same with a sign-in the operator set.
    fn set_up() -> Gnome {
        let gnome = Gnome::new();
        gnome.secrets(&signed_in(), 0o600);
        gnome
    }
    /// The `[remote.gnome]` settings, with `more` on top.
    fn gnome(&self, more: Value) {
        let mut own = json!({
            "enabled": true, "credentials_file": self.at("secrets.env"), "state_dir": self.at("grd-tls"),
            "grd_user": me(), "username_key": USER, "password_key": PASSWORD,
        });
        own.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        self.set("remote.gnome", own);
    }
    fn root(&self, yes: bool) {
        let id = format!(
            "#!/bin/sh\n[ \"$*\" != -u ] || {{ echo {}; exit; }}\nexec /usr/bin/id \"$@\"\n",
            if yes { 0 } else { 1000 }
        );
        stand_in(&self.at("bin"), "id", &id);
    }
    fn secrets(&self, body: &str, mode: u32) {
        let path = self.at("secrets.env");
        write(&path, body);
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    fn ask(&self, args: &[&str]) -> Run {
        self.rdp(args)
            .env("MIOS_GRDCTL", self.at("bin/grdctl"))
            .env("MIOS_GEN", self.at("bin/mios-gen"))
            .env(
                "MIOS_RDP_GNOME_SESSION_ENV",
                self.at("run/gnome-session.env"),
            )
            .env("MIOS_RDP_GUACAMOLE_RUN_BASE", self.at("run"))
    }
    /// Provisions the login as at boot; a success that shows a password is a failure.
    fn boot(&self) -> Res<String> {
        self.forget_calls();
        let done = self.ask(&["gnome"]).done()?;
        assert_eq!(done.code, 0, "{}", done.err);
        lacks(&(done.out + &done.err), &[SECRET, GENERATED])?;
        for args in ["grdctl", "systemctl", "mios-gen"].map(|tool| self.calls(tool)) {
            lacks(&format!("{args:?}"), &[SECRET, GENERATED])?;
        }
        Ok(done.err)
    }
    /// Whether the gate lets it start, and why not.
    fn gate(&self) -> Res<(bool, String)> {
        let done = self.ask(&["enabled", "gnome"]).done()?;
        assert!(done.code <= 1, "{}", done.err);
        lacks(&(done.out + &done.err), &[SECRET])?;
        Ok((done.code == 0, done.err))
    }
    /// The user and the line grdctl got as the sign-in.
    fn given(&self) -> (String, String) {
        let calls = self.all_calls().into_iter();
        let mut given =
            calls.filter(|c| c.tool == "grdctl" && c.args.iter().any(|a| a == "set-credentials"));
        let call = given.next().expect("grdctl got no sign-in");
        (call.args.last().unwrap().clone(), call.line)
    }
    /// The units it started, one list per call.
    fn started(&self) -> Vec<Vec<String>> {
        let calls = self.calls("systemctl").into_iter();
        calls
            .filter(|args| args.iter().any(|a| a == "start"))
            .collect()
    }
    fn did(&self, tool: &str, words: &str) -> bool {
        self.calls(tool).iter().any(|args| args.join(" ") == words)
    }
}

/// `mios-gen gnome-login`, which has tests of its own.
fn sign_in(args: &[String], stamp: &Path) -> String {
    let after = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .map(|at| args[at + 1].clone())
    };
    let file = after("--secrets").map(PathBuf::from).unwrap_or_default();
    let read = || fs::read_to_string(&file).unwrap_or_default();
    let value = |key: &str| {
        let body = read();
        let found = body
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('=').map(String::from));
        found.unwrap_or_default()
    };
    match args
        .iter()
        .map(String::as_str)
        .find(|a| ["ensure", "stamp", "unstamp", "show"].contains(a))
    {
        Some("ensure") => {
            for (key, new) in [(USER, "fake-operator"), (PASSWORD, GENERATED)] {
                if value(key).is_empty() {
                    let kept: String = read()
                        .lines()
                        .filter(|l| !l.starts_with(key))
                        .map(|l| format!("{l}\n"))
                        .collect();
                    write(&file, &format!("{kept}{key}={new}\n"));
                    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
                }
            }
        }
        Some("stamp") => write(stamp, &json!({"port": after("--port")}).to_string()),
        Some("unstamp") => drop(fs::remove_file(stamp)),
        Some("show") => {
            return format!(
                "user name: {}\npassword:  {}\n",
                value(USER),
                value(PASSWORD)
            )
        }
        _ => {}
    }
    String::new()
}

const TAILNET_RULE: &str =
    r#"rule family="ipv4" source address="100.64.0.0/10" service name="mios-rdp-gnome" accept"#;
fn windows_rule(service: &str) -> String {
    format!(
        r#"rule family="ipv4" source address="172.25.112.1/32" service name="{service}" accept"#
    )
}
/// role-apply's own function that enables a remote login's provisioner the first time it is seen.
struct Role(Stage);
impl Role {
    fn new() -> Role {
        let stage = Stage::new();
        stage.says("systemctl", 0, "");
        let role = Role(stage);
        role.units("mios-rdp-gnome.service\n");
        role
    }
    fn units(&self, units: &str) {
        let units = units.to_string();
        self.0.program("mios-gen", move |call, _| {
            match call.args == ["remote-desktop", "provisioners", "--root", "/"] {
                true => (0, units.clone()),
                false => (9, String::new()),
            }
        });
    }
    fn fails(&self, verb: &'static str) {
        self.0.program("systemctl", move |call, _| {
            (call.args.iter().any(|a| a == verb).into(), String::new())
        });
    }
    /// The systemctl calls of one run, and what it said.
    fn run(&self, start: bool) -> Res<(Vec<String>, String)> {
        self.0.forget_calls();
        let script = r#"set -euo pipefail
log() { printf '[mios-role] %s\n' "$*"; }
warn() { printf '[mios-role] WARN: %s\n' "$*" >&2; }
eval "$(sed -n '/^_remote_provisioners()/,/^}/p' usr/libexec/mios/role-apply)"
_remote_provisioners "$1" "$2" "$3"
echo done"#;
        let start = if start { "1" } else { "0" };
        let (gen, seen) = (self.0.at("bin/mios-gen"), self.0.at("presets"));
        let ask = run("bash").args([
            "-c",
            script,
            "t",
            gen.to_str().unwrap(),
            seen.to_str().unwrap(),
            start,
        ]);
        let done = ask.env("PATH", self.0.path()).done()?;
        assert_eq!(
            (done.code, done.out.contains("done")),
            (0, true),
            "{}",
            done.err
        );
        Ok((
            self.0
                .calls("systemctl")
                .iter()
                .map(|c| c.join(" "))
                .collect(),
            done.err,
        ))
    }
    fn seen(&self) -> bool {
        self.0.at("presets/mios-rdp-gnome.service").exists()
    }
}

pub const CASES: &[Case] = &[
    ("GNOME's port is open in the tailnet's zone only", || {
        let zones = [
            ("public", zone(&[], &["ssh"], &[])),
            ("FedoraServer", Zone::default()),
        ];
        let (left, said) = Firewall::new(&zones, true).after(&Gnome::new())?;
        assert_eq!(left.services["mios-rdp-gnome"], ["8340/tcp"]);
        assert_eq!(left.services["mios-rdp"], ["8300/tcp"]);
        assert!(left
            .zone("FedoraServer")
            .services
            .contains(&"mios-rdp-gnome".into()));
        assert_eq!(left.zone("public"), &zone(&[], &["ssh"], &[]));
        has(&said, &["GNOME RDP 8340/tcp open on: zone FedoraServer"])
    }),
    (
        "a tailnet without a zone of its own is let in by address",
        || {
            let (left, _) =
                Firewall::new(&[("public", Zone::default())], false).after(&Gnome::new())?;
            let public = left.zone("public");
            assert!(public.rich.contains(&TAILNET_RULE.into()), "{public:?}");
            assert!(
                public.ports.is_empty() && public.services.is_empty(),
                "{public:?}"
            );
            Ok(())
        },
    ),
    (
        "without the daemon GNOME's port is closed everywhere",
        || {
            let gnome = Gnome::new();
            fs::remove_file(gnome.at("grd-daemon"))?;
            let zones = [
                (
                    "public",
                    zone(
                        &["8340/tcp", "22/tcp"],
                        &["mios-rdp-gnome"],
                        &[TAILNET_RULE],
                    ),
                ),
                ("FedoraServer", zone(&[], &["mios-rdp-gnome"], &[])),
            ];
            let (left, said) = Firewall::new(&zones, true).after(&gnome)?;
            for zone in left.zones.values() {
                lacks(&format!("{zone:?}"), &["mios-rdp-gnome", "8340/tcp"])?;
            }
            assert_eq!(left.zone("public").ports, ["22/tcp"]);
            has(&said, &["GNOME RDP 8340/tcp closed everywhere"])
        },
    ),
    (
        "GNOME login that is off is closed while RDP stays open",
        || {
            let gnome = Gnome::new();
            gnome.gnome(json!({"enabled": false}));
            let zones = [
                ("public", Zone::default()),
                ("FedoraServer", zone(&[], &["mios-rdp-gnome"], &[])),
            ];
            let (left, said) = Firewall::new(&zones, true).after(&gnome)?;
            assert_eq!(left.zone("FedoraServer").services, ["mios-rdp"]);
            has(&said, &["closed everywhere (enabled=false"])
        },
    ),
    (
        "a WSL guest lets in its Windows host's address, on the port of whoever owns RDP",
        || {
            for (own, port) in [
                (json!({"wsl_port_key": "rdp"}), "8300/tcp"),
                (json!({}), "8340/tcp"),
            ] {
                let gnome = Gnome::new();
                gnome.virt("wsl", "nat");
                let shared = own != json!({});
                gnome.gnome(own);
                let (left, said) =
                    Firewall::new(&[("public", Zone::default())], false).after(&gnome)?;
                let public = left.zone("public");
                assert_eq!(left.services["mios-rdp-gnome"], [port]);
                assert!(
                    public.rich.contains(&windows_rule("mios-rdp-gnome")),
                    "{public:?}"
                );
                assert!(public.ports.is_empty(), "{public:?}");
                let other = |rule: &String| rule.contains(r#"service name="mios-rdp""#);
                assert_eq!(public.rich.contains(&windows_rule("mios-rdp")), !shared);
                assert_eq!(public.rich.iter().any(other), !shared);
                has(&said, &["from the WSL host 172.25.112.1/32"])?;
                assert_eq!(
                    said.contains("is GNOME remote login's on this host"),
                    shared
                );
            }
            Ok(())
        },
    ),
    ("no other machine lets a Windows host in", || {
        for (kind, network, wish, gateway) in [
            ("wsl", "mirrored", true, "172.25.112.1"),
            ("wsl", "nat", false, "172.25.112.1"),
            ("kvm", "nat", true, "172.25.112.1"),
            ("wsl", "nat", true, "0.0.0.0/0;evil"),
        ] {
            let gnome = Gnome::new();
            gnome.virt(kind, network);
            gnome.set(
                "remote.rdp",
                json!({"enabled": true, "allow_wsl_host": wish}),
            );
            gnome.says(
                "ip",
                0,
                &format!("default via {gateway} dev eth0 proto kernel onlink\n"),
            );
            let (left, _) = Firewall::new(&[("public", Zone::default())], false).after(&gnome)?;
            lacks(
                &left.zone("public").rich.join("\n"),
                &["172.25.112.1", "evil", "0.0.0.0"],
            )?;
        }
        Ok(())
    }),
    (
        "the login waits for a sign-in that is set, or generates it",
        || {
            let half = format!("{USER}=rdpuser\n");
            let full = format!("OTHER=x\n{}", signed_in());
            let empty = format!("{half}{PASSWORD}=\n");
            for (body, generate, open) in [
                (Some(&full), false, true),
                (Some(&full), true, true),
                (None, false, false),
                (Some(&String::new()), false, false),
                (Some(&half), false, false),
                (Some(&empty), false, false),
                (None, true, true),
                (Some(&String::new()), true, true),
                (Some(&half), true, true),
            ] {
                let gnome = Gnome::new();
                gnome.gnome(json!({"generate_credentials": generate}));
                if let Some(body) = body {
                    gnome.secrets(body, 0o600);
                }
                let (opens, said) = gnome.gate()?;
                assert_eq!(opens, open, "{body:?} {generate}: {said}");
                if !open {
                    has(
                        &said,
                        &[
                            "stays off",
                            USER,
                            PASSWORD,
                            gnome.at("secrets.env").to_str().unwrap(),
                        ],
                    )?;
                }
            }
            // It does not depend on the other RDP server.
            let gnome = Gnome::set_up();
            gnome.set("remote.rdp", json!({"enabled": false}));
            assert!(gnome.gate()?.0);
            Ok(())
        },
    ),
    (
        "a sign-in file that others could change or read is refused",
        || {
            let gnome = Gnome::new();
            gnome.secrets(&signed_in(), 0o640);
            let (opens, said) = gnome.gate()?;
            assert!(!opens);
            has(&said, &["readable by group or others"])?;
            let gnome = Gnome::set_up();
            fs::rename(gnome.at("secrets.env"), gnome.at("elsewhere.env"))?;
            symlink(gnome.at("elsewhere.env"), gnome.at("secrets.env"))?;
            let (opens, said) = gnome.gate()?;
            assert!(!opens);
            has(&said, &["not a regular file"])
        },
    ),
    (
        "only root, with the login on and the daemon there, may start it",
        || {
            let gnome = Gnome::set_up();
            assert!(gnome.gate()?.0);
            gnome.root(false);
            assert!(!gnome.gate()?.0);
            gnome.root(true);
            gnome.gnome(json!({"enabled": false}));
            assert!(!gnome.gate()?.0);
            gnome.gnome(json!({}));
            fs::remove_file(gnome.at("grd-daemon"))?;
            let (opens, said) = gnome.gate()?;
            assert!(!opens);
            has(&said, &["not installed"])
        },
    ),
    (
        "a secret is read as it stands, the last one of its name, and never run",
        || {
            let dir = tempfile::tempdir()?;
            let trap = dir.path().join("trap");
            let value = format!("$(touch {})last", trap.display());
            let file = dir.path().join("secrets.env");
            let body = format!("{PASSWORD}=first\r\n# {PASSWORD}=comment\nX{PASSWORD}=prefix\n{PASSWORD}={value}\n");
            write(&file, &body);
            let script = r#"set -euo pipefail
eval "$(sed -n '/^_secret_value()/,/^}/p' usr/libexec/mios/mios-rdp)"
_secret_value "$1" "$2""#;
            let read = run("bash")
                .args(["-c", script, "t", file.to_str().unwrap(), PASSWORD])
                .ok()?;
            assert_eq!((read, trap.exists()), (value, false));
            Ok(())
        },
    ),
    ("the daemon gets its port, certificate and sign-in", || {
        let gnome = Gnome::set_up();
        gnome.boot()?;
        let tls = gnome.at("grd-tls");
        for words in [
            "set-port 8340".to_string(),
            "disable-port-negotiation".into(),
            format!("set-tls-cert {}/cert.pem", tls.display()),
            format!("set-tls-key {}/key.pem", tls.display()),
            "set-credentials rdpuser".into(),
        ] {
            assert!(
                gnome.did("grdctl", &format!("--system rdp {words}")),
                "{words}: {:?}",
                gnome.calls("grdctl")
            );
        }
        assert_eq!(
            gnome.calls("grdctl").last().unwrap(),
            &["--system", "rdp", "enable"]
        );
        assert_eq!(gnome.given(), ("rdpuser".into(), format!("{SECRET}\n")));
        assert_eq!((mode(&tls), mode(&tls.join("key.pem"))), (0o700, 0o600));
        // The display manager for remote logins only, never the console's.
        assert_eq!(gnome.started(), [starts(LOGIN, DAEMON)]);
        let first = gnome.text("grd-tls/cert.pem");
        gnome.boot()?;
        assert_eq!(
            gnome.text("grd-tls/cert.pem"),
            first,
            "the certificate stays"
        );
        Ok(())
    }),
    ("the daemon's unit is the one of its transport", || {
        let gnome = Gnome::set_up();
        gnome.set(
            "remote.transports.grd-remote-login",
            json!({"unit": "grd-test.service"}),
        );
        gnome.boot()?;
        assert_eq!(gnome.started(), [starts(LOGIN, "grd-test.service")]);
        gnome.set(
            "remote.transports.grd-remote-login",
            json!({"unit": "x; rm -rf /"}),
        );
        has(&gnome.boot()?, &["invalid [remote.gnome].grd_service"])?;
        assert_eq!(gnome.started(), [starts(LOGIN, DAEMON)]);
        Ok(())
    }),
    (
        "without a sign-in, or when it cannot be set, nothing starts",
        || {
            // Waiting for the operator's own does not hold up the boot.
            let gnome = Gnome::new();
            gnome.secrets(&format!("{USER}=rdpuser\n"), 0o600);
            gnome.gnome(json!({"generate_credentials": false}));
            has(&gnome.boot()?, &[PASSWORD])?;
            assert!(gnome.calls("grdctl").is_empty() && gnome.calls("systemctl").is_empty());
            assert!(!gnome.at("grd-tls").exists());
            let gnome = Gnome::new();
            lock(&gnome.fails).1 = 1;
            gnome.ask(&["gnome"]).refused("still unset")?;
            assert!(gnome.calls("grdctl").is_empty() && gnome.calls("systemctl").is_empty());
            let gnome = Gnome::set_up();
            lock(&gnome.fails).0 = 1;
            lacks(&gnome.ask(&["gnome"]).refused("")?, &[SECRET])?;
            assert!(gnome.calls("systemctl").is_empty());
            Ok(())
        },
    ),
    ("a fresh machine generates its sign-in and serves", || {
        let gnome = Gnome::new();
        has(&gnome.boot()?, &["mios-rdp gnome credentials"])?;
        let made: Vec<String> = gnome
            .calls("mios-gen")
            .iter()
            .map(|c| c.join(" "))
            .collect();
        let secrets = gnome.at("secrets.env");
        assert_eq!(
            made[..2],
            [
                "gnome-login unstamp".to_string(),
                format!("gnome-login --secrets {} ensure", secrets.display())
            ]
        );
        assert_eq!(made.last().unwrap(), "gnome-login stamp --port 8340");
        has(
            &gnome.text("secrets.env"),
            &[&format!("{PASSWORD}={GENERATED}\n")],
        )?;
        assert_eq!(mode(&secrets), 0o600);
        assert_eq!(
            gnome.given(),
            ("fake-operator".into(), format!("{GENERATED}\n"))
        );
        assert_eq!(
            gnome.calls("grdctl").last().unwrap(),
            &["--system", "rdp", "enable"]
        );
        assert!(gnome.at("stamp.json").exists());
        assert_eq!(gnome.started(), [starts(LOGIN, DAEMON)]);
        Ok(())
    }),
    (
        "the record is written once the daemon has the sign-in, and goes with a failure",
        || {
            let gnome = Gnome::set_up();
            gnome.boot()?;
            assert!(gnome.at("stamp.json").exists());
            gnome.forget_calls();
            lock(&gnome.fails).0 = 1;
            gnome.ask(&["gnome"]).refused("")?;
            assert!(!gnome.at("stamp.json").exists());
            assert_eq!(gnome.calls("mios-gen")[0], ["gnome-login", "unstamp"]);
            assert!(!gnome.did("mios-gen", "gnome-login stamp --port 8340"));
            Ok(())
        },
    ),
    (
        "the operator's own sign-in is kept, also with an older mios-gen",
        || {
            let gnome = Gnome::new();
            let own = format!("OTHER=x\n{}", signed_in());
            gnome.secrets(&own, 0o600);
            gnome.boot()?;
            assert_eq!(gnome.text("secrets.env"), own);
            assert_eq!(gnome.given().1, format!("{SECRET}\n"));
            lock(&gnome.fails).1 = 2; // it does not know the command
            has(&gnome.boot()?, &["provisioning record was not written"])?;
            assert_eq!(gnome.given().0, "rdpuser");
            Ok(())
        },
    ),
    (
        "a console's own display manager serves the login itself",
        || {
            for (state, queued, own) in [
                ("active", false, true),
                ("activating", false, true),
                ("inactive", true, true),
                ("inactive", false, false),
            ] {
                let gnome = Gnome::set_up();
                gnome.program("systemctl", move |call, _| {
                    let asks = |verb: &str| call.args.iter().any(|a| a == verb);
                    let gdm = call.args.last().is_some_and(|a| a == "gdm.service");
                    match (asks("is-active"), asks("list-jobs")) {
                        (true, _) if gdm => {
                            (if state == "active" { 0 } else { 3 }, format!("{state}\n"))
                        }
                        (true, _) => (3, "inactive\n".into()),
                        (_, true) if gdm && queued => (0, "42 gdm.service start waiting\n".into()),
                        _ => (0, String::new()),
                    }
                });
                let said = gnome.boot()?;
                assert_eq!(
                    gnome.started(),
                    [starts(if own { "" } else { LOGIN }, DAEMON)],
                    "{state} {queued}"
                );
                assert_eq!(
                    said.contains("gdm.service (the console's own display manager)"),
                    own
                );
            }
            Ok(())
        },
    ),
    ("a running Guacamole learns the new sign-in", || {
        let render = "render-guacamole --root /";
        let gnome = Gnome::new();
        gnome.set("guacamole.runtime_dir", json!("mios-guacamole"));
        gnome.boot()?;
        assert!(!gnome.did("mios-gen", render));
        fs::create_dir_all(gnome.at("run/mios-guacamole"))?;
        gnome.boot()?;
        let made: Vec<String> = gnome
            .calls("mios-gen")
            .iter()
            .map(|c| c.join(" "))
            .collect();
        let at = |words: &str| made.iter().position(|m| m == words);
        assert!(
            at(render).is_some() && at("gnome-login stamp --port 8340") < at(render),
            "{made:?}"
        );
        gnome.set("guacamole.runtime_dir", json!("../etc")); // no plain folder name
        gnome.ask(&["gnome"]).done()?;
        gnome.forget_calls();
        gnome.ask(&["gnome"]).done()?;
        assert!(!gnome.did("mios-gen", render));
        Ok(())
    }),
    (
        "a WSL guest's GNOME draws without a GPU, other machines keep theirs",
        || {
            let gnome = Gnome::set_up();
            let own = json!({"LIBGL_ALWAYS_SOFTWARE": "1", "GALLIUM_DRIVER": "llvmpipe", "bad key": "x", "OK": "a b"});
            gnome.gnome(json!({"wsl_session_env": own}));
            gnome.virt("wsl", "nat");
            has(&gnome.boot()?, &["dropped"])?;
            let file = gnome.text("run/gnome-session.env");
            let mut lines: Vec<&str> = file.lines().filter(|l| !l.starts_with('#')).collect();
            lines.sort_unstable();
            assert_eq!(
                lines,
                ["GALLIUM_DRIVER=llvmpipe", "LIBGL_ALWAYS_SOFTWARE=1"]
            );
            assert_eq!(mode(&gnome.at("run/gnome-session.env")), 0o644);
            gnome.virt("none", "nat");
            gnome.boot()?;
            assert!(!gnome.at("run/gnome-session.env").exists());
            Ok(())
        },
    ),
    (
        "the sign-in is shown to root by its own command only",
        || {
            let gnome = Gnome::set_up();
            let done = gnome.ask(&["gnome", "credentials", "--pipe"]).done()?;
            assert_eq!(done.code, 0, "{}", done.err);
            let ask = format!(
                "gnome-login --secrets {} show --pipe",
                gnome.at("secrets.env").display()
            );
            assert_eq!(gnome.calls("mios-gen").len(), 1);
            assert!(gnome.did("mios-gen", &ask));
            has(&done.out, &[&format!("password:  {SECRET}")])?;
            lacks(&done.err, &[SECRET])?;
            gnome.forget_calls();
            assert_eq!(
                gnome.ask(&["gnome", "credentials", "--echo"]).done()?.code,
                2
            );
            gnome.root(false);
            lacks(
                &gnome.ask(&["gnome", "credentials"]).refused("needs root")?,
                &[SECRET],
            )?;
            assert!(gnome.calls("mios-gen").is_empty());
            gnome.root(true);
            gnome.boot()?;
            assert!(!gnome
                .calls("mios-gen")
                .iter()
                .flatten()
                .any(|a| a == "show"));
            Ok(())
        },
    ),
    ("one server owns the RDP port", || {
        for (kind, own, port, serves) in [
            ("wsl", json!({"wsl_port_key": "rdp"}), "8300", false),
            ("wsl", json!({}), "8340", true),
            ("none", json!({}), "8340", true),
        ] {
            let gnome = Gnome::set_up();
            gnome.virt(kind, "nat");
            gnome.gnome(own);
            gnome.boot()?;
            assert!(
                gnome.did("grdctl", &format!("--system rdp set-port {port}")),
                "{kind} {port}"
            );
            for server in if serves {
                &["xrdp"][..]
            } else {
                &["xrdp", "native"]
            } {
                gnome.set("remote.rdp", json!({"enabled": true, "server": server}));
                let done = gnome.ask(&["enabled", server]).done()?;
                assert_eq!(done.code == 0, serves, "{kind} {server}: {}", done.err);
                assert_eq!(done.err.contains("stands down"), !serves);
            }
        }
        Ok(())
    }),
    (
        "a port name that does not exist keeps GNOME off and nothing else",
        || {
            let gnome = Gnome::set_up();
            gnome.gnome(json!({"port_key": "no_such_port"}));
            has(&gnome.boot()?, &["invalid [ports].no_such_port"])?;
            assert!(gnome.calls("grdctl").is_empty());
            gnome.set("remote.rdp", json!({"enabled": true, "server": "xrdp"}));
            gnome.ask(&["enabled", "xrdp"]).ok()?;
            Ok(())
        },
    ),
    (
        "the shipped port of GNOME login and how it is reached",
        || {
            let ports = setting(&["ports"]);
            assert_ne!(ports["rdp_gnome"], ports["rdp"]);
            let group = &ports["categories"]["desktop"];
            let members = group["members"].as_array().unwrap();
            let place = members
                .iter()
                .position(|m| m.as_str() == Some("rdp_gnome"))
                .unwrap() as i64;
            let number =
                group["base"].as_integer().unwrap() + group["stride"].as_integer().unwrap() * place;
            assert_eq!(ports["rdp_gnome"].as_integer(), Some(number));
            let within = |path: &[&str], name: &str| {
                setting(path)
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v.as_str() == Some(name))
            };
            assert!(within(&["urls", "non_addressable"], "rdp_gnome"));
            for key in ["rdp", "rdp_gnome"] {
                // The Windows host forwards both, from the tailnet alone.
                assert!(
                    within(&["firewall", "windows", "expose"], key)
                        && within(&["firewall", "windows", "tailnet_only"], key)
                );
            }
            assert_ne!(
                setting(&["firewall", "windows", "tailnet_interface"]).as_str(),
                Some("")
            );
            let route = setting(&["tailscale", "serve", "routes", "rdp_gnome"]);
            assert_eq!(
                (route["proto"].as_str(), route["upstream"].as_str()),
                (Some("tcp"), Some("rdp_gnome"))
            );
            assert_eq!(route["enabled"].as_bool(), Some(false));
            let routes = setting(&["tailscale", "services", "rdp-gnome", "routes"]);
            assert_eq!(routes.as_array().unwrap(), &["rdp_gnome".into()]);
            Ok(())
        },
    ),
    (
        "the shipped settings point at the sign-in and never hold it",
        || {
            let own = setting(&["remote", "gnome"]).as_table().unwrap();
            let say = |key: &str| own[key].as_str().unwrap();
            for (key, value) in [
                ("credentials_file", "/etc/mios/secrets.env"),
                ("port_key", "rdp_gnome"),
                ("wsl_port_key", ""),
                ("username_source", "identity.username"),
                ("display_manager", LOGIN),
                ("console_gdm", "gdm.service"),
            ] {
                assert_eq!(say(key), value, "{key}");
            }
            let name = regex::Regex::new("^[A-Z][A-Z0-9_]*$")?;
            assert!(name.is_match(say("username_key")) && name.is_match(say("password_key")));
            assert!(["password", "username", "user"]
                .iter()
                .all(|key| !own.contains_key(*key)));
            assert!(
                say("state_dir").starts_with("/var/lib/")
                    && say("stamp_file").starts_with("/var/lib/mios/")
            );
            assert_eq!(own["generate_credentials"].as_bool(), Some(true));
            assert!(own["password_bytes"].as_integer() >= Some(16));
            assert_eq!(
                setting(&["remote", "rdp", "allow_wsl_host"]).as_bool(),
                Some(true)
            );
            let transport = setting(&["remote", "transports", "grd-remote-login"]);
            assert_eq!(transport["stamp"].as_str(), Some("remote.gnome.stamp_file"));
            assert_eq!(
                transport["provisioner"].as_str(),
                Some("mios-rdp-gnome.service")
            );
            let secrets =
                ["remote.gnome.username_key", "remote.gnome.password_key"].map(toml::Value::from);
            assert_eq!(transport["secrets"].as_array().unwrap(), &secrets);
            // Guacamole signs in with the same keys, each host's own.
            let guacamole = setting(&["guacamole", "sessions", "gnome"])
                .as_table()
                .unwrap();
            assert_eq!(guacamole["transport_credentials"].as_bool(), Some(true));
            assert_eq!(guacamole["credentials_scope"].as_str(), Some("host"));
            assert!(
                !guacamole.contains_key("username_key") && !guacamole.contains_key("password_key")
            );
            let hidden = setting(&["security", "secret_keys", "keys"])
                .as_array()
                .unwrap();
            assert!(hidden.contains(&own["password_key"]));
            Ok(())
        },
    ),
    (
        "the units wait for the sign-in and are enabled by the image",
        || {
            let unit = text("usr/lib/systemd/system/mios-rdp-gnome.service");
            has(
                unit,
                &[
                    "ExecCondition=/usr/libexec/mios/mios-rdp enabled gnome",
                    "ExecStart=/usr/libexec/mios/mios-rdp gnome",
                    "WantedBy=multi-user.target",
                ],
            )?;
            // It runs on a WSL guest, which systemd counts as a container, and in no other one.
            assert_eq!(
                unit_values(unit, "Unit", "ConditionVirtualization"),
                ["|!container", "|wsl"]
            );
            // At boot the console's display manager is up before the login picks one.
            let after = unit_values(unit, "Unit", "After");
            assert!(
                after
                    .iter()
                    .any(|a| a.split(' ').any(|u| u == "gdm.service")),
                "{after:?}"
            );
            has(
                text("usr/lib/systemd/system/gnome-remote-desktop.service.d/20-mios.conf"),
                &[
                    "ExecCondition=+/usr/libexec/mios/mios-rdp enabled gnome",
                    "After=mios-rdp-gnome.service",
                ],
            )?;
            let preset: Vec<&str> = text("usr/lib/systemd/system-preset/90-mios.preset")
                .lines()
                .collect();
            assert!(preset.contains(&"enable mios-rdp-gnome.service"));
            // Both display managers are started by mios-rdp at boot.
            assert!(
                !preset.contains(&"enable gdm.service")
                    && !preset.contains(&"enable mios-gdm-remote.service")
            );
            has(
                text("automation/58-gnome-remote-desktop.sh"),
                &["systemctl enable mios-rdp-firewall.service mios-rdp-gnome.service"],
            )
        },
    ),
    (
        "the display manager for remote logins takes no screen of this machine",
        || {
            let unit = text("usr/lib/systemd/system/mios-gdm-remote.service");
            assert_eq!(unit_values(unit, "Service", "ExecStart"), ["/usr/bin/gdm"]);
            // Two services cannot have one bus name: gdm.service keeps it.
            assert!(unit_values(unit, "Service", "BusName").is_empty());
            // Without logind's seat records it sees no screen.
            assert_eq!(
                unit_values(unit, "Service", "TemporaryFileSystem"),
                ["/run/systemd/seats:ro"]
            );
            assert_eq!(unit_values(unit, "Unit", "Conflicts"), ["gdm.service"]);
            assert!(unit_values(unit, "Install", "WantedBy").is_empty());
            let set = unit.lines().filter(|l| !l.starts_with(['#', ';']));
            assert!(
                !set.into_iter().any(|l| l.contains("getty@")),
                "it stops the console's own login"
            );
            Ok(())
        },
    ),
    (
        "the GNOME shells of a WSL guest read what mios-rdp writes",
        || {
            let own = setting(&["remote", "gnome", "wsl_session_env"])
                .as_table()
                .unwrap();
            let own: Vec<(&str, &str)> = own
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str().unwrap()))
                .collect();
            let mut wanted = [
                ("LIBGL_ALWAYS_SOFTWARE", "1"),
                ("GALLIUM_DRIVER", "llvmpipe"),
                ("GNOME_SHELL_ARGS", "--no-x11"),
            ];
            wanted.sort_unstable();
            let mut sorted = own.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, wanted);
            let drop_in =
                text("usr/lib/systemd/user/org.gnome.Shell@.service.d/20-mios-remote-login.conf");
            let path = regex::Regex::new(
                r#"GNOME_SESSION_ENV="\$\{MIOS_RDP_GNOME_SESSION_ENV:-([^}]+)\}""#,
            )?;
            let path = &path
                .captures(text("usr/libexec/mios/mios-rdp"))
                .ok_or("no path")?[1];
            assert_eq!(
                unit_values(drop_in, "Service", "EnvironmentFile"),
                [format!("-{path}")]
            );
            // Without braces: an unset variable adds no argument.
            let start = "/usr/bin/gnome-shell --mode=%i $GNOME_SHELL_ARGS";
            assert_eq!(unit_values(drop_in, "Service", "ExecStart"), ["", start]);
            // Where GNOME is installed, its own command line is the same.
            if let Ok(shipped) =
                fs::read_to_string("/usr/lib/systemd/user/org.gnome.Shell@.service")
            {
                assert_eq!(
                    unit_values(&shipped, "Service", "ExecStart"),
                    [start.replace(" $GNOME_SHELL_ARGS", "")]
                );
            }
            let rule = regex::Regex::new(
                r#"(?m)^SUBSYSTEM=="drm".*KERNELS=="vgem".*TAG\+="mutter-device-ignore""#,
            )?;
            assert!(rule.is_match(text("usr/lib/udev/rules.d/62-mios-vgem-mutter.rules")));
            Ok(())
        },
    ),
    (
        "a login's service is enabled the first time it is seen, then left to the operator",
        || {
            let role = Role::new();
            let all = ["preset", "-q is-enabled", "start --no-block"]
                .map(|verb| format!("{verb} mios-rdp-gnome.service"));
            assert_eq!(role.run(true)?.0, all);
            assert!(role.seen());
            assert_eq!(role.run(true)?.0, [""; 0]);
            let role = Role::new();
            assert_eq!(role.run(false)?.0, all[..1]);
            let role = Role::new();
            role.fails("is-enabled");
            assert_eq!(
                role.run(true)?.0,
                all[..2],
                "one that stays disabled is not started"
            );
            has(
                text("usr/libexec/mios/role-apply"),
                &[
                    r#"[[ -z "$ROLE" ]] || _remote_provisioners "$_mios_gen" "${STATE_DIR}/presets" "$START_ON_CHANGE""#,
                ],
            )
        },
    ),
    (
        "a bad name, a failed preset or no mios-gen does not fail the role",
        || {
            let role = Role::new();
            role.units("x; rm -rf /\nfoo.socket\n../evil.service\n");
            assert_eq!(role.run(true)?.0, [""; 0]);
            let role = Role::new();
            role.fails("preset");
            let (calls, said) = role.run(true)?;
            assert_eq!(calls, ["preset mios-rdp-gnome.service"]);
            assert!(!role.seen());
            has(&said, &["preset mios-rdp-gnome.service failed"])?;
            fs::remove_file(role.0.at("bin/mios-gen"))?;
            assert_eq!(role.run(true)?.0, [""; 0]);
            Ok(())
        },
    ),
];
