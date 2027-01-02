// AI-hint: Tests of the mounted game library on a made-up machine: a Vault with its read-only view, stand-in emulators, and a Steam account whose shortcuts are moved, undone and extended.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_game_catalogue.rs, src/mios-rs/mios-tests/src/theme_and_apps/games.rs
pub mod ports;
pub mod steam;

use super::{rows, Tree};
use crate::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
};

type Outcome<T> = Result<T, Box<dyn std::error::Error>>;
/// The account whose games these are.
const USER: u32 = 1000;
const CORE: &str = "/usr/lib64/libretro/pcsx_rearmed_libretro.so";
const GAME: &str = "psx:TEST-123";
const LIST: &str = "vault/roms/assets/mios/catalogue.json";
const VOLUMES: &str = "ops/user.d/90-romm.toml";
const SETTINGS: &str = r#"
[gaming.catalogue]
storage_backends = ["smb"]
copy_per_device = false
allow_external_acquisition = false
control_socket_public = false
launcher_bin = "/usr/bin/retroarch"
[gaming.catalogue.trusted_cores]
psx = "/usr/lib64/libretro/pcsx_rearmed_libretro.so"
ngc = "/usr/lib64/libretro/dolphin_libretro.so"
n64 = "/usr/lib64/libretro/mupen64plus_libretro.so"
nds = "/usr/lib64/libretro/desmume_libretro.so"
3ds = "/usr/lib64/libretro/azahar_libretro.so"
[gaming.catalogue.mounts.smb]
mount_point = "@/share"
roms = "roms"
[gaming.catalogue.playlists.psx]
database = "Sony - PlayStation.lpl"
windows_root = 'V:\roms\psx'
[gaming.catalogue.playlists.ngc]
database = "Nintendo - GameCube.lpl"
[gaming.catalogue.playlists.n64]
database = "Nintendo - Nintendo 64.lpl"
[gaming.catalogue.playlists.3ds]
database = "Nintendo - Nintendo 3DS.lpl"
"#;
/// What only the machine that holds the library has in its settings.
const ROMM: &str = r#"
[services.romm]
vault_mount = "@/vault/roms"
[containers.mios-romm.Container]
Volume = ["%h/media:/romm/library/roms:ro"]
"#;

/// The stand-ins of the system: programs and cores only root can change, and no game or Steam that runs.
const SYSTEM: &str = r#"
mount -t tmpfs -o mode=755 none @/all
mkdir @/all/usr @/all/work
mount -t overlay none -o "lowerdir=/usr,upperdir=@/all/usr,workdir=@/all/work" /usr
mkdir -p /usr/lib64/libretro /usr/libexec/mios
program() { printf '#!/bin/bash\n%s\n' "$2" > "$1"; chmod 755 "$1"; }
rm -f /usr/bin/{pgrep,retroarch,quickshell,python3,miosd} /usr/libexec/mios/mios-game-catalogue
program /usr/bin/pgrep '[ ! -e @/hook ] || . @/hook; [ -e @/busy ]'
program /usr/bin/retroarch 'printf "%s\n" "$PWD" "$@"'
program /usr/bin/quickshell 'echo "$MIOS_PLAY_MODE" > @/home/asked; . @/picked'
program /usr/bin/python3 ''
for name in pcsx_rearmed dolphin mupen64plus desmume azahar; do echo $name > /usr/lib64/libretro/${name}_libretro.so; done
touch /usr/bin/miosd
mount --bind MIOSD /usr/bin/miosd
ln -s ../../bin/miosd /usr/libexec/mios/mios-game-catalogue
"#;
/// The Vault folder as the account sees it, with the same file numbers on another device, and a share of it.
const MOUNTS: &str = r#"
mount -t overlay none -o "lowerdir=@/vault/roms:@/empty" @/home/media
mount -t tmpfs -o mode=755 none @/share
cp -a @/vault/roms @/share/roms
"#;

