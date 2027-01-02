// AI-hint: The game with two ways to run, emulated or as an installed port: checks both, asks the person in PlayMode.qml with keys or a gamepad, and becomes the one picked.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_game_catalogue.rs, usr/share/mios/quickshell/PlayMode.qml, tools/native/mios-inputd/src/main.rs
//! Only the settings say what may run. What the window was opened with must still hold when it is answered.
use super::{
    catalogue, is_retroarch, is_true, items, launch_command, media,
    media::{home, installed, is_read_only, is_real, may, pinned, private_core, user, Library},
    must, pattern, relative, resolved, row, rows, spoken, text, word, Entry, Policy,
};
use crate::support::{Json, Outcome};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MIB: u64 = 1024 * 1024;
const WINDOW: &str = "/usr/share/mios/quickshell/PlayMode.qml";
pattern!(PROJECT, r"\A[a-z0-9][a-z0-9-]{0,63}\z");
pattern!(RELEASE, r"\A[0-9]+(\.[0-9]+){1,3}\z");
pattern!(APPIMAGE, r"\A[A-Za-z0-9_-]+\.appimage\z");
pattern!(DATA, r"\A[A-Za-z0-9_-]+\.o2r\z");
pattern!(PACKAGE, r"\A[A-Za-z0-9][A-Za-z0-9_.-]*\.(zip|appimage)\z");
pattern!(CONFIG, r"\A[a-z0-9_-]+\.json\z");
pattern!(EVENT, r"\A/dev/input/event[0-9]+\z");
pattern!(PAD_ID, r"\A0x[0-9a-f]{4}/0x[0-9a-f]{4}\z");

/// A command, and the private folder of an installed port.
#[derive(Clone, PartialEq)]
pub struct Way {
    argv: Vec<String>,
    work: Option<PathBuf>,
}

/// How this disc can be played here: `retroarch`, `native` or both.
pub fn ways(
    id: &str,
    entry: &Entry,
    policy: &Policy,
    library: &Library,
    disc: i64,
) -> Outcome<BTreeMap<&'static str, Way>> {
    let medium = entry.discs.get(&disc);
    let medium = medium.ok_or("no unique selection for disc")?;
    let (path, _) = library.medium(entry, &medium.path)?;
    let about = path.metadata()?;
    must!(
        is_read_only(&path)? && about.dev() == library.view.metadata()?.dev() && about.nlink() == 1,
        "trusted read-only game required"
    );
    let Some(port) = policy.port(id).filter(|port| !rows(port).is_empty()) else {
        let argv = launch_command(entry, policy, library, disc)?;
        return Ok(BTreeMap::from([("retroarch", Way { argv, work: None })]));
    };
    must!(
        port.get("disc") == Some(&Json::Int(disc)),
        "wrong disc for installed port"
    );
    pinned(&path, word(port, "rom_sha256")?)?;
    let ready = [
        ("retroarch", emulated(policy, port, entry, &path)),
        ("native", installed_port(port, &path, library)),
    ];
    let ready = ready
        .into_iter()
        .filter_map(|(name, way)| Some((name, way.ok()?)));
    let ready: BTreeMap<_, _> = ready.collect();
    must!(!ready.is_empty(), "neither verified runtime is available");
    library.recheck()?;
    must!(
        library.is_same_device()? && is_read_only(&library.view)?,
        "library mount changed"
    );
    Ok(ready)
}

fn emulated(policy: &Policy, port: &Json, entry: &Entry, medium: &Path) -> Outcome<Way> {
    let core = Path::new(&entry.core);
    must!(
        media::is_root_owned_core(&entry.core) && policy.launcher == "/usr/bin/retroarch",
        "unexpected emulator installation"
    );
    let launcher = Path::new(&policy.launcher);
    installed(launcher)?;
    must!(may(launcher, libc::X_OK), "native RetroArch unavailable");
    let core = if core.exists() {
        installed(core)?;
        core.to_owned()
    } else {
        // A release the settings name by its digest, where the system has no such core.
        let own = private_core(spoken(Path::new(core.file_name().unwrap_or_default()))?)?;
        pinned(&own, core_digest(policy, port, &entry.platform)?)?;
        own
    };
    let argv = [
        &*policy.launcher,
        "-f",
        "-L",
        spoken(&core)?,
        spoken(medium)?,
    ];
    Ok(Way {
        argv: argv.map(str::to_owned).to_vec(),
        work: None,
    })
}

