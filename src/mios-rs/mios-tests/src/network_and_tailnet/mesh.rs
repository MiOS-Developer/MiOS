// AI-hint: Tests of the mesh between machines, wake-on-LAN and time.
// AI-related: src/mios-rs/mios-tests/src/network_and_tailnet.rs, usr/libexec/mios/mios-blade, usr/libexec/mios/mios-chrony-ptp-dropin, src/mios-rs/mios-runtime/src/port/mios_wol_proxy.rs
use crate::support::*;
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

/// `mios blade status` on a blade without role files, with this host mios.toml.
fn blade_status(dir: &Path, host_toml: &str) -> Run {
    write(
        &dir.join("blade.env"),
        "MIOS_BLADE_TYPE=WS-BLADE\nMIOS_BLADE_CAPS=service-plane\n",
    );
    run("bash")
        .args(["usr/libexec/mios/mios-blade", "status"])
        .env("MIOS_PATHS_BLADE_ENV", dir.join("blade.env"))
        .env("MIOS_USR_DIR", repo().join("usr/lib/mios"))
        .env("MIOS_ETC_DIR", dir)
        .env("MIOS_VAR_DIR", dir)
        .env("MIOS_HOST_TOML", host_toml)
        .env("MIOS_USER_TOML", "/dev/null")
        .env("MIOS_BLADE_PROBE_TIMEOUT", "2")
}

/// The words of the status line for one offload target.
fn target<'a>(status: &'a str, label: &str) -> Vec<&'a str> {
    let mut lines = status.lines().map(|l| l.split_whitespace().collect());
    lines
        .find(|words: &Vec<&str>| words.first() == Some(&label))
        .unwrap_or_else(|| panic!("no target {label} in\n{status}"))
}

/// The PTP drop-in generator with this mios.toml, on a machine whose only clock is ptp1.
fn ptp(dir: &Path, toml: &Path) -> Run {
    run("bash")
        .args(["usr/libexec/mios/mios-chrony-ptp-dropin"])
        .env("MIOS_TOML", toml)
        .env("PTP_SYSFS_DIR", dir.join("sys"))
        .env("PTP_DEV_DIR", dir.join("dev"))
        .env("CHRONY_D", dir.join("chrony.d"))
}

struct Stop(Child);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// Starts the wake daemon and waits until it listens; another port when the chosen one was taken.
fn wake_daemon(token: &str) -> (Stop, u16) {
    let start = || {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let mut child = Command::new("bash")
            .current_dir(repo())
            .args(["tools/lib/miosd.sh", "mios-wol-proxy", "daemon", "--port"])
            .args([&port.to_string(), "--auth-token", token])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (out, mut line) = (child.stdout.take().unwrap(), String::new());
        let child = Stop(child);
        BufReader::new(out).read_line(&mut line).unwrap();
        line.contains("Daemon running on").then_some((child, port))
    };
    (0..5)
        .find_map(|_| start())
        .expect("the daemon never listened")
}

/// The whole reply of the daemon, status line first.
fn call(port: u16, head: &str, body: &str) -> Result<String, std::io::Error> {
    let mut peer = TcpStream::connect(("127.0.0.1", port))?;
    peer.set_read_timeout(Some(Duration::from_secs(20)))?;
    let length = body.len();
    write!(
        peer,
        "{head}\r\nHost: x\r\nContent-Length: {length}\r\n\r\n{body}"
    )?;
    let mut reply = String::new();
    peer.read_to_string(&mut reply)?;
    Ok(reply)
}

