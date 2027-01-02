// AI-hint: Tests of GPU routing, assignment and hot-plug, and of what GameMode pauses.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/audio_video_gpu.rs, usr/lib/udev/rules.d/99-mios-egpu.rules, usr/libexec/mios/mios-greeter-session, etc/gamemode.ini, usr/share/polkit-1/rules.d/50-mios-gamemode.rules
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
};

const SETTINGS: &str = "usr/share/mios/mios.toml";

/// Units GameMode must leave running, whatever the settings say.
const PROTECTED: &[&str] = &[
    "k3s.service",
    "k3s-agent.service",
    "mios-k3s.service",
    "mios-k3s-cluster-config.service",
    "mios-system-pod.service",
    "tailscaled.service",
    "sshd.service",
    "NetworkManager.service",
    "mios-login-db.service",
    "mios-pgvector.service",
    "mios-agent-pipe.service",
    "greetd.service",
    "mios-inputd.service",
    "pipewire.service",
    "wireplumber.service",
    "mios-shell.service",
    "mios-framerate.service",
];

/// Loads the polkit rule and prints its answer to each request on standard input.
const POLKIT: &str = r#"
const fs = require("fs");
let rule;
const polkit = { Result: { YES: "yes" }, addRule: (f) => { rule = f; } };
new Function("polkit", fs.readFileSync(process.argv[1], "utf8"))(polkit);
const requests = JSON.parse(fs.readFileSync(0, "utf8"));
console.log(JSON.stringify(requests.map(([groups, seated, id, unit, verb]) => rule(
  { id, lookup: (key) => ({ unit, verb })[key] },
  { active: seated, local: seated, isInGroup: (group) => groups.split(" ").includes(group) },
) ?? "no")));
"#;

/// A boot entry as the installer leaves it, reserving the dGPU for virtual machines.
const BOOT_ENTRY: &str = "title Fedora Linux
linux /vmlinuz-1
initrd /initramfs-1.img
options root=/dev/mapper/root ro quiet fbcon=map:0 amd_iommu=on rd.driver.pre=vfio-pci vfio-pci.ids=10de:2684,10de:22ba $tuned_params
";

/// Renders the boot entries from BOOT_ENTRY into `root`; `check` only compares them.
fn boot_entries(root: &Path, check: bool) -> Run {
    let run = native("mios-gen")
        .args(["render-hyprland", "--root"])
        .args([root])
        .args(["--boot-entry"])
        .args([root.join("source.conf")]);
    if check {
        run.args(["--check"])
    } else {
        run
    }
}

/// The kernel arguments of a rendered boot entry.
fn kernel_args(root: &Path, profile: &str) -> Vec<String> {
    let path = format!("boot/loader/entries/mios-desktop-{profile}.conf");
    let entry = fs::read_to_string(root.join(path)).unwrap();
    let options = entry.lines().find_map(|l| l.strip_prefix("options "));
    options.unwrap().split(' ').map(String::from).collect()
}

/// The greeter launcher with a stand-in compositor and terminal around the real host of the text greeter.
/// The greeter prints whether the terminal ran it and whether it is the launcher's own process, then exits.
fn greeter(cage: &str, card: &str, exit: i32) -> Result<Done, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let at = |name: &str| -> PathBuf { dir.path().join(name) };
    let _greetd = UnixListener::bind(at("greetd.sock"))?;
    write(&at("terminal.toml"), "");
    let stand_ins = [
        (
            "cage",
            "#!/bin/sh\necho \"cage on $WLR_DRM_DEVICES\"\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
        ),
        (
            "terminal",
            "#!/bin/sh\n[ \"$1 $3\" = \"--config-file -e\" ] || exit 9\nshift 3\nHOSTED=yes exec \"$@\"\n",
        ),
        ("logger", "#!/bin/sh\n"),
        (
            "host",
            "#!/bin/sh\nexec bash tools/lib/native.sh mios-gen \"$@\"\n",
        ),
        (
            "greeter",
            "#!/bin/sh\n[ \"$$\" = \"$(cat \"$0.pid\")\" ] && own=yes\necho \"greeter hosted=$HOSTED own=$own args=$*\"\nexit \"$EXIT\"\n",
        ),
    ];
    for (name, script) in stand_ins {
        stand_in(dir.path(), name, script);
    }
    let cage = if cage.is_empty() {
        at("cage")
    } else {
        cage.into()
    };
    run("sh")
        .args(["-c", "echo $$ > \"$0\"; exec sh \"$@\""])
        .args([
            at("greeter.pid"),
            "usr/libexec/mios/mios-greeter-session".into(),
        ])
        .args(["--client", "terminal", "--drm-device", card, "--terminal"])
        .args([at("terminal"), "--terminal-config".into()])
        .args([at("terminal.toml"), "--".into(), at("greeter")])
        .args(["--cmd", "a session"])
        .path_first(dir.path())
        .env("XDG_RUNTIME_DIR", dir.path())
        .env("GREETD_SOCK", at("greetd.sock"))
        .env("MIOS_GREETER_CAGE", cage)
        .env("MIOS_GREETER_HOST_CHILD", at("host"))
        .env("MIOS_GREETER_DRY_RUN", "1")
        .env("EXIT", exit.to_string())
        .done()
}

