// AI-hint: Writes the sshd port arguments of a WSL guest before sshd starts: under mirrored networking, with [remote.transports.ssh].wsl_mirrored_drop_admin on, every configured port but [ports].ssh, which the Windows host's admin sshd holds, plus [ports].ssh_wsl; otherwise none, so sshd keeps its configuration.
// AI-related: usr/share/mios/mios.toml, usr/lib/systemd/system/sshd.service.d/10-mios-wsl2.conf, automation/46-sshd-port.sh
use crate::support;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-wsl-sshd-ports", main)];

fn main(_: &[String]) -> i32 {
    let env = |name, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
    // One limit for all commands together: a start that outlasts the unit's timeout would fail sshd itself.
    let end = Instant::now() + Duration::from_secs(30);
    let run = |argv: &[&str]| {
        let left = end.saturating_duration_since(Instant::now());
        match support::run(argv, None, Some(left)) {
            Ok(done) if done.code == 0 && !done.timed_out => {
                String::from_utf8_lossy(&done.stdout).trim().to_owned()
            }
            _ => String::new(),
        }
    };
    let getter = std::env::var("MIOS_TOML_GET").ok();
    // Strict, as mios-toml-get is: a layer that does not parse turns the switch off, and sshd keeps its ports.
    let config = getter
        .is_none()
        .then(|| mios_resolver::resolve_merged_readable(None, false).ok())
        .flatten();
    let setting = |table: &str, key: &str| match (&getter, &config) {
        (Some(getter), _) => run(&[getter, table, key]),
        (None, Some((config, _))) => match support::at(config, table).and_then(|t| t.get(key)) {
            Some(toml::Value::String(text)) => text.trim().to_owned(),
            Some(value) => value.to_string(),
            None => String::new(),
        },
        (None, None) => String::new(),
    };
    let value = ports(&env("MIOS_SSHD", "/usr/sbin/sshd"), setting, run);
    let out = env("MIOS_WSL_SSHD_ENV", "/run/mios/sshd-wsl.env");
    match store(&out, &value) {
        Ok(()) => 0,
        Err(error) => {
            say(&format!("mios-wsl-sshd-ports: {out}: {error}"));
            1
        }
    }
}