/// A machine of its own: a mount namespace with stand-in programs, the Vault in `vault`, a share of it in
/// `share` and the account's read-only view in `home/media`.
struct Machine {
    tree: Tree,
    holder: Child,
    settings: String,
    records: Vec<Value>,
    /// Where the records are read, below the tree.
    list: &'static str,
    /// Reads the layers of the machine instead of one file named on the command line.
    layered: bool,
}
impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.holder.kill();
        let _ = self.holder.wait();
    }
}
fn needs_namespace() -> Check {
    let usable = ["unshare", "nsenter", "setpriv"].into_iter().all(installed);
    // Two accounts are needed, root and a person, so a namespace of one's own user is not enough.
    let root = || run("id").args(["-u"]).ok().is_ok_and(|id| id.trim() == "0");
    let mount = ["-m", "mount", "-t", "tmpfs", "none", "/mnt"];
    if usable && root() && run("unshare").args(mount).done()?.code == 0 {
        return Ok(());
    }
    skip("only root can set up a machine of its own here")
}
impl Machine {
    /// A game of two discs, each a sheet and its track, in a library that comes over the network.
    fn new() -> Outcome<Machine> {
        needs_namespace()?;
        // A file system of one device: in a container's own one a file has another device than its folder.
        let tree = Tree(tempfile::tempdir_in("/dev/shm")?);
        let mut records = Vec::new();
        for disc in [2, 1] {
            let name = format!("psx/cue/A & B/Original (Disc {disc})");
            tree.put(&format!("vault/roms/{name}.bin"), "fixture");
            let track = format!("FILE \"Original (Disc {disc}).bin\" BINARY\n");
            tree.put(
                &format!("vault/roms/{name}.cue"),
                &(track + "  TRACK 01 MODE2/2352\n"),
            );
            records.push(json!({
                "verified": true, "platform": "psx", "serial": "test-123", "title": "A & B",
                "disc": disc, "rel_path": format!("{name}.cue"),
            }));
        }
        tree.put(LIST, "[]");
        for folder in ["home/media", "share", "empty", "all", "ops/user.d"] {
            fs::create_dir_all(tree.at(folder))?;
        }
        fs::set_permissions(tree.0.path(), fs::Permissions::from_mode(0o755))?;
        let miosd = native_path("miosd")?.canonicalize()?;
        let system = SYSTEM.replace("MIOSD", miosd.to_str().unwrap());
        let script = format!("set -eu\n{system}{MOUNTS}echo ready\nexec sleep infinity");
        let mut holder = Command::new("unshare")
            .args(["-m", "bash", "-c", &tree.fill(&script)])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut ready = String::new();
        BufReader::new(holder.stdout.take().unwrap()).read_line(&mut ready)?;
        let machine = Machine {
            tree,
            holder,
            settings: SETTINGS.into(),
            records,
            list: "records.json",
            layered: false,
        };
        assert_eq!(ready, "ready\n", "the machine did not start");
        machine.hand_over()?;
        Ok(machine)
    }
    /// The one that holds the library, with its view.
    fn host() -> Outcome<Machine> {
        let mut machine = Machine::new()?;
        machine.settings += ROMM;
        Ok(machine)
    }
    fn at(&self, path: &str) -> String {
        self.tree.at(path).to_str().unwrap().into()
    }
    /// A command on that machine, as root.
    fn root(&self, script: &str) -> Outcome<String> {
        let holder = self.holder.id().to_string();
        let script = self.tree.fill(script);
        let done = run("nsenter").args(["-t", &holder, "-m", "bash", "-euc", &script]);
        Ok(done.ok().map_err(|e| format!("{script}: {e}"))?)
    }
    /// Mounts share and view anew, after the Vault was changed below them.
    fn remount(&self) -> Check {
        self.root(&format!("umount @/home/media @/share{MOUNTS}"))?;
        Ok(())
    }
    /// Gives what was written for the account to it.
    fn hand_over(&self) -> Check {
        self.root(&format!("chown -R {USER} @/home @/ops || true"))?;
        Ok(())
    }
    fn set(&mut self, from: &str, to: &str) {
        let now = self.settings.replace(from, to);
        assert_ne!(now, self.settings, "{from}");
        self.settings = now;
    }
    /// Runs the check with changed settings, and puts them back.
    fn with(&mut self, from: &str, to: &str, check: impl FnOnce(&Machine) -> Check) -> Check {
        let before = self.settings.clone();
        self.set(from, to);
        let done = check(self).map_err(|e| format!("{from} -> {to}: {e}").into());
        self.settings = before;
        done
    }
    fn person(&self, args: &[&str]) -> Run {
        let (holder, user) = (self.holder.id().to_string(), USER.to_string());
        let enter = [
            "-t", &holder, "-m", "setpriv", "--reuid", &user, "--regid", &user,
        ];
        let run = run("nsenter")
            .args(enter)
            .args(["--clear-groups", "/usr/libexec/mios/mios-game-catalogue"])
            .args(args)
            .dir(Path::new("/"))
            .env("HOME", self.at("home"));
        let layers = [
            ("MIOS_VENDOR_TOML", "ops/vendor.toml"),
            ("MIOS_VENDOR_TOML_D", "ops/vendor.d"),
            ("MIOS_HOST_TOML", "ops/host.toml"),
            ("MIOS_HOST_TOML_D", "ops/host.d"),
            ("MIOS_USER_TOML", "ops/user.toml"),
            ("MIOS_USER_TOML_D", "ops/user.d"),
        ];
        layers
            .iter()
            .fold(run, |run, (name, path)| run.env(name, self.at(path)))
    }
    fn write_records(&self) {
        let text = Value::from(self.records.clone()).to_string();
        // The view shows what the Vault has.
        for list in ["records.json", LIST] {
            if self.tree.get(list) != text {
                self.tree.put(list, &text);
            }
        }
    }
    fn tool(&self, args: &[&str]) -> Run {
        self.write_records();
        let (list, settings) = (self.at(self.list), self.at("policy.toml"));
        let mut all = vec!["--records-json", &list];
        if !self.layered {
            self.tree.put("policy.toml", &self.settings);
            all.extend(["--ssot", &settings]);
        }
        all.extend(args);
        self.person(&all)
    }
    fn says(&self, args: &[&str]) -> Outcome<Value> {
        Ok(serde_json::from_str(&self.tool(args).ok()?)?)
    }
    fn refuses(&self, args: &[&str], why: &str) -> Check {
        refused(self.tool(args), why).map_err(|e| format!("{args:?}: {e}").into())
    }
    /// The settings as layers: the vendor's, the host's and a file of the account's.
    fn layer(&mut self) -> Check {
        self.layered = true;
        let (vendor, rest) = self.settings.split_once("[services.romm]").unwrap();
        let (host, own) = rest.split_once("[containers.").unwrap();
        let tier = "\n[security.operator_tier]\nvalues = []\ntoggles = []\n";
        self.tree.put("ops/vendor.toml", &format!("{vendor}{tier}"));
        self.tree
            .put("ops/host.toml", &format!("[services.romm]{host}"));
        self.tree.put(VOLUMES, &format!("[containers.{own}"));
        self.hand_over()
    }
    /// The library with this one file, and its record.
    fn only(&mut self, platform: &str, serial: &str, path: &str, bytes: &[u8]) -> Check {
        self.file(path, bytes)?;
        self.records = vec![json!({
            "verified": true, "platform": platform, "serial": serial, "title": "Example",
            "disc": 1, "rel_path": path,
        })];
        self.remount()
    }
    fn file(&self, path: &str, bytes: &[u8]) -> Check {
        let file = self.tree.at(&format!("vault/roms/{path}"));
        fs::create_dir_all(file.parent().unwrap())?;
        Ok(fs::write(file, bytes)?)
    }
    /// The paths of a playlist.
    fn plays(&self, platform: &str, args: &[&str]) -> Outcome<Vec<String>> {
        let said = self.says(&[&["--playlist", platform], args].concat())?;
        let items = said["items"].as_array().unwrap();
        let paths = items
            .iter()
            .map(|item| item["path"].as_str().unwrap().into());
        Ok(paths.collect())
    }
}
/// Fails unless the tool ended with 1, said nothing and gave this reason.
fn refused(run: Run, why: &str) -> Check {
    let done = run.done()?;
    assert_eq!((done.code, &*done.out), (1, ""), "{why}: {}", done.err);
    has(&done.err, &[why]).map_err(|e| format!("{e}\n{}", done.err).into())
}

