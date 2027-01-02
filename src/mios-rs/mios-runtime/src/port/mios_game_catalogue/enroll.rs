// AI-hint: Gives a Steam account the games of the library it does not have yet, on Linux and on Windows from its MiOS distribution: shortcut, artwork and receipt in one transaction that leaves a way back.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_game_catalogue/steam.rs, usr/share/mios/mios.toml [gaming.catalogue]
//! Only an account the settings turn on gets games, and only on platforms they turn on.
use super::{
    catalogue, game_id, has_controls, is_distribution, is_true, items, launch_settings,
    media::{
        home, installed, is_mounted, is_read_only, is_real, network_library, pinned, private_core,
        same_file, sha256, user, Library,
    },
    must, need, pattern, relative, row, rows, spoken, steam, text, word, Asked, Entry, Policy,
    DATABASE, RESERVED,
};
use crate::support::{run, Json, Outcome};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, DirBuilder, File},
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path, PathBuf},
    time::Duration,
};

const CATALOGUE: &str = "assets/mios/catalogue.json";
const WRAPPER: &str = "/usr/libexec/mios/mios-game-catalogue";
const POWERSHELL: &str = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
pattern!(SID, r"\AS-1-5-21-([0-9]+-){3}[0-9]+\z");

/// One Steam account as the settings declare it.
struct Account<'a> {
    name: &'a str,
    windows: bool,
    policy: &'a Policy,
    /// `[gaming.catalogue.steam_enrollment.<target>]`
    profile: &'a Json,
    own: &'a Json,
    library: Library<'a>,
    steam: PathBuf,
}
impl<'a> Account<'a> {
    fn open(
        settings: &'a Json,
        policy: &'a Policy,
        windows: bool,
        name: &'a str,
    ) -> Outcome<Account<'a>> {
        let all = need(&policy.own, "steam_enrollment")?;
        let profile = need(all, if windows { "windows" } else { "linux" })?;
        must!(
            is_true(profile, "enabled") && steam::is_account(name),
            "automatic Steam enrollment/account is not enabled"
        );
        let accounts = need(profile, "accounts")?;
        let own = need(accounts, name)?;
        for key in [
            "ownership_receipt",
            "retroarch_config",
            "standalone_save_root",
        ] {
            let places = rows(accounts).iter().filter_map(|one| one.1.get(key));
            let places: Vec<&Path> = places
                .map(|at| Path::new(at.as_str().unwrap_or("")))
                .collect();
            let distinct: HashSet<&&Path> = places.iter().collect();
            must!(
                distinct.len() == places.len() && places.iter().all(|at| at.is_absolute()),
                "duplicate or nonabsolute account storage"
            );
            let inside = |at: &&Path| places.iter().any(|up| up != at && at.starts_with(up));
            must!(
                key != "standalone_save_root" || !places.iter().any(inside),
                "overlapping standalone account state"
            );
        }
        let (library, steam) = if windows {
            let backend = word(profile, "storage_backend")?;
            let root = network_library(policy, backend, None)?;
            must!(
                is_mounted(&root) && is_read_only(&root)?,
                "Windows enrollment requires the read-only Vault mount"
            );
            let distribution = word(profile, "wsl_distribution")?;
            must!(
                is_distribution(distribution)
                    && std::env::var("WSL_DISTRO_NAME").is_ok_and(|here| here == distribution),
                "invalid local WSL distribution"
            );
            let steam = PathBuf::from(word(profile, "steam_root")?);
            must!(
                steam.starts_with("/mnt"),
                "Windows Steam must use a local mounted drive"
            );
            (Library::open(settings, policy, backend, None)?, steam)
        } else {
            (Library::romm(settings)?, home()?.join(".local/share/Steam"))
        };
        Ok(Account {
            name,
            windows,
            policy,
            profile,
            own,
            library,
            steam,
        })
    }
    /// The path as Steam there reads it.
    fn native(&self, path: &Path) -> Outcome<String> {
        if !self.windows {
            return Ok(spoken(path)?.to_owned());
        }
        let parts: Option<Vec<&str>> = path
            .components()
            .filter(|part| *part != Component::RootDir)
            .map(|part| part.as_os_str().to_str())
            .collect();
        let parts = parts.ok_or("invalid Windows filename")?;
        let shared = path.starts_with(&self.library.view);
        let (top, rest) = match parts[..] {
            _ if shared => {
                let distribution = word(self.profile, "wsl_distribution")?;
                (format!("\\\\wsl.localhost\\{distribution}"), &parts[..])
            }
            ["mnt", drive, _, ..]
                if drive.len() == 1 && drive.bytes().all(|b| b.is_ascii_lowercase()) =>
            {
                (format!("{}:", drive.to_uppercase()), &parts[2..])
            }
            _ => return Err("not a native Windows drive path".into()),
        };
        let odd = |part: &&str| {
            part.contains([':', '\\', '*', '?', '"', '<', '>', '|'])
                || part.chars().any(|c| c < ' ')
                || part.ends_with([' ', '.'])
                || RESERVED.is_match(part)
        };
        must!(!rest.iter().any(odd), "invalid Windows filename");
        Ok(format!("{top}\\{}", rest.join("\\")))
    }
    /// Refuses a file or folder that others on this Windows can change. The modes of Linux say nothing there.
    fn check_windows_rights(&self, path: &Path) -> Outcome<()> {
        must!(is_real(path)?, "aliased Windows path");
        let sid = word(self.own, "windows_user_sid")?;
        must!(SID.is_match(sid), "invalid Windows account SID");
        let script = include_str!("owner.ps1")
            .lines()
            .filter(|line| !line.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n")
            .replace("__SID__", sid)
            .replace("__PATH__", &self.native(path)?.replace('\'', "''"));
        must!(powershell(&script)? == "OK", "Windows account ACL refused");
        Ok(())
    }
    fn read(&self, path: &Path) -> Outcome<Vec<u8>> {
        if !self.windows {
            return steam::read(path);
        }
        let about = path.symlink_metadata()?;
        self.check_windows_rights(path)?;
        must!(
            about.is_file() && about.nlink() == 1 && (1..=steam::MAX).contains(&about.size()),
            "unsafe Windows account file"
        );
        let mut file = steam::open(path, libc::O_NOFOLLOW | libc::O_NONBLOCK)?;
        must!(
            same_file(&about, &file.metadata()?),
            "Windows file replaced"
        );
        let mut bytes = Vec::new();
        file.by_ref().take(steam::MAX + 1).read_to_end(&mut bytes)?;
        must!(bytes.len() as u64 == about.size(), "Windows input changed");
        Ok(bytes)
    }
    fn check_idle(&self) -> Outcome<()> {
        if self.windows {
            let script = "$ErrorActionPreference='Stop'; if (Get-Process | Where-Object {$_.Name -match \
                '^(steam|steamwebhelper|retroarch|melonDS|pcsx2.*|soh|2ship|dolphin|gameoverlayui)$'}) {exit 5}; 'Idle'";
            must!(
                powershell(script)? == "Idle",
                "Windows emulator/Steam idle check refused"
            );
        }
        steam::check_idle()?;
        let games = "steam|steamwebhelper|retroarch|melonDS.*|pcsx2.*|soh.*|2s2h.*|dolphin-emu|gameoverlayui";
        must!(
            steam::none_run(&["-ix", games])?,
            "Steam and games must be closed before enrollment"
        );
        Ok(())
    }
}
fn powershell(script: &str) -> Outcome<String> {
    let args = [
        POWERSHELL,
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ];
    let done = run(&args, None, Some(Duration::from_secs(15)))?;
    must!(
        done.code == 0 && !done.timed_out,
        "Windows refused with {}",
        done.code
    );
    Ok(String::from_utf8_lossy(&done.stdout).trim().to_owned())
}

