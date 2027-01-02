// AI-hint: Prints the installed XDG desktop entries with what the MiOS image and mios.toml ship among them, or records the image's bundle receipt.
use crate::support::{quiet_pipe, Outcome};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    env, fs,
    io::{ErrorKind, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const TOOLS: &[crate::Tool] = &[("mios-dock-app-inventory", main)];

const USAGE: &str = "usage: mios-dock-app-inventory [-h] [--source-root SOURCE_ROOT] [--source-receipt] [--capture-bundle] [--receipt RECEIPT] [--config CONFIG]";
/// Where the image's own entries live, under the root directory.
const SYSTEM: [&str; 2] = ["usr/share", "usr/local/share"];

type Names = BTreeSet<String>;
type Entry = HashMap<String, String>;
/// Runs `rpm` with these arguments: its output, or None without a readable package database.
type Rpm<'a> = &'a dyn Fn(&[&str]) -> Option<String>;

fn rpm(args: &[&str]) -> Option<String> {
    let mut command = Command::new("rpm");
    command.args(args).env("LC_ALL", "C").stdin(Stdio::null());
    let done = command
        .output()
        .ok()
        .filter(|done| done.status.code().is_some())?;
    // The exit status only counts the files no package owns; a file that has just gone is no database error.
    let failed = String::from_utf8_lossy(&done.stderr)
        .lines()
        .any(|line| line.starts_with("error:") && !line.starts_with("error: file "));
    (!failed).then(|| String::from_utf8_lossy(&done.stdout).into_owned())
}

/// The packages that list each of these files.
fn owners(paths: &[&Path], rpm: Rpm) -> Option<HashMap<PathBuf, Names>> {
    let mut args = vec!["-qf", "--qf", "[%{=NAME}\\t%{FILENAMES}\\n]"];
    args.extend(paths.iter().filter_map(|path| path.to_str()));
    let wanted: HashSet<_> = paths.iter().copied().collect();
    let mut found: HashMap<PathBuf, Names> = HashMap::new();
    for (name, file) in rpm(&args)?.lines().filter_map(|l| l.split_once('\t')) {
        if wanted.contains(Path::new(file)) {
            found.entry(file.into()).or_default().insert(name.into());
        }
    }
    Some(found)
}

/// The dependency graph of the installed packages.
#[derive(Default)]
struct Graph<'a> {
    provides: HashMap<&'a str, BTreeSet<&'a str>>,
    providers: HashMap<&'a str, BTreeSet<&'a str>>,
    /// Per capability, the packages that require it and those that recommend it.
    wanted_by: HashMap<&'a str, [Vec<&'a str>; 2]>,
}

const GRAPH_FORMAT: &str = "[P\\t%{=NAME}\\t%{PROVIDENAME}\\n]\\n[%{REQUIREFLAGS}\\t%{=NAME}\\t%{REQUIRENAME}\\n]\\n[W\\t%{=NAME}\\t%{RECOMMENDNAME}\\n]\\n";
/// Requirements of install scriptlets only, which rpm's own reverse index leaves out too: pre, post, pretrans,
/// posttrans, rpmlib and keyring, unless an uninstall scriptlet (preun, postun, preuntrans, postuntrans) needs them.
const INSTALL_ONLY: u32 = 1 << 5 | 1 << 7 | 1 << 9 | 1 << 10 | 1 << 24 | 1 << 26;
const ERASE_ONLY: u32 = 1 << 11 | 1 << 12 | 1 << 20 | 1 << 21;