/// A closed stderr must not stop the file from being written, as eprintln! would.
fn say(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

fn ports(
    sshd: &str,
    setting: impl Fn(&str, &str) -> String,
    run: impl Fn(&[&str]) -> String,
) -> String {
    if setting("remote.transports.ssh", "wsl_mirrored_drop_admin") != "true"
        || run(&["systemd-detect-virt"]) != "wsl"
        || run(&["wslinfo", "--networking-mode"]) != "mirrored"
    {
        return String::new();
    }
    let (port, admin) = (setting("ports", "ssh_wsl"), setting("ports", "ssh"));
    let number = |text: &str| text.bytes().all(|b| b.is_ascii_digit()) && !text.is_empty();
    if !number(&port) || !port.parse::<u16>().is_ok_and(|p| p > 0) || port == admin {
        say(&format!("WSL mirrored networking, but [ports].ssh_wsl ('{port}') is no usable port apart from [ports].ssh; sshd keeps its configured ports"));
        return String::new();
    }
    // Port is global; -C only satisfies the Match blocks, which sshd -T refuses to evaluate without a connection.
    let connection =
        format!("user=root,host=localhost,addr=127.0.0.1,laddr=127.0.0.1,lport={port}");
    let listing = run(&[sshd, "-T", "-C", &connection]);
    let mut keep = vec![port.as_str()];
    let mut seen = false;
    for line in listing.lines() {
        let words: Vec<_> = line.split_whitespace().collect();
        let [name, value] = words[..] else { continue };
        if !name.eq_ignore_ascii_case("port") || !number(value) {
            continue;
        }
        seen = true;
        if value != admin && !keep.contains(&value) {
            keep.push(value);
        }
    }
    if !seen {
        say("WSL mirrored networking, but sshd -T names no port; sshd keeps its configured ports");
        return String::new();
    }
    let holder = if admin.is_empty() { "?" } else { &admin };
    say(&format!(
        "WSL mirrored networking: sshd listens on {}; [ports].ssh {holder} belongs to the Windows host",
        keep.join(" ")
    ));
    format!("-p {}", keep.join(" -p "))
}

fn store(out: &str, value: &str) -> std::io::Result<()> {
    let folder = Path::new(out).parent().ok_or(ErrorKind::InvalidInput)?;
    fs::create_dir_all(folder)?;
    let partial = format!("{out}.{}", std::process::id());
    fs::write(&partial, format!("MIOS_SSHD_PORTS={value}\n"))?;
    fs::rename(&partial, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_arguments_match_the_python() {
        const LIST: &str =
            "Port 8022\nPort 22\nport 54109\nPort 54109\nListenAddress [::]:22\nPort x";
        // Switch, virtualization, networking mode, [ports].ssh_wsl, [ports].ssh, `sshd -T`, arguments.
        for (switch, virt, mode, wsl, ssh, list, want) in [
            (
                "true",
                "wsl",
                "mirrored",
                "8022",
                "22",
                LIST,
                "-p 8022 -p 54109",
            ),
            (
                "true", "wsl", "mirrored", "8022", "22", "Port 22", "-p 8022",
            ),
            (
                "true",
                "wsl",
                "mirrored",
                "8022",
                "",
                "Port 22",
                "-p 8022 -p 22",
            ),
            ("true", "wsl", "mirrored", "8022", "22", "", ""),
            (
                "true",
                "wsl",
                "mirrored",
                "8022",
                "22",
                "ListenAddress [::]:22",
                "",
            ),
            ("true", "wsl", "mirrored", "22", "22", LIST, ""),
            ("true", "wsl", "mirrored", "", "22", LIST, ""),
            ("true", "wsl", "mirrored", "0", "22", LIST, ""),
            ("true", "wsl", "mirrored", "65536", "22", LIST, ""),
            ("true", "wsl", "mirrored", "+8022", "22", LIST, ""),
            ("true", "wsl", "nat", "8022", "22", LIST, ""),
            ("true", "none", "mirrored", "8022", "22", LIST, ""),
            ("true", "kvm", "", "8022", "22", LIST, ""),
            ("false", "wsl", "mirrored", "8022", "22", LIST, ""),
            ("", "wsl", "mirrored", "8022", "22", LIST, ""),
        ] {
            let setting = |table: &str, key: &str| match (table, key) {
                ("remote.transports.ssh", "wsl_mirrored_drop_admin") => switch.to_owned(),
                ("ports", "ssh_wsl") => wsl.to_owned(),
                ("ports", "ssh") => ssh.to_owned(),
                other => panic!("{other:?}"),
            };
            let run = |argv: &[&str]| match argv {
                ["systemd-detect-virt"] => virt.to_owned(),
                ["wslinfo", "--networking-mode"] => mode.to_owned(),
                ["/sshd", "-T", "-C", "user=root,host=localhost,addr=127.0.0.1,laddr=127.0.0.1,lport=8022"] => {
                    list.to_owned()
                }
                other => panic!("{other:?}"),
            };
            let got = ports("/sshd", setting, run);
            assert_eq!(got, want, "{switch} {virt} {mode} {wsl} {ssh} {list}");
        }
    }

    #[test]
    fn the_file_is_replaced_whole_or_the_failure_reported() {
        // As shipped it is off, and the drop-in goes on without it.
        let repo = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
        let read = |path: &str| fs::read_to_string(repo.join(path)).unwrap();
        let shipped: toml::Table = read("usr/share/mios/mios.toml").parse().unwrap();
        let ssh = &shipped["remote"]["transports"]["ssh"];
        assert_eq!(ssh["wsl_mirrored_drop_admin"].as_bool(), Some(false));
        assert_ne!(shipped["ports"]["ssh"], shipped["ports"]["ssh_wsl"]);
        let service = &shipped["units"]["sshd.service.d/10-mios-wsl2.conf"]["Service"];
        let unit = read("usr/lib/systemd/system/sshd.service.d/10-mios-wsl2.conf");
        for (key, values) in [
            (
                "ExecStartPre",
                &["-/usr/libexec/mios/mios-wsl-sshd-ports"][..],
            ),
            ("EnvironmentFile", &["-/run/mios/sshd-wsl.env"]),
            // Empty first: it replaces the packaged command.
            (
                "ExecStart",
                &["", "/usr/sbin/sshd -D $OPTIONS $MIOS_SSHD_PORTS"],
            ),
        ] {
            let set = match &service[key] {
                toml::Value::Array(rows) => rows.iter().filter_map(|row| row.as_str()).collect(),
                one => vec![one.as_str().unwrap()],
            };
            assert_eq!(set, values, "{key}");
            for value in values {
                let line = format!("{key}={value}");
                assert!(unit.lines().any(|have| have == line), "{line}");
            }
        }
        let folder = tempfile::tempdir().unwrap();
        let out = folder.path().join("run/mios/sshd-wsl.env");
        let out = out.to_str().unwrap();
        for (value, text) in [
            ("-p 8022", "MIOS_SSHD_PORTS=-p 8022\n"),
            ("", "MIOS_SSHD_PORTS=\n"),
        ] {
            store(out, value).unwrap();
            assert_eq!(fs::read_to_string(out).unwrap(), text);
        }
        assert_eq!(
            fs::read_dir(folder.path().join("run/mios"))
                .unwrap()
                .count(),
            1
        );
        for bad in ["", &format!("{out}/below-a-file")] {
            assert!(store(bad, "").is_err(), "{bad}");
        }
    }
}
