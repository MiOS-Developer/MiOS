// AI-hint: Tests of remote desktops, their sessions and the display endpoints: `mios-gen remote-desktop` and `miosd remote-session` on the shipped settings, with a stand-in host.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming.rs, tools/native/mios-gen/src/remote_desktop.rs, src/mios-rs/miosd/src/remote_sessions.rs, usr/share/doc/mios/remote-desktop.md
use crate::support::*;
use serde_json::{from_str, json, Value};
use std::{
    collections::BTreeSet,
    error::Error,
    fs,
    io::{copy, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

type Res<T> = Result<T, Box<dyn Error>>;

fn say(path: &[&str]) -> &'static str {
    setting(path).as_str().unwrap()
}
fn port(key: &str) -> i64 {
    setting(&["ports", key]).as_integer().unwrap()
}
fn words(path: &[&str]) -> Vec<&'static str> {
    let list = setting(path).as_array().unwrap();
    list.iter().map(|v| v.as_str().unwrap()).collect()
}
fn keys(path: &[&str]) -> BTreeSet<&'static str> {
    let table = setting(path).as_table().unwrap();
    table.keys().map(String::as_str).collect()
}
fn transport(name: &str, key: &str) -> &'static str {
    say(&["remote", "transports", name, key])
}
/// A row of [[remote.sessions.<list>]] by id.
fn row(list: &str, id: &str) -> &'static toml::Value {
    let rows = setting(&["remote", "sessions", list]).as_array().unwrap();
    let found = rows.iter().find(|r| r["id"].as_str() == Some(id));
    found.unwrap_or_else(|| panic!("no {id} in [[remote.sessions.{list}]]"))
}
fn listed(row: &'static toml::Value, key: &str) -> BTreeSet<&'static str> {
    let list = row[key].as_array().unwrap().iter();
    list.map(|v| v.as_str().unwrap()).collect()
}

/// A stand-in host: a root with the shipped mios.toml and the host's own settings, its /sys and its /proc.
struct Host(tempfile::TempDir);

impl Host {
    /// A Blade, or a WSL guest without a display device, that has nothing installed.
    fn bare(own: &str, wsl: bool) -> Host {
        let host = Host(tempfile::tempdir().unwrap());
        let vendor = host.at("root/usr/share/mios/mios.toml");
        write(&host.at("root/etc/mios/mios.toml"), own);
        fs::create_dir_all(vendor.parent().unwrap()).unwrap();
        symlink(repo().join("usr/share/mios/mios.toml"), vendor).unwrap();
        fs::create_dir_all(host.at("sys/class/drm/card0")).unwrap();
        fs::create_dir_all(host.at("sys/class/drm/renderD128")).unwrap();
        let mut version = "Linux version 6.18.0\n";
        if wsl {
            version = "Linux version 6.18.58.1-microsoft-standard-WSL2\n";
        } else {
            fs::create_dir_all(host.at("sys/class/drm/card0-HDMI-A-1")).unwrap();
        }
        write(&host.at("proc/version"), version);
        let route = "Iface\tDestination\tGateway \tFlags\neth0\t00000000\t017019AC\t0003\n";
        write(&host.at("proc/net/route"), route);
        host
    }
    /// The same with the unit of every session, and with the programs they run.
    fn full(own: &str, wsl: bool, programs: bool) -> Host {
        let host = Host::bare(own, wsl);
        for name in keys(&["remote", "transports"]) {
            let (scope, unit) = (transport(name, "scope"), transport(name, "unit"));
            write(
                &host.at(&format!("root/usr/lib/systemd/{scope}/{unit}")),
                "[Unit]\n",
            );
            let binaries = setting(&["remote", "transports", name]).get("binaries");
            let binaries = binaries.and_then(|list| list.as_array());
            for program in binaries.into_iter().flatten().filter(|_| programs) {
                let program = &program.as_str().unwrap()[1..];
                stand_in(&host.at("root"), program, "#!/bin/sh\n");
            }
        }
        host
    }
    fn at(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn secrets(&self, text: &str) {
        let path = self.at("root/etc/mios/secrets.env");
        write(&path, text);
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fn gnome_keys(&self) {
        let [name, word] =
            ["username_key", "password_key"].map(|key| say(&["remote", "gnome", key]));
        self.secrets(&format!("{name}=stand-in\n{word}=stand-in\n"));
    }
    /// The record that GNOME Remote Desktop holds its sign-in, by the program that writes it.
    fn gnome_record(&self) -> Check {
        let port = port("rdp_gnome").to_string();
        let gen = native("mios-gen").args(["gnome-login", "--root"]);
        gen.args([self.at("root")])
            .args(["stamp", "--port", &port])
            .ok()
            .map(drop)
    }
    fn gen(&self, args: &[&str]) -> Run {
        let [root, sys, proc] = ["root", "sys", "proc"].map(|dir| self.at(dir));
        native("mios-gen")
            .args(["remote-desktop"])
            .args(args)
            .args(["--root".into(), root, "--sys".into(), sys])
            .args(["--proc".into(), proc])
    }
    fn report(&self) -> Res<Report> {
        Ok(Report(from_str(&self.gen(&["transports"]).ok()?)?))
    }
}

struct Report(Value);
impl Report {
    fn session(&self, id: &str) -> &Value {
        let rows = self.0["data"].as_array().unwrap();
        rows.iter().find(|row| row["type"] == id).unwrap()
    }
    fn transport(&self, session: &str, name: &str) -> &Value {
        let rows = self.session(session)["transports"].as_array().unwrap();
        rows.iter().find(|row| row["name"] == name).unwrap()
    }
    /// The transport every session opens with, in the order shown.
    fn defaults(&self) -> Vec<(&str, Option<&str>)> {
        let rows = self.0["data"].as_array().unwrap().iter();
        rows.map(|row| (row["type"].as_str().unwrap(), row["default"].as_str()))
            .collect()
    }
    /// Why a transport is not offered.
    fn blocked(&self, session: &str, name: &str, why: &[&str]) -> Check {
        let row = self.transport(session, name);
        assert_eq!(row["available"], false, "{row}");
        has(row["reason"].as_str().unwrap(), why)
    }
}

/// `miosd remote-session resolve` on the shipped catalogue: "ENTRY TRANSPORT HOST [ARGUMENTS]".
fn resolve(what: &str) -> Run {
    let mut args = what.split(' ');
    let [entry, transport, host] = [(); 3].map(|()| args.next().unwrap());
    let dns = format!("{host}.tailnet.ts.net");
    native("miosd")
        .args(["remote-session", "resolve", "--root", "."])
        .args(["--entry", entry, "--transport", transport])
        .args(["--host", host, "--dns-name", &dns])
        .args(["--address", "100.64.0.105"])
        .args(args)
}

/// Runs firewalld's client stand-in; returns the changes it was asked for and what mios-gen said.
fn firewall(host: &Host, running: bool, tailnet_zone: &str) -> Res<(String, String)> {
    let log = host.at("changes");
    write(&log, "");
    let client = r#"#!/bin/sh
for last; do :; done
case "$last" in
--state) [ "$RUNNING" = true ] || exit 252 ;;
--get-zones) echo drop public tailnet ;;
--get-default-zone) echo drop ;;
--get-zone-of-interface=tailscale0) [ -n "$ZONE" ] && echo "$ZONE" || exit 2 ;;
--get-zone-of-interface=*) echo public ;;
--get-* | --list-*) ;;
--query-*) exit 1 ;;
*) echo "$*" >> "$LOG" ;;
esac
"#;
    let client = stand_in(&host.at("bin"), "firewall-cmd", client);
    let run = host.gen(&["firewall", "--firewall-cmd", client.to_str().unwrap()]);
    let run = run.env("RUNNING", running.to_string());
    let done = run.env("ZONE", tailnet_zone).env("LOG", &log).done()?;
    assert_eq!(done.code, 0, "{}", done.err);
    Ok((fs::read_to_string(log)?, done.err))
}