/// The names rpm's reverse index holds for a rich dependency such as `(a if b else c)`: all but those that are
/// only a condition. With an `else` the condition counts as well.
fn rich_names(mut text: &str) -> Vec<&str> {
    let (mut found, mut outer) = (Vec::new(), Vec::new());
    // Whether names here are a condition, where that condition began, and whether a name comes next.
    let (mut negated, mut condition, mut operand) = (false, 0, true);
    loop {
        text = text.trim_start();
        if let Some(rest) = text.strip_prefix('(') {
            outer.push((negated, condition));
            (text, operand) = (rest, true);
            continue;
        }
        if let Some(rest) = text.strip_prefix(')') {
            (negated, condition) = outer.pop().unwrap_or_default();
            (text, operand) = (rest, false);
            continue;
        }
        let mut depth = 0;
        let end = text.find(|c: char| {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => (),
            }
            depth < 0 || c == ',' || c.is_whitespace()
        });
        let (word, rest) = text.split_at(end.unwrap_or(text.len()));
        if word.is_empty() {
            break;
        }
        text = rest;
        if operand {
            found.push((word, negated));
            operand = false;
            continue;
        }
        match word {
            "if" | "unless" => (condition, negated) = (found.len(), !negated),
            "else" => {
                let both: Vec<_> = found.iter().skip(condition).copied().collect();
                found.extend(both.into_iter().map(|(name, negated)| (name, !negated)));
                negated = !negated;
            }
            "and" | "or" | "with" | "without" => (),
            // A comparison or its version.
            _ => continue,
        }
        operand = true;
    }
    let plain = found.into_iter().filter(|name| !name.1);
    plain.map(|name| name.0).collect()
}

impl<'a> Graph<'a> {
    fn new(dump: &'a str) -> Self {
        let mut graph = Self::default();
        for line in dump.lines() {
            let Some((kind, (name, capability))) = line
                .split_once('\t')
                .and_then(|(kind, rest)| Some((kind, rest.split_once('\t')?)))
            else {
                continue;
            };
            // What rpm prints for a package without such a tag.
            if capability == "(none)" {
                continue;
            }
            if kind == "P" {
                graph.provides.entry(name).or_default().insert(capability);
                graph.providers.entry(capability).or_default().insert(name);
                continue;
            }
            let flags: u32 = kind.parse().unwrap_or(0);
            if flags & INSTALL_ONLY == 0 || flags & ERASE_ONLY != 0 {
                let wanted = if capability.starts_with('(') {
                    rich_names(capability)
                } else {
                    vec![capability]
                };
                for capability in wanted {
                    graph.wanted_by.entry(capability).or_default()[usize::from(kind == "W")]
                        .push(name);
                }
            }
        }
        graph
    }

    /// The package that alone provides `capability`.
    fn provider(&self, capability: &str) -> Option<&'a str> {
        let names = self.providers.get(capability)?;
        names.first().copied().filter(|_| names.len() == 1)
    }

    /// The declared roles of every package that pulls `owner` in, through capabilities only one package provides.
    fn roles(&self, owner: &'a str, roots: &BTreeMap<String, Names>) -> Names {
        let mut pending = VecDeque::from([(owner, 0)]);
        let mut visited = HashSet::new();
        let mut result = Names::new();
        while visited.len() < 160 {
            let Some((package, depth)) = pending.pop_front() else {
                break;
            };
            if !visited.insert(package) {
                continue;
            }
            if let Some(roles) = roots.get(package) {
                result.extend(roles.iter().cloned());
                continue;
            }
            if depth >= 8 {
                continue;
            }
            let capabilities = self.provides.get(package).into_iter().flatten();
            for capability in capabilities.filter(|c| !c.starts_with("rpmlib(")) {
                if self.provider(capability) == Some(package) {
                    let parents = self
                        .wanted_by
                        .get(capability)
                        .into_iter()
                        .flatten()
                        .flatten();
                    pending.extend(parents.map(|parent| (*parent, depth + 1)));
                }
            }
        }
        result
    }
}

