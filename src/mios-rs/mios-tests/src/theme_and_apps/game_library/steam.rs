// AI-hint: Tests of the games in a Steam account: its shortcuts are moved to the read-only view, moved back after a break, and new games are added with their pictures.
// AI-related: src/mios-rs/mios-tests/src/theme_and_apps/game_library.rs, src/mios-rs/mios-runtime/src/port/mios_game_catalogue/steam.rs, src/mios-rs/mios-runtime/src/port/mios_game_catalogue/enroll.rs
use super::*;
use std::path::PathBuf;

/// How the host's settings say what the view is.
const VOLUME: &str = "%h/media:/romm/library/roms:ro";

/// The CRC of zip files, which Steam numbers its shortcuts by.
fn app_id(exe: &str, name: &str) -> u32 {
    let mut sum = !0_u32;
    for byte in exe.bytes().chain(name.bytes()) {
        sum ^= u32::from(byte);
        for _ in 0..8 {
            sum = (sum >> 1) ^ ((sum & 1) * 0xedb8_8320);
        }
    }
    !sum | 0x8000_0000
}
/// A Steam account with a shortcut of its own and one of ours.
struct Account {
    machine: Machine,
    vdf: PathBuf,
    receipt: PathBuf,
    first: Vec<u8>,
    own: Vec<u8>,
    raw: Vec<u8>,
    options: String,
    ledger: Value,
}
impl Account {
    fn new() -> Outcome<Account> {
        let mut machine = Machine::host()?;
        machine.list = "home/media/assets/mios/catalogue.json";
        let exe = "\"/usr/bin/retroarch\"";
        let app = app_id(exe, "A & B");
        let rom = machine.records[0]["rel_path"].as_str().unwrap();
        let options = format!("-L \"{CORE}\" \"{}/{rom}\"", machine.at("vault/roms"));
        let launch = format!("\x01LaunchOptions\0{options}\0");
        let mut own = b"\x02appid\0".to_vec();
        own.extend(app.to_le_bytes());
        own.extend(format!("\x01AppName\0A & B\0\x01Exe\0{exe}\0{launch}").bytes());
        own.extend(b"\x01icon\0personal-art.png\0\0tags\0\x010\0Original tag\0\x08\x08");
        let mut first = b"\0shortcuts\0\x000\0\x02appid\0\x01\0\0\x80".to_vec();
        first.extend(launch.bytes());
        first.extend(b"\x01no\xffte\0any \xff bytes\0");
        first.extend(b"\x08\x001\0");
        let raw = [&first[..], &own, b"\x08\x08"].concat();
        let binding = &sha("12345")[..16];
        let kept = format!(".local/share/mios/mios-retroarch/mios-steam/mios-{binding}");
        let account = Account {
            vdf: machine
                .tree
                .at("home/.local/share/Steam/userdata/12345/config/shortcuts.vdf"),
            receipt: machine.tree.at(&format!("home/{kept}/owned.json")),
            ledger: json!({"entries": {GAME: {
                "appid": app, "gameid": (u64::from(app) << 32 | 0x0200_0000).to_string(),
                "name": "A & B", "launch_sha256": sha(&options),
            }}}),
            machine,
            first,
            own,
            raw,
            options,
        };
        for path in [&account.vdf, &account.receipt] {
            fs::create_dir_all(path.parent().unwrap())?;
        }
        fs::set_permissions(
            account.receipt.parent().unwrap(),
            fs::Permissions::from_mode(0o700),
        )?;
        account.reset()?;
        Ok(account)
    }
    fn reset(&self) -> Check {
        self.write(&self.raw, &self.ledger.to_string())
    }
    fn write(&self, vdf: &[u8], receipt: &str) -> Check {
        fs::write(&self.vdf, vdf)?;
        fs::write(&self.receipt, receipt)?;
        self.machine.hand_over()
    }
    fn args<'a>(&'a self, more: &[&'a str]) -> Vec<&'a str> {
        let files = [&self.vdf, &self.receipt].map(|path| path.to_str().unwrap());
        [&["--steam-readonly-plan"], &files[..], more].concat()
    }
    fn plan(&self) -> Outcome<Value> {
        self.machine.says(&self.args(&[]))
    }
    fn refuses(&self, more: &[&str], why: &str) -> Check {
        self.machine.refuses(&self.args(more), why)
    }
    fn token(&self) -> Outcome<String> {
        Ok(self.plan()?["transaction_sha256"].as_str().unwrap().into())
    }
    fn files(&self) -> (Vec<u8>, String) {
        (
            fs::read(&self.vdf).unwrap(),
            fs::read_to_string(&self.receipt).unwrap(),
        )
    }
    fn is_untouched(&self) {
        assert!(self.files() == (self.raw.clone(), self.ledger.to_string()));
        assert!(self.journals().is_empty());
    }
    fn journals(&self) -> Vec<PathBuf> {
        let folder = fs::read_dir(self.receipt.parent().unwrap()).unwrap();
        let named = |path: &PathBuf| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("mios-steam-")
        };
        folder
            .map(|file| file.unwrap().path())
            .filter(named)
            .collect()
    }
    /// The shortcut's command once the game is read from the view.
    fn moved(&self) -> String {
        let [vault, view] = ["vault/roms", "home/media"].map(|path| self.machine.at(path));
        self.options.replace(&vault, &view)
    }
    fn moved_vdf(&self) -> Vec<u8> {
        let own = swap(&self.own, &self.options, &self.moved());
        [&self.first[..], &own, b"\x08\x08"].concat()
    }
}
fn swap(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
    let at = bytes
        .windows(from.len())
        .position(|part| part == from.as_bytes());
    let at = at.expect(from);
    [&bytes[..at], to.as_bytes(), &bytes[at + from.len()..]].concat()
}