/// What an account gets: both files as they will be, and the new pictures by name.
#[derive(PartialEq)]
struct Plan {
    shortcuts: Vec<u8>,
    owned: Json,
    art: BTreeMap<String, Vec<u8>>,
}
impl Account<'_> {
    /// Works out the plan. It writes and starts nothing.
    fn plan(&self, records: &Json, data: &[u8], owned: &Json) -> Outcome<Plan> {
        let found = catalogue(records, self.policy)?;
        steam::check_owned(data, owned, &found)?;
        let frontend = match self.windows {
            true => word(self.profile, "frontend_path")?,
            false => &self.policy.launcher,
        };
        let frontend = Path::new(frontend);
        if !self.windows {
            installed(frontend)?;
        }
        pinned(frontend, word(self.profile, "launcher_sha256")?)?;
        let platforms = need(self.profile, "platforms")?;
        let had = need(owned, "entries")?;
        let mut plan = Plan {
            shortcuts: Vec::new(),
            owned: owned.clone(),
            art: BTreeMap::new(),
        };
        let mut added = Vec::new();
        for (id, game) in found.iter().filter(|(id, _)| had.get(id).is_none()) {
            let options = platforms.get(&game.platform);
            let Some(options) = options.filter(|own| is_true(own, "enabled")) else {
                continue;
            };
            let of = |record: &&Json| {
                let platform = record.get("platform").and_then(Json::as_str);
                let made = platform.map(|name| game_id(name, record.get("serial")));
                matches!(made, Some(Ok(own)) if own == *id)
            };
            let own: Vec<&Json> = items(Some(records)).iter().filter(of).collect();
            let ([record], true) = (
                &own[..],
                game.discs.len() == 1 && self.policy.port(id).is_none(),
            ) else {
                return Err(
                    "multi-disc and native chooser enrollment requires a reviewed adapter".into(),
                );
            };
            let new = self.shortcut(game, record, options, frontend, &mut plan.art)?;
            let entry = row(vec![
                ("appid", Json::Int(i64::try_from(new.app)?)),
                ("name", text(&new.name)),
                ("gameid", text(&steam::long_id(new.app).to_string())),
                ("launch_sha256", text(&sha256(new.options.as_bytes()))),
            ]);
            *steam::slot(steam::slot(&mut plan.owned, "entries")?, id)? = entry;
            added.push(new);
        }
        plan.shortcuts = steam::append(data, &added)?;
        self.recheck()?;
        // Pictures MiOS put there before are never replaced.
        let files = steam::slot(&mut plan.owned, "files")?;
        if *files == Json::Null {
            *files = Json::Dict(Vec::new());
        }
        for (name, image) in &plan.art {
            must!(
                files.get(name).is_none(),
                "new artwork collides with owned grid assets"
            );
            *steam::slot(files, name)? = text(&sha256(image));
        }
        if !added.is_empty() {
            for (key, bytes) in [("before", data), ("after", &plan.shortcuts)] {
                *steam::slot(&mut plan.owned, key)? = text(&sha256(bytes));
            }
        }
        Ok(plan)
    }
    fn recheck(&self) -> Outcome<()> {
        self.library.recheck()?;
        must!(
            self.library.is_same_device()?
                && (!self.windows
                    || is_mounted(&self.library.view) && is_read_only(&self.library.view)?),
            "enrollment mount changed"
        );
        Ok(())
    }
    /// The shortcut of one game. Its checked pictures go to `art`.
    fn shortcut(
        &self,
        game: &Entry,
        record: &Json,
        options: &Json,
        frontend: &Path,
        art: &mut BTreeMap<String, Vec<u8>>,
    ) -> Outcome<steam::Shortcut> {
        let Some(disc) = game.discs.values().next() else {
            return Err("unadmitted media".into());
        };
        let (path, tracks) = self.library.medium(game, &disc.path)?;
        let [media] = items(record.get("media")) else {
            return Err("unadmitted media".into());
        };
        let size = i64::try_from(path.metadata()?.size())?;
        must!(
            tracks == 0
                && media.get("rel_path") == Some(&text(&disc.path))
                && media.get("size") == Some(&Json::Int(size))
                && items(options.get("formats")).contains(&text(&super::ending(&path))),
            "unadmitted media"
        );
        pinned(&path, word(media, "sha256")?)?;
        steam::check_vault_file(&self.library, &path)?;
        let title = &game.title;
        must!(
            !title.chars().any(|c| c < ' ') && !title.contains(['/', '\\', '%', '$', ';', '"']),
            "invalid Steam title"
        );
        let launch = self.launch(game, options, &path)?;
        let exe = format!("\"{}\"", self.native(frontend)?);
        let app = steam::app_id(exe.as_bytes(), title.as_bytes());
        let database = match &*game.platform {
            "nds" => word(options, "database")?,
            platform => word(
                need(need(&self.policy.own, "playlists")?, platform)?,
                "database",
            )?,
        };
        must!(DATABASE.is_match(database), "invalid platform database");
        let set = database.trim_end_matches(".lpl");
        self.pictures(record, app, set, title, art)?;
        let grid = self.grid();
        let folder = self.native(frontend.parent().unwrap_or(frontend))?;
        Ok(steam::Shortcut {
            app,
            name: title.clone(),
            exe,
            folder: format!("\"{folder}\""),
            icon: self.native(&grid.join(format!("{app}p.png")))?,
            options: launch,
            platform: set.rsplit(" - ").next().unwrap_or(set).to_owned(),
        })
    }
    fn grid(&self) -> PathBuf {
        self.steam
            .join("userdata")
            .join(self.name)
            .join("config/grid")
    }
    fn launch(&self, game: &Entry, options: &Json, rom: &Path) -> Outcome<String> {
        let core = Path::new(&game.core);
        let name = core.file_name().unwrap_or_default();
        let core = if self.windows {
            Path::new(word(self.profile, "core_root")?).join(Path::new(name).with_extension("dll"))
        } else if is_true(options, "private_core") {
            private_core(spoken(Path::new(name))?)?
        } else {
            installed(core)?;
            core.to_owned()
        };
        pinned(&core, word(options, "core_sha256")?)?;
        let own = self.own.get("retroarch_config").and_then(Json::as_str);
        let mut config = String::new();
        if let Some(path) = own.map(Path::new) {
            must!(
                is_real(path)? && path.is_file(),
                "unprovisioned RetroArch account"
            );
            if self.windows {
                self.check_windows_rights(path)?;
            } else {
                steam::read(path)?;
            }
            config = format!("--config \"{}\" ", self.native(path)?);
        }
        let (core, rom) = (self.native(&core)?, self.native(rom)?);
        let command = format!("{config}-f -L \"{core}\" \"{rom}\"");
        let quotes = if own.is_some() { 6 } else { 4 };
        must!(
            !has_controls(&command)
                && !command.contains(['%', '$', '#', ';', '`', '|', '<', '>'])
                && command.matches('"').count() == quotes,
            "invalid Steam options"
        );
        if self.windows || !is_true(self.profile, "steam_input_wrapper") {
            return Ok(command);
        }
        must!(
            own.is_none(),
            "Steam input wrapper requires the standard account config"
        );
        // The name is a link to the program all tools are in.
        let program = Path::new(WRAPPER).canonicalize()?;
        installed(&program)?;
        pinned(&program, word(self.profile, "steam_input_wrapper_sha256")?)?;
        Ok(format!(
            "{WRAPPER} --steam-input-launch -- %command% {command}"
        ))
    }
    fn pictures(
        &self,
        record: &Json,
        app: u64,
        set: &str,
        title: &str,
        art: &mut BTreeMap<String, Vec<u8>>,
    ) -> Outcome<()> {
        let assets = record.get("artwork").map_or(&[][..], rows);
        must!(
            assets.iter().any(|(kind, _)| kind == "Boxarts"),
            "unverified artwork"
        );
        for (kind, asset) in assets {
            let place = match &**kind {
                "Titles" => "",
                "Boxarts" => "p",
                "Snaps" => "_hero",
                "Logos" => "_logo",
                _ => return Err("unverified artwork".into()),
            };
            let wanted = format!("assets/retroarch/{set}/Named_{kind}/{title}.png");
            must!(
                word(asset, "rel_path")? == wanted,
                "artwork identity mismatch"
            );
            let path = self.library.view.join(relative(&wanted)?);
            steam::check_vault_file(&self.library, &path)?;
            pinned(&path, word(asset, "sha256")?)?;
            must!(path.metadata()?.size() < steam::MAX, "artwork size");
            let image = fs::read(&path)?;
            must!(
                image.starts_with(b"\x89PNG\r\n\x1a\n")
                    && Some(&*sha256(&image)) == asset.get("sha256").and_then(Json::as_str),
                "invalid artwork"
            );
            must!(
                art.insert(format!("{app}{place}.png"), image).is_none(),
                "artwork collision"
            );
        }
        Ok(())
    }
}