/// The `[Desktop Entry]` keys. As configparser reads it: an indented line continues the value above, and one
/// malformed line anywhere refuses the file.
fn read_desktop(path: &Path) -> Option<Entry> {
    if fs::metadata(path).ok()?.len() > 262_144 {
        return None;
    }
    let text = fs::read_to_string(path)
        .ok()?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut entry: Option<Entry> = None;
    // The section being read, the key whose value may go on, and how far that key is indented.
    let (mut section, mut key, mut indent) = (None, None::<&str>, 0);
    for line in text.lines() {
        let value = line.trim();
        if value.starts_with(['#', ';']) {
            continue;
        }
        let depth = line.len() - line.trim_start().len();
        let held = entry.as_mut().filter(|_| section == Some("Desktop Entry"));
        if let Some(key) = key.filter(|_| value.is_empty() || depth > indent) {
            if let Some(text) = held.and_then(|rows| rows.get_mut(key)) {
                *text += "\n";
                *text += value;
            }
            continue;
        }
        if value.is_empty() {
            continue;
        }
        indent = depth;
        let header = value
            .strip_prefix('[')
            .and_then(|rest| rest.rsplit_once(']'));
        if let Some((name, _)) = header.filter(|h| !h.0.is_empty()) {
            (section, key) = (Some(name), None);
            if name == "Desktop Entry" {
                entry.get_or_insert_default();
            }
            continue;
        }
        section?;
        let (name, value) = value
            .split_once('=')
            .map(|(name, value)| (name.trim_end(), value.trim()))?;
        if name.is_empty() {
            return None;
        }
        key = Some(name);
        if let Some(rows) = held {
            rows.insert(name.into(), value.into());
        }
    }
    let trimmed = |(key, text): (String, String)| (key, text.trim_end().to_owned());
    Some(entry?.into_iter().map(trimmed).collect())
}

