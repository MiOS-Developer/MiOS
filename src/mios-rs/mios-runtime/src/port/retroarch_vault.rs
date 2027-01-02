// AI-hint: retroarch_vault.py: the launch plan for one game of the mounted library on a PS5: the emulator's own settings file, its command line, and the window rules of the picture-in-picture chat.
// AI-related: usr/libexec/mios/ps5/retroarch_vault.py, src/mios-rs/mios-runtime/src/port/mios_game_catalogue.rs, usr/share/mios/mios.toml [ps5.retroarch] [gaming.catalogue]
//! It starts nothing. A command line is only given when the library is mounted from the wanted kind
//! of storage and the emulator and core are the system's own files, which nobody else can change.
use crate::{
    port::{
        mios_game_catalogue::{
            climbs, is_canonical, is_platform, is_serial, is_url, resolved, strip,
            whole,
        },
        mios_rdp_data::quoted,
    },
    support::{float_repr, Json},
};
use std::{
    fmt::Display,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Component, Path, PathBuf},
};

pub const TOOLS: &[crate::Tool] = &[("retroarch_vault.py", main)];

const USAGE: &str = "usage: retroarch_vault.py <launch-plan|pip-rules> [args]";
const PLAN_USAGE: &str = "usage: retroarch_vault.py launch-plan --entry-json <mios-game-catalogue-title-json> [--disc <number>] [--backend <smb|nfs|cephfs>] [--aspect <ratio>] [--refresh-hz <hz>] [--config-dir <existing-private-absolute-directory>]";
/// The emulator's number for each picture shape.
const ASPECTS: [(&str, u8); 5] = [
    ("4:3", 0),
    ("16:9", 1),
    ("16:10", 2),
    ("1:1", 3),
    ("core", 22),
];
/// What the kernel calls a mount of each kind of storage.
const BACKENDS: [(&str, &[&str]); 3] = [
    ("smb", &["cifs"]),
    ("nfs", &["nfs", "nfs4"]),
    ("cephfs", &["ceph"]),
];
const EXECUTABLE: &str = "/usr/bin/retroarch";

type Res<T> = Result<T, String>;
fn fail<T>(why: impl Display) -> Res<T> {
    Err(why.to_string())
}
fn said(text: &str) -> String {
    quoted(&Json::Str(text.into()))
}
fn show(value: Option<&Json>) -> String {
    quoted(value.unwrap_or(&Json::Null))
}
fn text(value: &str) -> Json {
    Json::Str(value.into())
}
fn optional(value: Option<&str>) -> Json {
    value.map_or(Json::Null, text)
}
fn row(items: Vec<(&str, Json)>) -> Json {
    let items = items.into_iter().map(|(key, value)| (key.into(), value));
    Json::Dict(items.collect())
}

/// Where the system's files are; a test puts them elsewhere.
struct Places {
    /// Everything above it is trusted without a look.
    top: PathBuf,
    executable: PathBuf,
    cores: Vec<PathBuf>,
    mounts: PathBuf,
    /// The owner the system's files must have.
    system: u32,
}
impl Places {
    fn real() -> Places {
        Places {
            top: "/".into(),
            executable: EXECUTABLE.into(),
            cores: ["/usr/lib64/libretro", "/usr/lib/libretro"]
                .map(PathBuf::from)
                .into(),
            mounts: "/proc/self/mountinfo".into(),
            system: 0,
        }
    }