pub const CASES: &[Case] = &[
    (
        "a plugged or unplugged GPU refreshes the container device files",
        || {
            let rules = text("usr/lib/udev/rules.d/99-mios-egpu.rules");
            let rule = regex::Regex::new(
                r#"(?m)^ACTION=="(\w+)", SUBSYSTEM=="pci", ATTR\{class\}=="(\w+)", RUN\+="(\S+) (\w+) %p"$"#,
            )?;
            let (mut events, mut programs) = (BTreeSet::new(), BTreeSet::new());
            for found in rule.captures_iter(rules) {
                let [action, class, program, told] = found.extract().1;
                assert_eq!(action, told, "{class}");
                events.insert((class, action));
                programs.insert(program);
            }
            // VGA, 3D and other display controllers, and accelerators.
            let classes = ["0x030000", "0x030200", "0x038000", "0x120000"];
            let wanted = classes
                .into_iter()
                .flat_map(|c| [(c, "add"), (c, "remove")]);
            assert_eq!(events, wanted.collect());
            assert_eq!(
                Vec::from_iter(programs),
                ["/usr/libexec/mios/mios-egpu-hotplug"]
            );
            assert_eq!(
                fs::read_link(repo().join("usr/libexec/mios/mios-egpu-hotplug"))?,
                Path::new("../../bin/miosd")
            );
            has(rules, &["\nACTION==\"add\", SUBSYSTEM==\"thunderbolt\", ATTR{authorized}==\"0\", ATTR{authorized}=\"1\"\n"])?;

            let device = "/devices/pci0000:00/0000:00:01.0/0000:01:00.0";
            for action in ["add", "remove"] {
                let told = miosd("mios-egpu-hotplug").args([action, device, "--dry-run", "--json"]);
                let told: Value = serde_json::from_str(&told.ok()?)?;
                let got = ["status", "action", "devpath", "cdi_triggered"].map(|key| &told[key]);
                assert_eq!(json!(got), json!(["success", action, device, true]));
            }
            Ok(())
        },
    ),
    (
        "GameMode pauses the listed units and never a protected one",
        || {
            let offload = |key| setting(&["gaming", "offload", key]);
            assert_eq!(offload("enabled").as_bool(), Some(true));
            let overlay = offload("overlay_path").as_str().unwrap();
            assert_eq!(overlay, "/etc/mios/mios.d/98-gamemode-offload.toml");
            let listed = json!(offload("quiesce_system_units"));
            let mut units = listed.as_array().unwrap().clone();
            assert!(!units.is_empty());
            units.extend(PROTECTED.iter().map(|unit| json!(unit)));

            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name);
            let table = format!(
                "[gaming.offload]\nquiesce_system_units = {}\n",
                json!(units)
            );
            write(&at("etc/mios/mios.toml"), &table);
            let running =
                "#!/bin/sh\nprintf 'LoadState=loaded\\nActiveState=active\\nSubState=running\\n'\n";
            let systemctl = stand_in(dir.path(), "systemctl", running);
            write(&at("state/gamemode.placed"), "");
            miosd("mios-gamemode-helper")
                .args(["start", "--dry-run", "--root"])
                .args([dir.path(), "--proc-root".as_ref(), &at("proc")])
                .args(["--state-dir".into(), at("state")])
                .args(["--overlay-path".into(), at("overlay.toml")])
                .args(["--mesh-lanes-path".into(), at("mesh.toml")])
                .args(["--systemctl".into(), systemctl])
                .ok()?;
            let status = fs::read_to_string(at("state/gamemode-status.json"))?;
            let status: Value = serde_json::from_str(&status)?;
            assert_eq!(status["skipped_protected"], json!(PROTECTED));
            let paused = status["paused_units"].as_array().unwrap();
            let paused: Vec<_> = paused.iter().map(|row| &row["unit"]).collect();
            assert_eq!(json!(paused), listed);
            Ok(())
        },
    ),
    (
        "GameMode waits for a game window and spares chat apps",
        || {
            let offload = |key| setting(&["gaming", "offload", key]);
            assert_eq!(offload("require_placement").as_bool(), Some(true));
            let stamp = offload("placed_stamp").as_str();
            assert_eq!(stamp, Some("/run/mios-power/gamemode.placed"));
            let names = |key| offload(key).to_string().to_lowercase();
            has(
                &names("preserved_process_names"),
                &["\"discord\"", "\"chatgpt\""],
            )?;
            lacks(
                &names("bg_process_names"),
                &["discord", "chatgpt", "vesktop"],
            )
        },
    ),
    (
        "game handling takes no controller and no cluster node",
        || {
            let port = "src/mios-rs/mios-runtime/src/port";
            let placement = text("src/mios-rs/miosd/src/placement.rs");
            lacks(
                placement,
                &["EVIOCGRAB", "zram", "drop_caches", "compact_memory"],
            )?;
            for source in ["mios_gamemode_helper", "mios_flatpak_lockdown"] {
                let source = text(&format!("{port}/{source}.rs"));
                let cluster = ["kubectl", "etcdctl", "systemctl mask", "mask k3s"];
                lacks(source, &["EVIOCGRAB", "/dev/input", "uinput"])?;
                lacks(source, &cluster)?;
            }
            Ok(())
        },
    ),
    ("GameMode tunes the machine and calls the MiOS hook", || {
        let ini = text("etc/gamemode.ini");
        for (section, key, want) in [
            ("general", "desiredgov", "performance"),
            ("general", "igpu_power_threshold", "-1"),
            ("general", "disable_splitlock", "1"),
            ("general", "inhibit_screensaver", "1"),
            ("custom", "start", "/usr/libexec/mios/mios-gamemode start"),
            ("custom", "end", "/usr/libexec/mios/mios-gamemode end"),
        ] {
            assert_eq!(unit_values(ini, section, key), [want], "{key}");
        }
        assert!(repo().join("usr/libexec/mios/mios-gamemode").is_file());
        Ok(())
    }),
    (
        "only gamers and local administrators switch GameMode without a password",
        || {
            if !installed("node") {
                return skip("node is not installed");
            }
            let (units, helper) = (
                "org.freedesktop.systemd1.manage-units",
                "com.feralinteractive.GameMode.cpu-helper",
            );
            let (start, end) = ("mios-gamemode-start.service", "mios-gamemode-end.service");
            // Groups, whether at the machine in an active session, action, unit, verb.
            let requests = [
                ("gamemode", false, units, start, "start", "yes"),
                ("gamemode", false, units, end, "restart", "yes"),
                ("gamemode", false, helper, "", "", "yes"),
                ("wheel", true, units, end, "start", "yes"),
                ("wheel", false, units, end, "start", "no"),
                ("users", true, units, start, "start", "no"),
                ("users", true, helper, "", "", "no"),
                ("gamemode", true, units, start, "stop", "no"),
                ("gamemode", true, units, "sshd.service", "restart", "no"),
                (
                    "gamemode",
                    true,
                    "org.freedesktop.login1.reboot",
                    "",
                    "",
                    "no",
                ),
            ];
            let asked = requests
                .map(|(groups, seated, id, unit, verb, _)| json!([groups, seated, id, unit, verb]));
            let rule = "usr/share/polkit-1/rules.d/50-mios-gamemode.rules";
            let said = run("node")
                .args(["-e", POLKIT, rule])
                .input(&json!(asked).to_string())
                .ok()?;
            assert_eq!(
                serde_json::from_str::<Value>(&said)?,
                json!(requests.map(|row| row.5))
            );
            Ok(())
        },
    ),
    (
        "the VFIO tool reports and edits the devices set aside for virtual machines",
        || {
            let dir = tempfile::tempdir()?;
            let at = |name: &str| dir.path().join(name);
            let conf = at("etc/modprobe.d/vfio.conf");
            fs::create_dir_all(at("sys/kernel/iommu_groups/1"))?;
            write(&at("proc/modules"), "vfio 1 0 - Live 0x0\n");
            write(&conf, "options vfio-pci ids=10de:1b80,10de:10f0\n");
            let vfio = |args: &[&str]| {
                native("miosd")
                    .args(["vfio", "--root"])
                    .args([dir.path()])
                    .args(args)
            };
            let report = |ids: &str| {
                format!(
            "==> IOMMU\n    enabled groups)\n\n==> VFIO kernel modules\n    vfio\n\n==> Configured passthrough IDs\n{ids}\n==> Currently bound to vfio-pci\n\n"
        )
            };
            assert_eq!(
                vfio(&["check"]).ok()?,
                report("    10de:1b80\n    10de:10f0\n")
            );
            assert_eq!(vfio(&["toggle", "--add", "nonsense"]).done()?.code, 2);
            assert_eq!(
                vfio(&["check"]).ok()?,
                report("    10de:1b80\n    10de:10f0\n")
            );
            vfio(&["config", "--ids", "1002:abcd"]).ok()?;
            assert_eq!(
                vfio(&["toggle", "--status"]).ok()?,
                report("    1002:abcd\n")
            );

            // The two old script names hand everything to it.
            for name in ["check", "toggle"] {
                let shown = run("bash")
                    .args([
                        "-c",
                        "exec() { echo \"$*\"; }; . \"$0\"",
                        &format!("usr/libexec/mios/vfio-{name}.sh"),
                        "--a",
                        "b",
                    ])
                    .ok()?;
                assert_eq!(
                    shown,
                    format!("/usr/libexec/mios/miosd vfio {name} --a b\n")
                );
            }
            Ok(())
        },
    ),
    (
        "the console follows the GPU of the chosen boot entry",
        || {
            let dir = tree(&[SETTINGS]);
            let root = dir.path();
            write(&root.join("source.conf"), BOOT_ENTRY);
            boot_entries(root, false).ok()?;
            boot_entries(root, true).ok()?;
            let console = |profile| {
                let mut args = kernel_args(root, profile);
                args.retain(|arg| arg.starts_with("fbcon=") || arg.starts_with("video="));
                args
            };
            // The stale map of the source entry is replaced, not repeated.
            assert_eq!(console("dgpu"), ["fbcon=map:10"]);
            // The iGPU entry is the source entry plus its own name.
            let options = BOOT_ENTRY.lines().find_map(|l| l.strip_prefix("options "));
            let igpu = format!("{} mios.desktop.gpu=igpu", options.unwrap());
            assert_eq!(kernel_args(root, "igpu").join(" "), igpu);
            let session = |key| setting(&["desktop", "hyprland", "hardware_profiles", "dgpu", key]);
            assert_eq!(session("include_other_devices").as_bool(), Some(false));

            let path = root.join("boot/loader/entries/mios-desktop-dgpu.conf");
            let stale = fs::read_to_string(&path)?.replace("fbcon=map:10", "fbcon=map:0");
            fs::write(&path, stale)?;
            assert_ne!(boot_entries(root, true).done()?.code, 0, "a stale entry");
            Ok(())
        },
    ),
    ("a nested desktop renders where the settings say", || {
        let auto = "\nrender_node = \"auto\"";
        assert_eq!(text(SETTINGS).matches(auto).count(), 1);
        let plan = |node: &str| {
            let dir = tempfile::tempdir().unwrap();
            let chosen = format!("\nrender_node = \"{node}\"");
            write(
                &dir.path().join(SETTINGS),
                &text(SETTINGS).replace(auto, &chosen),
            );
            let args = ["--layout", "pip", "--no-devices", "--plan"];
            let run = native("mios-gen")
                .args(["nested-session", "--root"])
                .args([dir.path()])
                .args(args)
                .env("XDG_RUNTIME_DIR", dir.path())
                .env("MIOS_DESKTOP_HARDWARE_PROFILE", "dgpu");
            (dir, run)
        };
        for mode in ["software", "inherit"] {
            let (_dir, run) = plan(mode);
            let told: Value = serde_json::from_str(&run.ok()?)?;
            let got = ["policy", "mode"].map(|key| &told["render"][key]);
            assert_eq!(got, [mode, mode]);
        }
        // A card can also drive a display; only a render node may be named.
        let (_dir, run) = plan("/dev/dri/card0");
        run.refused("desktop.nested.render_node \"/dev/dri/card0\" must be")?;
        Ok(())
    }),
    (
        "the text greeter runs on the chosen GPU, or on the console when it cannot",
        || {
            // Compositor, card, how the hosted greeter ends; what the launcher says, and who ran the greeter.
            let (hosted, console) = ("hosted=yes own=", "hosted= own=yes");
            for (cage, card, exit, says, runs) in [
                (
                    "",
                    "/dev/null",
                    0,
                    "greetd accepted the session",
                    &[hosted][..],
                ),
                (
                    "",
                    "/dev/null",
                    3,
                    "(status 3, state 'exit 3')",
                    &[hosted, console],
                ),
                (
                    "/bin/false",
                    "/dev/null",
                    4,
                    "(status 1, state 'none')",
                    &[console],
                ),
                (
                    "",
                    "/nonexistent/card9",
                    5,
                    "/nonexistent/card9 is not a character device",
                    &[console],
                ),
            ] {
                let done = greeter(cage, card, exit)?;
                assert!(done.err.contains(says), "{cage} {card}: {done:?}");
                let ran: Vec<_> = done
                    .out
                    .lines()
                    .filter(|l| l.starts_with("greeter"))
                    .collect();
                let want: Vec<_> = runs
                    .iter()
                    .map(|by| format!("greeter {by} args=--cmd a session"))
                    .collect();
                assert_eq!(ran, want, "{cage} {card}");
                assert_eq!(done.code, exit, "{cage} {card}");
                assert_eq!(
                    done.err.contains("starting text greeter"),
                    exit != 0,
                    "{done:?}"
                );
                assert_eq!(done.out.contains("cage on /dev/null\n"), runs[0] == hosted);
            }
            Ok(())
        },
    ),
];
