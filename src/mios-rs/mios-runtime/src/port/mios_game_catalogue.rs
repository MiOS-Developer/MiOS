// AI-hint: mios-game-catalogue: one entry per verified game serial out of ROM records, the command that starts one with the trusted emulator and core, playlists, GameCube screen profiles, and the games of a Steam account.
// AI-related: usr/libexec/mios/mios-game-catalogue, src/mios-rs/mios-runtime/src/port/mios_game_catalogue/media.rs, src/mios-rs/mios-runtime/src/port/retroarch_vault.rs, usr/share/mios/mios.toml [gaming.catalogue]
//! Records are untrusted: nothing in one may name a command, core, folder or mount, and every path
//! stays inside the mounted library. Nothing is copied to the machine or fetched from elsewhere.
mod choice;
mod enroll;
mod media;
mod steam;

use crate::{
    port::mios_rdp_data::quoted,
    shared::mios_credentials::operator_load,
    support::{Json, Outcome},
};
use icu_normalizer::ComposingNormalizerBorrowed;
use media::{installed, is_root_owned_core, Library};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    os::unix::process::CommandExt,
    path::{Component, Path, PathBuf},
    process::Command,
};

pub const TOOLS: &[crate::Tool] = &[("mios-game-catalogue", main)];

const USAGE: &str =
    "usage: mios-game-catalogue [-h] [--ssot SSOT] --records-json RECORDS_JSON [--backend BACKEND]
                           [--mount-root MOUNT_ROOT] [--target {linux,windows}]
                           [--launch-id LAUNCH_ID [--disc DISC] | --media-variants | --dolphin-profiles
                            | --playlist PLATFORM
                            | --steam-readonly-plan SHORTCUTS_VDF OWNED_JSON
                              [--steam-apply SHA256 | --steam-rollback SHA256]
                            | --steam-enroll SHORTCUTS_VDF OWNED_JSON [--enroll-idle]]
       mios-game-catalogue --game-id GAME_ID [--check]
       mios-game-catalogue --steam-input-launch -- %command%";

/// Refuses with this reason unless the condition holds.
macro_rules! must {
    ($holds:expr, $($why:tt)+) => {
        if !$holds {
            return Err(format!($($why)+).into());
        }
    };
}
use must;
macro_rules! pattern {
    ($name:ident, $text:literal) => {
        static $name: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new($text).unwrap_or_else(|why| unreachable!("{why}"))
        });
    };
}
use pattern;
pattern!(PLATFORM, r"\A[a-z0-9_-]+\z");
pattern!(SERIAL, r"\A[A-Z0-9][A-Z0-9._-]{2,63}\z");
pattern!(URL, r"\A[a-zA-Z][a-zA-Z0-9+.-]*://");
pattern!(DROPPED, r"[^\p{L}\p{N}]+");
pattern!(DATABASE, r"\A[\w ()+-]+\.lpl\z");
pattern!(DISTRIBUTION, r"\A[A-Za-z0-9][A-Za-z0-9_.-]{0,62}\z");
pattern!(DRIVE, r"\A[A-Za-z]:[\\/]");
pattern!(
    RESERVED,
    r"(?i)\A(con|prn|aux|nul|com[1-9]|lpt[1-9])(\.|\z)"
);

/// `text.strip()`: Python also counts the separators 0x1c to 0x1f as blanks.
pub fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}
fn has_controls(text: &str) -> bool {
    text.chars().any(|c| c < ' ' || c == '\x7f')
}
pub fn is_platform(name: &str) -> bool {
    PLATFORM.is_match(name)
}
pub fn is_serial(name: &str) -> bool {
    SERIAL.is_match(name)
}
pub fn is_url(path: &str) -> bool {
    URL.is_match(path)
}
/// Whether `path` is written the one shortest way: no empty, `.` or closing `/` part.
pub fn is_canonical(path: &str) -> bool {
    let path = path.strip_prefix('/').unwrap_or(path);
    path.split('/').all(|part| !matches!(part, "" | "."))
}
pub fn climbs(path: &str) -> bool {
    path.split('/').any(|part| part == "..")
}
/// A value that is a whole number and no truth value.
pub fn whole(value: Option<&Json>) -> Option<i64> {
    match value {
        Some(Json::Int(number)) => Some(*number),
        _ => None,
    }
}

