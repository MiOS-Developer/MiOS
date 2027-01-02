// AI-hint: The game library as mios-game-catalogue finds it mounted: which folder that is, and whether a file in it is the game its record says.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_game_catalogue.rs, usr/share/mios/mios.toml [gaming.catalogue]
use super::{
    ending, folded, has_controls, is_true, items, must, need, pattern, relative, row, rows, spoken,
    text, word, Catalogue, Disc, Entry, Policy, RESERVED,
};
use crate::support::{Json, Outcome};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::CString,
    fs::{self, File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

const GAMECUBE: [u8; 4] = [0xc2, 0x33, 0x9f, 0x3d];
const MIB: u64 = 1024 * 1024;
pattern!(CORE, r"\A/usr/lib(64)?/libretro/[\w.-]+_libretro\.so\z");
pattern!(SIX, r"\A[0-9A-Z]{6}\z");
pattern!(FOUR, r"\A[0-9A-Z]{4}\z");
pattern!(TRACK, r"(?i)\A\s*FILE\b");
pattern!(
    BINARY,
    r#"(?i)\A\s*FILE\s+(?:"([^"]+)"|([^\s"]+))\s+BINARY\s*\z"#
);
pattern!(SHA256, r"\A[0-9a-f]{64}\z");

pub fn is_sha256(text: &str) -> bool {
    SHA256.is_match(text)
}
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}
/// Whether no part of `path` is a link. A missing one is an error.
pub fn is_real(path: &Path) -> io::Result<bool> {
    Ok(path.canonicalize()? == path)
}
fn c_path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}
pub fn is_read_only(path: &Path) -> io::Result<bool> {
    let name = c_path(path)?;
    // SAFETY: the name ends with a zero and the structure is as large as the call writes.
    let mut about: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(name.as_ptr(), &mut about) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(about.f_flag & libc::ST_RDONLY != 0)
}
/// Whether this account may use `path` in that way.
pub fn may(path: &Path, way: i32) -> bool {
    // SAFETY: the name ends with a zero.
    c_path(path).is_ok_and(|name| unsafe { libc::access(name.as_ptr(), way) } == 0)
}
pub fn user() -> u32 {
    // SAFETY: getuid has no arguments and cannot fail.
    unsafe { libc::getuid() }
}
/// Another device than the folder above, or the top of the file system.
pub fn is_mounted(path: &Path) -> bool {
    let own = |path: &Path| path.metadata().ok().filter(Metadata::is_dir);
    let (Some(here), Some(above)) = (own(path), own(path.parent().unwrap_or(path))) else {
        return false;
    };
    here.dev() != above.dev() || here.ino() == above.ino()
}
pub fn same_file(one: &Metadata, other: &Metadata) -> bool {
    (one.dev(), one.ino()) == (other.dev(), other.ino())
}
pub fn home() -> Outcome<PathBuf> {
    Ok(std::env::home_dir().ok_or("this account has no home")?)
}

/// A program or core of the system that only root can change.
pub fn installed(path: &Path) -> Outcome<()> {
    must!(
        is_real(path)? && path.is_file(),
        "missing or aliased system binary"
    );
    for part in path.ancestors() {
        let about = part.metadata()?;
        must!(
            about.uid() == 0 && about.mode() & 0o022 == 0,
            "untrusted system binary or directory"
        );
    }
    Ok(())
}
pub fn is_root_owned_core(path: &str) -> bool {
    CORE.is_match(path)
}
/// A core of this account, in a folder only it can change.
pub fn private_core(name: &str) -> Outcome<PathBuf> {
    let core = home()?.join(".config/retroarch/cores").join(name);
    for part in core.ancestors().take(3) {
        let about = part.metadata()?;
        must!(
            about.uid() == user() && about.mode() & 0o022 == 0,
            "untrusted private core"
        );
    }
    Ok(core)
}
/// Whether the file is the one the settings name by its digest.
pub fn pinned(path: &Path, digest: &str) -> Outcome<()> {
    let why = "different edition or unverified installation";
    must!(
        is_sha256(digest) && is_real(path)? && path.is_file() && path.metadata()?.nlink() == 1,
        "{why}"
    );
    let mut sum = Sha256::new();
    io::copy(&mut File::open(path)?, &mut sum)?;
    must!(hex(&sum.finalize()) == digest, "{why}");
    Ok(())
}