    /// `directory`, opened part by part: no link on the way and no folder somebody else can write in.
    /// `private`: it belongs to this account and only that may enter it.
    fn folder(&self, directory: &Path, private: bool) -> Res<File> {
        let shown = directory.display();
        let own = if private { euid() } else { self.system };
        if !directory.is_absolute() || climbs(&directory.to_string_lossy()) {
            return fail(format!(
                "directory must be an absolute path without parent traversal: {shown}"
            ));
        }
        let missing = |why: std::io::Error| {
            format!("directory is missing, inaccessible, or traverses a symlink: {shown}: {why}")
        };
        let parts = directory.strip_prefix(&self.top);
        let parts = parts.map_err(|_| format!("directory is outside the system: {shown}"))?;
        let mut folder = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.top)
            .map_err(missing)?;
        let top = folder.metadata().map_err(missing)?;
        if top.uid() != self.system || top.mode() & 0o022 != 0 {
            return fail(format!(
                "directory path has an untrusted root ancestor: {shown}"
            ));
        }
        let parts: Vec<Component> = parts.components().collect();
        if parts.is_empty() && private {
            return fail(format!(
                "directory has untrusted ownership or permissions: {shown}"
            ));
        }
        for (index, part) in parts.iter().enumerate() {
            folder = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(inside(&folder, &part.as_os_str().to_string_lossy()))
                .map_err(missing)?;
            let meta = folder.metadata().map_err(missing)?;
            let (uid, mode) = (meta.uid(), meta.mode());
            let why = if index + 1 < parts.len() {
                // /tmp is open to all, but only the owner of a folder in it can replace that folder.
                let sticky = private && uid == self.system && mode & libc::S_ISVTX != 0;
                if uid != self.system && uid != own {
                    "path has an untrusted parent directory"
                } else if mode & 0o022 != 0 && !sticky {
                    "path has a group/world-writable parent directory"
                } else {
                    continue;
                }
            } else if uid != own {
                "directory has untrusted ownership"
            } else if private && mode & 0o777 != 0o700 {
                "directory must have private owner-only rwx permissions"
            } else if !private && mode & 0o022 != 0 {
                "system directory is group/world-writable"
            } else {
                continue;
            };
            return fail(format!("{why}: {shown}"));
        }
        Ok(folder)
    }

    /// Whether `name` in `folder` is a plain file of the system that only the system can change.
    fn owns(&self, folder: &File, name: &str, runs: bool) -> bool {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(inside(folder, name));
        let Ok(meta) = file.and_then(|file| file.metadata()) else {
            return false;
        };
        let mode = meta.mode();
        meta.is_file()
            && meta.uid() == self.system
            && mode & 0o022 == 0
            && (!runs || mode & 0o111 != 0)
    }

    fn has_emulator(&self) -> bool {
        let (folder, name) = (self.executable.parent(), self.executable.file_name());
        let folder = folder.and_then(|folder| self.folder(folder, false).ok());
        folder
            .zip(name)
            .is_some_and(|(folder, name)| self.owns(&folder, &name.to_string_lossy(), true))
    }

    /// The installed cores that only the system can change.
    fn installed(&self) -> Vec<String> {
        let mut found = Vec::new();
        for path in &self.cores {
            let Ok(folder) = self.folder(path, false) else {
                continue;
            };
            let names = fs::read_dir(inside(&folder, "")).into_iter().flatten();
            for name in names.flatten().map(|entry| entry.file_name()) {
                let name = name.to_string_lossy();
                if name.ends_with("_libretro.so") && self.owns(&folder, &name, false) {
                    found.push(path.join(&*name).to_string_lossy().into_owned());
                }
            }
        }
        found.sort();
        found.dedup();
        found
    }

    /// The kind of storage mounted exactly at `mount`, if it is one the library may come from.
    fn backend(&self, mount: &Path) -> Option<&'static str> {
        if !mount.is_absolute() || mount.is_symlink() || !is_mount(mount) {
            return None;
        }
        let real = mount.canonicalize().ok()?;
        let table = fs::read_to_string(&self.mounts).ok()?;
        let kinds: Vec<&str> = table
            .lines()
            .filter_map(|line| {
                let (left, right) = line.split_once(" - ")?;
                let at = left.split_whitespace().nth(4)?;
                let mut right = right.split_whitespace();
                let kind = right.next()?;
                right.next()?;
                (Path::new(&unescape(at)) == real).then_some(kind)
            })
            .collect();
        let mut known = BACKENDS.iter().filter(|(_, names)| {
            !kinds.is_empty() && kinds.iter().all(|kind| names.contains(kind))
        });
        known.next().map(|(backend, _)| *backend)
    }
}

/// `name` in an open folder, whatever has become of the folder's path since.
fn inside(folder: &File, name: &str) -> String {
    format!("/proc/self/fd/{}/{name}", folder.as_raw_fd())
}
fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}
/// This account's number, if the system knows the account.
fn account() -> Res<u32> {
    let uid = euid();
    // SAFETY: the answer is only compared with null.
    if unsafe { libc::getpwuid(uid) }.is_null() {
        return fail("the current effective UID has no local account");
    }
    Ok(uid)
}
fn is_mount(path: &Path) -> bool {
    let Ok(own) = fs::symlink_metadata(path) else {
        return false;
    };
    let Ok(above) = fs::symlink_metadata(path.join("..")) else {
        return false;
    };
    !own.is_symlink() && (own.dev() != above.dev() || own.ino() == above.ino())
}
/// A path of the kernel's mount table: blanks stand there as `\040`.
fn unescape(path: &str) -> String {
    let mut parts = path.split('\\');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let code = part
            .get(..3)
            .and_then(|code| u8::from_str_radix(code, 8).ok());
        match code {
            Some(code) => {
                out.push(code.into());
                out += &part[3..];
            }
            None => {
                out.push('\\');
                out += part;
            }
        }
    }
    out
}