/// An AppImage in the library is the very file that gets installed, so one digest is enough for both.
fn package_digest(port: &Json) -> Outcome<&str> {
    if !word(port, "package")?.ends_with(".appimage") {
        return word(port, "package_sha256");
    }
    let digest = word(port, "appimage_sha256")?;
    must!(
        port.get("package_sha256")
            .is_none_or(|own| own.as_str() == Some(digest)),
        "conflicting AppImage release pins"
    );
    Ok(digest)
}
/// The digest of an account's core: one for the platform, or the older one of the game.
fn core_digest<'a>(policy: &'a Policy, port: &'a Json, platform: &str) -> Outcome<&'a str> {
    const KEY: &str = "private_core_sha256";
    let pins = policy.own.get(KEY);
    must!(
        pins.is_none_or(|pins| matches!(pins, Json::Dict(_))),
        "invalid private core pins"
    );
    let Some(digest) = pins.and_then(|pins| pins.get(platform)) else {
        return word(port, KEY);
    };
    must!(
        port.get(KEY).is_none_or(|own| own == digest),
        "conflicting private core pins"
    );
    Ok(digest.as_str().ok_or("invalid private core pins")?)
}

/// The library may carry the package of a port, but only the copy installed by root can run.
fn installed_port(port: &Json, medium: &Path, library: &Library) -> Outcome<Way> {
    let (project, release) = (word(port, "project")?, word(port, "release")?);
    let (app, archive) = (word(port, "appimage")?, word(port, "package")?);
    let data = word(port, "data")?;
    must!(
        PROJECT.is_match(project)
            && RELEASE.is_match(release)
            && APPIMAGE.is_match(app)
            && DATA.is_match(data)
            && PACKAGE.is_match(archive),
        "invalid installed port profile"
    );
    let package = medium.with_file_name(".native").join(project);
    let package = package.join("linux-x86_64").join(archive);
    must!(
        package.metadata()?.dev() == library.view.metadata()?.dev() && is_read_only(&package)?,
        "native package must share the read-only library"
    );
    pinned(&package, package_digest(port)?)?;
    let program = Path::new("/opt/mios/games")
        .join(project)
        .join(release)
        .join(app);
    installed(&program)?;
    pinned(&program, word(port, "appimage_sha256")?)?;
    must!(may(&program, libc::X_OK), "port is not executable");
    let work = home()?.join(".local/share/mios/native-ports").join(project);
    must!(resolved(&work)? == work, "redirected port data directory");
    must!(
        !work.exists() || is_private(&work)?,
        "private port data directory required"
    );
    let made = work.join(data);
    let first = match made.symlink_metadata() {
        Err(_) => true,
        Ok(about) => {
            must!(
                about.is_file() && about.size() > 0 && about.nlink() == 1 && about.uid() == user(),
                "invalid private port data"
            );
            false
        }
    };
    // On its first run a port takes the game itself, and makes its data out of it.
    let mut argv = vec![spoken(&program)?.to_owned()];
    argv.extend(
        first
            .then(|| spoken(medium))
            .transpose()?
            .map(str::to_owned),
    );
    Ok(Way {
        argv,
        work: Some(work),
    })
}
fn is_private(folder: &Path) -> Outcome<bool> {
    let about = folder.metadata()?;
    Ok(about.is_dir() && about.uid() == user() && about.mode() & 0o077 == 0)
}