/// `text` as names compare: every spelling, width and case of a word is that word.
fn folded(text: &str) -> String {
    let text = ComposingNormalizerBorrowed::new_nfkc().normalize(text);
    let mut word = String::new();
    for c in text.chars() {
        match c {
            'ß' | 'ẞ' => word += "ss",
            'ς' => word.push('σ'),
            'ẖ' => word.push('h'),
            'ẗ' => word.push('t'),
            'ẘ' => word.push('w'),
            'ẙ' => word.push('y'),
            'ǰ' => word.push('j'),
            c => word.extend(c.to_lowercase()),
        }
    }
    word
}

/// Refuses whatever would steer a launch or a mount, anywhere in a record.
fn refuse_overrides(value: &Json) -> Outcome<()> {
    const PARTS: [&str; 5] = ["command", "launcher", "argv", "exec", "cmd"];
    const WORDS: [&str; 21] = [
        "args",
        "arguments",
        "executable",
        "binary",
        "program",
        "core",
        "corepath",
        "path",
        "root",
        "rootpath",
        "rompath",
        "relativepath",
        "cwd",
        "workingdirectory",
        "downloadurl",
        "biosurl",
        "mount",
        "nativeports",
        "appimage",
        "packagepath",
        "nativepath",
    ];
    match value {
        Json::List(rows) => rows.iter().try_for_each(refuse_overrides),
        Json::Dict(rows) => rows.iter().try_for_each(|(key, child)| {
            let word = folded(key);
            let word = DROPPED.replace_all(&word, "");
            let mounts = word.contains("mount")
                && ["root", "path", "dir", "point"]
                    .iter()
                    .any(|part| word.contains(part));
            if mounts || PARTS.iter().any(|part| word.contains(part)) || WORDS.contains(&&*word) {
                return Err(format!("metadata-driven field {} refused", said(key)).into());
            }
            refuse_overrides(child)
        }),
        _ => Ok(()),
    }
}
fn said(text: &str) -> String {
    quoted(&Json::Str(text.into()))
}
fn show(value: Option<&Json>) -> String {
    quoted(value.unwrap_or(&Json::Null))
}

/// A setting that has to be there.
fn need<'a>(table: &'a Json, key: &str) -> Outcome<&'a Json> {
    Ok(table.get(key).ok_or(format!("missing setting: {key}"))?)
}
fn word<'a>(table: &'a Json, key: &str) -> Outcome<&'a str> {
    let word = need(table, key)?.as_str();
    Ok(word.ok_or(format!("{key} must be a text"))?)
}
fn rows(table: &Json) -> &[(String, Json)] {
    match table {
        Json::Dict(rows) => rows,
        _ => &[],
    }
}
fn items(list: Option<&Json>) -> &[Json] {
    match list {
        Some(Json::List(items)) => items,
        _ => &[],
    }
}
fn is_true(table: &Json, key: &str) -> bool {
    table.get(key) == Some(&Json::Bool(true))
}

/// `[gaming.catalogue]`, checked.
pub struct Policy {
    own: Json,
    launcher: String,
    cores: Vec<(String, String)>,
}
impl Policy {
    fn of(settings: &Json) -> Outcome<Policy> {
        let own = settings
            .get("gaming")
            .and_then(|gaming| gaming.get("catalogue"))
            .filter(|own| matches!(own, Json::Dict(_)))
            .ok_or("missing [gaming.catalogue] in SSOT")?;
        for key in [
            "copy_per_device",
            "allow_external_acquisition",
            "control_socket_public",
        ] {
            must!(
                own.get(key) == Some(&Json::Bool(false)),
                "{key} must be false"
            );
        }
        let trusted = own.get("trusted_cores").map_or(&[][..], rows);
        must!(
            !trusted.is_empty(),
            "missing [gaming.catalogue.trusted_cores] in SSOT"
        );
        let launcher = own.get("launcher_bin").and_then(Json::as_str);
        let launcher = launcher
            .filter(|path| path.starts_with('/'))
            .ok_or("launcher_bin must be an absolute configured emulator path")?;
        must!(
            !has_controls(launcher),
            "launcher_bin contains control characters"
        );
        let mut cores = Vec::new();
        for (platform, core) in trusted {
            must!(
                is_platform(platform),
                "invalid trusted core platform: {}",
                said(platform)
            );
            let of = format!("trusted core for {}", said(platform));
            let core = core.as_str().filter(|core| core.starts_with('/'));
            let core = core.ok_or(format!("{of} must be an absolute path"))?;
            must!(!has_controls(core), "{of} contains control characters");
            cores.push((platform.clone(), core.to_owned()));
        }
        Ok(Policy {
            own: own.clone(),
            launcher: launcher.to_owned(),
            cores,
        })
    }
    fn core(&self, platform: &str) -> Option<&str> {
        let row = self.cores.iter().find(|row| row.0 == platform);
        row.map(|row| row.1.as_str())
    }
    /// The installed port of this game, or nothing.
    fn port(&self, id: &str) -> Option<&Json> {
        self.own.get("native_ports")?.get(id)
    }
}

