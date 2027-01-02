// AI-hint: Tests of how the input service is installed: its udev rules, its user unit, and the console bridge a login starts.
// AI-related: usr/lib/udev/rules.d/70-mios-input.rules, usr/lib/systemd/user/mios-inputd.service, usr/libexec/mios/mios-terminal
use crate::support::*;
use std::fs;

const RULES: &str = "usr/lib/udev/rules.d/70-mios-input.rules";
const UNIT: &str = "usr/lib/systemd/user/mios-inputd.service";

/// The properties udev ends up with for an event node of this name, read off the rules in order.
fn udev(rules: &str, name: &str) -> String {
    let mut set = Vec::new();
    for rule in rules.lines().filter(|line| line.starts_with("ATTRS{name}")) {
        let mut parts = rule.split(", ");
        let wanted = parts.next().unwrap().split('"').nth(1).unwrap();
        let hit = match wanted.strip_suffix('*') {
            Some(start) => name.starts_with(start),
            None => name == wanted,
        };
        if hit {
            for part in parts {
                if part.starts_with("GOTO=") {
                    return set.join(" ");
                }
                set.push(part.replace(['"', '{', '}'], "").replacen("ENV", "", 1));
            }
        }
    }
    set.join(" ")
}

/// Whether systemd gives up on a program that keeps failing at once.
fn gives_up(unit: &str) -> bool {
    let number = |section: &str, key: &str| -> u32 {
        let found = unit_values(unit, section, key);
        found.last().and_then(|v| v.parse().ok()).unwrap_or(0)
    };
    let starts = number("Unit", "StartLimitBurst");
    starts > 0 && number("Service", "RestartSec") * starts < number("Unit", "StartLimitIntervalSec")
}

/// What a login on a terminal runs: the end of the shipped mios-terminal, on a real terminal.
fn login(
    vt: &str,
    setting: &str,
    env: &[(&str, &str)],
) -> Result<String, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| dir.path().join(name).display().to_string();
    stand_in(
        dir.path(),
        "inputd",
        &format!(
            "#!/bin/sh\ncase \"$*\" in\nconsole-vt) {vt} ;;\n'console-bridge --help') ;;\n*) echo \"bridge: $*\" ;;\nesac\n"
        ),
    );
    stand_in(
        dir.path(),
        "get",
        &format!("#!/bin/sh\n[ \"$*\" = 'keybindings.global.controller.console bridge' ] && echo {setting}\n"),
    );
    stand_in(dir.path(), "tmux", "#!/bin/sh\necho \"tmux: $*\"\n");
    let whole = text("usr/libexec/mios/mios-terminal");
    let start = whole
        .find("# A local VT client runs under the native console bridge")
        .ok_or("mios-terminal has no console bridge part")?;
    let part = whole[start..]
        .replace("/usr/libexec/mios/mios-inputd", &at("inputd"))
        .replace("/usr/bin/mios-toml-get", &at("get"));
    let script = format!(
        "set -euo pipefail\n_mios_tmux={}\n_mios_terminal_config=(mios-human desk)\n_mios_app_popup=0\n_mios_launcher=0\n{part}",
        at("tmux")
    );
    write(&dir.path().join("login"), &script);
    let mut login = run("script").args(["-qec", &format!("bash {}", at("login")), "/dev/null"]);
    for (name, value) in env {
        login = login.env(name, value);
    }
    Ok(login.ok()?.replace('\r', "").trim().to_string())
}

