// AI-hint: The Portal as the Xbox mode home app: checks the inbox app list and the [windows.xbox.portal_home] table, derives package family names, reads the built Portal pack and makes the register script's inputs.
// AI-related: usr/libexec/mios/win/xbox/render_spec.py, usr/share/mios/windows/portal/Register-MiOSPortalHome.ps1, usr/libexec/mios/mios-portal-winpack
use super::{
    base::{self, full, SpecError},
    value::{Dict, Value},
};
use crate::dict;
use mios_runtime::support::Outcome;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path};

pub const TOOLS: &[mios_runtime::Tool] = &[];

/// The portal_home keys a render needs, with their Python type names.
pub const REQUIRED: &[(&str, &str)] = &[
    ("portal_home.enable", "bool"),
    ("portal_home.name", "str"),
    ("portal_home.publisher", "str"),
    ("portal_home.publisher_display_name", "str"),
    ("portal_home.app_id", "str"),
    ("portal_home.display_name_ref", "str"),
    ("portal_home.description", "str"),
    ("portal_home.developer_mode", "bool"),
    ("portal_home.home_dir", "str"),
    ("portal_home.portal_dir", "str"),
    ("portal_home.profile_dir_ref", "str"),
    ("portal_home.pack_dir", "str"),
    ("portal_home.config_path", "str"),
    ("portal_home.register_script", "str"),
    ("portal_home.launcher_source", "str"),
    ("portal_home.csc", "str"),
    ("portal_home.tile_color_ref", "str"),
    ("portal_home.kiosk", "bool"),
    ("portal_home.companions", "list"),
    ("portal_home.xbox_autostart_off", "bool"),
    ("portal_home.palette_family", "str"),
    ("portal_home.palette_stock_packages", "list"),
    ("portal_home.palette_powertoys_module", "str"),
    ("portal_home.palette_hotkey", "dict"),
    ("portal_home.portal_shell", "bool"),
];
/// The Hydrate stage installs Store-only packages through winget's msstore source: both must be in the image.
const HYDRATE_REQUIRES: [&str; 2] = [
    "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe",
    "Microsoft.WindowsStore_8wekyb3d8bbwe",
];

fn bad<T>(path: &str, why: impl Into<String>) -> Result<T, SpecError> {
    Err(SpecError::new(full(path), why))
}

/// An AppxManifest Identity Name.
fn is_package_name(text: &str) -> bool {
    (3..=50).contains(&text.len()) && has_name_characters(text)
}
fn has_name_characters(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}
fn is_publisher_id(text: &str) -> bool {
    text.len() == 13
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}
/// An AppxManifest Application Id.
fn is_app_id(text: &str) -> bool {
    text.split('.').all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphabetic())
            && part.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}
/// `<Identity Name>_<publisher id>`
fn is_family(text: &str) -> bool {
    text.split_once('_')
        .is_some_and(|(name, id)| is_package_name(name) && is_publisher_id(id))
}
fn is_aumid(text: &str) -> bool {
    text.split_once('!')
        .is_some_and(|(family, app)| is_family(family) && is_app_id(app))
}
fn is_windows_path(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_alphabetic())
        && text[1..].strip_prefix(":\\").is_some_and(|rest| {
            !rest.is_empty() && !rest.contains(['<', '>', '"', '|', '?', '*', '\r', '\n'])
        })
}
/// Absolute on Linux or on Windows: the build host may be either.
fn is_absolute(text: &str) -> bool {
    let head: String = text.chars().take(3).collect::<String>().replace('/', "\\");
    text.starts_with('/') || head.starts_with("\\\\") || head.chars().skip(1).eq([':', '\\'])
}
/// The family an AUMID names, for comparing.
fn family_of(aumid: &str) -> String {
    aumid.split('!').next().unwrap_or_default().to_lowercase()
}