/// The settings a launch depends on, and the text that stands for them in a Steam transaction. Without a
/// snapshot file they are the layers of this machine, cut down: no password or unrelated service gets in.
fn launch_settings(snapshot: Option<&Path>, dolphin: bool) -> Outcome<(Json, Vec<u8>)> {
    if let Some(path) = snapshot {
        let text = fs::read_to_string(path)
            .map_err(|why| format!("cannot read {}: {why}", path.display()))?;
        return Ok((toml::from_str(&text)?, text.into_bytes()));
    }
    let merged: Json = operator_load()?.data.try_into()?;
    let mut gaming = vec![("catalogue", Policy::of(&merged)?.own)];
    if dolphin {
        // What is only shown must not change the identity of a Steam transaction.
        let none = Json::Dict(Vec::new());
        let retroarch = merged.get("gaming").and_then(|own| own.get("retroarch"));
        let own = retroarch.unwrap_or(&none).get("dolphin").unwrap_or(&none);
        must!(
            matches!(retroarch.unwrap_or(&none), Json::Dict(_)) && matches!(own, Json::Dict(_)),
            "invalid Dolphin defaults"
        );
        let own = picked(own, &["prefer_verified_widescreen", "wide_profiles"]);
        gaming.push(("retroarch", row(vec![("dolphin", own)])));
    }
    let mut all = vec![("gaming", row(gaming))];
    if let Some(romm) = merged
        .get("containers")
        .and_then(|all| all.get("mios-romm"))
    {
        let container = picked(need(romm, "Container")?, &["Volume", "Mount"]);
        let service = need(need(&merged, "services")?, "romm")?;
        let keys = ["vault_mount", "steam_read_only_view", "private_export_root"];
        let romm = row(vec![("Container", container)]);
        all.push(("containers", row(vec![("mios-romm", romm)])));
        all.push(("services", row(vec![("romm", picked(service, &keys))])));
    }
    let all = row(all);
    let text = all.compact(true, true).into_bytes();
    Ok((all, text))
}
fn picked(table: &Json, keys: &[&str]) -> Json {
    let found = keys
        .iter()
        .filter_map(|key| Some((*key, table.get(key)?.clone())));
    row(found.collect())
}

fn serial(value: Option<&Json>) -> Outcome<String> {
    let name = value.and_then(Json::as_str);
    let name = name.map(|name| strip(name).to_uppercase());
    name.filter(|name| is_serial(name)).ok_or_else(|| {
        let shown = quoted(value.unwrap_or(&Json::Str(String::new())));
        format!("unverified or malformed ROM serial: {shown}").into()
    })
}

fn rom_path(value: Option<&Json>) -> Outcome<&str> {
    match value {
        None => relative(""),
        Some(Json::Str(path)) => relative(path),
        Some(other) => Err(format!("invalid ROM path: {}", quoted(other)).into()),
    }
}
/// A path that stays below the folder it is read in.
fn relative(path: &str) -> Outcome<&str> {
    let why = if path.is_empty() || is_url(path) {
        "external URL or empty ROM path"
    } else if path != strip(path) {
        "noncanonical ROM path whitespace"
    } else if has_controls(path) {
        "control characters in ROM path"
    } else if path.contains([';', ':', '#', '|', '`', '$', '<', '>', '\\']) {
        "shell metacharacters in ROM path"
    } else if path.starts_with('/') || climbs(path) {
        "absolute or traversing ROM path"
    } else if !is_canonical(path) {
        "noncanonical ROM path"
    } else {
        return Ok(path);
    };
    Err(format!("{why} refused: {}", said(path)).into())
}
fn game_id(platform: &str, name: Option<&Json>) -> Outcome<String> {
    let platform = strip(platform).to_lowercase();
    must!(
        is_platform(&platform),
        "invalid platform: {}",
        said(&platform)
    );
    Ok(format!("{platform}:{}", serial(name)?))
}
/// The ending of a file name in small letters, without its dot.
fn ending(path: impl AsRef<Path>) -> String {
    let ending = path.as_ref().extension().unwrap_or_default();
    ending.to_string_lossy().to_lowercase()
}