/// The list of games as its keeper wrote it. A file system in between can show the one from before, so the
/// settings may allow reading it from the Vault folder itself. No game is ever opened there.
pub fn records(policy: &Policy, library: &Library) -> Outcome<Vec<u8>> {
    const LIMIT: u64 = 32 * MIB;
    let source = policy.own.get("native_choice_catalogue_source");
    let writer = match source.map(Json::as_str) {
        None | Some(Some("read_only_view")) => None,
        Some(Some("vault_writer")) if library.lower.is_some() => library.lower.as_ref(),
        _ => return Err("unavailable catalogue authority".into()),
    };
    let root = writer.unwrap_or(&library.view);
    let path = root.join("assets/mios/catalogue.json");
    let about = path.metadata()?;
    let device = root.metadata()?.dev();
    must!(
        is_real(&path)?
            && about.is_file()
            && (1..=LIMIT).contains(&about.size())
            && about.nlink() == 1
            && about.dev() == device,
        "invalid authoritative catalogue"
    );
    if writer.is_none() {
        library.same_as_below(&path)?;
        must!(is_read_only(&path)?, "unavailable read-only catalogue");
        return Ok(fs::read(&path)?);
    }
    // Step by step from an open folder, so that none of them can be swapped for a link on the way.
    let trusted =
        |file: &File| -> Outcome<bool> {
            let about = file.metadata()?;
            Ok([0, user()].contains(&about.uid())
                && about.mode() & 0o022 == 0
                && about.dev() == device)
        };
    let mut folder = open(root, libc::O_DIRECTORY)?;
    for part in ["assets", "mios", "catalogue.json"] {
        must!(trusted(&folder)?, "untrusted Vault catalogue directory");
        let below = format!("/proc/self/fd/{}/{part}", folder.as_raw_fd());
        let kind = if part.contains('.') {
            libc::O_NONBLOCK
        } else {
            libc::O_DIRECTORY
        };
        folder = open(Path::new(&below), kind)?;
    }
    let mut file = folder;
    let about = file.metadata()?;
    must!(
        about.is_file()
            && trusted(&file)?
            && about.nlink() == 1
            && (1..=LIMIT).contains(&about.size()),
        "untrusted Vault writer manifest"
    );
    let mut data = Vec::new();
    Read::by_ref(&mut file)
        .take(LIMIT + 1)
        .read_to_end(&mut data)?;
    let now = path.symlink_metadata()?;
    let changed =
        |about: &fs::Metadata| (about.ino(), about.dev(), about.ctime(), about.ctime_nsec());
    must!(
        data.len() as u64 == about.size() && changed(&about) == changed(&now) && is_real(&path)?,
        "Vault catalogue changed while reading"
    );
    Ok(data)
}
fn open(path: &Path, flags: i32) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(flags | libc::O_NOFOLLOW)
        .open(path)
}

/// Asks how this game is to run and becomes that program, or with `check` only says what is possible.
pub fn game(settings: &Json, id: &str, check: bool) -> Outcome<()> {
    let policy = Policy::of(settings)?;
    let romm = settings
        .get("containers")
        .and_then(|all| all.get("mios-romm"));
    let set = policy
        .own
        .get("default_storage_backend")
        .and_then(Json::as_str);
    let backend = match romm {
        Some(_) => "romm-view",
        None => set.unwrap_or("smb"),
    };
    let library = Library::open(settings, &policy, backend, None)?;
    let raw = records(&policy, &library)?;
    let listed = Json::parse_unique(std::str::from_utf8(&raw)?)?;
    let mut found = catalogue(&listed, &policy)?;
    let entry = found.remove(id).ok_or("unknown game identity")?;
    let port = policy
        .port(id)
        .ok_or("not a managed dual-runtime shortcut")?;
    let disc = super::whole(port.get("disc")).ok_or("invalid disc number")?;
    let first = ways(id, &entry, &policy, &library, disc)?;
    if check {
        let modes = first.keys().map(|mode| text(mode)).collect();
        let new = first.get("native").is_some_and(|way| way.argv.len() > 1);
        let said = row(vec![
            ("game_id", text(id)),
            ("modes", Json::List(modes)),
            ("first_run", Json::Bool(new)),
        ]);
        println!("{}", said.dumps(false, true));
        return Ok(());
    }
    let cover = items(Some(&listed)).iter().find_map(|record| {
        let same = record.get("game_id") == Some(&text(id))
            && record.get("disc") == Some(&Json::Int(disc));
        same.then(|| cover(record, &library.view)).flatten()
    });
    let modes: Vec<&str> = first.keys().copied().collect();
    let picked = pick(&entry.title, word(port, "label")?, &modes, cover.as_deref())?;
    let Some((mode, way)) = first.get_key_value(&*picked) else {
        return Ok(());
    };
    let now = Library::open(settings, &policy, backend, None)?;
    let same = ways(id, &entry, &policy, &now, disc)?.get(mode) == Some(way)
        && records(&policy, &library)? == raw;
    must!(
        same,
        "library, data or installation changed while selecting"
    );
    let mut program = Command::new(&way.argv[0]);
    program.args(&way.argv[1..]);
    if let Some(work) = &way.work {
        // What the port saves is this person's alone.
        // SAFETY: umask only takes a number.
        unsafe { libc::umask(0o077) };
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(work)?;
        must!(
            resolved(work)? == *work && is_private(work)?,
            "unsafe port data directory"
        );
        start_full_screen(port, work)?;
        program
            .envs(pad_settings(&|name| std::env::var(name).ok()))
            .env("SHIP_HOME", work)
            .current_dir(work);
    } else {
        let home = home()?;
        let argv: Vec<&str> = way.argv.iter().map(String::as_str).collect();
        must!(
            is_retroarch(&argv, &home),
            "expected the managed RetroArch command"
        );
        program.current_dir(home);
    }
    Err(program.exec().into())
}
/// The picture of the box, when the record names a checked one.
fn cover(record: &Json, view: &Path) -> Option<PathBuf> {
    let art = record.get("artwork")?.get("Boxarts")?;
    let path = view.join(relative(art.get("rel_path")?.as_str()?).ok()?);
    let fits = path.starts_with(view.join("assets/retroarch"))
        && path.extension().is_some_and(|ending| ending == "png")
        && path.metadata().ok()?.size() < 8 * MIB;
    let known = fits && pinned(&path, art.get("sha256")?.as_str()?).is_ok();
    known.then_some(path)
}