/// source.apps, the inbox apps integrated offline: family name syntax, a usable framework pattern, the converter keys
/// derived from the list left alone, and every app another setting relies on present.
pub fn check_apps(x: &Value) -> Result<(), SpecError> {
    let apps = x["source"]["apps"].rows();
    for (i, app) in apps.iter().enumerate() {
        let known = app.text().split_once('_').is_some_and(|(name, id)| {
            name.starts_with(|c: char| c.is_ascii_alphanumeric())
                && has_name_characters(name)
                && is_publisher_id(id)
        });
        if !known {
            let why = "must be a package family name (Name_publisherid)";
            return bad(&format!("source.apps[{i}]"), why);
        }
    }
    let low: BTreeSet<_> = apps.iter().map(|app| app.text().to_lowercase()).collect();
    if low.len() != apps.len() {
        return bad("source.apps", "lists a package family twice");
    }
    if !apps.is_empty() {
        let pattern = x["source"]["app_frameworks"].text();
        if let Err(e) = fancy_regex::Regex::new(pattern) {
            let why = format!("is not a regular expression ({e})");
            return bad("source.app_frameworks", why);
        }
        if pattern.is_empty() {
            let why = "is empty (the apps' framework packages would be missing)";
            return bad("source.app_frameworks", why);
        }
    }
    let store_apps = x["build"]["converter"]["store_apps"].as_dict();
    for (key, value) in store_apps.into_iter().flat_map(Dict::items) {
        let why = if ["skipapps", "customlist"].contains(&key.to_lowercase().as_str()) {
            "is derived from source.apps (CustomAppsList.txt), never set"
        } else if !matches!(value, Value::Int(_) | Value::Str(_)) {
            "must be an integer or string"
        } else {
            continue;
        };
        return bad(&format!("build.converter.store_apps.{key}"), why);
    }
    let home = x["xbox"]["home_app"].text();
    let ph = &x["portal_home"];
    let is_portal = || {
        ph["enable"].truthy()
            && family_of(home)
                == package_family(ph["name"].text(), ph["publisher"].text()).to_lowercase()
    };
    if x["xbox"]["enable"].truthy()
        && !home.is_empty()
        && !low.contains(&family_of(home))
        && !is_portal()
    {
        let family = home.split('!').next().unwrap_or_default();
        let why = format!(
            "names {family}, which neither source.apps integrates nor portal_home registers \
             (the gaming home would point at an absent app)"
        );
        return bad("xbox.home_app", why);
    }
    let names: BTreeSet<_> = low.iter().filter_map(|app| app.split('_').next()).collect();
    let hydrated: Vec<_> = x["store_hydrate"]["packages"]
        .rows()
        .iter()
        .map(|package| package["name"].to_string())
        .filter(|name| !names.contains(name.to_lowercase().as_str()))
        .collect();
    let missing = |app: &&str| !low.contains(&app.to_lowercase());
    if !hydrated.is_empty() && HYDRATE_REQUIRES.iter().any(missing) {
        let why = format!(
            "{} hydrate through winget/the Store: source.apps must integrate {}",
            hydrated.join(", "),
            HYDRATE_REQUIRES.join(" and ")
        );
        return bad("store_hydrate.packages", why);
    }
    Ok(())
}

/// The publisher id of a package family name: the first 8 bytes of the UTF-16LE publisher's SHA-256 and one zero bit,
/// as 13 symbols of Windows' base32.
pub fn publisher_id(publisher: &str) -> String {
    let mut hash = Sha256::new();
    for unit in publisher.encode_utf16() {
        hash.update(unit.to_le_bytes());
    }
    let bits = hash.finalize()[..8]
        .iter()
        .fold(0u128, |bits, byte| bits << 8 | u128::from(*byte))
        << 1;
    (0..13)
        .rev()
        .map(|i| char::from(b"0123456789abcdefghjkmnpqrstvwxyz"[(bits >> (5 * i)) as usize & 31]))
        .collect()
}

pub fn package_family(name: &str, publisher: &str) -> String {
    format!("{name}_{}", publisher_id(publisher))
}

