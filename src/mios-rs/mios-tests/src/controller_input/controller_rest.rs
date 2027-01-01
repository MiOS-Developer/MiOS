// AI-hint: Tests of the glass keyboard's shell functions, USBGuard's rules and accounts, and the Bluetooth settings entry.
// AI-related: usr/share/mios/quickshell/OskPresentation.qml, usr/share/mios/quickshell/OskBridge.qml, usr/lib/usbguard/usbguard-daemon.conf, usr/lib/systemd/user/mios-gnome-rfkill.service
use crate::support::*;
use std::fs;

const DAEMON: &str = "usr/lib/usbguard/usbguard-daemon.conf";
const RULES: &str = "etc/usbguard/rules.conf";

/// What of USBGuard's shipped files gives away more than it may.
fn too_open(rules: &str, daemon: &str) -> Vec<String> {
    let blanket =
        regex::Regex::new(r"(?i)^allow (id 045e:|.*ff:47:d0|with-interface .*ff:\*:)").unwrap();
    let mut wrong: Vec<String> = rules
        .lines()
        .filter(|rule| blanket.is_match(rule))
        .map(String::from)
        .collect();
    for (key, want) in [
        ("ImplicitPolicyTarget", "block"),
        ("IPCAllowedUsers", "root"),
        // A group named here gets every right, whatever its file in IPCAccessControl.d says.
        ("IPCAllowedGroups", ""),
    ] {
        let set: Vec<_> = daemon
            .lines()
            .filter_map(|line| line.strip_prefix(key)?.strip_prefix('='))
            .collect();
        if set != [want] {
            wrong.push(format!("{key}={set:?}"));
        }
    }
    wrong
}

/// The real USBGuard daemon with the shipped settings, in namespaces where it sees no USB device, no
/// network and three accounts of its own. A rule that does not parse tells whether changing is allowed.
const ASK_DAEMON: &str = r#"
cd "$1"
mkdir -p bus/usb/devices acl
printf '%s\n' root:x:0:0::/:/bin/sh keeper:x:4001:4001::/:/bin/sh helper:x:4002:4002::/:/bin/sh guest:x:4003:4003::/:/bin/sh >passwd
printf '%s\n' root:x:0: wheel:x:10:keeper,helper keeper:x:4001: helper:x:4002: guest:x:4003: >group
mount --bind bus /sys/bus
mount --bind passwd /etc/passwd
mount --bind group /etc/group
ip link set lo up || true
usbguard-daemon -K -P -c "$1/daemon.conf" -l "$1/log" &
for _ in $(seq 50); do usbguard list-rules >/dev/null 2>&1 && break; sleep 0.1; done
as() { setpriv --reuid "$1" --regid "$1" --groups "$2" usbguard "${@:3}" 2>&1 | tr '\n' ' '; echo; }
as 4001 10 append-rule 'not a rule'
as 4002 10 append-rule 'not a rule'
as 4002 10 list-rules
as 4003 4003 list-rules
"#;