/// What [gaming.catalogue] says about storage and cores, or why it cannot be used.
#[derive(Default)]
struct Policy {
    cores: Vec<(String, String)>,
    backend: Option<String>,
    error: Option<String>,
}
impl Policy {
    fn read(settings: &Json) -> Policy {
        Policy::checked(settings).unwrap_or_else(|why| Policy {
            error: Some(why),
            ..Policy::default()
        })
    }
    fn checked(settings: &Json) -> Res<Policy> {
        let own = settings
            .get("gaming")
            .and_then(|gaming| gaming.get("catalogue"));
        let Some(own @ Json::Dict(_)) = own else {
            return fail("missing [gaming.catalogue] in mios.toml");
        };
        for key in [
            "copy_per_device",
            "allow_external_acquisition",
            "control_socket_public",
        ] {
            if own.get(key) != Some(&Json::Bool(false)) {
                return fail(format!("gaming.catalogue {key} must be false"));
            }
        }
        if own.get("launcher_bin").and_then(Json::as_str) != Some(EXECUTABLE) {
            return fail(format!("SSOT launcher_bin must be pinned to {EXECUTABLE}"));
        }
        let backend = own.get("default_storage_backend").and_then(Json::as_str);
        let named = match own.get("storage_backends") {
            Some(Json::List(rows)) => rows.as_slice(),
            _ => &[],
        };
        let declared = named.len() == BACKENDS.len()
            && BACKENDS.iter().all(|(name, _)| named.contains(&text(name)));
        let backend = backend.filter(|backend| declared && named.contains(&text(backend)));
        let Some(backend) = backend else {
            return fail(
                "gaming.catalogue storage_backends must declare smb, nfs, and cephfs exactly once",
            );
        };
        let rows = match own.get("trusted_cores") {
            Some(Json::Dict(rows)) if !rows.is_empty() => rows,
            _ => return fail("missing [gaming.catalogue.trusted_cores] in mios.toml"),
        };
        let mut cores = Vec::new();
        for (platform, core) in rows {
            if !is_platform(platform) {
                let platform = said(platform);
                return fail(format!("invalid platform in trusted_cores: {platform}"));
            }
            let Some(core) = core.as_str() else {
                let platform = said(platform);
                return fail(format!("invalid trusted core path for platform {platform}"));
            };
            cores.push((platform.clone(), core_path(core)?));
        }
        Ok(Policy {
            cores,
            backend: Some(backend.into()),
            error: None,
        })
    }
    fn unusable(&self) -> String {
        let why = "trusted platform-to-core catalogue is unavailable";
        self.error.clone().unwrap_or(why.into())
    }
}

fn core_path(path: &str) -> Res<String> {
    if path.is_empty() || path.contains('\0') {
        return fail("core path must be a non-empty path without NUL bytes");
    }
    if !path.starts_with('/') || climbs(path) || !path.ends_with("_libretro.so") {
        let path = said(path);
        return fail(format!(
            "core path must be an absolute installed libretro .so path: {path}"
        ));
    }
    if resolved(Path::new(path)).ok().as_deref() != Some(Path::new(path)) {
        let path = said(path);
        return fail(format!("core path must not traverse a symlink: {path}"));
    }
    Ok(path.into())
}

/// The platform and serial of `platform:SERIAL`.
fn game(id: &str) -> Res<(&str, &str)> {
    if id.is_empty() || id.contains('\0') || id != strip(id) {
        return fail(format!("invalid game_id: {}", said(id)));
    }
    let (platform, serial) = id
        .split_once(':')
        .filter(|(_, serial)| !serial.contains(':'))
        .ok_or_else(|| format!("game_id must use platform:SERIAL form: {}", said(id)))?;
    if !is_platform(platform) {
        return fail(format!("invalid platform in game_id: {}", said(platform)));
    }
    if !is_serial(serial) {
        let serial = said(serial);
        return fail(format!("unverified or malformed ROM serial: {serial}"));
    }
    Ok((platform, serial))
}

fn rom_path(path: Option<&Json>) -> Res<&str> {
    let shown = show(path);
    let path = path.and_then(Json::as_str).filter(|path| {
        !path.is_empty()
            && *path == strip(path)
            && !path.contains('\0')
            && !is_url(path)
            && !path.contains([';', '&', '|', '`', '$', '<', '>', '\\'])
    });
    let Some(path) = path else {
        return fail(format!("invalid ROM relative path: {shown}"));
    };
    if path.starts_with('/') || climbs(path) || !is_canonical(path) {
        return fail(format!(
            "absolute, traversing, or non-canonical ROM path refused: {shown}"
        ));
    }
    Ok(path)
}

/// The core and file of one disc of a catalogue entry that agrees with the trusted settings.
fn selection<'a>(
    entry: &'a Json,
    (platform, serial): (&str, &str),
    wanted: i64,
    trusted: &str,
) -> Res<&'a str> {
    const FIELDS: [&str; 6] = ["game_id", "title", "platform", "serial", "core", "discs"];
    let Json::Dict(fields) = entry else {
        return fail("catalogue entry game_id does not match the requested platform:SERIAL");
    };
    let only = |rows: &[(String, Json)], names: &[&str]| {
        rows.iter().all(|row| names.contains(&row.0.as_str()))
    };
    let has = |key: &&str| *key == "title" || entry.get(key).is_some();
    if !only(fields, &FIELDS) || !FIELDS.iter().all(has) {
        return fail("catalogue entry fields do not match the verified title-result contract");
    }
    let own = |key: &str| entry.get(key).and_then(Json::as_str);
    if entry.get("title").is_some() && own("title").is_none() {
        return fail("catalogue entry title must be text");
    }
    if own("platform") != Some(platform) || own("serial") != Some(serial) {
        return fail("catalogue entry platform/serial does not match game_id");
    }
    if own("core") != Some(trusted) {
        return fail("catalogue entry core does not match trusted_cores[platform]");
    }
    if wanted < 1 {
        return fail(format!(
            "selected disc must be a positive integer: {wanted}"
        ));
    }
    let Some(Json::List(discs)) = entry.get("discs") else {
        return fail("catalogue entry has no disc list");
    };
    let mut found = Vec::new();
    for disc in discs {
        let Json::Dict(fields) = disc else {
            return fail("catalogue entry contains an invalid disc record");
        };
        let path = disc.get("rel_path");
        if !only(fields, &["disc", "rel_path"]) || path.is_none() || disc.get("disc").is_none() {
            return fail("disc record fields do not match the verified catalogue contract");
        }
        let number = disc.get("disc");
        match whole(number).filter(|number| *number >= 1) {
            Some(number) if number == wanted => found.push(path),
            Some(_) => {}
            None => {
                let number = show(number);
                return fail(format!(
                    "catalogue entry contains invalid disc number: {number}"
                ));
            }
        }
    }
    let [path] = found[..] else {
        return fail(format!(
            "selected disc {wanted} is missing or ambiguous for {platform}:{serial}"
        ));
    };
    rom_path(path)
}

