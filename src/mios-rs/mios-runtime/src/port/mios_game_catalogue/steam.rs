// AI-hint: The games a Steam account starts through MiOS: reads and extends its shortcuts.vdf in place, and moves the ROM paths of known shortcuts to the read-only view, with a receipt to go back.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_game_catalogue.rs, src/mios-rs/mios-runtime/src/port/mios_game_catalogue/enroll.rs
//! A person's own shortcuts stay byte for byte as they are: nothing is written that was not read and compared.
use super::{
    catalogue, choice, folded, items, launch_settings,
    media::{
        home, installed, is_read_only, is_real, is_sha256, may, same_file, sha256, user, Library,
    },
    must, need, pattern, row, rows, said, spoken, text, word, Asked, Catalogue, Entry, Policy,
    Step,
};
use crate::support::{Json, Outcome};
use flate2::Crc;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions, Permissions},
    io::{Read, Write},
    ops::Range,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const MAX: u64 = 16 * 1024 * 1024;
pattern!(ACCOUNT, r"\A[1-9][0-9]{0,9}\z");
pattern!(NATIVE, r#"\A-L "([^"]+)" "([^"]+)"\z"#);
pattern!(CORE_NAME, r"\A[\w.-]+_libretro\.so\z");
pattern!(SCRIPT, r"\A/[\w./-]+\z");
pattern!(PLAIN_ID, r"\A[a-z0-9_-]+:[A-Z0-9_-]+\z");

pub fn is_account(name: &str) -> bool {
    ACCOUNT.is_match(name)
}
/// The number Steam gives a shortcut, from what it starts and its name.
pub fn app_id(exe: &[u8], name: &[u8]) -> u64 {
    let mut sum = Crc::new();
    sum.update(exe);
    sum.update(name);
    u64::from(sum.sum() | 0x8000_0000)
}
pub fn long_id(app: u64) -> u64 {
    app << 32 | 0x0200_0000
}

/// A value of shortcuts.vdf. Keys are in small letters, a text is kept as its bytes.
#[derive(Clone, Debug, PartialEq)]
pub enum Field {
    Group(BTreeMap<String, Field>),
    Text(Vec<u8>),
    Number(u64),
}
impl Field {
    pub fn get(&self, key: &str) -> Option<&Field> {
        match self {
            Field::Group(rows) => rows.get(key),
            _ => None,
        }
    }
    pub fn bytes(&self, key: &str) -> Option<&[u8]> {
        match self.get(key)? {
            Field::Text(text) => Some(text),
            _ => None,
        }
    }
    pub fn number(&self, key: &str) -> Option<u64> {
        match self.get(key)? {
            Field::Number(number) => Some(*number),
            _ => None,
        }
    }
    fn is_empty(&self) -> bool {
        match self {
            Field::Group(rows) => rows.is_empty(),
            Field::Text(text) => text.is_empty(),
            Field::Number(number) => *number == 0,
        }
    }
}

/// shortcuts.vdf: its rows by number, and where the launch options of each stand in the file.
pub struct Shortcuts {
    pub rows: BTreeMap<String, Field>,
    options: BTreeMap<String, Range<usize>>,
}
impl Shortcuts {
    pub fn read(data: &[u8]) -> Outcome<Shortcuts> {
        must!(
            !data.is_empty() && data.len() as u64 <= MAX,
            "invalid shortcuts size"
        );
        let mut reader = Reader {
            data,
            at: 0,
            options: BTreeMap::new(),
        };
        let mut all = reader.group(0, "")?;
        let rows = match all.remove("shortcuts") {
            Some(Field::Group(rows)) if all.is_empty() && reader.at == data.len() => rows,
            _ => return Err("invalid shortcuts document".into()),
        };
        let numbered = |(key, row): (&String, &Field)| {
            !key.is_empty()
                && key.bytes().all(|b| b.is_ascii_digit())
                && matches!(row, Field::Group(_))
        };
        must!(rows.iter().all(numbered), "invalid shortcuts document");
        Ok(Shortcuts {
            rows,
            options: reader.options,
        })
    }
}
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    options: BTreeMap<String, Range<usize>>,
}
impl<'a> Reader<'a> {
    fn take(&mut self, size: usize) -> Outcome<&'a [u8]> {
        let part = self.data.get(self.at..self.at + size);
        self.at += size;
        Ok(part.ok_or("truncated shortcuts")?)
    }
    fn text(&mut self) -> Outcome<&'a [u8]> {
        let size = self.data[self.at..].iter().position(|byte| *byte == 0);
        let text = self.take(size.ok_or("truncated shortcuts")?)?;
        self.at += 1;
        Ok(text)
    }
    fn group(&mut self, depth: u8, index: &str) -> Outcome<BTreeMap<String, Field>> {
        must!(depth <= 8, "excessive shortcut nesting");
        let mut rows = BTreeMap::new();
        loop {
            let kind = self.take(1)?[0];
            if kind == 8 {
                return Ok(rows);
            }
            // A name that is no UTF-8 is the person's own, and stays as it is.
            let key = String::from_utf8_lossy(self.text()?).to_lowercase();
            let value = match kind {
                0 => Field::Group(self.group(depth + 1, &key)?),
                1 => {
                    let start = self.at;
                    let text = self.text()?;
                    if depth == 2 && key == "launchoptions" {
                        self.options.insert(index.into(), start..self.at - 1);
                    }
                    Field::Text(text.to_vec())
                }
                2 | 3 | 4 | 6 | 7 | 10 => {
                    must!(
                        kind == 2 || depth != 2 || key != "appid",
                        "invalid shortcut ID type"
                    );
                    let size = if matches!(kind, 7 | 10) { 8 } else { 4 };
                    let bytes = self.take(size)?.iter().rev();
                    Field::Number(bytes.fold(0, |all, byte| all << 8 | u64::from(*byte)))
                }
                _ => return Err("unsupported shortcut field type".into()),
            };
            must!(rows.insert(key, value).is_none(), "duplicate shortcut key");
        }
    }
}