const CASES: &[Case] = &[
    (
        "the glass keyboard opens, takes the controller and types as its shell functions say",
        || {
            if !installed("node") {
                return skip("node is not installed");
            }
            let files = [
                "OskPresentation",
                "OskBridge",
                "Config",
                "Sidebar",
                "KeyboardLayout",
                "VirtualKeyboard",
            ];
            let sources =
                files.map(|name| (name, text(&format!("usr/share/mios/quickshell/{name}.qml"))));
            let sources = serde_json::to_string(
                &sources
                    .into_iter()
                    .collect::<std::collections::HashMap<_, _>>(),
            )?;
            run("node")
                .args(["-"])
                .input(&format!(
                    "const qml = {sources}\n{}",
                    include_str!("osk.js")
                ))
                .ok()?;
            has(
                text("usr/share/mios/quickshell/Config.qml"),
                &[
                    "local: oskBridge.local",
                    "physicalKeyboard: oskBridge.physicalKeyboard",
                    "fieldActive: oskBridge.fieldActive",
                    "manual: shellRoot.oskManual",
                    "dismissed: shellRoot.oskDismissed",
                    "oskShown: oskPresentation.shown",
                    "target: \"osk\"",
                ],
            )
        },
    ),
    (
        "usbguard blocks unknown devices, and only root and the owner may change that",
        || {
            let (rules, daemon) = (text(RULES), text(DAEMON));
            assert_eq!(too_open(rules, daemon), [""; 0]);
            for rule in [
                "allow id 045e:0b12",
                "allow with-interface { ff:47:d0 }",
                "allow with-interface match-all { 03:*:* ff:*:* }",
            ] {
                assert_eq!(too_open(&format!("{rules}\n{rule}\n"), daemon), [rule]);
            }
            for (from, to) in [
                ("\nIPCAllowedGroups=\n", "\nIPCAllowedGroups=wheel\n"),
                ("\nIPCAllowedUsers=root\n", "\nIPCAllowedUsers=root guest\n"),
                (
                    "\nImplicitPolicyTarget=block\n",
                    "\nImplicitPolicyTarget=allow\n",
                ),
            ] {
                assert_eq!(too_open(rules, &daemon.replace(from, to)).len(), 1, "{to}");
            }
            has(rules, &["\nallow with-interface match-all { 03:*:* }\n"])?;
            let unit = text("usr/lib/systemd/system/usbguard.service.d/10-mios-vendor-config.conf");
            assert_eq!(
                unit_values(unit, "Service", "ExecStartPre"),
                ["-/usr/libexec/mios/mios-usbguard --install-owner-ipc"]
            );
            Ok(())
        },
    ),
    (
        "shared usb approvals are for the account that identity.username names",
        || {
            let dir = tempfile::tempdir()?;
            let vendor = dir.path().join("mios.toml");
            fs::write(&vendor, "[identity]\nusername = \"no-such-owner\"\n")?;
            miosd("mios-usbguard")
                .args(["--sync-peers"])
                .env("MIOS_VENDOR_TOML", &vendor)
                .env("MIOS_HOST_TOML", dir.path().join("none.toml"))
                .refused("the owner's account \"no-such-owner\" is absent")?;
            Ok(())
        },
    ),
    (
        "the usbguard daemon lets the owner change rules, wheel read them and others nothing",
        || {
            let tools = ["usbguard-daemon", "usbguard", "unshare", "setpriv", "ip"];
            if let Some(missing) = tools.iter().find(|tool| !installed(tool)) {
                return skip(format!("{missing} is not installed"));
            }
            if run("unshare")
                .args(["--mount", "--net", "--pid", "--fork", "true"])
                .done()?
                .code
                != 0
            {
                return skip("this needs root");
            }
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name).display().to_string();
            let mut daemon = text(DAEMON).to_owned();
            for (key, from, to) in [
                ("RuleFile", "/etc/usbguard/rules.conf", at("rules.conf")),
                ("RuleFolder", "/etc/usbguard/rules.d/", at("rules.d/")),
                (
                    "IPCAccessControlFiles",
                    "/etc/usbguard/IPCAccessControl.d/",
                    at("acl/"),
                ),
                (
                    "AuditFilePath",
                    "/var/log/usbguard/usbguard-audit.log",
                    at("audit.log"),
                ),
            ] {
                let line = format!("\n{key}={from}\n");
                assert!(daemon.contains(&line), "{line}");
                daemon = daemon.replace(&line, &format!("\n{key}={to}\n"));
            }
            fs::create_dir(dir.path().join("rules.d"))?;
            fs::write(dir.path().join("daemon.conf"), daemon)?;
            fs::write(dir.path().join("rules.conf"), "allow id 1d6b:0002\n")?;
            fs::write(
                dir.path().join("mios.toml"),
                "[identity]\nusername = \"keeper\"\n",
            )?;
            miosd("mios-usbguard")
                .args(["--install-owner-ipc"])
                .env("MIOS_USBGUARD_IPC_DIR", at("acl"))
                .env("MIOS_VENDOR_TOML", at("mios.toml"))
                .env("MIOS_HOST_TOML", at("none.toml"))
                .env("MIOS_USER_TOML", at("none.toml"))
                .ok()?;
            let said = run("unshare")
                .args([
                    "--mount",
                    "--net",
                    "--pid",
                    "--fork",
                    "--kill-child",
                    "--mount-proc",
                    "bash",
                    "-euc",
                ])
                .args([ASK_DAEMON, "ask", &at("")])
                .ok()?;
            let log = fs::read_to_string(dir.path().join("log")).unwrap_or_default();
            let said: Vec<_> = said.lines().collect();
            assert_eq!(said.len(), 4, "{said:?} {log}");
            for (said, want) in said.iter().zip([
                "RuleParserError",
                "Permission denied",
                "allow id 1d6b:0002",
                "Operation not permitted",
            ]) {
                assert!(said.contains(want), "{want}: {said} {log}");
            }
            Ok(())
        },
    ),
    (
        "bluetooth settings open on Hyprland, and only with a radio switch",
        || {
            let unit = text("usr/lib/systemd/user/mios-gnome-rfkill.service");
            for (section, key, want) in [
                ("Unit", "ConditionPathExists", "/dev/rfkill"),
                (
                    "Unit",
                    "ConditionEnvironment",
                    "XDG_CURRENT_DESKTOP=Hyprland",
                ),
                ("Service", "ExecStart", "/usr/libexec/gsd-rfkill"),
                ("Service", "ExecCondition", "/usr/bin/test -c /dev/rfkill"),
            ] {
                assert!(
                    unit_values(unit, section, key).contains(&want),
                    "{key}={want}"
                );
            }
            let settings = "/usr/libexec/mios/mios-bluetooth settings";
            for (key, want) in [
                ("exec_cmd", settings),
                ("only_show_in", "Hyprland;GNOME;Phosh;Unity;"),
            ] {
                let entry = setting(&["desktop", "launchers", "mios-bluetooth", key]);
                assert_eq!(entry.as_str(), Some(want), "{key}");
            }
            assert_eq!(
                setting(&["desktop", "topbar", "commands", "bluetooth"]).as_str(),
                Some(settings)
            );
            has(
                text("usr/share/mios/quickshell/PanelWindow.qml"),
                &["{ key: \"bluetooth\""],
            )
        },
    ),
    (
        "the session loses the raw node of a pad that mios-inputd owns",
        || {
            let rules = text("usr/lib/udev/rules.d/72-mios-input-hidraw.rules");
            let rules: Vec<_> = rules
                .lines()
                .filter(|line| !line.starts_with('#'))
                .collect();
            let at = |start: &str| rules.iter().position(|line| line.starts_with(start));
            let asked = at("IMPORT{program}=\"/usr/libexec/mios/mios-inputd hidraw-claim /sys%p\"");
            let taken = at("ENV{MIOS_INPUTD_HIDRAW}==\"owned\", ");
            assert!(asked.is_some() && asked < taken, "{asked:?} {taken:?}");
            has(
                rules[taken.unwrap()],
                &[
                    "OWNER=\"root\", GROUP=\"mios-input\", MODE=\"0660\"",
                    "TAG-=\"uaccess\"",
                    "setfacl -b $env{DEVNAME}",
                ],
            )?;
            // The pad's event nodes go the same way, before the seat gets its rights.
            let event = rules
                .iter()
                .find(|line| line.contains("ENV{MIOS_INPUTD_EVENT}==\"owned\""));
            has(
                event.unwrap(),
                &["KERNEL==\"event*|js*\"", "TAG-=\"uaccess\""],
            )?;
            Ok(())
        },
    ),
];
#[test]
fn controller_rest() {
    table(CASES);
}