/// One disc: what is played, and every copy of it in the library.
#[derive(Clone, PartialEq)]
struct Disc {
    path: String,
    media: BTreeSet<String>,
}
#[derive(Clone, PartialEq)]
struct Entry {
    title: String,
    platform: String,
    serial: String,
    core: String,
    discs: BTreeMap<i64, Disc>,
}
type Catalogue = BTreeMap<String, Entry>;

/// One entry for each game: its discs, and the records of several cores, come together.
fn catalogue(records: &Json, policy: &Policy) -> Outcome<Catalogue> {
    let Json::List(records) = records else {
        return Err("catalogue must be a list of records".into());
    };
    let mut found = Catalogue::new();
    let mut owners: HashMap<String, (String, i64)> = HashMap::new();
    for record in records {
        if !matches!(record, Json::Dict(_)) {
            return Err("ROM record must be an object".into());
        }
        if record.get("verified") != Some(&Json::Bool(true)) {
            let serial = show(record.get("serial"));
            return Err(format!("unverified ROM record refused: {serial}").into());
        }
        refuse_overrides(record)?;
        let platform = match record.get("platform") {
            None => String::new(),
            Some(Json::Str(name)) => strip(name).to_lowercase(),
            Some(other) => return Err(format!("invalid platform: {}", quoted(other)).into()),
        };
        let core = policy
            .core(&platform)
            .ok_or_else(|| format!("untrusted or unknown platform {}", said(&platform)))?;
        let serial = serial(record.get("serial"))?;
        let id = format!("{platform}:{serial}");
        let path = rom_path(record.get("rel_path"))?;
        let disc = record.get("disc").unwrap_or(&Json::Int(1));
        let disc = whole(Some(disc))
            .filter(|disc| *disc >= 1)
            .ok_or_else(|| format!("invalid disc number: {}", quoted(disc)))?;
        let title = match record.get("title") {
            None => "",
            Some(Json::Str(title)) => strip(title),
            Some(other) => return Err(format!("invalid title: {}", quoted(other)).into()),
        };
        let size = title.chars().count();
        if size == 0 || size > 512 || title.chars().any(|c| c < ' ') {
            return Err("invalid title metadata".into());
        }
        let entry = found.entry(id.clone()).or_insert_with(|| Entry {
            title: title.to_owned(),
            platform,
            serial,
            core: core.to_owned(),
            discs: BTreeMap::new(),
        });
        if entry.title != title {
            let (old, new) = (said(&entry.title), said(title));
            return Err(format!("conflicting verified titles for {id}: {old} and {new}").into());
        }
        let owner = owners.entry(path.to_owned()).or_insert((id.clone(), disc));
        if *owner != (id.clone(), disc) {
            return Err(format!(
                "ROM path {} has conflicting title/disc identities: {} disc {} and {id} disc {disc}",
                said(path),
                owner.0,
                owner.1
            )
            .into());
        }
        let medium = entry.discs.entry(disc).or_insert_with(|| Disc {
            path: path.to_owned(),
            media: BTreeSet::new(),
        });
        medium.media.insert(path.to_owned());
    }
    for (id, entry) in &mut found {
        for (number, disc) in &mut entry.discs {
            if disc.media.len() > 1 {
                disc.path = playable(&entry.platform, &disc.media)
                    .ok_or(format!("conflicting media for {id} disc {number}"))?;
            }
        }
    }
    Ok(found)
}
/// Of several copies of a disc the plain image, when the only other one is the archive of it.
fn playable(platform: &str, media: &BTreeSet<String>) -> Option<String> {
    let mut image = None;
    let mut names = HashSet::new();
    for path in media {
        let parts: Vec<&str> = path.split('/').collect();
        let [group, format, game, _] = parts[..] else {
            return None;
        };
        let ending = ending(path);
        if group != platform || format != ending {
            return None;
        }
        names.insert((game, Path::new(path).file_stem()));
        match &*ending {
            "iso" if image.is_none() => image = Some(path.clone()),
            "7z" => {}
            _ => return None,
        }
    }
    image.filter(|_| media.len() == 2 && names.len() == 1)
}
fn text(value: &str) -> Json {
    Json::Str(value.to_owned())
}
fn row(items: Vec<(&str, Json)>) -> Json {
    Json::Dict(
        items
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}
fn listed(found: &Catalogue, variants: bool) -> Json {
    let rows = found.iter().map(|(id, entry)| {
        let discs = entry.discs.iter().map(|(number, disc)| {
            let mut all = vec![("disc", Json::Int(*number)), ("rel_path", text(&disc.path))];
            if variants {
                let media = disc.media.iter().map(|path| {
                    row(vec![
                        ("rel_path", text(path)),
                        ("format", text(&ending(path))),
                    ])
                });
                all.push(("media", Json::List(media.collect())));
            }
            row(all)
        });
        row(vec![
            ("game_id", text(id)),
            ("title", text(&entry.title)),
            ("platform", text(&entry.platform)),
            ("serial", text(&entry.serial)),
            ("core", text(&entry.core)),
            ("discs", Json::List(discs.collect())),
        ])
    });
    Json::List(rows.collect())
}

/// `path` with every link followed, also where the rest does not exist.
pub fn resolved(path: &Path) -> std::io::Result<PathBuf> {
    let mut real = PathBuf::new();
    for part in std::path::absolute(path)?.components() {
        if part == Component::ParentDir {
            real.pop();
            continue;
        }
        let next = real.join(part);
        real = match next.canonicalize() {
            Ok(found) => found,
            Err(why) if why.kind() == std::io::ErrorKind::NotFound => match next.read_link() {
                Ok(target) => resolved(&real.join(target))?,
                Err(_) => next,
            },
            Err(why) => return Err(why),
        };
    }
    Ok(real)
}

#[derive(Default)]
struct Asked {
    ssot: Option<PathBuf>,
    records: PathBuf,
    backend: Option<String>,
    library: Option<PathBuf>,
    mode: Mode,
    windows: bool,
    disc: Option<i64>,
    /// `--steam-apply` or `--steam-rollback` of this transaction.
    step: Option<(Step, String)>,
    enroll: bool,
}
#[derive(Default)]
enum Mode {
    #[default]
    List,
    Variants,
    Launch(String),
    Dolphin,
    Playlist(String),
    /// The shortcuts file of a Steam account and the receipt of what MiOS put there.
    Moved(PathBuf, PathBuf),
    Enrolled(PathBuf, PathBuf),
}
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Apply,
    Rollback,
}

