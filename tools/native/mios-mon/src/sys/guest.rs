// AI-hint: Which WSL distro and user the Windows monitor may ask: the installed binding, then the settings, and only a distro that runs.
// AI-related: tools/native/mios-mon/src/sys/windows.rs, tools/native/mios-launch/src/main.rs, usr/share/mios/windows/mios-native-client-setup.ps1
#[cfg(any(windows, test))]
use crate::at;
#[cfg(any(windows, test))]
use serde_json::Value;
use std::{process::Command, time::Duration};

/// The names `wsl.exe --list --quiet` prints. Older versions print UTF-16, which arrives here with its zero
/// bytes; a message instead of a list holds spaces, a name never does.
fn distros(listed: &str) -> Vec<String> {
    let listed = listed.replace(['\0', '\u{feff}', '\u{fffd}'], "");
    let names = listed.lines().map(str::trim);
    names
        .filter(|n| !n.is_empty() && !n.contains(char::is_whitespace))
        .map(str::to_owned)
        .collect()
}
/// The names of the WSL distros that run.
pub fn running_distros(halt: &super::Halt) -> Vec<String> {
    let mut list = Command::new("wsl.exe");
    list.args(["--list", "--running", "--quiet"])
        .env("WSL_UTF8", "1");
    match halt.output(&mut list, "", Duration::from_secs(10)) {
        Some((0, text)) => distros(&text),
        _ => Vec::new(),
    }
}
/// Distro and user of BINDING (native-binding.json), else of the settings; None when that distro is not RUNNING.
#[cfg(any(windows, test))]
pub fn bound(
    binding: &Value,
    config: impl FnOnce() -> toml::Value,
    running: &[String],
) -> Option<(String, String)> {
    let set = |config: &toml::Value, path| {
        at(config, path)?
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let own = |key: &str| {
        binding[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (names, user) = match (own("distro"), own("linuxUser")) {
        (Some(distro), Some(user)) => (vec![distro], user),
        _ => {
            let config = config();
            let machine = set(&config, "bootstrap.dev_vm.machine_name");
            let names = [
                machine.map(|n| format!("podman-{n}")),
                set(&config, "bootstrap.dev_vm.wsl_distro"),
            ];
            let user = set(&config, "identity.username")?;
            (names.into_iter().flatten().collect(), user)
        }
    };
    let runs = |name: &String| running.iter().find(|r| r.eq_ignore_ascii_case(name));
    Some((names.iter().find_map(runs)?.clone(), user))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_running_distro_of_the_binding_or_the_settings_is_asked() {
        let utf16: Vec<u8> = "\u{feff}podman-Dev\r\nOther\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        for (listed, names) in [
            (
                String::from_utf8_lossy(&utf16).as_ref(),
                &["podman-Dev", "Other"][..],
            ),
            ("\u{feff}MiOS\n\n", &["MiOS"]),
            ("There are no running distributions.\r\n", &[]),
            ("", &[]),
        ] {
            assert_eq!(distros(listed), names, "{listed:?}");
        }
        let settings = "[identity]\nusername = 'me'\n[bootstrap.dev_vm]\nmachine_name = 'Dev'\nwsl_distro = 'MiOS'";
        let binding = json!({"distro": "Mine", "linuxUser": "op"});
        for (binding, settings, running, found) in [
            (&binding, settings, "Mine MiOS", Some(("Mine", "op"))),
            // Its distro is stopped: neither started nor replaced by another.
            (&binding, settings, "MiOS", None),
            (
                &Value::Null,
                settings,
                "mios podman-Dev",
                Some(("podman-Dev", "me")),
            ),
            (&Value::Null, settings, "mios", Some(("mios", "me"))),
            (
                &json!({"distro": "Mine"}),
                settings,
                "Mine MiOS",
                Some(("MiOS", "me")),
            ),
            (&Value::Null, settings, "Ubuntu", None),
            (&Value::Null, "", "MiOS", None),
        ] {
            let running: Vec<_> = running.split(' ').map(str::to_owned).collect();
            let got = bound(binding, || toml::from_str(settings).unwrap(), &running);
            let found = found.map(|(d, u)| (d.to_owned(), u.to_owned()));
            assert_eq!(got, found, "{binding} {running:?}");
        }
    }
}