/// Check [windows.xbox.portal_home] and return the record every later step reads. `resolved` holds each `*_ref` path's
/// value. The gamingHome custom capability installs only in Developer Mode, and a home_app naming the package's family
/// must be exactly its AUMID.
pub fn check_portal_home(x: &Value, resolved: &Value, tree_root: &Path) -> Outcome<Value> {
    let ph = &x["portal_home"];
    let text = |key: &str| ph[key].text();
    let refuse = |key: &str, why: &str| Err(SpecError::new(full(key), why).into());
    let home = x["xbox"]["home_app"].text();
    let family = package_family(text("name"), text("publisher"));
    let names_family = family_of(home) == family.to_lowercase();
    if !ph["enable"].truthy() {
        if names_family {
            let why = "names the portal home package while portal_home.enable is false";
            return refuse("xbox.home_app", why);
        }
        return Ok(dict! {"enable" => &ph["enable"]});
    }
    if !is_package_name(text("name")) {
        let why = "must be a package name (3-50 of A-Z a-z 0-9 . -)";
        return refuse("portal_home.name", why);
    }
    let blank = |key: &str| {
        text(key)
            .chars()
            .all(|c| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
    };
    if blank("publisher") || blank("publisher_display_name") {
        let why = "publisher and publisher_display_name must not be empty";
        return refuse("portal_home.publisher", why);
    }
    if !is_app_id(text("app_id")) {
        let why = "must be an application id (a letter, then letters/digits, dot-separated)";
        return refuse("portal_home.app_id", why);
    }
    if !ph["developer_mode"].truthy() {
        let why = "must be true: the gamingHome custom capability installs only in Developer Mode \
                   (its SCCD is the unsigned development catalog FFFF)";
        return refuse("portal_home.developer_mode", why);
    }
    let enabled = &x["settings"]["enablements"]["developer_mode"];
    if !matches!(enabled, Value::Int(1) | Value::Bool(true)) {
        let why = "must be 1: portal_home registers a loose package with a custom capability \
                   (AppModelUnlock AllowDevelopmentWithoutDevLicense)";
        return refuse("settings.enablements.developer_mode", why);
    }
    let dest_dir = x["components"]["dest_dir"].text();
    let dest = dest_dir.trim_end_matches('\\').to_lowercase() + "\\";
    for key in ["home_dir", "portal_dir"] {
        if !is_windows_path(text(key)) || !text(key).to_lowercase().starts_with(&dest) {
            let why = format!(
                "must be an absolute Windows path under components.dest_dir \
                 ({dest_dir}: SYSTEM writes it, users read it)"
            );
            return refuse(&format!("portal_home.{key}"), &why);
        }
    }
    for key in ["config_path", "csc"] {
        if !is_windows_path(text(key)) {
            let why = "must be an absolute Windows path";
            return refuse(&format!("portal_home.{key}"), why);
        }
    }
    for key in ["register_script", "launcher_source"] {
        let what = full(&format!("portal_home.{key}"));
        base::checked_tree_file(tree_root, text(key), &what, false)?;
    }
    if !is_absolute(text("pack_dir")) {
        let why = "must be an absolute build-host path (mios-portal-winpack build --out)";
        return refuse("portal_home.pack_dir", why);
    }
    let color = resolved["portal_home.tile_color_ref"].text();
    let digits = color.strip_prefix('#').unwrap_or_default();
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        let why = "must resolve to a #RRGGBB colour";
        return refuse("portal_home.tile_color_ref", why);
    }
    let mut companions = Vec::new();
    for (i, row) in ph["companions"].rows().iter().enumerate() {
        let known = |dict: &Dict| dict.keys().all(|key| ["aumid", "args"].contains(&key));
        let args = row.get("args").map_or(Some(""), Value::as_str);
        match args {
            Some(args) if row.as_dict().is_some_and(known) && is_aumid(row["aumid"].text()) => {
                companions.push(dict! {"aumid" => &row["aumid"], "args" => args});
            }
            _ => {
                let why = "must be { aumid = \"<family>!<app id>\", args = \"...\" }";
                return refuse(&format!("portal_home.companions[{i}]"), why);
            }
        }
    }
    let palette = text("palette_family");
    if !is_family(palette) {
        let why = "must be a package family name (<name>_<publisher id>)";
        return refuse("portal_home.palette_family", why);
    }
    let own = palette.to_lowercase();
    for (i, name) in ph["palette_stock_packages"].rows().iter().enumerate() {
        let name = name.text();
        if !is_package_name(name) || own.starts_with(&(name.to_lowercase() + "_")) {
            let why = "must be a package name, never the MiOS palette's own";
            return refuse(&format!("portal_home.palette_stock_packages[{i}]"), why);
        }
    }
    let hotkey = &ph["palette_hotkey"];
    if hotkey.as_dict().map_or(0, |keys| keys.items().len()) != 5
        || ["win", "ctrl", "alt", "shift"]
            .iter()
            .any(|key| hotkey[key].as_bool().is_none())
        || !matches!(hotkey["code"], Value::Int(1..=254))
    {
        let why = "must be { win, ctrl, alt, shift = bool, code = virtual-key 1..254 }";
        return refuse("portal_home.palette_hotkey", why);
    }
    let aumid = format!("{family}!{}", text("app_id"));
    let start_on_startup = x["xbox"]["start_on_startup"].truthy();
    if ph["portal_shell"].truthy() && home == aumid && start_on_startup {
        let why = "must be false while portal_home.portal_shell is true: the Portal replaces the \
                   Windows shell, and booting into Xbox mode would cover it";
        return refuse("xbox.start_on_startup", why);
    }
    if names_family && home != aumid {
        let why = format!(
            "names the portal home family but is not its AUMID {aumid} \
             (publisher id derived from portal_home.publisher, app id portal_home.app_id)"
        );
        return refuse("xbox.home_app", &why);
    }
    Ok(dict! {
        "enable" => true,
        "name" => text("name"),
        "publisher" => text("publisher"),
        "publisher_display_name" => text("publisher_display_name"),
        "publisher_id" => publisher_id(text("publisher")),
        "family" => family,
        "app_id" => text("app_id"),
        "aumid" => aumid.as_str(),
        "display_name" => resolved["portal_home.display_name_ref"].to_string(),
        "description" => text("description"),
        "home_dir" => text("home_dir"),
        "portal_dir" => text("portal_dir"),
        "profile_dir" => resolved["portal_home.profile_dir_ref"].to_string(),
        "pack_dir" => text("pack_dir"),
        "config_path" => text("config_path"),
        "register_script" => text("register_script"),
        "launcher_source" => text("launcher_source"),
        "csc" => text("csc"),
        "tile_color" => color.to_uppercase(),
        "is_home" => home == aumid,
        "start_on_startup" => start_on_startup,
        "kiosk" => ph["kiosk"].truthy(),
        "companions" => companions,
        "xbox_autostart_off" => ph["xbox_autostart_off"].truthy(),
        "palette" => dict! {
            "family" => palette,
            "stock_packages" => &ph["palette_stock_packages"],
            "powertoys_module" => text("palette_powertoys_module"),
            "hotkey" => hotkey,
        },
        "portal_shell" => ph["portal_shell"].truthy(),
    })
}

