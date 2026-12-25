// AI-hint: Reports whether the kernel sees a Bluetooth radio, turns every one on or off through rfkill, and opens the desktop's Bluetooth settings panel.
// AI-related: usr/share/applications/mios-bluetooth.desktop, usr/lib/systemd/user/mios-gnome-rfkill.service, usr/share/mios/mios.toml [desktop.topbar.commands]
use crate::support::{self, Json};
use std::{io::Write, os::unix::process::CommandExt, path::Path, process::Command, time::Duration};

pub const TOOLS: &[crate::Tool] = &[("mios-bluetooth", main)];

const USAGE: &str = "usage: mios-bluetooth [-h] [--json] {status,enable,disable,settings}";
const LIMIT: Option<Duration> = Some(Duration::from_secs(5));

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let env = |name, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let device = env("MIOS_RFKILL_DEV", "/dev/rfkill");
    let rfkill = env("MIOS_RFKILL_BIN", "/usr/bin/rfkill");
    answer(args, &device, &rfkill)
}

fn answer(args: &[String], device: &str, rfkill: &str) -> i32 {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\nMiOS Bluetooth radio helper; status is always printed as JSON");
        return 0;
    }
    let words: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|arg| *arg != "--json")
        .collect();
    match words[..] {
        ["status"] => {
            let (supported, status) = radio_status(device, rfkill);
            println!("{}", status.dumps(false, true));
            if supported {
                0
            } else {
                2
            }
        }
        ["enable"] => set_blocked("unblock", device, rfkill),
        ["disable"] => set_blocked("block", device, rfkill),
        ["settings"] => open_settings(),
        _ => {
            eprintln!("{USAGE}\nmios-bluetooth: error: expected one command");
            2
        }
    }
}

/// Whether a Bluetooth radio exists, and the report on it.
fn radio_status(device: &str, rfkill: &str) -> (bool, Json) {
    let unsupported = |reason: &str| {
        let status = vec![
            ("supported".into(), Json::Bool(false)),
            ("reason".into(), Json::Str(reason.into())),
            ("radios".into(), Json::List(Vec::new())),
        ];
        (false, Json::Dict(status))
    };
    if !Path::new(device).exists() {
        return unsupported("no rfkill device");
    }
    let radios = bluetooth_radios(rfkill);
    if radios.is_empty() {
        return unsupported("no bluetooth radio");
    }
    let on = |radio, keys| matches!(field(radio, keys).as_str(), "blocked" | "1" | "true");
    let blocked = radios
        .iter()
        .all(|radio| on(radio, ["soft", "soft_blocked"]) || on(radio, ["hard", "hard_blocked"]));
    let status = vec![
        ("supported".into(), Json::Bool(true)),
        ("blocked".into(), Json::Bool(blocked)),
        ("radios".into(), Json::List(radios)),
    ];
    (true, Json::Dict(status))
}

fn bluetooth_radios(rfkill: &str) -> Vec<Json> {
    let listed = support::run(&[rfkill, "--json"], None, LIMIT)
        .ok()
        .filter(|done| done.code == 0 && !done.timed_out)
        .and_then(|done| Json::parse(&String::from_utf8_lossy(&done.stdout)).ok());
    let mut radios = match listed.as_ref().and_then(|data| data.get("rfkilldevices")) {
        Some(Json::List(rows)) => rows.clone(),
        _ => Vec::new(),
    };
    radios.retain(|radio| field(radio, ["type", "type_name"]) == "bluetooth");
    radios
}

/// The first of `keys` that is set, in lower case.
fn field(radio: &Json, keys: [&str; 2]) -> String {
    let text = |key: &&str| match radio.get(key)? {
        Json::Str(text) if !text.is_empty() => Some(text.to_lowercase()),
        Json::Bool(true) => Some("true".into()),
        Json::Int(number) if *number != 0 => Some(number.to_string()),
        _ => None,
    };
    keys.iter().find_map(text).unwrap_or_default()
}

fn set_blocked(action: &str, device: &str, rfkill: &str) -> i32 {
    let (supported, status) = radio_status(device, rfkill);
    if !supported {
        eprintln!("{}", status.dumps(false, true));
        return 2;
    }
    let why = match support::run(&[rfkill, action, "bluetooth"], None, LIMIT) {
        Ok(done) if done.timed_out => "timed out after 5 seconds".to_owned(),
        Ok(done) if done.code != 0 => {
            let said = if done.stderr.is_empty() {
                done.stdout
            } else {
                done.stderr
            };
            let _ = std::io::stderr().write_all(&said);
            return done.code;
        }
        Ok(_) => {
            println!("{}", radio_status(device, rfkill).1.dumps(false, true));
            return 0;
        }
        Err(error) => error.to_string(),
    };
    eprintln!("[mios-bluetooth] rfkill {action} failed: {why}");
    1
}