/// Shows the window and waits for the answer: one of `modes`, or nothing when it was closed.
fn pick(title: &str, label: &str, modes: &[&str], cover: Option<&Path>) -> Outcome<String> {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    must!(
        set("WAYLAND_DISPLAY") || set("DISPLAY"),
        "A graphical session is required to choose a game runtime"
    );
    let asked = row(vec![
        ("title", text(title)),
        ("label", text(label)),
        (
            "modes",
            Json::List(modes.iter().map(|mode| text(mode)).collect()),
        ),
        (
            "cover",
            text(&cover.map_or("".into(), Path::to_string_lossy)),
        ),
    ]);
    // Not standard output: there Quickshell writes its log.
    let answer = tempfile::Builder::new().prefix("mios-play-").tempfile()?;
    let status = Command::new("quickshell")
        .args(["--path", WINDOW])
        .env("MIOS_PLAY_MODE", asked.dumps(false, true))
        .env("MIOS_PLAY_REPLY", answer.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|why| format!("quickshell: {why}"))?;
    must!(
        status.success(),
        "the window that asks for the game runtime failed: {status}"
    );
    Ok(fs::read_to_string(answer.path())?)
}

/// Full screen for the first run of a port. Settings that are there already are the person's.
fn start_full_screen(port: &Json, work: &Path) -> Outcome<()> {
    if !is_true(port, "fullscreen") {
        return Ok(());
    }
    let name = word(port, "config")?;
    must!(CONFIG.is_match(name), "invalid port configuration file");
    let path = work.join(name);
    if let Ok(about) = path.symlink_metadata() {
        must!(
            about.is_file()
                && about.nlink() == 1
                && about.uid() == user()
                && about.size() <= 8 * MIB,
            "unsafe profile configuration"
        );
        return Ok(());
    }
    let mut file = File::create_new(path)?;
    file.write_all(br#"{"Window": {"Fullscreen": {"Enabled": true}}}"#)?;
    Ok(file.sync_all()?)
}

// ---------------------------------------------------------------- gamepads

const IGNORED: &str = "SDL_GAMECONTROLLER_IGNORE_DEVICES";
const ONLY: &str = "SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT";
const STEAM_PAD: &str = "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD";
type Look<'a> = &'a dyn Fn(&str) -> Option<String>;

/// What makes a port use the virtual pad of mios-inputd where Steam hides every pad of that kind.
/// Nothing when Steam gives the game a pad of its own: then its overlay has to be able to switch it.
/// Nothing either when something is amiss, as a pad that comes or goes must not stop the game.
fn pad_settings(env: Look) -> Vec<(&'static str, String)> {
    let hidden = env(IGNORED).unwrap_or_default().to_lowercase();
    if env(STEAM_PAD).as_deref() == Some("1") || hidden.is_empty() {
        return Vec::new();
    }
    let hidden: Vec<&str> = hidden.split(',').collect();
    let pads = virtual_pads(&hidden).unwrap_or_default();
    if pads.is_empty() {
        return Vec::new();
    }
    let mut kinds: Vec<&str> = pads.iter().map(|pad| &*pad.1).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let nodes: Vec<&str> = pads.iter().map(|pad| &*pad.0).collect();
    vec![
        ("SDL_JOYSTICK_DEVICE", nodes.join(":")),
        ("SDL_JOYSTICK_HIDAPI", "0".into()),
        (STEAM_PAD, "0".into()),
        (IGNORED, String::new()),
        (ONLY, kinds.join(",")),
    ]
}
/// The device file and kind (`0x<vendor>/0x<product>`) of each pad the running mios-inputd made, of those hidden.
fn virtual_pads(hidden: &[&str]) -> Outcome<Vec<(String, String)>> {
    let none = Ok(Vec::new());
    let record = PathBuf::from(format!("/run/user/{}/mios-inputd-active.json", user()));
    let about = record.symlink_metadata()?;
    let ours = about.is_file()
        && about.uid() == user()
        && about.size() <= MIB
        && about.mode() & 0o022 == 0
        && is_real(&record)?;
    if !ours {
        return none;
    }
    let state = Json::parse_unique(&fs::read_to_string(&record)?)?;
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())?;
    let written = super::whole(state.get("timestamp_ms")).ok_or("no time")?;
    let remote = !matches!(
        state.get("native_remote"),
        None | Some(Json::Bool(false) | Json::Null)
    );
    let process = super::whole(state.get("pid")).ok_or("no process")?;
    let process = PathBuf::from(format!("/proc/{process}"));
    if now.abs_diff(written) > 6000
        || remote
        || process.metadata()?.uid() != user()
        || process.join("exe").canonicalize()? != Path::new("/usr/libexec/mios/mios-inputd")
    {
        return none;
    }
    let mut pads = Vec::new();
    for device in items(state.get("devices")) {
        let source = word(device, "path")?;
        if !EVENT.is_match(source) {
            continue;
        }
        let wanted = source.replace("/dev/input/", "mios-vctl-");
        for event in events()? {
            let about = event.join("device");
            let read = |name: &str| fs::read_to_string(about.join(name));
            if !event
                .canonicalize()?
                .starts_with("/sys/devices/virtual/input")
                || read("name")?.trim() != wanted
            {
                continue;
            }
            let node = Path::new("/dev/input").join(event.file_name().unwrap_or_default());
            let kind = format!(
                "0x{}/0x{}",
                read("id/vendor")?.trim(),
                read("id/product")?.trim()
            );
            let kind = kind.to_lowercase();
            let pad = (spoken(&node)?.to_owned(), kind);
            if node.symlink_metadata()?.file_type().is_char_device()
                && may(&node, libc::R_OK)
                && is_real(&node)?
                && PAD_ID.is_match(&pad.1)
                && hidden.contains(&&*pad.1)
                && !pads.contains(&pad)
            {
                pads.push(pad);
            }
        }
    }
    Ok(pads)
}
/// `/sys/class/input/event*`, by number.
fn events() -> Outcome<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/sys/class/input")? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let number = name.strip_prefix("event").map(str::parse::<u32>);
        if let Some(Ok(number)) = number {
            found.push((number, path));
        }
    }
    found.sort();
    Ok(found.into_iter().map(|row| row.1).collect())
}