/// A file that is put in place: what is there now, or nothing, and what will be.
struct Job {
    path: PathBuf,
    old: Option<Vec<u8>>,
    new: Vec<u8>,
}

/// Shows what an account would get, or with `--enroll-idle` puts it there.
pub fn publish(
    asked: &Asked,
    [shortcuts, receipt]: [&Path; 2],
    records: &Json,
    settings: &Json,
    identity: &[u8],
    bytes: &[u8],
) -> Outcome<Json> {
    let name = steam::account_of(shortcuts);
    let policy = Policy::of(settings)?;
    let account = Account::open(settings, &policy, asked.windows, name)?;
    let library = &account.library;
    let writer = match account.profile.get("catalogue_source").map(Json::as_str) {
        None | Some(Some("read_only_view")) => false,
        Some(Some("vault_writer")) => true,
        _ => return Err("unsupported catalogue source".into()),
    };
    let metadata = match &library.lower {
        Some(lower) if writer => lower,
        _ => &library.view,
    };
    let check_source = |path: &Path| -> Outcome<()> {
        let real = is_real(path)?;
        let about = path.metadata()?;
        must!(
            path.starts_with(metadata)
                && real
                && about.is_file()
                && about.dev() == metadata.metadata()?.dev()
                && about.nlink() == 1
                && (1..=steam::MAX).contains(&about.size()),
            "invalid authoritative catalogue"
        );
        if *metadata == library.view {
            steam::check_vault_file(library, path)?;
        }
        Ok(())
    };
    check_source(&asked.records)?;
    let folder = account.steam.join("userdata").join(name).join("config");
    must!(
        shortcuts == folder.join("shortcuts.vdf")
            && receipt == Path::new(word(account.own, "ownership_receipt")?)
            && receipt.is_absolute()
            && asked.records == metadata.join(CATALOGUE),
        "wrong Steam account, receipt or catalogue"
    );
    let title = receipt.file_name().unwrap_or_default();
    let bound = Path::new("mios-steam").join(steam::binding(name));
    must!(
        asked.windows
            || receipt.starts_with(home()?.join(".local/share/mios/mios-retroarch"))
                && receipt
                    .parent()
                    .is_some_and(|folder| folder.ends_with(bound))
                && (title == "owned.json" || title == "mios-enrolled.json"),
        "wrong Linux receipt binding"
    );
    let check_baseline = || -> Outcome<Option<PathBuf>> {
        if title != "mios-enrolled.json" {
            return Ok(None);
        }
        let baseline = receipt.with_file_name("owned.json");
        pinned(&baseline, word(account.own, "legacy_baseline_sha256")?)?;
        Ok(Some(baseline))
    };
    let baseline = check_baseline()?;
    let mut sources = BTreeMap::from([(asked.records.clone(), bytes.to_vec())]);
    let mut all = items(Some(records)).to_vec();
    for path in items(account.profile.get("supplemental_catalogues")) {
        let path = path.as_str().ok_or("unsupported supplemental catalogue")?;
        let path = metadata.join(relative(path)?);
        check_source(&path)?;
        let payload = fs::read(&path)?;
        let extra = Json::parse_unique(std::str::from_utf8(&payload)?)?;
        must!(
            sources.insert(path, payload).is_none(),
            "duplicate supplemental catalogue"
        );
        // One handheld platform in each.
        let rows = items(Some(&extra));
        let platform = rows.first().and_then(|first| first.get("platform"));
        must!(
            matches!(platform.and_then(Json::as_str), Some("nds" | "3ds"))
                && rows.iter().all(|one| one.get("platform") == platform),
            "unsupported supplemental catalogue"
        );
        all.extend(rows.iter().cloned());
    }
    let records = Json::List(all);

    let mut folders: Vec<(PathBuf, File)> = Vec::new();
    let grid = folder.join("grid");
    let kept = receipt.parent().ok_or("no folder")?;
    for (folder, open) in [(&*folder, 0o022), (kept, 0o077), (&*grid, 0o022)] {
        let held = steam::locked(folder)?;
        if asked.windows {
            account.check_windows_rights(folder)?;
        } else {
            let about = held.metadata()?;
            must!(
                is_real(folder)? && about.uid() == user() && about.mode() & open == 0,
                "untrusted enrollment directory"
            );
        }
        folders.push((folder.to_owned(), held));
    }
    let (original, had) = (account.read(shortcuts)?, account.read(receipt)?);
    let owned = Json::parse_unique(std::str::from_utf8(&had)?)?;
    let entries = need(&owned, "entries")?;
    if let Some(baseline) = &baseline {
        let prior = Json::parse_unique(std::str::from_utf8(&account.read(baseline)?)?)?;
        let same = |(id, item): &(String, Json)| {
            let now = entries.get(id);
            let of =
                |key| item.get(key).is_some() && now.and_then(|now| now.get(key)) == item.get(key);
            ["appid", "gameid", "name"].into_iter().all(of)
        };
        must!(
            rows(need(&prior, "entries")?).iter().all(same),
            "legacy enrollment receipt does not preserve original IDs"
        );
    }
    let count =
        |table: &Json| -> Outcome<i64> { Ok(i64::try_from(rows(need(table, "entries")?).len())?) };
    let plan = account.plan(&records, &original, &owned)?;
    let before = count(&owned)?;
    if plan.shortcuts == original {
        return Ok(row(vec![
            ("titles", Json::Int(before)),
            ("enrolled", Json::Int(0)),
            ("files_updated", Json::Int(0)),
        ]));
    }
    let mut jobs = pictures(&grid, &plan)?;
    jobs.push(Job {
        path: receipt.to_owned(),
        old: Some(had),
        new: (plan.owned.pretty(2, true, false) + "\n").into_bytes(),
    });
    jobs.push(Job {
        path: shortcuts.to_owned(),
        old: Some(original.clone()),
        new: plan.shortcuts.clone(),
    });
    let info = transaction(identity, &sources, &jobs)?;
    let token = sha256(info.dumps(true, true).as_bytes());
    let titles = count(&plan.owned)?;
    let said = |files: usize| -> Outcome<Json> {
        Ok(row(vec![
            ("titles", Json::Int(titles)),
            ("enrolled", Json::Int(titles - before)),
            ("transaction_sha256", text(&token)),
            ("files_updated", Json::Int(i64::try_from(files)?)),
        ]))
    };
    if !asked.enroll {
        return said(0);
    }
    account.check_idle()?;
    // Nothing may have changed but what this has already put there: the first `done` jobs.
    let guard = |done: usize| -> Outcome<()> {
        account.check_idle()?;
        account.recheck()?;
        sources.keys().try_for_each(|path| check_source(path))?;
        check_baseline()?;
        let mut same = launch_settings(asked.ssot.as_deref(), false)?.1 == identity;
        for (path, bytes) in &sources {
            same &= fs::read(path)? == *bytes;
        }
        for (path, held) in &folders {
            same &= same_file(&path.metadata()?, &held.metadata()?);
        }
        for (index, job) in jobs.iter().enumerate() {
            let now = match job.path.symlink_metadata() {
                Ok(_) => Some(account.read(&job.path)?),
                Err(_) => None,
            };
            let wanted = if index < done {
                Some(&job.new)
            } else {
                job.old.as_ref()
            };
            same &= now.as_ref() == wanted;
        }
        must!(same, "enrollment inputs changed");
        Ok(())
    };
    guard(0)?;
    must!(
        account.plan(&records, &original, &owned)? == plan,
        "enrollment media changed"
    );
    guard(0)?;
    let read = |path: &Path| account.read(path);
    // What was there, for the way back. One that is only half there stays and is never written over.
    let journal = receipt.with_file_name(format!("steam-enrollment-{token}"));
    DirBuilder::new().mode(0o700).create(&journal)?;
    let held = steam::open(&journal, libc::O_DIRECTORY | libc::O_NOFOLLOW)?;
    let note = |name: &str, bytes: &[u8], done: usize| {
        let path = journal.join(name);
        steam::replace(&path, bytes, &held, true, &mut || guard(done), &read)
    };
    for (index, job) in jobs.iter().enumerate() {
        if let Some(old) = &job.old {
            note(&index.to_string(), old, 0)?;
        }
    }
    note("plan.json", info.pretty(2, false, true).as_bytes(), 0)?;
    let held = |path: &Path| -> Outcome<&File> {
        let folder = folders.iter().find(|row| Some(&*row.0) == path.parent());
        Ok(&folder.ok_or("no folder")?.1)
    };
    let mut done = 0;
    let put = |done: &mut usize| -> Outcome<()> {
        for job in &jobs {
            let (now, new) = (*done, job.old.is_none());
            steam::replace(
                &job.path,
                &job.new,
                held(&job.path)?,
                new,
                &mut || guard(now),
                &read,
            )?;
            *done += 1;
        }
        guard(*done)?;
        note("verified", b"verified\n", *done)
    };
    if let Err(why) = put(&mut done) {
        // Back from the last one on. When somebody else changed something or Steam runs again, this
        // stops and the journal stays.
        for job in jobs[..done].iter().rev() {
            guard(done)?;
            let now = done;
            match &job.old {
                None => {
                    fs::remove_file(&job.path)?;
                    held(&job.path)?.sync_all()?;
                }
                Some(old) => steam::replace(
                    &job.path,
                    old,
                    held(&job.path)?,
                    false,
                    &mut || guard(now),
                    &read,
                )?,
            }
            done -= 1;
        }
        return Err(why);
    }
    said(jobs.len())
}