/// A shortcut of ours that Steam does not have yet.
pub struct Shortcut {
    pub app: u64,
    pub name: String,
    pub exe: String,
    pub folder: String,
    pub icon: String,
    pub options: String,
    pub platform: String,
}
impl Shortcut {
    fn encode(&self, index: usize) -> Outcome<Vec<u8>> {
        let mut out = format!("\0{index}\0").into_bytes();
        let number = |out: &mut Vec<u8>, key: &str, value: u32| {
            out.extend(format!("\x02{key}\0").bytes());
            out.extend(value.to_le_bytes());
        };
        let text = |out: &mut Vec<u8>, key: &str, value: &str| -> Outcome<()> {
            must!(!value.contains('\0'), "invalid shortcut string");
            out.extend(format!("\x01{key}\0{value}\0").bytes());
            Ok(())
        };
        number(&mut out, "appid", u32::try_from(self.app)?);
        text(&mut out, "AppName", &self.name)?;
        text(&mut out, "Exe", &self.exe)?;
        text(&mut out, "StartDir", &self.folder)?;
        text(&mut out, "icon", &self.icon)?;
        text(&mut out, "ShortcutPath", "")?;
        text(&mut out, "LaunchOptions", &self.options)?;
        for (key, value) in [
            ("IsHidden", 0),
            ("AllowDesktopConfig", 1),
            ("AllowOverlay", 1),
            ("OpenVR", 0),
            ("Devkit", 0),
        ] {
            number(&mut out, key, value);
        }
        text(&mut out, "DevkitGameID", "")?;
        number(&mut out, "DevkitOverrideAppID", 0);
        number(&mut out, "LastPlayTime", 0);
        text(&mut out, "FlatpakAppID", "")?;
        text(&mut out, "sortas", "")?;
        out.extend(b"\0tags\0");
        text(&mut out, "0", "MiOS")?;
        text(&mut out, "1", &self.platform)?;
        out.extend(b"\x08\x08");
        Ok(out)
    }
}
/// A name as Steam's list shows it: one blank between words.
fn listed_name(name: &[u8]) -> String {
    let name = folded(&String::from_utf8_lossy(name));
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The shortcuts with these after them. What was there stays as it is.
pub fn append(data: &[u8], added: &[Shortcut]) -> Outcome<Vec<u8>> {
    let old = Shortcuts::read(data)?.rows;
    must!(
        (0..old.len()).all(|index| old.contains_key(&index.to_string()))
            && data.ends_with(b"\x08\x08"),
        "non-contiguous Steam shortcuts"
    );
    if added.is_empty() {
        return Ok(data.to_vec());
    }
    let ids: Option<BTreeSet<u64>> = old.values().map(|row| row.number("appid")).collect();
    let mut ids = ids.filter(|ids| ids.len() == old.len());
    let used = ids.as_mut().ok_or("duplicate Steam shortcut IDs")?;
    let mut names = BTreeSet::new();
    for row in old.values() {
        if let Some(name) = row.bytes("appname") {
            names.insert(listed_name(name));
            used.extend(row.bytes("exe").map(|exe| app_id(exe, name)));
        }
    }
    let mut out = data[..data.len() - 2].to_vec();
    for (index, new) in added.iter().enumerate() {
        let name = listed_name(new.name.as_bytes());
        must!(
            !name.is_empty()
                && new.app == app_id(new.exe.as_bytes(), new.name.as_bytes())
                && names.insert(name)
                && used.insert(new.app),
            "unmanaged collision or invalid new shortcut"
        );
        out.extend(new.encode(old.len() + index)?);
    }
    out.extend(b"\x08\x08");
    let now = Shortcuts::read(&out)?.rows;
    let kept = old.iter().all(|(index, row)| now.get(index) == Some(row));
    let fresh = added.iter().enumerate().all(|(index, new)| {
        let row = now.get(&(old.len() + index).to_string());
        row.is_some_and(|row| {
            row.number("appid") == Some(new.app)
                && row.bytes("launchoptions") == Some(new.options.as_bytes())
        })
    });
    must!(
        kept && fresh && now.len() == old.len() + added.len(),
        "invalid Steam enrollment round trip"
    );
    Ok(out)
}

type Edit = (Range<usize>, Vec<u8>);
fn splice(data: &[u8], mut edits: Vec<Edit>) -> Vec<u8> {
    edits.sort_by_key(|edit| edit.0.start);
    let mut out = Vec::new();
    let mut at = 0;
    for (place, new) in edits {
        out.extend(&data[at..place.start]);
        out.extend(new);
        at = place.end;
    }
    out.extend(&data[at..]);
    out
}

/// What the receipt of an account says about one game.
struct Owned<'a> {
    app: u64,
    name: &'a str,
    long: &'a str,
    launch: &'a str,
}
impl<'a> Owned<'a> {
    fn of(item: &'a Json) -> Outcome<Owned<'a>> {
        let app = match need(item, "appid")? {
            Json::Int(app) => u64::try_from(*app)?,
            _ => return Err("absent, ambiguous or changed Steam identity".into()),
        };
        Ok(Owned {
            app,
            name: word(item, "name")?,
            long: word(item, "gameid")?,
            launch: word(item, "launch_sha256")?,
        })
    }
}

/// Refuses when a shortcut of the receipt is no longer the one MiOS made.
pub fn check_owned(data: &[u8], owned: &Json, found: &Catalogue) -> Outcome<()> {
    let old = Shortcuts::read(data)?.rows;
    let by_id: BTreeMap<_, _> = old.values().map(|row| (row.number("appid"), row)).collect();
    let entries = rows(need(owned, "entries")?);
    must!(
        by_id.len() == old.len()
            && !by_id.contains_key(&None)
            && entries.iter().all(|(id, _)| found.contains_key(id)),
        "changed previous ownership"
    );
    for (id, item) in entries {
        let item = Owned::of(item)?;
        let row = by_id.get(&Some(item.app));
        let row = row.ok_or("changed managed launch identity")?;
        let part = |key| row.bytes(key).unwrap_or_default();
        let name = part("appname");
        must!(
            name == item.name.as_bytes()
                && found.get(id).is_some_and(|game| game.title == item.name)
                && item.app == app_id(part("exe"), name)
                && item.long == long_id(item.app).to_string()
                && sha256(part("launchoptions")) == item.launch,
            "changed managed launch identity"
        );
    }
    Ok(())
}

/// Checks the shortcut that lets a person pick how the game runs: our chooser, and both ways ready.
fn check_chooser(
    settings: &Json,
    (id, entry): (&String, &Entry),
    shortcut: &Field,
    library: &Library,
) -> Outcome<()> {
    let policy = Policy::of(settings)?;
    let script = home()?.join(".local/share/mios/mios-retroarch/mios-port-selector/mios-choose.py");
    let name = spoken(&script)?;
    let folder = spoken(script.parent().unwrap_or(&script))?;
    let is = |key: &str, wanted: String| shortcut.bytes(key) == Some(wanted.as_bytes());
    let none = ["shortcutpath", "flatpakappid", "devkit", "devkitgameid"];
    let pin = policy
        .own
        .get("steam_selector_sha256")
        .and_then(Json::as_str);
    let first = policy.port(id).and_then(|port| port.get("disc")) == Some(&Json::Int(1));
    must!(
        first
            && entry.discs.len() == 1
            && SCRIPT.is_match(name)
            && PLAIN_ID.is_match(id)
            && is("startdir", format!("\"{folder}\""))
            && is("launchoptions", format!("-I -B \"{name}\" --game-id {id}"))
            && none
                .iter()
                .all(|key| shortcut.get(key).is_none_or(Field::is_empty))
            && pin.is_some_and(is_sha256)
            && Some(&*sha256(&read(&script)?)) == pin,
        "unapproved Steam chooser"
    );
    let python = Path::new("/usr/bin/python3");
    installed(&python.canonicalize()?)?;
    must!(may(python, libc::X_OK), "Python unavailable");
    let live = choice::records(&policy, library)?;
    let live = catalogue(&Json::parse_unique(std::str::from_utf8(&live)?)?, &policy)?;
    must!(
        live.get(id) == Some(entry),
        "chooser title differs from mounted catalogue"
    );
    let ways = choice::ways(id, entry, &policy, library, 1)?;
    must!(ways.len() == 2, "both enrolled runtimes required");
    Ok(())
}

/// The digest of every command as it was, by its shortcut.
type Commands = Vec<(String, Json)>;

/// The shortcuts with each ROM path on the read-only view, and what was changed. It adds no shortcut and
/// changes no core: the receipt holds the digest of every command as it was.
fn moved(
    found: &Catalogue,
    settings: &Json,
    data: &[u8],
    owned: &Json,
) -> Outcome<(Vec<u8>, Commands)> {
    let library = Library::romm(settings)?;
    let lower = library.lower.as_ref().ok_or("no Vault folder")?;
    let policy = Policy::of(settings)?;
    let entries = need(owned, "entries")?;
    must!(
        policy.launcher == "/usr/bin/retroarch"
            && !found.is_empty()
            && rows(entries).len() == found.len()
            && found.keys().all(|id| entries.get(id).is_some()),
        "expected exact native Steam ownership set"
    );
    let shortcuts = Shortcuts::read(data)?;
    let (mut changes, mut edits, mut seen) = (Vec::new(), Vec::new(), BTreeSet::new());
    for (id, entry) in found {
        let item = Owned::of(need(entries, id)?)?;
        let chooser = policy.port(id).is_some();
        let exe = match chooser {
            true => "\"/usr/bin/python3\"".to_owned(),
            false => format!("\"{}\"", policy.launcher),
        };
        let mut same = shortcuts
            .rows
            .iter()
            .filter(|(_, row)| row.number("appid") == Some(item.app));
        let (Some((index, shortcut)), None) = (same.next(), same.next()) else {
            return Err("absent, ambiguous or changed Steam identity".into());
        };
        must!(
            seen.insert(item.app)
                && item.app == app_id(exe.as_bytes(), item.name.as_bytes())
                && item.long == long_id(item.app).to_string(),
            "absent, ambiguous or changed Steam identity"
        );
        let options = shortcut.bytes("launchoptions").unwrap_or_default();
        must!(
            shortcut.bytes("exe") == Some(exe.as_bytes())
                && shortcut.bytes("appname") == Some(item.name.as_bytes())
                && item.name == entry.title
                && sha256(options) == item.launch,
            "changed Steam shortcut or command"
        );
        let options = std::str::from_utf8(options)?;
        let (disc, tracks, new) = if chooser {
            check_chooser(settings, (id, entry), shortcut, &library)?;
            (1, 0, options.to_owned())
        } else {
            let (disc, path, tracks) = played(options, entry, &library, lower)?;
            let (kept, _) = options
                .trim_end_matches('"')
                .rsplit_once('"')
                .unwrap_or_default();
            let new = format!("{kept}\"{}\"", spoken(&path)?);
            must!(
                !new.contains(['%', '$', '#', ';', '`', '|', '<', '>', '\\'])
                    && !super::has_controls(&new)
                    && new.matches('"').count() == 4,
                "unsafe Steam launch options"
            );
            (disc, tracks, new)
        };
        if new != options {
            let place = shortcuts.options.get(index);
            edits.push((
                place.ok_or("inconsistent launch field")?.clone(),
                new.clone().into_bytes(),
            ));
        }
        changes.push(row(vec![
            ("game_id", text(id)),
            ("appid", Json::Int(i64::try_from(item.app)?)),
            ("disc", Json::Int(disc)),
            ("tracks", Json::Int(i64::try_from(tracks)?)),
            ("launch_options", text(&new)),
            ("launch_sha256", text(&sha256(new.as_bytes()))),
        ]));
    }
    library.recheck()?;
    let changed = i64::try_from(edits.len())?;
    let out = splice(data, edits);
    let plan = vec![
        ("before".to_owned(), text(&sha256(data))),
        ("after".to_owned(), text(&sha256(&out))),
        ("changed".to_owned(), Json::Int(changed)),
        ("entries".to_owned(), Json::List(changes)),
    ];
    Ok((out, plan))
}
/// The disc a RetroArch shortcut starts, its file on the view and the number of its tracks. The person's
/// choice of disc stays.
fn played(
    options: &str,
    entry: &Entry,
    library: &Library,
    lower: &Path,
) -> Outcome<(i64, PathBuf, usize)> {
    let found = NATIVE.captures(options);
    let found = found.ok_or("expected native Steam command")?;
    let (core, rom) = (&found[1], &found[2]);
    let (path, trusted) = (Path::new(core), Path::new(&entry.core));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    must!(
        path.file_name() == trusted.file_name()
            && super::is_canonical(core)
            && !super::climbs(core)
            && CORE_NAME.is_match(&name)
            && (path == trusted || path.starts_with(home()?)),
        "unexpected Steam core"
    );
    let mut same = entry.discs.iter().filter(|(_, disc)| {
        [lower, &library.view]
            .iter()
            .any(|root| root.join(&disc.path).to_str() == Some(rom))
    });
    let (Some((number, disc)), None) = (same.next(), same.next()) else {
        return Err("unrecognized disc or media root".into());
    };
    let (path, tracks) = library.medium(entry, &disc.path)?;
    Ok((*number, path, tracks))
}

/// Steam and the games of this account must not run: they write their files when they end.
pub fn check_idle() -> Outcome<()> {
    must!(
        user() != 0,
        "Steam changes require the ordinary Linux account"
    );
    let games = "steam|steamwebhelper|retroarch|2s2h[.]elf|soh[.]elf";
    must!(
        none_run(&["-u", &user().to_string(), "-x", games])?,
        "Steam and RetroArch must be closed before publication"
    );
    Ok(())
}
pub fn none_run(wanted: &[&str]) -> Outcome<bool> {
    let mut pgrep = Command::new("/usr/bin/pgrep");
    let status = pgrep.args(wanted).stdout(Stdio::null()).status()?;
    Ok(status.code() == Some(1))
}

/// A file only this account can change.
pub fn read(path: &Path) -> Outcome<Vec<u8>> {
    let about = path.symlink_metadata()?;
    must!(
        about.is_file()
            && is_real(path)?
            && about.nlink() == 1
            && about.uid() == user()
            && about.mode() & 0o022 == 0,
        "unsafe account file"
    );
    let mut file = open(path, libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
    must!(
        same_file(&about, &file.metadata()?),
        "account file replaced"
    );
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX + 1)
        .read_to_end(&mut bytes)?;
    must!(
        !bytes.is_empty() && bytes.len() as u64 <= MAX,
        "invalid Steam file size"
    );
    Ok(bytes)
}
pub fn open(path: &Path, flags: i32) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).custom_flags(flags).open(path)
}
/// A folder that is locked until this is dropped.
pub fn locked(folder: &Path) -> Outcome<File> {
    let held = open(folder, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
    held.try_lock()?;
    Ok(held)
}

/// Puts a file in place in one step and on the disk, after a last look at everything it depends on.
pub fn replace(
    path: &Path,
    data: &[u8],
    folder: &File,
    create: bool,
    guard: &mut dyn FnMut() -> Outcome<()>,
    readback: &dyn Fn(&Path) -> Outcome<Vec<u8>>,
) -> Outcome<()> {
    must!(
        !data.is_empty() && data.len() as u64 <= MAX,
        "invalid Steam output size"
    );
    let above = path.parent().ok_or("no folder")?;
    let mut new = tempfile::Builder::new()
        .prefix(".mios-steam-")
        .tempfile_in(above)?;
    new.write_all(data)?;
    if !create {
        let mode = path.symlink_metadata()?.mode() & 0o777;
        new.as_file()
            .set_permissions(Permissions::from_mode(mode))?;
    }
    new.as_file().sync_all()?;
    guard()?;
    match create {
        true => new.persist_noclobber(path)?,
        false => new.persist(path)?,
    };
    folder.sync_all()?;
    must!(readback(path)? == data, "Steam publication readback failed");
    Ok(())
}

/// What a transaction is made of.
pub struct Inputs<'a> {
    pub shortcuts: &'a Path,
    pub receipt: &'a Path,
    pub asked: &'a Asked,
    pub settings: &'a Json,
    /// The settings as text; see [`launch_settings`].
    pub identity: &'a [u8],
    pub found: &'a Catalogue,
    pub records: &'a [u8],
}
/// The shortcuts file and the receipt, in the order they are named on the command line.
type Pair = [Vec<u8>; 2];
impl Inputs<'_> {
    fn files(&self) -> [&Path; 2] {
        [self.shortcuts, self.receipt]
    }
    /// Both files after the move, the plan to show, and the digest that stands for all of it.
    fn plan(&self, [data, receipt]: &Pair) -> Outcome<(Pair, Json, String)> {
        let mut owned = Json::parse_unique(std::str::from_utf8(receipt)?)?;
        let (out, mut plan) = moved(self.found, self.settings, data, &owned)?;
        let mut updated = receipt.clone();
        if out != *data {
            for change in items(plan.last().map(|last| &last.1)) {
                let entry = slot(slot(&mut owned, "entries")?, word(change, "game_id")?)?;
                *slot(entry, "launch_sha256")? = need(change, "launch_sha256")?.clone();
            }
            for (key, value) in &plan[..2] {
                *slot(&mut owned, key)? = value.clone();
            }
            updated = (owned.pretty(2, true, true) + "\n").into_bytes();
        }
        let hashes = [&plan[0].1, &plan[1].1].map(Clone::clone);
        let receipts = [receipt, &updated].map(|bytes| text(&sha256(bytes)));
        for (key, value) in ["ownership_before", "ownership_after"]
            .iter()
            .zip(&receipts)
        {
            plan.push((key.to_string(), value.clone()));
        }
        let context = [
            text(spoken(self.shortcuts)?),
            text(spoken(self.receipt)?),
            text(&sha256(self.identity)),
            text(&sha256(self.records)),
        ];
        let all = Json::List(vec![
            Json::List(context.to_vec()),
            Json::List([hashes, receipts].concat()),
        ]);
        let token = sha256(all.dumps(false, true).as_bytes());
        plan.push(("transaction_sha256".into(), text(&token)));
        Ok(([out, updated], Json::Dict(plan), token))
    }
    /// Turns the commands this transaction changed back to those of the receipt it keeps.
    fn original(&self, data: &[u8], receipt: &[u8], library: &Library) -> Outcome<Vec<u8>> {
        let owned = Json::parse_unique(std::str::from_utf8(receipt)?)?;
        let mut expected = BTreeMap::new();
        for (_, item) in rows(need(&owned, "entries")?) {
            let item = Owned::of(item)?;
            expected.insert(item.app, item.launch.to_owned());
        }
        let shortcuts = Shortcuts::read(data)?;
        let lower = library.lower.as_ref().ok_or("no Vault folder")?;
        let [now, before] = [&library.view, lower].map(|root| format!("\" \"{}/", root.display()));
        let mut edits = Vec::new();
        for (index, row) in &shortcuts.rows {
            let Some(digest) = row.number("appid").and_then(|app| expected.get(&app)) else {
                continue;
            };
            let options = row.bytes("launchoptions").unwrap_or_default();
            if sha256(options) == *digest {
                continue;
            }
            let old = std::str::from_utf8(options)?.replacen(&now, &before, 1);
            let place = shortcuts.options.get(index);
            let (true, Some(place)) = (sha256(old.as_bytes()) == *digest, place) else {
                return Err("Steam command changed since the transaction".into());
            };
            edits.push((place.clone(), old.into_bytes()));
        }
        Ok(splice(data, edits))
    }
    /// Refuses files that are not those of this account.
    fn check_places(&self, library: &Library) -> Outcome<()> {
        let home = home()?;
        let account = account_of(self.shortcuts);
        let place = [
            ".local/share/Steam/userdata",
            account,
            "config/shortcuts.vdf",
        ];
        let kept = home.join(".local/share/mios/mios-retroarch");
        let end = [
            Path::new("mios-steam"),
            Path::new(&binding(account)),
            Path::new("owned.json"),
        ]
        .iter()
        .collect::<PathBuf>();
        must!(
            is_account(account)
                && self.shortcuts == place.iter().fold(home, |path, part| path.join(part))
                && self.receipt.starts_with(kept)
                && self.receipt.ends_with(end)
                && self.asked.records == library.view.join("assets/mios/catalogue.json"),
            "wrong Steam account, receipt or catalogue"
        );
        Ok(())
    }
}
/// The place of `key` in an object, made when it is new.
pub fn slot<'a>(table: &'a mut Json, key: &str) -> Outcome<&'a mut Json> {
    let Json::Dict(rows) = table else {
        return Err(format!("{} is not in an object", said(key)).into());
    };
    let at = rows.iter().position(|row| row.0 == key);
    let at = at.unwrap_or_else(|| {
        rows.push((key.to_owned(), Json::Null));
        rows.len() - 1
    });
    Ok(&mut rows[at].1)
}
/// The account whose `<account>/config/shortcuts.vdf` this is.
pub fn account_of(shortcuts: &Path) -> &str {
    let folder = shortcuts.ancestors().nth(2).and_then(Path::file_name);
    folder.and_then(|name| name.to_str()).unwrap_or_default()
}
pub fn binding(account: &str) -> String {
    format!("mios-{}", &sha256(account.as_bytes())[..16])
}

