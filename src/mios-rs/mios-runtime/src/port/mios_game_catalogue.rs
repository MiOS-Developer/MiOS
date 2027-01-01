// AI-hint: mios-game-catalogue: one entry per verified game serial out of ROM records, and the command that starts one of them with the emulator and core the settings trust.
// AI-related: usr/libexec/mios/mios-game-catalogue, src/mios-rs/mios-runtime/src/port/retroarch_vault.rs, usr/share/mios/mios.toml [gaming.catalogue]
//! Records are untrusted: nothing in one may name a command, core, folder or mount, and every path
//! stays inside the mounted library. Nothing is copied to the machine or fetched from elsewhere.
use crate::{
    port::mios_rdp_data::quoted,
    support::{Json, Outcome},
};
use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use std::{
    collections::{BTreeMap, HashMap},
    os::unix::process::CommandExt,
    path::{Component, Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

pub const TOOLS: &[crate::Tool] = &[("mios-game-catalogue", main)];

const USAGE: &str =
    "usage: mios-game-catalogue [-h] [--ssot SSOT] --records-json RECORDS_JSON [--backend BACKEND]
                           [--mount-root MOUNT_ROOT] [--launch-id LAUNCH_ID] [--disc DISC]";

macro_rules! pattern {
    ($name:ident, $text:literal) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($text).unwrap_or_else(|why| unreachable!("{why}")));
    };
}
pattern!(PLATFORM, r"\A[a-z0-9_-]+\z");
pattern!(SERIAL, r"\A[A-Z0-9][A-Z0-9._-]{2,63}\z");
pattern!(URL, r"\A[a-zA-Z][a-zA-Z0-9+.-]*://");
pattern!(SHELL, r"[;&|`$<>\\]");
pattern!(DROPPED, r"[^\p{L}\p{N}]+");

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
pub fn has_shell_signs(path: &str) -> bool {
    SHELL.is_match(path)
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

/// A key as it compares: every spelling, width and case of a word is that word.
fn plain(key: &str) -> String {
    let key = ComposingNormalizerBorrowed::new_nfkc().normalize(key);
    let mut word = String::new();
    for c in key.chars() {
        match c {
            'ß' | 'ẞ' => word += "ss",
            'ẖ' => word.push('h'),
            'ẗ' => word.push('t'),
            'ẘ' => word.push('w'),
            'ẙ' => word.push('y'),
            'ǰ' => word.push('j'),
            c => word.extend(c.to_lowercase()),
        }
    }
    DROPPED.replace_all(&word, "").into_owned()
}

/// Refuses whatever would steer a launch or a mount, anywhere in a record.
fn refuse_overrides(value: &Json) -> Outcome<()> {
    const PARTS: [&str; 5] = ["command", "launcher", "argv", "exec", "cmd"];
    const WORDS: [&str; 17] = [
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
    ];
    match value {
        Json::List(rows) => rows.iter().try_for_each(refuse_overrides),
        Json::Dict(rows) => rows.iter().try_for_each(|(key, child)| {
            let word = plain(key);
            let mounts = word.contains("mount")
                && ["root", "path", "dir", "point"]
                    .iter()
                    .any(|part| word.contains(part));
            if mounts
                || PARTS.iter().any(|part| word.contains(part))
                || WORDS.contains(&word.as_str())
            {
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

pub struct Policy {
    launcher: String,
    cores: Vec<(String, String)>,
    backends: Vec<String>,
}
impl Policy {
    fn read(ssot: &Path) -> Outcome<Policy> {
        let text = std::fs::read_to_string(ssot)
            .map_err(|why| format!("cannot read {}: {why}", ssot.display()))?;
        let settings: Json = toml::from_str(&text)?;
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
            if own.get(key) != Some(&Json::Bool(false)) {
                return Err(format!("{key} must be false").into());
            }
        }
        let Some(Json::Dict(rows)) = own.get("trusted_cores").filter(|rows| !is_empty(rows)) else {
            return Err("missing [gaming.catalogue.trusted_cores] in SSOT".into());
        };
        let launcher = own.get("launcher_bin").and_then(Json::as_str);
        let launcher = launcher
            .filter(|path| path.starts_with('/'))
            .ok_or("launcher_bin must be an absolute configured emulator path")?;
        if has_controls(launcher) {
            return Err("launcher_bin contains control characters".into());
        }
        let mut cores = Vec::new();
        for (platform, core) in rows {
            if !is_platform(platform) {
                return Err(format!("invalid trusted core platform: {}", said(platform)).into());
            }
            let of = format!("trusted core for {}", said(platform));
            let core = core.as_str().filter(|core| core.starts_with('/'));
            let core = core.ok_or(format!("{of} must be an absolute path"))?;
            if has_controls(core) {
                return Err(format!("{of} contains control characters").into());
            }
            cores.push((platform.clone(), core.to_owned()));
        }
        let backends = match own.get("storage_backends") {
            Some(Json::List(rows)) => rows.iter().filter_map(Json::as_str),
            _ => [].iter().filter_map(Json::as_str),
        };
        Ok(Policy {
            launcher: launcher.to_owned(),
            cores,
            backends: backends.map(str::to_owned).collect(),
        })
    }
    fn core(&self, platform: &str) -> Option<&str> {
        let row = self.cores.iter().find(|row| row.0 == platform);
        row.map(|row| row.1.as_str())
    }
}
fn is_empty(value: &Json) -> bool {
    matches!(value, Json::Dict(rows) if rows.is_empty())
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
    let shown = || quoted(value.unwrap_or(&Json::Str(String::new())));
    let path = match value {
        None => "",
        Some(Json::Str(path)) => path,
        Some(_) => return Err(format!("invalid ROM path: {}", shown()).into()),
    };
    let why = if path.is_empty() || is_url(path) {
        "external URL or empty ROM path"
    } else if path != strip(path) {
        "noncanonical ROM path whitespace"
    } else if has_controls(path) {
        "control characters in ROM path"
    } else if has_shell_signs(path) {
        "shell metacharacters in ROM path"
    } else if path.starts_with('/') || climbs(path) {
        "absolute or traversing ROM path"
    } else if !is_canonical(path) {
        "noncanonical ROM path"
    } else {
        return Ok(path);
    };
    Err(format!("{why} refused: {}", shown()).into())
}

struct Entry {
    title: String,
    platform: String,
    serial: String,
    core: String,
    discs: BTreeMap<i64, String>,
}
type Catalogue = BTreeMap<String, Entry>;

/// One entry for each game: its discs, and the records of several cores, come together.
fn catalogue(records: &Json, policy: &Policy) -> Outcome<Catalogue> {
    let Json::List(records) = records else {
        return Err("the ROM records must be a list".into());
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
        let known = entry.discs.entry(disc).or_insert(path.to_owned());
        if known != path {
            let (old, new) = (said(known), said(path));
            return Err(
                format!("conflicting ROM paths for {id} disc {disc}: {old} and {new}").into(),
            );
        }
    }
    Ok(found)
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
fn listed(found: &Catalogue) -> Json {
    let rows = found.iter().map(|(id, entry)| {
        let discs = entry
            .discs
            .iter()
            .map(|(disc, path)| row(vec![("disc", Json::Int(*disc)), ("rel_path", text(path))]));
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

struct Asked {
    ssot: PathBuf,
    records: Option<PathBuf>,
    backend: String,
    mounted: PathBuf,
    launch: String,
    disc: i64,
}

fn launch(asked: &Asked, found: &Catalogue, policy: &Policy) -> Outcome<Json> {
    let id = &asked.launch;
    let entry = found.get(id).ok_or(format!("unknown game_id: {id}"))?;
    if asked.disc < 1 {
        return Err(format!("invalid disc number: {}", asked.disc).into());
    }
    if !policy.backends.contains(&asked.backend) {
        let mut known = policy.backends.clone();
        known.sort_unstable();
        known.dedup();
        let known: Vec<Json> = known.into_iter().map(Json::Str).collect();
        return Err(format!(
            "unsupported storage backend {}; allowed: {}",
            said(&asked.backend),
            quoted(&Json::List(known))
        )
        .into());
    }
    let path = entry.discs.get(&asked.disc);
    let path = path.ok_or(format!("disc {} not found for {id}", asked.disc))?;
    let rom = resolved(&asked.mounted.join(path))?;
    if !rom.starts_with(resolved(&asked.mounted)?) {
        return Err(format!("resolved ROM path escapes mount root: {}", rom.display()).into());
    }
    let rom = rom.to_string_lossy();
    let argv = [&policy.launcher, "-L", &entry.core, &rom].map(text);
    Ok(row(vec![
        ("game_id", text(id)),
        ("title", text(&entry.title)),
        ("disc", Json::Int(asked.disc)),
        ("backend", text(&asked.backend)),
        ("relative_path", text(path)),
        ("argv", Json::List(argv.to_vec())),
    ]))
}

fn answer(asked: &Asked, records: &Path) -> Outcome<String> {
    let policy = Policy::read(&asked.ssot)?;
    let text = std::fs::read_to_string(records)
        .map_err(|why| format!("cannot read {}: {why}", records.display()))?;
    let records = Json::parse_unique(&text)?;
    let found = catalogue(&records, &policy)?;
    if asked.launch.is_empty() {
        return Ok(listed(&found).pretty(2, false, true));
    }
    Ok(launch(asked, &found, &policy)?.dumps(false, true))
}

/// The arguments, or what is wrong with them.
fn asked(args: &[String]) -> Result<Asked, String> {
    let mut asked = Asked {
        ssot: "/usr/share/mios/mios.toml".into(),
        records: None,
        backend: "smb".into(),
        mounted: "/mnt/games".into(),
        launch: String::new(),
        disc: 1,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let mut value = || {
            let value = value.clone().or_else(|| rest.next().cloned());
            value.ok_or(format!("argument {name}: expected one argument"))
        };
        match name {
            "--ssot" => asked.ssot = value()?.into(),
            "--records-json" => asked.records = Some(value()?.into()),
            "--backend" => asked.backend = value()?,
            "--mount-root" => asked.mounted = value()?.into(),
            "--launch-id" => asked.launch = value()?,
            "--disc" => {
                let value = value()?;
                let disc = strip(&value).parse();
                asked.disc = disc.map_err(|_| {
                    let value = said(&value);
                    format!("argument --disc: invalid int value: {value}")
                })?;
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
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

fn main(args: &[String]) -> i32 {
    if let Some(("--steam-input-launch", rest)) = args.split_first().map(|(a, b)| (&**a, b)) {
        return steam_launch(rest);
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\nBuild MiOS game-centric catalogue or emit native launch argv");
        return 0;
    }
    let asked = asked(args).and_then(|mut asked| {
        let records = asked.records.take();
        let missing = "the following arguments are required: --records-json";
        records.map(|path| (asked, path)).ok_or(missing.to_owned())
    });
    match asked {
        Err(why) => {
            eprintln!("{USAGE}\nmios-game-catalogue: error: {why}");
            2
        }
        Ok((asked, records)) => match answer(&asked, &records) {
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
