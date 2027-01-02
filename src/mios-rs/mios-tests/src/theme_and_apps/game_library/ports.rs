// AI-hint: Tests of a game with two ways to run, emulated or as an installed port: what has to be there, the question, the first run, and the gamepad the port gets.
// AI-related: src/mios-rs/mios-tests/src/theme_and_apps/game_library.rs, src/mios-rs/mios-runtime/src/port/mios_game_catalogue/choice.rs, usr/share/mios/quickshell/PlayMode.qml
use super::*;

pub(super) const PORT: &str = "n64:CZLE";
const ROM: &str = "n64/z64/Cart/Cart.z64";
const WORK: &str = "home/.local/share/mios/native-ports/ship";
pub(super) const N64_CORE: &str = "/usr/lib64/libretro/mupen64plus_libretro.so";
const APP: &str = "/opt/mios/games/ship/1.2.3/Ship.appimage";
const PROGRAM: &str = r#"#!/bin/bash
printf '%s\n' "$PWD" "$SHIP_HOME" "$(umask)" "${1-}"
env | grep ^SDL_ | sort
"#;

/// A cartridge with an installed port.
pub(super) fn machine() -> Outcome<Machine> {
    let mut machine = Machine::host()?;
    let rom = [&[0x80, 0x37, 0x12, 0x40][..], &[0; 55], b"CZLE\x01"].concat();
    machine.file(
        "n64/z64/Cart/.native/ship/linux-x86_64/ship.zip",
        b"package",
    )?;
    machine.file(
        "n64/z64/Cart/.native/ship/linux-x86_64/ship.appimage",
        PROGRAM.as_bytes(),
    )?;
    machine.only("n64", "CZLE", ROM, &rom)?;
    machine.tree.put("app", PROGRAM);
    machine.root(&format!(
        "mount -t tmpfs -o mode=755 none /opt; mkdir -p /opt/mios/games/ship/1.2.3; install -m755 @/app {APP}"
    ))?;
    let port = format!(
        r#"
[gaming.catalogue.native_ports."{PORT}"]
disc = 1
label = "Sample"
rom_sha256 = "{}"
project = "ship"
release = "1.2.3"
appimage = "Ship.appimage"
appimage_sha256 = "{}"
package = "ship.zip"
package_sha256 = "{}"
data = "ship.o2r"
fullscreen = true
config = "ship.json"
[gaming.catalogue.mounts.smb]"#,
        sha(rom),
        sha(PROGRAM),
        sha("package"),
    );
    machine.set("\n[gaming.catalogue.mounts.smb]", &port);
    machine.write_records();
    machine.layer()?;
    machine.answer("native");
    Ok(machine)
}
impl Machine {
    fn answer(&self, mode: &str) {
        self.tree
            .put("picked", &format!("printf {mode} > \"$MIOS_PLAY_REPLY\""));
    }
    fn play(&self) -> Run {
        self.person(&["--game-id", PORT])
            .env("WAYLAND_DISPLAY", "x")
    }
    fn modes(&self) -> Outcome<Value> {
        let said = self.person(&["--game-id", PORT, "--check"]).ok()?;
        Ok(serde_json::from_str(&said)?)
    }
    /// Changes the vendor's settings for one check.
    fn vendor(&self, from: &str, to: &str, check: impl FnOnce() -> Check) -> Check {
        let whole = self.tree.get("ops/vendor.toml");
        let new = whole.replace(from, to);
        assert_ne!(new, whole, "{from}");
        self.tree.put("ops/vendor.toml", &new);
        check().map_err(|e| format!("{from} -> {to}: {e}"))?;
        self.tree.put("ops/vendor.toml", &whole);
        Ok(())
    }
}