/// Shows the move, or does or undoes the one that was shown. The receipt is written first and the
/// shortcuts last, so after a break the same digest finishes it or goes back.
pub fn publication(inputs: &Inputs) -> Outcome<Json> {
    let Some((step, token)) = &inputs.asked.step else {
        let pair = [read(inputs.shortcuts)?, read(inputs.receipt)?];
        return Ok(inputs.plan(&pair)?.1);
    };
    must!(is_sha256(token), "supply the preview transaction digest");
    check_idle()?;
    let library = Library::romm(inputs.settings)?;
    inputs.check_places(&library)?;
    let files = inputs.files();
    let mut folders = Vec::new();
    for (path, open) in files.iter().zip([0o022, 0o077]) {
        let folder = path.parent().ok_or("no folder")?;
        let held = locked(folder)?;
        let about = held.metadata()?;
        must!(
            is_real(folder)? && about.uid() == user() && about.mode() & open == 0,
            "unsafe Steam account directory"
        );
        folders.push((folder, held));
    }
    let journal = inputs
        .receipt
        .with_file_name(format!("mios-steam-{token}.json"));
    let mut current: Pair = [read(files[0])?, read(files[1])?];
    let mut kept = journal.exists();
    let back = *step == Step::Rollback;
    must!(kept || !back, "missing rollback receipt");
    let before: Pair = if kept {
        let receipt = read(&journal)?;
        let old = inputs.original(&current[0], &receipt, &library)?;
        [old, receipt]
    } else {
        current.clone()
    };
    let (after, _, known) = inputs.plan(&before)?;
    let half = [before[0].clone(), after[1].clone()];
    must!(
        *token == known && [&before, &half, &after].contains(&&current),
        "stale Steam transaction or ownership"
    );
    let guard = |current: &Pair, kept: bool| -> Outcome<()> {
        let mut same = launch_settings(inputs.asked.ssot.as_deref(), false)?.1 == inputs.identity
            && fs::read(&inputs.asked.records)? == inputs.records
            && (!kept || read(&journal)? == before[1])
            && [read(files[0])?, read(files[1])?] == *current;
        for (folder, held) in &folders {
            same &= same_file(&folder.metadata()?, &held.metadata()?);
        }
        must!(same, "Steam transaction inputs changed");
        library.recheck()?;
        check_idle()
    };
    guard(&current, kept)?;
    if !kept && before[0] != after[0] {
        let mut check = || guard(&current, false);
        replace(&journal, &before[1], &folders[1].1, true, &mut check, &read)?;
        kept = true;
    }
    let goal = if back { &before } else { &after };
    let mut writes = 0;
    for index in if back { [0, 1] } else { [1, 0] } {
        if current[index] == goal[index] {
            continue;
        }
        must!(
            index == 1 || inputs.plan(&before)?.0 == after,
            "Steam media changed before publication"
        );
        let mut check = || guard(&current, kept);
        let folder = &folders[index].1;
        replace(files[index], &goal[index], folder, false, &mut check, &read)?;
        current[index] = goal[index].clone();
        writes += 1;
    }
    guard(&current, kept)?;
    Ok(row(vec![
        ("transaction_sha256", text(token)),
        ("files_updated", Json::Int(writes)),
        ("titles", Json::Int(i64::try_from(inputs.found.len())?)),
        ("rollback", Json::Bool(back)),
        ("vdf_sha256", text(&sha256(&current[0]))),
        ("ownership_sha256", text(&sha256(&current[1]))),
    ]))
}
/// A file of the library that nobody here can change.
pub fn check_vault_file(library: &Library, path: &Path) -> Outcome<()> {
    if library.lower.is_some() {
        return library.same_as_below(path);
    }
    must!(
        is_real(path)?
            && path.starts_with(&library.view)
            && path.is_file()
            && path.metadata()?.dev() == library.view.metadata()?.dev()
            && is_read_only(path)?,
        "untrusted read-only Vault file"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shortcut(name: &str, options: &str) -> Shortcut {
        let exe = "\"/usr/bin/retroarch\"";
        Shortcut {
            app: app_id(exe.as_bytes(), name.as_bytes()),
            name: name.into(),
            exe: exe.into(),
            folder: "\"/usr/bin\"".into(),
            icon: String::new(),
            options: options.into(),
            platform: "PlayStation".into(),
        }
    }
    fn refused(data: &[u8], new: Shortcut, why: &str) {
        let error = append(data, &[new]).err().map(|error| error.to_string());
        assert_eq!(error.as_deref(), Some(why));
    }

    #[test]
    fn a_new_shortcut_comes_after_the_others_and_only_once() {
        let none = b"\0shortcuts\0\x08\x08";
        let first = append(none, &[shortcut("First title", "-L a b")]).unwrap();
        let both = append(&first, &[shortcut("Second title", "-L a c")]).unwrap();
        assert!(both.starts_with(&first[..first.len() - 2]));
        assert_eq!(append(&both, &[]).unwrap(), both);
        let rows = Shortcuts::read(&both).unwrap().rows;
        assert_eq!(rows["1"].bytes("appname"), Some(&b"Second title"[..]));
        let collision = "unmanaged collision or invalid new shortcut";
        refused(&both, shortcut("Second title", "-L a c"), collision);
        refused(&both, shortcut("second  TITLE", "-L a c"), collision);
        let wrong = Shortcut {
            app: 123,
            ..shortcut("Third title", "-L a d")
        };
        refused(&both, wrong, collision);
        let broken = shortcut("Third title", "-L a\0d");
        refused(&both, broken, "invalid shortcut string");
    }
}