/// The command that starts this disc, once the medium and the installation are checked.
fn launch_command(
    entry: &Entry,
    policy: &Policy,
    library: &Library,
    disc: i64,
) -> Outcome<Vec<String>> {
    must!(disc >= 1, "invalid disc number");
    must!(is_root_owned_core(&entry.core), "untrusted core");
    let medium = entry.discs.get(&disc).ok_or("missing or ambiguous disc")?;
    let (path, _) = library.medium(entry, &medium.path)?;
    must!(
        policy.launcher == "/usr/bin/retroarch"
            && media::may(Path::new(&policy.launcher), libc::X_OK),
        "native RetroArch unavailable"
    );
    installed(Path::new(&policy.launcher))?;
    installed(Path::new(&entry.core))?;
    library.recheck()?;
    Ok(vec![
        policy.launcher.clone(),
        "-L".into(),
        entry.core.clone(),
        spoken(&path)?.to_owned(),
    ])
}
fn spoken(path: &Path) -> Outcome<&str> {
    Ok(path.to_str().ok_or("a path that is not UTF-8")?)
}

/// The games of one platform as a RetroArch playlist. It names no core: each machine has its own.
fn playlist(
    found: &Catalogue,
    policy: &Policy,
    library: &Library,
    platform: &str,
    windows: bool,
) -> Outcome<Json> {
    must!(
        !(windows && library.lower.is_some()),
        "the account RomM projection is local to Linux"
    );
    let own = need(need(&policy.own, "playlists")?, platform)?;
    let database = word(own, "database")?;
    must!(DATABASE.is_match(database), "invalid playlist database");
    let here = library.view.join(platform);
    let there = if windows {
        windows_folder(own, &policy.own, &library.view, platform)?
    } else {
        spoken(&here)?.to_owned()
    };
    let sign = if windows { "\\" } else { "/" };
    let mut listed = Vec::new();
    let mut seen = HashSet::new();
    for (id, entry) in found.iter().filter(|(_, entry)| entry.platform == platform) {
        // Part of a game would look like all of it.
        let packed = |disc: &Disc| matches!(&*ending(&disc.path), "7z" | "rar" | "zip");
        if entry.discs.values().any(packed) {
            eprintln!("catalogue-only archive in {id}");
            continue;
        }
        for (number, disc) in &entry.discs {
            let (path, _) = library.medium(entry, &disc.path)?;
            let rest = spoken(path.strip_prefix(&here)?)?;
            let odd = |part: &str| {
                part.ends_with([' ', '.'])
                    || RESERVED.is_match(part)
                    || part.contains(['*', '?', '"'])
            };
            must!(
                !(windows && rest.split('/').any(odd)),
                "invalid Windows filename"
            );
            let shown = format!("{there}{sign}{}", rest.replace('/', sign));
            // Windows takes two names that differ in case for one.
            let same = if windows {
                shown.to_lowercase()
            } else {
                shown.clone()
            };
            must!(seen.insert(same), "ambiguous projected media path");
            let mut label = entry.title.clone();
            if entry.discs.len() > 1 {
                label += &format!(" (Disc {number})");
            }
            listed.push(row(vec![
                ("path", text(&shown)),
                ("label", text(&label)),
                ("core_path", text("DETECT")),
                ("core_name", text("DETECT")),
                ("crc32", text(&format!("{}|serial", entry.serial))),
                ("db_name", text(database)),
            ]));
        }
    }
    library.recheck()?;
    Ok(row(vec![
        ("version", text("1.0")),
        ("items", Json::List(listed)),
    ]))
}
/// Where Windows finds the games of this platform. Never on a server by name: it would sign in there.
fn windows_folder(own: &Json, all: &Json, library: &Path, platform: &str) -> Outcome<String> {
    const KEY: &str = "wsl_distribution";
    // The drive of a platform goes before the distribution that holds for all of them.
    let shared = all.get(KEY).filter(|_| own.get("windows_root").is_none());
    if let Some(distribution) = own.get(KEY).or(shared) {
        let name = distribution.as_str().unwrap_or_default();
        let path = spoken(library)?.trim_start_matches('/');
        must!(
            own.get("windows_root").is_none()
                && is_distribution(name)
                && is_platform(platform)
                && path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-/".contains(c)),
            "invalid local WSL projection"
        );
        let path = path.replace('/', "\\");
        return Ok(format!("\\\\wsl.localhost\\{name}\\{path}\\{platform}"));
    }
    let root = word(own, "windows_root")?;
    let parts: Vec<&str> = root.split(['/', '\\']).collect();
    must!(
        DRIVE.is_match(root) && !parts.contains(&".."),
        "Windows projection needs a mapped drive root"
    );
    let parts = parts.into_iter().filter(|part| !matches!(*part, "" | "."));
    Ok(parts.collect::<Vec<_>>().join("\\"))
}
fn is_distribution(name: &str) -> bool {
    DISTRIBUTION.is_match(name) && !name.ends_with('.')
}