fn split(value: Option<&String>) -> Names {
    let parts = value.into_iter().flat_map(|text| text.split(';'));
    parts
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn visible(entry: &Entry, desktop: &Names) -> bool {
    let yes = |key| {
        entry
            .get(key)
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    };
    let only = split(entry.get("OnlyShowIn"));
    entry.get("Type").is_none_or(|kind| kind == "Application")
        && !yes("Hidden")
        && !yes("NoDisplay")
        && (only.is_empty() || !only.is_disjoint(desktop))
        && split(entry.get("NotShowIn")).is_disjoint(desktop)
}

/// Every desktop entry with its ID; the first directory that has an ID wins.
fn desktop_paths(dirs: &[PathBuf]) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
        for item in fs::read_dir(dir).into_iter().flatten().flatten() {
            if item.file_name().as_encoded_bytes().ends_with(b".desktop") {
                found.push(item.path());
            }
            if item.file_type().is_ok_and(|kind| kind.is_dir()) {
                walk(&item.path(), found);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for dir in dirs {
        let folder = dir.join("applications");
        let mut paths = Vec::new();
        walk(&folder, &mut paths);
        paths.sort();
        for path in paths {
            let id = path.strip_prefix(&folder).ok().and_then(Path::to_str);
            let id = id.unwrap_or_default().replace('/', "-");
            let name = stem(&id);
            let plain = |c: u8| c.is_ascii_alphanumeric() || b"_.+@-".contains(&c);
            if (1..=200).contains(&name.len()) && name.bytes().all(plain) && seen.insert(id.clone())
            {
                rows.push((id, path));
            }
        }
    }
    rows
}

fn stem(id: &str) -> &str {
    id.strip_suffix(".desktop").unwrap_or(id)
}

fn runtime_dirs() -> Vec<PathBuf> {
    let set = |name| env::var(name).ok().filter(|value| !value.is_empty());
    let home = set("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| env::home_dir().unwrap_or_default().join(".local/share"));
    let shared = set("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let shared = shared
        .split(':')
        .filter(|dir| dir.starts_with('/'))
        .map(PathBuf::from);
    // Collecting the components drops doubled and trailing slashes, so a path compares as text too.
    std::iter::once(home)
        .chain(shared)
        .map(|dir| dir.components().collect())
        .collect()
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The digest of a regular file; None for a link or a folder.
fn hash_file(path: &Path) -> Outcome<Option<String>> {
    if !path.symlink_metadata().is_ok_and(|held| held.is_file()) {
        return Ok(None);
    }
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Some(digest(&bytes)))
}

/// The desktop entries this source tree ships: its files, and the literal here-documents its build scripts install.
fn source_files(source: &Path) -> Outcome<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for (id, path) in desktop_paths(&[source.join("usr/share")]) {
        files.extend(hash_file(&path)?.map(|hash| (id, hash)));
    }
    let heredoc = regex::Regex::new(
        r#"(?m)^install[^\n]*["'](?:\$DESTDIR)?/usr/share/applications/([A-Za-z0-9_.+@-]+\.desktop)["'][^\n]*<<'([A-Za-z0-9_]+)'\n"#,
    )?;
    let scripts = fs::read_dir(source.join("automation"))
        .into_iter()
        .flatten()
        .flatten();
    let mut scripts: Vec<_> = scripts.map(|item| item.path()).collect();
    scripts.retain(|path| path.as_os_str().as_encoded_bytes().ends_with(b".sh"));
    scripts.sort();
    for script in scripts {
        let code = match fs::read_to_string(&script) {
            Err(e) if e.kind() == ErrorKind::InvalidData => {
                return Err(format!("{}: {e}", script.display()).into())
            }
            Err(_) => continue,
            Ok(code) => code,
        };
        for found in heredoc.captures_iter(&code) {
            let (Some(whole), Some(id), Some(mark)) = (found.get(0), found.get(1), found.get(2))
            else {
                continue;
            };
            let mut size = 0;
            for line in code[whole.end()..].split_inclusive('\n') {
                if line.strip_suffix('\n').unwrap_or(line) == mark.as_str() {
                    let body = &code.as_bytes()[whole.end()..][..size];
                    files.insert(id.as_str().into(), digest(body));
                    break;
                }
                size += line.len();
            }
        }
    }
    Ok(files)
}

/// The receipt of a source tree and, given `rpm`, of the image around it.
fn receipt(source: &Path, image: Option<(Rpm, &Path)>) -> Outcome<Value> {
    let mut files = source_files(source)?;
    let (mut packages, mut flatpaks) = (Names::new(), Names::new());
    if let Some((rpm, root)) = image {
        let rows = desktop_paths(&SYSTEM.map(|dir| root.join(dir)));
        let paths: Vec<_> = rows.iter().map(|row| row.1.as_path()).collect();
        let owned = owners(&paths, rpm).ok_or("RPM database unavailable")?;
        for (id, path) in rows.iter().filter(|row| !owned.contains_key(&row.1)) {
            files.extend(hash_file(path)?.map(|hash| (id.clone(), hash)));
        }
        packages.extend(owned.into_values().flatten());
        let exported = desktop_paths(&[root.join("var/lib/flatpak/exports/share")]);
        let exported = exported.iter().filter(|row| row.1.is_file());
        flatpaks.extend(exported.map(|row| stem(&row.0).to_owned()));
    }
    Ok(
        json!({"flatpak_ids": flatpaks, "rpm_packages": packages, "schema_version": 1, "source_files": files}),
    )
}

fn write_receipt(path: &Path, receipt: &Value) -> Outcome<()> {
    let folder = path.parent().unwrap_or(path);
    fs::create_dir_all(folder)?;
    let mut file = tempfile::Builder::new()
        .prefix(".mios-receipt.")
        .tempfile_in(folder)?;
    writeln!(file, "{receipt}")?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    file.persist(path)?;
    Ok(())
}

fn rows(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array().into_iter().flatten()
}

fn names(list: &Value) -> impl Iterator<Item = String> + '_ {
    rows(list).filter_map(|row| row.as_str().map(str::to_owned))
}

fn inventory(
    config: &Value,
    receipt: &Value,
    dirs: &[PathBuf],
    desktop: &Names,
    rpm: Rpm,
    root: &Path,
) -> Value {
    // Every declared package with the sections that name it, and the packages of switched-off sections.
    let (mut roots, mut excluded) = (BTreeMap::<String, Names>::new(), Names::new());
    for (section, data) in config["packages"].as_object().into_iter().flatten() {
        if data["enable"] == false {
            excluded.extend(names(&data["pkgs"]));
            continue;
        }
        for package in names(&data["pkgs"]) {
            roots.entry(package).or_default().insert(section.clone());
        }
    }
    let dump = rpm(&["-qa", "--qf", GRAPH_FORMAT]).unwrap_or_default();
    let graph = Graph::new(&dump);
    // Some distributions deliver a declared capability under another package name.
    for (name, roles) in roots.clone() {
        if let Some(provider) = graph.provider(&name) {
            roots.entry(provider.into()).or_default().extend(roles);
        }
    }
    excluded.retain(|name| !roots.contains_key(name));

    let built_packages: Names = names(&receipt["rpm_packages"]).collect();
    let desktop_config = &config["desktop"];
    let mut flatpaks: Names = names(&receipt["flatpak_ids"]).collect();
    flatpaks.extend(
        names(&desktop_config["flatpaks"])
            .filter_map(|id| id.rsplit(':').next().map(str::to_owned)),
    );
    flatpaks.extend(
        rows(&desktop_config["apps"]).filter_map(|app| app["id"].as_str().map(str::to_owned)),
    );

    let system = SYSTEM.map(|dir| root.join(dir).join("applications"));
    let is_system = |path: &Path| system.iter().any(|dir| path.starts_with(dir));
    let found = desktop_paths(dirs);
    let installed: Vec<_> = found
        .iter()
        .map(|row| row.1.as_path())
        .filter(|path| is_system(path))
        .collect();
    let owned = owners(&installed, rpm).unwrap_or_default();
    let mut known: HashMap<&str, Names> = HashMap::new();
    let mut entries = Map::new();
    for (id, path) in &found {
        let name = stem(id);
        let entry = read_desktop(path);
        let mut groups = Names::new();
        let mut provenance = None;
        // An entry without a single key ships nothing.
        if let Some(entry) = entry.as_ref().filter(|entry| !entry.is_empty()) {
            let exported = path
                .to_string_lossy()
                .contains("/flatpak/exports/share/applications/");
            if exported
                && entry
                    .get("X-Flatpak")
                    .is_some_and(|flatpak| flatpak == name)
            {
                provenance = flatpaks.contains(name).then_some("bundled-flatpak");
            } else if is_system(path) {
                let mut shipped = false;
                for package in owned
                    .get(path)
                    .into_iter()
                    .flatten()
                    .filter(|name| !excluded.contains(*name))
                {
                    let roles = known
                        .entry(package)
                        .or_insert_with(|| graph.roles(package, &roots));
                    groups.extend(roles.iter().cloned());
                    shipped |= built_packages.contains(package);
                }
                let recorded = &receipt["source_files"][id];
                provenance = if shipped || !groups.is_empty() {
                    Some("bundled-rpm")
                } else if !path.starts_with(&system[0]) {
                    None
                } else if desktop_config["launchers"].get(name).is_some() {
                    Some("ssot-launcher")
                } else if recorded.is_string()
                    && matches!(hash_file(path), Ok(Some(hash)) if *recorded == hash)
                {
                    Some("source-overlay")
                } else {
                    None
                };
            }
        }
        let row = json!({
            "visible": entry.as_ref().is_some_and(|entry| visible(entry, desktop)),
            "bundled": provenance.is_some(),
            "categories": split(entry.as_ref().and_then(|entry| entry.get("Categories"))),
            "package_roles": groups,
            "provenance": provenance.unwrap_or("operator-or-unclassified"),
        });
        entries.insert(name.to_ascii_lowercase(), row);
    }
    json!({"schema_version": 1, "entries": entries})
}

fn refuse(why: &str) -> Outcome<i32> {
    eprintln!("{USAGE}\nmios-dock-app-inventory: error: {why}");
    Ok(2)
}

fn start(args: &[String]) -> Outcome<i32> {
    let mut options = [
        ("--source-root", ""),
        ("--receipt", "/usr/share/mios/desktop-bundle-inventory.json"),
        ("--config", "/usr/share/mios/mios.toml"),
    ];
    let (mut source_only, mut capture) = (false, false);
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let (name, value) = arg
            .split_once('=')
            .map_or((arg, None), |(name, value)| (name, Some(value)));
        if let Some(option) = options.iter_mut().find(|option| option.0 == name) {
            match value.or_else(|| args.next().filter(|next| !next.starts_with('-'))) {
                Some(value) => option.1 = value,
                None => return refuse(&format!("argument {name}: expected one argument")),
            }
            continue;
        }
        match arg {
            "--source-receipt" => source_only = true,
            "--capture-bundle" => capture = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(0);
            }
            _ => return refuse(&format!("unrecognized arguments: {arg}")),
        }
    }
    let [source, held, config] = options.map(|option| option.1);
    if source_only || capture {
        if source.is_empty() {
            return refuse("source root required");
        }
        let image = capture.then_some((&rpm as Rpm, Path::new("/")));
        let report = receipt(Path::new(source), image)?;
        write_receipt(Path::new(held), &report).map_err(|e| format!("{held}: {e}"))?;
        return Ok(0);
    }
    let text = fs::read_to_string(config).map_err(|e| format!("{config}: {e}"))?;
    let config: Value = toml::from_str(&text).map_err(|e| format!("{config}: {e}"))?;
    let receipt = fs::read_to_string(held)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let receipt = receipt
        .filter(|held: &Value| held["schema_version"] == 1)
        .unwrap_or_default();
    let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let desktop = desktop.split(':').map(str::to_owned).collect();
    println!(
        "{}",
        inventory(
            &config,
            &receipt,
            &runtime_dirs(),
            &desktop,
            &rpm,
            Path::new("/")
        )
    );
    Ok(0)
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    start(args).unwrap_or_else(|e| {
        eprintln!("mios-dock-app-inventory: {e}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_desktop_file_is_read_and_shown_as_configparser_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.desktop");
        // Some: shown on Hyprland, shown on Phosh, its categories. None: the file is refused.
        for (body, want) in [
            ("[Desktop Entry]\nType=Application\nOnlyShowIn=Phosh;\nCategories = System;;Utility;\n\n[Desktop Action x]\nCategories=No;\n", Some((false, true, "System|Utility"))),
            ("[Desktop Entry]\nNotShowIn=Phosh;\n[Desktop Entry]\nCategories=A;\nCategories=B;\n", Some((true, false, "B"))),
            ("[Desktop Entry]\nHidden=TRUE\n", Some((false, false, ""))),
            ("[Desktop Entry]\nNoDisplay=true\n", Some((false, false, ""))),
            ("[Desktop Entry]\nType=Link\n", Some((false, false, ""))),
            ("# c\r\n[Desktop Entry]\r\nCategories=A;\r\n  # c\r\n  B;\r\n\r\n", Some((true, true, "\nB|A"))),
            ("[Desktop Entry]\nCategories=A;\n\n  [X]\n[] = 1\n", Some((true, true, "\n\n[X]|A"))),
            ("Name=early\n[Desktop Entry]\n", None),
            ("[Desktop Entry]\njunk\n", None),
            ("[Desktop Entry]\n=v\n", None),
            ("[Desktop Entry]\n[Other]\njunk\n", None),
            ("[Other]\nName=x\n", None),
        ] {
            fs::write(&path, body).unwrap();
            let entry = read_desktop(&path);
            let got = entry.as_ref().map(|entry| {
                let shown = |name: &str| visible(entry, &Names::from([name.to_owned()]));
                (shown("Hyprland"), shown("Phosh"), split(entry.get("Categories")))
            });
            let want = want.map(|(hyprland, phosh, categories): (_, _, &str)| {
                (hyprland, phosh, split(Some(&categories.replace('|', ";"))))
            });
            assert_eq!(got, want, "{body:?}");
        }
        fs::write(&path, format!("[Desktop Entry]\n#{}", "x".repeat(262_144))).unwrap();
        assert!(read_desktop(&path).is_none());
    }

    #[test]
    fn entries_and_receipts_name_what_the_image_ships() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let body = "[Desktop Entry]\nName=A\n";
        for (path, text) in [
            ("usr/share/applications/Viewer.desktop", body),
            ("usr/share/applications/built.desktop", body),
            ("usr/share/applications/gone.desktop", body),
            ("usr/share/applications/hollow.desktop", "[Desktop Entry]\n"),
            ("usr/share/applications/hook.desktop", body),
            ("usr/share/applications/launch.desktop", body),
            ("usr/share/applications/rich.desktop", body),
            ("usr/share/applications/cond.desktop", body),
            ("usr/share/applications/same.desktop", body),
            ("usr/share/applications/edited.desktop", "[Desktop Entry]\nName=B\n"),
            ("usr/share/applications/taken.desktop", body),
            ("home/applications/taken.desktop", body),
            ("home/applications/sub/user.desktop", body),
            ("home/applications/bad name.desktop", body),
            ("var/lib/flatpak/exports/share/applications/org.x.App.desktop", "[Desktop Entry]\nX-Flatpak=org.x.App\n"),
            ("src/usr/share/applications/own.desktop", body),
            ("src/automation/1.sh", "install -D /dev/stdin \"$DESTDIR/usr/share/applications/made.desktop\" <<'END'\n[Desktop Entry]\nName=A\nEND\ninstall x '/usr/share/applications/open.desktop' <<'NEVER'\n"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        std::os::unix::fs::symlink(
            "own.desktop",
            root.join("src/usr/share/applications/link.desktop"),
        )
        .unwrap();
        // The suite recommends the viewer's library; only its install scriptlet needs the hook.
        let graph =
            "P\tsuite\tsuite\nP\tviewer\tlibview\nP\tgone\tgone\nP\thook\thook\nP\tbuilt\t(none)\n\
            512\tsuite\thook\n0\tsuite\tgone\nW\tsuite\tlibview\n\n(none)\n\
            P\trich\trich(x)\nP\tcond\tcond\n0\tsuite\t(rich(x) >= 1 if cond)\nW\tgone\t(none)\n";
        let rpm = |args: &[&str]| -> Option<String> {
            if args[0] == "-qa" {
                return Some(graph.into());
            }
            let owned = [
                "viewer\tViewer",
                "built\tbuilt",
                "gone\tgone",
                "hook\thook",
                "rich\trich",
                "cond\tcond",
            ]
            .map(|row| {
                let (package, name) = row.split_once('\t').unwrap();
                format!(
                    "{package}\t{}/usr/share/applications/{name}.desktop\n",
                    root.display()
                )
            });
            Some(owned.concat() + "viewer\t/usr/bin/viewer\nfile /x is not owned by any package\n")
        };
        let config = toml::from_str(
            "[packages.media]\npkgs=['suite']\n[packages.off]\nenable=false\npkgs=['gone']\n\
             [desktop]\nflatpaks=['fedora:org.x.App']\n[desktop.launchers.launch]\n[desktop.launchers.hollow]\n[desktop.launchers.taken]\n",
        )
        .unwrap();
        let hash = "3e5ccc6a16fa480002e9f7a28fcd3eed6780a91c6fa283ce4bcf1a77b9ea1fc4";
        let held = json!({"rpm_packages": ["built", "gone"], "source_files": {"same.desktop": hash, "edited.desktop": hash}});
        let dirs = ["home", "var/lib/flatpak/exports/share", "usr/share"].map(|dir| root.join(dir));
        let loose = "operator-or-unclassified";
        for (rpm, viewer, rich, built) in [
            (
                &rpm as Rpm,
                ("bundled-rpm", json!(["media"])),
                ("bundled-rpm", json!(["media"])),
                "bundled-rpm",
            ),
            (&|_| None, (loose, json!([])), (loose, json!([])), loose),
        ] {
            let report = inventory(&config, &held, &dirs, &Names::new(), rpm, root);
            let rows = report["entries"].as_object().unwrap().iter();
            let rows: Vec<_> = rows
                .map(|(id, row)| {
                    assert_eq!(row["bundled"], row["provenance"] != loose, "{id}");
                    (
                        id.as_str(),
                        row["provenance"].as_str().unwrap(),
                        row["package_roles"].clone(),
                    )
                })
                .collect();
            let none = json!([]);
            assert_eq!(
                rows,
                [
                    ("sub-user", loose, none.clone()),
                    // The user's copy hides the launcher of the same name.
                    ("taken", loose, none.clone()),
                    ("org.x.app", "bundled-flatpak", none.clone()),
                    ("viewer", viewer.0, viewer.1),
                    ("built", built, none.clone()),
                    ("cond", loose, none.clone()),
                    ("edited", loose, none.clone()),
                    ("gone", loose, none.clone()),
                    ("hollow", loose, none.clone()),
                    ("hook", loose, none.clone()),
                    ("launch", "ssot-launcher", none.clone()),
                    ("rich", rich.0, rich.1),
                    ("same", "source-overlay", none),
                ]
            );
        }

        // What the reverse index of rpm 4.18 returned for each of these.
        for (text, want) in [
            ("(a if b)", "a"),
            ("(a if b else c)", "a b c"),
            ("(a without b)", "a b"),
            ("(a if (b or c))", "a"),
            ("(a if (b if c))", "a c"),
            ("(lib(x86-64) >= 1 if b(c) < 2-3)", "lib(x86-64)"),
            ("((a and b) if (c or d) else (e with f))", "a b c d e f"),
            ("(a", "a"),
            (")(,", ""),
        ] {
            let names: BTreeSet<_> = rich_names(text).into_iter().collect();
            assert_eq!(names, want.split_whitespace().collect(), "{text}");
        }

        let source = root.join("src");
        let want = json!({"flatpak_ids": [], "rpm_packages": [], "schema_version": 1, "source_files": {"made.desktop": hash, "own.desktop": hash}});
        assert_eq!(receipt(&source, None).unwrap(), want);
        assert!(receipt(&source, Some((&|_| None, root))).is_err());
        let captured = receipt(&source, Some((&rpm, root))).unwrap();
        let path = root.join("new/receipt.json");
        write_receipt(&path, &captured).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), format!(
"{{\"flatpak_ids\":[\"org.x.App\"],\"rpm_packages\":[\"built\",\"cond\",\"gone\",\"hook\",\"rich\",\"viewer\"],\"schema_version\":1,\"source_files\":{{\"edited.desktop\":\"f1db9c63dadc7cab9cfa6a75411f4ea6352f8da533a8212bd1ff068fba6b6835\",\"hollow.desktop\":\"{}\",\"launch.desktop\":\"{hash}\",\"made.desktop\":\"{hash}\",\"own.desktop\":\"{hash}\",\"same.desktop\":\"{hash}\",\"taken.desktop\":\"{hash}\"}}}}\n", digest(b"[Desktop Entry]\n")));
        assert_eq!(fs::read_dir(root.join("new")).unwrap().count(), 1);
    }
}