pub(super) const CASES: &[Case] = &[
    (
        "blade status shows where each service lives and whether it answers",
        || {
            if !installed("curl") {
                return skip("curl is not installed");
            }
            let dir = tempfile::tempdir()?;
            // Loopback, but not an address the program calls local.
            let blade = TcpListener::bind("127.0.0.2:0")?;
            let url = format!("http://{}/v1", blade.local_addr()?);
            std::thread::spawn(move || {
                for peer in blade.incoming().flatten() {
                    let mut peer = BufReader::new(peer);
                    let mut line = String::new();
                    while peer.read_line(&mut line).is_ok_and(|size| size > 2) {
                        line.clear();
                    }
                    let reply = b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\nok";
                    peer.get_mut().write_all(reply).ok();
                }
            });
            // Nothing listens there; one address shared by two targets would be shown once.
            let ports = |mut status: Run| {
                let names =
                    "AGENT_PIPE SEARXNG CPU_NODE LLM_LIGHT LLM_HEAVY LLM_IGPU LLM_DISTRIBUTED";
                for (at, name) in names.split(' ').enumerate() {
                    status = status.env(&format!("MIOS_PORTS_{name}"), (at + 1).to_string());
                }
                status
            };
            let dead = "http://127.0.0.2:1/";
            let host = dir.path().join("mios.toml");
            let overlay = format!("[ai]\nendpoint = \"{url}\"\n[search]\nendpoint = \"{dead}\"\n");
            write(&host, &overlay);
            let seat = ports(blade_status(dir.path(), host.to_str().unwrap())).ok()?;
            has(&seat, &["Blade Type:   WS-BLADE\n", "\nOffload targets:\n"])?;
            assert_eq!(target(&seat, "ai"), ["ai", "REMOTE", "up", &url]);
            let gone = ["search", "REMOTE", "UNREACHABLE", dead];
            assert_eq!(target(&seat, "search"), gone);
            assert_eq!(target(&seat, "node:local-heavy")[1], "local");

            let blade = ports(blade_status(dir.path(), "/dev/null")).ok()?;
            assert_eq!(target(&blade, "ai")[1], "local");
            lacks(&blade, &["REMOTE", "UNRESOLVED"])?;

            // Without the port variables an address keeps its placeholder: shown, never probed.
            let raw = blade_status(dir.path(), "/dev/null").ok()?;
            let open: Vec<&str> = raw.lines().filter(|line| line.contains("${")).collect();
            assert!(!open.is_empty(), "{raw}");
            assert!(open.iter().all(|l| l.ends_with("(UNRESOLVED)")), "{raw}");
            Ok(())
        },
    ),
    (
        "the PTP drop-in follows its settings and only trusts a hypervisor clock",
        || {
            let dir = tempfile::tempdir()?;
            let dir = dir.path();
            let shipped = repo().join("usr/share/mios/mios.toml");
            let key = |name| setting(&["network", "ntp", "ptp", name]).as_str().unwrap();
            let expected = |device: &str| {
                format!(
                    "{}\nrefclock PHC {device} {}\n{}\nmakestep {}\n",
                    key("owner_mark"),
                    key("refclock_options"),
                    key("step_comment"),
                    key("makestep")
                )
            };
            let render = |toml: &Path| ptp(dir, toml).args(["--render", "/dev/ptp3"]).ok();
            assert_eq!(render(&shipped)?, expected("/dev/ptp3"));

            let other = dir.join("other.toml");
            let table = r##"[network.ntp.ptp]
hypervisor_clocks = ["custom clk"]
refclock_options = "poll 4"
owner_mark = "# mine"
step_comment = "# c"
makestep = "1 3"
"##;
            write(&other, table);
            let changed = "# mine\nrefclock PHC /dev/ptp3 poll 4\n# c\nmakestep 1 3\n";
            assert_eq!(render(&other)?, changed);
            let empty = dir.join("empty.toml");
            write(&empty, "[network.ntp]\nservers=[]\n");
            assert_eq!(render(&empty)?, expected("/dev/ptp3"), "built-in values");

            // The script has the same clocks built in, so only this sees a lost setting.
            let clocks = setting(&["network", "ntp", "ptp", "hypervisor_clocks"]);
            assert_eq!(clocks.as_array().map(Vec::len), Some(2), "{clocks}");
            write(&dir.join("dev/ptp1"), "");
            let device = dir.join("dev/ptp1").display().to_string();
            for (toml, clock, trusted) in [
                (&shipped, "hyperv", true),
                (&shipped, "KVM virtual PTP", true),
                (&shipped, "igc", false),
                (&other, "custom clk", true),
                (&other, "hyperv", false),
            ] {
                fs::remove_dir_all(dir.join("chrony.d")).ok();
                write(&dir.join("sys/ptp1/clock_name"), &format!("{clock}\n"));
                ptp(dir, toml).ok()?;
                let installed = fs::read_to_string(dir.join("chrony.d/10-ptp.conf")).ok();
                let rendered = ptp(dir, toml).args(["--render", &device]).ok()?;
                assert_eq!(installed, trusted.then_some(rendered), "{toml:?} {clock}");
            }
            Ok(())
        },
    ),
    (
        "the mesh, wake and fallback units start their program and stay confined",
        || {
            let system = "usr/lib/systemd/system";
            for (unit, section, key, value) in [
                (
                    "mios-chrony-ptp",
                    "Unit",
                    "ConditionPathExists",
                    "/dev/ptp0",
                ),
                (
                    "mios-chrony-ptp",
                    "Service",
                    "ExecStart",
                    "/usr/libexec/mios/mios-chrony-ptp-dropin",
                ),
                (
                    "mios-wol-proxy",
                    "Service",
                    "ExecStart",
                    "/usr/libexec/mios/mios-wol-proxy daemon",
                ),
                ("mios-wol-proxy", "Service", "Restart", "on-failure"),
                ("mios-wol-proxy", "Service", "ProtectSystem", "strict"),
                ("mios-wol-proxy", "Service", "ProtectHome", "read-only"),
                ("mios-wol-proxy", "Service", "NoNewPrivileges", "yes"),
                ("mios-wol-proxy", "Service", "PrivateTmp", "yes"),
            ] {
                let unit = text(&format!("{system}/{unit}.service"));
                assert_eq!(unit_values(unit, section, key), [value], "{key}");
            }
            let fallback = text("usr/lib/systemd/user/mios-hardware-fallback.service");
            for (section, key, value) in [
                ("Unit", "PartOf", "graphical-session.target"),
                (
                    "Service",
                    "ExecStart",
                    "/usr/libexec/mios/mios-hardware-fallback evaluate",
                ),
                ("Service", "Restart", "on-failure"),
                ("Install", "WantedBy", "graphical-session.target"),
            ] {
                assert_eq!(unit_values(fallback, section, key), [value], "{key}");
            }
            for tool in ["mios-wol-proxy", "mios-hardware-fallback"] {
                let link = fs::read_link(repo().join("usr/libexec/mios").join(tool))?;
                assert_eq!(link, Path::new("../../bin/miosd"), "{tool}");
            }
            Ok(())
        },
    ),
    (
        "the mesh and hardware fallback commands answer in JSON",
        || {
            let args = [
                "--announce",
                "--node-id",
                "test-blade-01",
                "--mock",
                "--json",
            ];
            let shown: Value = serde_json::from_str(&miosd("mdns_mesh.py").args(args).ok()?)?;
            let record = &shown["record"];
            assert_eq!(record["node_id"], "test-blade-01");
            assert_eq!(record["service"], "_mios-mesh._udp.local.");
            assert_eq!(record["port"], 51820);
            has(record["wg_pubkey"].as_str().unwrap(), &["mock_wg_pubkey"])?;

            let fallback = |args: &[&str]| miosd("mios-hardware-fallback").args(args).ok();
            let help = fallback(&["--help"])?;
            has(&help, &["Automated network and audio fallback manager"])?;
            let dir = tempfile::tempdir()?;
            let state = dir.path().join("state.json").display().to_string();
            let status = ["status", "--state-file", &state];
            let plain = fallback(&status)?;
            has(&plain, &["MiOS Hardware Fallback Manager Status"])?;
            let parsed: Value =
                serde_json::from_str(&fallback(&[&status[..], &["--json"]].concat())?)?;
            assert!(parsed["overall_status"].is_string(), "{parsed}");
            Ok(())
        },
    ),
    (
        "the wake command needs the token, and its dry run sends nothing",
        || {
            miosd("mios-wol-proxy").args(["--help"]).ok()?;
            let machine = ["--target-mac=AA:BB:CC:DD:EE:FF", "--secureon=secret"];
            let wol = |verb: &str| miosd("mios-wol-proxy").args([verb, "--json"]).args(machine);
            let wake = |args: &[&str]| {
                wol("wake")
                    .env("MIOS_WOL_AUTH_TOKEN", "right")
                    .args(["--dry-run"])
                    .args(args)
            };
            let checked: Value = serde_json::from_str(&wol("verify-packet").ok()?)?;
            let packet = format!("ffffffffffff{}736563726574", "aabbccddeeff".repeat(16));
            for (key, value) in [
                ("status", "valid"),
                ("target_mac", "aa:bb:cc:dd:ee:ff"),
                ("mac_hex", "aabbccddeeff"),
                ("secureon_hex", "736563726574"),
                ("packet_hex", &packet),
            ] {
                assert_eq!(checked[key], value, "{key}");
            }
            assert_eq!(checked["packet_length"], 108);

            // With no --auth-token the configured token vouches for the caller.
            let place = [
                "--broadcast-ip=192.168.1.255",
                "--port=9",
                "--interface=lan0",
            ];
            for token in [&[][..], &["--auth-token=right"]] {
                let done: Value = serde_json::from_str(&wake(&place).args(token).ok()?)?;
                assert_eq!(done["status"], "dry-run");
                assert_eq!(done["sent"], false);
                assert_eq!(done["target_mac"], "AA:BB:CC:DD:EE:FF");
                assert_eq!(done["broadcast_ip"], "192.168.1.255");
                assert_eq!(done["port"], 9);
                assert_eq!(done["packet_length"], 108);
                assert_eq!(done["packet_hex"], *packet);
            }
            let unknown = wol("wake").args(["--dry-run"]);
            for (command, why) in [
                (unknown, "unauthenticated"),
                (wake(&["--auth-token=wrong"]), "unauthenticated"),
                (wake(&["--interface=wan0"]), "Security invariant violation"),
                (
                    wake(&["--broadcast-ip=8.8.8.8"]),
                    "Security invariant violation",
                ),
                (
                    wake(&["--secureon=bad"]),
                    "SecureON password must be exactly 6 bytes",
                ),
            ] {
                let error: Value = serde_json::from_str(&command.refused(why)?)?;
                assert_eq!(error["status"], "error", "{why}");
            }
            Ok(())
        },
    ),
    (
        "the wake daemon answers its health check and wakes only with its token",
        || {
            let (_daemon, port) = wake_daemon("right");
            let health = call(port, "GET /health HTTP/1.0", "")?;
            has(&health, &["200 OK", "\"status\": \"healthy\""])?;
            let body = |interface| {
                format!(
                    r#"{{"target_mac":"AA:BB:CC:DD:EE:FF","secureon":"123456","interface":"{interface}","dry_run":true}}"#
                )
            };
            for (header, interface, wanted) in [
                ("", "lan0", &[" 401 "][..]),
                ("\r\nAuthorization: Bearer wrong", "lan0", &[" 401 "]),
                ("\r\nAuthorization: Bearer right", "wan0", &[" 403 "]),
                (
                    "\r\nAuthorization: Bearer right",
                    "lan0",
                    &[
                        " 200 ",
                        "\"dry-run\"",
                        "\"sent\": false",
                        "\"packet_length\": 108",
                    ],
                ),
            ] {
                let head = format!("POST /wake HTTP/1.0{header}");
                has(&call(port, &head, &body(interface))?, wanted)?;
            }
            Ok(())
        },
    ),
    (
        "a late WSL mirrored interface gets both reply rules",
        || {
            let rules = text("usr/lib/udev/rules.d/99-mios-wsl-mirrored-net.rules");
            let lines: Vec<&str> = rules
                .lines()
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .collect();
            let [rule] = lines[..] else {
                return Err(format!("one rule expected: {lines:?}").into());
            };
            has(
                rule,
                &[
                    r#"TEST=="/sys/class/net/loopback0""#,
                    r#"RUN+="/usr/sbin/ip rule add pref 0 iif $name ipproto tcp lookup local""#,
                    r#"RUN+="/usr/sbin/ip rule add pref 0 iif $name ipproto udp lookup local""#,
                ],
            )?;
            if !installed("udevadm") {
                return skip("udevadm is not installed");
            }
            let file = "usr/lib/udev/rules.d/99-mios-wsl-mirrored-net.rules";
            run("udevadm").args(["verify", "--no-style", file]).ok()?;
            Ok(())
        },
    ),
    (
        "Windows and Linux give a USB phone network the same metric",
        || {
            let conf = text("usr/lib/NetworkManager/conf.d/30-mios-tether-metric.conf");
            let metric = setting(&["wsl2", "tether_route_metric"]).to_string();
            for key in ["ipv4.route-metric", "ipv6.route-metric"] {
                let found = unit_values(conf, "connection-mios-usb-tether", key);
                assert_eq!(found, [&metric], "{key}");
            }
            Ok(())
        },
    ),
];
