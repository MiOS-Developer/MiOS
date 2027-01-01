// AI-hint: Tests of mios-rdp's servers: which of xrdp and the native one serves, switching between them, the firewall and who is admitted, the .rdp file, and the settings the bridge and the native server get.
// AI-related: usr/libexec/mios/mios-rdp, src/mios-rdp-server/, src/mios-rs/mios-tests/src/remote_desktop_streaming/stage.rs, usr/share/mios/mios.toml, tests/fixtures/mios-rdp/camlab.sh
use super::stage::*;
use crate::support::*;
use serde_json::{from_str, json, Value};
use std::{
    fs, os::unix::fs::PermissionsExt, path::Path, path::PathBuf, process::Command, thread,
    time::Duration,
};

const RDP: &str = "usr/libexec/mios/mios-rdp";

/// The lines of a file that are no comment.
fn code(path: &str) -> Vec<&'static str> {
    let lines = text(path).lines();
    lines
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .collect()
}
/// A machine with these `[remote.rdp]` settings.
fn with(settings: Value) -> Stage {
    let stage = Stage::machine();
    stage.set("remote.rdp", settings);
    stage
}
/// A machine that has the native server, run by the person running the tests. No name leaves the choice to MiOS.
fn choosing(server: &str, more: Value) -> Stage {
    let mut settings = json!({"enabled": true, "operator_uid": uid()});
    if !server.is_empty() {
        settings["server"] = server.into();
    }
    settings
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    let stage = with(settings);
    stand_in(
        &stage.at("native"),
        "mios-rdp-server",
        "#!/bin/sh\necho x\n",
    );
    fs::create_dir_all(stage.at("state")).unwrap();
    stage
}
/// The names `allowed_users` admits, and what is said of the others.
fn admitted(users: &str) -> Res<(Vec<String>, String)> {
    let stage = Stage::new();
    stage.program("getent", |call, _| {
        match call.args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["passwd", name @ ("mios" | "alice")] => {
                (0, format!("{name}:x:1000:1000::/home/{name}:/bin/bash\n"))
            }
            ["passwd", name @ ("root" | "toor")] => (0, format!("{name}:x:0:0::/root:/bin/bash\n")),
            _ => (2, String::new()),
        }
    });
    let script = r#"set -euo pipefail