/// Where the games are read.
pub struct Library<'a> {
    /// On the machine that holds them: the folder behind its own read-only view.
    pub lower: Option<PathBuf>,
    pub view: PathBuf,
    device: u64,
    settings: &'a Json,
    /// The share and the settings that name it, for a library that comes over the network.
    share: Option<(&'a Policy, &'a str)>,
}
impl<'a> Library<'a> {
    pub fn open(
        settings: &'a Json,
        policy: &'a Policy,
        backend: &'a str,
        wanted: Option<&Path>,
    ) -> Outcome<Library<'a>> {
        if backend == "romm-view" {
            let library = Library::romm(settings)?;
            must!(
                wanted.is_none_or(|wanted| wanted == library.view),
                "mount root differs from the RomM projection"
            );
            return Ok(library);
        }
        let view = network_library(policy, backend, wanted)?;
        Ok(Library {
            lower: None,
            device: view.metadata()?.dev(),
            view,
            settings,
            share: Some((policy, backend)),
        })
    }
    pub fn romm(settings: &'a Json) -> Outcome<Library<'a>> {
        let (lower, view) = romm_roots(settings)?;
        Ok(Library {
            lower: Some(lower),
            device: view.metadata()?.dev(),
            view,
            settings,
            share: None,
        })
    }
    /// Refuses when the view is no longer the one that was opened.
    pub fn recheck(&self) -> Outcome<()> {
        let Some(lower) = &self.lower else {
            return Ok(());
        };
        let (now_lower, now_view) = romm_roots(self.settings)?;
        must!(
            now_lower == *lower && now_view == self.view && self.is_same_device()?,
            "RomM media mount changed during projection"
        );
        Ok(())
    }
    pub fn is_same_device(&self) -> io::Result<bool> {
        Ok(self.view.metadata()?.dev() == self.device)
    }
    /// The checked file of a disc and the number of its separate tracks.
    pub fn medium(&self, entry: &Entry, path: &str) -> Outcome<(PathBuf, usize)> {
        let (path, tracks) = medium(&self.view, path, &entry.platform, &entry.serial)?;
        for part in std::iter::once(&path).chain(&tracks) {
            self.same_as_below(part)?;
        }
        Ok((path, tracks.len()))
    }
    /// The view keeps the file numbers of the folder below it, so the same number means the same file.
    pub fn same_as_below(&self, path: &Path) -> Outcome<()> {
        let Some(lower) = &self.lower else {
            return Ok(());
        };
        let origin = lower.join(path.strip_prefix(&self.view)?);
        let (source, seen) = (origin.metadata()?, path.metadata()?);
        let of = |about: &Metadata| (about.ino(), about.size(), about.mtime(), about.mtime_nsec());
        must!(
            is_real(&origin)?
                && origin.is_file()
                && source.dev() == lower.metadata()?.dev()
                && seen.dev() == self.view.metadata()?.dev()
                && of(&source) == of(&seen)
                && is_read_only(path)?
                && may(path, libc::R_OK),
            "media is not the expected read-only Vault file"
        );
        Ok(())
    }
}

/// The folder of the games on a share that is mounted already.
pub fn network_library(policy: &Policy, backend: &str, wanted: Option<&Path>) -> Outcome<PathBuf> {
    let known = items(policy.own.get("storage_backends"));
    must!(
        known.contains(&text(backend)),
        "unsupported storage backend"
    );
    let source = need(need(&policy.own, "mounts")?, backend)?;
    let mount: PathBuf = Path::new(word(source, "mount_point")?)
        .components()
        .collect();
    must!(
        mount.is_absolute() && mount.parent().is_some() && is_mounted(&mount),
        "Vault mount is unavailable"
    );
    let root = if is_true(source, "root_is_library") {
        must!(
            source.get("roms").is_none() && is_read_only(&mount)?,
            "dedicated library requires a read-only mount and no subdirectory"
        );
        mount
    } else {
        mount.join(relative(word(source, "roms")?)?)
    };
    must!(
        is_real(&root)? && root.is_dir(),
        "library must be an existing directory without aliases"
    );
    must!(
        wanted.is_none_or(|wanted| wanted == root),
        "mount root differs from the configured library"
    );
    Ok(root)
}

/// A folder of this account as the units write it: `%h/...`.
fn below_home(path: &str) -> Option<&str> {
    path.strip_prefix("%h/")
}