struct Killed(Child);
impl Drop for Killed {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// Signs in to an RFB server up to TLS, checking that nothing weaker is offered.
fn up_to_tls(server: &mut TcpStream) -> Check {
    fn take<const N: usize>(from: &mut TcpStream) -> Res<[u8; N]> {
        let mut bytes = [0; N];
        from.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    assert_eq!(&take::<12>(server)?, b"RFB 003.008\n");
    server.write_all(b"RFB 003.008\n")?;
    let mut offered = vec![0; take::<1>(server)?[0].into()];
    server.read_exact(&mut offered)?;
    // 19 is VeNCrypt, 5 and 129 are RSA-AES: all encrypt and ask for the account. 1 is no sign-in, 2 the VNC password.
    assert!(offered.contains(&19), "{offered:?}");
    assert!(
        offered.iter().all(|t| [5, 19, 129].contains(t)),
        "{offered:?}"
    );
    server.write_all(&[19])?;
    assert_eq!(take(server)?, [0, 2]);
    server.write_all(&[0, 2])?;
    assert_eq!(take(server)?, [0, 1], "one kind of sign-in");
    assert_eq!(take(server)?, 262_u32.to_be_bytes(), "X509Plain");
    server.write_all(&262_u32.to_be_bytes())?;
    assert_eq!(take(server)?, [1]);
    Ok(())
}

pub const CASES: &[Case] = &[
    (
        "a Blade offers every session on its first transport",
        || {
            let host = Host::full("", false, true);
            host.gnome_keys();
            host.gnome_record()?;
            let report = host.report()?;
            let real = json!({"wsl": false, "kms": true, "render_node": true});
            assert_eq!(
                (&report.0["object"], &report.0["host"]),
                (&json!("list"), &real)
            );
            let want = [
                ("mios", "rdp-live"),
                ("gnome", "grd-remote-login"),
                ("tmux-os", "ssh"),
                ("mios-live", "vnc-live"),
            ];
            assert_eq!(report.defaults(), want.map(|(id, by)| (id, Some(by))));
            for (session, name, protocol, key, unit, scope) in [
                ("mios", "rdp-live", "rdp", "rdp", "xrdp.service", "system"),
                ("mios", "vnc", "vnc", "vnc", "mios-vnc.service", "user"),
                (
                    "mios-live",
                    "vnc-live",
                    "vnc",
                    "vnc_live",
                    "mios-vnc-live.service",
                    "user",
                ),
                (
                    "gnome",
                    "grd-remote-login",
                    "rdp",
                    "rdp_gnome",
                    "gnome-remote-desktop.service",
                    "system",
                ),
            ] {
                let row = report.transport(session, name);
                let got = ["protocol", "port_key", "port", "unit", "scope", "available"]
                    .map(|k| row[k].clone());
                let want = [
                    json!(protocol),
                    json!(key),
                    json!(port(key)),
                    json!(unit),
                    json!(scope),
                    json!(true),
                ];
                assert_eq!(got, want, "{name}");
            }
            let uri = &report.transport("mios", "vnc")["uri_template"];
            assert_eq!(*uri, format!("vnc://{{host}}:{}", port("vnc")));
            // The IDE is the one unit that [ide] declares.
            let ide = &report.0["web_apps"][0];
            assert_eq!(
                (&ide["name"], &ide["unit"]),
                (&json!("code-server"), &json!(say(&["ide", "unit"])))
            );
            assert_eq!(say(&["units", "code_server"]), say(&["ide", "unit"]));
            assert_eq!(transport("code-server", "unit"), "${MIOS_IDE_UNIT}");
            Ok(())
        },
    ),
    (
        "a WSL guest serves GNOME and the terminal, and says what is missing",
        || {
            let host = Host::full("", true, true);
            host.gnome_keys();
            host.gnome_record()?;
            let report = host.report()?;
            assert_eq!(
                report.0["host"],
                json!({"wsl": true, "kms": false, "render_node": true})
            );
            let want = [
                ("mios", None),
                ("gnome", Some("grd-remote-login")),
                ("tmux-os", Some("ssh")),
                ("mios-live", None),
            ];
            assert_eq!(report.defaults(), want);
            let mios = report.session("mios");
            assert_eq!(mios["available"], false);
            has(mios["reason"].as_str().unwrap(), &["WSL", "miosd desktop"])?;
            assert!(mios["transports"]
                .as_array()
                .unwrap()
                .iter()
                .all(|t| t["available"] == false));
            // Its sshd answers on the port that the Windows host forwards; ttyd's is not forwarded.
            let ssh = report.transport("tmux-os", "ssh");
            let got = ["declared_port_key", "port_key", "port"].map(|k| ssh[k].clone());
            assert_eq!(
                got,
                [json!("ssh"), json!("ssh_wsl"), json!(port("ssh_wsl"))]
            );
            report.blocked(
                "tmux-os",
                "ttyd",
                &["[firewall.windows].expose does not list ttyd_bash"],
            )
        },
    ),
    (
        "a transport that cannot serve names the missing piece",
        || {
            let report = Host::full("", false, false).report()?;
            for name in ["rdp-live", "vnc"] {
                let why = words(&["remote", "transports", name, "binaries"]).join(" or ")
                    + " is not installed";
                assert_eq!(report.transport("mios", name)["reason"], why);
            }
            let host = Host::full("[remote.vnc]\nenabled = false\n", false, true);
            let report = host.report()?;
            assert_eq!(
                report.transport("mios", "vnc")["reason"],
                "[remote.vnc].enabled = false"
            );
            report.blocked(
                "gnome",
                "grd-remote-login",
                &[
                    say(&["remote", "gnome", "username_key"]),
                    say(&["remote", "gnome", "password_key"]),
                    "not set in /etc/mios/secrets.env",
                    "generates them",
                ],
            )?;
            assert_eq!(report.session("gnome")["default"], Value::Null);
            // The keys alone are no sign-in: GNOME Remote Desktop must have been handed them.
            host.gnome_keys();
            let missing = format!("{} is missing", say(&["remote", "gnome", "stamp_file"]));
            let by = transport("grd-remote-login", "provisioner");
            host.report()?
                .blocked("gnome", "grd-remote-login", &[&missing, by])?;
            host.gnome_record()?;
            assert_eq!(
                host.report()?.session("gnome")["default"],
                "grd-remote-login"
            );
            let unit = transport("grd-remote-login", "unit");
            fs::remove_file(host.at(&format!("root/usr/lib/systemd/system/{unit}")))?;
            host.report()?
                .blocked("gnome", "grd-remote-login", &[unit, "is not installed"])?;
            // One session alone, and none that does not exist.
            let one: Value = from_str(&host.gen(&["transports", "--session", "mios"]).ok()?)?;
            assert_eq!(
                (
                    one["data"].as_array().unwrap().len(),
                    &one["data"][0]["type"]
                ),
                (1, &json!("mios"))
            );
            host.gen(&["transports", "--session", "kde"])
                .refused("kde")
                .map(drop)
        },
    ),
    (
        "a running host names a stopped desktop and a silent port",
        || {
            let host = Host::full("", false, true);
            host.gnome_keys();
            host.gnome_record()?;
            let sockets = [port("rdp"), port("ssh")]
                .map(|p| format!("   0: 00000000:{p:04X} 00000000:0000 0A\n"));
            write(
                &host.at("proc/net/tcp"),
                &format!("  sl  local_address rem_address   st\n{}", sockets.concat()),
            );
            let uid = setting(&["remote", "vnc", "operator_uid"]);
            fs::create_dir_all(host.at(&format!("root/run/user/{uid}")))?;
            let report = host.report()?;
            assert_eq!(report.0["probed"], true);
            // A desktop of one's own needs nobody at the screen; the shared screen does.
            let want = [
                ("mios", Some("rdp-live")),
                ("gnome", None),
                ("tmux-os", Some("ssh")),
                ("mios-live", None),
            ];
            assert_eq!(report.defaults(), want);
            report.blocked(
                "mios-live",
                "vnc-live",
                &["the MiOS desktop is not running"],
            )?;
            let silent = format!(
                "nothing listens on [ports].rdp_gnome ({})",
                port("rdp_gnome")
            );
            report.blocked("gnome", "grd-remote-login", &[&silent])
        },
    ),
    (
        "GNOME remote login is provisioned on a Blade and a WSL guest unless it is off",
        || {
            let unit = transport("grd-remote-login", "provisioner");
            for (own, wsl, want) in [
                ("", false, vec![unit]),
                ("", true, vec![unit]),
                ("[remote.gnome]\nenabled = false\n", false, vec![]),
            ] {
                let said = Host::bare(own, wsl).gen(&["provisioners"]).ok()?;
                assert_eq!(said.lines().collect::<Vec<_>>(), want, "{own} {wsl}");
            }
            Ok(())
        },
    ),
    (
        "VNC signs in with the account over TLS, or is not configured at all",
        || {
            let config = |own: &str| {
                let host = Host::bare(own, false);
                let dirs = [host.at("run"), host.at("state")];
                let run = host
                    .gen(&["vnc-config"])
                    .args(["--runtime-dir".into(), dirs[0].clone()]);
                (
                    run.args(["--state-dir".into(), dirs[1].clone()]),
                    dirs,
                    host,
                )
            };
            let (run, [rt, state], _host) = config("");
            let doc: Value = from_str(&run.ok()?)?;
            let got = ["port", "live_port", "mode", "pam_service"].map(|k| doc[k].clone());
            assert_eq!(
                got,
                [
                    json!(port("vnc")),
                    json!(port("vnc_live")),
                    json!("own"),
                    json!("wayvnc")
                ]
            );
            let (rt_, state_) = (rt.display(), state.display());
            let lines: Vec<&str> = doc["config"].as_str().unwrap().lines().collect();
            for want in [
                &*format!("port={}", port("vnc")),
                "enable_auth=true",
                "enable_pam=true",
                "relax_encryption=false",
                &format!("certificate_file={state_}/cert.pem"),
                &format!("private_key_file={state_}/key.pem"),
            ] {
                assert!(lines.contains(&want), "{want} is not in {lines:?}");
            }
            // The shipped wayvnc refuses every RSA key and ends, so RSA-AES is not configured.
            assert!(!lines
                .iter()
                .any(|line| line.starts_with("rsa_private_key_file=")));
            // Attached to nothing before a sign-in, and never deaf to the client's size.
            let argv: Vec<&str> = doc["argv"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a.as_str().unwrap())
                .collect();
            assert_eq!(
                argv[1..6],
                [
                    "-D",
                    "-C",
                    &format!("{rt_}/wayvnc.config"),
                    "-S",
                    &format!("{rt_}/control.sock")
                ]
            );
            assert!(!argv.contains(&"-R"));
            assert!(
                !rt.exists() && !state.exists(),
                "showing the configuration writes nothing"
            );
            for (own, why) in [
                ("auth = \"none\"", "[remote.vnc].auth"),
                ("auth = \"password\"", "[remote.vnc].auth"),
                ("mode = \"both\"", "[remote.vnc].mode"),
                ("cert_dir = \"/etc/mios\"", "[remote.vnc].cert_dir"),
            ] {
                config(&format!("[remote.vnc]\n{own}\n")).0.refused(why)?;
            }
            Ok(())
        },
    ),
    (
        "the VNC service starts for the operator alone, with wayvnc and its PAM service",
        || {
            // The operator is never root: as root, run in a user namespace that calls this user 1000.
            let me = fs::metadata("/proc/self")?.uid();
            let uid = if me == 0 { 1000 } else { me };
            let enabled = |host: &Host| {
                let [root, sys, proc] = ["root", "sys", "proc"].map(|dir| host.at(dir));
                let run = if me == 0 {
                    run("unshare").args([
                        "--user",
                        "--map-user=1000",
                        "bash",
                        "tools/lib/native.sh",
                        "mios-gen",
                    ])
                } else {
                    native("mios-gen")
                };
                run.args(["remote-desktop", "vnc-enabled", "--root"]).args([
                    root,
                    "--sys".into(),
                    sys,
                    "--proc".into(),
                    proc,
                ])
            };
            let own = |uid: u32, on: bool| {
                format!("[remote.vnc]\nenabled = {on}\noperator_uid = {uid}\n")
            };
            enabled(&Host::bare(&own(uid + 1, true), false)).refused("not the operator")?;
            enabled(&Host::bare(&own(uid, false), false)).refused("enabled = false")?;
            let host = Host::bare(&own(uid, true), false);
            enabled(&host).refused("no wayvnc binary")?;
            let wayvnc = words(&["remote", "transports", "vnc", "binaries"])[0];
            stand_in(&host.at("root"), &wayvnc[1..], "#!/bin/sh\n");
            enabled(&host).refused("PAM service wayvnc is not installed")?;
            write(
                &host.at("root/usr/lib/pam.d/wayvnc"),
                text("usr/lib/pam.d/wayvnc"),
            );
            let done = enabled(&host).done()?;
            assert_eq!(done.code, 0, "{}", done.err);
            has(&done.err, &[&format!("port {}", port("vnc"))])
        },
    ),
    (
        "the real wayvnc takes that configuration and offers only TLS with a password",
        || {
            let wayvnc = std::env::var("MIOS_WAYVNC_BIN")
                .unwrap_or_else(|_| words(&["remote", "transports", "vnc", "binaries"])[0].into());
            if !PathBuf::from(&wayvnc).is_file() || !installed("openssl") {
                return skip("needs openssl and MiOS's wayvnc (MIOS_WAYVNC_BIN)");
            }
            let host = Host::bare("", false);
            let [rt, state] = ["run", "state"].map(|dir| {
                fs::create_dir(host.at(dir)).unwrap();
                fs::set_permissions(host.at(dir), fs::Permissions::from_mode(0o700)).unwrap();
                host.at(dir)
            });
            let run_ = host
                .gen(&["vnc-config"])
                .args(["--runtime-dir".into(), rt.clone()]);
            let doc: Value = from_str(&run_.args(["--state-dir".into(), state]).ok()?)?;
            let free = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
            let config = doc["config"].as_str().unwrap();
            let config = config.replace(
                &format!("port={}", port("vnc")),
                &format!("port={}", free.port()),
            );
            let config = config.replace(
                &format!("address={}", say(&["remote", "vnc", "listen_address"])),
                "address=127.0.0.1",
            );
            write(&rt.join("wayvnc.config"), &config);
            let [key, cert] =
                ["private_key_file", "certificate_file"].map(|k| doc["tls"][k].as_str().unwrap());
            run("openssl")
                .args([
                    "req",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-nodes",
                    "-days",
                    "1",
                    "-subj",
                    "/CN=mios-test",
                ])
                .args(["-keyout", key, "-out", cert])
                .ok()?;
            let said = rt.join("said");
            let _server = Killed(
                Command::new(wayvnc)
                    .arg("-D")
                    .arg("-C")
                    .arg(rt.join("wayvnc.config"))
                    .arg("-S")
                    .arg(rt.join("control.sock"))
                    .env_remove("WAYLAND_DISPLAY")
                    .env("XDG_RUNTIME_DIR", &rt)
                    .stdout(Stdio::null())
                    .stderr(fs::File::create(&said)?)
                    .spawn()?,
            );
            let connected = (0..50).find_map(|_| {
                thread::sleep(Duration::from_millis(100));
                TcpStream::connect(free).ok()
            });
            let Some(mut server) = connected else {
                return Err(
                    format!("wayvnc does not listen: {}", fs::read_to_string(said)?).into(),
                );
            };
            server.set_read_timeout(Some(Duration::from_secs(5)))?;
            up_to_tls(&mut server)?;
            // openssl speaks TLS through this relay on the connection that asked for it.
            let relay = TcpListener::bind("127.0.0.1:0")?;
            let address = relay.local_addr()?.to_string();
            thread::spawn(move || {
                let (mut client, _) = relay.accept().unwrap();
                let (mut up, mut down) = (server.try_clone().unwrap(), client.try_clone().unwrap());
                thread::spawn(move || copy(&mut down, &mut up).ok());
                copy(&mut server, &mut client).ok();
                client.shutdown(Shutdown::Both).ok();
            });
            let sign_in = "\0\0\0\u{10}\0\0\0\u{e}mios-test-nobodynot-a-password";
            let done = run("openssl")
                .args(["s_client", "-quiet", "-connect", &address])
                .input(sign_in)
                .limit(30)
                .done()?;
            assert!(
                done.out.starts_with("\0\0\0\u{1}"),
                "an unknown account must be refused: {done:?}"
            );
            Ok(())
        },
    ),
    ("the firewall admits VNC from the tailnet alone", || {
        let blade = Host::bare("", false);
        let (log, said) = firewall(&blade, true, "tailnet")?;
        let ports = ["vnc", "vnc_live"].map(|key| {
            format!(
                "--permanent --service=mios-vnc --add-port={}/tcp\n",
                port(key)
            )
        });
        has(
            &log,
            &[
                &ports[0],
                &ports[1],
                "--zone=tailnet --add-service=mios-vnc\n",
            ],
        )?;
        assert_eq!(
            (log.matches("--zone=").count(), log.lines().last()),
            (1, Some("--reload")),
            "{log}"
        );
        has(&said, &["zone tailnet (tailscale0)"])?;
        // Without a tailnet zone the default one admits its addresses. A WSL guest adds the one of its Windows host.
        let gateway = "source address=\"172.25.112.1/32\" service name=\"mios-vnc\" accept";
        let tailnet = words(&["remote", "rdp", "tailscale_cidrs"])
            .into_iter()
            .map(|cidr| format!("source address=\"{cidr}\" service name=\"mios-vnc\" accept"));
        let tailnet: Vec<String> = tailnet.collect();
        has(
            &tailnet.concat(),
            &["\"100.64.0.0/10\"", "\"fd7a:115c:a1e0::/48\""],
        )?;
        for (host, wsl) in [(blade, false), (Host::bare("", true), true)] {
            let (log, said) = firewall(&host, true, "")?;
            let rules: Vec<&str> = log
                .lines()
                .filter(|line| line.contains("--zone="))
                .collect();
            // The gateway's rule goes to the zone of the interface that leads to it.
            let zone = |rule: &str| {
                if rule.contains(gateway) {
                    "public"
                } else {
                    "drop"
                }
            };
            let rich = |rule: &str| format!("--zone={} --add-rich-rule=rule family=", zone(rule));
            assert!(rules.iter().all(|rule| rule.contains(&rich(rule))), "{log}");
            assert_eq!(rules.len(), tailnet.len() + usize::from(wsl), "{log}");
            assert!(tailnet.iter().all(|rule| log.contains(rule)), "{log}");
            assert_eq!(
                (
                    log.contains(gateway),
                    said.contains("WSL host gateway 172.25.112.1/32")
                ),
                (wsl, wsl)
            );
        }
        let (log, said) = firewall(
            &Host::bare("[remote.vnc]\nenabled = false\n", false),
            true,
            "tailnet",
        )?;
        lacks(&log, &["--add-service", "--add-rich-rule"])?;
        has(&said, &["closed everywhere"])?;
        assert_eq!(
            firewall(&Host::bare("", false), false, "tailnet")?.0,
            "",
            "firewalld is not running"
        );
        Ok(())
    }),
    (
        "remote desktops are the person's own, encrypted, and never on a public port",
        || {
            for server in ["vnc", "rdp"] {
                assert_eq!(say(&["remote", server, "mode"]), "own", "{server}");
            }
            assert!(
                keys(&["remote", "vnc"])
                    .iter()
                    .all(|key| !key.starts_with("tailscale_") && *key != "lan_cidrs"),
                "[remote.rdp] has the one copy"
            );
            let band = setting(&["ports", "categories", "desktop"]);
            let number = |key: &str, or| band.get(key).map_or(or, |v| v.as_integer().unwrap());
            let ports = setting(&["ports"]).as_table().unwrap();
            for key in ["vnc", "vnc_live"] {
                assert!(!words(&["firewall", "open_ports"]).contains(&key), "{key}");
                let at = band["members"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|m| m.as_str() == Some(key));
                let at = at.ok_or(format!("{key} is not in the desktop band"))? as i64;
                assert_eq!(
                    port(key),
                    number("base", 0) + at * number("stride", 1),
                    "{key}"
                );
                let same: Vec<_> = ports
                    .iter()
                    .filter(|(_, v)| v.as_integer() == Some(port(key)))
                    .collect();
                assert_eq!(same.len(), 1, "{same:?}");
            }
            let pam = text("usr/lib/pam.d/wayvnc");
            lacks(pam, &["pam_permit"])?;
            let rules: Vec<Vec<&str>> = pam
                .lines()
                .filter(|l| !l.starts_with('#'))
                .map(|l| l.split_whitespace().collect())
                .collect();
            let sign_in: Vec<_> = rules
                .iter()
                .filter(|rule| rule.first() == Some(&"auth"))
                .collect();
            assert_eq!(sign_in, [&["auth", "include", "password-auth"]]);
            Ok(())
        },
    ),
    (
        "the VNC units need no live session, except the one that shares it",
        || {
            let unit = |name: &str| text(&format!("usr/lib/systemd/user/{name}"));
            let gen = "/usr/bin/mios-gen";
            for (name, key, want) in [
                (
                    "mios-vnc.service",
                    "ExecCondition",
                    format!("{gen} remote-desktop vnc-enabled"),
                ),
                (
                    "mios-vnc.service",
                    "ExecStart",
                    format!("{gen} remote-desktop vnc-serve"),
                ),
                (
                    "mios-vnc-live.service",
                    "ExecCondition",
                    format!("{gen} remote-desktop vnc-enabled --session live"),
                ),
                (
                    "mios-vnc-live.service",
                    "ExecStart",
                    format!("{gen} remote-desktop vnc-serve --session live"),
                ),
                (
                    "mios-desktop-session@.service",
                    "ExecStart",
                    format!("{gen} nested-session --target headless --seat %i"),
                ),
            ] {
                assert_eq!(unit_values(unit(name), "Service", key), [want], "{name}");
            }
            for name in [
                "mios-vnc.service",
                "mios-rdp-native.service",
                "mios-rdp-vnc.service",
            ] {
                for key in ["PartOf", "Requisite", "BindsTo"] {
                    assert!(
                        unit_values(unit(name), "Unit", key).is_empty(),
                        "{name} {key}"
                    );
                }
            }
            assert_eq!(
                unit_values(unit("mios-vnc-live.service"), "Unit", "Requisite"),
                ["graphical-session.target"]
            );
            let hidden = unit_values(
                unit("mios-desktop-session@.service"),
                "Service",
                "UnsetEnvironment",
            )
            .join(" ");
            assert!(hidden.split(' ').any(|name| name == "WAYLAND_DISPLAY"));
            let wants = unit_values(unit("mios-desktop.target"), "Unit", "Wants").join(" ");
            assert!(wants.split(' ').any(|name| name == "mios-vnc.service"));
            let firewall = text("usr/lib/systemd/system/mios-vnc-firewall.service");
            assert_eq!(
                unit_values(firewall, "Service", "ExecStart"),
                ["/usr/bin/mios-gen remote-desktop firewall"]
            );
            let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
            assert!(preset
                .lines()
                .any(|line| line == "enable mios-vnc-firewall.service"));
            Ok(())
        },
    ),
    (
        "the session catalogue is valid and offers each host what it can serve",
        || {
            // miosd refuses unknown roles, tags, ports, routes and streams, accounts of other kinds and credentials.
            let shown: Value = from_str(
                &native("miosd")
                    .args(["remote-session", "catalogue", "--root", "."])
                    .ok()?,
            )?;
            let ids = |list: &str| {
                shown[list]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["id"].as_str().unwrap())
                    .collect::<BTreeSet<_>>()
            };
            assert_eq!(
                ids("transports"),
                BTreeSet::from([
                    "code-server",
                    "guacamole-browser",
                    "rdp",
                    "steam",
                    "sunshine",
                    "terminal",
                    "vnc"
                ])
            );
            let mut types = Vec::new();
            for entry in shown["entries"].as_array().unwrap() {
                types.push((
                    entry["id"].as_str().unwrap(),
                    entry["type"].as_str().unwrap(),
                ));
            }
            assert_eq!(
                types,
                [
                    ("mios", "graphical"),
                    ("mios-live", "graphical"),
                    ("gnome", "graphical"),
                    ("tmux-os", "terminal"),
                    ("ide", "ide"),
                    ("windows", "graphical"),
                    ("windows-admin", "graphical"),
                    ("options", "options"),
                ]
            );
            // An entry id is a session type: the browser row opens Guacamole's connection of that name.
            let sessions: BTreeSet<&str> = types
                .iter()
                .filter(|(_, kind)| !["ide", "options"].contains(kind))
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(sessions, keys(&["guacamole", "sessions"]));
            assert!(words(&["remote", "sessions", "order"])
                .iter()
                .all(|id| sessions.contains(id)));
            // The Blade owns the hardware.
            for (role, owns) in [("blade", true), ("dev", false), ("node", false)] {
                assert_eq!(
                    row("roles", role)
                        .get("owns_display")
                        .is_some_and(|v| v.as_bool() == Some(true)),
                    owns,
                    "{role}"
                );
            }
            for id in ["mios", "gnome"] {
                assert!(
                    listed(row("entries", id), "roles")
                        .is_superset(&BTreeSet::from(["blade", "dev"])),
                    "{id}"
                );
            }
            assert_eq!(listed(row("entries", "tmux-os"), "roles"), ids("roles"));
            let hosts = BTreeSet::from(["blade", "dev", "node"]);
            assert_eq!(listed(row("entries", "ide"), "roles"), hosts);
            assert_eq!(listed(row("transports", "code-server"), "roles"), hosts);
            assert_eq!(words(&["remote", "sessions", "web_apps"]), ["code-server"]);
            assert_eq!(
                row("entries", "mios")["session_key"].as_str(),
                Some("desktop.greeter.default_session")
            );
            let windows = row("entries", "windows");
            assert_eq!(
                windows["transports"][0].as_str(),
                Some("sunshine"),
                "a stream signs nobody out"
            );
            assert!(listed(windows, "transports")
                .is_superset(&BTreeSet::from(["guacamole-browser", "rdp"])));
            Ok(())
        },
    ),
    (
        "the catalogue dials the ports of the servers themselves",
        || {
            for (list, id, server) in [
                ("transports", "vnc", "vnc"),
                ("transports", "rdp", "rdp-live"),
                ("transports", "terminal", "ssh"),
                ("transports", "code-server", "code-server"),
                ("entries", "gnome", "grd-remote-login"),
                ("entries", "mios-live", "vnc-live"),
            ] {
                assert_eq!(
                    row(list, id)["port"].as_str(),
                    Some(transport(server, "port")),
                    "{id}"
                );
            }
            for (server, by) in [("grd-remote-login", "remote.gnome"), ("vnc", "remote.vnc")] {
                assert_eq!(transport(server, "provided_by"), by);
            }
            assert_eq!(
                row("transports", "vnc")["provided_by"].as_str(),
                Some("remote.vnc")
            );
            assert_eq!(
                say(&["remote", "gnome", "port_key"]),
                transport("grd-remote-login", "port")
            );
            for id in ["windows", "windows-admin"] {
                assert_eq!(row("entries", id)["port"].as_str(), Some("windows_rdp"));
                assert_eq!(
                    say(&["guacamole", "sessions", id, "port_key"]),
                    "windows_rdp"
                );
            }
            for (id, server) in [("terminal", "ttyd"), ("code-server", "code-server")] {
                let route = row("transports", id)["route"].as_str().unwrap();
                assert_eq!(
                    say(&["tailscale", "serve", "routes", route, "upstream"]),
                    transport(server, "port"),
                    "{id}"
                );
            }
            Ok(())
        },
    ),
    (
        "each row of the selector opens the right program at the right address",
        || {
            let b550 = "mios-b550.tailnet.ts.net";
            let windows = |entry: &str| {
                format!("{entry} rdp mios-1 --backend native-windows --host-name MIOS-1")
            };
            let hint = |key: &str| {
                let port =
                    port(say(&["streaming", "hosts", "mios-sunshine", "launch_port"])).to_string();
                say(&["streaming", "hosts", "mios-sunshine", key])
                    .replace("{host}", b550)
                    .replace("{port}", &port)
            };
            let launch: Vec<String> = hint("launch_cli").split(' ').map(str::to_owned).collect();
            let endpoint = format!(
                "{b550}:{}",
                port(say(&["streaming", "hosts", "mios-sunshine", "launch_port"]))
            );
            let user = say(&["identity", "username"]);
            let (code, loopback) = (port("code_server"), say(&["network", "loopback"]));
            let tunnel = |ssh: &str, host: &str| {
                json!(format!(
                    "ssh -L {code}:{loopback}:{code} -p {} {user}@{host}.tailnet.ts.net",
                    port(ssh)
                ))
            };
            let ide = "https://code-server.tailnet.ts.net/";
            let command = row("transports", "code-server")["client_command"]
                .as_str()
                .unwrap();
            // Another account ends the session at the machine's screen, so it is announced.
            let admin = format!(".\\{}", say(&["identity", "admin_username"]));
            let warning = row("entries", "windows-admin")["warning"].as_str().unwrap();
            has(warning, &["disconnects", "{console}"])?;
            let warning = warning
                .replace("{account}", &admin)
                .replace("{console}", user)
                .replace("{host}", "MIOS-1");
            // A name of the tailnet carries Guacamole and the IDE, whichever machine serves them.
            for name in ["guacamole", "code-server"] {
                assert_eq!(
                    setting(&["tailscale", "services", name, "enabled"]).as_bool(),
                    Some(true)
                );
            }
            let browser = format!(
                "https://guacamole.tailnet.ts.net{}/#/client/d2luZG93c0BtaW9zLTEAYwBkZWZhdWx0",
                say(&["guacamole", "url_path"])
            );
            for (what, want) in [
            ("tmux-os terminal kvm-1".into(), vec![("app", json!(format!("ssh://kvm-1.tailnet.ts.net:{}", port("ssh"))))]),
            ("tmux-os terminal mios-dev --role dev".into(), vec![("app", json!(format!("ssh://mios-dev.tailnet.ts.net:{}", port("ssh_wsl"))))]),
            ("mios sunshine mios-b550 --tag tag:mios-blade".into(), vec![
                ("app", json!(hint("launch_uri"))), ("launch", json!(launch)), ("endpoint", json!(endpoint)),
                ("application", json!("Desktop")), ("help", json!(hint("launch_help"))),
            ]),
            ("mios sunshine mios-b550 --tag tag:mios-full".into(), vec![("app", json!(hint("launch_uri")))]),
            ("windows steam mios-1 --os windows".into(), vec![("app", json!("steam://open/bigpicture")), ("account", Value::Null),
                ("help", json!(say(&["streaming", "hosts", "mios-steam-remote-play", "launch_help"]).replace("{host}", "mios-1")))]),
            (windows("windows"), vec![("account", json!(format!("MIOS-1\\{user}"))), ("warning", Value::Null)]),
            ("mios rdp mios-b550 --role blade".into(), vec![("account", Value::Null)]),
            (windows("windows-admin"), vec![("account", json!(admin)), ("warning", json!(warning))]),
            ("windows guacamole-browser mios-1 --role windows --gateway-name mios-dev --gateway-dns-name mios-dev.tailnet.ts.net --gateway-role dev".into(),
                vec![("browser", json!(browser))]),
            ("ide code-server mios-b550 --role blade".into(), vec![
                ("tunnel", tunnel("ssh", "mios-b550")), ("local", json!(format!("http://localhost:{code}/"))), ("browser", json!(ide)),
                ("client", json!(command.replace("{url}", ide))), ("client_label", json!(row("transports", "code-server")["client_label"].as_str())),
                ("account", Value::Null),
            ]),
            ("ide code-server mios-dev --role dev".into(), vec![("tunnel", tunnel("ssh_wsl", "mios-dev")), ("browser", Value::Null)]),
        ] {
            let target: Value = from_str(&resolve(&what).ok()?)?;
            for (field, value) in want {
                assert_eq!(target[field], value, "{what}: {field}");
            }
            if what.contains(" rdp ") {
                let (host, key) = if what.starts_with("mios") { ("mios-b550", "rdp") } else { ("mios-1", "windows_rdp") };
                let address = format!("{host}.tailnet.ts.net:{}", port(key));
                let starts = |field: &str, with: &str| target[field].as_str().unwrap().starts_with(&(with.to_owned() + &address));
                assert!(starts("app", "rdp://full%20address=s:") && starts("rdp_file", "full address:s:"), "{target}");
                has(target["rdp_file"].as_str().unwrap(), &[&format!("{address}\r\n")])?;
            }
        }
            let file = resolve(&(windows("windows-admin") + " --format rdp")).ok()?;
            has(&file, &["prompt for credentials:i:1"])
        },
    ),
    ("a host is never offered what it cannot serve", || {
        for (what, why) in [
            (
                "mios sunshine mios-dev --tag tag:mios-dev",
                vec!["not offered"],
            ),
            (
                "mios rdp mios-dev --role dev",
                vec!["WSL guest", "miosd desktop"],
            ),
            ("gnome rdp kvm-1", vec!["not offered"]),
            ("ide code-server mios-1 --os windows", vec!["not offered"]),
        ] {
            has(&resolve(what).refused(why[0])?, &why)?;
        }
        Ok(())
    }),
    ("no target of any row names a credential", || {
        let mut resolved = 0;
        for entry in setting(&["remote", "sessions", "entries"])
            .as_array()
            .unwrap()
        {
            let transports = entry.get("transports").and_then(|t| t.as_array());
            for kind in transports.into_iter().flatten() {
                let kind = kind.as_str().unwrap();
                let offered = listed(row("transports", kind), "roles");
                for role in listed(entry, "roles").intersection(&offered) {
                    let what = format!("{} {kind} h --role {role}", entry["id"].as_str().unwrap());
                    let done = resolve(&what).done()?;
                    lacks(&done.out.to_lowercase(), &["password", "secret"])
                        .map_err(|e| format!("{what}: {e}"))?;
                    resolved += usize::from(done.code == 0);
                }
            }
        }
        lacks(
            &row("entries", "ide")["note"]
                .as_str()
                .unwrap()
                .to_lowercase(),
            &["password", "secret"],
        )?;
        assert!(resolved > 10, "only {resolved} rows resolved");
        Ok(())
    }),
    (
        "the web terminal opens the remote logon unless that is switched off",
        || {
            let dir = tempfile::tempdir()?;
            stand_in(dir.path(), "ttyd", "#!/bin/sh\necho \"$*\"\n");
            let launch = || {
                let run = run("usr/libexec/mios/mios-ttyd-launch").args(["bash"]);
                run.path_first(dir.path()).env("MIOS_NATIVE_BIN_DIR", "")
            };
            let said = launch().ok()?;
            assert!(
                said.ends_with("/miosd remote-login web --root /\n"),
                "{said}"
            );
            assert_eq!(
                say(&["ttyd", "bash_shell"]),
                "",
                "a shell of its own replaces the logon"
            );
            let off = launch()
                .env("MIOS_TERMINAL_REMOTE_LOGIN_WEB_ENTRY", "false")
                .ok()?;
            assert!(off.ends_with(" /bin/bash\n"), "{off}");
            // Behind the logon is the person's default program.
            let command = words(&["terminal", "remote_login", "session_command"]);
            assert_eq!(command, ["/usr/libexec/mios/mios-terminal", "--default"]);
            Ok(())
        },
    ),
    (
        "the shell makes up the scale that the compositor left out, and never shrinks",
        || {
            if !installed("node") {
                return skip("needs node");
            }
            let page = text("usr/share/mios/quickshell/Mobile.qml");
            let from = page
                .find("function uiScale(name) {")
                .ok_or("Mobile.qml has no uiScale")?;
            let body = &page[from..from + page[from..].find("\n    }").unwrap() + 6];
            for (output, want) in [
                ("{scale: 2.5, applied_scale: 1}", "2.5"),
                ("{scale: 2.5, applied_scale: 2.5}", "1"),
                ("{scale: 0.8, applied_scale: 1}", "1"),
                ("{scale: 2.5, applied_scale: 0}", "1"),
                ("null", "1"),
            ] {
                let script =
                    format!("const outputs = {{x: {output}}};\n{body}\nconsole.log(uiScale('x'))");
                assert_eq!(
                    run("node").args(["-e", &script]).ok()?.trim(),
                    want,
                    "{output}"
                );
            }
            for page in ["PanelWindow", "Sidebar"] {
                let page = text(&format!("usr/share/mios/quickshell/{page}.qml"));
                has(page, &["real ui: screen ? Mobile.uiScale(screen.name) : 1"])?;
            }
            Ok(())
        },
    ),
];