/// The file `path` of the mounted library.
fn rom(mount: &Path, path: &str) -> Res<PathBuf> {
    let shown = mount.display();
    if !mount.is_dir() {
        return fail(format!("existing Network Vault mount not found: {shown}"));
    }
    if !is_mount(mount) {
        return fail(format!(
            "Network Vault path is not an active mountpoint: {shown}"
        ));
    }
    let real = |path: &Path| resolved(path).map_err(|why| format!("{}: {why}", path.display()));
    let (root, file) = (real(mount)?, real(&mount.join(path))?);
    if !file.starts_with(root) {
        let path = said(path);
        return fail(format!("ROM path escapes Network Vault mount: {path}"));
    }
    if !file.is_file() {
        let file = file.display();
        return fail(format!("ROM file not found in Network Vault: {file}"));
    }
    Ok(file)
}

/// The emulator's settings file. Without them its own menu, renderer and rates would count.
fn emulator_settings(own: &Json, aspect: Option<&str>, rate: Option<f64>) -> Res<String> {
    for (key, name, wanted) in [
        ("menu_driver", "XMB menu", "xmb"),
        ("video_driver", "Vulkan", "vulkan"),
    ] {
        if let Some(other) = own.get(key).filter(|value| **value != text(wanted)) {
            let other = quoted(other);
            return fail(format!(
                "native {name} preference required, got {key}={other}"
            ));
        }
    }
    if own
        .get("progressive")
        .is_some_and(|on| *on != Json::Bool(true))
    {
        return fail("native progressive output required (progressive must be true)");
    }
    let shape = aspect
        .map(text)
        .or_else(|| own.get("default_aspect").cloned())
        .unwrap_or(text("4:3"));
    let number = shape
        .as_str()
        .and_then(|shape| ASPECTS.iter().find(|row| row.0 == shape));
    let Some((_, number)) = number else {
        let shape = quoted(&shape);
        return fail(format!("unsupported per-game aspect ratio: {shape}"));
    };
    let set = rate
        .map(Json::Float)
        .or_else(|| own.get("default_refresh_hz").cloned())
        .unwrap_or(Json::Float(60.0));
    let hz = match &set {
        Json::Int(rate) => Some(*rate as f64),
        Json::Float(rate) => Some(*rate),
        Json::Str(rate) => strip(rate).parse().ok(),
        _ => None,
    };
    let Some(hz) = hz else {
        let set = quoted(&set);
        return fail(format!("invalid per-game refresh_hz: {set}"));
    };
    if !(24.0..=240.0).contains(&hz) {
        let hz = match hz {
            hz if hz.is_nan() => "nan".into(),
            hz if hz.is_infinite() => format!("{hz}"),
            hz => float_repr(hz),
        };
        return fail(format!(
            "per-game refresh_hz {hz} out of range [24.0, 240.0]"
        ));
    }
    Ok(format!(
        r#"menu_driver = "xmb"
video_driver = "vulkan"
video_interlace = "false"
video_progressive = "true"
video_vsync = "true"
aspect_ratio_index = "{number}"
video_refresh_rate = "{hz:.2}"
input_joypad_driver = "sdl2"
input_autodetect_enable = "true"
"#
    ))
}

/// The chat window beside the game: it floats, stays and never takes the focus or the controller.
fn window_rules(own: &Json) -> Res<(Json, Json, Json)> {
    for (key, what) in [
        ("pip_nofocus", "window focus theft"),
        ("pip_no_controller_grab", "controller theft"),
    ] {
        if own.get(key) != Some(&Json::Bool(true)) {
            return fail(format!(
                "the picture-in-picture chat must enforce {key}=true (no {what})"
            ));
        }
    }
    let rules = [
        "float",
        "pin",
        "nofocus",
        "noinitialfocus",
        "suppressevent activate activatefocus",
    ];
    let rules = rules.map(|rule| text(&format!("windowrulev2 = {rule}, class:^(chatgpt-pip)$")));
    let env = row(vec![
        ("SDL_JOYSTICK_ALLOW_BACKGROUND_EVENTS", text("0")),
        ("MIOS_PIP_NO_CONTROLLER_GRAB", text("1")),
    ]);
    let (class, rules) = (text("chatgpt-pip"), Json::List(rules.into()));
    let all = row(vec![
        ("window_class", class.clone()),
        ("steals_focus", Json::Bool(false)),
        ("steals_controller", Json::Bool(false)),
        ("env", env.clone()),
        ("hyprland_rules", rules.clone()),
    ]);
    let client = row(vec![
        ("window_class", class),
        ("env", env.clone()),
        ("hyprland_rules", rules),
    ]);
    Ok((all, env, client))
}