/// The register script's inputs (portal-home.json): the record plus the pack manifest's launch line, moved to
/// `portal_dir` (a live host's own install folder) or the record's. %VAR% stay: the launcher expands them per user.
pub fn portal_home_config(
    rec: &Value,
    manifest: &Value,
    portal_dir: Option<&str>,
    language: &str,
) -> Result<Value, SpecError> {
    if !rec["enable"].truthy() {
        let why = "is false: there is no portal home to configure";
        return bad("portal_home.enable", why);
    }
    let (win, exe) = (&manifest["windows"], manifest["executable"].text());
    if win.as_dict().is_none() || exe.is_empty() {
        let why = "manifest.json is not a mios-portal-winpack manifest (no executable/windows)";
        return bad("portal_home.pack_dir", why);
    }
    let or_empty = |value: &Value| match value.truthy() {
        true => value.to_string(),
        false => String::new(),
    };
    let install = or_empty(&win["install_dir"]);
    let from = install.trim_end_matches('\\');
    let ini = match win["arguments"].rows() {
        [app, ini, profile, _] if app.text() == "-app" && profile.text() == "-profile" => {
            Some(ini.to_string())
        }
        _ => None,
    };
    let below = from.to_lowercase() + "\\";
    let Some(ini) = ini.filter(|i| !install.is_empty() && i.to_lowercase().starts_with(&below))
    else {
        let why = "manifest.json windows.arguments is not -app <install_dir>\\<ini> -profile <dir>";
        return bad("portal_home.pack_dir", why);
    };
    let need = |key: &str| {
        rec.get(key)
            .ok_or_else(|| SpecError::new(full(&format!("portal_home.{key}")), "missing"))
    };
    let root = match portal_dir.filter(|dir| !dir.is_empty()) {
        Some(dir) => dir,
        None => need("portal_dir")?.text(),
    }
    .trim_end_matches('\\');
    let ini: String = ini.chars().skip(from.chars().count()).collect();
    let icon = or_empty(&win["icon"]).replace('/', "\\");
    let profile = need("profile_dir")?;
    let mut args: Vec<Value> = vec![
        "-app".into(),
        format!("{root}{ini}").into(),
        "-profile".into(),
        profile.into(),
    ];
    if rec["kiosk"].truthy() {
        args.push("--kiosk".into());
    }
    let launcher = need("launcher_source")?.text();
    let launcher = launcher.rsplit('/').next().unwrap_or_default();
    // Everything that takes over the gaming home applies only while home_app names this package.
    let as_home = |key: &str| rec["is_home"].truthy() && rec[key].truthy();
    let mut cfg = Dict::new();
    for key in [
        "name",
        "publisher",
        "publisher_display_name",
        "publisher_id",
        "family",
        "app_id",
        "aumid",
        "display_name",
        "description",
        "home_dir",
        "tile_color",
        "csc",
    ] {
        cfg.insert(key, need(key)?);
    }
    cfg.insert("schema", "mios-portal-home/1");
    cfg.insert("portal_dir", root);
    cfg.insert("developer_mode", true);
    cfg.insert("portal_exe", format!("{root}\\{exe}"));
    cfg.insert("portal_args", args);
    // Xbox mode holds Run-key apps back for minutes, so the home starts these itself.
    cfg.insert("companions", rec["companions"].rows().to_vec());
    cfg.insert("profile_dir", profile);
    let icon = match icon.is_empty() {
        true => icon,
        false => format!("{root}\\{icon}"),
    };
    cfg.insert("portal_icon", icon);
    let launcher = format!("{}\\{launcher}", need("home_dir")?);
    cfg.insert("launcher_source", launcher);
    cfg.insert("set_home", rec["is_home"].truthy());
    for key in ["start_on_startup", "xbox_autostart_off", "portal_shell"] {
        cfg.insert(key, as_home(key));
    }
    let palette = as_home("palette").then(|| rec["palette"].clone());
    cfg.insert("palette", palette);
    if !language.is_empty() {
        cfg.insert("language", language);
    }
    Ok(cfg.into())
}