/// The files of the kernel and of mios-inputd for a virtual pad: `event11` is the one of the real `event7`.
const PADS: &str = r#"
mount -t tmpfs -o mode=755 none /run
mount -t tmpfs -o mode=755 none /sys
mount --rbind /dev/shm /mnt
mount -t tmpfs -o mode=755 none /dev
mkdir /dev/shm
mount --move /mnt /dev/shm
for device in null:3 zero:5 urandom:9; do mknod -m 666 /dev/${device%:*} c 1 ${device#*:}; done
mkdir -p /run/user/1000 /sys/class/input /dev/input
chown 1000 /run/user/1000
pad() {
    at=/sys/devices/virtual/input/input$1/event$1
    mkdir -p $at/device/id
    ln -s ../../devices/virtual/input/input$1/event$1 /sys/class/input/event$1
    echo "$2" > $at/device/name; echo $3 > $at/device/id/vendor; echo $4 > $at/device/id/product
    mknod -m 666 /dev/input/event$1 c 1 3
}
pad 267 "Steam Virtual Gamepad" 28de 11ff
pad 15 mios-vctl-event70 054c 0ce6
pad 11 mios-vctl-event7 054C 0CE6
install -m755 "$(type -P sleep)" /usr/libexec/mios/mios-inputd
install -m755 "$(type -P sleep)" /usr/libexec/mios/other
"#;
const STATE: &str = "/run/user/1000/mios-inputd-active.json";

pub const CASES: &[Case] = &[
    (
        "a person picks how the game runs, and it starts that way",
        || {
            let mut machine = machine()?;
            let both =
                json!({"game_id": PORT, "modes": ["native", "retroarch"], "first_run": true});
            assert_eq!(machine.modes()?, both);
            let (rom, work) = (machine.at(&format!("home/media/{ROM}")), machine.at(WORK));
            // The first run makes the port's data out of the cartridge, full screen.
            let started = machine.play().ok()?;
            assert_eq!(started, format!("{work}\n{work}\n0077\n{rom}\n"));
            let asked: Value = serde_json::from_str(&machine.tree.get("home/asked"))?;
            let modes = ["native", "retroarch"];
            assert_eq!(
                asked,
                json!({"title": "Example", "label": "Sample", "modes": modes, "cover": ""})
            );
            let config: Value =
                serde_json::from_str(&machine.tree.get(&format!("{WORK}/ship.json")))?;
            assert_eq!(config["Window"]["Fullscreen"]["Enabled"], true);
            // Later it has them, and the settings are the person's.
            machine.tree.put(&format!("{WORK}/ship.o2r"), "data");
            machine
                .tree
                .put(&format!("{WORK}/ship.json"), r#"{"audio":"custom"}"#);
            machine.hand_over()?;
            assert_eq!(machine.play().ok()?, format!("{work}\n{work}\n0077\n\n"));
            assert_eq!(
                machine.tree.get(&format!("{WORK}/ship.json")),
                r#"{"audio":"custom"}"#
            );
            assert_eq!(machine.modes()?["first_run"], false);
            machine.answer("retroarch");
            let home = machine.at("home");
            assert_eq!(
                machine.play().ok()?,
                format!("{home}\n-f\n-L\n{N64_CORE}\n{rom}\n")
            );
            // With the picture of the box, when it is the one the record means.
            let (art, image) = ("assets/retroarch/Nintendo/Example 1.png", b"picture");
            machine.file(art, image)?;
            machine.remount()?;
            machine.records[0]["game_id"] = PORT.into();
            for (digest, cover) in [
                (sha(image), machine.at(&format!("home/media/{art}"))),
                (sha("x"), String::new()),
            ] {
                machine.records[0]["artwork"] =
                    json!({"Boxarts": {"rel_path": art, "sha256": digest}});
                machine.write_records();
                machine.play().ok()?;
                let asked: Value = serde_json::from_str(&machine.tree.get("home/asked"))?;
                assert_eq!(asked["cover"], cover);
            }
            // Closed without an answer.
            machine.tree.put("picked", "");
            assert_eq!(machine.play().ok()?, "");
            machine.tree.put("picked", "exit 3");
            refused(
                machine.play(),
                "the window that asks for the game runtime failed",
            )?;
            let blind = machine.person(&["--game-id", PORT]);
            refused(
                blind,
                "A graphical session is required to choose a game runtime",
            )?;
            refused(
                machine.person(&["--game-id", "n64:OTHER", "--check"]),
                "unknown game identity",
            )?;
            let odd = machine.person(&["--game-id", PORT, "--chek"]).done()?;
            assert_eq!(odd.code, 2);
            has(&odd.err, &["expected --game-id GAME_ID [--check]"])
        },
    ),
    (
        "what changed while the person was choosing does not start",
        || {
            let machine = machine()?;
            let list = machine.at(LIST);
            machine.root("chown 1000 @/vault/roms/assets/mios/catalogue.json")?;
            let why = "library, data or installation changed while selecting";
            let work = machine.at(WORK);
            for change in [
                format!("echo >> {list}"),
                format!("mkdir -p -m 700 {work}; echo data > {work}/ship.o2r"),
            ] {
                machine.tree.put(
                    "picked",
                    &format!("printf native > \"$MIOS_PLAY_REPLY\"; {change}"),
                );
                refused(machine.play(), why).map_err(|e| format!("{change}: {e}"))?;
                machine.write_records();
            }
            // The port is gone by the time it is picked.
            machine.tree.put("picked", "printf native > \"$MIOS_PLAY_REPLY\"; until [ -e @/home/gone ]; do sleep 0.01; touch @/home/now; done");
            let remove = format!(
                "until [ -e @/home/now ]; do sleep 0.01; done; rm {APP}; touch @/home/gone"
            );
            std::thread::scope(|scope| {
                let removed = scope.spawn(|| machine.root(&remove).map_err(|e| e.to_string()));
                let done = refused(machine.play(), why);
                removed.join().unwrap()?;
                done
            })?;
            machine.root("rm @/home/gone @/home/now")?;
            machine.root(&format!("install -m755 @/app {APP}"))?;
            // The port writes its settings in its own folder and nowhere else.
            machine.answer("native");
            machine.vendor("ship.json", "../escape.json", || {
                refused(machine.play(), "invalid port configuration file")
            })?;
            symlink("/etc/passwd", machine.tree.at(&format!("{WORK}/ship.json")))?;
            refused(machine.play(), "unsafe profile configuration")
        },
    ),
    (
        "a port runs only from the checked cartridge and installation",
        || {
            let machine = machine()?;
            let has_only = |mode: &str| -> Check {
                assert_eq!(machine.modes()?["modes"], json!([mode]));
                Ok(())
            };
            let check = || machine.person(&["--game-id", PORT, "--check"]);
            // One way is enough, none is not.
            machine.root(&format!("chmod -x {APP}"))?;
            has_only("retroarch")?;
            machine.root("chmod -x /usr/bin/retroarch")?;
            refused(check(), "neither verified runtime is available")?;
            machine.root(&format!("chmod +x {APP}"))?;
            has_only("native")?;
            machine.root("chmod +x /usr/bin/retroarch")?;
            // An AppImage in the library is the file that gets installed: one digest is enough.
            let both = || -> Check {
                assert_eq!(machine.modes()?["modes"], json!(["native", "retroarch"]));
                Ok(())
            };
            both()?;
            let digest = |of: &str| format!("\npackage_sha256 = \"{}\"", sha(of));
            let (zip, appimage) = ("package = \"ship.zip\"", "package = \"ship.appimage\"");
            let as_zip = format!("{zip}{}", digest("package"));
            for own in [String::new(), digest(PROGRAM)] {
                machine.vendor(&as_zip, &format!("{appimage}{own}"), both)?;
            }
            for other in [format!("{appimage}{}", digest("package")), zip.into()] {
                machine.vendor(&as_zip, &other, || has_only("retroarch"))?;
            }
            for (from, to) in [
                (&*sha(PROGRAM), "0".repeat(64)),
                (&*sha("package"), "0".repeat(64)),
                ("project = \"ship\"", "project = \"../ship\"".into()),
                ("release = \"1.2.3\"", "release = \"latest\"".into()),
                ("Ship.appimage", "Ship.sh".into()),
                ("ship.o2r", "../ship.o2r".into()),
                ("ship.zip", "ship.tar".into()),
            ] {
                machine.vendor(from, &to, || has_only("retroarch"))?;
            }
            let work = machine.at(WORK);
            machine.root(&format!(
                "mkdir -p {work}; chown 1000 {work}; chmod 755 {work}"
            ))?;
            has_only("retroarch")?;
            machine.root(&format!("rmdir {work}"))?;
            // A core this account keeps, by its digest, where the system has none.
            machine.root(&format!("mkdir -p @/home/.config/retroarch/cores; mv {N64_CORE} @/home/.config/retroarch/cores"))?;
            machine.hand_over()?;
            has_only("native")?;
            let digest = format!(
                "fullscreen = true\nprivate_core_sha256 = \"{}\"",
                sha("mupen64plus\n")
            );
            machine.vendor("fullscreen = true", &digest, || {
                machine.answer("retroarch");
                let core = machine.at("home/.config/retroarch/cores/mupen64plus_libretro.so");
                has(&machine.play().ok()?, &[&format!("\n{core}\n")])?;
                fs::set_permissions(&core, fs::Permissions::from_mode(0o666))?;
                has_only("native")
            })?;
            // One digest for all games of a platform, which an older one of the game must not contradict.
            fs::set_permissions(
                machine.at("home/.config/retroarch/cores/mupen64plus_libretro.so"),
                fs::Permissions::from_mode(0o644),
            )?;
            let own = digest.replace("fullscreen = true", "");
            let wrong = format!("\nprivate_core_sha256 = \"{}\"", "b".repeat(64));
            let pin = own.replace("private_core_sha256", "n64");
            for (title, pins, runs) in [
                ("", &*pin, true),
                (&own, &pin, true),
                (&wrong, &pin, false),
                ("", &pin.replace("n64", "psx"), false),
                (&own, &pin.replace("n64", "psx"), true),
            ] {
                let all = format!(
                    "fullscreen = true{title}\n[gaming.catalogue.private_core_sha256]{pins}\n\
                     [gaming.catalogue.native_ports.\"n64:NONE\"]"
                );
                machine.vendor("fullscreen = true", &all, || match runs {
                    true => both(),
                    false => has_only("native"),
                })?;
            }
            // Another disc, edition or file is no game of this port.
            machine.vendor("disc = 1", "disc = 2", || {
                refused(check(), "no unique selection for disc")
            })?;
            machine.vendor("rom_sha256 = \"", "rom_sha256 = \"0", || {
                refused(check(), "different edition or unverified installation")
            })?;
            machine.vendor(PORT, "n64:OTHER", || {
                refused(check(), "not a managed dual-runtime shortcut")
            })?;
            machine.root(&format!(
                "cp @/vault/roms/{ROM} @/all/rom; mount --bind @/all/rom @/home/media/{ROM}"
            ))?;
            refused(check(), "media is not the expected read-only Vault file")?;
            machine.root(&format!("umount @/home/media/{ROM}"))?;
            has_only("native")
        },
    ),
    (
        "the list of games can be read where its keeper writes it",
        || {
            let machine = machine()?;
            let check = || machine.person(&["--game-id", PORT, "--check"]);
            // The view shows a list that is cut off; the one in the Vault folder is whole.
            machine.root("echo '[{' > @/all/stale; mount --bind @/all/stale @/home/media/assets/mios/catalogue.json")?;
            refused(check(), "invalid authoritative catalogue")?;
            let writer =
                "copy_per_device = false\nnative_choice_catalogue_source = \"vault_writer\"";
            machine.vendor("copy_per_device = false", writer, || {
                assert_eq!(machine.modes()?["modes"], json!(["native", "retroarch"]));
                let list = machine.tree.at(LIST);
                let whole = fs::read(&list)?;
                for folder in [
                    "vault/roms",
                    "vault/roms/assets",
                    "vault/roms/assets/mios",
                    LIST,
                ] {
                    machine.root(&format!("chmod g+w @/{folder}"))?;
                    let why = if folder == LIST {
                        "manifest"
                    } else {
                        "directory"
                    };
                    refused(
                        check(),
                        &format!(
                            "untrusted Vault {}{why}",
                            if folder == LIST {
                                "writer "
                            } else {
                                "catalogue "
                            }
                        ),
                    )
                    .map_err(|e| format!("{folder}: {e}"))?;
                    machine.root(&format!("chmod g-w @/{folder}"))?;
                }
                let second = list.with_file_name("second");
                fs::hard_link(&list, &second)?;
                let invalid = "invalid authoritative catalogue";
                refused(check(), invalid)?;
                fs::remove_file(&list)?;
                symlink("second", &list)?;
                refused(check(), invalid)?;
                fs::remove_file(&list)?;
                fs::write(&list, "")?;
                refused(check(), invalid)?;
                fs::File::create(&list)?.set_len(32 * 1024 * 1024 + 1)?;
                refused(check(), invalid)?;
                fs::write(&list, whole)?;
                machine.modes().map(drop)
            })?;
            let unknown = writer.replace("vault_writer", "unknown");
            machine.vendor("copy_per_device = false", &unknown, || {
                refused(check(), "unavailable catalogue authority")
            })
        },
    ),
    (
        "a port gets the gamepad of MiOS where Steam hides its kind",
        || {
            let machine = machine()?;
            machine.root(PADS)?;
            let launch = |env: &[(&str, &str)]| -> Outcome<Vec<String>> {
                let hidden = [
                    ("SDL_GAMECONTROLLER_IGNORE_DEVICES", "0x054c/0x0ce6"),
                    ("SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD", "0"),
                    ("SDL_JOYSTICK_DEVICE", "/dev/input/event267"),
                ];
                let run = hidden.iter().chain(env);
                let run = run.fold(machine.play(), |run, (name, value)| run.env(name, value));
                Ok(run.ok()?.lines().skip(4).map(str::to_owned).collect())
            };
            // mios-inputd and its state, with one thing changed.
            let state = |set: &str| -> Check {
                machine.root(&format!(
                r#"rm -f {STATE}; OWNER=1000 MODE=600 PROGRAM=/usr/libexec/mios/mios-inputd AGE=0 REMOTE=false
                DEVICES='[{{"path": "/dev/input/event7"}}]' START=; {set}
                [ ! -e @/inputd ] || kill "$(cat @/inputd)" || true
                setpriv --reuid $OWNER --regid $OWNER --clear-groups "$PROGRAM" 600 > /dev/null 2>&1 < /dev/null & echo $! > @/inputd
                until [ "$(readlink /proc/$!/exe)" = "$PROGRAM" ]; do sleep 0.01; done
                TIME=${{TIME-$(($(date +%s) * 1000 - AGE))}} PID=${{PID-$!}}
                echo "{{$START\"pid\": $PID, \"timestamp_ms\": $TIME, \"native_remote\": $REMOTE, \"devices\": $DEVICES}}" > {STATE}
                chown 1000 {STATE}; chmod $MODE {STATE}; eval "$AFTER""#
            ))?;
                Ok(())
            };
            let kept = [
                "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD=0",
                "SDL_GAMECONTROLLER_IGNORE_DEVICES=0x054c/0x0ce6",
                "SDL_JOYSTICK_DEVICE=/dev/input/event267",
            ];
            let found = |nodes: &str| {
                [
                    "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD=0".into(),
                    "SDL_GAMECONTROLLER_IGNORE_DEVICES=".into(),
                    "SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT=0x054c/0x0ce6".into(),
                    format!("SDL_JOYSTICK_DEVICE={nodes}"),
                    "SDL_JOYSTICK_HIDAPI=0".into(),
                ]
            };
            state("AFTER=:")?;
            assert_eq!(launch(&[])?, found("/dev/input/event11"));
            // Steam's own pad goes before, and a kind it does not hide needs no help.
            let steam = launch(&[("SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD", "1")])?;
            assert_eq!(steam.len(), 3, "{steam:?}");
            for hidden in ["", "0x28de/0x11ff", "0x054c/0x0ce60"] {
                let same = launch(&[("SDL_GAMECONTROLLER_IGNORE_DEVICES", hidden)])?;
                assert!(same.contains(&kept[2].into()), "{hidden}: {same:?}");
            }
            state(
                r#"AFTER=: DEVICES='[{"path": "/dev/input/event7"}, {"path": "/dev/input/event70"}, {"path": "/dev/input/event7"}]'"#,
            )?;
            let many = launch(&[(
                "SDL_GAMECONTROLLER_IGNORE_DEVICES",
                "0x9999/0x1234,0x054C/0x0CE6",
            )])?;
            assert_eq!(many, found("/dev/input/event11:/dev/input/event15"));
            // Whatever is stale, remote, not ours or not a virtual pad changes nothing, and the game starts.
            for odd in rows::<1>(
                r#"AGE=9000
            AGE=-90000
            TIME=NaN
            TIME=1e999
            TIME=100000000000000000000000000000000
            PID=1
            REMOTE=true
            DEVICES='[]'
            DEVICES='[{"path": "/tmp/event7"}]'
            DEVICES='[null]'
            START='"pid": 1, '
            MODE=666
            OWNER=1001
            PROGRAM=/usr/libexec/mios/other
            AFTER="rm STATE"
            AFTER="chown 1001 STATE"
            AFTER="truncate -s 1048577 STATE"
            AFTER="echo { > STATE"
            AFTER="echo null > STATE"
            AFTER="mv STATE /run/other; ln -s /run/other STATE"
            AFTER="chmod 600 /dev/input/event11"; UNDO="chmod 666 /dev/input/event11"
            AFTER="mv /dev/input/event11 /dev/other; touch /dev/input/event11"; UNDO="mv /dev/other /dev/input/event11"
            AFTER="mv /dev/input/event11 /dev/other; ln -s /dev/other /dev/input/event11"; UNDO="mv /dev/other /dev/input/event11"
            AFTER="echo 0ce6,0x28de/0x11ff > PRODUCT"; UNDO="echo 0ce6 > PRODUCT"
            AFTER="echo 0cf0 > PRODUCT"; UNDO="echo 0ce6 > PRODUCT"
            AFTER="echo 0x0ce6 > PRODUCT"; UNDO="echo 0ce6 > PRODUCT"
            AFTER="rm PRODUCT"; UNDO="echo 0ce6 > PRODUCT"
            AFTER="rm CLASS; mkdir -p /sys/devices/pci; cp -r VIRTUAL /sys/devices/pci/event11; ln -s /sys/devices/pci/event11 CLASS""#,
            ) {
                let text = odd[0]
                    .replace("STATE", STATE)
                    .replace("PRODUCT", "/sys/class/input/event11/device/id/product")
                    .replace("CLASS", "/sys/class/input/event11")
                    .replace("VIRTUAL", "/sys/devices/virtual/input/input11/event11");
                let after = if text.contains("AFTER=") {
                    ""
                } else {
                    "; AFTER=:"
                };
                state(&format!("{text}{after}")).map_err(|e| format!("{text}: {e}"))?;
                assert_eq!(launch(&[])?, kept, "{text}");
                if let Some((_, undo)) = text.split_once("UNDO=") {
                    machine.root(&format!("eval {undo}"))?;
                }
            }
            machine.root("kill \"$(cat @/inputd)\"")?;
            Ok(())
        },
    ),
];