/// Writes `settings` as a new private file in an existing private folder.
fn keep(places: &Places, settings: &str, directory: &Path) -> Res<PathBuf> {
    account()?;
    let folder = places.folder(directory, true)?;
    let mut mark = [0; 16];
    let random = File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut mark));
    let written = random.and_then(|()| {
        let mark: String = mark.iter().map(|byte| format!("{byte:02x}")).collect();
        let name = format!("mios-retroarch-{mark}.cfg");
        let mut file = tempfile::Builder::new()
            .prefix(".mios-retroarch-")
            .suffix(".tmp")
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(inside(&folder, ""))?;
        file.write_all(settings.as_bytes())?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        file.as_file().sync_all()?;
        // Appears complete or not at all, and never in place of another file.
        file.persist_noclobber(inside(&folder, &name))
            .map_err(|failed| failed.error)?;
        folder.sync_all()?;
        Ok(directory.join(name))
    });
    written.map_err(|why| {
        let directory = directory.display();
        format!("could not materialize RetroArch config in {directory}: {why}")
    })
}

#[derive(Default)]
struct Asked {
    folder: Option<PathBuf>,
    aspect: Option<String>,
    rate: Option<f64>,
    backend: Option<String>,
    disc: Option<i64>,
}

fn plan(places: &Places, settings: &Json, entry: &Json, asked: &Asked) -> Res<Json> {
    let own = retroarch(settings)?;
    let policy = Policy::read(settings);
    let mount = own.get("vault_mount").and_then(Json::as_str);
    let Some(mount) = mount.filter(|path| !path.is_empty() && !path.contains('\0')) else {
        return fail("ps5.retroarch.vault_mount must be a non-empty absolute path");
    };
    if !mount.starts_with('/') || climbs(mount) {
        let mount = said(mount);
        return fail(format!(
            "ps5.retroarch.vault_mount must be absolute and non-traversing: {mount}"
        ));
    }
    let mount = Path::new(mount);
    let config = emulator_settings(own, asked.aspect.as_deref(), asked.rate)?;
    let (pip, pip_env, pip_client) = window_rules(own)?;
    if policy.cores.is_empty() {
        return Err(policy.unusable());
    }
    let id = entry
        .get("game_id")
        .and_then(Json::as_str)
        .unwrap_or_default();
    let (platform, serial) = game(id)?;
    let trusted = policy.cores.iter().find(|row| row.0 == platform);
    let Some((_, core)) = trusted else {
        let platform = said(platform);
        return fail(format!(
            "no trusted core configured for platform {platform}"
        ));
    };
    let disc = asked.disc.unwrap_or(1);
    let path = selection(entry, (platform, serial), disc, core)?;
    let rom = rom(mount, path)?;
    let rom = rom.to_string_lossy();
    let backend = asked.backend.as_deref().or(policy.backend.as_deref());
    let known = backend.filter(|name| BACKENDS.iter().any(|row| row.0 == *name));
    let mounted = places.backend(mount);
    let fits = known.is_some() && known == mounted;
    let (cores, emulator) = (places.installed(), places.has_emulator());
    let available = cores.contains(core);
    // Without a folder for the settings file this is a preview, which shows what is missing.
    let ready = match &asked.folder {
        None => None,
        Some(folder) => {
            let (wanted, found) = (optional(backend), optional(mounted));
            if known.is_none() {
                let wanted = quoted(&wanted);
                return fail(format!("untrusted storage backend: {wanted}"));
            }
            let uid = account()?;
            if !fits {
                let (found, wanted) = (quoted(&found), quoted(&wanted));
                return fail(format!(
                    "Network Vault mount backend {found} does not match requested backend {wanted}"
                ));
            }
            if !available {
                let id = said(id);
                return fail(format!(
                    "SSOT core for game {id} is not in the trusted installed core catalogue"
                ));
            }
            if !emulator {
                return fail(format!(
                    "trusted RetroArch executable is not installed: {EXECUTABLE}"
                ));
            }
            Some((keep(places, &config, folder)?, uid))
        }
    };
    let uid = ready
        .as_ref()
        .map_or(Json::Null, |(_, uid)| Json::Int((*uid).into()));
    let file = ready.map(|(file, _)| file.to_string_lossy().into_owned());
    let argv = file.as_ref().map_or(Json::Null, |file| {
        let argv = [EXECUTABLE, "--config", file, "-L", core, &rom];
        Json::List(argv.map(text).into())
    });
    let payload = known.map_or(Json::Null, |backend| {
        row(vec![
            ("game_id", text(id)),
            ("selected_disc", Json::Int(disc)),
            ("backend", text(backend)),
            ("profile_source", text("ps5.retroarch")),
            ("account_uid", uid),
            ("argv", argv.clone()),
        ])
    });
    let ready = Json::Bool(file.is_some());
    Ok(row(vec![
        ("rom", text(&rom)),
        ("game_id", text(id)),
        ("platform", text(platform)),
        ("serial", text(serial)),
        ("selected_disc", Json::Int(disc)),
        ("backend", optional(known)),
        ("mount_backend", optional(mounted)),
        ("backend_matches_mount", Json::Bool(fits)),
        ("core", text(core)),
        ("core_available", Json::Bool(available)),
        (
            "installed_core_catalogue",
            Json::List(cores.iter().map(|core| text(core)).collect()),
        ),
        (
            "retroarch_executable",
            optional(emulator.then_some(EXECUTABLE)),
        ),
        ("config_path", optional(file.as_deref())),
        ("argv", argv),
        ("launch_ready", ready.clone()),
        ("execution_allowed", ready),
        ("native_consumer_payload", payload),
        ("retroarch_cfg", text(&config)),
        ("pip_chatgpt", pip),
        ("pip_client_env", pip_env),
        ("pip_client_payload", pip_client),
        ("remounted_vault", Json::Bool(false)),
    ]))
}