/// The manifest of a built Portal pack (manifest.json + app/); `verify` also requires every recorded app file present
/// with its recorded sha256.
pub fn read_portal_pack(pack: &Path, verify: bool) -> Result<Value, SpecError> {
    let key = full("portal_home.pack_dir");
    let refuse = |why: String| Err(SpecError::new(&key, why));
    let (path, dir) = (pack.join("manifest.json"), pack.display());
    let at = path.display();
    let read = || -> Outcome<Value> { Value::parse_json(&fs::read_to_string(&path)?) };
    let man = match read() {
        Ok(man) => man,
        Err(e) => {
            return refuse(format!(
                "{at} unreadable ({e}): build the Portal app first with `mios-portal-winpack build --out {dir}`"
            ))
        }
    };
    let app = man["app_dir"].text();
    let files = match man["files"].as_dict() {
        Some(files) if !files.is_empty() && !app.is_empty() => files,
        _ => {
            return refuse(format!(
                "{at} records no app files (not a mios-portal-winpack manifest)"
            ))
        }
    };
    let exe = &man["executable"];
    if !exe.as_str().is_some_and(|exe| files.contains(exe)) {
        let exe = exe.repr();
        return refuse(format!(
            "{at}: the executable {exe} is not among the app files"
        ));
    }
    if verify {
        let root = pack.join(app);
        let mut files: Vec<_> = files.items().collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        for (rel, sha) in files {
            let target = base::checked_path(&root, rel, &format!("{key} app file"), false)?;
            let Ok(got) = base::sha256_file(&target) else {
                return refuse(format!(
                    "{app}/{rel} missing (re-run mios-portal-winpack build, or verify --dir {dir})"
                ));
            };
            if sha.text() != got {
                return refuse(format!(
                    "{app}/{rel} differs from manifest.json (run mios-portal-winpack verify --dir {dir})"
                ));
            }
        }
    }
    Ok(man)
}