/// Becomes the settings program, which shows its panels only to its own desktop.
fn open_settings() -> i32 {
    let error = settings_program().exec();
    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied => {
            eprintln!("[mios-bluetooth] gnome-control-center is not installed")
        }
        _ => eprintln!("[mios-bluetooth] gnome-control-center did not start: {error}"),
    }
    1
}

fn settings_program() -> Command {
    let mut program = Command::new("gnome-control-center");
    program.arg("bluetooth").env("XDG_CURRENT_DESKTOP", "GNOME");
    program
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every expected status is what the Python printed for the same rfkill output.
    #[test]
    fn status_and_switching_match_the_python() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let (device, rfkill, log) = (path("dev"), path("rfkill"), path("log"));
        std::fs::write(&device, "").unwrap();
        let script = "#!/bin/sh\ncd \"${0%/*}\"\necho \"$*\" >> log\n\
            [ \"$1\" = --json ] || { [ ! -e refuse ] || { echo no >&2; exit 4; }; echo \"$1\" > last; exit 0; }\n\
            [ \"$(cat last 2>/dev/null)\" = block ] && cat off || cat on\n";
        std::fs::write(path("script"), script).unwrap();
        // A child writes the program: a test forking now would inherit our open file and make it busy.
        let copy = ["install", "-m755", &path("script"), &rfkill];
        assert_eq!(support::run(&copy, None, None).unwrap().code, 0);
        let call = |words: &str, device: &str| {
            let args: Vec<String> = words.split_whitespace().map(String::from).collect();
            answer(&args, device, &rfkill)
        };
        let none = r#"{"supported": false, "reason": "no bluetooth radio", "radios": []}"#;
        for (listed, want) in [
            (
                r#"{"rfkilldevices":[{"type_name":"Bluetooth","soft":false,"soft_blocked":true,"hard":0,"n":"é"},{"type":"bluetooth","soft":"","hard":1},{"type":"wlan","soft":"unblocked"}]}"#,
                r#"{"supported": true, "blocked": true, "radios": [{"type_name": "Bluetooth", "soft": false, "soft_blocked": true, "hard": 0, "n": "\u00e9"}, {"type": "bluetooth", "soft": "", "hard": 1}]}"#,
            ),
            (
                r#"{"rfkilldevices":[{"type":"bluetooth","soft":"blocked"},{"type":"bluetooth","soft":"unblocked"}]}"#,
                r#"{"supported": true, "blocked": false, "radios": [{"type": "bluetooth", "soft": "blocked"}, {"type": "bluetooth", "soft": "unblocked"}]}"#,
            ),
            (r#"{"rfkilldevices":{"type":"bluetooth"}}"#, none),
            ("nope", none),
            ("", none),
        ] {
            std::fs::write(path("on"), listed).unwrap();
            let (supported, status) = radio_status(&device, &rfkill);
            assert_eq!(status.dumps(false, true), want, "{listed}");
            assert_eq!(supported, want != none);
            assert_eq!(call("status", &device), if supported { 0 } else { 2 });
        }
        assert_eq!(call("disable", &device), 2);
        // No radio is invented where there is no device.
        let (supported, status) = radio_status(&path("absent"), &rfkill);
        assert!(!supported);
        assert_eq!(status.get("supported"), Some(&Json::Bool(false)));
        assert_eq!(
            status.get("reason").and_then(Json::as_str),
            Some("no rfkill device")
        );
        for words in ["enable", "disable"] {
            assert_eq!(call(words, &path("absent")), 2);
        }

        for (file, soft) in [("on", "unblocked"), ("off", "blocked")] {
            let row = format!(r#"{{"rfkilldevices":[{{"type":"bluetooth","soft":"{soft}"}}]}}"#);
            std::fs::write(path(file), row).unwrap();
        }
        std::fs::remove_file(&log).unwrap();
        for (words, off) in [("disable --json", true), ("enable", false)] {
            assert_eq!(call(words, &device), 0);
            let blocked = radio_status(&device, &rfkill).1.get("blocked").cloned();
            assert_eq!(blocked, Some(Json::Bool(off)));
        }
        // None of these may reach rfkill, as the log below shows.
        for (words, code) in [
            ("", 2),
            ("disable enable", 2),
            ("off", 2),
            ("disable -h", 0),
        ] {
            assert_eq!(call(words, &device), code, "{words}");
        }
        std::fs::write(path("refuse"), "").unwrap();
        assert_eq!(call("disable", &device), 4);
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "--json\nblock bluetooth\n--json\n--json\n--json\nunblock bluetooth\n--json\n--json\n--json\nblock bluetooth\n"
        );
        assert_eq!(
            radio_status(&device, &path("absent")).1.dumps(false, true),
            none
        );
        assert_eq!(
            format!("{:?}", settings_program()),
            r#"XDG_CURRENT_DESKTOP="GNOME" "gnome-control-center" "bluetooth""#
        );
    }
}