fn retroarch(settings: &Json) -> Res<&Json> {
    let own = settings.get("ps5").and_then(|ps5| ps5.get("retroarch"));
    own.filter(|own| matches!(own, Json::Dict(_)))
        .ok_or("missing [ps5.retroarch] in mios.toml".into())
}
/// The settings of the tree this was started in, else of the system.
fn settings() -> Res<Json> {
    let program = std::env::args_os().next().map(PathBuf::from);
    let program = program.and_then(|path| std::path::absolute(path).ok());
    let beside =
        program.and_then(|path| Some(path.ancestors().nth(4)?.join("share/mios/mios.toml")));
    let file = beside
        .filter(|file| file.is_file())
        .unwrap_or("/usr/share/mios/mios.toml".into());
    let read = fs::read_to_string(&file).map_err(|why| why.to_string());
    let read = read.and_then(|text| toml::from_str(&text).map_err(|why| why.to_string()));
    read.map_err(|why| format!("{}: {why}", file.display()))
}

/// The options of `launch-plan`; `Err(None)` asks for the usage.
fn options(args: &[String]) -> Result<Asked, Option<String>> {
    let mut asked = Asked::default();
    let mut seen = Vec::new();
    for pair in args.chunks(2) {
        let [name, value] = pair else {
            return Err(None);
        };
        if seen.contains(&name) {
            return Err(None);
        }
        seen.push(name);
        let wrong = |what: &str| Some(format!("invalid {what}: {}", said(value)));
        match name.as_str() {
            "--config-dir" => asked.folder = Some(value.into()),
            "--aspect" => asked.aspect = Some(value.clone()),
            "--backend" => asked.backend = Some(value.clone()),
            "--disc" => {
                let disc = strip(value).parse();
                asked.disc = Some(disc.map_err(|_| wrong("selected disc"))?);
            }
            "--refresh-hz" => {
                let rate = strip(value).parse();
                asked.rate = Some(rate.map_err(|_| wrong("per-game refresh_hz"))?);
            }
            _ => return Err(None),
        }
    }
    Ok(asked)
}

fn answer(args: &[String]) -> Result<Json, Option<String>> {
    let settings = settings()?;
    if args[0] == "pip-rules" {
        return Ok(window_rules(retroarch(&settings)?)?.0);
    }
    let [_, flag, entry, rest @ ..] = args else {
        return Err(None);
    };
    if flag != "--entry-json" {
        return Err(None);
    }
    let entry = Json::parse(entry).map_err(|why| format!("invalid verified title JSON: {why}"))?;
    if entry.get("game_id").and_then(Json::as_str).is_none() {
        return Err(Some(
            "--entry-json must contain one catalogue title result".into(),
        ));
    }
    Ok(plan(&Places::real(), &settings, &entry, &options(rest)?)?)
}