/// The Vault folder of the games and this account's read-only view of it, from the RomM container's settings.
fn romm_roots(settings: &Json) -> Outcome<(PathBuf, PathBuf)> {
    const LIBRARY: &str = "/romm/library";
    let none = Json::List(Vec::new());
    let container = settings
        .get("containers")
        .and_then(|all| all.get("mios-romm")?.get("Container"));
    let listed = |key: &str| -> Outcome<Vec<String>> {
        let list = container.and_then(|own| own.get(key)).unwrap_or(&none);
        let words = match list {
            Json::List(words) => words.iter().map(|word| word.as_str().map(str::to_owned)),
            Json::Str(word) if key == "Mount" => return Ok(vec![word.clone()]),
            _ => return Err("invalid RomM volume configuration".into()),
        };
        let words: Option<Vec<String>> = words.collect();
        Ok(words.ok_or("invalid RomM volume configuration")?)
    };
    let (volumes, mut binds) = (listed("Volume")?, listed("Mount")?);
    let volumes: Vec<Vec<&str>> = volumes.iter().map(|v| v.split(':').collect()).collect();
    let onto = |target: &str| -> Vec<Vec<&str>> {
        let found = volumes.iter().filter(|v| v.get(1) == Some(&target));
        found.cloned().collect()
    };
    let service = need(need(settings, "services")?, "romm")?;
    let lower: PathBuf = Path::new(word(service, "vault_mount")?)
        .components()
        .collect();
    let direct = onto("/romm/library/roms");
    let mut library = onto(LIBRARY);
    let source = if service.get("steam_read_only_view").is_some() {
        // The container and the desktop have separate read-only views. What the container keeps for
        // itself, its firmware included, is no folder of games.
        let export = service.get("private_export_root").and_then(Json::as_str);
        let (bound, others) = binds
            .into_iter()
            .partition(|bind: &String| bind.contains(LIBRARY));
        binds = others;
        let bound: Vec<String> = bound;
        for bind in &bound {
            let export = export.ok_or("missing setting: private_export_root")?;
            let below = below_home(export).ok_or("different private export bind source")?;
            let full = home()?.join(relative(below)?);
            let fields: Option<Vec<(&str, &str)>> =
                bind.split(',').map(|field| field.split_once('=')).collect();
            let mut fields = fields.ok_or("unexpected library bind mount")?;
            fields.sort_unstable();
            let [("destination", LIBRARY), ("ro", "true"), ("source", from), ("type", "bind")] =
                fields[..]
            else {
                return Err("unexpected library bind mount".into());
            };
            must!(library.is_empty(), "unexpected library bind mount");
            must!(
                from == export || Some(from) == full.to_str(),
                "different private export bind source"
            );
            library = vec![vec![export, LIBRARY, "ro,rbind"]];
        }
        let source = service.get("steam_read_only_view").and_then(Json::as_str);
        let source = source.and_then(below_home);
        let inside = |v: &Vec<&str>| v.get(1).is_some_and(|to| to.starts_with("/romm/library/"));
        let (Some(source), [[parent, _, "ro,rbind"]]) = (
            source,
            &*library
                .iter()
                .filter_map(|v| <[&str; 3]>::try_from(&v[..]).ok())
                .collect::<Vec<_>>(),
        ) else {
            return Err("invalid separate read-only library projection".into());
        };
        must!(
            direct.is_empty() && library.len() == 1 && !volumes.iter().any(inside),
            "invalid separate read-only library projection"
        );
        let parent = match *parent {
            "${MIOS_SERVICES_ROMM_PRIVATE_EXPORT_ROOT}" => export,
            named => Some(named),
        };
        let parent = parent.filter(|parent| export.is_none_or(|export| export == *parent));
        let below = parent.and_then(below_home);
        let export = relative(below.ok_or("invalid RomM private export")?)?;
        let (export, media) = (Path::new(export), Path::new(relative(source)?));
        must!(
            !export.starts_with(media) && !media.starts_with(export),
            "Steam media and container export overlap"
        );
        source
    } else {
        let [volume] = &direct[..] else {
            return Err("one read-only RomM ROM volume required".into());
        };
        let [source, _, "ro"] = volume[..] else {
            return Err("one read-only RomM ROM volume required".into());
        };
        must!(library.is_empty(), "one read-only RomM ROM volume required");
        below_home(source).ok_or("account-local RomM projection required")?
    };
    must!(
        !binds.iter().any(|bind| bind.contains(LIBRARY)),
        "conflicting RomM library mount"
    );
    let view = home()?.join(relative(source)?);
    for root in [&lower, &view] {
        must!(
            root.is_absolute() && root.parent().is_some() && root.is_dir() && is_real(root)?,
            "unavailable or aliased RomM media root"
        );
    }
    let (below, seen) = (lower.metadata()?, view.metadata()?);
    must!(
        is_mounted(&view)
            && is_read_only(&view)?
            && seen.dev() != below.dev()
            && seen.ino() == below.ino(),
        "read-only Vault projection unavailable or incorrect"
    );
    Ok((lower, view))
}