log() { printf '%s\n' "$*" >&2; }
eval "$(sed -n '/^admitted_users()/,/^}/p' "$1")"
OP_USER=mios RDP_ALLOWED_USERS="$2"
admitted_users"#;
    let ask = run("bash")
        .args(["-c", script, "t", RDP, users])
        .env("PATH", stage.path());
    let done = ask.done()?;
    assert_eq!(done.code, 0, "{}", done.err);
    Ok((
        done.out.split_whitespace().map(String::from).collect(),
        done.err,
    ))
}
/// What `mios-rdp bridge-config` gives the bridge, and what it said.
fn bridge_config(settings: Value) -> Res<(Value, String)> {
    let stage = with(settings);
    let path = "[ \"$2\" = session-path ] && echo /run/user/1/md-remote HEADLESS-MIOS\n";
    let gen = stand_in(&stage.at(""), "gen", &format!("#!/bin/sh\n{path}"));
    let out = stage.at("vnc");
    fs::create_dir(&out)?;
    let done = stage
        .rdp(&["bridge-config", out.to_str().unwrap()])
        .env("MIOS_GEN", gen)
        .done()?;
    assert_eq!(done.code, 0, "{}", done.err);
    Ok((stage.json("vnc/bridge.json"), done.err))
}
/// wayvnc's rate, and whether it captures without a copy.
fn capture(config: &Value) -> (&str, bool) {
    let args: Vec<&str> = config["wayvnc_argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let rate = args.iter().position(|a| *a == "-f").unwrap();
    (args[rate + 1], args.contains(&"-g"))
}
/// A machine whose systemd refuses every call through the machine transport with `error`, and whose native server listens once the person's own manager started it.
fn refusing(error: &str) -> Stage {
    let stage = choosing("xrdp", json!({"allow_loopback": true}));
    let after = format!("[[ \" $* \" != *' --machine'* ]] || echo '{error}' >&2");
    stage.wrapped("systemctl", "", &after, |call, _| {
        let machine = call.args.iter().any(|a| a.starts_with("--machine"));
        let shows = call.args.first().is_some_and(|a| a == "--user")
            && call.args.iter().any(|a| a == "show");
        match (machine, shows) {
            (true, _) => (5, String::new()),
            (_, true) => (0, "4242\n".into()),
            _ => (0, String::new()),
        }
    });
    // It takes the sign-in of nobody: only the stand-in systemctl runs.
    let after = "[[ $1 == -u && $3 == -- ]] || exit 1\nshift 3\nexec \"$@\"";
    stage.wrapped("runuser", "", after, |_, _| (0, String::new()));
    stage.program("ss", |_, earlier| {
        let up = earlier.iter().any(|c| {
            c.tool == "systemctl" && c.args == ["--user", "start", "mios-rdp-native.service"]
        });
        let line = "LISTEN 0 128 127.0.0.1:8300 *:* users:((\"mios-rdp-server\",pid=4242,fd=15))\n";
        (0, if up { line.into() } else { String::new() })
    });
    // The server's own note of where it listens, for a check of the socket that reads it.
    let note = json!({"state": "listening", "pid": 4242, "mode": "loopback", "listen": "127.0.0.1:8300",
                      "device": "", "addresses": [], "ifindex": null, "authority": false});
    write(&stage.at("binding.json"), &note.to_string());
    let (note, miosd) = (stage.at("binding.json"), miosd_in(&stage.at("real")));
    let (note, miosd) = (note.display(), miosd.display());
    let script = format!("#!/bin/bash\n[[ $3 != listener ]] || set -- \"${{@:1:3}}\" '{note}' \"${{@:5}}\"\nexec '{miosd}' \"$@\"\n");
    stand_in(&stage.at("bin"), "miosd", &script);
    stage
}
/// What `mios-rdp native-config` gives the native server.
fn native_config(stage: &Stage) -> Res<Value> {
    stage
        .rdp(&["native-config", stage.at("").to_str().unwrap()])
        .ok()?;
    Ok(stage.json("native.json"))
}
/// The interface and addresses that mios-rdp picks of these on a WSL guest that shares its Windows host's network, which has `host`.
fn bound(
    settings: &Value,
    interfaces: &[(&str, &[&str])],
    host: &[&'static str],
) -> Result<Value, String> {
    let stage = Stage::new();
    let rows = interfaces.iter().map(|(name, addresses)| {
        let addresses = addresses
            .iter()
            .map(|a| json!({"scope": "global", "local": a}));
        json!({"ifname": name, "addr_info": addresses.collect::<Vec<_>>()})
    });
    stage.says("ip", 0, &Value::from_iter(rows).to_string());
    let host = host.to_vec();
    let windows = stage.program("tailscale.exe", move |call, _| {
        let own = host
            .iter()
            .filter(|a| a.contains(':') == (call.args[1] == "-6"));
        (0, own.map(|a| format!("{a}\n")).collect())
    });
    let ask = miosd("mios-rdp-data").args(["bind", "mirrored", windows.to_str().unwrap(), ""]);
    let done = ask
        .env("PATH", stage.path())
        .input(&settings.to_string())
        .done()
        .unwrap();
    match done.code {
        0 => Ok(from_str(&done.out).unwrap()),
        _ => Err(done.err),
    }
}
/// What a running server is taken for: its own note, the wanted mode, its socket, the addresses it should have now and its process.
fn listening(
    note: &Value,
    wanted: &str,
    socket: &str,
    now: Option<&Value>,
    pid: u32,
) -> Result<String, String> {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.json");
    write(&file, &note.to_string());
    let pid = pid.to_string();
    let done = miosd("mios-rdp-data")
        .args(["listener", file.to_str().unwrap(), wanted, "8300", &pid])
        .env(
            "SOCKETS",
            format!("LISTEN 0 128 {socket} *:* users:((\"mios-rdp-server\",pid=4242,fd=15))"),
        )
        .env("FRESH", now.map(Value::to_string).unwrap_or_default())
        .done()
        .unwrap();
    match done.code {
        0 => Ok(done.out.trim().into()),
        _ => Err(done.err),
    }
}
const TAILNET_NAME: &str = "mios-test.tail.test";
/// A machine in a tailnet whose certificates this test issues.
struct Issuer(Stage);
impl Issuer {
    fn new() -> Issuer {
        let stage = choosing("native", json!({}));
        let settings = json!({"enabled": true, "operator_uid": uid(), "server": "native", "cert_dir": stage.at("certs")});
        stage.set("remote.rdp", settings);
        Issuer(stage)
    }
    /// A certificate for `name` from the authority `ca`, as `ca/id.pem` and `ca/id.key`.
    fn issue(&self, ca: &str, id: &str, name: &str, days: u32) -> Res<[PathBuf; 2]> {
        let dir = self.0.at(ca);
        fs::create_dir_all(&dir)?;
        write(
            &dir.join(format!("{id}.ext")),
            &format!("subjectAltName=DNS:{name}\n"),
        );
        let new = "-newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes";
        let mut steps = vec![
            format!("req {new} -subj /CN={name} -keyout {id}.key -out {id}.csr"),
            format!("x509 -req -in {id}.csr -CA ca.pem -CAkey ca.key -days {days} -extfile {id}.ext -out {id}.pem"),
        ];
        if !dir.join("ca.pem").exists() {
            steps.insert(
                0,
                format!("req -x509 {new} -days 400 -subj /CN=Test-{ca} -keyout ca.key -out ca.pem"),
            );
        }
        for step in steps {
            run("openssl").args(step.split(' ')).dir(&dir).ok()?;
        }
        Ok([dir.join(format!("{id}.pem")), dir.join(format!("{id}.key"))])
    }
    /// What the tailnet gives when asked for a certificate, and the names it issues any for.
    fn gives(&self, [cert, key]: &[PathBuf; 2], names: &[&str]) {
        let own = json!({"Self": {"DNSName": format!("{TAILNET_NAME}.")}, "CertDomains": names});
        let parts = [cert.clone(), self.0.at("ca/ca.pem"), key.clone()];
        let pair = parts.map(|part| fs::read_to_string(part).unwrap()).concat();
        self.0
            .program("tailscale", move |call, _| match call.args[0].as_str() {
                "status" => (0, format!("{own}\n")),
                _ => (0, pair.clone()),
            });
    }
    fn renew(&self) -> Res<Done> {
        let trusted = self.0.at("ca/ca.pem");
        self.0
            .rdp(&["cert-renew"])
            .env("SSL_CERT_FILE", trusted)
            .done()
    }
    fn asked(&self) -> Vec<Vec<String>> {
        let calls = self.0.calls("tailscale").into_iter();
        calls.filter(|args| args[0] == "cert").collect()
    }
    fn installed(&self) -> [String; 2] {
        ["certs/cert.pem", "certs/key.pem"].map(|file| self.0.text(file))
    }
    fn put(&self, pair: &[PathBuf; 2]) -> Check {
        fs::create_dir_all(self.0.at("certs"))?;
        for (from, to) in pair.iter().zip(["certs/cert.pem", "certs/key.pem"]) {
            fs::copy(from, self.0.at(to))?;
        }
        Ok(())
    }
    /// The files next to the pair, which must be none.
    fn tidy(&self) {
        assert_eq!(fs::read_dir(self.0.at("certs")).unwrap().count(), 2);
    }
}
const ROOT_ONLY: &str = "switching the RDP server needs root";

/// Whether a build of the native server is the one its receipt describes.
fn receipt(dir: &Path) -> Check {
    let read = |name: &str| fs::read(dir.join(name)).map_err(|_| format!("missing {name}"));
    let told: Value = serde_json::from_slice(&read("build.json")?)?;
    assert_eq!(told["self_test"], json!({"openh264": true, "egl": true}));
    assert!(
        told["features"]
            .as_array()
            .unwrap()
            .contains(&json!("nscodec")),
        "{told}"
    );
    for name in ["mios-rdp-server", "mios-rdp-priv"] {
        read(name)?;
        let sum = run("sha256sum").args([dir.join(name)]).ok()?;
        if told["binaries"][name].as_str() != sum.split_whitespace().next() {
            return Err(format!("{name} is not the one of the receipt").into());
        }
    }
    Ok(())
}
const LAB: &str = "tests/fixtures/mios-rdp/camlab.sh";
const LAB_GUARD: &str = r#"[[ $R == /run/user/$(id -u)/mios-nested-desktop-* && -d $R ]] || { echo "not a nested runtime: $R" >&2; exit 2; }"#;

pub const CASES: &[Case] = &[
    ("only the tailnet's zone gets the RDP service", || {
        let zones = [
            ("public", zone(&[], &["ssh"], &[])),
            ("FedoraServer", zone(&[], &["ssh"], &[])),
        ];
        let (left, said) = Firewall::new(&zones, true).after(&with(json!({"enabled": true})))?;
        assert_eq!(left.services["mios-rdp"], ["8300/tcp"]);
        assert_eq!(
            left.zone("FedoraServer"),
            &zone(&[], &["ssh", "mios-rdp"], &[])
        );
        assert_eq!(left.zone("public"), &zone(&[], &["ssh"], &[]));
        has(&said, &["open on: zone FedoraServer"])
    }),
    (
        "openings of earlier versions go from every zone, others stay",
        || {
            let rich = "rule family=\"ipv4\" source address=\"100.64.0.0/10\" service name=\"mios-rdp\" accept";
            let old = [
                "3389/tcp",
                "3390/tcp",
                "5900-5999/tcp",
                "22/tcp",
                "8080/tcp",
                "8300/tcp",
            ];
            let mut firewall = Firewall::new(
                &[
                    ("public", zone(&old, &["ssh", "mios-rdp"], &[rich])),
                    (
                        "FedoraServer",
                        zone(&["3389/tcp", "5900-5999/tcp"], &["mios-rdp"], &[]),
                    ),
                    ("trusted", zone(&["3390/tcp"], &[], &[])),
                ],
                true,
            );
            firewall
                .services
                .insert("mios-rdp".into(), vec!["3389/tcp".into()]);
            let (left, said) = firewall.after(&with(json!({"enabled": true})))?;
            assert_eq!(left.services["mios-rdp"], ["8300/tcp"]);
            assert_eq!(
                left.zone("public"),
                &zone(&["22/tcp", "8080/tcp"], &["ssh"], &[])
            );
            assert_eq!(left.zone("FedoraServer"), &zone(&[], &["mios-rdp"], &[]));
            assert_eq!(left.zone("trusted"), &Zone::default());
            has(&said, &["removed stale 3389/tcp from zone public"])
        },
    ),
    ("RDP that is off is closed everywhere", || {
        let zones = [
            ("public", Zone::default()),
            ("FedoraServer", zone(&[], &["mios-rdp"], &[])),
        ];
        let (left, said) = Firewall::new(&zones, true).after(&with(json!({"enabled": false})))?;
        assert_eq!(left.zone("FedoraServer"), &Zone::default());
        has(&said, &["closed everywhere"])
    }),
    (
        "the operator and the listed accounts are admitted, never root",
        || {
            assert_eq!(admitted("")?.0, ["mios"]);
            assert_eq!(admitted("alice mios")?.0, ["alice", "mios"]);
            // With no valid name left the operator is admitted, neither nobody nor everybody.
            let (names, said) = admitted("root toor ghost 'x;rm' Alice")?;
            assert_eq!(names, ["mios"]);
            has(
                &said,
                &["root is never admitted", "'ghost' is not an account"],
            )?;
            has(
                text(RDP),
                &[
                    "AlwaysGroupCheck=true",
                    "TerminalServerUsers=${ALLOWED_GROUP}",
                    "admitted: ${ADMITTED}",
                ],
            )
        },
    ),
    ("nothing else opens a remote desktop port", || {
        let setup = code("usr/libexec/mios-grd-setup").join("\n");
        has(&setup, &["set-tls-key", "remote.rdp enabled"])?;
        lacks(&setup, &["firewall-cmd"])?;
        lacks(
            &code("automation/45-firewall.sh").join("\n"),
            &["firewall-cmd", "mios-firewall-init"],
        )?;
        let preset = code("usr/lib/systemd/system-preset/90-mios.preset");
        assert!(preset.contains(&"disable mios-grd-setup.service"));
        assert!(!preset.contains(&"enable mios-grd-setup.service"));
        let wants = unit_values(
            text("usr/lib/systemd/system/mios-firstboot.target"),
            "Unit",
            "Wants",
        );
        assert!(!wants.is_empty());
        lacks(&wants.join(" "), &["mios-grd-setup"])
    }),
    ("the shipped [remote.rdp] settings", || {
        let own = |key: &str| setting(&["remote", "rdp", key]);
        assert!(own("allowed_users").as_array().unwrap().is_empty());
        assert_eq!(own("allowed_group").as_str(), Some(""));
        let mut stale: Vec<_> = own("stale_ports")
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str())
            .collect();
        stale.sort_unstable();
        assert_eq!(stale, ["3389/tcp", "3390/tcp", "5900-5999/tcp"]);
        for (key, value) in [
            ("virtual_attach", "below-center"),
            ("wayvnc_binary", "auto"),
            ("render_cursor", "auto"),
            ("refresh_pacing", "adaptive"),
            ("native_binary", "auto"),
            ("server", "native"),
        ] {
            assert_eq!(own(key).as_str(), Some(value), "{key}");
        }
        assert_eq!(
            (own("target_hz").as_integer(), own("min_hz").as_integer()),
            (Some(90), Some(30))
        );
        assert_eq!(
            (
                own("output_scale").as_bool(),
                own("capture_dmabuf").as_bool()
            ),
            (Some(true), Some(true))
        );
        assert!(own("stats_seconds").as_integer() > Some(0));
        let all = setting(&["remote", "rdp"]).as_table().unwrap();
        for old in ["virtual_position", "far_gap_px", "max_fps"] {
            assert!(!all.contains_key(old), "{old} is back");
        }
        has(
            text("src/mios-rs/mios-runtime/src/port/mios_rdp_data.rs"),
            &["\"server\": \"native\", \"native_binary\": \"auto\""],
        )
    }),
    (
        "the native server encodes with openh264, over TCP only",
        || {
            let native = setting(&["remote", "rdp", "native"]);
            assert_eq!(native["encoder"].as_str(), Some("openh264"));
            assert_ne!(
                native.get("udp_transport").and_then(|v| v.as_bool()),
                Some(true)
            );
            Ok(())
        },
    ),
    (
        "RDP signs in with a password, for people in its group",
        || {
            let path = "usr/lib/pam.d/mios-rdp";
            assert_eq!(mode(&repo().join(path)), 0o644);
            has(text(path), PAM)
        },
    ),
    ("the units of the native server", || {
        let native = "usr/lib/systemd/user/mios-rdp-native.service";
        has(
            text(native),
            &[
                "RestartMode=direct",
                "StartLimitBurst=5",
                "OnFailure=mios-rdp-native-failed.service",
                "ExecCondition=/usr/libexec/mios/mios-rdp enabled native",
            ],
        )?;
        let vnc = text("usr/lib/systemd/user/mios-rdp-vnc.service");
        has(
            vnc,
            &["ExecCondition=/usr/libexec/mios/mios-rdp enabled xrdp"],
        )?;
        let filter = "~process_vm_readv process_vm_writev";
        let helper = text("usr/lib/systemd/system/mios-rdp-priv@.service");
        has(helper, &["CAP_SYS_PTRACE", filter])?;
        let helper = setting(&["units", "mios-rdp-priv@.service", "Service"]);
        has(
            &helper["CapabilityBoundingSet"].to_string(),
            &["CAP_SYS_PTRACE"],
        )?;
        has(&helper["SystemCallFilter"].to_string(), &[filter])?;
        assert!(
            setting(&["packages", "rdp-server-build", "pkgs"])
                .as_array()
                .unwrap()
                .len()
                >= 5
        );
        Ok(())
    }),
    (
        "a build of the native server that differs from its receipt is refused",
        || {
            let dir = tempfile::tempdir()?;
            let mut sums = json!({});
            for name in ["mios-rdp-server", "mios-rdp-priv"] {
                fs::write(dir.path().join(name), name)?;
                let sum = run("sha256sum").args([dir.path().join(name)]).ok()?;
                sums[name] = sum.split_whitespace().next().into();
            }
            has(
                &receipt(dir.path()).unwrap_err().to_string(),
                &["missing build.json"],
            )?;
            let told = json!({"self_test": {"openh264": true, "egl": true}, "features": ["nscodec"], "binaries": sums});
            fs::write(dir.path().join("build.json"), told.to_string())?;
            receipt(dir.path())?;
            fs::write(dir.path().join("mios-rdp-server"), "tampered")?;
            has(
                &receipt(dir.path()).unwrap_err().to_string(),
                &["mios-rdp-server is not the one"],
            )
        },
    ),
    ("which server serves", || {
        let (own, crashed, bare) = (("own", true), ("crashed", true), ("bare", false));
        for (server, over, state, ask, code, out) in [
            ("", "", own, &["backend"][..], 0, "native"),
            ("", "", own, &["enabled", "xrdp"], 1, ""),
            ("", "", own, &["enabled", "native"], 0, ""),
            ("native", "", own, &["enabled", "native"], 0, ""),
            ("native", "", own, &["enabled", "xrdp"], 1, ""),
            ("native", "", own, &["enabled"], 0, ""),
            ("xrdp", "", own, &["enabled"], 0, ""),
            ("xrdp", "native", own, &["backend"], 0, "native"),
            ("native", "xrdp", own, &["backend"], 0, "xrdp"),
            ("xrdp", "bogus", own, &["backend"], 0, "xrdp"),
            // Neither a missing program nor a crash loop brings back a listener nobody chose.
            ("native", "", bare, &["backend"], 0, "native"),
            ("native", "", bare, &["enabled", "xrdp"], 1, ""),
            ("native", "", bare, &["enabled", "native"], 1, ""),
            ("native", "", crashed, &["backend"], 0, "native"),
            ("native", "", crashed, &["enabled", "xrdp"], 1, ""),
        ] {
            let stage = choosing(server, json!({}));
            if !over.is_empty() {
                write(&stage.at("state/server-override"), &format!("{over}\n"));
            }
            if state == crashed {
                write(&stage.at("state/fallback"), "crash loop\n");
            }
            if !state.1 {
                fs::remove_file(stage.at("native/mios-rdp-server"))?;
            }
            let done = stage.rdp(ask).done()?;
            assert_eq!(
                (done.code, done.out.trim()),
                (code, out),
                "{server} {over} {state:?} {ask:?}: {}",
                done.err
            );
        }
        let done = choosing("wayvnc", json!({})).rdp(&["backend"]).done()?;
        assert_eq!(done.out.trim(), "native");
        has(&done.err, &["invalid [remote.rdp].server"])
    }),
    (
        "every boot puts the admitted people into the sign-in group",
        || {
            for on in [true, false] {
                let stage = choosing("native", json!({"enabled": on}));
                stage.says("firewall-cmd", 1, ""); // the group must not depend on a running firewall
                stage.rdp(&["access"]).ok()?;
                let set =
                    stage
                        .calls("gpasswd")
                        .contains(&vec!["-M".into(), me(), "mios-rdp".into()]);
                assert_eq!((set, stage.calls("groupadd").is_empty() && !set), (on, !on));
            }
            Ok(())
        },
    ),
    (
        "a trusted certificate is installed once, and again before it ends",
        || {
            if !installed("openssl") {
                return skip("openssl is not installed");
            }
            let tailnet = Issuer::new();
            let short = tailnet.issue("ca", "short", TAILNET_NAME, 10)?;
            let long = tailnet.issue("ca", "long", TAILNET_NAME, 90)?;
            tailnet.gives(&long, &[TAILNET_NAME]);
            let renewed = || -> Check {
                let done = tailnet.renew()?;
                assert_eq!(done.code, 0, "{}", done.err);
                assert_eq!(tailnet.installed()[1], fs::read_to_string(&long[1])?);
                Ok(())
            };
            renewed()?;
            let ask = format!("cert --min-validity 720h --cert-file - --key-file - {TAILNET_NAME}");
            assert_eq!(tailnet.asked(), [ask.split(' ').collect::<Vec<_>>()]);
            assert_eq!(
                tailnet.installed()[0].matches("BEGIN CERTIFICATE").count(),
                2,
                "the chain stays"
            );
            assert_eq!(mode(&tailnet.0.at("certs/key.pem")), 0o600);
            tailnet.tidy();
            renewed()?;
            assert_eq!(
                tailnet.asked().len(),
                1,
                "a good one is not asked for again"
            );
            tailnet.put(&short)?;
            renewed()?;
            assert_eq!(tailnet.asked().len(), 2, "one that ends within 30 days is");
            Ok(())
        },
    ),
    (
        "a certificate that is not good enough does not replace the current one",
        || {
            if !installed("openssl") {
                return skip("openssl is not installed");
            }
            let tailnet = Issuer::new();
            let current = tailnet.issue("ca", "good", TAILNET_NAME, 10)?;
            let stranger = tailnet.issue("ca", "stranger", TAILNET_NAME, 90)?;
            let mixed = tailnet.issue("ca", "mixed", TAILNET_NAME, 90)?;
            tailnet.put(&current)?;
            let before = tailnet.installed();
            for (why, answer) in [
                (
                    "an unknown authority",
                    tailnet.issue("other-ca", "unknown", TAILNET_NAME, 90)?,
                ),
                (
                    "ends too soon",
                    tailnet.issue("ca", "soon", TAILNET_NAME, 20)?,
                ),
                (
                    "another machine",
                    tailnet.issue("ca", "other", "other.tail.test", 90)?,
                ),
                ("another key", [mixed[0].clone(), stranger[1].clone()]),
            ] {
                tailnet.gives(&answer, &[TAILNET_NAME]);
                let done = tailnet.renew()?;
                assert_eq!(done.code, 1, "{why}: {}", done.err);
                has(&done.err, &["keeping the current one"])?;
                lacks(&(done.out + &done.err), &["PRIVATE KEY"])?;
                assert_eq!(tailnet.installed(), before, "{why}");
                tailnet.tidy();
            }
            // A tailnet that issues none, a machine that wants none, and no tailnet: nothing to do.
            let asked = tailnet.asked().len();
            tailnet.gives(&current, &[]);
            assert_eq!(tailnet.renew()?.code, 0);
            let dir = tailnet.0.at("certs");
            tailnet.gives(&current, &[TAILNET_NAME]);
            tailnet.0.set(
                "remote.rdp",
                json!({"enabled": true, "cert_dir": dir, "cert_tailnet": false}),
            );
            assert_eq!(tailnet.renew()?.code, 0);
            tailnet
                .0
                .set("remote.rdp", json!({"enabled": true, "cert_dir": dir}));
            tailnet.0.says("tailscale", 1, "");
            assert_eq!(tailnet.renew()?.code, 0);
            assert_eq!(tailnet.asked().len(), asked);
            Ok(())
        },
    ),
    (
        "the .rdp file has this machine's tailnet name, or its own",
        || {
            let stage = choosing("native", json!({"redirect": {"usb": true}}));
            let file = stage.rdp(&["rdp-file"]).ok()?;
            has(
                &file,
                &[
                    "full address:s:mios-test.local:8300",
                    "usbdevicestoredirect:s:*",
                ],
            )?;
            let stage = choosing("native", json!({}));
            stage.says(
                "tailscale",
                0,
                "{\"Self\": {\"DNSName\": \"mios-test.tail.test.\"}}\n",
            );
            let file = stage.rdp(&["rdp-file"]).ok()?;
            has(&file, &["full address:s:mios-test.tail.test:8300"])?;
            lacks(&file, &["usbdevicestoredirect"])
        },
    ),
    (
        "the .rdp file for a phone is asked for and changes the size only",
        || {
            let stage = choosing("native", json!({}));
            let plain = stage.rdp(&["rdp-file"]).ok()?;
            has(&plain, &["dynamic resolution:i:1"])?;
            lacks(&plain, &["desktopwidth:"])?;
            let fixed = plain.replace("dynamic resolution:i:1", "dynamic resolution:i:0");
            let phone = stage.rdp(&["rdp-file", "--mobile"]).ok()?;
            assert_eq!(
                phone,
                fixed + "screen mode id:i:1\ndesktopwidth:i:720\ndesktopheight:i:1280\n"
            );
            for wrong in [
                &["rdp-file", "--unknown"][..],
                &["rdp-file", "--mobile", "extra"],
            ] {
                let done = stage.rdp(wrong).done()?;
                assert_eq!((done.code, done.out.as_str()), (2, ""));
                has(&done.err, &["rdp-file [--mobile]"])?;
            }
            Ok(())
        },
    ),
    ("the native server's settings", || {
        let stage = choosing("native", json!({}));
        let own = native_config(&stage)?;
        for (key, value) in [
            ("listen", "[::]:8300"),
            ("tls_source", "priv"),
            ("auth", "priv"),
            ("priv_socket", "/run/mios-rdp-priv.sock"),
            ("bind_device", "tailscale0"),
        ] {
            assert_eq!(own[key], value, "{key}");
        }
        assert_eq!(
            (&own["bind_addresses"], &own["bind_authority"]),
            (&json!(["100.64.1.1"]), &json!(true))
        );
        assert!(own["stats_path"].as_str().unwrap().ends_with("/stats.json"));
        assert!(own["display_service"]
            .as_array()
            .unwrap()
            .contains(&json!("--display-service")));
        assert_eq!(mode(&stage.at("native.json")), 0o600);
        for part in ["native", "redirect", "naming"] {
            assert!(own[part].is_object(), "{part}");
        }
        Ok(())
    }),
    (
        "the native server listens on this machine or the LAN only when asked to",
        || {
            for (wish, listen) in [
                ("allow_loopback", "127.0.0.1:8300"),
                ("allow_lan", "[::]:8300"),
            ] {
                let own = native_config(&choosing("native", json!({wish: true})))?;
                assert_eq!(
                    (&own["listen"], &own["bind_device"]),
                    (&json!(listen), &json!("")),
                    "{wish}"
                );
                assert_eq!(
                    (&own["bind_addresses"], &own["bind_authority"]),
                    (&json!([]), &json!(false))
                );
            }
            Ok(())
        },
    ),
    (
        "a WSL guest behind its host gets no native listener",
        || {
            let stage = Stage::machine();
            stage.set("remote.rdp", json!({"enabled": true}));
            stage.virt("wsl", "nat");
            stage.says(
                "ip",
                0,
                "default via 172.25.112.1 dev eth0 proto kernel onlink\n",
            );
            stage
                .rdp(&["native-config", stage.at("").to_str().unwrap()])
                .refused("refusing native listener")?;
            assert!(!stage.at("native.json").exists());
            Ok(())
        },
    ),
    (
        "the native listener follows the tailnet address of the Windows host",
        || {
            let mut own = json!({
                "tailscale_cidrs": ["100.64.0.0/10", "fd7a:115c:a1e0::/48"], "lan_cidrs": [], "allow_tailscale": true,
                "allow_lan": false, "allow_wsl_host": true, "tailscale_interface": "tailscale0",
            });
            let (first, second, six) = ("100.125.31.103", "100.125.31.104", "fd7a:115c:a1e0::2");
            for (interface, addresses) in [
                ("eth2", &[first][..]),
                ("eth3", &[first]),
                ("eth3", &[second]),
                ("eth3", &[second, six]),
            ] {
                let picked = bound(&own, &[(interface, addresses)], addresses)?;
                assert_eq!(picked, json!({"device": interface, "addresses": addresses}));
            }
            for (interfaces, host) in [
                (&[("eth2", &["192.168.2.17"][..])][..], &[first][..]),
                (&[("eth2", &[first]), ("eth3", &[first])], &[first]),
                (&[("eth2", &[first])], &[]),
            ] {
                has(
                    &bound(&own, interfaces, host).unwrap_err(),
                    &["RDP local bind unavailable: ValueError"],
                )?;
            }
            own["allow_lan"] = true.into();
            own["lan_cidrs"] = json!(["192.168.2.0/24"]);
            let both = bound(
                &own,
                &[("eth2", &[first]), ("eth0", &["192.168.2.17"])],
                &[first],
            )?;
            assert_eq!(
                both,
                json!({"device": null, "addresses": [first, "192.168.2.17"]})
            );
            Ok(())
        },
    ),
    (
        "a listener counts only when its socket is what it says and what is wanted",
        || {
            let index: u32 = fs::read_to_string("/sys/class/net/lo/ifindex")?
                .trim()
                .parse()?;
            let (address, pid) = (
                json!({"device": "lo", "addresses": ["100.125.31.103"]}),
                4242,
            );
            let note = |more: Value| {
                let mut note = json!({"state": "listening", "pid": pid, "mode": "restricted", "listen": "[::]:8300",
                                  "device": "lo", "addresses": ["100.125.31.103"], "ifindex": index, "authority": true});
                note.as_object_mut()
                    .unwrap()
                    .extend(more.as_object().unwrap().clone());
                note
            };
            let open = json!({"device": "", "addresses": [], "ifindex": null, "authority": false, "mode": "lan"});
            let (tailnet, lan) = (note(json!({})), note(open.clone()));
            let mut own = open;
            own["mode"] = "loopback".into();
            own["listen"] = "127.0.0.1:8300".into();
            let own = note(own);
            let more =
                json!({"device": "lo", "addresses": ["100.125.31.103", "fd7a:115c:a1e0::1"]});
            let other = json!({"device": "eth9", "addresses": ["100.125.31.103"]});
            let now = Some(&address);
            for (note, wanted, socket, now, pid, told) in [
                (
                    &tailnet,
                    "restricted",
                    "*%lo:8300",
                    now,
                    pid,
                    "native-authoritative",
                ),
                (
                    &own,
                    "loopback",
                    "127.0.0.1:8300",
                    None,
                    pid,
                    "native-loopback (explicit)",
                ),
                (
                    &lan,
                    "lan",
                    "*:8300",
                    None,
                    pid,
                    "native-LAN (explicit wildcard, source CIDR policy)",
                ),
                (&tailnet, "lan", "*%lo:8300", now, pid, ""),
                (&tailnet, "restricted", "*:8300", now, pid, ""),
                (&tailnet, "restricted", "*%eth3:8300", now, pid, ""),
                (&tailnet, "restricted", "*%lo:8300", Some(&more), pid, ""),
                (&tailnet, "restricted", "*%lo:8300", Some(&other), pid, ""),
                (&tailnet, "restricted", "*%lo:8300", now, 999, ""),
                (&own, "loopback", "*:8300", None, pid, ""),
                (&lan, "lan", "*%lo:8300", None, pid, ""),
            ] {
                match listening(note, wanted, socket, now, pid) {
                    Ok(said) => assert_eq!(said, told, "{wanted} {socket} {pid}"),
                    Err(why) => {
                        assert_eq!(told, "", "{wanted} {socket}: {why}");
                        has(&why, &["RDP local bind unavailable: ValueError"])?;
                    }
                }
            }
            Ok(())
        },
    ),
    (
        "the native server closes rather than listen where it may not",
        || {
            has(
                text("src/mios-rdp-server/crates/mios-rdp-server/src/main.rs"),
                &[
                    "SO_BINDTOIFINDEX",
                    "device_addresses(name)",
                    "addresses_match(&cfg.bind_addresses",
                    "local_address_allowed(&cfg, a.ip())",
                    "resolve_authority",
                    "next_authority",
                    "authority_rx.changed()",
                    "binding_lost = true",
                ],
            )?;
            has(
                text(RDP),
                &[
                    "while ! _native_json",
                    "native WSL NAT unsupported; no listener",
                    "old xrdp listener stays stopped",
                    "stale-native (actual binding unverified or desired mode differs)",
                    "_native_binding_status",
                    "deadline=$((SECONDS+50))",
                ],
            )?;
            has(
                text("src/mios-rdp-server/crates/mios-rdp-priv/src/main.rs"),
                &["DENY automatic fallback disabled"],
            )
        },
    ),
    ("a setting is data, whatever it looks like", || {
        let stage = Stage::machine();
        let out = stage.at("");
        let trap = stage.at("must-not-exist");
        let value = format!("$(touch {}); \"quoted\"\nsecond line", trap.display());
        let ask = ["native-config", out.to_str().unwrap()];
        stage.set(
            "remote.rdp",
            json!({"enabled": true, "operator_uid": uid(), "output": "bad\0value"}),
        );
        stage
            .rdp(&ask)
            .refused("invalid RDP configuration fields")?;
        assert!(!stage.at("native.json").exists());
        stage.set(
            "remote.rdp",
            json!({"enabled": true, "operator_uid": uid(), "output": value}),
        );
        stage.rdp(&ask).ok()?;
        assert_eq!(stage.json("native.json")["output"], value);
        assert!(!trap.exists());
        Ok(())
    }),
    (
        "a switch whose helper does not start changes nothing",
        || {
            if uid() != 0 {
                return skip(ROOT_ONLY);
            }
            let stage = choosing("xrdp", json!({}));
            stage.says("systemctl", 1, "");
            stage
                .rdp(&["switch", "native"])
                .refused("current server preserved")?;
            assert_eq!(
                stage.calls("systemctl"),
                [["start", "mios-rdp-priv.socket"]]
            );
            assert!(!stage.at("state/server-override").exists());
            Ok(())
        },
    ),
    (
        "a native server that does not start leaves no other listener",
        || {
            if uid() != 0 {
                return skip(ROOT_ONLY);
            }
            let stage = choosing("xrdp", json!({}));
            stage.program("systemctl", |call, _| {
                let native = ["start", "mios-rdp-native.service"]
                    .iter()
                    .all(|w| call.args.iter().any(|a| a == w));
                (native.into(), String::new())
            });
            stage
                .rdp(&["switch", "native"])
                .refused("old xrdp listener stays stopped")?;
            assert_eq!(stage.text("state/server-override").trim(), "native");
            let calls: Vec<String> = stage
                .calls("systemctl")
                .iter()
                .map(|c| c.join(" "))
                .collect();
            lacks(
                &calls.join("\n"),
                &["start xrdp-sesman.service xrdp.service"],
            )
        },
    ),
    (
        "a switch goes on through the person's own bus when the machine transport breaks",
        || {
            if uid() != 0 {
                return skip(ROOT_ONLY);
            }
            for error in [
                "Remote peer disconnected",
                "Transport endpoint is not connected",
                "Connection reset by peer",
            ] {
                let stage = refusing(error);
                let done = stage.rdp(&["switch", "native"]).done()?;
                assert_eq!(done.code, 0, "{error}: {}", done.err);
                has(&done.err, &["RDP server is now native"])?;
                let calls = stage.calls("systemctl");
                assert!(
                    calls.iter().flatten().any(|a| a.starts_with("--machine=")),
                    "{calls:?}"
                );
                assert!(
                    calls
                        .iter()
                        .any(|a| *a == ["--user", "start", "mios-rdp-native.service"]),
                    "{calls:?}"
                );
                let routed = stage.calls("runuser");
                assert!(!routed.is_empty());
                let bus = format!("XDG_RUNTIME_DIR=/run/user/{0} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{0}/bus", uid());
                for call in routed {
                    assert!(
                        call[0] == "-u" && bus.split(' ').all(|v| call.iter().any(|a| a == v)),
                        "{call:?}"
                    );
                }
                assert_eq!(stage.text("state/server-override").trim(), "native");
            }
            Ok(())
        },
    ),
    ("a unit that really fails is not tried another way", || {
        if uid() != 0 {
            return skip(ROOT_ONLY);
        }
        for error in [
            "Unit mios-rdp-native.service not found",
            "Access denied",
            "Job for mios-rdp-native.service failed",
        ] {
            let stage = refusing(error);
            let said = stage.rdp(&["switch", "native"]).refused(error)?;
            has(&said, &["old xrdp listener stays stopped"])?;
            assert_eq!(stage.text("state/server-override").trim(), "native");
            let calls = stage.calls("systemctl");
            let past = |a: &Vec<String>| {
                a[0] == "--user" && !a.iter().any(|x| x.starts_with("--machine="))
            };
            assert!(!calls.iter().any(past), "{calls:?}");
            assert!(stage.calls("runuser").is_empty());
        }
        Ok(())
    }),
    ("the rate and the capture that wayvnc gets", || {
        for (settings, rate, copyless) in [
            (json!({}), "90", true),
            (json!({"target_hz": 120}), "120", true),
            (json!({"max_fps": 45}), "45", true), // the old name of it
            (json!({"target_hz": 90, "max_fps": 30}), "90", true),
            (json!({"capture_dmabuf": false}), "90", false),
            (json!({"target_hz": "fast"}), "90", true),
            (json!({"refresh_pacing": "fixed", "min_hz": 45}), "90", true),
        ] {
            let (config, said) = bridge_config(settings.clone())?;
            assert_eq!(capture(&config), (rate, copyless), "{settings}");
            assert_eq!(config["target_hz"].to_string(), rate, "{settings}");
            let bad = settings["target_hz"] == "fast";
            assert_eq!(
                said.contains("invalid [remote.rdp].target_hz"),
                bad,
                "{said}"
            );
            let own = |key: &str, or: Value| settings.get(key).cloned().unwrap_or(or);
            assert_eq!(
                config["refresh_pacing"],
                own("refresh_pacing", json!("adaptive"))
            );
            assert_eq!(config["min_hz"], own("min_hz", json!(30)));
        }
        Ok(())
    }),
    (
        "a connection gets the person's own desktop, with none of this machine's input or sound",
        || {
            // "virtual" is the old name of it.
            for settings in [json!({}), json!({"mode": "virtual"})] {
                let own = bridge_config(settings)?.0;
                for (key, value) in [
                    ("own_desktop", json!(true)),
                    ("mode", json!("virtual")),
                    ("virtual_output", json!("HEADLESS-MIOS")),
                    ("virtual_attach", json!("0x0")),
                    ("keep_virtual_output", json!(true)),
                ] {
                    assert_eq!(own[key], value, "{key}");
                }
                assert_eq!(
                    (&own["redirect"]["touch"], &own["redirect"]["pen"]),
                    (&json!(false), &json!(false))
                );
                assert_eq!(
                    own["native"]["audio_server"],
                    "unix:/run/user/1/md-remote/pulse/native"
                );
            }
            Ok(())
        },
    ),
    ("a shared screen gets no display of its own", || {
        let own = bridge_config(json!({"mode": "mirror"}))?.0;
        assert_eq!(
            (own.get("own_desktop"), &own["mode"]),
            (None, &json!("mirror"))
        );
        Ok(())
    }),
    (
        "the camera lab refuses all but a live nested session",
        || {
            for args in [&[][..], &["env"]] {
                let done = run("bash").args([LAB]).args(args).done()?;
                assert_eq!(done.code, 2);
                has(&done.err, &["Usage: camlab.sh up R"])?;
            }
            let scratch = tempfile::tempdir()?;
            let user = format!("/run/user/{}", uid());
            for runtime in [
                scratch.path().to_str().unwrap(),
                &user,
                &format!("{user}/mios-nested-desktop-0-absent"),
            ] {
                let done = run("bash").args([LAB, "env", runtime, "true"]).done()?;
                assert_eq!(done.code, 2, "{runtime}: {}{}", done.out, done.err);
                has(&done.err, &["not a nested runtime"])?;
            }
            assert_eq!(
                fs::read_dir(scratch.path())?.count(),
                0,
                "a refused runtime gets no lab state"
            );
            // Without its guard it takes any folder.
            let open = stand_in(
                &scratch.path().join("open"),
                "camlab.sh",
                &text(LAB).replace(LAB_GUARD, ":"),
            );
            run("bash")
                .args([
                    open.as_os_str(),
                    "env".as_ref(),
                    scratch.path().as_os_str(),
                    "true".as_ref(),
                ])
                .ok()?;
            Ok(())
        },
    ),
    (
        "the camera lab has its own environment and no hardware",
        || {
            let lab = text(LAB);
            assert!(fs::metadata(repo().join(LAB))?.permissions().mode() & 0o111 != 0);
            assert_eq!(lab.matches(LAB_GUARD).count(), 1);
            has(
                lab,
                &[
                    "set -euo pipefail",
                    "LAB=(env -i \"HOME=$state/home\"",
                    "\"XDG_RUNTIME_DIR=$R\"",
                    "\"PIPEWIRE_RUNTIME_DIR=$R\"",
                    "\"DBUS_SESSION_BUS_ADDRESS=unix:path=$R/camlab-bus\"",
                ],
            )?;
            for monitor in ["alsa", "alsa-midi", "bluez", "v4l2", "libcamera"] {
                has(lab, &[&format!("monitor.{monitor} = disabled")])?;
            }
            Ok(())
        },
    ),
];
pub const PAM: &[&str] = &[
    "auth       include      password-auth",
    "account    required     pam_succeed_if.so user ingroup mios-rdp",
    "account    required     pam_succeed_if.so uid >= 1000 quiet",
];

/// The built native server: MIOS_RDP_SERVER_BIN, or the one of an image build in this checkout.
pub fn built() -> PathBuf {
    let own = std::env::var_os("MIOS_RDP_SERVER_BIN").map(PathBuf::from);
    own.unwrap_or_else(|| repo().join("usr/libexec/mios/rdp-native/mios-rdp-server"))
}
const BUILT: &[Case] = &[
    ("it is the one of its receipt", || {
        receipt(built().parent().unwrap())
    }),
    ("its own checks pass", || {
        let told: Value = from_str(&run(built()).args(["--self-test"]).limit(30).ok()?)?;
        for part in ["openh264", "egl", "invariants"] {
            assert_eq!(told[part]["ok"], true, "{part}: {told}");
        }
        Ok(())
    }),
    ("its defaults are the shipped settings", || {
        let told: Value = from_str(&run(built()).args(["--print-defaults"]).limit(30).ok()?)?;
        for part in ["native", "redirect", "naming"] {
            let shipped = serde_json::to_value(setting(&["remote", "rdp", part]))?;
            assert_eq!(told[part], shipped, "[remote.rdp.{part}]");
        }
        Ok(())
    }),
    (
        "the capture probe refuses two pixel layouts at once",
        || {
            let ask = run(built()).args([
                "--bench-capture",
                "must-not-capture",
                "0",
                "--bitmap",
                "--encode",
            ]);
            lacks(
                &ask.limit(5).refused("mutually exclusive")?,
                &["capture session created"],
            )
        },
    ),
];
#[test]
#[ignore = "needs a built native RDP server: MIOS_RDP_SERVER_BIN=... cargo test -p mios-tests -- --ignored rdp_server_build"]
fn rdp_server_build() {
    table(BUILT);
}

/// The unit's restart settings, tried on a service that always fails.
#[test]
#[ignore = "needs a running user service manager: cargo test -p mios-tests -- --ignored restarts"]
fn a_failing_rdp_server_restarts_until_its_limit() {
    const UNIT: &str = "mios-test-rdp-rmd-burst.service";
    let user = |args: &[&str]| {
        Command::new("systemctl")
            .arg("--user")
            .args(args)
            .output()
            .unwrap()
    };
    let clear = || {
        user(&["stop", UNIT]);
        user(&["reset-failed", UNIT]);
    };
    clear();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("starts");
    let mut start = Command::new("systemd-run");
    start.args([
        "--user",
        &format!("--unit={UNIT}"),
        "-p",
        "Type=exec",
        "-p",
        "Restart=on-failure",
    ]);
    start.args([
        "-p",
        "RestartSec=150ms",
        "-p",
        "RestartMode=direct",
        "-p",
        "StartLimitIntervalSec=120",
    ]);
    start.args([
        "-p",
        "StartLimitBurst=5",
        "/bin/sh",
        "-c",
        &format!("echo x >> {}; exit 1", log.display()),
    ]);
    let started = start.output().unwrap();
    assert!(
        started.status.success(),
        "{}",
        String::from_utf8_lossy(&started.stderr)
    );
    let (mut state, mut restarts) = (String::new(), 0);
    for _ in 0..100 {
        let shown = user(&["show", UNIT, "-p", "ActiveState", "-p", "NRestarts"]).stdout;
        let shown = String::from_utf8_lossy(&shown).into_owned();
        let field = |name: &str| {
            shown
                .lines()
                .find_map(|l| l.strip_prefix(name))
                .unwrap_or("0")
                .to_string()
        };
        (state, restarts) = (field("ActiveState="), field("NRestarts=").parse().unwrap());
        if state == "failed" {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    clear();
    let starts = fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!((state.as_str(), starts), ("failed", 5));
    assert!(restarts >= 4, "{restarts}");
}