fn main(args: &[String]) -> i32 {
    if !matches!(
        args.first().map(String::as_str),
        Some("launch-plan" | "pip-rules")
    ) {
        eprintln!("{USAGE}");
        return 2;
    }
    match answer(args) {
        Ok(said) => {
            println!("{}", said.pretty(2, false, true));
            0
        }
        Err(None) => {
            eprintln!("{PLAN_USAGE}");
            2
        }
        Err(Some(why)) => {
            eprintln!("retroarch_vault: {why}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::os::unix::fs::symlink;

    const GAME: &str = "ps2:SLES-1";

    /// A system, a library at a real mount point and a private folder, all of this account.
    struct Site {
        folder: tempfile::TempDir,
        places: Places,
        settings: Value,
        entry: Value,
        asked: Asked,
    }
    impl Site {
        fn new() -> Site {
            let folder = tempfile::tempdir().unwrap();
            let at = |name: &str| folder.path().join(name);
            for (name, mode) in [("bin", 0o755), ("cores", 0o755), ("own", 0o700)] {
                fs::create_dir(at(name)).unwrap();
                fs::set_permissions(at(name), fs::Permissions::from_mode(mode)).unwrap();
            }
            for (name, mode) in [
                ("bin/retroarch", 0o755),
                ("cores/b_libretro.so", 0o644),
                ("cores/a_libretro.so", 0o644),
                ("cores/other.so", 0o644),
            ] {
                fs::write(at(name), "x").unwrap();
                fs::set_permissions(at(name), fs::Permissions::from_mode(mode)).unwrap();
            }
            fs::write(at("mounts"), "1 2 0:3 / / rw - ext4 /dev/a rw\n4 1 0:5 / /proc rw shared:1 - cifs //host/games rw\n").unwrap();
            let real = folder.path().canonicalize().unwrap();
            let core = real.join("cores/a_libretro.so");
            let settings = json!({
                "ps5": {"retroarch": {
                    "vault_mount": "/proc", "pip_nofocus": true, "pip_no_controller_grab": true,
                    "default_aspect": "16:9", "default_refresh_hz": 59.94,
                }},
                "gaming": {"catalogue": {
                    "copy_per_device": false, "allow_external_acquisition": false,
                    "control_socket_public": false, "launcher_bin": EXECUTABLE,
                    "storage_backends": ["nfs", "smb", "cephfs"], "default_storage_backend": "smb",
                    "trusted_cores": {"ps2": core},
                }},
            });
            let entry = json!({
                "game_id": GAME, "platform": "ps2", "serial": "SLES-1", "core": core,
                "discs": [{"disc": 1, "rel_path": "none"}, {"disc": 2, "rel_path": "version"}],
            });
            Site {
                places: Places {
                    top: real.clone(),
                    executable: real.join("bin/retroarch"),
                    cores: vec![real.join("absent"), real.join("cores")],
                    mounts: real.join("mounts"),
                    system: euid(),
                },
                asked: Asked {
                    folder: Some(real.join("own")),
                    disc: Some(2),
                    ..Asked::default()
                },
                folder,
                settings,
                entry,
            }
        }
        fn at(&self, name: &str) -> PathBuf {
            self.folder.path().canonicalize().unwrap().join(name)
        }
        fn mode(&self, name: &str, mode: u32) {
            fs::set_permissions(self.at(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        fn plan(&self) -> Res<Value> {
            let json = |value: &Value| Json::parse(&value.to_string()).unwrap();
            let (settings, entry) = (json(&self.settings), json(&self.entry));
            let plan = plan(&self.places, &settings, &entry, &self.asked)?;
            Ok(serde_json::from_str(&plan.dumps(false, true)).unwrap())
        }
        fn kept(&self) -> Vec<PathBuf> {
            let kept = fs::read_dir(self.at("own")).unwrap();
            kept.map(|entry| entry.unwrap().path()).collect()
        }
    }

    #[test]
    fn a_plan_starts_the_trusted_core_with_its_own_private_settings() {
        let site = Site::new();
        let plan = site.plan().unwrap();
        let [config] = &site.kept()[..] else {
            panic!("{:?}", site.kept());
        };
        let core = site.at("cores/a_libretro.so");
        let argv = json!([EXECUTABLE, "--config", config, "-L", core, "/proc/version"]);
        assert_eq!(plan["argv"], argv);
        assert_eq!(
            plan["native_consumer_payload"],
            json!({
                "game_id": GAME, "selected_disc": 2, "backend": "smb",
                "profile_source": "ps5.retroarch", "account_uid": euid(), "argv": argv,
            })
        );
        for (key, value) in [
            ("launch_ready", json!(true)),
            ("mount_backend", json!("smb")),
            (
                "installed_core_catalogue",
                json!([core, site.at("cores/b_libretro.so")]),
            ),
            ("remounted_vault", json!(false)),
        ] {
            assert_eq!(plan[key], value, "{key}");
        }
        assert_eq!(fs::metadata(config).unwrap().mode() & 0o777, 0o600);
        let settings = fs::read_to_string(config).unwrap();
        assert_eq!(plan["retroarch_cfg"], json!(settings));
        for line in [
            "menu_driver = \"xmb\"",
            "aspect_ratio_index = \"1\"",
            "video_refresh_rate = \"59.94\"",
        ] {
            assert!(settings.lines().any(|own| own == line), "{line}");
        }
    }

    #[test]
    fn without_a_folder_it_is_a_preview() {
        let mut site = Site::new();
        site.asked.folder = None;
        site.places.mounts = site.at("none");
        let plan = site.plan().unwrap();
        for key in ["argv", "config_path", "mount_backend"] {
            assert_eq!(plan[key], Value::Null, "{key}");
        }
        for key in ["launch_ready", "backend_matches_mount"] {
            assert_eq!(plan[key], json!(false), "{key}");
        }
        assert_eq!(plan["core_available"], json!(true));
        assert!(site.kept().is_empty());
    }

    #[test]
    fn whatever_others_could_change_is_refused() {
        type Change = fn(&mut Site);
        let cases: &[(&str, Change, &str)] = &[
            (
                "core of a group",
                |s| s.mode("cores/a_libretro.so", 0o664),
                "not in the trusted installed core catalogue",
            ),
            (
                "cores of a group",
                |s| s.mode("cores", 0o775),
                "not in the trusted installed core catalogue",
            ),
            (
                "emulator of a group",
                |s| s.mode("bin/retroarch", 0o775),
                "trusted RetroArch executable is not installed",
            ),
            (
                "emulator that cannot run",
                |s| s.mode("bin/retroarch", 0o644),
                "trusted RetroArch executable is not installed",
            ),
            (
                "system of another account",
                |s| s.places.system += 1,
                "not in the trusted installed core catalogue",
            ),
            (
                "open folder",
                |s| s.mode("own", 0o750),
                "directory must have private owner-only rwx permissions",
            ),
            (
                "linked folder",
                |s| {
                    symlink("own", s.at("link")).unwrap();
                    s.asked.folder = Some(s.at("link"));
                },
                "traverses a symlink",
            ),
            (
                "climbing folder",
                |s| s.asked.folder = Some(s.at("own/../own")),
                "without parent traversal",
            ),
            (
                "open way to the folder",
                |s| {
                    fs::create_dir(s.at("bin/own")).unwrap();
                    s.mode("bin/own", 0o700);
                    s.mode("bin", 0o777);
                    s.places.executable = s.at("cores/retroarch");
                    fs::copy(s.at("bin/retroarch"), s.at("cores/retroarch")).unwrap();
                    s.asked.folder = Some(s.at("bin/own"));
                },
                "path has a group/world-writable parent directory",
            ),
            (
                "other storage",
                |s| s.asked.backend = Some("nfs".into()),
                "mount backend 'smb' does not match requested backend 'nfs'",
            ),
            (
                "unknown storage",
                |s| s.asked.backend = Some("ftp".into()),
                "untrusted storage backend: 'ftp'",
            ),
            (
                "a second mount over it",
                |s| {
                    let table = fs::read_to_string(s.at("mounts")).unwrap()
                        + "6 4 0:7 / /proc rw - tmpfs none rw\n";
                    fs::write(s.at("mounts"), table).unwrap();
                },
                "mount backend None does not match",
            ),
            (
                "no mount",
                |s| s.settings["ps5"]["retroarch"]["vault_mount"] = json!("/proc/sys/kernel"),
                "is not an active mountpoint",
            ),
            (
                "climbing library",
                |s| s.settings["ps5"]["retroarch"]["vault_mount"] = json!("/proc/../proc"),
                "absolute and non-traversing",
            ),
            (
                "no file",
                |s| s.asked.disc = Some(1),
                "ROM file not found in Network Vault: /proc/none",
            ),
            (
                "no disc",
                |s| s.asked.disc = Some(3),
                "selected disc 3 is missing or ambiguous",
            ),
            (
                "two such discs",
                |s| s.entry["discs"][0]["disc"] = json!(2),
                "selected disc 2 is missing or ambiguous",
            ),
            (
                "a way out",
                |s| s.entry["discs"][1]["rel_path"] = json!("../etc/passwd"),
                "non-canonical ROM path refused",
            ),
            (
                "a link out",
                |s| s.entry["discs"][1]["rel_path"] = json!("self/cwd/Cargo.toml"),
                "escapes Network Vault mount",
            ),
            (
                "another core",
                |s| s.entry["core"] = json!("/x_libretro.so"),
                "core does not match trusted_cores",
            ),
            (
                "another serial",
                |s| s.entry["serial"] = json!("SLES-2"),
                "platform/serial does not match",
            ),
            (
                "its own command",
                |s| s.entry["argv"] = json!(["sh"]),
                "fields do not match the verified title-result contract",
            ),
            (
                "a linked core",
                |s| {
                    symlink("a_libretro.so", s.at("cores/l_libretro.so")).unwrap();
                    let core = json!(s.at("cores/l_libretro.so"));
                    s.settings["gaming"]["catalogue"]["trusted_cores"]["ps2"] = core;
                },
                "core path must not traverse a symlink",
            ),
            (
                "another launcher",
                |s| s.settings["gaming"]["catalogue"]["launcher_bin"] = json!("/bin/sh"),
                "launcher_bin must be pinned",
            ),
            (
                "one storage twice",
                |s| {
                    s.settings["gaming"]["catalogue"]["storage_backends"] =
                        json!(["smb", "smb", "nfs"])
                },
                "smb, nfs, and cephfs exactly once",
            ),
            (
                "no library",
                |s| s.settings["gaming"] = json!({}),
                "missing [gaming.catalogue]",
            ),
            (
                "another menu",
                |s| s.settings["ps5"]["retroarch"]["menu_driver"] = json!("rgui"),
                "native XMB menu preference required, got menu_driver='rgui'",
            ),
            (
                "interlaced",
                |s| s.settings["ps5"]["retroarch"]["progressive"] = json!(false),
                "native progressive output required",
            ),
            (
                "another shape",
                |s| s.asked.aspect = Some("5:4".into()),
                "unsupported per-game aspect ratio: '5:4'",
            ),
            (
                "too fast",
                |s| s.asked.rate = Some(240.5),
                "per-game refresh_hz 240.5 out of range",
            ),
            (
                "no rate",
                |s| s.asked.rate = Some(f64::NAN),
                "per-game refresh_hz nan out of range",
            ),
            (
                "a window that takes the focus",
                |s| s.settings["ps5"]["retroarch"]["pip_nofocus"] = json!(false),
                "must enforce pip_nofocus=true",
            ),
        ];
        for (name, change, why) in cases {
            let mut site = Site::new();
            change(&mut site);
            let said = site.plan().expect_err(name);
            assert!(said.contains(why), "{name}: {said}");
            assert!(site.kept().is_empty(), "{name}");
        }
    }
}