/// What PlayMode.qml starts to hear of the gamepad.
pub const PAD: &str = "--gamepad-steps";
const E: u32 = b'E' as u32;
const KEYS: usize = 96;
const ABS_X: u32 = 0;
const ABS_Y: u32 = 1;
const ABS_HAT0X: u32 = 0x10;
const ABS_HAT0Y: u32 = 0x11;
const BTN_SOUTH: usize = 0x130;
const BTN_EAST: usize = 0x131;
const BTN_START: usize = 0x13b;
const BTN_DPAD: std::ops::Range<usize> = 0x220..0x224;

/// Prints `launch`, `cancel` or `move` each time a button of the first gamepad goes down, until nobody listens.
pub fn pad_steps() -> i32 {
    // SAFETY: this only takes numbers. The window ends and so does this.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    let env = |name: &str| std::env::var(name).unwrap_or_default().to_lowercase();
    let (hidden, only, steam) = (env(IGNORED), env(ONLY), env(STEAM_PAD) == "1");
    let wanted = move |kind: &str| {
        let list = |text: &str| text.split(',').any(|one| one.trim() == kind);
        match kind {
            "0x28de/0x11ff" if steam => true,
            _ if !only.trim().is_empty() => list(&only),
            _ => !list(&hidden),
        }
    };
    let mut pad: Option<Pad> = None;
    // The first look only tells what is held already.
    let mut held: Option<[bool; 3]> = None;
    for turn in 0_u64.. {
        if pad.is_none() && turn % 20 == 0 {
            let paths = events().unwrap_or_default();
            pad = paths.iter().find_map(|path| Pad::open(path, &wanted));
        }
        let now = pad.as_ref().and_then(|pad| pad.held().ok());
        if now.is_none() {
            pad = None;
        }
        if let (Some([false, false, false]), Some([launch, cancel, moved])) = (held, now) {
            let step = match (cancel, launch, moved) {
                (true, ..) => "cancel",
                (_, true, _) => "launch",
                (.., true) => "move",
                _ => "",
            };
            if !step.is_empty() && writeln!(std::io::stdout(), "{step}").is_err() {
                return 0;
            }
        }
        held = now;
        std::thread::sleep(Duration::from_millis(28));
    }
    0
}
struct Pad {
    device: File,
    /// The axes it has, with the distance from the middle that counts as a step.
    axes: Vec<(u32, i64, i64)>,
}
impl Pad {
    fn open(event: &Path, wanted: &dyn Fn(&str) -> bool) -> Option<Pad> {
        let id = |name| fs::read_to_string(event.join("device/id").join(name)).ok();
        let kind = format!("0x{}/0x{}", id("vendor")?.trim(), id("product")?.trim());
        let path = Path::new("/dev/input").join(event.file_name()?);
        let device = wanted(&kind.to_lowercase()).then(|| File::open(path).ok())??;
        let mut pad = Pad {
            device,
            axes: Vec::new(),
        };
        let keys = pad.bits::<KEYS>(0x21).ok()?;
        let axes = pad.bits::<8>(0x23).ok()?;
        if !has(&keys, BTN_SOUTH) || !has(&axes, ABS_X as usize) || !has(&axes, ABS_Y as usize) {
            return None;
        }
        for axis in [ABS_X, ABS_Y, ABS_HAT0X, ABS_HAT0Y] {
            if has(&axes, axis as usize) {
                let about = pad.axis(axis).ok()?;
                let (low, high) = (i64::from(about.minimum), i64::from(about.maximum));
                let middle = (low + high) / 2;
                // As far as 17000 of the 32767 that SDL counts to.
                pad.axes
                    .push((axis, middle, (high - middle) * 17_000 / 32_767));
            }
        }
        Some(pad)
    }
    fn held(&self) -> std::io::Result<[bool; 3]> {
        let keys = self.bits::<KEYS>(0x18)?;
        let mut moved = BTN_DPAD.into_iter().any(|key| has(&keys, key));
        for (axis, middle, far) in &self.axes {
            moved |= (i64::from(self.axis(*axis)?.value) - middle).abs() > *far;
        }
        Ok([
            has(&keys, BTN_SOUTH) || has(&keys, BTN_START),
            has(&keys, BTN_EAST),
            moved,
        ])
    }
    fn bits<const SIZE: usize>(&self, number: u32) -> std::io::Result<[u8; SIZE]> {
        let mut bits = [0; SIZE];
        self.ask(libc::_IOR::<[u8; SIZE]>(E, number), &mut bits)?;
        Ok(bits)
    }
    fn axis(&self, axis: u32) -> std::io::Result<libc::input_absinfo> {
        // SAFETY: the structure is plain integers.
        let mut about: libc::input_absinfo = unsafe { std::mem::zeroed() };
        self.ask(
            libc::_IOR::<libc::input_absinfo>(E, 0x40 + axis),
            &mut about,
        )?;
        Ok(about)
    }
    fn ask<T>(&self, request: libc::Ioctl, answer: &mut T) -> std::io::Result<()> {
        // SAFETY: each request carries the size of the live value it writes.
        match unsafe { libc::ioctl(self.device.as_raw_fd(), request, std::ptr::from_mut(answer)) } {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        }
    }
}
fn has(bits: &[u8], number: usize) -> bool {
    bits.get(number / 8)
        .is_some_and(|byte| byte >> (number % 8) & 1 == 1)
}
