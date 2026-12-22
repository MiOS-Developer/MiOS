// AI-hint: Lists the Windows host's installed apps and games as `name|launch target|category` by reading its drive's files, asking PowerShell only when the Store folder yields nothing.
// AI-related: usr/libexec/mios/mios-win-scan, usr/libexec/mios/mios-apps, usr/libexec/mios/mios-windows, src/mios-rs/mios-runtime/src/shared/mios_oscontrol_client.rs
use crate::{
    shared::mios_oscontrol_client::windows_interop_prefix,
    support::{Json, Outcome},
};
use regex::Regex;
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-win-scan", main)];

type Scan = fn(&str, &mut Found) -> Outcome<()>;

const SCANS: [(&str, Scan); 5] = [
    ("steam", steam),
    ("epic", epic),
    ("gog", gog),
    ("uwp", uwp),
    ("startmenu", start_menu),
];

/// Lines not yet printed; a name keeps its first target, whatever its case.
#[derive(Default)]
struct Found {
    seen: HashSet<String>,
    lines: String,
}

impl Found {
    fn add(&mut self, name: &str, target: &str, category: &str) {
        let (name, target) = (name.trim(), target.trim());
        if name.is_empty() || target.is_empty() || name.contains('|') {
            return;
        }
        if self.seen.insert(name.to_lowercase()) {
            self.lines += &format!("{name}|{target}|{category}\n");
        }
    }
}

fn is_dir(path: &str) -> bool {
    Path::new(path).is_dir()
}

fn names(dir: &str) -> Vec<String> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    entries
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// `glob(dir/<prefix>*<suffix>)`: names only, hidden ones left out.
fn matching(dir: &str, prefix: &str, suffix: &str) -> Vec<String> {
    let mut found = names(dir);
    found.retain(|name| {
        !name.starts_with('.') && name.starts_with(prefix) && name.ends_with(suffix)
    });
    found
}

fn text(path: &str) -> Option<String> {
    Some(String::from_utf8_lossy(&fs::read(path).ok()?).into_owned())
}

/// `C:\Foo\Bar` as this machine mounts it.
fn to_mount(path: &str, root: &str) -> String {
    let (Some(drive), Some(rest)) = (path.chars().next(), path.get(1..)) else {
        return path.into();
    };
    match rest.strip_prefix(":\\").or(rest.strip_prefix(":/")) {
        Some(rest) if drive.is_ascii_alphabetic() => {
            let drive = drive.to_ascii_lowercase().to_string();
            let own = root.trim_end_matches('/').rsplit('/').next() == Some(drive.as_str());
            let base = if own {
                root.into()
            } else {
                format!("/mnt/{drive}")
            };
            format!("{base}/{}", rest.replace('\\', "/"))
        }
        _ => path.into(),
    }
}

/// `/mnt/c/Foo/Bar` as Windows names it; any other path unchanged.
fn to_windows(path: &str) -> String {
    match path
        .strip_prefix("/mnt/")
        .and_then(|rest| rest.split_once('/'))
    {
        Some((drive, rest)) if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() => {
            format!(
                "{}:\\{}",
                drive.to_ascii_uppercase(),
                rest.replace('/', "\\")
            )
        }
        _ => path.into(),
    }
}