fn sha(bytes: impl AsRef<[u8]>) -> String {
    let file = tempfile::NamedTempFile::new().unwrap();
    fs::write(file.path(), bytes).unwrap();
    let sum = run("sha256sum").args([file.path()]).ok().unwrap();
    sum[..64].into()
}
const LAUNCH: &[&str] = &["--launch-id", GAME, "--disc", "2"];
const GAMECUBE: [u8; 4] = [0xc2, 0x33, 0x9f, 0x3d];
fn gamecube(serial: &str, revision: u8) -> Vec<u8> {
    [serial.as_bytes(), &[0, revision], &[0; 20], &GAMECUBE].concat()
}
/// The container with one block of 2 MiB.
fn ciso(header: &[u8]) -> Vec<u8> {
    let mut all = [&b"CISO\0\0\x20\0\x01"[..], &[0; 0x8000 - 9], header].concat();
    all.resize(0x20_8000, 0);
    all
}

/// The bytes with the one at each place changed.
fn broken(bytes: &[u8], at: usize, new: &[u8]) -> Vec<u8> {
    let mut all = bytes.to_vec();
    all.splice(at..(at + new.len()).min(bytes.len()), new.iter().copied());
    all
}
const DISC: &str = "psx/cue/A & B/Original (Disc 2).cue";
const PLAYLIST: &[&str] = &["--playlist", "psx"];
const WINDOWS: &[&str] = &["--playlist", "psx", "--target", "windows"];
pub(super) const CASES: &[Case] = &[
    (
        "a launch names the checked disc on the mounted share",
        || {
            let mut machine = Machine::new()?;
            let wanted = json!({
                "game_id": GAME, "title": "A & B", "disc": 2, "backend": "smb", "relative_path": DISC,
                "argv": ["/usr/bin/retroarch", "-L", CORE, machine.at(&format!("share/roms/{DISC}"))],
            });
            assert_eq!(machine.says(LAUNCH)?, wanted);
            let share = machine.at("share/roms/");
            let same = ["--backend=smb", "--mount-root", &share];
            assert_eq!(machine.says(&[LAUNCH, &same].concat())?, wanted);
            for (args, why) in [
                (&["--disc", "3"][..], "missing or ambiguous disc"),
                (&["--disc", "0"], "invalid disc number"),
                (
                    &["--mount-root", "/tmp"],
                    "mount root differs from the configured library",
                ),
                (&["--launch-id", "psx:OTHER"], "unknown game_id: psx:OTHER"),
                (&["--backend", "ftp"], "unsupported storage backend"),
                (
                    &["--backend", "romm-view"],
                    "requires its Linux host declaration",
                ),
                (
                    &["--target", "windows"],
                    "Windows projection requires --playlist",
                ),
            ] {
                machine.refuses(&[LAUNCH, args].concat(), why)?;
            }
            machine.refuses(&["--disc", "1"], "--disc requires --launch-id")?;
            machine.refuses(&["--enroll-idle"], "--enroll-idle requires --steam-enroll")?;
            let digest = ["--steam-apply", "x"];
            machine.refuses(&digest, "Steam transaction requires --steam-readonly-plan")?;
            for core in ["/tmp/core.so", "/usr/lib64/libretro/../x_libretro.so"] {
                machine.with(CORE, core, |m| m.refuses(LAUNCH, "untrusted core"))?;
            }
            machine.with("/usr/bin/retroarch", "/usr/bin/env", |m| {
                m.refuses(LAUNCH, "native RetroArch unavailable")
            })?;
            // A program or core somebody else could change, or none.
            for (change, why) in [
                (format!("chmod g+w {CORE}"), "untrusted system binary"),
                (
                    format!("chmod 644 {CORE}; chown {USER} {CORE}"),
                    "untrusted system binary",
                ),
                (
                    format!("rm {CORE}; ln -s dolphin_libretro.so {CORE}"),
                    "missing or aliased",
                ),
                (format!("rm {CORE}"), "No such file"),
                (
                    "chmod -x /usr/bin/retroarch".into(),
                    "native RetroArch unavailable",
                ),
            ] {
                machine.root(&change)?;
                machine
                    .refuses(LAUNCH, why)
                    .map_err(|e| format!("{change}: {e}"))?;
            }
            machine.root("umount @/share")?;
            machine.refuses(LAUNCH, "Vault mount is unavailable")
        },
    ),
    (
        "a playlist names every disc for this machine or for Windows",
        || {
            let mut machine = Machine::new()?;
            machine.records.push(machine.records[0].clone());
            for (args, root) in [
                (PLAYLIST, machine.at("share/roms/psx")),
                (WINDOWS, r"V:\roms\psx".into()),
            ] {
                let said = machine.says(args)?;
                let item = |disc| {
                    let mut path = format!("{root}/cue/A & B/Original (Disc {disc}).cue");
                    if args == WINDOWS {
                        path = path.replace('/', "\\");
                    }
                    json!({
                        "path": path, "label": format!("A & B (Disc {disc})"), "core_path": "DETECT",
                        "core_name": "DETECT", "crc32": "TEST-123|serial", "db_name": "Sony - PlayStation.lpl",
                    })
                };
                assert_eq!(said, json!({"version": "1.0", "items": [item(1), item(2)]}));
            }
            machine.records.pop();
            for (root, why) in [
                (
                    r"\\untrusted\share\psx",
                    "Windows projection needs a mapped drive root",
                ),
                (
                    r"V:\roms\..\psx",
                    "Windows projection needs a mapped drive root",
                ),
            ] {
                machine.with(r"V:\roms\psx", root, |m| m.refuses(WINDOWS, why))?;
            }
            // Names Windows cannot have, or reads as something else.
            for name in ["nul.iso", "Disc?.iso"] {
                machine.only(
                    "psx",
                    "test-123",
                    &format!("psx/iso/A & B/{name}"),
                    b"fixture",
                )?;
                assert_eq!(machine.plays("psx", &[])?.len(), 1);
                machine.refuses(WINDOWS, "invalid Windows filename")?;
            }
            // An archive cannot be played, and a game with one is left out as a whole.
            machine.only("psx", "test-123", "psx/iso/A & B/Disc 1.iso", b"fixture")?;
            let mut packed = machine.records[0].clone();
            packed["rel_path"] = "psx/7z/A & B/Disc 2.7z".into();
            packed["disc"] = 2.into();
            machine.records.push(packed);
            machine.file("psx/7z/A & B/Disc 2.7z", b"fixture")?;
            machine.remount()?;
            assert!(machine.plays("psx", &[])?.is_empty());
            machine.refuses(LAUNCH, "archive is catalogue-only")?;
            machine.records.remove(0);
            assert_eq!(machine.says(&[])?[0]["discs"][0]["disc"], 2);
            assert!(machine.plays("psx", &[])?.is_empty());
            Ok(())
        },
    ),
    (
        "a whole mount can be the library, also for Windows through its own distribution",
        || {
            let mut machine = Machine::new()?;
            machine.set("@/share", "/mnt");
            machine.set("roms = \"roms\"", "root_is_library = true");
            machine.set(
                r"windows_root = 'V:\roms\psx'",
                "wsl_distribution = \"Example-Distro\"",
            );
            machine.root("mount --bind @/vault/roms /mnt; mount -o remount,bind,rw /mnt")?;
            machine.root("umount /mnt; mount -t tmpfs none /mnt; cp -a @/vault/roms/. /mnt")?;
            machine.refuses(PLAYLIST, "dedicated library requires a read-only mount")?;
            machine.root("mount -o remount,ro /mnt")?;
            let wanted = r"\\wsl.localhost\Example-Distro\mnt\psx\cue\A & B\Original (Disc 1).cue";
            assert_eq!(machine.plays("psx", &["--target", "windows"])?[0], wanted);
            machine.with("Example-Distro", "../other", |m| {
                m.refuses(WINDOWS, "invalid local WSL projection")
            })?;
            // One distribution for all platforms; the drive of a platform goes before it.
            let catalogue = "[gaming.catalogue]\n";
            let shared = format!("{catalogue}wsl_distribution = \"Example-Distro\"\n");
            machine.set("wsl_distribution = \"Example-Distro\"\n", "");
            machine.refuses(WINDOWS, "missing setting: windows_root")?;
            machine.with(catalogue, &shared, |m| {
                assert_eq!(m.plays("psx", &["--target", "windows"])?[0], wanted);
                Ok(())
            })?;
            let odd = shared.replace("Example-Distro", "../other");
            machine.with(catalogue, &odd, |m| {
                m.refuses(WINDOWS, "invalid local WSL projection")
            })?;
            machine.set(
                "PlayStation.lpl\"\n",
                "PlayStation.lpl\"\nwindows_root = 'V:\\roms\\psx'\n",
            );
            machine.with(catalogue, &shared, |m| {
                let drive = r"V:\roms\psx\cue\A & B\Original (Disc 1).cue";
                assert_eq!(m.plays("psx", &["--target", "windows"])?[0], drive);
                Ok(())
            })?;
            machine.root("umount /mnt")?;
            machine.refuses(WINDOWS, "Vault mount is unavailable")
        },
    ),
    ("media that is not what its record says is refused", || {
        let mut machine = Machine::new()?;
        let sheet = machine.tree.at(&format!("vault/roms/{DISC}"));
        symlink("Original (Disc 2).bin", sheet.with_file_name("link.bin"))?;
        for (text, why) in [
            (
                "FILE \"../outside.bin\" BINARY\n",
                "absolute or traversing ROM path refused",
            ),
            ("FILE \"none.bin\" BINARY\n", "No such file"),
            (
                "FILE \"Original (Disc 2).cue\" BINARY\n",
                "invalid CUE track",
            ),
            (
                "FILE \"Original (Disc 2).bin\" WAVE\n",
                "unsupported CUE file reference",
            ),
            ("TRACK 01\n", "missing CUE tracks"),
            (
                "\u{feff}\u{feff}FILE \"Original (Disc 2).bin\" BINARY\n",
                "missing CUE tracks",
            ),
            ("FILE \"link.bin\" BINARY\n", "invalid CUE track"),
        ] {
            fs::write(&sheet, text)?;
            machine.remount()?;
            machine
                .refuses(PLAYLIST, why)
                .map_err(|e| format!("{text}: {e}"))?;
        }
        fs::remove_file(&sheet)?;
        symlink("Original (Disc 1).cue", &sheet)?;
        machine.remount()?;
        machine.refuses(PLAYLIST, "invalid or aliased media")?;
        for [path, why] in rows(
            "../outside.iso | absolute or traversing ROM path
            /outside.iso | absolute or traversing ROM path
            C:/outside.iso | shell metacharacters
            ps2/iso/title/file.iso | expected platform/format/game/file
            psx/iso/title/x.iso#other | shell metacharacters
            psx/iso/title/file.iso:stream | shell metacharacters",
        ) {
            machine.records[0]["rel_path"] = path.into();
            machine.refuses(PLAYLIST, why)?;
        }
        Ok(())
    }),
    ("the image and the archive of a disc are one disc", || {
        let mut machine = Machine::new()?;
        machine.only("psx", "test-123", "psx/iso/Example/Title.iso", b"fixture")?;
        let mut archive = machine.records[0].clone();
        archive["rel_path"] = "psx/7z/Example/Title.7z".into();
        machine.records.push(archive);
        let listed = machine.says(&["--media-variants"])?;
        let disc = json!([{
            "disc": 1, "rel_path": "psx/iso/Example/Title.iso",
            "media": [
                {"rel_path": "psx/7z/Example/Title.7z", "format": "7z"},
                {"rel_path": "psx/iso/Example/Title.iso", "format": "iso"},
            ],
        }]);
        assert_eq!(
            (listed.as_array().unwrap().len(), &listed[0]["discs"]),
            (1, &disc)
        );
        machine.records.reverse();
        assert_eq!(machine.says(&["--media-variants"])?, listed);
        let plain = machine.says(&[])?;
        assert_eq!(
            plain[0]["discs"],
            json!([{"disc": 1, "rel_path": "psx/iso/Example/Title.iso"}])
        );
        assert_eq!(
            machine.plays("psx", &[])?,
            [machine.at("share/roms/psx/iso/Example/Title.iso")]
        );
        machine.records[1]["verified"] = false.into();
        machine.refuses(&["--media-variants"], "unverified ROM record refused")?;
        for other in [
            "psx/7z/Other/Title.7z",
            "psx/iso/Example/B.iso",
            "psx/7z/Example/B.7z",
            "psx/iso/Example/Title.7z",
            "ps2/7z/Example/Title.7z",
        ] {
            machine.records[1] = machine.records[0].clone();
            machine.records[0]["rel_path"] = "psx/iso/Example/Title.iso".into();
            machine.records[1]["rel_path"] = other.into();
            machine.refuses(
                &["--media-variants"],
                "conflicting media for psx:TEST-123 disc 1",
            )?;
        }
        Ok(())
    }),
    (
        "cartridges and GameCube discs are known by what they hold",
        || {
            let mut machine = Machine::new()?;
            let n64 = [&[0x80, 0x37, 0x12, 0x40][..], &[0; 55], b"N7EE\x01"].concat();
            let nds = [&[0; 12][..], b"N7EE", &[0; 496]].concat();
            let disc = gamecube("ABCD01", 0);
            for (platform, serial, path, good, cut) in [
                ("n64", "N7EE", "n64/z64/Example/Example.z64", &n64, 63),
                ("nds", "N7EE", "nds/nds/Example/Example.nds", &nds, 511),
                (
                    "ngc",
                    "ABCD01",
                    "ngc/iso/Example/Example.nkit.iso",
                    &disc,
                    31,
                ),
            ] {
                machine.only(platform, serial, path, good)?;
                if platform != "nds" {
                    let wanted = [machine.at(&format!("share/roms/{path}"))];
                    assert_eq!(machine.plays(platform, &[])?, wanted);
                }
                let launch = ["--launch-id", &format!("{platform}:{serial}")];
                machine.says(&launch)?;
                machine.file(path, &good[..cut])?;
                machine.remount()?;
                let why = if platform == "ngc" {
                    "identity mismatch"
                } else {
                    "unverified"
                };
                machine.refuses(&launch, why)?;
                let other = format!("X{}", &serial[1..]);
                machine.only(platform, &other, path, good)?;
                machine.refuses(&["--launch-id", &format!("{platform}:{other}")], why)?;
            }
            // The container of GameCube discs, also with the part NKit puts at its end.
            let launch = ["--launch-id", "ngc:GABCDE"];
            let path = "ngc/ciso/Example/Example.ciso";
            let good = ciso(&gamecube("GABCDE", 0));
            let nkit = [&good[..], b"NKIT  v2", &[0; 0x238]].concat();
            for bytes in [&good, &nkit] {
                machine.only("ngc", "GABCDE", path, bytes)?;
                machine.says(&launch)?;
            }
            for (bytes, why) in [
                (broken(&good, 0, b"CSO!"), "invalid GameCube CISO map"),
                (
                    broken(&good, 4, &[0; 4]),
                    "unsupported GameCube CISO geometry",
                ),
                (broken(&good, 8, &[0]), "invalid GameCube CISO map"),
                (broken(&good, 9, &[2]), "invalid GameCube CISO map"),
                (
                    broken(&good, 0x801c, &[0; 4]),
                    "GameCube disc ID or magic mismatch",
                ),
                (
                    broken(&nkit, 0x20_8000, b"bad!"),
                    "unexpected GameCube CISO payload",
                ),
                (good[..0x8070].to_vec(), "unexpected GameCube CISO payload"),
            ] {
                machine.only("ngc", "GABCDE", path, &bytes)?;
                machine.refuses(&launch, why)?;
            }
            machine.only("psx", "GABCDE", "psx/ciso/Example/Example.ciso", &good)?;
            machine.refuses(
                &["--launch-id", "psx:GABCDE"],
                "must be stored under ngc/ciso",
            )
        },
    ),
    (
        "a 3DS cartridge is known by its headers, and is not encrypted",
        || {
            let mut machine = Machine::new()?;
            let launch = ["--launch-id", "3ds:TSTE"];
            let mut good = vec![0; 0x5000];
            for (at, bytes) in [
                (0x100, &b"NCSD\x28\0\0\0TEST-001"[..]),
                (0x120, b"\x20\0\0\0\x08\0\0\0"),
                (0x4100, b"NCCH\x08\0\0\0TEST-001"),
                (0x4150, b"CTR-P-TSTE"),
                (0x418f, b"\x04"),
            ] {
                good = broken(&good, at, bytes);
            }
            for ending in ["3ds", "cci"] {
                let path = format!("3ds/{ending}/Example/Example.{ending}");
                machine.only("3ds", "TSTE", &path, &good)?;
                machine.says(&launch)?;
                let wanted = [machine.at(&format!("share/roms/{path}"))];
                assert_eq!(machine.plays("3ds", &[])?, wanted);
                machine.only("3ds", "TSTJ", &path, &good)?;
                machine.refuses(
                    &["--launch-id", "3ds:TSTJ"],
                    "3DS application identity mismatch",
                )?;
                machine.only("nds", "TSTE", &path, &good)?;
                machine.refuses(&["--launch-id", "nds:TSTE"], "expected platform/format")?;
                // A second name of the file.
                let file = machine.tree.at(&format!("vault/roms/{path}"));
                fs::hard_link(&file, file.with_file_name("Extra"))?;
                machine.only("3ds", "TSTE", &path, &good)?;
                machine.refuses(&launch, "unverified 3DS cartridge")?;
            }
            let path = "3ds/3ds/Game/Game.3ds";
            let (media, place, identity) = (
                "invalid 3DS media header",
                "invalid 3DS application bounds",
                "3DS application identity mismatch",
            );
            for (at, why) in [
                (0x100, media),
                (0x104, media),
                (0x108, identity),
                (0x120, place),
                (0x124, place),
                (0x18e, media),
                (0x4100, identity),
                (0x4104, identity),
                (0x4108, identity),
                (0x4150, identity),
                (0x418e, identity),
                (0x418f, "encrypted 3DS content is unavailable"),
            ] {
                let other = broken(&good, at, &[good[at] ^ 4]);
                machine.only("3ds", "TSTE", path, &other)?;
                machine
                    .refuses(&launch, why)
                    .map_err(|e| format!("{at:#x}: {e}"))?;
            }
            for (at, new, why) in [
                (0x120, 0x1f, place),
                (0x120, 0x21, place),
                (0x124, 0, place),
                (0x124, 7, identity),
            ] {
                machine.only("3ds", "TSTE", path, &broken(&good, at, &[new]))?;
                machine.refuses(&launch, why)?;
            }
            machine.only("3ds", "TSTE", path, &good[..good.len() - 1])?;
            machine.refuses(&launch, media)?;
            for (ending, why) in [
                ("cci", "must use its matching format directory"),
                ("iso", "must use its matching format directory"),
                ("7z", "implicit extraction refused"),
            ] {
                machine.only(
                    "3ds",
                    "TSTE",
                    &path.replace("e.3ds", &format!("e.{ending}")),
                    &good,
                )?;
                machine.refuses(&launch, why)?;
            }
            Ok(())
        },
    ),
    (
        "the machine that holds the library reads only its own view",
        || {
            let mut machine = Machine::host()?;
            let view = machine.at(&format!("home/media/{DISC}"));
            let said = machine.says(LAUNCH)?;
            assert_eq!(said["backend"], "romm-view");
            assert_eq!(
                said["argv"],
                json!(["/usr/bin/retroarch", "-L", CORE, view])
            );
            let named = [LAUNCH, &["--backend", "romm-view"]].concat();
            assert_eq!(machine.says(&named)?, said);
            let vault = machine.at("vault/roms");
            let other = [LAUNCH, &["--mount-root", &vault]].concat();
            machine.refuses(&other, "mount root differs from the RomM projection")?;
            let listed = machine.plays("psx", &[])?;
            assert_eq!(listed, [view.replace("Disc 2", "Disc 1"), view.clone()]);
            // Windows goes on over the share.
            let there = machine.plays("psx", &["--target", "windows"])?;
            assert_eq!(there[1], r"V:\roms\psx\cue\A & B\Original (Disc 2).cue");
            let both = [WINDOWS, &["--backend", "romm-view"]].concat();
            machine.refuses(&both, "requires its Linux host declaration")?;
            // The same from the layers of this machine, where the account may not take the view away.
            machine.layer()?;
            assert_eq!(machine.says(LAUNCH)?, said);
            assert_eq!(machine.plays("psx", &[])?, listed);
            for (text, why) in [
                (
                    machine.tree.get(VOLUMES).replace(":ro", ":rw"),
                    "one read-only RomM ROM volume required",
                ),
                ("[broken".into(), "90-romm.toml"),
            ] {
                machine.tree.put(VOLUMES, &text);
                machine.refuses(PLAYLIST, why)?;
                machine.refuses(LAUNCH, why)?;
            }
            machine.layered = false;
            machine.with("roms:ro", "roms:rw", |m| {
                m.refuses(PLAYLIST, "one read-only RomM ROM volume required")
            })?;
            // A core that is missing or a track others can write is refused here too.
            machine.root(&format!("mv {CORE} /usr/core"))?;
            machine.refuses(LAUNCH, "No such file")?;
            machine.root(&format!("mv /usr/core {CORE}"))?;
            machine.says(LAUNCH)?;
            let track = "@/home/media/psx/cue/A & B/Original (Disc 2).bin";
            let writable = "mount --bind '@/all/track' 'TRACK'".replace("TRACK", track);
            machine.root(&format!("echo fixture > @/all/track; {writable}"))?;
            for args in [PLAYLIST, LAUNCH] {
                machine.refuses(args, "media is not the expected read-only Vault file")?;
            }
            machine.root(&format!("umount '{track}'"))?;
            machine.says(LAUNCH)?;
            // Without the view there is no library: the share does not step in.
            machine.root("umount @/home/media")?;
            for args in [PLAYLIST, LAUNCH] {
                machine.refuses(args, "read-only Vault projection unavailable or incorrect")?;
            }
            Ok(())
        },
    ),
    (
        "GameCube discs say which settings files and which picture they want",
        || {
            let mut machine = Machine::host()?;
            machine.list = "home/media/assets/mios/catalogue.json";
            let path = "ngc/iso/Display test/Display test.nkit.iso";
            machine.only("ngc", "GABCDE", path, &gamecube("GABCDE", 1))?;
            let profiles = |machine: &Machine, more: &[&str]| {
                machine.says(&[&["--dolphin-profiles"], more].concat())
            };
            let wanted = |display: Value| {
                json!([{
                    "game_id": "ngc:GABCDE", "disc": 1, "revision": 1, "relative_path": path,
                    "cfg": "Display test.nkit.cfg", "opt": "Display test.nkit.opt",
                    "game_ini": "GABCDEr1.ini", "display": display,
                }])
            };
            let original = wanted(json!({"method": "original"}));
            assert_eq!(profiles(&machine, &[])?, original);
            // What a record says about the picture counts for nothing.
            let plain = machine.records[0].clone();
            machine.records[0]["display"] = json!({"method": "bundled_gecko"});
            machine.records[0]["revision"] = 0.into();
            machine.records[0]["aspect_ratio_index"] = 1.into();
            assert_eq!(profiles(&machine, &[])?, original);
            machine.records[0] = plain;
            let menu = wanted(json!({"method": "native_menu", "requires": "native_selection"}));
            let bare = machine.settings.clone();
            machine.settings += WIDE;
            assert_eq!(profiles(&machine, &[])?, menu);
            machine.with("GABCDEr1", "GABCDEr0", |m| {
                assert_eq!(profiles(m, &[])?, original);
                Ok(())
            })?;
            machine.with(
                "method = \"native_menu\"",
                "method = \"native_menu\"\ncode = \"x\"",
                |m| m.refuses(&["--dolphin-profiles"], "unverified Dolphin display rule"),
            )?;
            for (args, why) in [
                (&["--disc", "1"][..], "--disc requires --launch-id"),
                (&["--ssot", "/none"], "cannot read /none"),
            ] {
                machine.refuses(&[&["--dolphin-profiles"], args].concat(), why)?;
            }
            // A code is only named, and only one of the two known ones with the digest of its file.
            let digest = "1".repeat(64);
            let rule = |name: &str, digest: &str, more: &str| {
                format!("method = \"bundled_gecko\"\nname = \"{name}\"\ngame_ini_sha256 = \"{digest}\"\n{more}")
            };
            for name in ["16:9 Widescreen", "16:9 Widescreen v2"] {
                machine.with("method = \"native_menu\"", &rule(name, &digest, ""), |m| {
                    let display = json!({
                        "method": "bundled_gecko", "name": name, "game_ini_sha256": digest,
                        "requires": "verified_core_and_system_data",
                    });
                    assert_eq!(profiles(m, &[])?, wanted(display));
                    Ok(())
                })?;
            }
            let good = rule("16:9 Widescreen v2", &digest, "");
            for bad in [
                rule("16:9 Widescreen v2", &digest, "code = \"custom\""),
                rule("unreviewed", &digest, ""),
                rule("16:9 Widescreen v2", "garbage", ""),
                good.replace("bundled_gecko", "force_wide"),
                good.replace("bundled_gecko", "native_menu"),
            ] {
                machine.with("method = \"native_menu\"", &bad, |m| {
                    m.refuses(&["--dolphin-profiles"], "unverified Dolphin display rule")
                })?;
                let off = bad + "\n[other]";
                machine.with("widescreen = true", "widescreen = false", |m| {
                    let text = m.settings.replace("method = \"native_menu\"", &off);
                    m.tree.put("off.toml", &text);
                    assert_eq!(profiles(m, &["--ssot", &m.at("off.toml")])?, original);
                    Ok(())
                })?;
            }
            // Another disc than the file holds, and two games that would share their settings files.
            machine.records[0]["disc"] = 2.into();
            machine.refuses(&["--dolphin-profiles"], "GameCube disc identity changed")?;
            machine.records[0]["disc"] = 1.into();
            let other = "ngc/iso/Other/DISPLAY TEST.nkit.iso";
            machine.file(other, &gamecube("G12345", 1))?;
            machine.remount()?;
            let one = machine.records[0].clone();
            machine.records.push(json!({
                "verified": true, "platform": "ngc", "serial": "G12345", "title": "Other",
                "disc": 1, "rel_path": other,
            }));
            machine.refuses(
                &["--dolphin-profiles"],
                "unsafe or colliding per-title profile",
            )?;
            machine.records = vec![one];
            // The list must be the one of the library, as it is now.
            let why = "Dolphin profile catalogue is not the mounted read-only version";
            machine.list = "records.json";
            assert_eq!(profiles(&machine, &[])?, menu);
            machine.tree.put(
                "stale.json",
                &json!([machine.records[0]])
                    .to_string()
                    .replace("Example", "Stale"),
            );
            let stale = machine.at("stale.json");
            machine.refuses(&["--dolphin-profiles", "--records-json", &stale], why)?;
            // In layers as in one file; the account's own file may turn it off, but not break it.
            machine.list = "home/media/assets/mios/catalogue.json";
            machine.settings =
                bare.replacen("[services.romm]", &format!("{WIDE}\n[services.romm]"), 1);
            machine.layer()?;
            assert_eq!(profiles(&machine, &[])?, menu);
            let own = "ops/user.d/95-graphics.toml";
            machine.tree.put(
                own,
                "[gaming.retroarch.dolphin]\nprefer_verified_widescreen = false\n",
            );
            assert_eq!(profiles(&machine, &[])?, original);
            machine.tree.put(own, "[gaming.retroarch]\ndolphin = 0\n");
            machine.refuses(&["--dolphin-profiles"], "invalid Dolphin defaults")?;
            machine.layered = false;
            // A client reads it over the share, which has to be read only for this.
            machine.settings = SETTINGS.into();
            machine.list = "share/roms/assets/mios/catalogue.json";
            machine.write_records();
            machine.remount()?;
            machine.refuses(&["--dolphin-profiles"], why)?;
            machine.root("mount -o remount,ro @/share")?;
            assert_eq!(profiles(&machine, &[])?, original);
            assert_eq!(profiles(&machine, &["--target", "windows"])?, original);
            // The container has the header of the disc behind its own.
            let path = "ngc/ciso/Display test/Display test.ciso";
            machine.only("ngc", "GABCDE", path, &ciso(&gamecube("GABCDE", 1)))?;
            machine.write_records();
            machine.remount()?;
            machine.root("mount -o remount,ro @/share")?;
            let said = profiles(&machine, &[])?;
            assert_eq!(
                (&said[0]["cfg"], &said[0]["revision"]),
                (&json!("Display test.cfg"), &json!(1))
            );
            machine.root("rm @/vault/roms/assets/mios/catalogue.json; ln -s @/records.json @/vault/roms/assets/mios/catalogue.json")?;
            machine.remount()?;
            machine.root("mount -o remount,ro @/share")?;
            machine.refuses(&["--dolphin-profiles"], why)?;
            machine.root("umount @/share")?;
            machine.refuses(
                &["--dolphin-profiles", "--records-json", &stale],
                "Vault mount is unavailable",
            )
        },
    ),
];
const WIDE: &str = r#"
[gaming.retroarch.dolphin]
prefer_verified_widescreen = true
[gaming.retroarch.dolphin.wide_profiles.GABCDEr1]
method = "native_menu"
"#;