/// The first `size` bytes, or fewer when the file has no more.
fn start(file: &mut File, size: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(size).read_to_end(&mut bytes)?;
    Ok(bytes)
}
fn is_gamecube(head: &[u8], serial: &str) -> bool {
    head.len() == 32
        && SIX.is_match(serial)
        && head.starts_with(serial.as_bytes())
        && head[28..] == GAMECUBE
}

/// The GameCube container with blocks of one size: its map, its length and the header of the disc in it.
fn check_ciso(path: &Path, serial: &str) -> Outcome<()> {
    const HEAD: usize = 0x8000;
    const BLOCK: u32 = 0x0020_0000;
    let mut file = File::open(path)?;
    let head = start(&mut file, HEAD as u64)?;
    must!(
        head.len() == HEAD
            && head.starts_with(b"CISO")
            && head[8] == 1
            && head[8..].iter().all(|used| *used <= 1),
        "invalid GameCube CISO map"
    );
    must!(
        head[4..8] == BLOCK.to_le_bytes() && head[8 + 697..].iter().all(|used| *used == 0),
        "unsupported GameCube CISO geometry"
    );
    must!(
        is_gamecube(&start(&mut file, 32)?, serial),
        "GameCube disc ID or magic mismatch"
    );
    // After the whole blocks only the recovery part that NKit writes may follow.
    let used: u64 = head[8..].iter().map(|used| u64::from(*used)).sum();
    let end = HEAD as u64 + used * u64::from(BLOCK);
    let size = file.seek(SeekFrom::End(0))?;
    if size != end {
        let seen = file.seek(SeekFrom::Start(end)).and(start(&mut file, 8));
        must!(
            size == end + 0x240 && seen? == b"NKIT  v2",
            "truncated or unexpected GameCube CISO payload"
        );
    }
    Ok(())
}

/// A whole cartridge image of a 3DS game that is not encrypted and carries this product code.
fn check_3ds(path: &Path, about: &Metadata, serial: &str) -> Outcome<()> {
    must!(
        FOUR.is_match(serial) && about.nlink() == 1,
        "unverified 3DS cartridge"
    );
    let mut file = File::open(path)?;
    let mut header = |at| -> io::Result<Vec<u8>> {
        file.seek(SeekFrom::Start(at))?;
        start(&mut file, 0x100)
    };
    // Places and lengths are counted in 512 bytes.
    let blocks = |header: &[u8], at: usize| {
        let word = header[at..].first_chunk().copied().unwrap_or_default();
        u64::from(u32::from_le_bytes(word)) * 512
    };
    let size = about.size();
    let outer = header(0x100)?;
    must!(
        outer.len() == 0x100
            && outer.starts_with(b"NCSD")
            && outer[0x8e] == 0
            && blocks(&outer, 4) == size,
        "invalid 3DS media header"
    );
    let (at, length) = (blocks(&outer, 0x20), blocks(&outer, 0x24));
    must!(
        at >= 0x4000 && length >= 512 && at + length <= size,
        "invalid 3DS application bounds"
    );
    let inner = header(at + 0x100)?;
    let mut product = format!("CTR-P-{serial}").into_bytes();
    product.resize(16, 0);
    must!(
        inner.len() == 0x100
            && inner.starts_with(b"NCCH")
            && inner[0x8e] == 0
            && blocks(&inner, 4) == length
            && inner[8..16] != [0; 8]
            && inner[8..16] == outer[8..16]
            && inner[0x50..0x60] == product,
        "3DS application identity mismatch"
    );
    must!(inner[0x8f] & 4 != 0, "encrypted 3DS content is unavailable");
    Ok(())
}