const CASES: &[Case] = &[
    (
        "udev shows the input service's devices to the right readers",
        || {
            let rules = text(RULES);
            const HIDDEN: &str = "LIBINPUT_IGNORE_DEVICE=1";
            for (name, wanted, unwanted) in [
                ("mios-vctl-pointer", "ID_INPUT_MOUSE=1 TAG+=uaccess", HIDDEN),
                (
                    "mios-vctl-keyboard",
                    "ID_INPUT_KEYBOARD=1 ID_INPUT_KEY=1 TAG+=uaccess",
                    HIDDEN,
                ),
                ("mios-vctl-touchpad-1", "ID_INPUT_TOUCHPAD=1", HIDDEN),
                (
                    "mios-vctl-gamepad",
                    "ID_INPUT_JOYSTICK=1 LIBINPUT_IGNORE_DEVICE=1",
                    "KEYBOARD",
                ),
                (
                    "mios-input-fixture-pad",
                    "ID_INPUT_JOYSTICK= ID_INPUT= LIBINPUT_IGNORE_DEVICE=1",
                    "uaccess",
                ),
            ] {
                let got = udev(rules, name);
                has(&got, &[wanted]).map_err(|e| format!("{name}: {e} in {got}"))?;
                lacks(&got, &[unwanted]).map_err(|e| format!("{name}: {e} in {got}"))?;
            }
            // Behind the rule for every other device the keyboard would be hidden.
            let mut lines: Vec<_> = rules.lines().collect();
            let keyboard = lines
                .iter()
                .position(|l| l.contains("vctl-keyboard"))
                .unwrap();
            let line = lines.remove(keyboard);
            lines.push(line);
            has(&udev(&lines.join("\n"), "mios-vctl-keyboard"), &[HIDDEN])
        },
    ),
    ("udev accepts the input rules", || {
        if !installed("udevadm") {
            return skip("udevadm is not installed");
        }
        run("udevadm").args(["verify", RULES]).ok().map(drop)
    }),
    (
        "the input service stops trying when it keeps failing",
        || {
            let unit = text(UNIT);
            assert_eq!(unit_values(unit, "Service", "Restart"), ["on-failure"]);
            // No other owner of the pads takes over when it stops.
            let helpers = [("Unit", "OnFailure"), ("Service", "ExecStopPost")];
            for (section, key) in helpers {
                assert!(unit_values(unit, section, key).is_empty(), "{key}");
            }
            assert!(
                gives_up(unit),
                "five starts take longer than the interval that counts them"
            );
            assert!(!gives_up(&unit.replace("RestartSec=3", "RestartSec=30")));
            Ok(())
        },
    ),
    (
        "every user gets the input service, with or without the desktop",
        || {
            if !installed("systemctl") {
                return skip("systemctl is not installed");
            }
            let root = tree(&[UNIT, "usr/lib/systemd/user-preset/90-mios.preset"]);
            let at = root.path().display().to_string();
            run("systemctl")
                .args(["--root", &at, "--global", "preset", "mios-inputd.service"])
                .ok()?;
            let mut links = Vec::new();
            for target in fs::read_dir(root.path().join("etc/systemd/user"))? {
                for link in fs::read_dir(target?.path())? {
                    let link = link?.path();
                    links.push((
                        link.strip_prefix(root.path())?.display().to_string(),
                        fs::read_link(&link)?.display().to_string(),
                    ));
                }
            }
            assert_eq!(
                links,
                [(
                    "etc/systemd/user/default.target.wants/mios-inputd.service".to_string(),
                    "/usr/lib/systemd/user/mios-inputd.service".to_string()
                )]
            );
            Ok(())
        },
    ),
    (
        "a login on a console gets the bridge, any other login plain tmux",
        || {
            if !installed("script") {
                return skip("script (util-linux) is not installed");
            }
            const PLAIN: &str = "-L mios-human attach-session -t =desk";
            let bridged = login("echo 7", "true", &[])?;
            has(&bridged, &["bridge: console-bridge --vt 7 -- ", PLAIN])?;
            for (vt, setting, env) in [
                ("echo no VT here >&2; exit 1", "true", &[][..]),
                ("echo pts/3", "true", &[]),
                ("echo 7", "false", &[]),
                ("echo 7", "true", &[("MIOS_CONSOLE_BRIDGE", "1")]),
            ] {
                assert_eq!(
                    login(vt, setting, env)?,
                    format!("tmux: {PLAIN}"),
                    "{vt} {setting}"
                );
            }
            Ok(())
        },
    ),
];

#[test]
fn controller_inputd() {
    table(CASES);
}