/// The new pictures, unless Steam already has one for that game under any of its numbers.
fn pictures(grid: &Path, plan: &Plan) -> Outcome<Vec<Job>> {
    let mut there = Vec::new();
    for file in fs::read_dir(grid)? {
        there.push(file?.file_name().to_string_lossy().to_lowercase());
    }
    let mut jobs = Vec::new();
    for (name, image) in &plan.art {
        let app = name.split(|c: char| !c.is_ascii_digit()).next();
        let app: u64 = app.unwrap_or_default().parse()?;
        let signed = i64::try_from(app)? - (1 << 32);
        let aliases = [
            app.to_string(),
            signed.to_string(),
            steam::long_id(app).to_string(),
        ];
        let taken = |file: &String| {
            let mut rest = aliases
                .iter()
                .filter_map(|alias| file.strip_prefix(&**alias));
            rest.any(|rest| !rest.starts_with(|c: char| c.is_ascii_digit()))
        };
        must!(!there.iter().any(taken), "existing artwork collision");
        jobs.push(Job {
            path: grid.join(name),
            old: None,
            new: image.clone(),
        });
    }
    Ok(jobs)
}
/// Everything the transaction depends on, by digest.
fn transaction(
    identity: &[u8],
    sources: &BTreeMap<PathBuf, Vec<u8>>,
    jobs: &[Job],
) -> Outcome<Json> {
    let mut read = Vec::new();
    for (path, bytes) in sources {
        read.push((spoken(path)?.to_owned(), text(&sha256(bytes))));
    }
    let mut files = Vec::new();
    for job in jobs {
        files.push(Json::List(vec![
            text(spoken(&job.path)?),
            job.old
                .as_ref()
                .map_or(Json::Null, |old| text(&sha256(old))),
            text(&sha256(&job.new)),
        ]));
    }
    Ok(row(vec![
        ("ssot", text(&sha256(identity))),
        ("catalogue", Json::Dict(read)),
        ("files", Json::List(files)),
    ]))
}