/// The file of this record and its tracks, if it is a disc or cartridge that can be played as it lies there.
pub fn medium(
    root: &Path,
    path: &str,
    platform: &str,
    serial: &str,
) -> Outcome<(PathBuf, Vec<PathBuf>)> {
    let parts: Vec<&str> = relative(path)?.split('/').collect();
    let [group, format, _, _] = parts[..] else {
        return Err("expected platform/format/game/file under the ROM library".into());
    };
    must!(
        group == platform,
        "expected platform/format/game/file under the ROM library"
    );
    let path = root.join(path);
    let real = is_real(&path)?;
    let about = path.metadata()?;
    must!(
        real && about.is_file() && about.size() > 0,
        "invalid or aliased media"
    );
    let ending = ending(&path);
    let head = |size| start(&mut File::open(&path)?, size);
    let single = about.nlink() == 1;
    match (platform, &*ending) {
        (_, "7z" | "zip" | "rar") => {
            return Err("archive is catalogue-only, implicit extraction refused".into())
        }
        ("3ds", _) | (_, "3ds" | "cci") => {
            must!(
                platform == "3ds" && matches!(&*ending, "3ds" | "cci") && format == ending,
                "3DS cartridge must use its matching format directory"
            );
            check_3ds(&path, &about, serial)?;
        }
        ("nds", _) | (_, "nds") => {
            let head = head(512)?;
            must!(
                [platform, format, &*ending] == ["nds"; 3]
                    && single
                    && FOUR.is_match(serial)
                    && head.len() == 512
                    && head[12..16] == *serial.as_bytes(),
                "unverified DS cartridge"
            );
        }
        ("n64", _) | (_, "z64") => {
            let head = head(64)?;
            must!(
                [platform, format, &*ending] == ["n64", "z64", "z64"]
                    && single
                    && about.size() % 4 == 0
                    && FOUR.is_match(serial)
                    && head.len() == 64
                    && head.starts_with(&[0x80, 0x37, 0x12, 0x40])
                    && head[59..63] == *serial.as_bytes(),
                "unverified N64 cartridge or byte order"
            );
        }
        ("ngc", "iso") => must!(
            format == "iso" && single && is_gamecube(&head(32)?, serial),
            "GameCube ISO identity mismatch"
        ),
        (_, "ciso") => {
            must!(
                (platform, format) == ("ngc", "ciso"),
                "GameCube CISO must be stored under ngc/ciso"
            );
            check_ciso(&path, serial)?;
        }
        (_, "cue") => {
            let tracks = tracks(&path, about.size())?;
            return Ok((path, tracks));
        }
        (_, "iso" | "chd" | "pbp") => {}
        _ => return Err("unsupported direct disc format".into()),
    }
    Ok((path, Vec::new()))
}
/// The track files a CUE sheet names. They lie beside it.
fn tracks(path: &Path, size: u64) -> Outcome<Vec<PathBuf>> {
    must!(size <= MIB, "oversized CUE");
    let text = fs::read_to_string(path)?;
    let breaks =
        |c: char| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let lines = text.split(breaks);
    let mut tracks = Vec::new();
    for line in lines.filter(|line| TRACK.is_match(line)) {
        let found = BINARY.captures(line);
        let found = found.ok_or("unsupported CUE file reference")?;
        let name = found
            .get(1)
            .or(found.get(2))
            .map_or("", |name| name.as_str());
        let track = path.with_file_name(relative(name)?);
        must!(
            !name.contains('/')
                && ending(name) == "bin"
                && is_real(&track)?
                && track.is_file()
                && track.metadata()?.size() > 0,
            "invalid CUE track"
        );
        tracks.push(track);
    }
    must!(!tracks.is_empty(), "missing CUE tracks");
    Ok(tracks)
}

/// What the settings want on the screen for this edition. A wish only: a record never brings code along.
fn dolphin_rule(own: Option<&Json>, serial: &str, revision: u8) -> Outcome<Json> {
    let none = Json::Dict(Vec::new());
    let own = own.unwrap_or(&none);
    let enabled = own
        .get("prefer_verified_widescreen")
        .unwrap_or(&Json::Bool(false));
    let rules = own.get("wide_profiles").unwrap_or(&none);
    must!(
        matches!((enabled, rules), (Json::Bool(_), Json::Dict(_))),
        "invalid Dolphin display policy"
    );
    let rule = rules.get(&format!("{serial}r{revision}"));
    let (Json::Bool(true), Some(rule)) = (enabled, rule) else {
        return Ok(row(vec![("method", text("original"))]));
    };
    must!(
        matches!(rule, Json::Dict(_)),
        "invalid Dolphin title policy"
    );
    let value = |key| rule.get(key).and_then(Json::as_str);
    let keys = rows(rule).len();
    let needs = match value("method") {
        // A squeezed picture is only right once the person chose it in the game.
        Some("native_menu") if keys == 1 => "native_selection",
        // What the launcher still has to check, never a code itself.
        Some("bundled_gecko")
            if keys == 3
                && matches!(
                    value("name"),
                    Some("16:9 Widescreen" | "16:9 Widescreen v2")
                )
                && value("game_ini_sha256").is_some_and(is_sha256) =>
        {
            "verified_core_and_system_data"
        }
        _ => return Err("unverified Dolphin display rule".into()),
    };
    let mut rule = rows(rule).to_vec();
    rule.push(("requires".into(), text(needs)));
    Ok(Json::Dict(rule))
}