fn answer(asked: &Asked) -> Outcome<String> {
    must!(
        !asked.enroll || matches!(asked.mode, Mode::Enrolled(..)),
        "--enroll-idle requires --steam-enroll"
    );
    must!(
        asked.step.is_none() || matches!(asked.mode, Mode::Moved(..)),
        "Steam transaction requires --steam-readonly-plan"
    );
    must!(
        asked.disc.is_none() || matches!(asked.mode, Mode::Launch(_)),
        "--disc requires --launch-id"
    );
    let dolphin = matches!(asked.mode, Mode::Dolphin);
    let (settings, identity) = launch_settings(asked.ssot.as_deref(), dolphin)?;
    let policy = Policy::of(&settings)?;
    // A machine that says it holds the library uses its own view or none: never the network instead, and
    // never for Windows.
    let romm = settings
        .get("containers")
        .and_then(|all| all.get("mios-romm"));
    let wanted = asked.backend.as_deref();
    let local = matches!(wanted, None | Some("romm-view")) && !asked.windows && romm.is_some();
    must!(
        local || wanted != Some("romm-view"),
        "the account RomM view requires its Linux host declaration"
    );
    let set = policy
        .own
        .get("default_storage_backend")
        .and_then(Json::as_str);
    let backend = match wanted {
        Some(named) => named,
        None if local => "romm-view",
        None => set.unwrap_or("smb"),
    };
    let library = || Library::open(&settings, &policy, backend, asked.library.as_deref());
    let path = asked.records.display();
    let bytes = fs::read(&asked.records).map_err(|why| format!("cannot read {path}: {why}"))?;
    let records = Json::parse_unique(std::str::from_utf8(&bytes)?)?;
    let found = catalogue(&records, &policy)?;
    must!(
        !asked.windows
            || matches!(
                asked.mode,
                Mode::Playlist(_) | Mode::Dolphin | Mode::Enrolled(..)
            ),
        "Windows projection requires --playlist"
    );
    let said = match &asked.mode {
        Mode::List => listed(&found, false),
        Mode::Variants => listed(&found, true),
        Mode::Launch(id) => {
            let entry = found.get(id).ok_or(format!("unknown game_id: {id}"))?;
            let disc = asked.disc.unwrap_or(1);
            let argv = launch_command(entry, &policy, &library()?, disc)?;
            let path = entry.discs.get(&disc).map_or("", |disc| &disc.path);
            return Ok(row(vec![
                ("game_id", text(id)),
                ("title", text(&entry.title)),
                ("disc", Json::Int(disc)),
                ("backend", text(backend)),
                ("relative_path", text(path)),
                (
                    "argv",
                    Json::List(argv.iter().map(|arg| text(arg)).collect()),
                ),
            ])
            .dumps(false, true));
        }
        Mode::Dolphin => media::dolphin_profiles(&found, &settings, &library()?, &bytes)?,
        Mode::Playlist(platform) => {
            playlist(&found, &policy, &library()?, platform, asked.windows)?
        }
        Mode::Moved(shortcuts, receipt) => {
            must!(
                asked.library.is_none(),
                "Steam projection cannot override the RomM mount"
            );
            let inputs = steam::Inputs {
                shortcuts,
                receipt,
                asked,
                settings: &settings,
                identity: &identity,
                found: &found,
                records: &bytes,
            };
            steam::publication(&inputs)?
        }
        Mode::Enrolled(shortcuts, receipt) => {
            must!(
                asked.library.is_none(),
                "Steam enrollment cannot override the RomM mount"
            );
            enroll::publish(
                asked,
                [shortcuts, receipt],
                &records,
                &settings,
                &identity,
                &bytes,
            )?
        }
    };
    Ok(said.pretty(2, false, true))
}