fn steam(root: &str, found: &mut Found) -> Outcome<()> {
    let library = Regex::new(r#""path"\s+"([^"]+)""#)?;
    let name = Regex::new(r#""name"\s+"([^"]+)""#)?;
    let id = Regex::new(r#""appid"\s+"([0-9]+)""#)?;
    let mut folders = vec![format!("{root}/Program Files (x86)/Steam/steamapps")];
    let listed = text(&format!("{}/libraryfolders.vdf", folders[0])).unwrap_or_default();
    for path in library.captures_iter(&listed) {
        let folder = to_mount(&path[1].replace(r"\\", r"\"), root) + "/steamapps";
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    for folder in folders {
        for file in matching(&folder, "appmanifest_", ".acf") {
            let Some(manifest) = text(&format!("{folder}/{file}")) else {
                continue;
            };
            if let (Some(name), Some(id)) = (name.captures(&manifest), id.captures(&manifest)) {
                found.add(
                    &name[1],
                    &format!("steam://rungameid/{}", &id[1]),
                    "windows-game",
                );
            }
        }
    }
    Ok(())
}

fn epic(root: &str, found: &mut Found) -> Outcome<()> {
    let dir = format!("{root}/ProgramData/Epic/EpicGamesLauncher/Data/Manifests");
    for file in matching(&dir, "", ".item") {
        let item = text(&format!("{dir}/{file}")).and_then(|text| Json::parse(&text).ok());
        let field = |key| {
            item.as_ref()?
                .get(key)?
                .as_str()
                .filter(|text| !text.is_empty())
        };
        if let (Some(name), Some(app)) = (field("DisplayName"), field("AppName")) {
            let target = format!("com.epicgames.launcher://apps/{app}?action=launch");
            found.add(name, &target, "windows-game");
        }
    }
    Ok(())
}

/// The largest program in each game's folder that is not an installer or helper.
fn gog(root: &str, found: &mut Found) -> Outcome<()> {
    let helper = Regex::new("(?i)unins|redist|setup|crash|launcher")?;
    let games = format!("{root}/Program Files (x86)/GOG Galaxy/Games");
    for game in matching(&games, "", "") {
        let mut best: Option<(u64, String)> = None;
        for file in matching(&format!("{games}/{game}"), "", ".exe") {
            let path = format!("{games}/{game}/{file}");
            let size = fs::metadata(&path).map_or(0, |meta| meta.len());
            if !helper.is_match(&file) && best.as_ref().is_none_or(|best| size > best.0) {
                best = Some((size, path));
            }
        }
        if let Some((_, path)) = best {
            found.add(&game, &to_windows(&path), "windows-game");
        }
    }
    Ok(())
}

/// The first launchable application's id and the package's display name. None when the manifest
/// is not well formed or declares no application, as add-on and framework packages do.
fn manifest(xml: &str) -> Outcome<Option<(String, Option<String>)>> {
    // XML reads every line ending as a newline, and a literal one in an attribute as a space.
    let xml = &xml.replace("\r\n", "\n").replace('\r', "\n");
    let token = Regex::new(
        r#"(?s)<!--.*?-->|<\?.*?\?>|<!\[CDATA\[(?<cdata>.*?)\]\]>|<(?<end>/?)(?<tag>[^\s<>/!?]+)(?<attrs>(?:\s+[^\s=<>/]+\s*=\s*(?:"[^"<]*"|'[^'<]*'))*)\s*(?<empty>/?)>"#,
    )?;
    let attr = Regex::new(r#"([^\s=]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)?;
    let attribute = |attrs: &str, name: &str| {
        let mut all = attr.captures_iter(attrs);
        let row = all.find(|row| &row[1] == name)?;
        row.get(2)
            .or(row.get(3))
            .and_then(|value| unescape(&value.as_str().replace(['\n', '\t'], " ")))
    };
    let own = |text: &String| !text.is_empty() && !text.starts_with("ms-resource");
    let (mut open, mut at) = (Vec::new(), 0);
    let (mut id, mut shown, mut package) = (None, None, None);
    // The open depth of the chosen application, until its visual elements are read.
    let mut inside = None;
    // The text of an open DisplayName, up to its first child.
    let mut label: Option<String> = None;
    for found in token.captures_iter(xml) {
        let all = found.get_match();
        let between = &xml[at..all.start()];
        at = all.end();
        if between.contains('<') {
            return Ok(None);
        }
        let Some(plain) = unescape(between) else {
            return Ok(None);
        };
        if let Some(label) = &mut label {
            *label += &plain;
            *label += found.name("cdata").map_or("", |cdata| cdata.as_str());
        }
        let Some(tag) = found.name("tag").map(|tag| tag.as_str()) else {
            continue;
        };
        if unescape(&found["attrs"]).is_none() {
            return Ok(None);
        }
        let ended = label.take().filter(own);
        package = package.or(ended.map(|text| text.trim().to_owned()));
        if !found["end"].is_empty() {
            if open.pop() != Some(tag) {
                return Ok(None);
            }
            inside = inside.filter(|depth| *depth < open.len());
            continue;
        }
        match tag.rsplit(':').next() {
            Some("Application") if id.is_none() => {
                id = attribute(&found["attrs"], "Id").filter(|id| !id.is_empty());
                inside = id
                    .as_ref()
                    .filter(|_| found["empty"].is_empty())
                    .map(|_| open.len());
            }
            Some("VisualElements") if inside.is_some() => {
                shown = attribute(&found["attrs"], "DisplayName").filter(own);
                inside = None;
            }
            Some("DisplayName") if found["empty"].is_empty() => label = Some(String::new()),
            _ => {}
        }
        if found["empty"].is_empty() {
            open.push(tag);
        }
    }
    if !open.is_empty() || xml[at..].contains('<') {
        return Ok(None);
    }
    Ok(id.map(|id| (id, shown.or(package))))
}

/// XML text with its entities replaced; None for one XML does not define or allow.
fn unescape(text: &str) -> Option<String> {
    let mut parts = text.split('&');
    let mut out = parts.next()?.to_owned();
    for part in parts {
        let (entity, rest) = part.split_once(';')?;
        let plain = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ => char::from_u32(match entity.strip_prefix("#x") {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => entity.strip_prefix('#')?.parse().ok()?,
            })?,
        };
        if matches!(plain, '\0'..='\x08' | '\x0b' | '\x0c' | '\x0e'..='\x1f' | '\u{fffe}' | '\u{ffff}')
        {
            return None;
        }
        out.push(plain);
        out += rest;
    }
    Some(out)
}

/// An app id as a launch target: a path or URI as it is, anything else under the apps folder.
fn app_target(id: &str) -> Outcome<String> {
    let launchable = Regex::new(r"^(?:[A-Za-z]:[\\/]|[A-Za-z][A-Za-z0-9+.-]*:)")?;
    Ok(if launchable.is_match(id) {
        id.into()
    } else {
        format!("shell:AppsFolder\\{id}")
    })
}

fn uwp(root: &str, found: &mut Found) -> Outcome<()> {
    let skipped = Regex::new(
        r"(?i)\.DLC|GameStub|LaunchTracker|VCLibs|\.NET|Framework|Runtime|Redist|WebView",
    )?;
    let package = Regex::new(r"^(.+?)_[0-9][^_]*_[^_]+__([a-z0-9]+)$")?;
    let words = Regex::new("([a-z])([A-Z])")?;
    let store = format!("{root}/Program Files/WindowsApps");
    let mut any = false;
    for folder in names(&store) {
        let Some(package) = package
            .captures(&folder)
            .filter(|_| !skipped.is_match(&folder))
        else {
            continue;
        };
        let Ok(xml) = fs::read_to_string(format!("{store}/{folder}/AppxManifest.xml")) else {
            continue;
        };
        let Some((app, shown)) = manifest(&xml)? else {
            continue;
        };
        let shown = shown.filter(|name| !name.is_empty()).unwrap_or_else(|| {
            let name = folder.split('_').next().unwrap_or_default();
            let last = name.rsplit('.').next().unwrap_or_default();
            words.replace_all(last, "$1 $2").into_owned()
        });
        let id = format!("{}_{}!{app}", &package[1], &package[2]);
        found.add(&shown, &app_target(&id)?, "windows-app");
        any = true;
    }
    if !any {
        if let Some(argv) = powershell(root) {
            start_apps(&argv, Duration::from_secs(8), found)?;
        }
    }
    Ok(())
}

/// PowerShell, behind the shared resolver's account prefix when this user cannot run it.
fn powershell(root: &str) -> Option<Vec<String>> {
    let named = ["MIOS_WINDOWS_PWSH", "WINDOWS_POWERSHELL"];
    let named = named
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()));
    let configured = || {
        let (config, _) = mios_resolver::resolve_merged_readable(None, false).ok()?;
        let path = config
            .get("paths")?
            .get("powershell_exe")?
            .as_str()?
            .trim()
            .to_owned();
        Some(path).filter(|path| !path.is_empty())
    };
    let program = named.or_else(configured).unwrap_or_else(|| {
        format!("{root}/Windows/System32/WindowsPowerShell/v1.0/powershell.exe")
    });
    let path = std::ffi::CString::new(program.as_str()).ok()?;
    // SAFETY: `path` is a NUL-terminated string that outlives both calls.
    let allowed = |mode| unsafe { libc::access(path.as_ptr(), mode) } == 0;
    if allowed(libc::X_OK) {
        return Some(vec![program]);
    }
    if !allowed(libc::R_OK) {
        return None;
    }
    let mut argv = windows_interop_prefix(&program)
        .ok()
        .filter(|prefix| !prefix.is_empty())?;
    argv.push(program);
    Some(argv)
}

/// What a command that succeeds within `limit` prints. `support::run` also waits, without limit,
/// for a child the command leaves behind, as a killed sudo leaves PowerShell.
fn output(program: &str, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    let end = Instant::now() + limit;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut pipe = child.stdout.take()?;
    let (send, printed) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    let bytes = printed.recv_timeout(limit).ok();
    while bytes.is_some() && Instant::now() < end && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = child.kill();
    let status = child.wait().ok()?;
    bytes.filter(|_| status.success())
}

/// Store apps as the Start menu knows them, without the shortcuts WSL itself exported.
fn start_apps(powershell: &[String], limit: Duration, found: &mut Found) -> Outcome<()> {
    let mut argv: Vec<&str> = powershell.iter().map(String::as_str).collect();
    argv.extend([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
    ]);
    argv.extend([
        "-Command",
        "Get-StartApps | Where-Object { $_.Name -and $_.AppID -and ($_.AppID -like '*!*') -and \
         ($_.AppID -notlike '*Microsoft.AutoGenerated.*') } | ForEach-Object { $_.Name + '|' + $_.AppID }",
    ]);
    let Some(listed) = output(argv[0], &argv[1..], limit) else {
        return Ok(());
    };
    for line in String::from_utf8_lossy(&listed).lines() {
        let Some((name, id)) = line.split_once('|') else {
            continue;
        };
        let id = id.trim();
        if id.contains('!') && !id.contains("Microsoft.AutoGenerated.") {
            found.add(name, &app_target(id)?, "windows-app");
        }
    }
    Ok(())
}

/// Whether a shortcut starts a Linux app through WSL, judged by its payload.
fn is_wsl_shortcut(path: &str) -> bool {
    let mut raw = Vec::new();
    if fs::File::open(path)
        .and_then(|file| file.take(8192).read_to_end(&mut raw))
        .is_err()
    {
        return false;
    }
    raw.make_ascii_lowercase();
    ["wslg.exe", "\\wsl.exe"].iter().any(|program| {
        let wide: Vec<u8> = program.bytes().flat_map(|byte| [byte, 0]).collect();
        // The last character's high byte may lie past the part that was read.
        [program.as_bytes(), &wide[..wide.len() - 1]]
            .iter()
            .any(|pattern| raw.windows(pattern.len()).any(|part| part == *pattern))
    })
}

fn start_menu(root: &str, found: &mut Found) -> Outcome<()> {
    let extra = Regex::new("(?i)uninstall|readme|setup|website|help|documentation|license|update")?;
    let mut users = names(&format!("{root}/Users"));
    users.sort();
    if let Ok(preferred) = std::env::var("MIOS_WIN_USER") {
        users.retain(|user| *user != preferred);
        users.insert(0, preferred);
    }
    let menu = "Microsoft/Windows/Start Menu/Programs";
    // Popped from the end: the shared menu, then each user's.
    let mut folders: Vec<_> = users
        .iter()
        .rev()
        .filter(|user| !user.is_empty())
        .map(|user| format!("{root}/Users/{user}/AppData/Roaming/{menu}"))
        .collect();
    folders.push(format!("{root}/ProgramData/{menu}"));
    while let Some(folder) = folders.pop() {
        let entries = matching(&folder, "", "");
        for file in &entries {
            let path = format!("{folder}/{file}");
            if let Some(name) = file.strip_suffix(".lnk") {
                if !extra.is_match(name) && !is_wsl_shortcut(&path) {
                    found.add(name, &to_windows(&path), "windows-gui");
                }
            }
        }
        let below = entries.iter().rev().map(|name| format!("{folder}/{name}"));
        folders.extend(below.filter(|path| is_dir(path)));
    }
    Ok(())
}

/// Each source is written as it ends, so a caller that stops a slow scan keeps the earlier ones.
fn scan(root: &str, out: &mut dyn Write) -> std::io::Result<()> {
    let mut found = Found::default();
    for (name, source) in SCANS {
        if let Err(error) = source(root, &mut found) {
            eprintln!("mios-win-scan: {name} failed: {error}");
        }
        out.write_all(std::mem::take(&mut found.lines).as_bytes())?;
        out.flush()?;
    }
    Ok(())
}

fn main(_: &[String]) -> i32 {
    let named = std::env::var("MIOS_WIN_C").unwrap_or_default();
    let mut roots = [named.as_str(), "/mnt/c", "/c"].into_iter();
    let Some(root) = roots.find(|root| !root.is_empty() && is_dir(&format!("{root}/Windows")))
    else {
        return 0;
    };
    match scan(root, &mut std::io::stdout()) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("mios-win-scan: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, path: &str, bytes: impl AsRef<[u8]>) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    /// The expected rows are the Python tool's for the same tree.
    #[test]
    fn every_source_is_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("c");
        let steam = "Program Files (x86)/Steam/steamapps";
        put(
            &root,
            &format!("{steam}/libraryfolders.vdf"),
            r#""path" "C:\\Games\\Lib""#,
        );
        put(
            &root,
            &format!("{steam}/appmanifest_1.acf"),
            "\"appid\" \"28\"\n\"name\"\t\"Drive\"",
        );
        put(
            &root,
            &format!("{steam}/appmanifest_2.acf"),
            r#""appid" "2" "name" "Bad|Pipe""#,
        );
        put(
            &root,
            "Games/Lib/steamapps/appmanifest_4.acf",
            r#""appid" "4" "name" "Lib Game""#,
        );
        let epic = "ProgramData/Epic/EpicGamesLauncher/Data/Manifests";
        put(
            &root,
            &format!("{epic}/a.item"),
            r#"{"DisplayName":"Epic","AppName":"Fortune"}"#,
        );
        put(&root, &format!("{epic}/b.item"), "{bad");
        let gog = "Program Files (x86)/GOG Galaxy/Games";
        put(&root, &format!("{gog}/Witcher/w.exe"), "xx");
        put(&root, &format!("{gog}/Witcher/small.exe"), "x");
        put(&root, &format!("{gog}/Witcher/unins000.exe"), "xxx");
        let app = "Program Files/WindowsApps/Vendor.CamelCase_1.0_x64__abc/AppxManifest.xml";
        put(&root, app, r#"<P><Application Id="App"/></P>"#);
        let menu = "Microsoft/Windows/Start Menu/Programs";
        put(&root, &format!("ProgramData/{menu}/Sub/Tool.lnk"), "");
        put(&root, &format!("ProgramData/{menu}/DRIVE.lnk"), "");
        put(&root, &format!("ProgramData/{menu}/Uninstall Tool.lnk"), "");
        let wide: Vec<u8> = r"C:\WSLG.exe".bytes().flat_map(|b| [b, 0]).collect();
        put(&root, &format!("ProgramData/{menu}/Linux.lnk"), wide);
        put(
            &root,
            &format!("Users/al/AppData/Roaming/{menu}/Mine.lnk"),
            "",
        );
        let root = root.to_str().unwrap();
        let mut out = Vec::new();
        scan(root, &mut out).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap().lines().collect::<Vec<_>>(),
            [
                "Drive|steam://rungameid/28|windows-game",
                "Lib Game|steam://rungameid/4|windows-game",
                "Epic|com.epicgames.launcher://apps/Fortune?action=launch|windows-game",
                &format!("Witcher|{root}/{gog}/Witcher/w.exe|windows-game"),
                r"Camel Case|shell:AppsFolder\Vendor.CamelCase_abc!App|windows-app",
                &format!("Tool|{root}/ProgramData/{menu}/Sub/Tool.lnk|windows-gui"),
                &format!("Mine|{root}/Users/al/AppData/Roaming/{menu}/Mine.lnk|windows-gui"),
            ]
        );
    }

    #[test]
    fn manifests_give_the_first_application_or_nothing() {
        let read = |xml: &str| manifest(xml).unwrap();
        let named = |id: &str, name: &str| Some((id.to_owned(), Some(name.to_owned())));
        assert_eq!(
            read(
                r#"<?xml version="1.0"?><!-- <Application Id="No"/> --><P><DisplayName>Pkg</DisplayName>
                <Application Id='App' Executable="a>b"><u:VisualElements
                DisplayName = "Studio &amp; Co &#233;"/></Application>
                <Application Id="Two"><u:VisualElements DisplayName="Second"/></Application></P>"#
            ),
            named("App", "Studio & Co é")
        );
        assert_eq!(
            read(
                r#"<P><DisplayName>ms-resource:a</DisplayName><DisplayName>Real <!-- c -->&lt;Name</DisplayName>
                <Application Id="App"><u:VisualElements DisplayName="ms-resource:x"/></Application>
                <Application Id="Two"><u:VisualElements DisplayName="Second"/></Application></P>"#
            ),
            named("App", "Real <Name")
        );
        assert_eq!(
            read("<P><Application Id='App'><V DisplayName='x'/><VisualElements DisplayName='A\r\n\tB'/></Application></P>"),
            named("App", "A  B")
        );
        assert_eq!(read("<P><DisplayName>Library</DisplayName></P>"), None);
        for broken in [
            r#"<P><Application Id="App">"#,
            r#"<P><Application Id="App"/></Q>"#,
            r#"<P><Application Id="App"/></P"#,
            r#"<P><Application Id="App"/><DisplayName>a &b</DisplayName></P>"#,
            r#"<P><Application Id="App"/><DisplayName>a&#0;b</DisplayName></P>"#,
            r#"<P x="&no;"><Application Id="App"/></P>"#,
        ] {
            assert_eq!(read(broken), None, "{broken}");
        }
    }

    #[test]
    fn start_apps_keep_paths_and_uris_and_drop_wsl_exports() {
        let listed = |status: i32| {
            let script = format!(
                r"printf '%s\r\n' 'Contoso|Contoso.Studio_abc!App' 'Bare|C:\x.exe' \
                'Auto|Microsoft.AutoGenerated.{{1}}!x' 'Proto|proto://l/42!x' \
                'Drive|C:\Tools\d!1.exe' none; exit {status}"
            );
            let mut found = Found::default();
            start_apps(
                &["sh".into(), "-c".into(), script],
                Duration::from_secs(8),
                &mut found,
            )
            .unwrap();
            found.lines
        };
        assert_eq!(
            listed(0).lines().collect::<Vec<_>>(),
            [
                r"Contoso|shell:AppsFolder\Contoso.Studio_abc!App|windows-app",
                "Proto|proto://l/42!x|windows-app",
                r"Drive|C:\Tools\d!1.exe|windows-app",
            ]
        );
        assert_eq!(listed(1), "");
    }

    #[test]
    fn a_child_left_holding_the_output_does_not_delay_the_scan() {
        let began = Instant::now();
        let limit = Duration::from_millis(300);
        assert_eq!(output("sh", &["-c", "sleep 5 & wait"], limit), None);
        assert_eq!(output("sh", &["-c", "exec >&-; sleep 5"], limit), None);
        assert!(began.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn drive_paths_translate_both_ways() {
        assert_eq!(to_mount(r"C:\Games\A", "/x/c"), "/x/c/Games/A");
        assert_eq!(to_mount("D:/Games", "/mnt/c"), "/mnt/d/Games");
        assert_eq!(to_mount("relative", "/mnt/c"), "relative");
        assert_eq!(to_windows("/mnt/c/Foo/B r.lnk"), r"C:\Foo\B r.lnk");
        assert_eq!(to_windows("/srv/c/Foo"), "/srv/c/Foo");
    }

    #[test]
    fn from_test_owui_live_tools() {
        let mut found = Found::default();
        let script = r"printf '%s\n' 'Auto|Microsoft.AutoGenerated.{1}' 'Scheme|scheme:action!1' \
            'Prefixed|shell:AppsFolder\Vendor.One_abc!App' 'Fab|Fab.Player_xyz!Fab.Main'";
        let command = ["sh", "-c", script].map(str::to_owned);
        start_apps(&command, Duration::from_secs(8), &mut found).unwrap();
        assert_eq!(
            found.lines.lines().collect::<Vec<_>>(),
            [
                "Scheme|scheme:action!1|windows-app",
                r"Prefixed|shell:AppsFolder\Vendor.One_abc!App|windows-app",
                r"Fab|shell:AppsFolder\Fab.Player_xyz!Fab.Main|windows-app",
            ]
        );
        // Every person's Start menu is read, not only the first.
        let dir = tempfile::tempdir().unwrap();
        let menu = "AppData/Roaming/Microsoft/Windows/Start Menu/Programs";
        for (person, app) in [("alice", "Native"), ("bob", "Second")] {
            put(
                dir.path(),
                &format!("Users/{person}/{menu}/{app}.lnk"),
                "LNK",
            );
        }
        let mut out = Vec::new();
        scan(dir.path().to_str().unwrap(), &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Native|") && out.contains("Second|"), "{out}");
    }
}