pub const CASES: &[Case] = &[
    (
        "RetroArch starts as given and keeps Steam's input with every core",
        || {
            let machine = Machine::new()?;
            machine.root("printf '%s\\n' '#!/bin/bash' 'printf \"%s\\n\" \"$@\"; env | grep ^SDL_' > /usr/bin/retroarch")?;
            for core in [
                "pcsx2",
                "dolphin",
                "mupen64plus_next",
                "desmume2015",
                "pcsx_rearmed",
            ] {
                let core = format!("/usr/lib64/libretro/{core}_libretro.so");
                for display in [&["-L"][..], &["-f", "-L"]] {
                    let args = [display, &[&core, "/media/Game Name.iso"]].concat();
                    let start = [
                        &["--steam-input-launch", "--", "/usr/bin/retroarch"],
                        &args[..],
                    ]
                    .concat();
                    let kept = ("SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT", "0x28de/0x11ff");
                    let said = machine.person(&start).env(kept.0, kept.1).ok()?;
                    assert_eq!(
                        said,
                        format!("{}\n{}={}\n", args.join("\n"), kept.0, kept.1)
                    );
                }
            }
            Ok(())
        },
    ),
    (
        "the account's view stays apart from the one of the container",
        || {
            let account = Account::new()?;
            let Account {
                mut machine,
                vdf,
                receipt,
                raw,
                ..
            } = account;
            machine.list = "records.json";
            let plan = [
                "--steam-readonly-plan",
                vdf.to_str().unwrap(),
                receipt.to_str().unwrap(),
            ];
            let changed = |machine: &Machine| -> Check {
                let plan = machine.says(&plan)?;
                assert_eq!(plan["changed"], 1);
                let options = plan["entries"][0]["launch_options"].as_str().unwrap();
                has(options, &[&machine.at(&format!("home/media/{DISC}"))])?;
                lacks(options, &["private-export"])
            };
            let export = "%h/private-export:/romm/library:ro,rbind";
            let key = "steam_read_only_view = \"%h/media\"";
            let before = machine.settings.clone();
            machine.set(VOLUME, export);
            machine.set("[services.romm]", &format!("[services.romm]\n{key}"));
            changed(&machine)?;
            let bind = |source: &str| {
                format!(
                    "\nMount = [\"type=bind,source={source},destination=/romm/library,ro=true\"]\n"
                )
            };
            let apart = "invalid separate read-only library projection";
            for (from, to, why) in [
                (key, String::new(), "one read-only RomM ROM volume required"),
                (export, VOLUME.into(), apart),
                (":ro,rbind", ":rw,rbind".into(), apart),
                (
                    "\"%h/media\"",
                    "\"%h/private-export/roms\"".into(),
                    "overlap",
                ),
                (
                    "\"%h/media\"",
                    "\"%h/../media\"".into(),
                    "absolute or traversing",
                ),
                (export, format!("{export}\", \"{VOLUME}"), apart),
                (export, format!("{export}\", \"{export}"), apart),
                (
                    ":ro,rbind\"]\n",
                    ":ro,rbind\"]".to_owned() + &bind("/other"),
                    "private_export_root",
                ),
            ] {
                machine.with(from, &to, |m| m.refuses(&plan, why))?;
            }
            machine.root("mount -o remount,rw @/home/media || true; umount @/home/media")?;
            machine.refuses(&plan, "read-only Vault projection unavailable or incorrect")?;
            machine.root(MOUNTS.lines().nth(1).unwrap())?;
            // The export may be named by its setting, and a mount elsewhere in the container is its own affair.
            machine.settings = before;
            let named = "${MIOS_SERVICES_ROMM_PRIVATE_EXPORT_ROOT}:/romm/library:ro,rbind";
            machine.set(VOLUME, named);
            let own =
                format!("[services.romm]\n{key}\nprivate_export_root = \"%h/private-export\"");
            machine.set("[services.romm]", &own);
            machine.settings +=
                "\nMount = \"type=tmpfs,destination=/run,tmpfs-mode=0755,U=true\"\n";
            changed(&machine)?;
            for (from, to, why) in [
                (
                    "MIOS_SERVICES_ROMM_PRIVATE_EXPORT_ROOT",
                    "UNKNOWN",
                    "invalid RomM private export",
                ),
                ("%h/private-export", "/tmp", "invalid RomM private export"),
                ("%h/private-export", "%h/media", "overlap"),
                (
                    "destination=/run",
                    "destination=/romm/library",
                    "unexpected library bind mount",
                ),
            ] {
                machine.with(from, to, |m| m.refuses(&plan, why))?;
            }
            assert_eq!(fs::read(vdf)?, raw);
            Ok(())
        },
    ),
    (
        "a Steam plan moves our own shortcuts to the view and nothing else",
        || {
            let account = Account::new()?;
            let new = account.moved();
            let plan = account.plan()?;
            for (key, wanted) in [
                ("before", json!(sha(&account.raw))),
                ("after", json!(sha(account.moved_vdf()))),
                ("changed", json!(1)),
                ("ownership_before", json!(sha(account.ledger.to_string()))),
            ] {
                assert_eq!(plan[key], wanted, "{key}");
            }
            let app = account.ledger["entries"][GAME]["appid"].clone();
            assert_eq!(
                plan["entries"],
                json!([{
                    "game_id": GAME, "appid": app, "disc": 2, "tracks": 1,
                    "launch_options": new, "launch_sha256": sha(&new),
                }])
            );
            account.is_untouched();
            // Once moved there is nothing left to do.
            let mut ledger = account.ledger.clone();
            ledger["entries"][GAME]["launch_sha256"] = sha(&new).into();
            account.write(&account.moved_vdf(), &ledger.to_string())?;
            let again = account.plan()?;
            assert_eq!(
                (&again["changed"], &again["after"]),
                (&json!(0), &plan["after"])
            );
            account.reset()?;
            // Settings of the screen do not touch a transaction, those of the library do.
            let Account {
                mut machine,
                vdf,
                receipt,
                ..
            } = account;
            machine.layer()?;
            let args = [
                "--steam-readonly-plan",
                vdf.to_str().unwrap(),
                receipt.to_str().unwrap(),
            ];
            let token = |m: &Machine| m.says(&args).map(|plan| plan["transaction_sha256"].clone());
            let first = token(&machine)?;
            machine.tree.put("ops/user.d/95-graphics.toml", WIDE);
            assert_eq!(token(&machine)?, first);
            let list = "[gaming.catalogue.playlists.psx]\ndatabase = \"Another.lpl\"\n";
            machine.tree.put("ops/user.d/92-override.toml", list);
            assert_ne!(token(&machine)?, first);
            // Without the view this is an ordinary client, which has no plan to offer.
            fs::remove_file(machine.tree.at(VOLUMES))?;
            let item = &machine.says(PLAYLIST)?["items"][1];
            assert_eq!(item["path"], machine.at(&format!("share/roms/{DISC}")));
            assert_eq!(item["db_name"], "Another.lpl");
            machine.refuses(&args, "missing setting")
        },
    ),
    (
        "a Steam plan refuses what is not ours or not read only",
        || {
            let account = Account::new()?;
            account.refuses(
                &["--target", "windows"],
                "Windows projection requires --playlist",
            )?;
            let vault = account.machine.at("vault/roms");
            let other = ["--mount-root", &*vault];
            account.refuses(&other, "Steam projection cannot override the RomM mount")?;
            let (raw, ledger) = (&account.raw, account.ledger.to_string());
            let more = [&raw[..raw.len() - 2], b"\x002\0", &account.own, b"\x08\x08"].concat();
            for (name, data, why) in [
                (
                    "cut off",
                    raw[..raw.len() - 1].to_vec(),
                    "truncated shortcuts",
                ),
                (
                    "more behind",
                    [&raw[..], b"\0"].concat(),
                    "invalid shortcuts document",
                ),
                (
                    "another name",
                    swap(raw, "AppName\0A & B", "AppName\0Other"),
                    "changed Steam shortcut or command",
                ),
                (
                    "another command",
                    swap(&swap(raw, "-L ", "-v "), "-L ", "-v "),
                    "changed Steam shortcut",
                ),
                ("twice", more, "absent, ambiguous or changed Steam identity"),
            ] {
                account.write(&data, &ledger)?;
                account
                    .refuses(&[], why)
                    .map_err(|e| format!("{name}: {e}"))?;
            }
            account.write(raw, "{\"entries\": {}}")?;
            account.refuses(&[], "expected exact native Steam ownership set")?;
            // The command of a disc the library does not have, with a receipt that fits.
            let foreign = account.options.replace(DISC, "psx/cue/B/B.cue");
            let mut own = account.ledger.clone();
            own["entries"][GAME]["launch_sha256"] = sha(&foreign).into();
            let data = [
                &account.first[..],
                &swap(&account.own, &account.options, &foreign),
                b"\x08\x08",
            ];
            account.write(&data.concat(), &own.to_string())?;
            account.refuses(&[], "unrecognized disc or media root")?;
            account.reset()?;
            let track = "@/home/media/psx/cue/A & B/Original (Disc 2).bin";
            let machine = &account.machine;
            machine.root(&format!(
                "echo fixture > @/all/track; mount --bind @/all/track '{track}'"
            ))?;
            account.refuses(&[], "media is not the expected read-only Vault file")?;
            machine.root(&format!("umount '{track}'"))?;
            let text = account.machine.settings.replace("roms:ro", "roms:rw");
            machine.tree.put("writable.toml", &text);
            let settings = machine.at("writable.toml");
            account.refuses(
                &["--ssot", &settings],
                "one read-only RomM ROM volume required",
            )?;
            // The view is no mount, a link to the Vault, a copy of it, writable or gone.
            let why = "read-only Vault projection unavailable or incorrect";
            let gone = "unavailable or aliased RomM media root";
            for (change, why) in [
                (
                    "umount @/home/media; cp -a @/vault/roms/. @/home/media",
                    why,
                ),
                (
                    "mount -t tmpfs none @/home/media; cp -a @/vault/roms/. @/home/media",
                    why,
                ),
                ("mount -o remount,ro @/home/media", why),
                (
                    "umount @/home/media; rm -r @/home/media; ln -s ../vault/roms @/home/media",
                    gone,
                ),
                ("rm @/home/media", gone),
            ] {
                machine.root(change)?;
                let list = ["--records-json", &*machine.at("records.json")];
                account
                    .refuses(&list, why)
                    .map_err(|e| format!("{change}: {e}"))?;
            }
            account.is_untouched();
            Ok(())
        },
    ),
    (
        "a Steam move is done once, and undone to the letter",
        || {
            let account = Account::new()?;
            let token = account.token()?;
            let steps = [["--steam-apply", &token], ["--steam-rollback", &token]];
            let run = |step: usize| account.machine.says(&account.args(&steps[step]));
            account.refuses(&steps[1], "missing rollback receipt")?;
            let done = run(0)?;
            let (vdf, receipt) = account.files();
            assert!(vdf == account.moved_vdf());
            assert_eq!(
                done,
                json!({
                    "transaction_sha256": token, "files_updated": 2, "titles": 1, "rollback": false,
                    "vdf_sha256": sha(&vdf), "ownership_sha256": sha(&receipt),
                })
            );
            let ledger: Value = serde_json::from_str(&receipt)?;
            assert_eq!(ledger["after"], sha(&vdf));
            assert_eq!(
                ledger["entries"][GAME]["launch_sha256"],
                sha(account.moved())
            );
            assert_eq!(run(0)?["files_updated"], 0);
            assert_eq!(account.plan()?["changed"], 0);
            // What it keeps to go back with must still be what it kept.
            let [journal] = &account.journals()[..] else {
                return Err("one journal".into());
            };
            let kept = fs::read_to_string(journal)?;
            assert_eq!(kept, account.ledger.to_string());
            fs::write(journal, kept.clone() + " ")?;
            account.refuses(&steps[1], "stale Steam transaction or ownership")?;
            assert!(account.files() == (vdf.clone(), receipt.clone()));
            fs::write(journal, kept)?;
            // A command the person changed since is theirs.
            let edited = swap(&vdf, "Original tag", "Edited tag");
            account.write(&edited, &receipt)?;
            account.refuses(&steps[1], "stale Steam transaction or ownership")?;
            account.write(&vdf, &receipt)?;
            assert_eq!(run(1)?["files_updated"], 2);
            assert_eq!(run(1)?["files_updated"], 0);
            assert!(account.files() == (account.raw.clone(), account.ledger.to_string()));
            let left = fs::read_dir(account.vdf.parent().unwrap())?.count();
            assert_eq!(left, 1, "something is left beside the shortcuts");
            Ok(())
        },
    ),
    ("a Steam move that no longer fits writes nothing", || {
        let account = Account::new()?;
        let machine = &account.machine;
        let token = account.token()?;
        let apply = ["--steam-apply", &*token];
        let none = "0".repeat(64);
        account.refuses(
            &["--steam-apply", &none],
            "stale Steam transaction or ownership",
        )?;
        account.refuses(
            &["--steam-apply", "x"],
            "supply the preview transaction digest",
        )?;
        machine.tree.put("busy", "");
        account.refuses(
            &apply,
            "Steam and RetroArch must be closed before publication",
        )?;
        fs::remove_file(machine.tree.at("busy"))?;
        account.is_untouched();
        let (raw, ledger) = (&account.raw, account.ledger.to_string());
        for (data, receipt) in [
            (raw.clone(), ledger.clone() + " "),
            (swap(raw, "Original tag", "Personal tag"), ledger.clone()),
        ] {
            account.write(&data, &receipt)?;
            account.refuses(&apply, "stale Steam transaction or ownership")?;
            assert!(account.files() == (data, receipt));
        }
        account.reset()?;
        // Another account's receipt, and a file with a second name.
        let wrong = machine.tree.at(
            "home/.local/share/mios/mios-retroarch/mios-steam/mios-0000000000000000/owned.json",
        );
        fs::create_dir(wrong.parent().unwrap())?;
        fs::set_permissions(wrong.parent().unwrap(), fs::Permissions::from_mode(0o700))?;
        fs::write(&wrong, &ledger)?;
        machine.hand_over()?;
        let vdf = account.vdf.to_str().unwrap();
        let mut args = vec!["--steam-readonly-plan", vdf, wrong.to_str().unwrap()];
        let plan = machine.says(&args)?;
        args.extend([
            "--steam-apply",
            plan["transaction_sha256"].as_str().unwrap(),
        ]);
        machine.refuses(&args, "wrong Steam account, receipt or catalogue")?;
        let linked = account.vdf.with_file_name("linked.vdf");
        fs::hard_link(&account.vdf, &linked)?;
        account.refuses(&apply, "unsafe account file")?;
        fs::remove_file(linked)?;
        account.is_untouched();
        // The view is lost, and only a copy is in its place.
        machine.root("umount @/home/media; cp -a @/vault/roms/. @/home/media")?;
        account.refuses(
            &apply,
            "read-only Vault projection unavailable or incorrect",
        )?;
        account.is_untouched();
        Ok(())
    }),
    (
        "a Steam move that is cut off can be finished or undone",
        || {
            let account = Account::new()?;
            let machine = &account.machine;
            let token = account.token()?;
            let steps = [["--steam-rollback", &*token], ["--steam-apply", &token]];
            // The folder of the shortcuts refuses new files: the receipt is written and they are not.
            let folder = account.vdf.parent().unwrap();
            for retry in &steps {
                fs::set_permissions(folder, fs::Permissions::from_mode(0o500))?;
                account.refuses(&steps[1], "Permission denied")?;
                fs::set_permissions(folder, fs::Permissions::from_mode(0o700))?;
                let (vdf, receipt) = account.files();
                assert!(
                    vdf == account.raw
                        && serde_json::from_str::<Value>(&receipt)? != account.ledger
                );
                assert_eq!(fs::read_dir(folder)?.count(), 1);
                let done = machine.says(&account.args(retry))?;
                assert_eq!(done["files_updated"], 1);
            }
            assert_eq!(machine.says(&account.args(&steps[0]))?["files_updated"], 2);
            account.write(&account.raw, &account.ledger.to_string())?;
            // The view goes away while the receipt is written.
            for journal in account.journals() {
                fs::remove_file(journal)?;
            }
            let kept = account
                .receipt
                .with_file_name(format!("mios-steam-{token}.json"));
            let hook = format!(
            "if [ -e {} ]; then touch @/home/asked; until [ -e @/home/done ]; do sleep 0.01; done; fi",
            kept.display()
        );
            machine.tree.put("hook", &hook);
            let detach = "until [ -e @/home/asked ]; do sleep 0.01; done; umount -l @/home/media; touch @/home/done";
            std::thread::scope(|scope| {
                let detached = scope.spawn(|| machine.root(detach).map_err(|e| e.to_string()));
                let refused = account.refuses(
                    &steps[1],
                    "read-only Vault projection unavailable or incorrect",
                );
                detached.join().unwrap()?;
                refused
            })?;
            fs::remove_file(machine.tree.at("hook"))?;
            let (vdf, receipt) = account.files();
            assert!(
                vdf == account.raw && serde_json::from_str::<Value>(&receipt)? != account.ledger
            );
            machine.root(MOUNTS.lines().nth(1).unwrap())?;
            assert_eq!(machine.says(&account.args(&steps[0]))?["files_updated"], 1);
            assert!(account.files() == (account.raw.clone(), account.ledger.to_string()));
            Ok(())
        },
    ),
    (
        "a Steam move reads the settings again before it writes",
        || {
            let mut account = Account::new()?;
            account.machine.layer()?;
            let machine = &account.machine;
            let token = account.token()?;
            machine.tree.put(
                "ops/user.d/93-unrelated.toml",
                "[other]\nsetting = \"unrelated\"\n",
            );
            assert_eq!(account.token()?, token);
            machine
                .tree
                .put("hook", &format!("sed -i s/:ro/:rw/ @/{VOLUMES}"));
            account.refuses(
                &["--steam-apply", &token],
                "Steam transaction inputs changed",
            )?;
            has(&machine.tree.get(VOLUMES), &[":rw"])?;
            account.is_untouched();
            fs::remove_file(machine.tree.at("hook"))?;
            account.refuses(
                &["--steam-apply", &token],
                "one read-only RomM ROM volume required",
            )?;
            account.is_untouched();
            Ok(())
        },
    ),
    (
        "a shortcut that asks how to play has to be the approved one",
        || {
            let mut machine = ports::machine()?;
            machine.list = "home/media/assets/mios/catalogue.json";
            let folder = machine.at("home/.local/share/mios/mios-retroarch/mios-port-selector");
            let script = format!("{folder}/mios-choose.py");
            write(Path::new(&script), "approved");
            let pin = format!(
                "copy_per_device = false\nsteam_selector_sha256 = \"{}\"",
                sha("approved")
            );
            let vendor = machine.tree.get("ops/vendor.toml");
            let approved = vendor.replace("copy_per_device = false", &pin);
            machine.tree.put("ops/vendor.toml", &approved);
            let python = "\"/usr/bin/python3\"";
            let options = format!("-I -B \"{script}\" --game-id {}", ports::PORT);
            let vdf = machine.tree.at("home/shortcuts.vdf");
            let receipt = machine.tree.at("home/owned.json");
            let app = app_id(python, "Example");
            // The shortcut with one text in place of another, and the digest the receipt has of its command.
            let put = |from: &str, to: &str, digest: Option<&str>| -> Outcome<Vec<u8>> {
                let texts = format!(
                "\x01AppName\0Example\0\x01Exe\0{python}\0\x01StartDir\0\"{folder}\"\0\x01LaunchOptions\0{options}\0|"
            );
                let texts = texts.replacen(from, to, 1).replace('|', "");
                let own = texts
                    .split("LaunchOptions\0")
                    .nth(1)
                    .unwrap()
                    .split('\0')
                    .next()
                    .unwrap();
                let raw = [
                    b"\0shortcuts\0\x000\0\x02appid\0",
                    &app.to_le_bytes()[..],
                    texts.as_bytes(),
                ];
                let raw = [&raw.concat()[..], b"\x08\x08\x08"].concat();
                fs::write(&vdf, &raw)?;
                let item = json!({
                    "name": "Example", "appid": app, "launch_sha256": digest.map_or(sha(own), str::to_owned),
                    "gameid": (u64::from(app) << 32 | 0x0200_0000).to_string(),
                });
                fs::write(
                    &receipt,
                    json!({"entries": {ports::PORT: item}}).to_string(),
                )?;
                machine.hand_over()?;
                Ok(raw)
            };
            let args = [
                "--steam-readonly-plan",
                vdf.to_str().unwrap(),
                receipt.to_str().unwrap(),
            ];
            let raw = put("", "", None)?;
            let plan = machine.says(&args)?;
            assert_eq!(
                (&plan["changed"], &plan["after"]),
                (&json!(0), &json!(sha(&raw)))
            );
            assert_eq!(plan["entries"][0]["appid"], app);
            let none = "0".repeat(64);
            let (chooser, changed) = (
                "unapproved Steam chooser",
                "changed Steam shortcut or command",
            );
            for (from, to, digest, why) in [
                (
                    &*format!("\"{folder}\"\0"),
                    &*format!("\"{}\"\0", machine.at("home")),
                    None,
                    chooser,
                ),
                ("CZLE\0", "CZLE --check\0", None, chooser),
                ("-I -B", "-B", None, chooser),
                ("n64:CZLE", "n64:OTHER", None, chooser),
                ("|", "\x01ShortcutPath\0/bin/sh\0", None, chooser),
                ("|", "\x01FlatpakAppID\0other\0", None, chooser),
                (python, "\"/bin/sh\"", None, changed),
                ("", "", Some(&*none), changed),
            ] {
                put(from, to, digest)?;
                machine
                    .refuses(&args, why)
                    .map_err(|e| format!("{from} -> {to}: {e}"))?;
            }
            put("", "", None)?;
            for (from, to, why) in [
                (&*sha("approved"), &*none, chooser),
                (
                    "native_ports.\"n64:CZLE\"",
                    "native_ports.\"n64:OTHER\"",
                    "changed Steam identity",
                ),
                (
                    "release = \"1.2.3\"",
                    "release = \"9.9.9\"",
                    "both enrolled runtimes required",
                ),
            ] {
                machine
                    .tree
                    .put("ops/vendor.toml", &approved.replace(from, to));
                machine.refuses(&args, why)?;
            }
            machine.tree.put("ops/vendor.toml", &approved);
            // The list it was made from is not the one the library has.
            let other = json!([machine.records[0]])
                .to_string()
                .replace("Cart.z64", "Other.z64");
            machine.tree.put("other.json", &other);
            let other = machine.at("other.json");
            let args = [&args[..], &["--records-json", &other]].concat();
            machine.refuses(&args, "chooser title differs from mounted catalogue")
        },
    ),
    (
        "a new game of the library gets its shortcut and its pictures",
        || {
            let mut account = Account::new()?;
            let machine = &mut account.machine;
            let image = b"\x89PNG\r\n\x1a\npicture";
            let (rom, art) = (
                "psx/iso/Second title/Second title.iso",
                "assets/retroarch/Sony - PlayStation/Named_Boxarts/Second title.png",
            );
            machine.file(rom, b"fixture")?;
            machine.file(art, image)?;
            machine.remount()?;
            machine.records.push(json!({
            "verified": true, "platform": "psx", "serial": "NEW-1", "title": "Second title", "disc": 1,
            "rel_path": rom, "media": [{"rel_path": rom, "size": 7, "sha256": sha("fixture")}],
            "artwork": {"Boxarts": {"rel_path": art, "sha256": sha(image)}},
        }));
            let launcher = machine.root("sha256sum /usr/bin/retroarch")?;
            let receipt = account.receipt.to_str().unwrap();
            machine.settings += &format!(
                r#"
[gaming.catalogue.steam_enrollment.linux]
enabled = true
launcher_sha256 = "{}"
[gaming.catalogue.steam_enrollment.linux.accounts.12345]
ownership_receipt = "{receipt}"
[gaming.catalogue.steam_enrollment.linux.platforms.psx]
enabled = true
formats = ["iso"]
core_sha256 = "{}"
"#,
                &launcher[..64],
                sha("pcsx_rearmed\n"),
            );
            let machine = &account.machine;
            let config = account.vdf.parent().unwrap();
            let grid = config.join("grid");
            fs::create_dir(&grid)?;
            machine.hand_over()?;
            let plan = ["--steam-enroll", account.vdf.to_str().unwrap(), receipt];
            let enroll = [&plan[..], &["--enroll-idle"]].concat();
            let shown = machine.says(&plan)?;
            let token = shown["transaction_sha256"].as_str().unwrap();
            let wanted = |files: u8| json!({"titles": 2, "enrolled": 1, "transaction_sha256": token, "files_updated": files});
            assert_eq!(shown, wanted(0));
            machine.tree.put("busy", "");
            machine.refuses(
                &enroll,
                "Steam and RetroArch must be closed before publication",
            )?;
            fs::remove_file(machine.tree.at("busy"))?;
            // The last write fails: everything before it is taken back.
            fs::set_permissions(config, fs::Permissions::from_mode(0o500))?;
            machine.refuses(&enroll, "Permission denied")?;
            fs::set_permissions(config, fs::Permissions::from_mode(0o700))?;
            account.is_untouched();
            assert_eq!(fs::read_dir(&grid)?.count(), 0);
            let journal = account
                .receipt
                .with_file_name(format!("steam-enrollment-{token}"));
            // What a broken try left is for the person to look at.
            machine.refuses(&enroll, "File exists")?;
            fs::remove_dir_all(&journal)?;
            assert_eq!(machine.says(&enroll)?, wanted(3));
            let exe = "\"/usr/bin/retroarch\"";
            let app = app_id(exe, "Second title");
            let options = format!(
                "-f -L \"{CORE}\" \"{}\"",
                machine.at(&format!("home/media/{rom}"))
            );
            let icon = grid.join(format!("{app}p.png"));
            let number = |key: &str, value: u32| {
                [format!("\x02{key}\0").as_bytes(), &value.to_le_bytes()].concat()
            };
            let text = |key: &str, value: &str| format!("\x01{key}\0{value}\0").into_bytes();
            let row = [
                number("appid", app),
                text("AppName", "Second title"),
                text("Exe", exe),
                text("StartDir", "\"/usr/bin\""),
                text("icon", icon.to_str().unwrap()),
                text("ShortcutPath", ""),
                text("LaunchOptions", &options),
                number("IsHidden", 0),
                number("AllowDesktopConfig", 1),
                number("AllowOverlay", 1),
                number("OpenVR", 0),
                number("Devkit", 0),
                text("DevkitGameID", ""),
                number("DevkitOverrideAppID", 0),
                number("LastPlayTime", 0),
                text("FlatpakAppID", ""),
                text("sortas", ""),
                b"\0tags\0\x010\0MiOS\0\x011\0PlayStation\0\x08\x08".to_vec(),
            ];
            let (vdf, kept) = account.files();
            let raw = &account.raw;
            let all = [
                &raw[..raw.len() - 2],
                b"\x002\0",
                &row.concat(),
                b"\x08\x08",
            ]
            .concat();
            assert!(vdf == all, "{}", String::from_utf8_lossy(&vdf));
            assert_eq!(fs::read(&icon)?, image);
            let kept: Value = serde_json::from_str(&kept)?;
            let mut ledger = account.ledger.clone();
            ledger["entries"]["psx:NEW-1"] = json!({
                "appid": app, "name": "Second title", "launch_sha256": sha(&options),
                "gameid": (u64::from(app) << 32 | 0x0200_0000).to_string(),
            });
            ledger["files"] = json!({format!("{app}p.png"): sha(image)});
            ledger["before"] = sha(raw).into();
            ledger["after"] = sha(&all).into();
            assert_eq!(kept, ledger);
            assert_eq!(fs::read(journal.join("2"))?, *raw);
            assert!(journal.join("verified").exists());
            let none = json!({"titles": 2, "enrolled": 0, "files_updated": 0});
            assert_eq!(machine.says(&enroll)?, none);
            // Something of this game is there already, or not as the record says.
            fs::remove_dir_all(&journal)?;
            fs::remove_file(&icon)?;
            account.reset()?;
            let Account {
                mut machine,
                vdf,
                receipt,
                ..
            } = account;
            let plan = [
                "--steam-enroll",
                vdf.to_str().unwrap(),
                receipt.to_str().unwrap(),
            ];
            for name in [
                format!("{app}.jpg"),
                format!("{}p.png", i64::from(app) - (1 << 32)),
            ] {
                fs::write(grid.join(&name), "own")?;
                machine.refuses(&plan, "existing artwork collision")?;
                fs::remove_file(grid.join(&name))?;
            }
            for (from, to, why) in [
                (
                    "linux]\nenabled = true",
                    "linux]\nenabled = false",
                    "is not enabled",
                ),
                ("accounts.12345", "accounts.54321", "missing setting: 12345"),
                (
                    &launcher[..64],
                    &"0".repeat(64),
                    "different edition or unverified installation",
                ),
                ("[\"iso\"]", "[\"chd\"]", "unadmitted media"),
            ] {
                machine.with(from, to, |m| m.refuses(&plan, why))?;
            }
            // More lists beside the main one, each of one handheld.
            let extra = |platform: &str| {
                json!({"verified": true, "platform": platform, "serial": "TSTE", "title": "Third",
                       "disc": 1, "rel_path": format!("{platform}/{platform}/Third/Third.{platform}")})
            };
            let (ds, ds3) = (extra("nds"), extra("3ds"));
            let lists = [
                (json!([ds]), None),
                (json!([ds3]), None),
                (json!([ds3, ds]), Some("unsupported supplemental catalogue")),
                (
                    json!([ds, null]),
                    Some("unsupported supplemental catalogue"),
                ),
                (
                    json!([extra("ps2")]),
                    Some("unsupported supplemental catalogue"),
                ),
                (json!(["3ds"]), Some("unsupported supplemental catalogue")),
                (json!([]), Some("unsupported supplemental catalogue")),
                (json!({}), Some("unsupported supplemental catalogue")),
                (json!(null), Some("unsupported supplemental catalogue")),
            ];
            let lists = lists.map(|(list, why)| (list.to_string(), why));
            let twice = r#"[{"platform":"nds","platform":"3ds"}]"#.to_owned();
            let on = "linux]\nenabled = true";
            let with_list = format!("{on}\nsupplemental_catalogues = [\"assets/mios/extra.json\"]");
            for (list, why) in lists.into_iter().chain([(twice, Some("duplicate"))]) {
                machine.file("assets/mios/extra.json", list.as_bytes())?;
                machine.remount()?;
                machine
                    .with(on, &with_list, |m| match why {
                        Some(why) => m.refuses(&plan, why),
                        None => m.says(&plan).map(drop),
                    })
                    .map_err(|e| format!("{list}: {e}"))?;
            }
            let again = with_list.replace("extra.json", "catalogue.json");
            machine.with(on, &again, |m| {
                m.refuses(&plan, "duplicate supplemental catalogue")
            })?;
            machine.with("psx]\nenabled = true", "psx]\nenabled = false", |m| {
                assert_eq!(
                    m.says(&plan)?,
                    json!({"titles": 1, "enrolled": 0, "files_updated": 0})
                );
                Ok(())
            })?;
            for (key, to, why) in [
                ("/media/0/size", json!(8), "unadmitted media"),
                (
                    "/media/0/sha256",
                    json!("0".repeat(64)),
                    "different edition",
                ),
                (
                    "/artwork/Boxarts/sha256",
                    json!("0".repeat(64)),
                    "different edition",
                ),
                (
                    "/artwork/Boxarts/rel_path",
                    json!("assets/other.png"),
                    "artwork identity mismatch",
                ),
                ("/artwork", json!({"Logos": {}}), "unverified artwork"),
                ("/title", json!("A &  b"), "artwork identity mismatch"),
            ] {
                let good = machine.records.clone();
                *machine.records[2].pointer_mut(key).unwrap() = to;
                machine
                    .refuses(&plan, why)
                    .map_err(|e| format!("{key}: {e}"))?;
                machine.records = good;
            }
            // Started through Steam's input, which needs the program behind our link to be the approved one.
            let program = machine.root("sha256sum /usr/bin/miosd")?;
            let wrapper = format!(
                "steam_input_wrapper = true\nsteam_input_wrapper_sha256 = \"{}\"\n",
                &program[..64]
            );
            machine.set("launcher_sha256", &format!("{wrapper}launcher_sha256"));
            machine.says(&[&plan[..], &["--enroll-idle"]].concat())?;
            let start =
                "/usr/libexec/mios/mios-game-catalogue --steam-input-launch -- %command% -f -L";
            has(&String::from_utf8_lossy(&fs::read(&vdf)?), &[start])
        },
    ),
];