/// The arguments, or what is wrong with them.
fn asked(args: &[String]) -> Result<Asked, String> {
    let mut asked = Asked::default();
    let mut records = None;
    let mut modes = Vec::new();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (name, mut given) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let mut value = || {
            let value = given.take().or_else(|| rest.next().cloned());
            value.ok_or(format!("argument {name}: expected an argument"))
        };
        let path = |text: String| PathBuf::from(text).components().collect::<PathBuf>();
        let mode = match name {
            "--ssot" => {
                asked.ssot = Some(path(value()?));
                continue;
            }
            "--records-json" => {
                records = Some(path(value()?));
                continue;
            }
            "--backend" => {
                asked.backend = Some(value()?);
                continue;
            }
            "--mount-root" => {
                asked.library = Some(path(value()?));
                continue;
            }
            "--target" => {
                asked.windows = match &*value()? {
                    "linux" => false,
                    "windows" => true,
                    other => {
                        let other = said(other);
                        return Err(format!("argument --target: invalid choice: {other}"));
                    }
                };
                continue;
            }
            "--disc" => {
                let value = value()?;
                let disc = strip(&value).parse();
                asked.disc = Some(disc.map_err(|_| {
                    format!("argument --disc: invalid int value: {}", said(&value))
                })?);
                continue;
            }
            "--enroll-idle" => {
                asked.enroll = true;
                continue;
            }
            "--steam-apply" | "--steam-rollback" => {
                let step = match name {
                    "--steam-apply" => Step::Apply,
                    _ => Step::Rollback,
                };
                if asked.step.as_ref().is_some_and(|old| old.0 != step) {
                    return Err(format!("argument {name}: not allowed with the other step"));
                }
                asked.step = Some((step, value()?));
                continue;
            }
            "--launch-id" => Mode::Launch(value()?),
            "--media-variants" => Mode::Variants,
            "--dolphin-profiles" => Mode::Dolphin,
            "--playlist" => Mode::Playlist(value()?),
            "--steam-readonly-plan" => Mode::Moved(path(value()?), path(value()?)),
            "--steam-enroll" => Mode::Enrolled(path(value()?), path(value()?)),
            _ => return Err(format!("unrecognized arguments: {arg}")),
        };
        modes.push(name.to_owned());
        modes.dedup();
        if let [first, other, ..] = &modes[..] {
            return Err(format!(
                "argument {other}: not allowed with argument {first}"
            ));
        }
        asked.mode = mode;
    }
    // An empty one asks for nothing.
    if matches!(&asked.mode, Mode::Launch(id) | Mode::Playlist(id) if id.is_empty()) {
        asked.mode = Mode::List;
    }
    asked.records = records.ok_or("the following arguments are required: --records-json")?;
    Ok(asked)
}