/// The portal_home record from the merged SSOT alone, which a live host registers: no account credential is needed.
pub fn portal_home_record(merged: &Value, tree_root: &Path) -> Outcome<Value> {
    let x = merged.at(base::ROOT).filter(|x| x.as_dict().is_some());
    let x = x.ok_or_else(|| SpecError::new(base::ROOT, "missing"))?;
    base::typecheck(x, REQUIRED)?;
    let others = [
        ("xbox.home_app", "str"),
        ("xbox.start_on_startup", "bool"),
        ("components.dest_dir", "str"),
    ];
    base::typecheck(x, &others)?;
    let mut resolved = Dict::new();
    for (path, target) in base::walk_refs(&x["portal_home"], "portal_home", None) {
        let value = base::resolve_ref(merged, &path, &target, false)?;
        resolved.insert(path, value);
    }
    check_portal_home(x, &resolved.into(), tree_root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::{items::items_from_spec, testing};

    const SSOT: &str = r##"
[colors]
accent = "#42578a"
[names]
portal = "MiOS Portal"
profile = '%APPDATA%\MiOS Portal\Profile'
[windows.xbox]
components.dest_dir = 'C:\Program Files\MiOS'
settings.enablements.developer_mode = 1
xbox = { enable = true, home_app = "MiOS.PortalHome_7z5ea2byeaa8p!App", start_on_startup = false }
build.converter.store_apps = { AppLevel = 1 }
store_hydrate.packages = [{ name = "Contoso.App" }]
[windows.xbox.source]
apps = ["Microsoft.DesktopAppInstaller_8wekyb3d8bbwe", "Microsoft.WindowsStore_8wekyb3d8bbwe"]
app_frameworks = '^Microsoft\.VCLibs'
[windows.xbox.portal_home]
enable = true
name = "MiOS.PortalHome"
publisher = "CN=MiOS"
publisher_display_name = "MiOS"
app_id = "App"
display_name_ref = "names.portal"
description = "home"
developer_mode = true
home_dir = 'C:\Program Files\MiOS\PortalHome'
portal_dir = 'C:\Program Files\MiOS\Portal'
profile_dir_ref = "names.profile"
pack_dir = "/pack"
config_path = 'C:\ProgramData\MiOS\portal-home.json'
register_script = "register.ps1"
launcher_source = "src/home.cs"
csc = 'C:\Windows\csc.exe'
tile_color_ref = "colors.accent"
kiosk = true
companions = [{ aumid = "Pal.Dev_8wekyb3d8bbwe!App", args = "-p" }]
xbox_autostart_off = true
palette_family = "Pal.Dev_8wekyb3d8bbwe"
palette_stock_packages = ["Pal"]
palette_powertoys_module = "CmdPal"
palette_hotkey = { win = true, ctrl = false, alt = false, shift = false, code = 32 }
portal_shell = true
"##;
    const MANIFEST: &str = r#"{"executable": "firefox.exe", "app_dir": "app", "files": {
        "firefox.exe": "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"},
        "windows": {"install_dir": "%LOCALAPPDATA%\\MiOS\\", "icon": "browser/main.ico",
        "arguments": ["-app", "%localappdata%\\MiOS\\browser\\application.ini", "-profile", "p"]}}"#;

    /// The merged SSOT with some of its [windows.xbox] keys replaced, and a tree with the two sources.
    fn ssot(changes: &[(&str, Value)]) -> Value {
        let mut merged = Value::from(SSOT.parse::<toml::Value>().unwrap());
        for (path, value) in changes {
            let (table, key) = path.rsplit_once('.').unwrap();
            let mut node = &mut merged;
            for part in base::ROOT.split('.').chain(table.split('.')) {
                node = node.as_dict_mut().unwrap().get_mut(part).unwrap();
            }
            node.as_dict_mut().unwrap().insert(key, value);
        }
        merged
    }
    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/home.cs"), "").unwrap();
        fs::write(dir.path().join("register.ps1"), "").unwrap();
        dir
    }

    #[test]
    fn publisher_ids_are_windows_own() {
        let microsoft =
            "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US";
        assert_eq!(publisher_id(microsoft), "8wekyb3d8bbwe");
        assert_eq!(package_family("A", "CN=MiOS"), "A_7z5ea2byeaa8p");
        assert_ne!(publisher_id("CN=mios"), "7z5ea2byeaa8p");
        assert_ne!(publisher_id(&format!("{microsoft} ")), "8wekyb3d8bbwe");
        let many: String = (0..99).map(|n| publisher_id(&n.to_string())).collect();
        assert!(!many.contains(['i', 'l', 'o', 'u']));
    }

    #[test]
    fn the_config_is_what_the_python_writes() {
        let dir = tree();
        let rec = portal_home_record(&ssot(&[]), dir.path()).unwrap();
        let manifest = Value::parse_json(MANIFEST).unwrap();
        let config = portal_home_config(&rec, &manifest, None, "en-US").unwrap();
        assert_eq!(config.json().dumps(true, true), GOLDEN);
        let live = portal_home_config(&rec, &manifest, Some("%X%\\P\\"), "").unwrap();
        assert_eq!(live["portal_exe"].text(), "%X%\\P\\firefox.exe");
        assert!(live.get("language").is_none());

        let other = [("xbox.home_app", "Contoso.App_8wekyb3d8bbwe!App".into())];
        let rec = portal_home_record(&ssot(&other), dir.path()).unwrap();
        let config = portal_home_config(&rec, &manifest, None, "").unwrap();
        for key in [
            "set_home",
            "portal_shell",
            "xbox_autostart_off",
            "palette",
            "start_on_startup",
        ] {
            assert!(!config[key].truthy(), "{key}");
        }
        // Without the Portal shell the home may start with Windows, and without the kiosk it keeps its frame.
        let framed = [
            ("portal_home.portal_shell", false.into()),
            ("xbox.start_on_startup", true.into()),
            ("portal_home.kiosk", false.into()),
            ("portal_home.pack_dir", r"C:\Users\u\pack".into()),
        ];
        let framed = portal_home_record(&ssot(&framed), dir.path()).unwrap();
        let framed = portal_home_config(&framed, &manifest, None, "").unwrap();
        assert!(framed["start_on_startup"].truthy() && !framed["portal_shell"].truthy());
        assert!(!framed["portal_args"].repr().contains("--kiosk"));
        let odd = Value::parse_json(&MANIFEST.replace("-profile", "-url")).unwrap();
        let error = portal_home_config(&rec, &odd, None, "").unwrap_err();
        assert!(error.why.contains("windows.arguments"));
        let bare = dict! {"executable" => "firefox.exe"};
        let error = portal_home_config(&rec, &bare, None, "").unwrap_err();
        assert_eq!(error.key, full("portal_home.pack_dir"));
        assert!(portal_home_config(&dict! {"enable" => true}, &manifest, None, "").is_err());
    }

    #[test]
    fn a_bad_portal_home_key_is_named() {
        let dir = tree();
        for (path, value) in [
            (
                "xbox.home_app",
                "MiOS.PortalHome_7z5ea2byeaa8p!Other".into(),
            ),
            ("xbox.start_on_startup", true.into()),
            ("settings.enablements.developer_mode", 0.into()),
            ("portal_home.name", "M".into()),
            ("portal_home.app_id", "A..b".into()),
            ("portal_home.developer_mode", false.into()),
            ("portal_home.home_dir", "C:\\Users\\Public".into()),
            ("portal_home.csc", "C:/csc.exe".into()),
            ("portal_home.launcher_source", "absent.cs".into()),
            ("portal_home.pack_dir", "relative/pack".into()),
            ("portal_home.tile_color_ref", "names.portal".into()),
            ("portal_home.palette_family", "Pal".into()),
            ("portal_home.palette_hotkey", dict! {"code" => 32}),
            ("portal_home.kiosk", 1.into()),
            ("portal_home.publisher", "\u{1f} ".into()),
            ("portal_home.register_script", "../register.ps1".into()),
            (
                "portal_home.palette_hotkey",
                dict! {"win" => true, "ctrl" => false, "alt" => false, "shift" => false, "code" => 255},
            ),
        ] {
            let error = portal_home_record(&ssot(&[(path, value)]), dir.path()).unwrap_err();
            let named = error.downcast::<SpecError>().unwrap().key;
            assert_eq!(named, full(path));
        }
        for (path, row) in [
            ("portal_home.companions", dict! {"aumid" => "Pal.Dev!App"}),
            (
                "portal_home.companions",
                dict! {"aumid" => "Pal.Dev_8wekyb3d8bbwe!App", "x" => 1},
            ),
            ("portal_home.palette_stock_packages", "pal.dev".into()),
        ] {
            let changed = ssot(&[(path, vec![row].into())]);
            let error = portal_home_record(&changed, dir.path()).unwrap_err();
            let named = error.downcast::<SpecError>().unwrap().key;
            assert_eq!(named, full(&format!("{path}[0]")));
        }
        let off = || ("portal_home.enable", false.into());
        assert!(portal_home_record(&ssot(&[off()]), dir.path()).is_err());
        let rec = portal_home_record(&ssot(&[off(), ("xbox.home_app", "".into())]), dir.path());
        assert_eq!(rec.unwrap().repr(), "{'enable': False}");
    }

    #[test]
    fn a_bad_app_list_is_named() {
        let check = |changes: &[(&str, Value)]| {
            check_apps(&ssot(changes)["windows"]["xbox"]).map_err(|e| e.key)
        };
        assert_eq!(check(&[]), Ok(()));
        let twice = vec!["A_8wekyb3d8bbwe", "a_8wekyb3d8bbwe"];
        for (path, value, named) in [
            ("source.apps", vec!["x"].into(), "source.apps[0]"),
            ("source.apps", twice.into(), "source.apps"),
            ("source.app_frameworks", "(".into(), "source.app_frameworks"),
            ("source.app_frameworks", "".into(), "source.app_frameworks"),
            (
                "build.converter.store_apps",
                dict! {"SkipApps" => 1},
                "build.converter.store_apps.SkipApps",
            ),
            ("xbox.home_app", "B_8wekyb3d8bbwe!A".into(), "xbox.home_app"),
            (
                "xbox.home_app",
                "MiOS.PortalHome_0000000000000!App".into(),
                "xbox.home_app",
            ),
            (
                "portal_home.publisher",
                "CN=Someone Else".into(),
                "xbox.home_app",
            ),
            ("portal_home.enable", false.into(), "xbox.home_app"),
            (
                "source.apps",
                vec!["A_8wekyb3d8bbwe"].into(),
                "store_hydrate.packages",
            ),
        ] {
            assert_eq!(check(&[(path, value)]), Err(full(named)));
        }
    }

    #[test]
    fn a_changed_or_missing_app_file_fails_the_pack() {
        let dir = tempfile::tempdir().unwrap();
        let (pack, exe) = (dir.path(), dir.path().join("app/firefox.exe"));
        let why = |verify| read_portal_pack(pack, verify).map_err(|e| e.why);
        assert!(why(false).unwrap_err().contains("manifest.json unreadable"));
        fs::write(pack.join("manifest.json"), MANIFEST).unwrap();
        fs::create_dir(pack.join("app")).unwrap();
        assert!(why(false).is_ok());
        assert!(why(true).unwrap_err().contains("firefox.exe missing"));
        fs::write(&exe, "y").unwrap();
        assert!(why(true).unwrap_err().contains("firefox.exe differs"));
        fs::write(&exe, "x").unwrap();
        assert_eq!(why(true).unwrap()["app_dir"].text(), "app");
        let outside = MANIFEST.replace("\"files\": {", "\"files\": {\"../x\": \"\",");
        fs::write(pack.join("manifest.json"), outside).unwrap();
        assert!(why(true).unwrap_err().contains("traversal"));
    }

    const GOLDEN: &str = r##"{"app_id": "App", "aumid": "MiOS.PortalHome_7z5ea2byeaa8p!App", "companions": [{"args": "-p", "aumid": "Pal.Dev_8wekyb3d8bbwe!App"}], "csc": "C:\\Windows\\csc.exe", "description": "home", "developer_mode": true, "display_name": "MiOS Portal", "family": "MiOS.PortalHome_7z5ea2byeaa8p", "home_dir": "C:\\Program Files\\MiOS\\PortalHome", "language": "en-US", "launcher_source": "C:\\Program Files\\MiOS\\PortalHome\\home.cs", "name": "MiOS.PortalHome", "palette": {"family": "Pal.Dev_8wekyb3d8bbwe", "hotkey": {"alt": false, "code": 32, "ctrl": false, "shift": false, "win": true}, "powertoys_module": "CmdPal", "stock_packages": ["Pal"]}, "portal_args": ["-app", "C:\\Program Files\\MiOS\\Portal\\browser\\application.ini", "-profile", "%APPDATA%\\MiOS Portal\\Profile", "--kiosk"], "portal_dir": "C:\\Program Files\\MiOS\\Portal", "portal_exe": "C:\\Program Files\\MiOS\\Portal\\firefox.exe", "portal_icon": "C:\\Program Files\\MiOS\\Portal\\browser\\main.ico", "portal_shell": true, "profile_dir": "%APPDATA%\\MiOS Portal\\Profile", "publisher": "CN=MiOS", "publisher_display_name": "MiOS", "publisher_id": "7z5ea2byeaa8p", "schema": "mios-portal-home/1", "set_home": true, "start_on_startup": false, "tile_color": "#42578A", "xbox_autostart_off": true}"##;

    #[test]
    fn the_settings_make_the_portal_the_home() {
        let (merged, doc) = testing::live();
        let (ph, x) = (&doc["portal_home"], &doc["spec"]);
        for key in ["enable", "is_home", "portal_shell"] {
            assert!(ph[key].truthy(), "{key}");
        }
        let (family, app) = (ph["family"].text(), ph["app_id"].text());
        assert_eq!(ph["aumid"].text(), format!("{family}!{app}"));
        assert_eq!(
            family,
            package_family(ph["name"].text(), ph["publisher"].text())
        );
        assert_eq!(x["xbox"]["home_app"], ph["aumid"]);
        assert!(!x["xbox"]["start_on_startup"].truthy());
        let profile = merged.at("desktop.portal.gecko.windows.profile_dir");
        assert_eq!(Some(&ph["profile_dir"]), profile);
        let rows = doc["registry"].rows().iter();
        let rows = rows.filter(|row| row["owner"].text() == "xbox.home_app");
        let rows: Vec<_> = rows.map(|row| &row["data"]).collect();
        assert_eq!(rows, [&ph["aumid"]]);
        let apps = x["source"]["apps"].rows();
        for app in [
            &HYDRATE_REQUIRES[..],
            &["Microsoft.GamingApp_8wekyb3d8bbwe"],
        ]
        .concat()
        {
            assert!(apps.contains(&app.into()), "{app}");
        }

        let dir = tempfile::tempdir().unwrap();
        let pack = read_portal_pack(&testing::portal_pack(dir.path()), true).unwrap();
        let config = portal_home_config(ph, &pack, None, "").unwrap();
        assert_eq!(
            config["portal_args"].rows().last().unwrap().text(),
            "--kiosk"
        );
        assert_eq!(
            config["companions"].repr(),
            "[{'aumid': 'Microsoft.CommandPalette.Dev_8wekyb3d8bbwe!App', 'args': '--mios-primary'}]"
        );
        assert!(config["xbox_autostart_off"].truthy());
        let key = "{'win': True, 'ctrl': False, 'alt': False, 'shift': False, 'code': 32}";
        assert_eq!(config["palette"]["hotkey"].repr(), key);
    }

    #[test]
    fn the_settings_render_with_another_home_and_never_without_what_they_rely_on() {
        const XBOX: &str = "Microsoft.GamingApp_8wekyb3d8bbwe";
        let home = || ("xbox.home_app", format!("{XBOX}!Microsoft.Xbox.App").into());
        let none = || Value::List(vec![]);
        let outcome = |merged: &Value| {
            testing::render(merged, None).map_err(|e| e.downcast::<SpecError>().unwrap().key)
        };
        let render = |changes: &[(&str, Value)]| {
            let mut merged = testing::live().0;
            for (path, value) in changes {
                testing::set(&mut merged, &full(path), value);
            }
            outcome(&merged)
        };
        assert!(!render(&[home()]).unwrap()["portal_home"]["is_home"].truthy());
        let off = render(&[home(), ("portal_home.enable", false.into())]).unwrap();
        assert_eq!(off["portal_home"].repr(), "{'enable': False}");
        let items = items_from_spec(&off, Some(&testing::repo())).unwrap();
        let mut ids = items.iter().map(|item| item["id"].text());
        assert!(!ids.any(|id| id.starts_with("portal_home.")));
        let bare = [
            ("source.apps", none()),
            ("xbox.home_app", "".into()),
            ("store_hydrate.packages", none()),
        ];
        assert_eq!(render(&bare).unwrap()["spec"]["source"]["apps"], none());

        let without = ("source.apps", HYDRATE_REQUIRES.to_vec().into());
        let refused = render(&[home(), without]).unwrap_err();
        assert_eq!(refused, full("xbox.home_app"));
        let refused = render(&[("source.apps", vec![XBOX].into())]).unwrap_err();
        assert_eq!(refused, full("store_hydrate.packages"));
        let mut merged = testing::live().0;
        let source = testing::at_mut(&mut merged, "windows.xbox.source");
        source.as_dict_mut().unwrap().remove("apps");
        assert_eq!(outcome(&merged).unwrap_err(), full("source.apps"));
    }
}