/// The names of the per-game settings files of each GameCube disc, and the picture wanted for it. Only
/// names: whoever writes them checks the account, the core and its files.
pub fn dolphin_profiles(
    found: &Catalogue,
    settings: &Json,
    library: &Library,
    records: &[u8],
) -> Outcome<Json> {
    let retroarch = settings.get("gaming").and_then(|own| own.get("retroarch"));
    let own = retroarch.and_then(|own| own.get("dolphin"));
    must!(
        own.is_none_or(|own| matches!(own, Json::Dict(_))),
        "invalid Dolphin defaults"
    );
    let source = library.view.join("assets/mios/catalogue.json");
    let recheck = || -> Outcome<()> {
        let real = is_real(&source)?;
        let about = source.metadata()?;
        must!(
            real && about.is_file()
                && about.size() <= 32 * MIB
                && about.nlink() == 1
                && about.dev() == library.device
                && is_read_only(&source)?
                && is_read_only(&library.view)?
                && fs::read(&source)? == records,
            "Dolphin profile catalogue is not the mounted read-only version"
        );
        library.recheck()?;
        library.same_as_below(&source)?;
        if let Some((policy, backend)) = library.share {
            must!(
                network_library(policy, backend, None)? == library.view
                    && library.is_same_device()?,
                "Dolphin profile mount changed"
            );
        }
        Ok(())
    };
    recheck()?;
    let mut listed = Vec::new();
    let mut names = HashSet::new();
    for (id, entry) in found.iter().filter(|(_, entry)| entry.platform == "ngc") {
        must!(
            entry.core.ends_with("/dolphin_libretro.so"),
            "unexpected GameCube core"
        );
        for (number, disc) in &entry.discs {
            let (stem, revision) = gamecube_disc(library, entry, *number, disc)?;
            must!(
                names.insert(folded(&stem)),
                "unsafe or colliding per-title profile"
            );
            listed.push(row(vec![
                ("game_id", text(id)),
                ("disc", Json::Int(*number)),
                ("revision", Json::Int(revision.into())),
                ("relative_path", text(&disc.path)),
                ("cfg", text(&format!("{stem}.cfg"))),
                ("opt", text(&format!("{stem}.opt"))),
                (
                    "game_ini",
                    text(&format!("{}r{revision}.ini", entry.serial)),
                ),
                ("display", dolphin_rule(own, &entry.serial, revision)?),
            ]));
        }
    }
    recheck()?;
    Ok(Json::List(listed))
}
/// The name RetroArch gives this disc's settings, and the revision of the disc.
fn gamecube_disc(
    library: &Library,
    entry: &Entry,
    number: i64,
    disc: &Disc,
) -> Outcome<(String, u8)> {
    let (path, _) = library.medium(entry, &disc.path)?;
    let about = path.metadata()?;
    let mut file = File::open(&path)?;
    must!(
        matches!(&*ending(&path), "iso" | "ciso")
            && about.nlink() == 1
            && about.dev() == library.device
            && is_read_only(&path)?,
        "invalid GameCube profile media"
    );
    must!(
        same_file(&about, &file.metadata()?),
        "GameCube medium changed"
    );
    let skipped = if ending(&path) == "ciso" { 0x8000 } else { 0 };
    file.seek(SeekFrom::Start(skipped))?;
    let head = start(&mut file, 32)?;
    must!(
        is_gamecube(&head, &entry.serial)
            && i64::from(head[6]) + 1 == number
            && same_file(&about, &path.metadata()?),
        "GameCube disc identity changed"
    );
    // RetroArch drops only the last ending, also from name.nkit.iso.
    let stem = spoken(Path::new(path.file_stem().unwrap_or_default()))?;
    must!(
        !stem.is_empty()
            && !stem.ends_with(['.', ' '])
            && !stem.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
            && !has_controls(stem)
            && !RESERVED.is_match(&folded(stem)),
        "unsafe or colliding per-title profile"
    );
    Ok((stem.to_owned(), head[7]))
}