/// Whether `args` is the RetroArch command of a shortcut of ours, bare or behind Steam's own helpers.
/// Anything between them (a driver, a controller setting) would differ from a start without Steam.
fn is_retroarch(args: &[&str], home: &Path) -> bool {
    let steam = home.components().collect::<PathBuf>();
    let steam = steam.join(".local/share/Steam/steamrt64");
    let helper = |name: &str, arg: &str| steam.join(name).as_os_str() == arg;
    let game = match args {
        [wrapper, "--", reaper, "SteamLaunch", app, "--", game @ ..]
            if helper("steam-launch-wrapper", wrapper) && helper("reaper", reaper) =>
        {
            let digits = app.strip_prefix("AppId=").unwrap_or_default();
            if !(1..=10).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            game
        }
        bare => bare,
    };
    let (["/usr/bin/retroarch", "-L", core, rom] | ["/usr/bin/retroarch", "-f", "-L", core, rom]) =
        game
    else {
        return false;
    };
    [core, rom]
        .iter()
        .all(|path| !path.is_empty() && !path.starts_with('-'))
}

/// `--steam-input-launch -- %command%`: becomes that command, as given.
fn steam_launch(args: &[String]) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let home = std::env::home_dir().unwrap_or_default();
    let why = match &*words {
        ["--", command @ ..] if !command.is_empty() => {
            if is_retroarch(command, &home) {
                // `args` is lossy, and the name of a game need not be UTF-8.
                let given: Vec<_> = std::env::args_os().collect();
                let given = &given[given.len() - command.len()..];
                Command::new(&given[0]).args(&given[1..]).exec().to_string()
            } else {
                "expected the managed RetroArch command".into()
            }
        }
        _ => "expected --steam-input-launch -- %command%".into(),
    };
    eprintln!("MiOS Steam launch unavailable: {why}");
    1
}

/// `--game-id ID [--check]`: a person picks how the game runs.
fn choose(args: &[String]) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (id, check) = match words[..] {
        ["--game-id", id] => (id, false),
        ["--game-id", id, "--check"] => (id, true),
        _ => {
            eprintln!("{USAGE}\nmios-game-catalogue: error: expected --game-id GAME_ID [--check]");
            return 2;
        }
    };
    let picked =
        launch_settings(None, false).and_then(|(settings, _)| choice::game(&settings, id, check));
    match picked {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("MiOS game unavailable: {why}");
            1
        }
    }
}

fn main(args: &[String]) -> i32 {
    match args.split_first().map(|(first, rest)| (&**first, rest)) {
        Some(("--steam-input-launch", rest)) => return steam_launch(rest),
        Some((choice::PAD, _)) => return choice::pad_steps(),
        Some(("--game-id", _)) => return choose(args),
        _ => {}
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\nBuild MiOS game-centric catalogue or emit native launch argv");
        return 0;
    }
    match asked(args) {
        Err(why) => {
            eprintln!("{USAGE}\nmios-game-catalogue: error: {why}");
            2
        }
        Ok(asked) => match answer(&asked) {
            Ok(said) => {
                println!("{said}");
                0
            }
            Err(why) => {
                eprintln!("mios-game-catalogue: {why}");
                1
            }
        },
    }
}
